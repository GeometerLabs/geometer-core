//! `geo doctor`: check what Geometer depends on and repair what is safe to
//! repair, saying in plain words what was found and done (R13).
//!
//! Nothing here asks the person to understand Geometer's storage or
//! containers: each finding is one sentence, and the outcome is one of
//! `ok`, `fixed` (repaired automatically) or `needs_you` (one plain step).
//!
//! Checked, in order: the adapter bundle, the container runtime (running,
//! new enough), free disk space, the records (format, upgrade, integrity of
//! every evidence file), checks left running by a process that ended, and
//! containers/networks Geometer created that nothing owns any more.

use crate::app::{disk, jobs};
use crate::home::Home;
use geo_artifacts::Referrer;
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Fixed,
    NeedsYou,
}

#[derive(Serialize, Clone, Debug)]
pub struct Item {
    pub what: String,
    pub outcome: Outcome,
    pub text: String,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Report {
    pub items: Vec<Item>,
}

impl Report {
    pub fn push(&mut self, what: &str, outcome: Outcome, text: impl Into<String>) {
        self.items.push(Item { what: what.into(), outcome, text: text.into() });
    }
    /// True when nothing is left for the person to do.
    pub fn healthy(&self) -> bool {
        self.items.iter().all(|i| i.outcome != Outcome::NeedsYou)
    }
}

/// Run every check. `fix` allows the safe repairs.
pub fn run(home_dir: &Path, fix: bool) -> Report {
    let started_ms = jobs::now_ms() as i64;
    let mut r = Report::default();
    bundle(&mut r, fix);
    let docker_ok = docker(&mut r);
    disk_space(&mut r, home_dir, fix);
    match Home::open(home_dir) {
        Err(e) => r.push("Records", Outcome::NeedsYou, format!("{e:#}")),
        Ok(home) => records(&mut r, &home, fix, docker_ok, started_ms),
    }
    r
}

fn bundle(r: &mut Report, fix: bool) {
    use crate::bundle::{Status, locate, repair, verify};
    match verify() {
        Status::NotInstalled => {
            r.push("Adapters", Outcome::Ok, "Running from a development build; no installed adapter bundle to check.")
        }
        Status::Ok { candidate, artifacts } => r.push(
            "Adapters",
            Outcome::Ok,
            format!("The adapter bundle for {candidate} is intact ({artifacts} files)."),
        ),
        s @ Status::Refused { .. } => {
            let msg = s.message().unwrap_or_default();
            match (fix, locate()) {
                (true, Some(dir)) => match repair(&dir) {
                    Ok(fixed) if matches!(verify(), Status::Ok { .. }) => r.push(
                        "Adapters",
                        Outcome::Fixed,
                        format!(
                            "The adapter bundle did not match this Geometer ({msg}) It was restored from the copy built into Geometer ({}).",
                            fixed.join(", ")
                        ),
                    ),
                    _ => r.push(
                        "Adapters",
                        Outcome::NeedsYou,
                        format!("{msg} It could not be restored automatically: install Geometer again with its installer."),
                    ),
                },
                _ => r.push("Adapters", Outcome::NeedsYou, msg),
            }
        }
    }
}

fn docker(r: &mut Report) -> bool {
    match crate::docker::preflight() {
        Ok(v) => {
            r.push("Docker", Outcome::Ok, format!("Docker {v} is running."));
            true
        }
        Err(m) => {
            // Missing or stopped: the words the workspace card uses, ending in the one next action.
            let text = if crate::docker::is_missing_or_stopped(&m) {
                let f = crate::docker_setup::facts_from(Err(m.clone()));
                crate::docker_setup::next_step_sentence(&f, &crate::docker_setup::plan_for(&f))
            } else {
                m.replace(" Nothing was started.", "").replace(", so nothing was started", "")
            };
            r.push("Docker", Outcome::NeedsYou, text);
            false
        }
    }
}

fn disk_space(r: &mut Report, home_dir: &Path, fix: bool) {
    let min = disk::minimum();
    match disk::available_bytes(home_dir.parent().filter(|_| !home_dir.exists()).unwrap_or(home_dir)) {
        None => r.push(
            "Disk space",
            Outcome::Ok,
            "Free disk space could not be measured here; checks will still stop cleanly if the disk fills up.",
        ),
        Some(free) if free >= min => {
            r.push("Disk space", Outcome::Ok, format!("{} MB free where the records are kept.", free / (1 << 20)))
        }
        Some(free) => {
            // Clearing what retention allows is safe: try it before asking for anything.
            let mut freed = 0;
            if fix && let Ok(home) = Home::open(home_dir) {
                freed = crate::retention::apply(&home, &crate::retention::Policy::from_env(), false)
                    .map(|o| o.bytes_freed)
                    .unwrap_or(0);
            }
            let now = disk::available_bytes(home_dir).unwrap_or(free);
            if now >= min {
                r.push("Disk space", Outcome::Fixed, format!("The disk was nearly full ({} MB free); old checks were cleared automatically and {} MB is free now.", free / (1 << 20), now / (1 << 20)));
            } else {
                r.push(
                    "Disk space",
                    Outcome::NeedsYou,
                    format!(
                        "The disk is full: only {} MB is free and Geometer needs {} MB to run a check{}. Free some space (for example empty the Trash or remove large downloads).",
                        now / (1 << 20),
                        min / (1 << 20),
                        if freed > 0 { format!(" (clearing old checks freed {} MB, which was not enough)", freed >> 20) } else { String::new() }
                    ),
                );
            }
        }
    }
}

fn records(r: &mut Report, home: &Home, fix: bool, docker_ok: bool, started_ms: i64) {
    let n = geo_artifacts::upgrade::LATEST;
    let backups = crate::home::list_backups(&home.dir);
    match backups.first() {
        Some((_, b)) if b.created_ms as i64 >= started_ms => r.push(
            "Records",
            Outcome::Fixed,
            format!(
                "Your records were upgraded automatically from format {} to {n}. A copy of the earlier records was made first and is kept, so you can go back to the previous version.",
                b.from_format
            ),
        ),
        Some((_, b)) => r.push(
            "Records",
            Outcome::Ok,
            format!(
                "Your records are up to date (format {n}). They were upgraded from format {} and a copy of the earlier records is kept in case you go back to the previous version.",
                b.from_format
            ),
        ),
        None => r.push("Records", Outcome::Ok, format!("Your records are up to date (format {n}).")),
    }
    integrity(r, home, fix, started_ms);
    stale_checks(r, home, docker_ok);
    if docker_ok && fix {
        match crate::session::gc(home) {
            Ok(v) if !v.is_empty() => r.push(
                "Leftovers",
                Outcome::Fixed,
                format!("{} leftover container(s), network(s) or image(s) that Geometer created and nothing was using were removed.", v.len()),
            ),
            Ok(_) => r.push("Leftovers", Outcome::Ok, "No leftover containers, networks or images from Geometer."),
            Err(e) => r.push("Leftovers", Outcome::NeedsYou, format!("Could not look for leftover containers: {e:#}")),
        }
    }
}

fn integrity(r: &mut Report, home: &Home, fix: bool, started_ms: i64) {
    let rep = match home.store.verify_all(fix) {
        Ok(rep) => rep,
        Err(e) => {
            r.push("Evidence", Outcome::NeedsYou, format!("Could not verify the stored evidence: {e}"));
            return;
        }
    };
    // Unavailable evidence: found just now (here, or when the records were
    // opened a moment ago), or set aside earlier.
    let mut damaged = home.store.damaged_objects().unwrap_or_default();
    if !fix {
        damaged.extend(rep.damaged.iter().cloned());
    }
    if damaged.is_empty() {
        r.push("Evidence", Outcome::Ok, format!("All {} stored evidence files match their fingerprints.", rep.checked));
        return;
    }
    let new_now = fix && damaged.iter().any(|d| d.moved_ms >= started_ms) || (!fix && !rep.damaged.is_empty());
    let mut affected: BTreeSet<String> = BTreeSet::new();
    for d in &damaged {
        if let Some(dg) = geo_contracts::Digest::parse(&d.digest) {
            affected.extend(describe(home, &dg));
        }
    }
    let n = damaged.len();
    let what = if affected.is_empty() {
        "nothing that is currently listed".to_string()
    } else {
        affected.into_iter().collect::<Vec<_>>().join("; ")
    };
    let text = if new_now && !fix {
        format!(
            "{n} evidence file(s) are damaged (their contents no longer match their fingerprints). Affected: {what}. Run `geo doctor` (without --no-fix) to move them aside; then run the affected checks again."
        )
    } else if new_now {
        format!(
            "{n} evidence file(s) were damaged (their contents no longer match their fingerprints). Affected: {what}. They were moved aside (not deleted) so they cannot be mistaken for real evidence, and the affected results are marked as unavailable. Run those checks again to get fresh evidence."
        )
    } else {
        format!(
            "{n} evidence file(s) found damaged earlier are set aside and unavailable. Affected: {what}. Run those checks again to get fresh evidence."
        )
    };
    r.push(
        "Evidence",
        if new_now && fix {
            Outcome::Fixed
        } else if new_now {
            Outcome::NeedsYou
        } else {
            Outcome::Ok
        },
        text,
    );
}

/// Who depends on this evidence, in words.
fn describe(home: &Home, d: &geo_contracts::Digest) -> Vec<String> {
    let checks = jobs::list(home).unwrap_or_default();
    let of_campaign = |campaign: &str| -> String {
        match checks.iter().find(|c| c.campaigns.iter().any(|x| x == campaign)) {
            Some(c) => format!(
                "the check on {} that started {} (its report and any problems from it cannot be shown in full)",
                Path::new(&c.root)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| c.root.clone()),
                fmt_utc(c.created_ms as i64)
            ),
            None => format!("the run {campaign}"),
        }
    };
    let mut out = vec![];
    for r in home.store.referrers(d).unwrap_or_default() {
        out.push(match r {
            Referrer::Attachment { owner, .. } => {
                match owner.strip_prefix("trial:").and_then(|t| home.store.trial_campaign(t).ok().flatten()) {
                    Some(c) => of_campaign(&c),
                    None => format!("the record {owner}"),
                }
            }
            Referrer::TrialRecord { campaign, .. } | Referrer::CampaignPlan { campaign } => of_campaign(&campaign),
            Referrer::Record { ns, key } => match ns.as_str() {
                "findings" => format!("the problem {key}"),
                "regressions" | "regression-meta" => format!("the kept check {key}"),
                "app-checks" => match jobs::get(home, &key) {
                    Ok(c) => format!(
                        "the check on {} from {}",
                        Path::new(&c.root).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                        fmt_utc(c.created_ms as i64)
                    ),
                    Err(_) => format!("the check {key}"),
                },
                _ => format!("the {ns} record {key}"),
            },
        });
    }
    out
}

