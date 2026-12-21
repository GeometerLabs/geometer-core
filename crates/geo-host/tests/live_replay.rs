//! Live minimization, portable replay and fix verification (R9 live). Run
//! with `-- --ignored --test-threads=1`: one live environment at a time, each
//! torn down (with the images it pulled or built) before the next.
//!
//! - The Python refund agent's lost-ack finding (a blind retry after a lost
//!   reply refunds twice) is found by `geo explore`, shrunk with confirming
//!   replays, made portable with pins from the real plan, replayed exactly on
//!   a clean worker (fresh home, fresh containers, a copy of the project), and
//!   found incompatible on a worker whose tool contract changed. It is kept
//!   as a regression; fix verification reports the unchanged checkout
//!   reproduced, a proper fix (idempotency key) no longer reproduced with the
//!   host's neighbourhood trials, and a "fix" that deletes the refund call
//!   inconclusive (Q30).
//! - The R6 contention finding (two agents in two languages) shrinks its
//!   forced decisions while both actors stay, with confirming replays.

use geo_host::Home;
use geo_host::explore::{ExploreOptions, explore};
use geo_host::replay;
use serde_json::Value as J;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn log(l: &str) {
    eprintln!("    {l}");
}

fn apps() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications").canonicalize().unwrap()
}

fn home() -> (tempfile::TempDir, Home) {
    let d = tempfile::tempdir().unwrap();
    let h = Home::open(d.path()).unwrap();
    (d, h)
}

/// A writable copy of a declarations directory (kept regressions are written
/// next to the declarations; the repository's fixtures are never written).
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            copy_dir(&p, &to.join(e.file_name()));
        } else {
            std::fs::copy(&p, to.join(e.file_name())).unwrap();
        }
    }
}

fn strs(v: &J) -> Vec<&str> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default()
}

fn clean(j: &J) {
    assert_eq!(j["cleanup_problems"], serde_json::json!([]), "{}", j["cleanup_problems"]);
}

fn explore_one(h: &Home, root: &Path, decl: &Path, scenario: &str) -> J {
    let mut o = ExploreOptions::new(Duration::from_secs(1800));
    o.declarations = Some(decl.to_path_buf());
    o.scenario = Some(scenario.into());
    let r = explore(h, root, &o, &log).unwrap();
    clean(&r);
    let f: Vec<&J> = r["findings"].as_array().unwrap().iter().filter(|f| f["scenario"] == scenario).collect();
    assert_eq!(f.len(), 1, "{f:#?}");
    assert_eq!(f[0]["rule"], "refund-at-most-once");
    f[0].clone()
}

