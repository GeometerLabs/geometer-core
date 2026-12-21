//! Anchors kept somewhere else (plan 9.3 M6; architecture 20): automatic
//! copies of each checkpoint to a second location the person chooses, a
//! staleness reminder, and truncation found relative to what was kept.
//!
//! - **Second location.** `policy.json` `anchors.dir`, set with
//!   [`Ledger::set_anchor_dir`] (operator only, refused inside the ledger
//!   root). Every checkpoint the ledger signs (each `checkpoint_every`
//!   entries, and on export) is copied there as
//!   `<dir>/<ledger id>/<tenant>/anchor-<seq>.json` plus `latest.json`. The copy
//!   is made after the append's lock is released and never fails the append;
//!   a failed copy is remembered (`anchor-copy.json`) and shown.
//! - **What it protects against.** Only someone who cannot also rewrite the
//!   second location. A folder on the same disk owned by the same user is
//!   better than nothing and not much more; a removable drive, another machine
//!   or a synced folder the store's owner cannot rewrite is the point.
//! - **Staleness.** The newest kept copy is out of date after
//!   `anchors.stale_after_hours` or `anchors.stale_after_entries` newer entries.
//! - **Truncation.** When the kept copies prove entries up to N existed and
//!   storage ends before N (and no recorded loss or retention explains it),
//!   the record was cut: reported, never hidden. Detection is relative to the
//!   retained coverage only; a cut after the newest kept copy is not visible.
//! - **External anchoring** (a timestamp authority, a transparency log) is a
//!   pluggable [`ExternalAnchor`], off by default: nothing in Geometer sends a
//!   hash off this machine unless an owner-approved service is registered.

use crate::access::Action;
use crate::ledger::{Access, Ledger};
use crate::{EvidenceError, Result, write_atomic};
use geo_contracts::{Anchor, Canon};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};

/// A receipt from an external anchoring service.
#[derive(Debug, Clone)]
pub struct AnchorReceipt {
    pub service: String,
    pub at_ms: u64,
    pub token: Vec<u8>,
    pub note: String,
}

/// An anchoring service outside the ledger. Off by default: Geometer
/// registers none that leaves the machine. `outward` services send the
/// anchor's hashes elsewhere and need the owner's explicit decision.
pub trait ExternalAnchor: Send + Sync {
    fn name(&self) -> &str;
    fn outward(&self) -> bool;
    fn submit(&self, anchor: &Anchor) -> Result<AnchorReceipt>;
    /// Whether the receipt still vouches for the anchor.
    fn check(&self, anchor: &Anchor, receipt: &AnchorReceipt) -> Result<bool>;
}

/// The second location as an [`ExternalAnchor`] (it stays on this machine
/// or on storage the person mounted).
pub struct DirectoryAnchor {
    pub dir: PathBuf,
    pub ledger: String,
}

impl DirectoryAnchor {
    fn tenant_dir(&self, tenant: &str) -> PathBuf {
        self.dir.join(&self.ledger).join(safe(tenant))
    }
}

fn safe(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' }).collect()
}

impl ExternalAnchor for DirectoryAnchor {
    fn name(&self) -> &str {
        "second location"
    }
    fn outward(&self) -> bool {
        false
    }
    fn submit(&self, a: &Anchor) -> Result<AnchorReceipt> {
        let d = self.tenant_dir(a.checkpoint.tenant.as_str());
        std::fs::create_dir_all(&d)?;
        let bytes = a.encode();
        let f = d.join(format!("anchor-{:020}.json", a.checkpoint.seq));
        if !f.exists() {
            write_atomic(&f, &bytes, false)?;
        }
        write_atomic(&d.join("latest.json"), &bytes, false)?;
        Ok(AnchorReceipt {
            service: self.name().into(),
            at_ms: a.checkpoint.at_ms,
            token: f.to_string_lossy().into_owned().into_bytes(),
            note: "a copy in the folder you chose".into(),
        })
    }
    fn check(&self, a: &Anchor, r: &AnchorReceipt) -> Result<bool> {
        let p = PathBuf::from(String::from_utf8_lossy(&r.token).into_owned());
        Ok(std::fs::read(p).ok().and_then(|b| Anchor::decode(&b).ok()).is_some_and(|k| k == *a))
    }
}