fn stale_checks(r: &mut Report, home: &Home, docker_ok: bool) {
    let mut fixed = vec![];
    for mut c in jobs::list(home).unwrap_or_default() {
        if c.state.terminal() {
            continue;
        }
        if let Ok(true) = jobs::refresh(home, &mut c) {
            fixed.push(c);
        }
    }
    if fixed.is_empty() {
        r.push("Running checks", Outcome::Ok, "No check was left running by a process that ended.");
        return;
    }
    let cleaned: u64 = fixed.iter().filter_map(|c| c.cleanup.as_ref()?["resources_removed"].as_u64()).sum();
    let names: Vec<String> = fixed
        .iter()
        .map(|c| {
            format!(
                "{} ({})",
                Path::new(&c.root).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                c.state.as_str()
            )
        })
        .collect();
    r.push(
        "Running checks",
        Outcome::Fixed,
        format!(
            "{} check(s) had been left running by a process that ended ({}). They are now marked as stopped, their unfinished runs were set aside, and {} leftover container(s) were removed{}.",
            fixed.len(),
            names.join(", "),
            cleaned,
            if docker_ok { "" } else { " (Docker was not running; remaining leftovers are removed the next time it is)" }
        ),
    );
}

/// `2026-09-29 14:02 UTC` from milliseconds since the epoch.
pub fn fmt_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", rem / 3600, (rem % 3600) / 60)
}

