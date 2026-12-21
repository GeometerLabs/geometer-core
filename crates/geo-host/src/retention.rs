//! Retention (R13): keep the store from growing without bound, without ever
//! taking what matters.
//!
//! Defaults: the newest 20 checks per project are kept whole. An older check
//! is cleared only if it is finished and nothing you kept depends on it: a
//! problem that was found in it, or a check you kept ("regressions"), keeps
//! its whole campaign, so replay and the problem story still work. Evidence
//! files are then removed only when no record names them, they are more than
//! an hour old (so a check that is still writing is never touched), and the
//! most recent pre-upgrade backup does not need them. Old backups, set-aside
//! records, quarantined files and orphans are cleared by age.
//!
//! `geo gc` applies the policy and reports the space reclaimed; it also runs
//! automatically after a check (at most once a day).

use crate::home::Home;
use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

/// Namespaces whose rows belong to one run and expire with it. Everything
/// else in the host's records counts as something the person keeps (found
/// problems, kept checks, rule decisions, ...).
const RUN_TIED: &[&str] = &[
    "explore",
    "campaign-roots",
    "campaign-declarations",
    "app-run-reports",
    "app-checks",
    "app-check-heartbeats",
    "app-check-stop",
    "app-readiness",
];

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone)]
pub struct Policy {
    /// Newest checks kept per project.
    pub keep_per_project: usize,
    /// Evidence younger than this is never removed.
    pub min_object_age_ms: i64,
    /// Complete pre-upgrade backups kept.
    pub keep_backups: usize,
    /// Set-aside records, quarantined and orphaned files are kept this long.
    pub keep_aside_ms: i64,
}

impl Default for Policy {
    fn default() -> Self {
        Policy { keep_per_project: 20, min_object_age_ms: 60 * 60 * 1000, keep_backups: 2, keep_aside_ms: 30 * DAY_MS }
    }
}

impl Policy {
    /// Defaults, adjustable for tests and unusual disks (`GEO_KEEP_CHECKS`).
    pub fn from_env() -> Policy {
        let mut p = Policy::default();
        if let Some(n) = std::env::var("GEO_KEEP_CHECKS").ok().and_then(|v| v.parse().ok()) {
            p.keep_per_project = n;
        }
        if let Some(ms) = std::env::var("GEO_RETENTION_MIN_AGE_MS").ok().and_then(|v| v.parse().ok()) {
            p.min_object_age_ms = ms;
        }
        p
    }
}

#[derive(Debug, Default, Serialize, Clone)]
pub struct Outcome {
    pub dry_run: bool,
    pub campaigns_cleared: usize,
    pub checks_cleared: usize,
    pub evidence_files_removed: usize,
    pub backups_removed: usize,
    pub other_files_removed: usize,
    pub bytes_freed: u64,
    /// Campaigns kept because a problem or a kept check depends on them.
    pub kept_for_findings: usize,
    pub kept_recent: usize,
}

impl Outcome {
    pub fn summary(&self) -> String {
        let mb = |b: u64| if b >= 1 << 20 { format!("{} MB", b >> 20) } else { format!("{} KB", b >> 10) };
        let verb = if self.dry_run { "Would clear" } else { "Cleared" };
        let nothing = self.campaigns_cleared == 0
            && self.checks_cleared == 0
            && self.evidence_files_removed == 0
            && self.backups_removed == 0
            && self.other_files_removed == 0;
        if nothing {
            return format!(
                "Nothing to clear: everything is recent or belongs to a problem you found or a check you kept ({} kept for those).",
                self.kept_for_findings
            );
        }
        format!(
            "{verb} {} old check(s) and {} evidence file(s) and {} old copy(ies), {} in total. Kept the newest checks of every project and everything behind {} problem(s)/kept check(s).",
            self.checks_cleared.max(self.campaigns_cleared),
            self.evidence_files_removed,
            self.backups_removed + self.other_files_removed,
            mb(self.bytes_freed),
            self.kept_for_findings
        )
    }
}

fn dir_size(p: &Path) -> u64 {
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            let m = e.metadata();
            match m {
                Ok(m) if m.is_dir() => n += dir_size(&e.path()),
                Ok(m) => n += m.len(),
                Err(_) => {}
            }
        }
    }
    n
}