/// Where the record stands against the copies kept in the second location.
#[derive(Debug, Clone, Default)]
pub struct KeptCopies {
    pub configured: bool,
    pub dir: Option<PathBuf>,
    /// The kept anchors, oldest first.
    pub anchors: Vec<Anchor>,
    pub newest_seq: Option<u64>,
    pub newest_at_ms: Option<u64>,
    /// Entries recorded after the newest kept copy.
    pub behind: u64,
    pub age_ms: Option<u64>,
    pub stale: bool,
    /// (storage head, highest kept seq) when the record ends before what was kept.
    pub truncated: Option<(u64, u64)>,
    /// The last copy attempt that failed: (when, why).
    pub last_failure: Option<(u64, String)>,
    pub last_copy_ms: Option<u64>,
}

impl KeptCopies {
    /// Plain words for status.
    pub fn plain(&self) -> String {
        if !self.configured {
            return "No second place is set for copies of this record. Choose one so a change on this computer would show.".into();
        }
        if let Some((head, kept)) = self.truncated {
            return format!(
                "The record was cut short: copies kept elsewhere show entries up to {kept}, but this computer's record ends at {head}."
            );
        }
        let mut s = match (self.newest_seq, self.age_ms) {
            (None, _) => "A second place is set, but no copy has been written there yet.".to_string(),
            (Some(seq), Some(age)) => {
                format!("The newest copy kept elsewhere covers entries up to {seq} ({}).", ago(age))
            }
            (Some(seq), None) => format!("The newest copy kept elsewhere covers entries up to {seq}."),
        };
        if self.stale {
            s.push_str(&format!(
                " It is out of date: {} newer entries are not covered. Save a fresh copy, or check that the place is still reachable.",
                self.behind
            ));
        }
        if let Some((_, why)) = &self.last_failure {
            s.push_str(&format!(" The last copy could not be written: {why}."));
        }
        s
    }
}

fn ago(ms: u64) -> String {
    let h = ms / 3_600_000;
    match h {
        0 => "less than an hour ago".into(),
        1 => "an hour ago".into(),
        2..=47 => format!("{h} hours ago"),
        _ => format!("{} days ago", h / 24),
    }
}

impl Ledger {
    fn copy_state_file(&self, tenant: &str) -> Result<PathBuf> {
        Ok(self.tenant_path(tenant)?.join("anchor-copy.json"))
    }

    /// Choose the second location for copies of every checkpoint (operator
    /// only). `None` turns copying off. Refused inside the ledger root.
    pub fn set_anchor_dir(&mut self, access: &Access, dir: Option<&Path>, forbidden: &[&Path]) -> Result<()> {
        if !matches!(access, Access::Operator) {
            access.allow(Action::Publish, "*")?;
        }
        let mut p = self.policy().clone();
        p.anchor_dir = match dir {
            None => None,
            Some(d) => {
                std::fs::create_dir_all(d)
                    .map_err(|e| EvidenceError::Invalid(format!("the folder {} cannot be used: {e}", d.display())))?;
                let canon = std::fs::canonicalize(d)?;
                let root = std::fs::canonicalize(self.root())?;
                for f in std::iter::once(root.as_path()).chain(forbidden.iter().copied()) {
                    let f = std::fs::canonicalize(f).unwrap_or_else(|_| f.to_path_buf());
                    if canon.starts_with(&f) {
                        return Err(EvidenceError::Invalid(format!(
                            "{} is inside {}: a copy there changes together with the record, so it protects nothing. Choose a folder elsewhere (another disk, another machine, a synced folder).",
                            canon.display(),
                            f.display()
                        )));
                    }
                }
                let probe = canon.join(".geometer-write-test");
                std::fs::write(&probe, b"ok")
                    .map_err(|e| EvidenceError::Invalid(format!("cannot write to {}: {e}", canon.display())))?;
                let _ = std::fs::remove_file(probe);
                Some(canon)
            }
        };
        self.set_policy(p)
    }