/// Text form for the terminal.
pub fn render(r: &Report) -> String {
    let mut s = String::new();
    for i in &r.items {
        let tag = match i.outcome {
            Outcome::Ok => "ok       ",
            Outcome::Fixed => "fixed    ",
            Outcome::NeedsYou => "needs you",
        };
        s.push_str(&format!("{tag}  {}: {}\n", i.what, i.text));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_formatting() {
        assert_eq!(fmt_utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(fmt_utc(1_790_000_000_000), "2026-09-21 14:13 UTC");
    }

    #[test]
    fn damaged_evidence_is_quarantined_and_the_affected_check_is_named() {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(d.path()).unwrap();
        let s = &home.store;
        s.create_campaign("c1", None).unwrap();
        s.start_trial("c1-g1", "c1", 1).unwrap();
        let ev = s.publish(b"observations", "observations").unwrap();
        s.attach("trial:c1-g1", "observations", &ev).unwrap();
        s.put_kv("findings", "finding-7", format!(r#"{{"evidence":"{}"}}"#, ev.as_str()).as_bytes()).unwrap();
        let h = ev.hex();
        let p = d.path().join("store/objects").join(&h[..2]).join(&h[2..]);
        let mut b = std::fs::read(&p).unwrap();
        b[0] ^= 0xff; // flip a byte
        std::fs::write(&p, b).unwrap();
        drop(home);

        let report = run(d.path(), true);
        let e = report.items.iter().find(|i| i.what == "Evidence").unwrap();
        assert_eq!(e.outcome, Outcome::Fixed);
        assert!(e.text.contains("finding-7") && e.text.contains("run c1"), "{}", e.text);
        assert!(e.text.contains("moved aside"), "{}", e.text);
        assert!(!p.exists());
        assert!(std::fs::read_dir(d.path().join("store/quarantine")).unwrap().count() == 1);
        // Now clean.
        let again = run(d.path(), true);
        assert_eq!(again.items.iter().find(|i| i.what == "Evidence").unwrap().outcome, Outcome::Ok);
    }
}