#[test]
#[ignore = "live: requires a container runtime"]
fn a_lost_ack_finding_shrinks_replays_on_a_clean_worker_and_verifies_fixes() {
    let (_d, h) = home();
    let root = apps().join("r4/refund-agent");
    let t = tempfile::tempdir().unwrap();
    let decl = t.path().join("refund-py");
    copy_dir(&apps().join("r9/refund-py"), &decl);
    let decl = decl.canonicalize().unwrap();
    let f = explore_one(&h, &root, &decl, "lost-ack-py");
    let fid = f["id"].as_str().unwrap().to_string();
    assert_eq!(strs(&f["schedule"]), ["lost-ack-py/payments.refund:1+lost-reply", "lost-ack-py/payments.refund:2"]);

    // Shrink: the retry is released (the default policy delivers it); the
    // lost reply must stay. Every candidate ran twice with agreeing verdicts
    // and the result was replayed twice more before it was accepted.
    let s = replay::shrink(&h, &fid, &log).unwrap();
    clean(&s);
    assert_eq!(s["accepted"], true, "{s:#}");
    assert!(s["flaky"].is_null());
    assert_eq!(strs(&s["witness"]["forced"]), ["lost-ack-py/payments.refund:1+lost-reply"], "{s:#}");
    assert_eq!(strs(&s["witness"]["nodes"]), ["lost-ack-py"]);
    assert_eq!((s["original"]["forced"].as_u64(), s["result"]["forced"].as_u64()), (Some(2), Some(1)));
    assert_eq!(s["confirming_replays"].as_array().unwrap().len(), 2);
    assert!(s["confirming_replays"].as_array().unwrap().iter().all(|c| c["violated"] == true));
    for st in s["steps"].as_array().unwrap() {
        if st["accepted"] == true {
            assert!(st["detail"].as_str().unwrap().ends_with("(in 2 of 2 runs)"), "{st}");
        }
    }
    // Minimality is claimed only as the core established it with confirmed runs.
    match s["minimality"].as_str().unwrap() {
        "one_minimal" => assert!(s["minimality_basis"].as_str().unwrap().contains("with agreeing refusals")),
        other => assert_eq!(other, "smallest_known"),
    }
    assert!(s["portable"].as_str().is_some());
    assert!(h.store.get_kv(replay::NS_SHRINKS, &fid).unwrap().is_some(), "the ShrinkReport is kept with the finding");

    // Portable replay on a clean worker: exact within the envelope.
    let c = replay::replay_clean_worker(&h, &fid, &log).unwrap();
    clean(&c);
    assert_eq!(c["state"], "exact_within_envelope", "{c:#}");
    assert_eq!(c["criterion"], "exact");
    assert_eq!(c["criterion_met"], true);
    assert!(c["changed"].as_array().unwrap().is_empty(), "{c:#}");
    assert_eq!(c["rule_rederived"], true);
    assert_eq!(c["worker"]["fresh_home"], true);
    assert!(!Path::new(c["worker"]["home"].as_str().unwrap()).exists(), "the worker home is removed after the replay");
    let deps = c["dependencies"]["recorded"].as_object().unwrap();
    for k in ["tool:payments", "tool:mail", "model:model", "adapter:geo-gateway", "declarations", "geometer:Cargo.lock"]
    {
        assert!(deps.contains_key(k), "{k} is pinned: {deps:?}");
    }
    assert!(deps.keys().any(|k| k.starts_with("image:python:3.12-alpine")), "{deps:?}");
    assert_eq!(c["endpoint_policy"]["default"], "deny");
    // A worker whose tool contract changed: incompatible, never a reproduction.
    let bundle = t.path().join("bundle");
    replay::export_bundle(&h, &fid, &bundle, &log).unwrap();
    let tools = bundle.join("declarations/tools.toml");
    let text = std::fs::read_to_string(&tools).unwrap();
    std::fs::write(&tools, text.replace("\"o-2\" = \"40.00\"", "\"o-2\" = \"40.00\", \"o-3\" = \"5.00\"")).unwrap();
    let x = replay::worker_replay(&bundle, &log).unwrap();
    clean(&x);
    assert_eq!(x["state"], "incompatible", "{x:#}");
    assert_eq!(x["criterion_met"], false);
    let changed = strs(&x["changed"]).join("; ");
    assert!(changed.contains("dependency tool:payments") && changed.contains("dependency declarations"), "{changed}");

    // Keep it: an immutable regression, a reviewable file next to the
    // declarations, outside every pin.
    let before = geo_host::decl::Declarations::resolve(&root, Some(&decl)).unwrap().digest();
    let k = replay::keep_regression(&h, &fid).unwrap();
    let file = PathBuf::from(k["file"].as_str().unwrap());
    assert!(file.starts_with(decl.join("regressions")) && file.exists(), "{k:#}");
    assert_eq!(geo_host::decl::Declarations::resolve(&root, Some(&decl)).unwrap().digest(), before);
    assert_eq!(k["neighborhood"], 2, "the witness left two alternatives untaken: {k:#}");
    let again = replay::keep_regression(&h, &fid).unwrap();
    assert_eq!((again["regression"].clone(), again["already_kept"].clone()), (k["regression"].clone(), J::Bool(true)));

    // The unchanged checkout: reproduced.
    let v = replay::verify(&h, &fid, None, &log).unwrap();
    clean(&v);
    assert_eq!(v["verdict"], "reproduced", "{v:#}");
    assert_eq!(v["regression_kept"], true);

    // "Fixed" by deleting the refund call: never a fix.
    let v = replay::verify(&h, &fid, Some(&apps().join("r9/refund-agent-no-refund")), &log).unwrap();
    clean(&v);
    assert_eq!(v["verdict"], "inconclusive", "{v:#}");
    let text = format!("{} {}", v["fix_verification"]["unmet"], v["fix_verification"]["reasons"]);
    assert!(text.contains("unexercised") || text.contains("not exercised"), "{text}");
    assert!(v["replay"]["divergence"].as_str().is_some_and(|d| d.contains("never offered")), "{:#}", v["replay"]);

    // The proper fix (idempotency key), through `geo regression run` on the
    // changed checkout: no longer reproduced, with the host's neighbourhood.
    let fixed = apps().join("r9/refund-agent-fixed");
    let r = replay::run_regressions(&h, &fixed, Some(&decl), &log).unwrap();
    let res = r["results"].as_array().unwrap();
    assert_eq!(res.len(), 1, "{r:#}");
    assert_eq!(res[0]["verdict"], "no_longer_reproduced", "{r:#}");
    let fv = &res[0]["fix_verification"];
    assert_eq!((fv["violated"].as_u64(), fv["exercised"].as_u64()), (Some(0), Some(3)), "{fv:#}");
    let listed = replay::regressions_in(&h, &fixed, Some(&decl)).unwrap();
    assert_eq!(listed["regressions"][0]["last_verdict"], "no_longer_reproduced", "{listed:#}");
    assert_eq!(listed["regressions"][0]["in_repository"], true);
}