    /// Copy the newest checkpoint of a tenant to the second location, when one
    /// is set. Failure is remembered and returned, never raised to an append.
    pub fn copy_anchor(&self, tenant: &str) -> Option<std::result::Result<PathBuf, String>> {
        let dir = crate::policy::Policy::load(self.root()).anchor_dir?;
        let res = (|| -> std::result::Result<PathBuf, String> {
            let a = self.anchor_of_last_checkpoint(tenant).map_err(|e| e.to_string())?;
            let r = DirectoryAnchor { dir: dir.clone(), ledger: self.id().to_string() }
                .submit(&a)
                .map_err(|e| e.to_string())?;
            Ok(PathBuf::from(String::from_utf8_lossy(&r.token).into_owned()))
        })();
        if let Ok(f) = self.copy_state_file(tenant) {
            let mut st: J =
                std::fs::read(&f).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({}));
            match &res {
                Ok(p) => {
                    st["last_ok_ms"] = json!(self.now());
                    st["last_path"] = json!(p.to_string_lossy());
                    st["last_error"] = J::Null;
                }
                Err(e) => {
                    st["last_error"] = json!(e);
                    st["last_error_ms"] = json!(self.now());
                }
            }
            let _ = write_atomic(&f, st.to_string().as_bytes(), false);
        }
        Some(res)
    }

    /// An anchor of the newest checkpoint already signed (signs nothing new).
    fn anchor_of_last_checkpoint(&self, tenant: &str) -> Result<Anchor> {
        let c = self
            .checkpoints(tenant)?
            .into_iter()
            .max_by_key(|c| c.seq)
            .ok_or_else(|| EvidenceError::Invalid("no checkpoint is signed yet".into()))?;
        self.anchor_for(c, "copied to the second location")
    }

    /// The anchors kept in the second location for a tenant, and what they say
    /// about the record now. Read only.
    pub fn kept_copies(&self, tenant: &str) -> Result<KeptCopies> {
        let policy = crate::policy::Policy::load(self.root());
        let mut k = KeptCopies {
            configured: policy.anchor_dir.is_some(),
            dir: policy.anchor_dir.clone(),
            ..Default::default()
        };
        if let Ok(f) = self.copy_state_file(tenant)
            && let Some(st) = std::fs::read(f).ok().and_then(|b| serde_json::from_slice::<J>(&b).ok())
        {
            k.last_copy_ms = st["last_ok_ms"].as_u64();
            if let (Some(e), Some(at)) = (st["last_error"].as_str(), st["last_error_ms"].as_u64())
                && k.last_copy_ms.is_none_or(|ok| at > ok)
            {
                k.last_failure = Some((at, e.to_string()));
            }
        }
        let Some(dir) = &policy.anchor_dir else { return Ok(k) };
        let td = DirectoryAnchor { dir: dir.clone(), ledger: self.id().to_string() }.tenant_dir(tenant);
        let mut anchors: Vec<Anchor> = std::fs::read_dir(&td)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("anchor-"))
            .filter_map(|e| std::fs::read(e.path()).ok())
            .filter_map(|b| Anchor::decode(&b).ok())
            .filter(|a| a.checkpoint.tenant.as_str() == tenant)
            .collect();
        anchors.sort_by_key(|a| a.checkpoint.seq);
        let scan = self.scan(tenant)?;
        let head = scan.entries.last().map_or(0, |e| e.seq);
        if let Some(n) = anchors.last() {
            k.newest_seq = Some(n.checkpoint.seq);
            k.newest_at_ms = Some(n.checkpoint.at_ms);
            k.behind = head.saturating_sub(n.checkpoint.seq);
            k.age_ms = Some(self.now().saturating_sub(n.checkpoint.at_ms));
            // The record ends before what was kept, and nothing recorded explains it.
            let explained = scan.gaps.iter().any(|g| g.kind == "missing_tail")
                || scan.entries.iter().any(|e| e.body_type == "StorageLoss");
            if n.checkpoint.seq > head && !explained {
                k.truncated = Some((head, n.checkpoint.seq));
            }
        }
        k.stale = k.configured
            && (k.newest_seq.is_none() && head > 0
                || k.age_ms.is_some_and(|a| a > policy.anchor_stale_hours * 3_600_000 && k.behind > 0)
                || k.behind > policy.anchor_stale_entries);
        k.anchors = anchors;
        Ok(k)
    }
}
