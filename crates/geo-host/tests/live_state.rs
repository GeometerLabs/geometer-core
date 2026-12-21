//! R8 live parts: rules that read state run live. `geo explore` on a stateful
//! fixture (qualification/applications/r8/desk-state: a Python chat agent and
//! a Node worker draining a Postgres job queue) reads observer snapshots
//! before and after every trial; a state candidate lifted from the project's
//! test assertions is violated on one interleaving and reported as a
//! candidate finding that gates nothing; `geo workload run` reads the same
//! state and reports the same candidate; once the exact meaning is accepted
//! and CI-enabled in review, the same finding is approved and gates.
//! Run with `-- --ignored --test-threads=1`.

use geo_contracts::*;
use geo_host::Home;
use geo_host::explore::{ExploreOptions, explore};
use serde_json::Value as J;
use std::path::PathBuf;
use std::time::Duration;

fn log(l: &str) {
    eprintln!("    {l}");
}

fn apps() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications").canonicalize().unwrap()
}

const NS: &str = "desk-db.refund_jobs";

fn gates(r: &J) -> bool {
    // The CLI's rule (geo explore / geo workload run): approved findings fail
    // the command, candidate findings never do.
    r["findings"].as_array().unwrap().iter().any(|f| f["intent"] != "candidate_rule")
}

fn explore_idem(h: &Home) -> J {
    let mut o = ExploreOptions::new(Duration::from_secs(1800));
    o.scenario = Some("desk-idem".into());
    let r = explore(h, &apps().join("r8/desk-state"), &o, &log).unwrap();
    assert_eq!(r["cleanup_problems"], serde_json::json!([]), "{}", r["cleanup_problems"]);
    r
}

