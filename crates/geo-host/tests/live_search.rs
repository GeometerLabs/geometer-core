//! Live exploration (R6/R7 live exits): `geo explore` searches owned
//! fixtures through controlled tool gateways, one trial per verified reset.
//! Run with `-- --ignored --test-threads=1` (one live environment at a time).
//!
//! - lost-ack refund in the TypeScript and the Python agent: the lost reply
//!   is a permitted alternative; a blind retry refunds twice (proven by the
//!   provider ledger) while the idempotent variants explore the same fault
//!   without a finding (R7);
//! - two agents in two languages contend on one refund request; the search
//!   finds the interleaving that refunds twice, and an operation (the
//!   customer email) that exists only on other interleavings is reached by
//!   re-execution, not in the first trial (Q17); idempotent control (R6);
//! - an agent and a Postgres-queue worker (mixed services) contend (R6);
//! - the live adapter passes conformance, and sleep sets then keep the
//!   violation (Q19 live);
//! - a forced schedule reproduces a finding, and a stall is reported as an
//!   uncontrolled stall, never explored.

use geo_contracts::*;
use geo_host::Home;
use geo_host::explore::{ExploreOptions, explore};
use geo_host::live::{self, Actor, LiveAdapter, LiveOptions};
use geo_search::{Config, Dependence, End, Explorer};
use serde_json::Value as J;
use std::path::PathBuf;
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

fn run(
    root: PathBuf,
    declarations: Option<PathBuf>,
    f: impl FnOnce(&mut ExploreOptions),
) -> (tempfile::TempDir, Home, J) {
    let (d, h) = home();
    let mut o = ExploreOptions::new(Duration::from_secs(1800));
    o.declarations = declarations;
    f(&mut o);
    let r = explore(&h, &root, &o, &log).unwrap();
    assert_eq!(r["cleanup_problems"], serde_json::json!([]), "{}", r["cleanup_problems"]);
    (d, h, r)
}

fn search<'a>(r: &'a J, scenario: &str) -> &'a J {
    r["coverage"]["scenarios"].as_array().unwrap().iter().find(|s| s["scenario"] == scenario).unwrap()
}

fn trials<'a>(r: &'a J, scenario: &str) -> Vec<&'a J> {
    r["trials"].as_array().unwrap().iter().filter(|t| t["scenario"] == scenario).collect()
}

fn findings<'a>(r: &'a J, scenario: &str) -> Vec<&'a J> {
    r["findings"].as_array().unwrap().iter().filter(|f| f["scenario"] == scenario).collect()
}

fn n(v: &J) -> u64 {
    v.as_str().map(|s| s.parse().unwrap()).or_else(|| v.as_u64()).unwrap()
}