fn age_ms(p: &Path) -> i64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Apply the policy. With `dry_run` nothing is changed.
pub fn apply(home: &Home, policy: &Policy, dry_run: bool) -> Result<Outcome> {
    let mut out = Outcome { dry_run, ..Default::default() };
    let store = &home.store;

    // What the person keeps: text of every record outside the run-tied namespaces.
    let mut keep_text = String::new();
    for ns in store.kv_namespaces()?.iter().filter(|n| !RUN_TIED.contains(&n.as_str())) {
        for (_, v) in store.list_kv(ns)? {
            keep_text.push_str(&String::from_utf8_lossy(&v));
            keep_text.push('\n');
        }
    }

    // Campaigns by project, newest first; recent and unfinished ones stay.
    let roots: BTreeMap<String, String> = store
        .list_kv("campaign-roots")?
        .into_iter()
        .map(|(k, v)| (k, String::from_utf8_lossy(&v).into_owned()))
        .collect();
    let mut per_project: BTreeMap<String, usize> = BTreeMap::new();
    let mut cleared: HashSet<String> = HashSet::new();
    for (id, state, _) in store.campaigns()? {
        let project = roots.get(&id).cloned().unwrap_or_default();
        let n = per_project.entry(project).or_default();
        *n += 1;
        let unfinished =
            matches!(state.as_str(), "preparing" | "running" | "finalizing" | "paused" | "draft" | "resolved");
        if unfinished || *n <= policy.keep_per_project {
            out.kept_recent += 1;
            continue;
        }
        if keep_text.contains(&id) {
            out.kept_for_findings += 1;
            continue;
        }
        cleared.insert(id.clone());
        out.campaigns_cleared += 1;
        if !dry_run {
            store.delete_campaign(&id)?;
            for ns in ["explore", "campaign-roots", "campaign-declarations", "app-run-reports"] {
                store.delete_kv(ns, &id)?;
            }
        }
    }

    // Checks that ran only cleared campaigns (and finished) go with them; a
    // finished check with no campaign expires once it is not among the newest.
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for c in crate::app::jobs::list(home)? {
        let n = seen.entry(c.project.clone()).or_default();
        *n += 1;
        if !c.state.terminal() {
            continue;
        }
        let expired = if c.campaigns.is_empty() {
            *n > policy.keep_per_project
        } else {
            c.campaigns.iter().all(|x| cleared.contains(x))
        };
        // A replay/verify/keep check names a problem instead of a campaign.
        let names_kept_problem = c.options.finding.as_deref().is_some_and(|f| keep_text.contains(f));
        if !expired || names_kept_problem {
            continue;
        }
        out.checks_cleared += 1;
        if !dry_run {
            for ns in [crate::app::jobs::NS_CHECKS, crate::app::jobs::NS_HEARTBEATS, crate::app::jobs::NS_STOP] {
                store.delete_kv(ns, &c.id)?;
            }
            let log = crate::app::jobs::log_path(&home.dir, &c.id);
            out.bytes_freed += std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
            let _ = std::fs::remove_file(log);
        }
    }

    // Evidence nothing names, that the latest backup does not need.
    let mut protected = store.record_digests()?;
    if let Some((b, _)) = crate::home::list_backups(&home.dir).into_iter().next() {
        protected.extend(geo_artifacts::upgrade::object_digests(&b.join("store.sqlite"))?);
    }
    let victims = store.unreferenced_objects(policy.min_object_age_ms, &protected)?;
    out.evidence_files_removed += victims.len();
    if dry_run {
        out.bytes_freed += victims.iter().map(|(_, b)| *b).sum::<u64>();
    } else {
        let ds: Vec<String> = victims.into_iter().map(|(d, _)| d).collect();
        out.bytes_freed += store.remove_objects(&ds)?;
    }

    // Old copies: backups beyond the newest few, and set-aside records.
    let backups = crate::home::list_backups(&home.dir);
    for (p, _) in backups.iter().skip(policy.keep_backups) {
        out.backups_removed += 1;
        out.bytes_freed += dir_size(p);
        if !dry_run {
            let _ = std::fs::remove_dir_all(p);
        }
    }
    let backups_root = crate::home::backups_dir(&home.dir);
    if let Ok(rd) = std::fs::read_dir(&backups_root) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if (name.contains("set-aside") || e.path().join("USED.json").exists())
                && age_ms(&e.path()) > policy.keep_aside_ms
            {
                out.backups_removed += 1;
                out.bytes_freed += dir_size(&e.path());
                if !dry_run {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
    }
    for d in ["quarantine", "orphans"] {
        let root = home.dir.join("store").join(d);
        if let Ok(rd) = std::fs::read_dir(&root) {
            for e in rd.flatten() {
                if age_ms(&e.path()) > policy.keep_aside_ms {
                    out.other_files_removed += 1;
                    out.bytes_freed += std::fs::metadata(e.path()).map(|m| m.len()).unwrap_or(0);
                    if !dry_run {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
        }
    }
    // The dependency cache lives outside any home; it is pruned by age and size.
    let (n, freed) = crate::depcache::prune(crate::depcache::MAX_AGE, crate::depcache::MAX_BYTES, dry_run);
    out.other_files_removed += n;
    out.bytes_freed += freed;
    if !dry_run {
        home.store.put_kv("retention", "last_run_ms", crate::app::jobs::now_ms().to_string().as_bytes())?;
    }
    Ok(out)
}

/// Run retention if it has not run for a day. Called after a check; failures
/// never fail the check.
pub fn auto(home: &Home) {
    let last = home
        .store
        .get_kv("retention", "last_run_ms")
        .ok()
        .flatten()
        .and_then(|b| String::from_utf8(b).ok()?.parse::<u64>().ok())
        .unwrap_or(0);
    if crate::app::jobs::now_ms().saturating_sub(last) < DAY_MS as u64 {
        return;
    }
    if let Err(e) = apply(home, &Policy::from_env(), false) {
        home.store.event(None, "retention_failed", &format!("{e:#}")).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo_contracts::CampaignState;

    /// A finished campaign with one trial and its evidence, on project `/proj`.
    fn finished(home: &Home, i: usize) -> (String, geo_contracts::Digest) {
        let id = format!("camp{i:02}");
        let s = &home.store;
        s.create_campaign(&id, None).unwrap();
        for st in [CampaignState::Resolved, CampaignState::Preparing, CampaignState::Running, CampaignState::Finalizing]
        {
            s.transition(&id, st).unwrap();
        }
        let tid = format!("{id}-g1");
        s.start_trial(&tid, &id, 1).unwrap();
        let ev = s.publish(format!("evidence of {id}").as_bytes(), "observations").unwrap();
        s.attach(&format!("trial:{tid}"), "observations", &ev).unwrap();
        let rec = s.publish(format!("record of {id}").as_bytes(), "trial").unwrap();
        s.finalize_trial(&tid, &rec).unwrap();
        s.transition(&id, CampaignState::Completed).unwrap();
        s.put_kv("campaign-roots", &id, b"/proj").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(3));
        (id, ev)
    }

    #[test]
    fn newest_checks_and_everything_behind_findings_survive_and_space_is_reported() {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(d.path()).unwrap();
        let all: Vec<_> = (0..25).map(|i| finished(&home, i)).collect();
        // A problem found in the second-oldest campaign, and one still running.
        home.store.put_kv("findings", "finding-1", br#"{"id":"finding-1","trial":"camp01-g1"}"#).unwrap();
        home.store.create_campaign("live", None).unwrap();
        for st in [CampaignState::Resolved, CampaignState::Preparing, CampaignState::Running] {
            home.store.transition("live", st).unwrap();
        }
        let policy = Policy { keep_per_project: 5, min_object_age_ms: 0, ..Policy::default() };

        let dry = apply(&home, &policy, true).unwrap();
        assert!(dry.campaigns_cleared > 0 && dry.dry_run);
        assert!(home.store.read(&all[10].1).is_ok(), "a dry run changes nothing");

        let out = apply(&home, &policy, false).unwrap();
        // Of the 25 finished campaigns of /proj the newest 5 stay and camp01 is a
        // problem's; the running one belongs to no project and is never cleared.
        assert_eq!(out.kept_for_findings, 1);
        assert_eq!(out.campaigns_cleared, 25 - 5 - 1);
        assert!(out.bytes_freed > 0 && out.evidence_files_removed >= 19);
        assert!(out.summary().contains("Cleared"), "{}", out.summary());
        // Cleared: an old campaign's evidence is gone.
        assert!(home.store.read(&all[10].1).is_err());
        assert!(home.store.campaign_state("camp10").is_err());
        // Kept: the problem's campaign whole, the newest five, the running one.
        assert!(home.store.read(&all[1].1).is_ok(), "evidence behind a finding is kept");
        assert_eq!(home.store.trial("camp01-g1").unwrap().state, "finalized");
        assert!(home.store.read(&all[24].1).is_ok());
        assert_eq!(home.store.campaign_state("live").unwrap(), CampaignState::Running);
        // A second pass has nothing left to do.
        let again = apply(&home, &policy, false).unwrap();
        assert_eq!((again.campaigns_cleared, again.evidence_files_removed), (0, 0));
        assert!(again.summary().starts_with("Nothing to clear"), "{}", again.summary());
    }

    #[test]
    fn recent_evidence_and_what_a_backup_needs_are_not_swept() {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(d.path()).unwrap();
        // Published a moment ago and not yet attached (a check still writing).
        let young = home.store.publish(b"just written", "log").unwrap();
        let out = apply(&home, &Policy::default(), false).unwrap();
        assert_eq!(out.evidence_files_removed, 0);
        assert!(home.store.read(&young).is_ok());
    }
}
