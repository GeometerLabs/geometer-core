//! Prove in the host (plan R16; architecture 20; qualification Q63 to Q66, Q70).
//!
//! What this module is for, in one place:
//!
//! - **Where evidence lives.** Each Guard deployment keeps its own ledger next
//!   to its store (`<home>/guard/<project>/<tool>/evidence`, written by the
//!   Guard runtime with no setup). The host keeps one ledger of its own
//!   (`<home>/evidence`) for Explore reports, replays, kept regressions and the
//!   steps of an incident. [`targets`] lists them.
//! - **What is recorded and whether it verifies.** [`status`] answers in plain
//!   words: how much is recorded, whether it is consistent, and whether it
//!   matches the copy the person saved elsewhere. Without a saved copy nothing
//!   can be said to be unaltered, and the status says so.
//! - **Export.** [`export`] writes the pack (JSON), a CSV and a trace-shaped
//!   JSON, plus an anchor to keep elsewhere; `geo-verify` checks them with no
//!   Geometer installed.
//! - **The incident loop** ([`incident_check`], [`incident_status`],
//!   [`incident_keep`]): a Guard incident becomes an isolated case that uses
//!   tool doubles only (never the live endpoints, never a resend), replay
//!   verifies its prerequisites, the developer keeps a regression, and a
//!   policy change is a separate rollout through `geo guard`. Not every
//!   incident is replayable: the import reports a classification
//!   (reenactment, simulation, property replay or blocked reconstruction) and
//!   the missing inputs; nothing is substituted silently.
//!
//! A hash chain proves integrity relative to an anchor, not the truth or
//! completeness of what was observed.

use crate::app;
use crate::app::jobs::{self, Check, CheckKind, CheckOptions, CheckState, Launcher};
use crate::decl::Declarations;
use crate::home::Home;
use anyhow::{Context, Result, anyhow, bail};
use geo_contracts::*;
use geo_evidence::export::{self, ExportOptions};
use geo_evidence::{Access, Ledger, NewEntry};
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

// ------------------------------------------------------------ ledgers

/// One ledger the host knows about.
#[derive(Debug, Clone)]
pub struct Target {
    /// `host`, or `guard:<project>/<tool>`.
    pub label: String,
    pub root: PathBuf,
    pub project: Option<String>,
    pub tool: Option<String>,
}

impl Target {
    pub fn plain_name(&self) -> String {
        match &self.tool {
            Some(t) => format!("Guard for {t}"),
            None => "Geometer's own checks".into(),
        }
    }
    pub fn open(&self) -> Result<Ledger> {
        Ledger::open(&self.root).map_err(|e| anyhow!(e.to_string()))
    }
}

pub fn host_root(home: &Home) -> PathBuf {
    home.dir.join("evidence")
}

/// The host's own ledger and every Guard deployment's ledger that exists.
pub fn targets(home: &Home) -> Vec<Target> {
    let mut v = vec![Target { label: "host".into(), root: host_root(home), project: None, tool: None }];
    let g = home.dir.join("guard");
    let mut found = vec![];
    if let Ok(rd) = std::fs::read_dir(&g) {
        for p in rd.flatten() {
            let pname = p.file_name().to_string_lossy().into_owned();
            if let Ok(rd2) = std::fs::read_dir(p.path()) {
                for t in rd2.flatten() {
                    let root = t.path().join("evidence");
                    if root.join("tenants").exists() {
                        let tool = t.file_name().to_string_lossy().into_owned();
                        found.push(Target {
                            label: format!("guard:{pname}/{tool}"),
                            root,
                            project: Some(pname.clone()),
                            tool: Some(tool),
                        });
                    }
                }
            }
        }
    }
    found.sort_by(|a, b| a.label.cmp(&b.label));
    v.extend(found);
    v
}

pub fn target(home: &Home, label: &str) -> Result<Target> {
    targets(home).into_iter().find(|t| t.label == label).with_context(|| format!("no evidence source {label}"))
}

/// Append to the host's ledger. Recording is best effort: it never fails or
/// slows the operation it describes (the failure is returned for callers that
/// want to show it).
pub fn note(
    home: &Home,
    tenant: &str,
    kind: EvidenceKind,
    subject: &str,
    body_type: &str,
    body: &J,
    links: Vec<EvidenceLink>,
) -> Option<LedgerEntry> {
    let l = Ledger::open(&host_root(home)).ok()?;
    let mut e = NewEntry::new(kind, subject, body_type, body.to_string());
    e.links = links;
    l.append(tenant, e).ok()
}

/// The host ledger's tenant for work that belongs to no Guard tenant.
pub const WORKSPACE_TENANT: &str = "workspace";

/// Automatic record of an Explore campaign (called by `explore::explore`).
pub fn note_explore(home: &Home, campaign: &str, report: &J) {
    let findings: Vec<J> = report["findings"]
        .as_array()
        .map(|f| f.iter().map(|x| json!({"id": x["id"], "rule": x["rule"], "scenario": x["scenario"]})).collect())
        .unwrap_or_default();
    note(
        home,
        WORKSPACE_TENANT,
        EvidenceKind::ObservedFact,
        &format!("explore:{campaign}"),
        "ExploreReport",
        &json!({"campaign": campaign, "findings": findings,
            "note": "what a bounded search saw in an isolated environment; it is not evidence about production"}),
        vec![],
    );
}

/// Automatic record of a replay, a shrink or a fix verification: the outcome's
/// headline fields only (the full report stays in the artifact store).
pub fn note_result(home: &Home, body_type: &str, finding: &str, result: &J) {
    let mut keep = serde_json::Map::new();
    for k in [
        "finding",
        "rule",
        "verdict",
        "state",
        "criterion",
        "criterion_met",
        "accepted",
        "flaky",
        "minimality",
        "reproduced",
        "regression_kept",
        "changed",
        "divergence",
        "reasons",
    ] {
        if let Some(v) = result.get(k).filter(|v| !v.is_null()) {
            keep.insert(k.into(), v.clone());
        }
    }
    keep.insert("finding".into(), json!(finding));
    keep.insert("note".into(), json!("an isolated re-execution on tool doubles; it says nothing about production"));
    note(
        home,
        WORKSPACE_TENANT,
        EvidenceKind::ObservedFact,
        &format!("finding:{finding}"),
        body_type,
        &J::Object(keep),
        vec![],
    );
}

/// Automatic record of a model-upgrade check: the counts and labels only (the full report and every
/// model call stay in the store). It never says an upgrade passed.
pub fn note_upgrade(home: &Home, upgrade: &str, r: &J) {
    let body = json!({"upgrade": upgrade, "headline": r["headline"], "from": r["from"], "to": r["to"], "usage": r["usage"],
        "summary": r["fresh_calls"]["summary"],
        "note": "sampled fresh calls to the new model (and to the current model when it is the baseline) and a replay of recorded outputs, both on tool doubles; neither says an upgrade passed"});
    note(
        home,
        WORKSPACE_TENANT,
        EvidenceKind::ObservedFact,
        &format!("model-upgrade:{upgrade}"),
        "ModelUpgradeResult",
        &body,
        vec![],
    );
}

/// Automatic record of a kept regression (called by `replay::keep_regression_with`).
pub fn note_regression(home: &Home, regression: &str, finding: &str, rule: &str, digest: &str) {
    note(
        home,
        WORKSPACE_TENANT,
        EvidenceKind::ObservedFact,
        &format!("regression:{regression}"),
        "RegressionKept",
        &json!({"regression": regression, "finding": finding, "rule": rule, "rule_digest": digest,
            "note": "kept by a person's decision; nothing was promoted automatically"}),
        vec![],
    );
}

// ------------------------------------------------------------ status

/// What is recorded and whether it verifies, in plain words. Read only.
pub fn status(home: &Home) -> Result<J> {
    status_for(home, None)
}

/// [`status`] for one project: the host's own record and that project's Guards.
pub fn status_for(home: &Home, project: Option<&str>) -> Result<J> {
    // A Guard started since the place for copies was chosen gets it too (a policy file, nothing signed).
    apply_copies_location(home);
    let mut sources = vec![];
    let mut total = 0u64;
    let mut worst = "verified";
    for t in targets(home) {
        if let (Some(want), Some(have)) = (project, &t.project)
            && want != have
        {
            continue;
        }
        let l = match t.open() {
            Ok(l) => l,
            Err(_) => continue,
        };
        for tenant in l.tenants().unwrap_or_default() {
            let s = source_status(&t, &l, &tenant)?;
            total += s["entries"].as_u64().unwrap_or(0);
            let rank = |s: &str| match s {
                "invalid" => 3,
                "incomplete" => 2,
                "unverifiable" => 1,
                _ => 0,
            };
            let st = s["saved_copy"]["state"].as_str().unwrap_or("");
            let level = match st {
                "differs" => "invalid",
                "matches" => "verified",
                _ => "unverifiable",
            };
            let level = if s["gaps"].as_array().is_some_and(|g| !g.is_empty()) && rank(level) < 2 {
                "incomplete"
            } else {
                level
            };
            if rank(level) > rank(worst) {
                worst = level;
            }
            sources.push(s);
        }
    }
    let (state, headline) = if total == 0 {
        (
            "nothing_recorded",
            "Nothing is recorded yet. Guard and your checks record what they see here on their own.".to_string(),
        )
    } else {
        match worst {
            "invalid" => ("differs", "Some evidence does not match the copy you saved. Treat it as changed.".to_string()),
            "incomplete" => (
                "incomplete",
                "Some evidence is missing. What remains is listed below, with what can no longer be checked.".to_string(),
            ),
            "verified" => (
                "matches",
                "Everything recorded up to your saved copy matches it. Newer entries are not covered until you save a new copy.".to_string(),
            ),
            _ => (
                "not_saved",
                "Recorded, but no copy has been saved elsewhere yet. Without one, anyone with access to this computer could change the record without it showing.".to_string(),
            ),
        }
    };
    // Reminders: no place for copies yet, copies out of date, a copy that could not be written.
    let mut reminders: Vec<String> = vec![];
    let copies_dir = copies_location(home);
    if total > 0 && copies_dir.is_none() {
        reminders.push("Choose a place outside this computer (another disk, another machine or a synced folder) where Geometer keeps copies of the record's state on its own. Without one, a change on this computer would not show.".into());
    }
    for s in &sources {
        let k = &s["kept_copies"];
        if k["configured"] == true && (k["stale"] == true || !k["cut_short"].is_null() || !k["last_failure"].is_null())
        {
            reminders.push(format!("{}: {}", s["name"].as_str().unwrap_or(""), k["plain"].as_str().unwrap_or("")));
        }
    }
    Ok(json!({"state": state, "headline": headline, "recorded": total, "sources": sources, "reminders": reminders,
        "copies": {"dir": copies_dir.map(|d| d.to_string_lossy().into_owned())},
        "limits": "A match shows the record was not changed since your saved copy. It does not show that what was recorded is true, or that every action was recorded."}))
}

