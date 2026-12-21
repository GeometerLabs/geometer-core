//! `geo status` (ADR-0048, plan section 9): the trust summary in the terminal, from the same host call as the
//! workspace's trust file. The finished check is synthetic (no container ran). Implementer-written.

#[path = "../../../crates/geo-host/tests/support/assessment_fixture.rs"]
mod fixture;

use fixture::*;
use geo_host::app::jobs;
use serde_json::Value as J;
use std::path::Path;
use std::process::Command;

fn geo(home: &Path, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_geo")).arg("--home").arg(home).args(args).output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into(),
        String::from_utf8_lossy(&o.stderr).into(),
    )
}

#[test]
fn status_prints_the_trust_summary_in_plain_words_and_as_json() {
    let w = world();
    finished_check(&w, "st1", "refund rr-1 committed twice", jobs::CheckState::Completed);
    let home = w.home_path.clone();

    let (code, out, err) = geo(&home, &["status", &w.project.root]);
    assert_eq!(code, 0, "{err}");
    for want in ["Agents", "What Guard does with each action now", "Latest check:", "No certificate yet.", "Next: "] {
        assert!(out.contains(want), "{want}\n{out}");
    }
    assert!(out.contains("Command: geo "), "the next step comes with its command\n{out}");
    assert!(!out.contains('%') && !out.to_lowercase().contains("safe"), "{out}");

    let (code, out, err) = geo(&home, &["status", &w.project.root, "--json"]);
    assert_eq!(code, 0, "{err}");
    let v: J = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!(v["project"]["id"], w.project.id.as_str());
    assert_eq!(v["gauges"]["assessment"]["state"], "found_problems");
    assert!(v["next"]["kind"].is_string() && v["agents"].is_array());
    // The same call the workspace makes gives the same summary.
    let lib = geo_host::trust::view(&w.home, &w.project.id).unwrap();
    assert_eq!(lib["gauges"]["assessment"], v["gauges"]["assessment"]);
    assert_eq!(lib["next"]["kind"], v["next"]["kind"]);
}

#[test]
fn status_of_a_project_nobody_has_checked_says_so_and_offers_the_first_step() {
    let w = world();
    let (code, out, _) = geo(&w.home_path, &["status", &w.project.root]);
    assert_eq!(code, 0);
    assert!(out.contains("No check of the agent has finished yet"), "{out}");
    assert!(out.contains("Next: Check this project") || out.contains("Next: Answer the question"), "{out}");
}