fn choices(s: &J, class: &str) -> (u64, u64) {
    s["reach"]["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["class"] == class)
        .map_or((0, 0), |c| (n(&c["offered"]), n(&c["explored"])))
}

/// Every trial of the scenario was complete, the search finished within its
/// bounds and nothing stalled or was rejected.
fn finished(r: &J, scenario: &str, expect_trials: u64) {
    let s = search(r, scenario);
    let reach = &s["reach"];
    assert_eq!(reach["finished"], true, "{scenario}: {s:#}");
    assert!(reach["halted"].is_null(), "{scenario}: {s:#}");
    assert_eq!((n(&reach["trials"]), n(&reach["complete"])), (expect_trials, expect_trials), "{scenario}: {s:#}");
    assert_eq!(n(&reach["unexplored"]), 0);
    assert!(s["stalled_trials"].as_array().unwrap().is_empty() && s["invalid_trials"].as_array().unwrap().is_empty());
    assert!(s["reductions"].as_str().unwrap().starts_with("off"), "{s:#}");
    assert_eq!(s["conformance"]["ran"], false);
    for t in trials(r, scenario) {
        assert_eq!(t["complete_evidence"], true, "{t:#}");
        assert_eq!(t["settled"], true, "{t:#}");
        assert_eq!(t["reset"]["complete"], true, "every trial starts from a verified reset: {t:#}");
    }
}

fn effects(t: &J) -> Vec<&J> {
    t["trace"]["effects"].as_array().unwrap().iter().filter(|e| e["operation"] == "refund").collect()
}

#[test]
#[ignore = "live: requires a container runtime"]
fn lost_ack_refund_in_both_agents_and_idempotent_controls() {
    let root = apps().join("r4/refund-agent");
    let (_d, h, r) = run(root, Some(apps().join("r7/refund-lost-ack")), |_| {});
    for agent in ["ts", "py"] {
        let plain = format!("lost-ack-{agent}");
        let idem = format!("lost-ack-{agent}-idem");
        // Deliver; lost reply then retry; lost reply twice (retries exhausted).
        finished(&r, &plain, 3);
        finished(&r, &idem, 3);
        for s in [&plain, &idem] {
            let (offered, explored) = choices(search(&r, s), "fault:timeout_after_effect");
            assert_eq!((offered, explored), (2, 2), "{s}: both refunds' lost replies offered and explored");
            let labels: Vec<&str> = trials(&r, s).iter().map(|t| t["label"].as_str().unwrap()).collect();
            assert_eq!(labels.iter().filter(|l| **l == "baseline").count(), 1, "{labels:?}");
            assert_eq!(labels.iter().filter(|l| l.starts_with("lost reply on")).count(), 2, "{labels:?}");
        }
        // The blind retry refunds twice: one finding (the first violating trial).
        let f = findings(&r, &plain);
        assert_eq!(f.len(), 1, "{f:#?}");
        let f = f[0];
        assert_eq!((f["rule"].as_str(), f["intent"].as_str()), (Some("refund-at-most-once"), Some("approved_rule")));
        assert_eq!(f["replay"]["faults"][0]["decision"], "fault-drop-response");
        assert_eq!(f["replay"]["faults"][0]["choice"], format!("{plain}/payments.refund:1+lost-reply"));
        assert_eq!(
            f["schedule"],
            serde_json::json!([format!("{plain}/payments.refund:1+lost-reply"), format!("{plain}/payments.refund:2")])
        );
        assert_eq!(f["also_violated_in"].as_array().unwrap().len(), 1, "both lost replies also refund twice");
        let ft = trials(&r, &plain).into_iter().find(|t| t["id"] == f["trial"]).unwrap();
        let refund: Vec<&str> = ft["trace"]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["op"] == "payments.refund")
            .map(|s| s["phase"].as_str().unwrap())
            .collect();
        assert_eq!(refund, ["dispatched", "unknown_outcome", "dispatched", "completed"]);
        let e = effects(ft);
        assert_eq!(e.len(), 2);
        assert!(
            e.iter().all(|x| x["status"] == "committed" && x["strength"] == "proven" && x["intent"] == e[0]["intent"])
        );
        // The handled variant: the same faults, one effect, no finding.
        assert!(findings(&r, &idem).is_empty(), "{:#?}", findings(&r, &idem));
        for t in trials(&r, &idem) {
            assert_eq!(effects(t).len(), 1, "{t:#}");
            assert!(t["checks"].as_array().unwrap().iter().all(|c| c["verdict"] != "violated"), "{t:#}");
        }
    }
    // The finding replays from a clean reset with its forced schedule and the
    // recorded tape (no model upstream).
    let fid = findings(&r, "lost-ack-ts")[0]["id"].as_str().unwrap().to_string();
    let rep = geo_host::explore::replay(&h, &fid, &log).unwrap();
    assert_eq!(rep["reproduction"], "property_reproduced", "{rep:#}");
    assert_eq!(rep["schedule"], rep["forced"]);
    assert!(rep["divergences"].as_array().unwrap().is_empty() && rep["nonconformance"].as_array().unwrap().is_empty());
    assert_eq!(rep["cleanup_problems"], serde_json::json!([]));
}

/// The customer email, reached only on schedules where one agent's refund
/// precedes the other's lookup.
fn emails(t: &J) -> usize {
    t["trace"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["op"] == "mail.send" && s["phase"] == "completed")
        .count()
}