// ------------------------------------------------------------ copies, upkeep, access, custody, retention (M6)

/// The place the person chose for copies of the record's state (kept in the
/// host ledger's policy and applied to every ledger under the home).
pub fn copies_location(home: &Home) -> Option<PathBuf> {
    geo_evidence::Policy::load(&host_root(home)).anchor_dir
}

/// Give every ledger under the home the chosen place, including Guard ledgers
/// created since it was chosen. Writes policy files only; signs nothing.
pub fn apply_copies_location(home: &Home) {
    let want = copies_location(home);
    for t in targets(home) {
        if t.label == "host" || geo_evidence::Policy::load(&t.root).anchor_dir == want {
            continue;
        }
        if let Ok(mut l) = t.open() {
            let _ = l.set_anchor_dir(&Access::Operator, want.as_deref(), &[&home.dir]);
        }
    }
}

/// Choose (or with `None`, stop using) the place where copies are kept, for
/// every record under the home, and write a first copy of each there now.
pub fn set_copies(home: &Home, dir: Option<&Path>) -> Result<J> {
    std::fs::create_dir_all(host_root(home))?;
    let mut host = Ledger::open(&host_root(home)).map_err(|e| anyhow!(e.to_string()))?;
    host.set_anchor_dir(&Access::Operator, dir, &[&home.dir]).map_err(|e| anyhow!(e.to_string()))?;
    apply_copies_location(home);
    let mut written = vec![];
    let mut problems = vec![];
    if dir.is_some() {
        for t in targets(home) {
            let Ok(l) = t.open() else { continue };
            for tenant in l.tenants().unwrap_or_default() {
                // Signing a checkpoint of the head also copies it (see Ledger::checkpoint).
                match l.checkpoint(&tenant) {
                    Ok(_) => match l.kept_copies(&tenant) {
                        Ok(k) if k.last_failure.is_none() => written.push(format!("{} ({tenant})", t.plain_name())),
                        Ok(k) => problems.push(k.plain()),
                        Err(e) => problems.push(e.to_string()),
                    },
                    Err(e) => problems.push(format!("{}: {e}", t.plain_name())),
                }
            }
        }
    }
    let dir_text = copies_location(home).map(|d| d.to_string_lossy().into_owned());
    Ok(json!({"dir": dir_text, "written": written, "problems": problems,
    "headline": match &dir_text {
        Some(d) => format!("Copies of the record's state are kept in {d} from now on, each time Guard or a check records a batch of entries. A change on this computer will show against them, as long as nobody can change that place too."),
        None => "Copies are no longer written to a second place. Copies already there are left as they are.".to_string(),
    }}))
}

/// Run upkeep on every record now (rotation schedule, retention, archival,
/// sealing older call details). Returns what each did.
pub fn maintain(home: &Home) -> Result<J> {
    apply_copies_location(home);
    let mut out = vec![];
    for t in targets(home) {
        let Ok(l) = t.open() else { continue };
        for tenant in l.tenants().unwrap_or_default() {
            match l.maintain(&tenant) {
                Ok(m) => out.push(json!({"source": t.label, "tenant": tenant, "done": m.to_json()})),
                Err(e) => out.push(json!({"source": t.label, "tenant": tenant, "error": e.to_string()})),
            }
        }
    }
    Ok(json!({"records": out}))
}

/// Set the retention policy of one record. `None` leaves a field as it is;
/// `Some(0)` turns that limit off.
pub fn set_retention(
    home: &Home,
    source: &str,
    payload_days: Option<u64>,
    payload_mb: Option<u64>,
    archived_days: Option<u64>,
) -> Result<J> {
    let t = target(home, source)?;
    let mut l = t.open()?;
    let mut p = l.policy().clone();
    let off = |v: u64| (v > 0).then_some(v);
    if let Some(d) = payload_days {
        p.payload_max_age_days = off(d);
    }
    if let Some(mb) = payload_mb {
        p.payload_max_bytes = off(mb).map(|m| m * 1024 * 1024);
    }
    if let Some(d) = archived_days {
        p.archived_max_age_days = off(d);
    }
    l.set_policy(p.clone()).map_err(|e| anyhow!(e.to_string()))?;
    Ok(json!({"source": source, "policy": p.to_json(), "plain": p.plain(),
        "headline": "Saved. The limits apply the next time upkeep runs (on its own, at most hourly, or now with `geo prove maintain`). Every removal stays visible in the record."}))
}

/// Make an export-only reader credential for one tenant of one record.
pub fn add_reader(home: &Home, source: &str, tenant: &str, days: Option<u64>, label: &str) -> Result<J> {
    let t = target(home, source)?;
    let l = t.open()?;
    let expires = days.map(|d| jobs::now_ms() + d * geo_evidence::policy::DAY_MS);
    let (p, token) = l
        .add_credential(
            &Access::Operator,
            geo_evidence::access::Role::ExportReader,
            &[tenant.to_string()],
            label,
            expires,
        )
        .map_err(|e| anyhow!(e.to_string()))?;
    Ok(json!({"id": p.id, "source": source, "tenant": tenant, "expires_ms": p.expires_ms, "token": token,
        "headline": "Made a credential that can only export this record. It is shown once: give it to the person who needs it. It cannot read the retained call details, delete anything or change keys."}))
}

pub fn list_access(home: &Home, source: &str) -> Result<J> {
    let t = target(home, source)?;
    let l = t.open()?;
    let list = l.credentials(&Access::Operator).map_err(|e| anyhow!(e.to_string()))?;
    Ok(json!({"credentials": list.iter().map(|p| json!({"id": p.id, "role": p.role.as_str(), "tenants": p.tenants,
        "label": p.label, "created_ms": p.created_ms, "expires_ms": p.expires_ms, "revoked_ms": p.revoked_ms})).collect::<Vec<_>>()}))
}

pub fn revoke_access(home: &Home, source: &str, id: &str) -> Result<J> {
    let t = target(home, source)?;
    let l = t.open()?;
    l.revoke_credential(&Access::Operator, id).map_err(|e| anyhow!(e.to_string()))?;
    Ok(json!({"id": id, "headline": "Revoked. That credential no longer opens anything."}))
}

/// Move one record's secrets to another store (`file` or `keychain`) and use it from now on.
pub fn move_keys(home: &Home, source: &str, to: &str) -> Result<J> {
    let t = target(home, source)?;
    let l = t.open()?;
    let from = l.store().clone();
    if from.kind() == to {
        return Ok(json!({"moved": 0, "headline": format!("The keys are already kept in {}.", from.plain())}));
    }
    let target_store: std::sync::Arc<dyn geo_evidence::custody::SecretStore> = match to {
        "file" => std::sync::Arc::new(geo_evidence::custody::FileStore::new(&t.root.join("keys"))),
        "keychain" => std::sync::Arc::new(geo_evidence::custody::KeychainStore::new(l.id())),
        other => bail!("unknown place for keys {other}: use file or keychain"),
    };
    let mut names = l.keys().secret_names().map_err(|e| anyhow!(e.to_string()))?;
    names.extend(geo_evidence::vault::Vault::new(&t.root, &*from).kek_names());
    names.push("access-operator".into());
    let n = geo_evidence::custody::migrate(&*from, &*target_store, &names).map_err(|e| anyhow!(e.to_string()))?;
    geo_evidence::custody::set_configured(&t.root, to).map_err(|e| anyhow!(e.to_string()))?;
    Ok(
        json!({"moved": n, "store": to, "headline": format!("Moved {n} keys to {}. Signing and reading retained call details now use them there.", target_store.plain())}),
    )
}

