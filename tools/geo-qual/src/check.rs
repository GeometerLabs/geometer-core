use crate::digest::{inputs_digest, sha256_hex};
use crate::model::{Case, Manifest, STATES, StatusFile, load_cases};
use crate::parse::derive;
use anyhow::{Context, Result};
use serde::Serialize;
use std::path::Path;

#[derive(Serialize)]
struct CaseCheck {
    case: String,
    run_id: Option<String>,
    verdict: String,
}

#[derive(Serialize)]
struct GateCheck {
    gate: String,
    title: String,
    status: String,
    supported: bool,
    problems: Vec<String>,
    cases: Vec<CaseCheck>,
    gaps: Vec<String>,
}

fn rank(s: &str) -> usize {
    STATES.iter().position(|x| *x == s).unwrap_or(usize::MAX)
}

/// Latest run directory for a case, by run id (which sorts chronologically).
fn latest_run(root: &Path, case: &str) -> Option<std::path::PathBuf> {
    let dir = root.join("qualification/evidence").join(case);
    let mut runs: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.join("manifest.json").exists())
        .collect();
    runs.sort();
    runs.pop()
}

/// Verify one case's latest evidence; returns a verdict string ("pass" when
/// the evidence supports the claim) and the run id.
pub fn verify_case(root: &Path, case: &Case) -> Result<(String, Option<String>)> {
    let Some(run) = latest_run(root, &case.id) else {
        return Ok(("no evidence".into(), None));
    };
    let m: Manifest = serde_json::from_slice(&std::fs::read(run.join("manifest.json"))?)
        .with_context(|| format!("manifest in {}", run.display()))?;
    let rid = Some(m.run_id.clone());
    if !m.producer.starts_with("geo-qual/") {
        return Ok(("manifest not produced by geo-qual".into(), rid));
    }
    for f in &m.files {
        let Ok(bytes) = std::fs::read(run.join(&f.path)) else {
            return Ok((format!("evidence file {} missing", f.path), rid));
        };
        if sha256_hex(&bytes) != f.sha256 {
            return Ok((format!("evidence file {} hash mismatch", f.path), rid));
        }
    }
    for need in ["stdout.txt", "stderr.txt"] {
        if !m.files.iter().any(|f| f.path == need) {
            return Ok((format!("raw {need} not recorded"), rid));
        }
    }
    // The case definition that produced the evidence must be the current one.
    if serde_json::to_value(&m.case)? != serde_json::to_value(case)? {
        return Ok(("case definition changed since evidence was produced".into(), rid));
    }
    let read = |n: &str| std::fs::read_to_string(run.join(n)).unwrap_or_default();
    let report = case.parser.strip_prefix("report:").and_then(|r| m.files.iter().any(|f| f.path == r).then(|| read(r)));
    let truncated_logs = m
        .files
        .iter()
        .any(|f| (f.path == "stdout.txt" || f.path == "stderr.txt") && f.bytes as usize >= 4 * 1024 * 1024);
    let d = derive(
        &case.parser,
        m.exit_code,
        m.timed_out,
        &read("stdout.txt"),
        &read("stderr.txt"),
        truncated_logs,
        report.as_deref(),
    );
    if d != m.derived {
        return Ok((
            format!("recorded outcome {} does not re-derive (raw gives {})", m.derived.outcome, d.outcome),
            rid,
        ));
    }
    if d.outcome != "pass" {
        return Ok((format!("latest run outcome {} ({})", d.outcome, d.detail), rid));
    }
    let now = inputs_digest(root, &case.inputs, &case.crates)?;
    if now != m.inputs_digest {
        return Ok(("stale: inputs changed since this evidence".into(), rid));
    }
    Ok(("pass".into(), rid))
}

