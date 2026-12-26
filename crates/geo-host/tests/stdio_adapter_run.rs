//! End-to-end integration tests for `geo_host::adapter_run` against a real Go
//! `geo/2` stdio adapter built with `contracts/go/geoadapter`.

use geo_contracts::*;
use geo_host::adapter_run::*;
use geo_host::stdio::StdioAdapter;
use geo_search::conformance;
use std::path::PathBuf;
use std::process::Command as Process;
use std::sync::OnceLock;

fn example_adapter() -> &'static PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let local_go = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contracts/go");
        let sdk_go = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../geometer-sdk/go");
        let go_root = if local_go.join("go.mod").exists() { local_go } else { sdk_go };
        let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("example-go-adapter");
        let st = Process::new("go")
            .args(["build", "-o"])
            .arg(&out)
            .arg("./cmd/example-adapter")
            .current_dir(&go_root)
            .status()
            .expect("Go toolchain is needed to build contracts/go/cmd/example-adapter");
        assert!(st.success(), "go build ./cmd/example-adapter failed");
        out
    })
}

fn bin_str() -> String {
    example_adapter().to_string_lossy().into_owned()
}

#[test]
fn geoadapter_package_passes_conformance_and_dpor() {
    let mut cmd = Process::new(example_adapter());
    cmd.arg("-mode=clean");
    let mut adapter = StdioAdapter::spawn(&mut cmd).unwrap();
    let rep = conformance::check("example-go-adapter", &mut adapter, SearchBudget { trials: 50, permits: 500, depth: 16 });
    assert!(rep.passed(), "conformance findings: {:?}", rep.findings);
    assert!(adapter.undecodable.is_empty(), "{:?}", adapter.undecodable);
    assert_eq!(rep.probes.len(), 6, "{:?}", rep.probes);

    let mut opts = AdapterExploreOptions::new(bin_str(), vec!["-mode=clean".into()]);
    opts.strategy = SearchStrategy::SourceDpor;
    opts.trials = 32;
    let res = explore_adapter(&opts, &|_| {}).unwrap();
    assert_eq!(res.exit_code, 0, "{res:?}");
    assert_eq!(res.outcome, "clean");
    assert_eq!(res.conformance.as_ref().unwrap()["passed"], true);
    assert!(res.findings.is_empty());
    assert!(res.undecodable.is_empty());
}

#[test]
fn explore_finds_race_shrinks_and_replays_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let bundle_path = tmp.path().join("race-replay.json");

    let mut opts = AdapterExploreOptions::new(bin_str(), vec!["-mode=race".into(), "-extra=2".into()]);
    opts.strategy = SearchStrategy::SourceDpor;
    opts.trials = 64;
    opts.depth = 16;
    opts.shrink = true;
    opts.save_replay = Some(bundle_path.clone());

    let res = explore_adapter(&opts, &|_| {}).unwrap();
    assert_eq!(res.exit_code, 1, "{res:?}");
    assert_eq!(res.outcome, "violated");
    assert!(res.findings.iter().any(|f| f.rule == "no_lost_update" && f.gating), "{:?}", res.findings);

    let shrunk = res.shrunk.as_ref().expect("shrink summary");
    assert!(shrunk.accepted, "{shrunk:?}");
    assert!(
        shrunk.shrunk_forced < shrunk.original_forced,
        "expected schedule to shrink from {} forced steps, got {} ({:?})",
        shrunk.original_forced,
        shrunk.shrunk_forced,
        shrunk.forced
    );
    assert!(bundle_path.exists(), "replay bundle was not written");

    // Replay against buggy adapter -> reproduces (exit 0).
    let rep_buggy = replay_adapter(&AdapterReplayOptions {
        command: bin_str(),
        args: vec!["-mode=race".into(), "-extra=2".into()],
        bundle: bundle_path.clone(),
        rules: vec![],
    })
    .unwrap();
    assert!(rep_buggy.reproduced, "{rep_buggy:?}");
    assert!(rep_buggy.divergence.is_none(), "{rep_buggy:?}");
    assert_eq!(rep_buggy.exit_code, 0);

    // Replay against fixed (clean) adapter -> does not reproduce (exit 1).
    let rep_fixed = replay_adapter(&AdapterReplayOptions {
        command: bin_str(),
        args: vec!["-mode=clean".into(), "-extra=2".into()],
        bundle: bundle_path,
        rules: vec![],
    })
    .unwrap();
    assert!(!rep_fixed.reproduced, "{rep_fixed:?}");
    assert!(rep_fixed.divergence.is_none(), "{rep_fixed:?}");
    assert_eq!(rep_fixed.exit_code, 1);
}