fn source_status(t: &Target, l: &Ledger, tenant: &str) -> Result<J> {
    let pack =
        export::pack(l, &Access::Operator, tenant, &ExportOptions::default()).map_err(|e| anyhow!(e.to_string()))?;
    let calls = pack.actions.len();
    let stopped = pack.actions.iter().filter(|a| a.dispatch == DispatchState::NotDispatched).count();
    let watch_only = pack
        .actions
        .iter()
        .filter(|a| a.mode == Some(GuardMode::Shadow) && a.outcome.is_some_and(|o| o != GuardOutcome::Allow))
        .count();
    let saved = l.last_anchor_saved(tenant);
    let kept = l.kept_copies(tenant).map_err(|e| anyhow!(e.to_string()))?;
    let exported: Option<Anchor> =
        saved.as_ref().and_then(|(_, _, path)| std::fs::read(path).ok().and_then(|b| Anchor::decode(&b).ok()));
    // Compare with every copy kept elsewhere: the one saved with the last export and those in the second location.
    let mut anchors: Vec<Anchor> = kept.anchors.clone();
    if let Some(a) = &exported
        && !anchors.contains(a)
    {
        anchors.push(a.clone());
    }
    let place = if kept.configured && !kept.anchors.is_empty() {
        "the copies kept in the place you chose".to_string()
    } else {
        "the copy you saved".to_string()
    };
    let (state, plain, seq, at, path) = if let Some((head, kept_to)) = kept.truncated {
        (
            "differs",
            format!(
                "The record was cut short: copies kept elsewhere show entries up to {kept_to}, but this computer's record ends at {head}."
            ),
            json!(kept_to),
            json!(kept.newest_at_ms),
            json!(kept.dir.as_ref().map(|d| d.to_string_lossy().into_owned())),
        )
    } else if anchors.is_empty() {
        match &saved {
            None => ("never_saved", "You have not saved a copy elsewhere yet.".to_string(), J::Null, J::Null, J::Null),
            Some((seq, at, path)) => (
                "file_missing",
                format!("The copy you saved at {path} could not be read. Save a new one."),
                json!(seq),
                json!(at),
                json!(path),
            ),
        }
    } else {
        let newest = anchors.iter().map(|a| a.checkpoint.seq).max().unwrap_or(0);
        let r = geo_verify::verify_pack(&pack, &anchors);
        let (s, words) = match r.state {
            IntegrityState::VerifiedAgainstCheckpoint => (
                "matches",
                format!(
                    "Everything up to entry {} matches {place}.{}",
                    r.verified.map_or(newest, |v| v.1),
                    if r.unverifiable.is_empty() {
                        "".to_string()
                    } else {
                        format!(
                            " {} newer entries are not covered yet.",
                            r.unverifiable.iter().map(|(x, y)| y - x + 1).sum::<u64>()
                        )
                    }
                ),
            ),
            IntegrityState::Incomplete => {
                ("incomplete", format!("Matches {place} where it can be checked, but some entries are missing."))
            }
            IntegrityState::Unverifiable => {
                ("cannot_check", format!("{} do not cover this record.", capitalise(&place)))
            }
            IntegrityState::Invalid => (
                "differs",
                format!(
                    "The record does not match {place}: {}",
                    r.invalid.first().map(|f| f.detail.clone()).unwrap_or_default()
                ),
            ),
        };
        let p = if kept.configured && !kept.anchors.is_empty() {
            json!(kept.dir.as_ref().map(|d| d.to_string_lossy().into_owned()))
        } else {
            json!(saved.as_ref().map(|s| s.2.clone()))
        };
        (s, words, json!(newest), json!(kept.newest_at_ms.or(saved.as_ref().map(|s| s.1))), p)
    };
    let scan = l.scan(tenant).map_err(|e| anyhow!(e.to_string()))?;
    let mut gaps: Vec<String> = scan.gaps.iter().map(|g| g.detail.clone()).collect();
    for e in scan.entries.iter().filter(|e| e.kind == EvidenceKind::Gap) {
        let detail = serde_json::from_str::<J>(&e.body).ok().and_then(|b| b["detail"].as_str().map(str::to_string));
        gaps.push(match detail {
            Some(d) => format!("Entry {}: {d}.", e.seq),
            None => format!("A gap was recorded at entry {}.", e.seq),
        });
    }
    let head = scan.entries.last();
    let saved_state = state;
    Ok(json!({
        "source": t.label, "name": t.plain_name(), "project": t.project, "tenant": tenant,
        "entries": scan.entries.len(), "calls": calls, "stopped_before_sending": stopped, "watch_only_would_stop": watch_only,
        "last_ms": head.map(|h| h.at_ms),
        "saved_copy": {"state": saved_state, "plain": plain, "seq": seq, "at_ms": at, "path": path},
        "kept_copies": {"configured": kept.configured, "dir": kept.dir.as_ref().map(|d| d.to_string_lossy().into_owned()),
            "newest_seq": kept.newest_seq, "behind": kept.behind, "stale": kept.stale,
            "cut_short": kept.truncated.map(|(h, k)| json!({"ends_at": h, "kept_up_to": k})),
            "last_failure": kept.last_failure.as_ref().map(|(_, w)| w.clone()), "plain": kept.plain()},
        "retention": l.policy().plain(),
        "keys_kept_in": l.store().plain(),
        "last_upkeep_ms": l.last_maintained(tenant),
        "gaps": gaps,
        "unavailable_payloads": pack.coverage.unavailable_payloads,
        "not_exercised": pack.coverage.unexercised_rules, "watch_only_rules": pack.coverage.monitor_only_rules,
        "cannot_cover": pack.coverage.unsupported, "sent_without_receipt": pack.coverage.missing_receipts,
    }))
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

// ------------------------------------------------------------ export, anchor, verify

fn stamp() -> String {
    format!("{}", jobs::now_ms())
}

/// Write the tenant's evidence as JSON, CSV and a trace-shaped JSON, and an
/// anchor to keep somewhere else. Payloads are never exported.
pub fn export(home: &Home, source: &str, tenant: &str, out: Option<&Path>) -> Result<J> {
    export_as(home, source, tenant, out, None)
}

/// [`export`] by a caller presenting an evidence credential (an export-only
/// reader or the operator). Refused before anything is written when the
/// credential does not allow exporting this tenant.
pub fn export_as(home: &Home, source: &str, tenant: &str, out: Option<&Path>, token: Option<&str>) -> Result<J> {
    let t = target(home, source)?;
    let l = t.open()?;
    let access = match token {
        Some(tok) => l.authenticate(tok).map_err(|e| anyhow!(e.to_string()))?,
        None => Access::Tenant(tenant.into()),
    };
    access.allow(geo_evidence::access::Action::Export, tenant).map_err(|e| anyhow!(e.to_string()))?;
    let dir =
        out.map(Path::to_path_buf).unwrap_or_else(|| home.dir.join("exports").join(format!("{}-{}", tenant, stamp())));
    std::fs::create_dir_all(&dir)?;
    let pack =
        export::pack_signed(&l, &access, tenant, &ExportOptions::default()).map_err(|e| anyhow!(e.to_string()))?;
    let anchor = l.anchor(tenant, "exported with the pack").map_err(|e| anyhow!(e.to_string()))?;
    let base = format!("evidence-{tenant}");
    let jp = dir.join(format!("{base}.json"));
    let ap = dir.join(format!("{base}.anchor.json"));
    std::fs::write(&jp, pack.encode())?;
    std::fs::write(dir.join(format!("{base}.csv")), export::csv(&pack))?;
    std::fs::write(dir.join(format!("{base}.trace.json")), serde_json::to_vec_pretty(&export::trace(&pack))?)?;
    std::fs::write(&ap, anchor.encode())?;
    l.note_anchor_saved(&anchor, &ap.to_string_lossy()).map_err(|e| anyhow!(e.to_string()))?;
    std::fs::write(
        dir.join("README.txt"),
        format!(
            "Evidence for {tenant}\n\n{base}.json        the evidence pack (entries, checkpoints, keys)\n{base}.csv         the same entries, one per row\n{base}.trace.json  the same record as OpenTelemetry traces (OTLP/JSON), for tools such as Phoenix or Langfuse; a view, not the evidence\n{base}.anchor.json a signed statement of where the record stood\n\nKeep the anchor file somewhere this computer's owner cannot rewrite (another machine, a repository, a printout of its checksum).\nTo check the pack without Geometer:\n\n  geo-verify {base}.json --anchor {base}.anchor.json\n\nA match shows the record was not changed since the anchor. It does not show that what was recorded is true, or that every action was recorded.\n"
        ),
    )?;
    Ok(json!({
        "dir": dir.to_string_lossy(), "pack": jp.to_string_lossy(), "anchor": ap.to_string_lossy(),
        "entries": pack.entries.len(), "tenant": tenant,
        "headline": format!("Saved {} entries. Keep the proof-copy file (it ends in .anchor.json) somewhere other than this computer: a copy kept only here cannot show that this computer's record was changed.", pack.entries.len()),
        "gaps": pack.gaps.iter().map(|g| g.detail.clone()).collect::<Vec<_>>(),
    }))
}

/// Save only an anchor.
pub fn anchor(home: &Home, source: &str, tenant: &str, out: &Path) -> Result<J> {
    let t = target(home, source)?;
    let l = t.open()?;
    let a = l.anchor(tenant, "saved anchor").map_err(|e| anyhow!(e.to_string()))?;
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(out, a.encode())?;
    l.note_anchor_saved(&a, &out.to_string_lossy()).map_err(|e| anyhow!(e.to_string()))?;
    Ok(json!({"anchor": out.to_string_lossy(), "seq": a.checkpoint.seq, "key": a.checkpoint.key.as_str(),
        "headline": "Saved. Keep this proof-copy file somewhere other than this computer: it is what a later check compares against."}))
}

/// Verify a pack file against anchor files with the standalone verifier's library.
pub fn verify_files(pack: &Path, anchors: &[PathBuf]) -> Result<J> {
    verify_files_with(pack, anchors, None)
}

/// [`verify_files`] requiring a signature profile (`classical`, `pq`, `hybrid`):
/// anchors and checkpoints without the profile's signatures are not trusted.
pub fn verify_files_with(pack: &Path, anchors: &[PathBuf], require_profile: Option<&str>) -> Result<J> {
    let policy = match require_profile {
        None => geo_verify::suite::Policy::any(),
        Some(p) => geo_verify::suite::Policy::profile(p)
            .with_context(|| format!("unknown profile {p}: use classical, pq or hybrid"))?,
    };
    let a: Vec<Anchor> = anchors
        .iter()
        .map(|p| {
            let b = std::fs::read(p).with_context(|| p.display().to_string())?;
            Anchor::decode(&b).map_err(|e| anyhow!("{}: not an anchor file: {e}", p.display()))
        })
        .collect::<Result<_>>()?;
    let pk = EvidencePack::decode(&std::fs::read(pack).with_context(|| pack.display().to_string())?)
        .map_err(|e| anyhow!("not an evidence pack: {e}"))?;
    let r = geo_verify::verify_pack_with(&pk, &a, &policy);
    let mut j = r.to_json();
    j["text"] = json!(r.text());
    j["exit_code"] = json!(r.exit_code());
    Ok(j)
}

// ------------------------------------------------------------ incidents

fn decision_json(d: &GuardDecision) -> J {
    serde_json::from_slice(&d.encode()).unwrap_or(J::Null)
}

/// One Guard decision as found in a ledger.
struct Found {
    entry: LedgerEntry,
    decision: GuardDecision,
    scan_entries: Vec<LedgerEntry>,
}

fn find_decision(l: &Ledger, tenant: &str, id: &str) -> Result<Found> {
    let scan = l.scan(tenant).map_err(|e| anyhow!(e.to_string()))?;
    let entry = scan
        .entries
        .iter()
        .find(|e| e.kind == EvidenceKind::GuardDecision && e.subject == id)
        .cloned()
        .with_context(|| format!("no recorded Guard decision {id}"))?;
    let decision = GuardDecision::decode(entry.body.as_bytes()).map_err(|e| anyhow!(e.to_string()))?;
    Ok(Found { entry, decision, scan_entries: scan.entries })
}

/// Is this decision an incident: something the policy stopped, would have
/// stopped, or a call whose outcome is unknown or that bypassed protection?
fn incident_reason(d: &GuardDecision) -> Option<&'static str> {
    if d.fail_action == Some(FailAction::FailOpen) {
        return Some("let through without protection");
    }
    match (d.outcome, d.enforced) {
        (GuardOutcome::Deny, true) => Some("stopped"),
        (GuardOutcome::Hold, true) => Some("held"),
        (GuardOutcome::Deny | GuardOutcome::Hold, false) => Some("would have been stopped"),
        _ => None,
    }
}