pub fn check(root: &Path, json: bool) -> Result<bool> {
    let cases = load_cases(root)?;
    let status: StatusFile = toml::from_str(&std::fs::read_to_string(root.join("qualification/status.toml"))?)?;
    let mut reports = Vec::new();
    let mut all_ok = true;
    for (gate, g) in &status.gates {
        let mut problems = Vec::new();
        let mut checks = Vec::new();
        let r = rank(&g.status);
        if r == usize::MAX {
            problems.push(format!("unknown status {}", g.status));
        }
        for id in &g.required_cases {
            match cases.iter().find(|c| &c.id == id) {
                None => problems.push(format!("required case {id} is not declared")),
                Some(c) if c.gate != *gate => problems.push(format!("required case {id} belongs to gate {}", c.gate)),
                Some(c) => {
                    let (verdict, run_id) = verify_case(root, c)?;
                    // Evidence is only required at locally_verified and above;
                    // below that the verdict is informational.
                    if r >= rank("locally_verified") && r != usize::MAX && verdict != "pass" {
                        problems.push(format!("{id}: {verdict}"));
                    }
                    checks.push(CaseCheck { case: id.clone(), run_id, verdict });
                }
            }
        }
        if r >= rank("implemented") && r != usize::MAX && g.required_cases.is_empty() {
            problems.push("a gate at implemented or beyond must name its required cases".into());
        }
        if r >= rank("independently_qualified") && r != usize::MAX {
            let has_independent = g
                .required_cases
                .iter()
                .filter_map(|id| cases.iter().find(|c| &c.id == id))
                .any(|c| c.class == "independent" || c.class == "installed");
            let review = root.join("qualification/reviews").join(format!("{gate}.json"));
            if !has_independent || !review.exists() {
                problems.push("independently_qualified needs independent/installed-class cases and an adjudication record in qualification/reviews/".into());
            }
        }
        let supported = problems.is_empty();
        all_ok &= supported;
        reports.push(GateCheck {
            gate: gate.clone(),
            title: g.title.clone(),
            status: g.status.clone(),
            supported,
            problems,
            cases: checks,
            gaps: g.gaps.clone(),
        });
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&reports)?);
    } else {
        for g in &reports {
            println!(
                "{:<4} {:<24} {} ({})",
                g.gate,
                g.status,
                if !g.supported {
                    "UNSUPPORTED"
                } else if rank(&g.status) >= rank("locally_verified") {
                    "supported by evidence"
                } else {
                    "no claim"
                },
                g.title
            );
            for c in &g.cases {
                println!("       {:<40} {}", c.case, c.verdict);
            }
            for p in &g.problems {
                println!("       problem: {p}");
            }
            for gap in &g.gaps {
                println!("       gap: {gap}");
            }
        }
    }
    Ok(all_ok)
}

/// Delete the evidence runs that `check` can no longer use: for each case, every run older than its newest run that
/// has a manifest (run ids sort chronologically). That run is kept, and so is any newer folder without a manifest (a
/// run in progress, or one that was killed): `check` ignores those, so keeping only the newest folder would delete the
/// last good evidence. A case with no manifest at all is left alone. Returns (runs deleted, bytes freed).
pub fn prune(root: &Path, dry_run: bool) -> Result<(usize, u64)> {
    let base = root.join("qualification/evidence");
    let (mut n, mut bytes) = (0, 0);
    let Ok(cases) = std::fs::read_dir(&base) else { return Ok((0, 0)) };
    for case in cases.filter_map(|e| e.ok()).filter(|e| e.path().is_dir()) {
        let mut runs: Vec<_> =
            std::fs::read_dir(case.path())?.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir()).collect();
        runs.sort();
        let Some(good) = runs.iter().rposition(|r| r.join("manifest.json").exists()) else { continue };
        for r in runs.drain(..good) {
            for f in std::fs::read_dir(&r)?.filter_map(|e| e.ok()) {
                bytes += f.metadata().map(|m| m.len()).unwrap_or(0);
            }
            n += 1;
            if !dry_run {
                std::fs::remove_dir_all(&r)?;
            }
        }
    }
    Ok((n, bytes))
}

#[cfg(test)]
mod prune_tests {
    use super::*;

    #[test]
    fn prune_keeps_the_newest_run_with_a_manifest_and_anything_newer() {
        let t = tempfile::tempdir().unwrap();
        let case = t.path().join("qualification/evidence/R0-x");
        for (run, manifest) in
            [("20261001T000000.000Z", true), ("20261002T000000.000Z", true), ("20261003T000000.000Z", false)]
        {
            std::fs::create_dir_all(case.join(run)).unwrap();
            if manifest {
                std::fs::write(case.join(run).join("manifest.json"), "{}").unwrap();
            }
        }
        // A case whose only run was killed before its manifest: nothing to keep it for, nothing deleted.
        std::fs::create_dir_all(t.path().join("qualification/evidence/R0-y/20261003T000000.000Z")).unwrap();
        assert_eq!(prune(t.path(), true).unwrap().0, 1, "dry run counts only the oldest");
        assert!(case.join("20261001T000000.000Z").exists(), "a dry run deletes nothing");
        assert_eq!(prune(t.path(), false).unwrap().0, 1);
        assert!(!case.join("20261001T000000.000Z").exists());
        assert!(case.join("20261002T000000.000Z/manifest.json").exists(), "the last good evidence is kept");
        assert!(case.join("20261003T000000.000Z").exists(), "a newer run without a manifest is kept");
        assert!(t.path().join("qualification/evidence/R0-y/20261003T000000.000Z").exists());
        assert_eq!(latest_run(t.path(), "R0-x").unwrap(), case.join("20261002T000000.000Z"));
    }
}