#[test]
#[ignore = "live: requires a container runtime"]
fn state_candidates_run_live_and_gate_only_once_ci_enabled() {
    let d = tempfile::tempdir().unwrap();
    let h = Home::open(d.path()).unwrap();
    let root = apps().join("r8/desk-state");
    // The candidate: tests/test_desk.py's membership assertion on status, a
    // value domain over the desk database the store does not enforce.
    let p = geo_host::rules::propose_project(&root).unwrap();
    let c = p
        .proposals
        .candidates
        .iter()
        .find(|c| matches!(&c.rule.meaning.body, RuleBody::ValueDomain { ns, column, .. } if ns == NS && column == "status"))
        .expect("a value-domain candidate on refund_jobs.status");
    assert!(c.sources.iter().any(|s| s.span.path == "tests/test_desk.py"), "{:?}", c.sources);
    assert!(c.sources.iter().all(|s| s.enforced_by.is_none()), "the store does not enforce it");
    let rule = c.rule.id.to_string();

    // 1. Explore reads observer state around every trial; the candidate is
    //    violated where the worker records `duplicate`; nothing gates.
    let r = explore_idem(&h);
    let trials = r["trials"].as_array().unwrap();
    assert_eq!(trials.len(), 6, "six interleavings of the agent and the worker");
    for t in trials {
        let st = &t["observer_state"];
        assert!(st["namespaces"].as_array().unwrap().iter().any(|n| n == NS), "{t:#}");
        let notes: Vec<&str> = st["notes"].as_array().unwrap().iter().map(|n| n.as_str().unwrap()).collect();
        assert!(notes.iter().any(|n| n.starts_with("baseline state read")), "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("final state read")), "{notes:?}");
    }
    let verdict = |t: &J| {
        t["checks"].as_array().unwrap().iter().find(|c| c["rule"] == rule.as_str()).map(|c| c["verdict"].clone())
    };
    let violated = trials.iter().filter(|t| verdict(t) == Some(J::from("violated"))).count();
    let satisfied = trials.iter().filter(|t| verdict(t) == Some(J::from("satisfied_on_observed_execution"))).count();
    let details: Vec<J> = trials
        .iter()
        .map(|t| {
            serde_json::json!({"label": t["label"], "check": t["checks"].as_array().unwrap().iter().find(|c| c["rule"] == rule.as_str()),
                "notes": t["observer_state"]["notes"]})
        })
        .collect();
    assert!(violated >= 1 && violated + satisfied == 6, "{violated} violated, {satisfied} satisfied: {details:#?}");
    let f: Vec<&J> = r["findings"].as_array().unwrap().iter().collect();
    assert_eq!(f.len(), 1, "idempotency keys: no double refund; only the state candidate: {f:#?}");
    assert_eq!((f[0]["rule"].as_str(), f[0]["intent"].as_str()), (Some(rule.as_str()), Some("candidate_rule")));
    assert!(!gates(&r), "a candidate finding never gates");

    // 2. geo workload run reads the same state: the agent refunds, then the
    //    worker finds the refund and records `duplicate`.
    let opts = geo_host::workload::RunOptions {
        recipes: vec![],
        compose: vec![vec!["task.desk-agent-idem".into(), "task.desk-worker-idem".into()]],
        repeat: 1,
        until_contention: false,
        config: None,
        declarations: None,
    };
    let w = geo_host::workload::run(&h, &root, &opts, &log).unwrap();
    assert_eq!(w["cleanup_problems"], serde_json::json!([]));
    let a = &w["runs"][0]["attempts"][0];
    assert!(a["observer_state"]["namespaces"].as_array().unwrap().iter().any(|n| n == NS), "{a:#}");
    let wf: Vec<&J> = a["findings"].as_array().unwrap().iter().filter(|x| x["rule"] == rule.as_str()).collect();
    assert_eq!(wf.len(), 1, "{a:#}");
    assert_eq!(wf[0]["intent"], "candidate_rule");
    assert!(!a["findings"].as_array().unwrap().iter().any(|x| x["intent"] == "approved_rule"), "{a:#}");

    // 3. Review accepts the exact meaning and enables it in CI: the same
    //    violation is now an approved finding that fails the command.
    let reviewer = "qualification";
    geo_host::rules::review(&h, &p, &rule, geo_host::rules::Decision::Accept, reviewer, "the form's states").unwrap();
    let e = geo_host::rules::review(&h, &p, &rule, geo_host::rules::Decision::EnableCi, reviewer, "gate it").unwrap();
    assert_eq!(e["gates_ci"], true);
    let r = explore_idem(&h);
    let f: Vec<&J> = r["findings"].as_array().unwrap().iter().filter(|x| x["rule"] == rule.as_str()).collect();
    assert_eq!(f.len(), 1);
    assert_eq!(f[0]["intent"], "approved_rule");
    assert!(gates(&r), "a CI-enabled rule's finding gates");
}

/// Static: the candidate `geo rules propose` lists is the rule Explore runs
/// (same id and meaning), a candidate until reviewed.
#[test]
fn the_state_candidate_is_in_the_rule_set_explore_runs() {
    let d = tempfile::tempdir().unwrap();
    let h = Home::open(d.path()).unwrap();
    let root = apps().join("r8/desk-state").canonicalize().unwrap();
    let p = geo_host::rules::propose_project(&root).unwrap();
    let ids: Vec<String> =
        p.proposals.candidates.iter().map(|c| format!("{} {}", c.rule.id, c.rule.meaning.body.kind())).collect();
    let g = geo_discover::discover(&root, &Default::default()).unwrap();
    let spec = geo_env::plan::plan_with_declarations(&root, &g, None).unwrap().spec;
    let rules = geo_host::rules::explore_rules_with(&h, &root, &spec, &root.join(".geometer/rules.toml")).unwrap();
    let run: Vec<String> =
        rules.iter().map(|r| format!("{} {} {}", r.id, r.meaning.body.kind(), r.intent.as_str())).collect();
    let c = p
        .proposals
        .candidates
        .iter()
        .find(|c| matches!(&c.rule.meaning.body, RuleBody::ValueDomain { ns, column, .. } if ns == NS && column == "status"))
        .unwrap_or_else(|| panic!("proposed: {ids:#?}"));
    let r = rules.iter().find(|r| r.digest == c.rule.digest).unwrap_or_else(|| panic!("explore runs: {run:#?}"));
    assert_eq!((r.id.as_str(), r.intent), (c.rule.id.as_str(), IntentLevel::CandidateRule), "{run:#?}");
    assert_eq!(geo_host::rules::state_namespaces(std::slice::from_ref(r)), [NS]);
}