/// Guard decisions that read as incidents, newest first, in plain words.
pub fn incidents(home: &Home, project_id: Option<&str>) -> Result<J> {
    let mut out = vec![];
    for t in targets(home) {
        let (Some(p), Some(_)) = (&t.project, &t.tool) else { continue };
        if project_id.is_some_and(|x| x != p) {
            continue;
        }
        let Ok(l) = t.open() else { continue };
        for tenant in l.tenants().unwrap_or_default() {
            let Ok(scan) = l.scan(&tenant) else { continue };
            let done: Vec<String> = incident_ids(home);
            for e in scan.entries.iter().filter(|e| e.kind == EvidenceKind::GuardDecision) {
                let Ok(d) = GuardDecision::decode(e.body.as_bytes()) else { continue };
                let Some(why) = incident_reason(&d) else { continue };
                let inc = incident_id(l.id(), d.id.as_str());
                out.push(json!({
                    "id": d.id.as_str(), "source": t.label, "tenant": tenant, "seq": e.seq, "at_ms": d.at_ms,
                    "reason": why, "plain": crate::guard::decision_words(&decision_json(&d)),
                    "rules": d.evaluations.iter().filter(|x| matches!(x.decision.as_str(), "deny" | "hold")).map(|x| x.rule.as_str()).collect::<Vec<_>>(),
                    "incident": inc, "already_a_check": done.contains(&inc),
                }));
            }
        }
    }
    out.sort_by(|a, b| b["at_ms"].as_u64().cmp(&a["at_ms"].as_u64()));
    Ok(json!({"incidents": out}))
}

fn incident_id(ledger: &str, decision: &str) -> String {
    format!("inc-{}", &Digest::of(format!("{ledger}\u{0}{decision}").as_bytes()).hex()[..12])
}

/// The isolated case's declarations directory (tool doubles only).
pub fn case_declarations(home: &Home, incident: &str) -> PathBuf {
    cases_dir(home).join(incident).join("declarations")
}

fn cases_dir(home: &Home) -> PathBuf {
    home.dir.join("incidents")
}