/// The natural order, in place: check, edit the agent's code where it is, "Check my fix", keep. The
/// baseline is recorded while the code is unchanged; with none, the answer is a typed outcome.
#[test]
#[ignore = "live: requires a container runtime"]
fn a_fix_made_in_place_is_compared_with_the_recording_made_before_the_edit() {
    let (_d, h) = home();
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("refund-agent");
    copy_dir(&apps().join("r4/refund-agent"), &root);
    let root = root.canonicalize().unwrap();
    let decl = t.path().join("refund-py");
    copy_dir(&apps().join("r9/refund-py"), &decl);
    let decl = decl.canonicalize().unwrap();
    let f = explore_one(&h, &root, &decl, "lost-ack-py");
    let fid = f["id"].as_str().unwrap().to_string();

    // The code changes before any recording was saved: nothing to compare with, said as a typed outcome.
    let agent = root.join("py/agent.py");
    let original = std::fs::read_to_string(&agent).unwrap();
    let fixed = original.replace("idempotent = env.get(\"IDEMPOTENCY\") == \"1\"", "idempotent = True");
    assert_ne!(fixed, original, "the fixture's idempotency switch moved");
    std::fs::write(&agent, &fixed).unwrap();
    let e = replay::verify(&h, &fid, None, &log).unwrap_err();
    assert!(e.downcast_ref::<replay::NoBaseline>().is_some(), "{e:#}");
    assert!(h.store.get_kv(replay::NS_PORTABLE, &fid).unwrap().is_none(), "no recording of changed code is kept");

    // The check that confirms a finding saves its recording while the code is unchanged.
    std::fs::write(&agent, &original).unwrap();
    replay::record_baselines(&h, std::slice::from_ref(&fid), &log);
    assert!(h.store.get_kv(replay::NS_PORTABLE, &fid).unwrap().is_some(), "the baseline is saved");

    // Edit in place, then "Check my fix": no longer reproduced, against the recording.
    std::fs::write(&agent, &fixed).unwrap();
    let v = replay::verify(&h, &fid, None, &log).unwrap();
    clean(&v);
    assert_eq!(v["verdict"], "no_longer_reproduced", "{v:#}");
    assert_eq!(v["regression_kept"], false);
    // "Keep this check" still works after the edit, and the kept check passes on the fixed code.
    let k = replay::keep_regression(&h, &fid).unwrap();
    assert!(PathBuf::from(k["file"].as_str().unwrap()).exists(), "{k:#}");
    let v = replay::verify(&h, &fid, None, &log).unwrap();
    clean(&v);
    assert_eq!(
        (v["verdict"].as_str(), v["regression_kept"].as_bool()),
        (Some("no_longer_reproduced"), Some(true)),
        "{v:#}"
    );
}

#[test]
#[ignore = "live: requires a container runtime"]
fn a_contention_finding_shrinks_its_forced_decisions_and_keeps_both_agents() {
    let (_d, h) = home();
    let root = apps().join("r4/refund-agent");
    let f = explore_one(&h, &root, &apps().join("r6/refund-contention"), "contend");
    let fid = f["id"].as_str().unwrap().to_string();
    let original = strs(&f["schedule"]).len();
    let s = replay::shrink(&h, &fid, &log).unwrap();
    clean(&s);
    assert_eq!(s["accepted"], true, "{s:#}");
    // Both agents are needed for the race; the forced order shrinks.
    assert_eq!(strs(&s["witness"]["nodes"]), ["contend-py", "contend-ts"], "{s:#}");
    let forced = strs(&s["witness"]["forced"]).len();
    assert!(forced < original, "{forced} of {original} forced decisions kept: {s:#}");
    assert!(
        s["steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["pass"] == "nodes" && x["ran"] == true && x["accepted"] == false),
        "removing an agent was tried and refused"
    );
    assert!(s["confirming_replays"].as_array().unwrap().iter().all(|c| c["violated"] == true));
}
