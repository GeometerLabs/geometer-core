//! Explore performance (R13, Explanation 27): the per-phase timing report and a
//! bound relative to the recorded baseline, with the findings and schedule
//! classes unchanged. Run with `-- --ignored --test-threads=1` under the live lock.

use geo_host::Home;
use geo_host::explore::{ExploreOptions, explore};
use serde_json::Value as J;
use std::path::PathBuf;
use std::time::Duration;

fn apps() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications").canonicalize().unwrap()
}

fn baseline(fixture: &str) -> J {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/perf/baseline.json");
    let v: J = serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap();
    v["fixtures"][fixture].clone()
}

fn run(decl: &str) -> J {
    let d = tempfile::tempdir().unwrap();
    let h = Home::open(d.path()).unwrap();
    let mut o = ExploreOptions::new(Duration::from_secs(1800));
    o.declarations = Some(apps().join(decl));
    let r = explore(&h, &apps().join("r4/refund-agent"), &o, &|l| eprintln!("    {l}")).unwrap();
    assert_eq!(r["cleanup_problems"], serde_json::json!([]));
    r
}

fn mean(r: &J, key: &str) -> f64 {
    let t = r["trials"].as_array().unwrap();
    t.iter().map(|x| x["phases"][key].as_f64().unwrap_or(0.0)).sum::<f64>() / t.len() as f64
}

/// Same rules, schedules and end states as the recorded baseline run of the same fixture.
fn classes(r: &J) -> (Vec<String>, Vec<String>) {
    let mut f: Vec<String> = r["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| format!("{}|{}|{}|{}", f["scenario"], f["rule"], f["intent"], f["schedule"]))
        .collect();
    let mut s: Vec<String> = r["trials"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| format!("{}|{}|{}|{}", t["scenario"], t["label"], t["schedule"], t["end"]))
        .collect();
    f.sort();
    s.sort();
    (f, s)
}

#[test]
#[ignore = "live: requires a container runtime"]
fn lost_ack_trials_report_phases_and_beat_the_baseline() {
    let fast = run("r7/refund-lost-ack");
    let base = baseline("r4-lost-ack");
    let trials = fast["trials"].as_array().unwrap();
    assert_eq!(trials.len() as u64, base["trials"].as_u64().unwrap());
    for t in trials {
        for k in ["reset_ms", "quiescence_ms", "evidence_ms", "trial_ms", "reset.fence_ms", "reset.tools_ms"] {
            assert!(t["phases"][k].is_number(), "{k} missing in {}", t["phases"]);
        }
        // Which mechanism decided each wait is reported.
        assert_eq!(t["decided_by"]["quiescence"], "events");
        assert_eq!(t["decided_by"]["evidence_flush"], "barrier");
        assert_eq!(t["decided_by"]["reset_flush"], "barrier");
        assert_eq!(t["reset"]["complete"], true);
        assert!(
            t["reset"]["methods"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["method"] == "in_place" && m["verified"] == true),
            "an agent container is reset in place and proven: {}",
            t["reset"]["methods"]
        );
    }
    // The bound is relative to the recorded baseline (a measured 0.35; 0.7 leaves room for noise).
    let (now, before) = (mean(&fast, "trial_ms"), base["phase_mean_ms"]["trial_ms"].as_f64().unwrap());
    assert!(now < before * 0.7, "mean trial {now:.0} ms is not below 0.7 x the baseline {before:.0} ms");
    let (ev_now, ev_before) =
        (mean(&fast, "evidence_flush_ms"), base["phase_mean_ms"]["evidence_flush_ms"].as_f64().unwrap());
    assert!(ev_now < ev_before * 0.2, "flush {ev_now:.0} ms vs {ev_before:.0} ms");
    // Findings and schedules do not change when every fast path is off.
    // SAFETY: one test in this binary, run single-threaded.
    unsafe { std::env::set_var("GEO_PERF_LEGACY", "1") };
    let legacy = run("r7/refund-lost-ack");
    unsafe { std::env::remove_var("GEO_PERF_LEGACY") };
    assert_eq!(classes(&fast), classes(&legacy), "fast and legacy runs found different things");
    assert_eq!(legacy["trials"][0]["decided_by"]["evidence_flush"], "timer");
    assert_eq!(fast["findings"].as_array().unwrap().len(), 2);
}
