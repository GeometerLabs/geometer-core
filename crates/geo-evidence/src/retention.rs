//! Retention (plan 9.3 M6): time- and size-based limits with visible
//! tombstones and gaps, and archival of old segments.
//!
//! - **Payloads** past `payload_max_age_days`, and the oldest beyond
//!   `payload_max_bytes`, are deleted; one tombstone entry lists them, and a
//!   data key whose payloads are all gone is destroyed (crypto-shredding).
//!   Entries, commitments and the chain stay.
//! - **Archival** moves segments beyond the newest `keep_active_segments` to
//!   the tenant's `archive/` directory, with a manifest line (range, last hash,
//!   file digest) and a `SegmentArchived` entry in the chain. Archived entries
//!   are still part of the record: scans, exports and verification read them.
//! - **Removal** of archived segments older than `archived_max_age_days`
//!   deletes them and records the removal twice: a `RetentionRemoved` gap
//!   entry in the chain and a line in `retention.jsonl` (range and the hash of
//!   the last removed entry), so a scan reports a `retention` gap instead of a
//!   loss and an export starts after the removed range, linked to it by hash.
//!   A removal is never silent, and history that is removed cannot be
//!   verified any more: older anchors are reported as older than the record.

use crate::ledger::Ledger;
use crate::maintain::Maintenance;
use crate::policy::{DAY_MS, Policy};
use crate::vault::Vault;
use crate::{NewEntry, Result};
use geo_contracts::{Canon, EvidenceKind, LedgerEntry};
use serde_json::json;
use std::path::Path;

fn file_digest(p: &Path) -> Option<(String, u64)> {
    use sha2::Digest as _;
    let b = std::fs::read(p).ok()?;
    Some((hex::encode(sha2::Sha256::digest(&b)), b.len() as u64))
}

impl Ledger {
    pub(crate) fn retain(&self, tenant: &str, policy: &Policy, now: u64, m: &mut Maintenance) {
        if let Err(e) = self.retain_payloads(tenant, policy, now, m) {
            m.problems.push(format!("payload retention could not run: {e}"));
        }
        if let Err(e) = self.archive_segments(tenant, policy, now, m) {
            m.problems.push(format!("archiving could not run: {e}"));
        }
        if let Err(e) = self.remove_archived(tenant, policy, now, m) {
            m.problems.push(format!("removing archived history could not run: {e}"));
        }
    }