#[test]
fn frontier_persistence_resumes_and_completes_search() {
    let tmp = tempfile::tempdir().unwrap();
    let frontier_path = tmp.path().join("frontier.json");

    // First run with trial budget = 1 (exhaustive on clean needs 3 trials).
    let mut opts1 = AdapterExploreOptions::new(bin_str(), vec!["-mode=clean".into()]);
    opts1.strategy = SearchStrategy::Exhaustive;
    opts1.trials = 1;
    opts1.depth = 16;
    opts1.frontier = Some(frontier_path.clone());

    let r1 = explore_adapter(&opts1, &|_| {}).unwrap();
    assert!(!r1.resumed_from_frontier);
    assert_eq!(r1.trials_run, 1);
    assert_eq!(r1.reach["finished"], false);
    assert_eq!(r1.reach["exhausted"], "trials");
    assert_eq!(r1.exit_code, 2);
    assert!(frontier_path.exists());

    // Resume from persisted frontier with extended trial budget = 10.
    let mut opts2 = AdapterExploreOptions::new(bin_str(), vec!["-mode=clean".into()]);
    opts2.strategy = SearchStrategy::Exhaustive;
    opts2.trials = 10;
    opts2.depth = 16;
    opts2.frontier = Some(frontier_path);

    let r2 = explore_adapter(&opts2, &|_| {}).unwrap();
    assert!(r2.resumed_from_frontier);
    assert_eq!(r2.trials_run, 2, "expected remaining 2 of 3 trials");
    assert_eq!(r2.reach["finished"], true);
    assert_eq!(r2.reach["trials"], "3");
    assert_eq!(r2.exit_code, 0);
}

#[test]
fn order_sensitive_monitor_exposes_disjoint_violation_under_dpor() {
    // Without --order-sensitive, disjoint writes to ledger/charge and ledger/refund commute under DPOR.
    let mut opts_no_mon = AdapterExploreOptions::new(bin_str(), vec!["-mode=disjoint".into()]);
    opts_no_mon.strategy = SearchStrategy::SourceDpor;
    opts_no_mon.trials = 16;
    let r_no_mon = explore_adapter(&opts_no_mon, &|_| {}).unwrap();
    assert_eq!(r_no_mon.exit_code, 0, "{r_no_mon:?}");
    assert_eq!(r_no_mon.trials_run, 1);

    // With --order-sensitive ledger, DPOR must explore both orderings and catches refund_after_charge!
    let mut opts_mon = AdapterExploreOptions::new(bin_str(), vec!["-mode=disjoint".into()]);
    opts_mon.strategy = SearchStrategy::SourceDpor;
    opts_mon.trials = 16;
    opts_mon.order_sensitive = vec!["ledger".into()];
    let r_mon = explore_adapter(&opts_mon, &|_| {}).unwrap();
    assert_eq!(r_mon.exit_code, 1, "{r_mon:?}");
    assert_eq!(r_mon.trials_run, 2);
    assert!(r_mon.findings.iter().any(|f| f.rule == "refund_after_charge"), "{:?}", r_mon.findings);
}

#[test]
fn ci_adapter_exit_codes_and_junit() {
    // Confirmed violation on lost-reply fault -> exit 1 + JUnit <failure>.
    let mut opts_fault = AdapterExploreOptions::new(bin_str(), vec!["-mode=fault".into()]);
    opts_fault.strategy = SearchStrategy::Exhaustive;
    opts_fault.trials = 16;
    let ci_fail = ci_adapter(&opts_fault, &|_| {});
    assert_eq!(ci_fail.exit_code, 1);
    assert!(ci_fail.junit.contains("<failure type=\"confirmed_failure\""), "{}", ci_fail.junit);
    assert!(ci_fail.junit.contains("at_most_once_refund"), "{}", ci_fail.junit);

    // Clean adapter -> exit 0, 0 failures.
    let mut opts_clean = AdapterExploreOptions::new(bin_str(), vec!["-mode=clean".into()]);
    opts_clean.strategy = SearchStrategy::SleepSets;
    opts_clean.trials = 16;
    let ci_ok = ci_adapter(&opts_clean, &|_| {});
    assert_eq!(ci_ok.exit_code, 0);
    assert!(ci_ok.junit.contains("failures=\"0\" errors=\"0\""), "{}", ci_ok.junit);

    // Missing executable -> exit 3 (infrastructure error).
    let opts_missing = AdapterExploreOptions::new("/nonexistent/geometer-adapter-bin", vec![]);
    let ci_infra = ci_adapter(&opts_missing, &|_| {});
    assert_eq!(ci_infra.exit_code, 3);
    assert!(ci_infra.junit.contains("type=\"infrastructure\""), "{}", ci_infra.junit);
}