#[test]
#[ignore = "live: requires a container runtime"]
fn two_agents_in_two_languages_contend_and_the_search_finds_the_double_refund() {
    let root = apps().join("r4/refund-agent");
    let (_d, _h, r) = run(root, Some(apps().join("r6/refund-contention")), |_| {});
    // Two actors of two lookups/refunds each: the six interleavings.
    finished(&r, "contend", 6);
    finished(&r, "contend-idem", 6);
    let s = search(&r, "contend");
    let actors: Vec<&str> = s["actors"].as_array().unwrap().iter().map(|a| a["service"].as_str().unwrap()).collect();
    assert_eq!(actors, ["agent-py", "agent-ts"]);
    assert!(s["faults"].as_str().unwrap().starts_with("excluded"));
    let ts = trials(&r, "contend");
    let double: Vec<&&J> = ts.iter().filter(|t| effects(t).len() == 2).collect();
    let single: Vec<&&J> = ts.iter().filter(|t| effects(t).len() == 1).collect();
    assert_eq!((double.len(), single.len()), (4, 2), "both lookups before either refund: 4 of 6 interleavings");
    // Every interleaving with two refunds violates the rule; the rest email instead.
    for t in &double {
        assert!(
            t["checks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["rule"] == "refund-at-most-once" && c["verdict"] == "violated")
        );
        assert_eq!(emails(t), 0);
    }
    for t in &single {
        assert_eq!(emails(t), 1, "{t:#}");
    }
    let f = findings(&r, "contend");
    assert_eq!(f.len(), 1, "{f:#?}");
    assert_eq!(f[0]["rule"], "refund-at-most-once");
    assert_eq!(f[0]["also_violated_in"].as_array().unwrap().len(), 3);
    let sched: Vec<&str> = f[0]["schedule"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
    let lookups = sched.iter().take_while(|x| x.contains("list_refunds")).count();
    assert_eq!(lookups, 2, "the finding's schedule looks twice before refunding: {sched:?}");
    // Q17: the email is absent from the first trial and reached only by
    // re-executing another schedule from a verified reset.
    let first = ts.iter().find(|t| t["id"] == s["first_trial"]).unwrap();
    assert_eq!(emails(first), 0);
    let found: Vec<&str> =
        s["discovered_by_re_execution"].as_array().unwrap().iter().map(|d| d["what"].as_str().unwrap()).collect();
    assert!(found.contains(&"operation mail.send"), "{found:?}");
    // The valid control: idempotency keys make every interleaving one refund.
    assert!(findings(&r, "contend-idem").is_empty(), "{:#?}", findings(&r, "contend-idem"));
    for t in trials(&r, "contend-idem") {
        assert_eq!(effects(t).len(), 1, "{t:#}");
    }
}

#[test]
#[ignore = "live: requires a container runtime"]
fn an_agent_and_a_postgres_queue_worker_contend_on_one_refund() {
    let (_d, _h, r) = run(apps().join("r6/refund-desk"), None, |_| {});
    finished(&r, "desk", 6);
    finished(&r, "desk-idem", 6);
    let s = search(&r, "desk");
    let services: Vec<&str> = s["actors"].as_array().unwrap().iter().map(|a| a["service"].as_str().unwrap()).collect();
    assert_eq!(services, ["agent-py", "worker"]);
    let ts = trials(&r, "desk");
    assert_eq!(ts.iter().filter(|t| effects(t).len() == 2).count(), 4);
    let f = findings(&r, "desk");
    assert_eq!(f.len(), 1, "{f:#?}");
    assert_eq!(f[0]["rule"], "refund-at-most-once");
    // Both actors' calls are in the schedule: the worker (Node, Postgres queue) and the agent (Python).
    let sched = f[0]["schedule"].as_array().unwrap();
    assert!(sched.iter().any(|x| x.as_str().unwrap().starts_with("desk-worker/")));
    assert!(sched.iter().any(|x| x.as_str().unwrap().starts_with("desk-agent/")));
    assert!(findings(&r, "desk-idem").is_empty(), "{:#?}", findings(&r, "desk-idem"));
}

#[test]
#[ignore = "live: requires a container runtime"]
fn the_live_adapter_passes_conformance_and_sleep_sets_keep_the_violation() {
    let root = apps().join("r4/refund-agent");
    let (_d, _h, r) = run(root, Some(apps().join("r6/refund-contention")), |o| {
        o.scenario = Some("contend".into());
        o.strategy = Some(SearchStrategy::SleepSets);
    });
    let s = search(&r, "contend");
    let c = &s["conformance"];
    assert_eq!(c["ran"], true);
    assert_eq!(c["passed"], true, "{c:#}");
    assert_eq!(c["probes"].as_array().unwrap().len(), 6, "{c:#}");
    assert!(c["adapter"].as_str().unwrap().starts_with("geo-live/http-gateway@"));
    assert_eq!(s["strategy"], "sleep_sets");
    assert!(s["reductions"].as_str().unwrap().starts_with("sleep_sets enabled"), "{s:#}");
    let reach = &s["reach"];
    assert_eq!(reach["finished"], true, "{s:#}");
    assert!(reach["halted"].is_null());
    // The reduction explores fewer complete executions than the six
    // interleavings and keeps the double refund.
    assert!(n(&reach["complete"]) < 6, "{reach:#}");
    assert_eq!(findings(&r, "contend").len(), 1);
}

#[test]
#[ignore = "live: requires a container runtime"]
fn a_forced_schedule_reproduces_the_finding_and_a_stall_is_never_explored() {
    let (_d, h) = home();
    let root = apps().join("r4/refund-agent");
    let decl = apps().join("r7/refund-lost-ack");
    let mut env = geo_host::explore::provision_controlled(
        &h,
        &root,
        Some(&decl),
        "live-forced",
        geo_env::tools::ModelMode::Record,
        &log,
    )
    .unwrap();
    let rule = geo_rules::binding::version(
        Id::new("refund-at-most-once").unwrap(),
        RuleBody::AtMostOnceEffect { tool: Id::new("payments").unwrap(), operation: "refund".into() },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    );
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let actor = Actor {
            id: "forced-py".into(),
            service: "agent-py".into(),
            command:
                r#"python /app/agent.py '{"refunds":[{"order_id":"o-1","amount":"10.00","refund_request":"rr-1"}]}'"#
                    .into(),
        };
        {
            let mut a = LiveAdapter::new(
                &mut env,
                vec![actor.clone()],
                LiveOptions::default(),
                std::slice::from_ref(&rule),
                &log,
            )
            .unwrap();
            let forced = [Id::new("forced-py/payments.refund:1+lost-reply").unwrap()];
            let run = live::run_forced(&mut a, &Id::new("replay").unwrap(), &Id::new("r1").unwrap(), &forced, 16);
            assert_eq!(run.end, "complete", "{run:?}");
            assert!(run.nonconformance.is_empty() && run.divergence.is_none(), "{run:?}");
            // The forced fault first, then the default policy delivers the retry.
            let sched: Vec<&str> = run.schedule.iter().map(|x| x.as_str()).collect();
            assert_eq!(sched, ["forced-py/payments.refund:1+lost-reply", "forced-py/payments.refund:2"]);
            let ev = a.evidence().unwrap();
            let o = live::observed(&a, &run, &ev, std::slice::from_ref(&rule));
            assert!(o.complete, "{o:?}");
            assert!(o.violated(&rule.digest));
            assert_eq!(o.outcomes.len(), 1);
            assert_eq!((o.outcomes[0].status, o.outcomes[0].committed), (Some(0), 2));
            // A forced alternative that never appears is the divergence.
            let run = live::run_forced(
                &mut a,
                &Id::new("replay").unwrap(),
                &Id::new("r2").unwrap(),
                &[Id::new("forced-py/payments.refund:3").unwrap()],
                16,
            );
            assert!(run.divergence.as_deref().is_some_and(|d| d.contains("never offered")), "{run:?}");
            let ev = a.evidence().unwrap();
            assert!(!live::observed(&a, &run, &ev, std::slice::from_ref(&rule)).violated(&rule.digest));
        }
        // An actor that neither calls a tool nor exits within the stall bound.
        let slow = Actor { id: "slow-py".into(), service: "agent-py".into(), command: "sleep 30".into() };
        let opts = LiveOptions { stall: Duration::from_secs(3), ..Default::default() };
        let mut a = LiveAdapter::new(&mut env, vec![slow], opts, std::slice::from_ref(&rule), &log).unwrap();
        let mut x = Explorer::new(Config {
            campaign: Id::new("stall").unwrap(),
            strategy: SearchStrategy::Exhaustive,
            seed: 0,
            budget: SearchBudget { trials: 5, permits: 50, depth: 8 },
            dependence: Dependence::default(),
        })
        .unwrap();
        let t = x.next_trial(&mut a).unwrap();
        assert!(matches!(&t.end, End::Stalled(w) if w.contains("slow-py neither held nor exited")), "{:?}", t.end);
        let reach = x.reach();
        assert_eq!((reach.complete, reach.invalid), (0, 1));
        assert!(reach.halted.as_deref().is_some_and(|h| h.contains("not explored")));
        assert!(x.next_trial(&mut a).is_none());
        let ev = a.evidence().unwrap();
        assert!(!ev.settled && ev.stall.is_some());
    }));
    let problems = env.teardown(true);
    assert!(problems.is_empty(), "{problems:?}");
    if let Err(p) = result {
        std::panic::resume_unwind(p);
    }
}