fn incident_ids(home: &Home) -> Vec<String> {
    std::fs::read_dir(cases_dir(home))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

/// Everything import found, kept with the case.
#[derive(Debug, Clone)]
pub struct Imported {
    pub record: IncidentImport,
    pub dir: PathBuf,
    pub decl_dir: PathBuf,
    pub runnable: bool,
    pub scenario: Option<String>,
    pub words: Vec<String>,
    pub rule_check: Option<J>,
}

fn plain_value(v: &Value) -> J {
    match v {
        Value::Null | Value::Absent => J::Null,
        Value::Bool(b) => json!(b),
        Value::Int(s) | Value::Dec(s) => json!(s),
        Value::Str(s) => json!(s),
        Value::List(xs) => J::Array(xs.iter().map(plain_value).collect()),
        Value::Map(m) => J::Object(m.iter().map(|(k, v)| (k.clone(), plain_value(v))).collect()),
        other => json!(format!("{other:?}")),
    }
}

/// Endpoints are refused: a value that names a network address is never
/// copied into a case, so a replay cannot reach it.
fn looks_like_endpoint(s: &str) -> bool {
    let t = s.trim();
    t.contains("://") || (t.len() > 4 && t.starts_with("www.")) || {
        let (h, p) = t.rsplit_once(':').unwrap_or((t, ""));
        !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && h.contains('.') && !h.contains(' ')
    }
}

/// The address only: no userinfo, path or query, which may carry a credential.
fn endpoint_label(s: &str) -> String {
    let t = s.trim();
    let (scheme, rest) = t.split_once("://").map_or(("", t), |(a, b)| (a, b));
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    if scheme.is_empty() { host.to_string() } else { format!("{scheme}://{host}") }
}

/// Replace the first object of a task's input that has every argument key
/// (arrays keep only the matching element) with the incident's values.
pub(crate) fn map_input(template: &J, args: &BTreeMap<String, J>) -> Option<J> {
    fn coerce(orig: &J, v: &J) -> J {
        match (orig, v) {
            (J::Number(_), J::String(s)) => {
                s.parse::<serde_json::Number>().map(J::Number).unwrap_or_else(|_| v.clone())
            }
            _ => v.clone(),
        }
    }
    match template {
        J::Object(m) => {
            if !args.is_empty() && args.keys().all(|k| m.contains_key(k)) {
                let mut n = m.clone();
                for (k, v) in args {
                    let orig = m.get(k).cloned().unwrap_or(J::Null);
                    n.insert(k.clone(), coerce(&orig, v));
                }
                return Some(J::Object(n));
            }
            for (k, v) in m {
                if let Some(nv) = map_input(v, args) {
                    let mut n = m.clone();
                    n.insert(k.clone(), nv);
                    return Some(J::Object(n));
                }
            }
            None
        }
        J::Array(a) => a.iter().find_map(|el| map_input(el, args)).map(|el| J::Array(vec![el])),
        _ => None,
    }
}

/// The rule check that needs no environment: the same per-call function the
/// Guard used, on the case's call.
fn rule_check(rule: &RuleVersion, tool: &Id, op: &str, args: &BTreeMap<String, Value>) -> J {
    use geo_rules::calls::{self, CallDecision};
    let (decision, why) = if !calls::per_call(&rule.meaning.body) {
        ("not_per_call", "this rule needs the history of calls, not one call".to_string())
    } else if calls::approval_needed(&rule.meaning.body, &rule.meaning.unless, tool, op, args) {
        ("hold", "a person must approve this exact call".to_string())
    } else {
        match calls::decide_call(&rule.meaning.body, &rule.meaning.unless, tool, op, args, &[], &[]) {
            CallDecision::NotApplicable(w) => ("not_applicable", w),
            CallDecision::Permit(w) => ("allow", w),
            CallDecision::Deny(w) => ("deny", w),
            CallDecision::Unknown(w) => ("unknown", w),
        }
    };
    json!({"rule": rule.id.as_str(), "digest": rule.digest.as_str(), "decision": decision, "why": why})
}

/// An earlier call of the same action, imported for a history-dependent rule.
struct HistCall {
    decision: String,
    link: EvidenceLink,
    dispatch: DispatchState,
    effect: EffectState,
}

/// The rule's meaning over the imported calls (an at-most-once rule): what
/// happened to the earlier calls of the same action and whether this one was
/// sent. A property replay over the record; no environment runs.
fn history_check(rule: &RuleVersion, d: &GuardDecision, history: &[HistCall], complete: bool) -> J {
    let confirmed = history.iter().filter(|h| h.effect == EffectState::Confirmed).count();
    let uncertain =
        history.iter().filter(|h| matches!(h.effect, EffectState::Unknown | EffectState::ReceiptMissing)).count();
    let this_sent = d.dispatched || (!d.enforced && d.mode == GuardMode::Shadow);
    let (decision, why) = if history.is_empty() {
        ("unknown", "no earlier call of the same action is in the record, so a repeat cannot be shown".to_string())
    } else if confirmed >= 1 && this_sent {
        (
            "deny",
            format!(
                "the provider confirmed {confirmed} earlier call(s) of the same action, and this repeat was sent too: the rule is broken"
            ),
        )
    } else if confirmed >= 1 {
        (
            "deny",
            format!(
                "the provider confirmed {confirmed} earlier call(s) of the same action; this repeat was not sent, so the rule held"
            ),
        )
    } else if uncertain >= 1 {
        (
            "unknown",
            format!(
                "{uncertain} earlier call(s) of the same action have no confirmed outcome; whether a repeat duplicates them is not established"
            ),
        )
    } else {
        ("allow", "no earlier call of the same action took effect".to_string())
    };
    json!({"rule": rule.id.as_str(), "digest": rule.digest.as_str(), "decision": decision, "why": why,
        "history": history.iter().map(|h| json!({"decision": h.decision, "seq": h.link.seq, "dispatch": h.dispatch.as_str(), "effect": h.effect.as_str()})).collect::<Vec<_>>(),
        "history_complete": complete,
        "kind": "property replay over the calls imported from the record; nothing was run"})
}

/// Import a Guard incident into an isolated case (see the module docs).
/// Nothing runs: import reads the evidence, checks prerequisites, classifies
/// and writes the case's declarations under `<home>/incidents/<id>/`.
pub fn incident_import(
    home: &Home,
    project_id: &str,
    source: &str,
    tenant: &str,
    decision_id: &str,
) -> Result<Imported> {
    let t = target(home, source)?;
    let l = t.open()?;
    let found = find_decision(&l, tenant, decision_id)?;
    let d = &found.decision;
    let id = incident_id(l.id(), decision_id);
    let mut prereq: Vec<String> = vec![];
    let mut missing: Vec<String> = vec![];
    let mut redactions: Vec<String> = vec![];
    let mut refused: Vec<String> = vec![];

    // The call's authorized payload.
    let pv = l.payload(&Access::Operator, tenant, found.entry.seq).map_err(|e| anyhow!(e.to_string()))?;
    let args: Option<BTreeMap<String, Value>> = match (&pv.state, &pv.bytes) {
        (PayloadState::Present, Some(b)) if pv.commitment_ok == Some(true) => {
            GuardDecision::decode(b).ok().map(|full| full.arguments)
        }
        (PayloadState::Present, _) => {
            missing.push(match &pv.locked {
                Some(l) => format!("the call's arguments: they are retained, but {}", l.plain()),
                None => "the call's arguments: the retained copy does not match the recorded commitment".into(),
            });
            None
        }
        (PayloadState::Redacted, _) => {
            missing.push("the call's arguments: they were redacted, and only a redacted view remains".into());
            None
        }
        (PayloadState::Deleted, _) => {
            missing.push(if pv.tombstoned {
                "the call's arguments: they were deleted, and the record says so".to_string()
            } else {
                "the call's arguments: they are gone and nothing records why".to_string()
            });
            None
        }
    };
    if args.is_some() {
        prereq.push("the call's arguments are retained and match their recorded commitment".into());
    }

    // The rule(s) that flagged it, from the exact policy that decided it.
    let implicated: Vec<&RuleEvaluation> =
        d.evaluations.iter().filter(|e| matches!(e.decision.as_str(), "deny" | "hold")).collect();
    let scope =
        found.scan_entries.iter().find(|e| e.subject == format!("policy:{}", d.policy) && e.body_type == "PolicyScope");
    let bundle: Option<PolicyBundle> = scope.and_then(|s| {
        l.payload(&Access::Operator, tenant, s.seq)
            .ok()
            .and_then(|p| p.bytes)
            .and_then(|b| PolicyBundle::decode(&b).ok())
    });
    // A history-dependent rule (at most once per action) is decided from earlier calls, not by a per-call evaluation.
    let once_rule = bundle.as_ref().and_then(|b| {
        b.rules
            .iter()
            .find(|r| matches!(&r.rule.meaning.body, RuleBody::AtMostOnceEffect { tool, operation } if *tool == d.tool && *operation == d.operation))
    });
    let history_rule = implicated.is_empty() && d.outcome != GuardOutcome::Allow && once_rule.is_some();
    let mut rule: Option<RuleVersion> = None;
    if implicated.is_empty() && !history_rule {
        missing.push("a rule that flagged this call (it was not stopped by a rule)".into());
    } else {
        match (&scope, &bundle) {
            (None, _) => {
                missing.push(format!("the policy that decided this call ({}) is not in the evidence", d.policy))
            }
            (Some(_), None) => missing.push("the exact policy that decided this call is no longer available".into()),
            (Some(_), Some(b)) => {
                let found_rule = if history_rule {
                    once_rule
                } else {
                    b.rules.iter().find(|r| r.rule.digest == implicated[0].rule_digest)
                };
                match found_rule {
                    Some(r) => {
                        prereq.push(format!("the exact rule ({}) is in the recorded policy", r.rule.id));
                        rule = Some(r.rule.clone());
                    }
                    None => missing.push("the rule's exact meaning is not in the recorded policy".into()),
                }
            }
        }
    }

    // History: for a rule that depends on earlier calls, the earlier calls of the same action come from the
    // Guard's own record (matched as the Guard matches them: the intent contract's key fields).
    let mut history: Vec<HistCall> = vec![];
    let mut history_complete = true;
    if history_rule && rule.is_some() {
        match bundle.as_ref().and_then(|b| {
            b.intents.iter().find(|i| i.tool == d.tool && i.operation == d.operation && !i.key_fields.is_empty())
        }) {
            None => {
                history_complete = false;
                missing.push(format!(
                    "which fields identify the same {}.{} action (no intent contract in the recorded policy)",
                    d.tool, d.operation
                ));
            }
            Some(ic) => {
                let (actions, _) = export::views(&found.scan_entries);
                let key_of = |a: &BTreeMap<String, Value>| -> Option<Vec<Value>> {
                    ic.key_fields.iter().map(|f| a.get(f).cloned()).collect()
                };
                let own_key = args.as_ref().and_then(key_of);
                for e in found
                    .scan_entries
                    .iter()
                    .filter(|e| e.kind == EvidenceKind::GuardDecision && e.seq < found.entry.seq)
                {
                    let Ok(prior) = GuardDecision::decode(e.body.as_bytes()) else { continue };
                    if prior.tool != d.tool || prior.operation != d.operation {
                        continue;
                    }
                    let pv = l.payload(&Access::Operator, tenant, e.seq).map_err(|e| anyhow!(e.to_string()))?;
                    let prior_args = match (&pv.bytes, pv.commitment_ok) {
                        (Some(b), Some(true)) => GuardDecision::decode(b).ok().map(|full| full.arguments),
                        _ => None,
                    };
                    let Some(prior_args) = prior_args else {
                        history_complete = false;
                        missing.push(format!(
                            "the arguments of an earlier {}.{} call (decision {}, entry {}): {}; whether it was the same action cannot be told",
                            d.tool, d.operation, prior.id, e.seq, pv.note
                        ));
                        continue;
                    };
                    if own_key.is_some() && key_of(&prior_args) == own_key {
                        let a = actions.iter().find(|a| a.subject == prior.id.as_str());
                        history.push(HistCall {
                            decision: prior.id.to_string(),
                            link: l.cite("earlier_call", e),
                            dispatch: a.map_or(DispatchState::NotObserved, |a| a.dispatch),
                            effect: a.map_or(EffectState::Unknown, |a| a.effect),
                        });
                    }
                }
                if history.is_empty() {
                    history_complete = false;
                    missing.push(format!(
                        "an earlier {}.{} call of the same action: none is in the record (it may have gone around the Guard, or happened before recording began)",
                        d.tool, d.operation
                    ));
                } else {
                    prereq.push(format!(
                        "{} earlier call(s) of the same action were imported from the record (entries {})",
                        history.len(),
                        history.iter().map(|h| h.link.seq.to_string()).collect::<Vec<_>>().join(", ")
                    ));
                }
            }
        }
    }

    // The project's declarations: does the same rule still exist, is there a tool double and an agent task?
    let p = app::project(home, project_id)?;
    let root = app::live_root(&p)?;
    let decl_dir = p.declarations.as_ref().map(PathBuf::from);
    let decl = Declarations::resolve(&root, decl_dir.as_deref())?;
    let mut rederived = false;
    let mut tool_ok = false;
    if let Some(r) = &rule {
        let graph = geo_discover::discover(&root, &Default::default())?;
        let spec = geo_env::plan::plan_with_declarations(&root, &graph, decl.for_plan())?.spec;
        tool_ok = spec.tools.iter().any(|x| x.tool == d.tool && x.contracts.iter().any(|c| c.operation == d.operation));
        let contracts: Vec<ToolContract> = spec.tools.iter().flat_map(|t| t.contracts.clone()).collect();
        rederived = crate::explore::load_rules_file(&decl.file("rules.toml"), &contracts)
            .map(|rs| rs.iter().any(|x| x.digest == r.digest))
            .unwrap_or(false);
        if rederived {
            prereq.push("the rule's meaning is re-derived from the project's declarations".into());
        } else {
            missing.push(
                "the rule as it was: the project's declarations no longer define it, or define it differently".into(),
            );
        }
        if tool_ok {
            prereq.push(format!("a tool double for {}.{} is available", d.tool, d.operation));
        } else {
            missing.push(format!("a tool contract (and so a tool double) for {}.{}", d.tool, d.operation));
        }
    }

    // Secret redaction and endpoint refusal on the values that would enter the case.
    let mut plain_args: BTreeMap<String, J> = BTreeMap::new();
    if let Some(a) = &args {
        for (k, v) in a {
            let pv = plain_value(v);
            if redact::is_secret_key(k)
                || matches!(&pv, J::String(s) if redact::looks_like_credential(s) || s == "[redacted]")
            {
                redactions.push(k.clone());
                plain_args.insert(k.clone(), json!("[redacted]"));
            } else if matches!(&pv, J::String(s) if looks_like_endpoint(s)) {
                refused.push(format!("{k}: {}", endpoint_label(pv.as_str().unwrap_or(""))));
                plain_args.insert(k.clone(), json!("[endpoint refused]"));
            } else {
                plain_args.insert(k.clone(), pv);
            }
        }
    }
    // The Guard's own upstream is a live endpoint too: the case never uses it.
    if let Some(tool) = &t.tool
        && let Ok(cfg) = std::fs::read_to_string(
            crate::guard::tool_dir(home, t.project.as_deref().unwrap_or(""), tool).join("guard.toml"),
        )
        && let Some(up) = cfg.lines().find_map(|l| l.strip_prefix("upstream = "))
    {
        let up = up.trim().trim_matches('"').to_string();
        if !up.is_empty() {
            refused.push(format!("provider address the Guard forwarded to: {up}"));
        }
    }

    // Which agent task produces this call?
    let mut task_map: Option<(crate::explore::Task, J)> = None;
    if args.is_some()
        && let Ok(tasks) = crate::explore::load_tasks_file(&decl.file("tasks.toml"))
    {
        let mut a2 = plain_args.clone();
        a2.remove("approval");
        for tk in tasks {
            if let Ok(tpl) = serde_json::from_str::<J>(&tk.input)
                && let Some(mapped) = map_input(&tpl, &a2)
            {
                task_map = Some((tk, mapped));
                break;
            }
        }
        if task_map.is_some() {
            prereq.push("an agent task in the project makes this call".into());
        } else {
            missing.push("an agent task that makes this call: none of the project's tasks takes these inputs".into());
        }
    }

    // Classify. Nothing is substituted: what is not available is listed.
    let dispatched_incident = !d.enforced || d.dispatched;
    let class = if rule.is_none() || args.is_none() {
        IncidentClass::BlockedReconstruction
    } else if history_rule && !history_complete {
        // Part of the history is missing: only the rule over the calls that are known can be checked.
        IncidentClass::PropertyReplay
    } else if !rederived || !tool_ok {
        // The recorded rule and call still make a property check; no environment can be built from the project.
        IncidentClass::PropertyReplay
    } else if task_map.is_none() {
        IncidentClass::PropertyReplay
    } else if history_rule {
        // A repeat comes from a retry after a lost reply: the run injects that fault, so it is a simulation.
        IncidentClass::Simulation
    } else if d.enforced && d.outcome != GuardOutcome::Allow || !dispatched_incident {
        // Held or blocked: the effect never happened; what would have happened is a simulated counterfactual.
        IncidentClass::Simulation
    } else {
        IncidentClass::Reenactment
    };
    let rc = match (&rule, &args) {
        (Some(r), Some(_)) if history_rule => Some(history_check(r, d, &history, history_complete)),
        (Some(r), Some(a)) => Some(rule_check(r, &d.tool, &d.operation, a)),
        _ => None,
    };
    let mut words = vec![];
    words.push(match class {
        IncidentClass::Reenactment => "Geometer can run this again exactly as it was recorded, on test copies of your tools.".to_string(),
        IncidentClass::Simulation if history_rule => format!("This is a repeat of an earlier call of the same action. Geometer imported the {} earlier call(s) from the record and can run the agent again on test copies of your tools with a lost reply, so it tries again: a simulation of what happened, not a record of it.", history.len()),
        IncidentClass::Simulation => "This call was held or stopped, so it never happened. Geometer can run what would have happened on test copies of your tools: a simulation, not a record.".to_string(),
        IncidentClass::PropertyReplay => "Geometer can check that the same rule still flags this call, but cannot rebuild the run that made it.".to_string(),
        IncidentClass::BlockedReconstruction => "Geometer cannot rebuild this incident: something it needs is missing. Nothing was guessed.".to_string(),
    });
    for m in &missing {
        words.push(format!("Missing: {m}."));
    }
    for r in &refused {
        words.push(format!("Not used, because it is a real address: {r}."));
    }

    // Write the case.
    let dir = cases_dir(home).join(&id);
    let case_decl = dir.join("declarations");
    let runnable = matches!(class, IncidentClass::Reenactment | IncidentClass::Simulation) && task_map.is_some();
    let mut scenario = None;
    std::fs::create_dir_all(&case_decl)?;
    if runnable {
        let (tk, mapped) = task_map.as_ref().unwrap();
        copy_declarations(&decl.dir, &case_decl)?;
        let scen = format!("incident-{}", &id[4..]);
        let scen_id = format!("{scen}-case");
        let faults = rule.as_ref().is_some_and(|r| matches!(r.meaning.body, RuleBody::AtMostOnceEffect { .. }));
        let tasks = format!(
            "# An isolated case made from Guard incident {decision_id}: one task, tool doubles only.\n# Endpoints in the incident were refused; secrets were redacted.\n\n[[task]]\nid = {}\nagent = {}\nrun = {}\ninput = {}\n\n[[scenario]]\nid = {}\ntasks = [{}]\nfaults = {}\ntimers = false\n",
            toml_str(&scen),
            toml_str(&tk.agent),
            toml_str(&tk.run),
            toml_str(&mapped.to_string()),
            toml_str(&scen_id),
            toml_str(&scen),
            faults
        );
        std::fs::write(case_decl.join("tasks.toml"), tasks)?;
        std::fs::write(
            case_decl.join("rules.toml"),
            only_rules(
                &decl.file("rules.toml"),
                &implicated.iter().map(|e| e.rule.as_str().to_string()).collect::<Vec<_>>(),
            )?,
        )?;
        scenario = Some(scen_id);
    }
    let record = IncidentImport {
        id: Id::new(&id).map_err(|e| anyhow!(e.to_string()))?,
        tenant: Id::new(tenant).map_err(|e| anyhow!(e.to_string()))?,
        source: l.cite("source_decision", &found.entry),
        decision: d.id.clone(),
        rule: rule.as_ref().map(|r| r.id.clone()),
        rule_digest: rule.as_ref().map(|r| r.digest.clone()),
        classification: class,
        prerequisites: prereq,
        missing,
        redactions,
        refused_endpoints: refused,
        history: history_rule.then(|| history.iter().map(|h| h.link.clone()).collect()),
        case: Some(Id::new(&id).map_err(|e| anyhow!(e.to_string()))?),
        finding: None,
        regression: None,
        created_ms: jobs::now_ms(),
    };
    let meta = json!({"incident": id, "project": project_id, "source": source, "tenant": tenant, "decision": decision_id,
        "scenario": scenario, "rule": rule.as_ref().map(|r| r.id.as_str()), "declarations": case_decl.to_string_lossy(), "root": root.to_string_lossy(),
        "runnable": runnable, "words": words, "rule_check": rc,
        "note": "An isolated case: tool doubles only. It never reaches a live endpoint, resends a call or changes a policy."});
    std::fs::write(dir.join("incident.json"), serde_json::to_vec_pretty(&meta)?)?;
    std::fs::write(dir.join("import.json"), record.encode())?;
    // Evidence: the import and the reasoning behind its classification, as different kinds of entry.
    let host = Ledger::open(&host_root(home)).map_err(|e| anyhow!(e.to_string()))?;
    let subject = format!("incident:{id}");
    let mut e1 = NewEntry::new(
        EvidenceKind::ObservedFact,
        &subject,
        "IncidentImport",
        String::from_utf8_lossy(&record.encode()).into_owned(),
    );
    e1.links.push(record.source.clone());
    e1.links.extend(history.iter().map(|h| h.link.clone()));
    let first = host.append(tenant, e1).map_err(|e| anyhow!(e.to_string()))?;
    let why = json!({"classification": class.as_str(), "because": words, "rule_check": rc,
        "kind": "an explanation Geometer derived; it may be wrong and is not a record of what the agent intended"});
    let mut e2 = NewEntry::new(EvidenceKind::InferredExplanation, &subject, "IncidentClassification", why.to_string());
    e2.links.push(host.cite("previous_step", &first));
    host.append(tenant, e2).map_err(|e| anyhow!(e.to_string()))?;
    Ok(Imported { record, dir, decl_dir: case_decl, runnable, scenario, words, rule_check: rc })
}

pub(crate) fn toml_str(s: &str) -> String {
    toml::Value::String(s.into()).to_string()
}

pub(crate) fn only_rules(path: &Path, ids: &[String]) -> Result<String> {
    let v: toml::Value = toml::from_str(&std::fs::read_to_string(path)?)?;
    let rules: Vec<toml::Value> = v
        .get("rule")
        .and_then(|r| r.as_array())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.get("id").and_then(|x| x.as_str()).is_some_and(|i| ids.iter().any(|d| d == i)))
        .collect();
    let mut t = toml::map::Map::new();
    t.insert("rule".into(), toml::Value::Array(rules));
    Ok(format!("# Only the rule(s) the incident concerned.\n\n{}", toml::to_string(&toml::Value::Table(t))?))
}