    fn retain_payloads(&self, tenant: &str, policy: &Policy, now: u64, m: &mut Maintenance) -> Result<()> {
        if policy.payload_max_age_days.is_none() && policy.payload_max_bytes.is_none() {
            return Ok(());
        }
        let dir = self.tenant_path(tenant)?;
        let scan = self.scan(tenant)?;
        let file = |seq: u64| dir.join("payloads").join(format!("{seq:020}.json"));
        // (seq, recorded at, bytes on disk), oldest first.
        let mut held: Vec<(u64, u64, u64)> = scan
            .entries
            .iter()
            .filter(|e| e.payload.is_some())
            .filter_map(|e| std::fs::metadata(file(e.seq)).ok().map(|md| (e.seq, e.at_ms, md.len())))
            .collect();
        held.sort();
        let mut gone: Vec<u64> = vec![];
        let mut why: Vec<String> = vec![];
        if let Some(days) = policy.payload_max_age_days {
            let cut = now.saturating_sub(days * DAY_MS);
            let old: Vec<u64> = held.iter().filter(|(_, at, _)| *at < cut).map(|(s, _, _)| *s).collect();
            if !old.is_empty() {
                why.push(format!("older than {days} days"));
                gone.extend(old);
            }
        }
        if let Some(max) = policy.payload_max_bytes {
            let mut total: u64 = held.iter().filter(|(s, _, _)| !gone.contains(s)).map(|(_, _, b)| b).sum();
            let mut over = vec![];
            for (s, _, b) in held.iter().filter(|(s, _, _)| !gone.contains(s)) {
                if total <= max {
                    break;
                }
                over.push(*s);
                total -= b;
            }
            if !over.is_empty() {
                why.push(format!("beyond {max} bytes in total (the oldest first)"));
                gone.extend(over);
            }
        }
        if gone.is_empty() {
            return Ok(());
        }
        gone.sort_unstable();
        // The data keys the removed payloads used.
        let mut used: Vec<String> = vec![];
        for s in &gone {
            if let Some(d) =
                std::fs::read(file(*s)).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                && let Some(k) = d["dek"].as_str()
                && !used.iter().any(|u| u == k)
            {
                used.push(k.to_string());
            }
            let _ = std::fs::remove_file(file(*s));
        }
        // A data key with no payload left under it is destroyed: copies elsewhere stay unreadable.
        let still: Vec<String> = held
            .iter()
            .filter(|(s, _, _)| !gone.contains(s))
            .filter_map(|(s, _, _)| std::fs::read(file(*s)).ok())
            .filter_map(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .filter_map(|d| d["dek"].as_str().map(str::to_string))
            .collect();
        let mut destroyed = vec![];
        for k in used.iter().filter(|k| !still.contains(k)) {
            if Vault::destroy_dek(&dir, k)? {
                destroyed.push(k.clone());
            }
        }
        let body = json!({"of_seqs": gone, "data_keys": destroyed, "state": "deleted",
            "reason": format!("retention policy: {}", why.join("; ")),
            "effect": "the payloads were deleted (and data keys with nothing left under them destroyed); the entries still verify; replays that needed them are reduced"});
        self.append(
            tenant,
            NewEntry::new(EvidenceKind::Tombstone, "payloads:retention", "PayloadsRetention", body.to_string()),
        )?;
        m.payloads_removed.extend(gone);
        m.keys_destroyed.extend(destroyed);
        Ok(())
    }

    fn archive_segments(&self, tenant: &str, policy: &Policy, now: u64, m: &mut Maintenance) -> Result<()> {
        let Some(keep) = policy.keep_active_segments else { return Ok(()) };
        let dir = self.tenant_path(tenant)?;
        let active = Self::active_segments(&dir);
        if active.len() <= keep.max(1) {
            return Ok(());
        }
        let arch = dir.join("archive");
        std::fs::create_dir_all(&arch)?;
        let mut notes = vec![];
        for (_, p) in &active[..active.len() - keep.max(1)] {
            let text = std::fs::read_to_string(p)?;
            let es: Vec<LedgerEntry> = text.lines().filter_map(|l| LedgerEntry::decode(l.as_bytes()).ok()).collect();
            let (Some(first), Some(last)) = (es.first(), es.last()) else { continue };
            let (sha, bytes) = file_digest(p).unwrap_or_default();
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let line = json!({"file": name, "from": first.seq, "to": last.seq, "last_hash": last.hash.as_str(),
                "last_at_ms": last.at_ms, "sha256": sha, "bytes": bytes, "archived_ms": now});
            std::fs::rename(p, arch.join(&name))?;
            Self::append_side_line(&arch.join("manifest.jsonl"), &line)?;
            m.archived.push((first.seq, last.seq));
            notes.push(line);
        }
        for n in notes {
            self.append(
                tenant,
                NewEntry::new(EvidenceKind::ObservedFact, "storage", "SegmentArchived", n.to_string()),
            )?;
        }
        Ok(())
    }

    fn remove_archived(&self, tenant: &str, policy: &Policy, now: u64, m: &mut Maintenance) -> Result<()> {
        let Some(days) = policy.archived_max_age_days else { return Ok(()) };
        let dir = self.tenant_path(tenant)?;
        let arch = dir.join("archive");
        let manifest: Vec<serde_json::Value> = std::fs::read_to_string(arch.join("manifest.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        let cut = now.saturating_sub(days * DAY_MS);
        // Only a prefix of the record is removed: the oldest archived segments, in order.
        let mut segs = Self::segments_in(&arch);
        segs.sort();
        let mut removed_to = Self::removed_ranges(&dir).iter().map(|r| r.1).max().unwrap_or(0);
        for (_, p) in segs {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let Some(info) = manifest.iter().rev().find(|x| x["file"].as_str() == Some(name.as_str())) else { break };
            if info["last_at_ms"].as_u64().unwrap_or(u64::MAX) >= cut {
                break;
            }
            let (from, to) = (info["from"].as_u64().unwrap_or(0), info["to"].as_u64().unwrap_or(0));
            if from != removed_to + 1 {
                break;
            }
            let line = json!({"from": from, "to": to, "last_hash": info["last_hash"], "removed_ms": now,
                "reason": format!("retention policy: archived history older than {days} days")});
            Self::append_side_line(&dir.join("retention.jsonl"), &line)?;
            std::fs::remove_file(&p)?;
            let body = json!({"kind": "retention", "from": from, "to": to, "last_hash": info["last_hash"],
                "detail": format!("entries {from} to {to} were removed under the retention policy (archived history older than {days} days); they can no longer be checked here")});
            self.append(tenant, NewEntry::new(EvidenceKind::Gap, "storage", "RetentionRemoved", body.to_string()))?;
            m.removed.push((from, to));
            removed_to = to;
        }
        Ok(())
    }

    pub(crate) fn append_side_line(path: &Path, v: &serde_json::Value) -> Result<()> {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
        f.write_all(format!("{v}\n").as_bytes())?;
        f.sync_data()?;
        Ok(())
    }
}