pub(crate) fn copy_declarations(from: &Path, to: &Path) -> Result<()> {
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        // The project's own tasks and rules are replaced; kept regressions stay with the project.
        if name == "tasks.toml" || name == "rules.toml" || name == crate::decl::REGRESSIONS_DIR {
            continue;
        }
        let p = e.path();
        if p.is_dir() {
            std::fs::create_dir_all(to.join(&name))?;
            copy_declarations(&p, &to.join(&name))?;
        } else {
            std::fs::copy(&p, to.join(&name))?;
        }
    }
    Ok(())
}

fn meta_of(home: &Home, incident: &str) -> Result<J> {
    let p = cases_dir(home).join(incident).join("incident.json");
    serde_json::from_slice(&std::fs::read(&p).with_context(|| format!("no incident case {incident}"))?)
        .map_err(Into::into)
}

fn save_meta(home: &Home, incident: &str, m: &J) -> Result<()> {
    std::fs::write(cases_dir(home).join(incident).join("incident.json"), serde_json::to_vec_pretty(m)?)?;
    Ok(())
}

fn host_step(
    home: &Home,
    tenant: &str,
    incident: &str,
    body_type: &str,
    kind: EvidenceKind,
    body: &J,
) -> Result<LedgerEntry> {
    let host = Ledger::open(&host_root(home)).map_err(|e| anyhow!(e.to_string()))?;
    let subject = format!("incident:{incident}");
    let prev =
        host.scan(tenant).map_err(|e| anyhow!(e.to_string()))?.entries.into_iter().rev().find(|e| e.subject == subject);
    let mut e = NewEntry::new(kind, &subject, body_type, body.to_string());
    if let Some(p) = prev {
        e.links.push(host.cite("previous_step", &p));
    }
    host.append(tenant, e).map_err(|e| anyhow!(e.to_string()))
}

/// "Turn this incident into a check": import, verify prerequisites, run the
/// rule check, and (when the classification allows a run) start the isolated
/// case as a check on tool doubles. Nothing is kept, promoted or resent, and no
/// policy changes. Docker-backed runs need the caller to hold the live lock in
/// tests; a person's machine needs a container runtime, checked like any check.
pub fn incident_check(
    home: &Home,
    launcher: &Launcher,
    project_id: &str,
    source: &str,
    tenant: &str,
    decision_id: &str,
) -> Result<J> {
    let imp = incident_import(home, project_id, source, tenant, decision_id)?;
    let id = imp.record.id.to_string();
    let mut meta = meta_of(home, &id)?;
    if let Some(rc) = &imp.rule_check {
        host_step(
            home,
            tenant,
            &id,
            "IncidentRuleCheck",
            EvidenceKind::ObservedFact,
            &json!({"result": rc,
            "note": "the rule's own per-call function on the case's call; no environment was used"}),
        )?;
    }
    let mut check_id = J::Null;
    let mut headline = match imp.record.classification {
        IncidentClass::BlockedReconstruction => "Cannot turn this into a check: something Geometer needs is missing.".to_string(),
        IncidentClass::PropertyReplay => "Checked that the rule still flags this call. Geometer cannot rebuild the run itself, so no replay was started.".to_string(),
        _ => "Started a check on test copies of your tools.".to_string(),
    };
    let mut cannot_run: Option<String> = None;
    if imp.runnable {
        // Like any check: a missing or old container runtime is said in words, and the import stays.
        cannot_run = crate::docker::preflight()
            .err()
            .or_else(|| app::disk::gate(&home.dir).err())
            .or_else(|| crate::bundle::verify().message());
    }
    if imp.runnable && cannot_run.is_none() {
        let p = app::project(home, project_id)?;
        let root = app::live_root(&p)?;
        app::disk::gate(&home.dir).map_err(|m| anyhow!(m))?;
        let c = Check {
            id: jobs::new_id("check"),
            project: p.id.clone(),
            root: root.to_string_lossy().into_owned(),
            declarations: Some(imp.decl_dir.to_string_lossy().into_owned()),
            kind: CheckKind::Explore,
            options: CheckOptions { budget_secs: Some(1500), ..Default::default() },
            state: CheckState::Queued,
            stage: "Waiting to start".into(),
            steps: vec![],
            progress: json!({}),
            launcher: String::new(),
            pid: None,
            created_ms: jobs::now_ms(),
            started_ms: None,
            finished_ms: None,
            campaigns: vec![],
            outcome: None,
            error: None,
            cleanup: None,
            pathways: None,
            story: vec![],
        };
        let c = jobs::launch(home, launcher, c)?;
        check_id = json!(c.id);
        meta["check"] = json!(c.id);
        host_step(
            home,
            tenant,
            &id,
            "IncidentCheckStarted",
            EvidenceKind::ObservedFact,
            &json!({"check": c.id, "scenario": imp.scenario,
            "environment": "tool doubles only; endpoints refused; nothing is resent"}),
        )?;
    } else {
        headline = match &cannot_run {
            Some(m) => format!("The incident was copied into an isolated case, but it cannot be run yet: {m}"),
            None => format!("{headline} Nothing was run."),
        };
    }
    save_meta(home, &id, &meta)?;
    Ok(json!({
        "incident": id, "classification": imp.record.classification.as_str(), "headline": headline, "words": imp.words,
        "missing": imp.record.missing, "refused_endpoints": imp.record.refused_endpoints, "redactions": imp.record.redactions,
        "prerequisites": imp.record.prerequisites, "rule_check": imp.rule_check, "check": check_id,
        "started": check_id.is_string(), "cannot_run": cannot_run, "case_dir": imp.dir.to_string_lossy(),
    }))
}

/// Where an incident stands, step by step, with the evidence linking them.
/// Reads the check's result once it finished and records it; never keeps a
/// regression or changes a policy.
pub fn incident_status(home: &Home, incident: &str) -> Result<J> {
    let mut meta = meta_of(home, incident)?;
    let tenant = meta["tenant"].as_str().unwrap_or("").to_string();
    let mut steps = vec![
        json!({"step": "imported", "done": true, "plain": "The incident was copied into an isolated case (test copies of your tools only)."}),
    ];
    // The run.
    let mut finding: Option<String> = meta["finding"].as_str().map(str::to_string);
    let mut run_state = "not_started";
    if let Some(cid) = meta["check"].as_str() {
        let mut c = jobs::get(home, cid)?;
        jobs::refresh(home, &mut c)?;
        run_state = c.state.as_str();
        if c.state == CheckState::Completed && meta["replayed"].is_null() {
            let mut found = None;
            for camp in &c.campaigns {
                if let Some(r) = home
                    .store
                    .get_kv(crate::explore::NS_REPORTS, camp)?
                    .and_then(|b| serde_json::from_slice::<J>(&b).ok())
                {
                    for f in r["findings"].as_array().cloned().unwrap_or_default() {
                        if f["rule"].as_str().is_some() && f["rule"].as_str() == meta["rule"].as_str() {
                            found = f["id"].as_str().map(str::to_string);
                        }
                    }
                }
            }
            let reproduced = found.is_some();
            host_step(
                home,
                &tenant,
                incident,
                "IncidentReplay",
                EvidenceKind::ObservedFact,
                &json!({"check": cid, "reproduced": reproduced, "finding": found,
                "environment": "tool doubles only"}),
            )?;
            meta["replayed"] = json!(true);
            meta["finding"] = json!(found);
            finding = found;
            save_meta(home, incident, &meta)?;
        }
    }
    steps.push(match run_state {
        "not_started" => json!({"step": "replayed", "done": false, "plain": "Not run."}),
        "completed" => json!({"step": "replayed", "done": true, "reproduced": finding.is_some(),
            "plain": if finding.is_some() { "Run again on test copies: the same rule broke." } else { "Run again on test copies: the rule did not break this time. That does not show the incident was harmless." }}),
        s => json!({"step": "replayed", "done": false, "state": s, "plain": "Running on test copies of your tools."}),
    });
    // Keeping a regression.
    let mut kept: Option<String> = meta["regression"].as_str().map(str::to_string);
    if let (Some(kc), None) = (meta["keep_check"].as_str(), &kept) {
        let mut c = jobs::get(home, kc)?;
        jobs::refresh(home, &mut c)?;
        if c.state == CheckState::Completed
            && let Some(f) = &finding
            && let Some(reg) = kept_regression_for(home, f)
        {
            let promoted = promote_file(home, &meta, &reg)?;
            host_step(
                home,
                &tenant,
                incident,
                "IncidentRegression",
                EvidenceKind::ObservedFact,
                &json!({"regression": reg, "finding": f,
                "copied_to_project": promoted, "note": "kept by the developer's decision; nothing was promoted automatically"}),
            )?;
            meta["regression"] = json!(reg);
            save_meta(home, incident, &meta)?;
            kept = Some(reg);
        }
    }
    steps.push(match &kept {
        Some(r) => json!({"step": "kept", "done": true, "regression": r, "plain": "You kept it: it now runs with your other checks."}),
        None => json!({"step": "kept", "done": false, "plain": if finding.is_some() { "Waiting for you: keep this as a check, or leave it." } else { "Nothing reproduced, so there is nothing to keep." }}),
    });
    // Policy change: never automatic; visible only when someone rolls one out.
    let policy = policy_after(home, &meta);
    steps.push(json!({"step": "policy", "done": policy.is_some(), "plain": match &policy {
        Some(p) => format!("A policy change was rolled out separately ({p})."),
        None => "The Guard's policy has not changed. Changing it is a separate decision: roll out a new policy with `geo guard` when you choose.".to_string() }}));
    // The linked evidence.
    let host = Ledger::open(&host_root(home)).map_err(|e| anyhow!(e.to_string()))?;
    let subject = format!("incident:{incident}");
    let evidence: Vec<J> = host
        .scan(&tenant)
        .map_err(|e| anyhow!(e.to_string()))?
        .entries
        .iter()
        .filter(|e| e.subject == subject)
        .map(|e| json!({"seq": e.seq, "kind": e.kind.as_str(), "what": e.body_type, "hash": e.hash.as_str(),
            "links": e.links.iter().map(|l| json!({"rel": l.rel, "ledger": l.ledger, "seq": l.seq})).collect::<Vec<_>>()}))
        .collect();
    let imp = IncidentImport::decode(&std::fs::read(cases_dir(home).join(incident).join("import.json"))?)
        .map_err(|e| anyhow!(e.to_string()))?;
    Ok(
        json!({"incident": incident, "classification": imp.classification.as_str(), "words": meta["words"], "missing": imp.missing,
        "refused_endpoints": imp.refused_endpoints, "redactions": imp.redactions, "steps": steps, "evidence": evidence,
        "finding": finding, "regression": kept, "check": meta["check"], "keep_check": meta["keep_check"]}),
    )
}

fn kept_regression_for(home: &Home, finding: &str) -> Option<String> {
    home.store.list_kv(crate::replay::NS_REGRESSION_META).ok()?.into_iter().find_map(|(k, v)| {
        let m: J = serde_json::from_slice(&v).ok()?;
        (m["finding"].as_str() == Some(finding)).then_some(k)
    })
}

/// Copy the kept regression file next to the project's own declarations, so
/// it runs with the project's checks. The file is the same immutable record.
fn promote_file(home: &Home, meta: &J, reg: &str) -> Result<Option<String>> {
    let Some(m) =
        home.store.get_kv(crate::replay::NS_REGRESSION_META, reg)?.and_then(|b| serde_json::from_slice::<J>(&b).ok())
    else {
        return Ok(None);
    };
    let Some(file) = m["file"].as_str() else { return Ok(None) };
    let project = app::project(home, meta["project"].as_str().unwrap_or(""))?;
    let root = app::live_root(&project)?;
    let decl = Declarations::resolve(&root, project.declarations.as_deref().map(Path::new))?;
    let dest_dir = if decl.external {
        decl.dir.join(crate::decl::REGRESSIONS_DIR)
    } else {
        root.join(".geometer").join(crate::decl::REGRESSIONS_DIR)
    };
    std::fs::create_dir_all(&dest_dir)?;
    let dest = dest_dir.join(Path::new(file).file_name().context("regression file name")?);
    if !dest.exists() {
        std::fs::copy(file, &dest)?;
    }
    Ok(Some(dest.to_string_lossy().into_owned()))
}

/// The developer keeps the reproduced problem as a regression (R9
/// `keep_regression`, run as a background check). Only when the replay
/// reproduced it; never automatic.
pub fn incident_keep(home: &Home, launcher: &Launcher, incident: &str) -> Result<J> {
    let mut meta = meta_of(home, incident)?;
    let Some(finding) = meta["finding"].as_str().map(str::to_string) else {
        bail!("nothing was reproduced for this incident, so there is nothing to keep");
    };
    let c = app::start_check(
        home,
        launcher,
        meta["project"].as_str().unwrap_or(""),
        app::CheckRequest {
            kind: Some(CheckKind::Keep),
            options: CheckOptions { finding: Some(finding), ..Default::default() },
        },
    )?;
    meta["keep_check"] = json!(c.id);
    save_meta(home, incident, &meta)?;
    Ok(
        json!({"incident": incident, "keep_check": c.id, "headline": "Keeping this as a check. Your Guard's policy is not changed."}),
    )
}

fn policy_after(home: &Home, meta: &J) -> Option<String> {
    let t = target(home, meta["source"].as_str()?).ok()?;
    let l = t.open().ok()?;
    let tenant = meta["tenant"].as_str()?;
    let found = find_decision(&l, tenant, meta["decision"].as_str()?).ok()?;
    found
        .scan_entries
        .iter()
        .filter(|e| e.seq > found.entry.seq && e.body_type == "PolicyScope")
        .find(|e| e.subject != format!("policy:{}", found.decision.policy))
        .map(|e| {
            let v: J = serde_json::from_str(&e.body).unwrap_or(J::Null);
            format!("version {} at entry {}", v["version"], e.seq)
        })
}

// ------------------------------------------------------------ CLI and workspace helpers

/// Pick the source and tenant an action means. With neither given: the only
/// Guard source with data, else the host's own.
pub fn resolve(home: &Home, source: Option<&str>, tenant: Option<&str>) -> Result<(String, String)> {
    let mut all: Vec<(String, String)> = vec![];
    for t in targets(home) {
        if source.is_some_and(|s| s != t.label) {
            continue;
        }
        if let Ok(l) = t.open() {
            for ten in l.tenants().unwrap_or_default() {
                if tenant.is_none_or(|x| x == ten) {
                    all.push((t.label.clone(), ten));
                }
            }
        }
    }
    let guards: Vec<&(String, String)> = all.iter().filter(|(s, _)| s != "host").collect();
    match (all.len(), guards.len()) {
        (0, _) => bail!("nothing is recorded yet{}", source.map(|s| format!(" for {s}")).unwrap_or_default()),
        (1, _) => Ok(all[0].clone()),
        (_, 1) => Ok(guards[0].clone()),
        _ => bail!(
            "more than one record matches ({}): choose with --source and --tenant",
            all.iter().map(|(s, t)| format!("{s} / {t}")).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// Every source and tenant that has a record.
pub fn all_records(home: &Home) -> Vec<(String, String)> {
    let mut v = vec![];
    for t in targets(home) {
        if let Ok(l) = t.open() {
            for ten in l.tenants().unwrap_or_default() {
                v.push((t.label.clone(), ten));
            }
        }
    }
    v
}

/// Signing keys of one source: `list`, `rotate`, `revoke <id>` (with
/// `compromised`) or `recover`.
pub fn keys(home: &Home, source: &str, action: &str, arg: Option<&str>, compromised: bool) -> Result<J> {
    let t = target(home, source)?;
    let l = t.open()?;
    let k = l.keys();
    let e = |x: geo_evidence::EvidenceError| anyhow!(x.to_string());
    match action {
        "list" => {}
        "rotate" => {
            let id = k.rotate("rotated by the owner").map_err(e)?;
            return Ok(
                json!({"new_key": id.as_str(), "headline": "New signing key. Earlier anchors and checkpoints stay valid."}),
            );
        }
        "revoke" => {
            let id = arg.context("which key to revoke")?;
            k.revoke(id, compromised, if compromised { "reported compromised" } else { "retired" }).map_err(e)?;
        }
        "recover" => {
            let id = k.recover("signing key lost").map_err(e)?;
            return Ok(json!({"new_key": id.as_str(),
                "headline": "New signing key after the old one was lost. Nothing in the key history vouches for it: save a new anchor and keep it elsewhere."}));
        }
        "profile" => {
            // C4: which signatures every new checkpoint carries (classical, pq or hybrid).
            let want = arg.context("which profile: classical, pq or hybrid")?;
            let p = l.set_profile(&Access::Operator, want).map_err(e)?;
            let needs = geo_evidence::suite::profile_suites(&p).unwrap_or_default();
            return Ok(json!({"profile": p, "suites": needs,
                "headline": format!("From now on every checkpoint of this record is signed with {}. Checkpoints signed before keep their signatures and still check. Verifiers built before this change cannot read checkpoints signed this way; update them first.",
                    needs.iter().map(|s| geo_evidence::suite::algorithm(s)).collect::<Vec<_>>().join(" and "))}));
        }
        other => bail!("unknown key action {other}"),
    }
    let list = k.list().map_err(e)?;
    Ok(
        json!({"profile": k.profile().map_err(e)?, "keys": list.iter().map(|x| json!({"id": x.id, "suite": x.suite, "current": x.current, "introduced": x.introduced,
        "revoked": x.revoked.map(|(s, c)| json!({"at_key_log_entry": s, "compromised": c})), "unchained": x.unchained, "secret_on_this_machine": x.has_secret})).collect::<Vec<_>>()}),
    )
}

/// Delete (or replace with a redacted view) an entry's retained payload. The
/// entry, its commitment and the chain are untouched; a tombstone records what
/// is now unavailable and replays that needed it are reduced.
pub fn forget_payload(
    home: &Home,
    source: &str,
    tenant: &str,
    seq: u64,
    redacted_view: Option<&str>,
    reason: &str,
) -> Result<J> {
    let t = target(home, source)?;
    let l = t.open()?;
    let e = l
        .forget_payload(&Access::Tenant(tenant.into()), tenant, seq, redacted_view, reason)
        .map_err(|e| anyhow!(e.to_string()))?;
    Ok(json!({"tombstone_seq": e.seq, "state": if redacted_view.is_some() { "redacted" } else { "deleted" },
        "headline": "Removed. The record still shows that it existed, and anything that needed it can no longer be replayed or checked."}))
}

/// Does this ledger hold this Guard decision?
pub fn has_decision(home: &Home, source: &str, tenant: &str, decision: &str) -> bool {
    target(home, source).ok().and_then(|t| t.open().ok()).is_some_and(|l| find_decision(&l, tenant, decision).is_ok())
}

/// Everything the Prove screen shows for a project: what is recorded, whether
/// it matches the saved copy, and the incidents that can become checks.
pub fn view(home: &Home, project_id: &str) -> Result<J> {
    let mut v = status_for(home, Some(project_id))?;
    v["incidents"] = incidents(home, Some(project_id))?["incidents"].clone();
    v["project"] = json!(project_id);
    Ok(v)
}
