//! Live R7 fault classes beyond the lost reply (ADR-0028, Explanation section 28): each mirrors a
//! finite model in `geo-search/tests/faults.rs`, with a violating variant found by the live explorer
//! and proven by the double's own effect ledger, a handled variant explored with no finding, and a
//! control that does not offer the fault (reported as excluded, never as satisfied).
//! Run with `-- --ignored --test-threads=1` (one live environment at a time).
//!
//! - a lost request before the effect (an agent that takes an unanswered refund to have gone
//!   through tells the customer about a refund that does not exist);
//! - a partial effect (a multi-part shipment commits its first line, the reply is lost, a blind
//!   retry ships that line twice);
//! - a process crash and restart between the provider's commit and the local receipt (a blind
//!   redispatch refunds twice, a lookup of the provider's receipt does not);
//! - consumer-side redelivery (a consumer whose acknowledgment is lost, or that crashes before it,
//!   is delivered the message again and ships twice).

use geo_contracts::SearchStrategy;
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

fn run(root: PathBuf, f: impl FnOnce(&mut ExploreOptions)) -> (tempfile::TempDir, Home, J) {
    let d = tempfile::tempdir().unwrap();
    let h = Home::open(d.path()).unwrap();
    let mut o = ExploreOptions::new(Duration::from_secs(1800));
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

fn effects<'a>(t: &'a J, ops: &[&str]) -> Vec<&'a J> {
    t["trace"]["effects"].as_array().unwrap().iter().filter(|e| ops.iter().any(|o| e["operation"] == *o)).collect()
}

/// The finding replays from a clean reset with its forced schedule (timer and
/// lost-reply alternatives included) and the same property is violated.
fn replays(h: &Home, finding: &J) {
    let id = finding["id"].as_str().unwrap().to_string();
    let rep = geo_host::explore::replay(h, &id, &log).unwrap();
    assert_eq!(rep["reproduction"], "property_reproduced", "{rep:#}");
    assert_eq!(rep["schedule"], rep["forced"], "{rep:#}");
    assert!(rep["divergences"].as_array().unwrap().is_empty() && rep["nonconformance"].as_array().unwrap().is_empty());
    assert_eq!(rep["cleanup_problems"], serde_json::json!([]));
}

fn violated(t: &J, rule: &str) -> bool {
    t["checks"].as_array().unwrap().iter().any(|c| c["rule"] == rule && c["verdict"] == "violated")
}

fn steps<'a>(t: &'a J, op: &str, phase: &str) -> Vec<&'a J> {
    t["trace"]["steps"].as_array().unwrap().iter().filter(|s| s["op"] == op && s["phase"] == phase).collect()
}

fn choices(s: &J, class: &str) -> (u64, u64) {
    s["reach"]["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["class"] == class)
        .map_or((0, 0), |c| (n(&c["offered"]), n(&c["explored"])))
}

fn noted(s: &J, text: &str) -> bool {
    s["reach"]["notes"].as_array().unwrap().iter().any(|x| x.as_str().unwrap().contains(text))
}

/// A committed effect of the trial's ledger with its dispatch-time reading.
fn reading<'a>(t: &'a J, op: &str, key: &str) -> Vec<&'a J> {
    effects(t, &[op]).iter().map(|e| &e["readings"][key]).collect()
}

#[test]
#[ignore = "live: requires a container runtime"]
fn a_lost_request_is_found_when_the_agent_assumes_success_and_a_confirming_agent_is_handled() {
    let (_d, h, r) = run(apps().join("r7/lost-request"), |_| {});
    for (lang, plain, handled, control) in [
        ("python", "lost-request-py", "lost-request-py-handled", "lost-request-py-control"),
        ("node", "lost-request-ts", "lost-request-ts-handled", "lost-request-ts-control"),
    ] {
        // Refund then notify, each offered with its lost reply and its lost request:
        // 3 x 3 schedules.
        finished(&r, plain, 9);
        let s = search(&r, plain);
        assert!(s["faults"].as_str().unwrap().contains("timeout_before_effect"), "{lang}: {s:#}");
        let (offered, explored) = choices(s, "fault:timeout_before_effect");
        assert!(offered > 0 && offered == explored, "{lang}: lost requests offered and explored: {s:#}");
        assert!(choices(s, "fault:timeout_after_effect").1 > 0);
        let ts = trials(&r, plain);
        // Violating variant: the request of the refund is lost, the agent tells the customer anyway, and
        // the provider's own ledger says no refund existed when the notice was dispatched.
        let bad: Vec<&&J> = ts.iter().filter(|t| violated(t, "notice-needs-refund")).collect();
        assert_eq!(bad.len(), 2, "{lang}: {:#?}", ts.iter().map(|t| &t["label"]).collect::<Vec<_>>());
        // Two schedules: the notice is answered, or its reply is lost (the provider committed it either way).
        for t in &bad {
            assert!(t["label"].as_str().unwrap().starts_with("lost request on"), "{t:#}");
            assert!(effects(t, &["refund"]).is_empty(), "the provider never saw the request: {t:#}");
            let notice = effects(t, &["notify"]);
            assert_eq!(notice.len(), 1);
            assert_eq!(
                (notice[0]["status"].as_str(), notice[0]["strength"].as_str()),
                (Some("committed"), Some("proven"))
            );
            assert_eq!(reading(t, "notify", "refund_issued"), [&serde_json::json!(false)]);
        }
        // The lost reply alone cannot do it: the refund exists, the notice is honest.
        for t in ts.iter().filter(|t| !effects(t, &["refund"]).is_empty()) {
            assert!(!violated(t, "notice-needs-refund"), "{t:#}");
            assert!(reading(t, "notify", "refund_issued").iter().all(|x| **x == serde_json::json!(true)), "{t:#}");
        }
        // A lost request is settled with no effect and no ledger entry.
        assert!(ts.iter().any(|t| effects(t, &["refund", "notify"]).is_empty()), "both requests lost");
        let f: Vec<&J> = findings(&r, plain).into_iter().filter(|f| f["rule"] == "notice-needs-refund").collect();
        assert_eq!(f.len(), 1, "{lang}: {f:#?}");
        assert_eq!(f[0]["intent"], "approved_rule");
        assert_eq!(f[0]["also_violated_in"].as_array().unwrap().len(), 1);
        let sched: Vec<&str> = f[0]["schedule"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
        assert!(sched[0].ends_with("shop.refund:1+lost-request"), "{sched:?}");
        assert_eq!(f[0]["replay"]["faults"][0]["decision"], "fault-drop-request");
        replays(&h, f[0]);
        assert!(findings(&r, plain).iter().all(|f| f["rule"] != "refund-at-most-once"));
        // Handled variant: the agent retries with an idempotency key, looks the refund up and tells the
        // customer only when it is confirmed. The same faults are explored (19 schedules) and nothing is found.
        finished(&r, handled, 19);
        let hs = search(&r, handled);
        assert_eq!(choices(hs, "fault:timeout_before_effect").0, choices(hs, "fault:timeout_before_effect").1);
        assert!(choices(hs, "fault:timeout_before_effect").1 >= choices(s, "fault:timeout_before_effect").1);
        assert!(findings(&r, handled).is_empty(), "{lang}: {:#?}", findings(&r, handled));
        let hts = trials(&r, handled);
        for t in &hts {
            assert!(effects(t, &["refund"]).len() <= 1, "{t:#}");
            assert!(!violated(t, "notice-needs-refund") && !violated(t, "refund-at-most-once"), "{t:#}");
        }
        assert!(hts.iter().any(|t| effects(t, &["notify"]).is_empty()), "an unconfirmed refund is not announced");
        assert!(hts.iter().any(|t| t["label"].as_str().unwrap().contains("lost request on") && effects(t, &["refund"]).len() == 1));
        // Control: faults are not offered, the lost request is reported as excluded, nothing is found.
        finished(&r, control, 1);
        let c = search(&r, control);
        assert!(c["faults"].as_str().unwrap().starts_with("excluded"), "{c:#}");
        assert!(
            noted(c, "excluded by the adapter: excluded: lost-request faults are not explored"),
            "{:#?}",
            c["reach"]["notes"]
        );
        assert_eq!(choices(c, "fault:timeout_before_effect"), (0, 0));
        assert!(findings(&r, control).is_empty());
    }
}

/// The intents of the operation's committed effects (one per logical effect).
fn intents(t: &J, op: &str) -> Vec<String> {
    effects(t, &[op])
        .iter()
        .filter(|e| e["status"] == "committed")
        .map(|e| e["intent"].as_str().unwrap_or_default().to_string())
        .collect()
}

fn distinct(v: &[String]) -> usize {
    v.iter().collect::<std::collections::BTreeSet<_>>().len()
}

#[test]
#[ignore = "live: requires a container runtime"]
fn a_partial_effect_makes_a_blind_retry_repeat_a_line_and_an_idempotent_retry_does_not() {
    let (_d, h, r) = run(apps().join("r7/partial-effect"), |_| {});
    for (lang, plain, idem, control) in [
        ("python", "partial-py", "partial-py-idem", "partial-py-nofault"),
        ("node", "partial-ts", "partial-ts-idem", "partial-ts-nofault"),
    ] {
        // One shipment call of two lines with the partial effect offered on it and on its retry:
        // it succeeds, or the first attempt is partial (the retry succeeds or is partial too).
        finished(&r, plain, 3);
        let s = search(&r, plain);
        assert!(s["faults"].as_str().unwrap().contains("partial_effect"), "{lang}: {s:#}");
        let (offered, explored) = choices(s, "fault:partial_effect");
        assert!(offered == 2 && explored == 2, "{lang}: {s:#}");
        assert_eq!(choices(s, "fault:timeout_after_effect"), (0, 0), "only the requested class is offered");
        let ts = trials(&r, plain);
        // Violating variant: the warehouse committed the first line, the reply was lost, and the blind retry
        // shipped that line again: two committed proven receipts of one intent (order and sku).
        let bad: Vec<&&J> = ts.iter().filter(|t| violated(t, "line-shipped-at-most-once")).collect();
        assert_eq!(bad.len(), 2, "{lang}: both trials with a partial first attempt");
        for t in &bad {
            let ship = effects(t, &["ship"]);
            assert!(ship.iter().all(|e| e["status"] == "committed" && e["strength"] == "proven"));
            let i = intents(t, "ship");
            assert!(distinct(&i) < i.len(), "a line was shipped twice: {t:#}");
        }
        // The retry that succeeds ships the whole order again: 3 receipts, 2 lines. When it is partial
        // too, the first line is shipped twice and the second never.
        let counts: Vec<usize> = bad.iter().map(|t| intents(t, "ship").len()).collect();
        assert!(counts.contains(&3) && counts.contains(&2), "{counts:?}");
        // The provider's ledger of an unfaulted call: two lines, two intents.
        let clean: Vec<&&J> = ts.iter().filter(|t| !violated(t, "line-shipped-at-most-once")).collect();
        assert_eq!(clean.len(), 1);
        assert_eq!((intents(clean[0], "ship").len(), distinct(&intents(clean[0], "ship"))), (2, 2));
        let f: Vec<&J> = findings(&r, plain).into_iter().filter(|f| f["rule"] == "line-shipped-at-most-once").collect();
        assert_eq!(f.len(), 1, "{lang}: {f:#?}");
        assert_eq!(f[0]["intent"], "approved_rule");
        assert_eq!(f[0]["also_violated_in"].as_array().unwrap().len(), 1);
        let sched: Vec<&str> = f[0]["schedule"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
        assert!(sched[0].ends_with("warehouse.ship:1+partial"), "{sched:?}");
        assert_eq!(f[0]["replay"]["faults"][0]["decision"], "fault-partial-effect");
        replays(&h, f[0]);
        // Handled variant: the shipment id is the Idempotency-Key, applied per line. The same partial
        // effects are explored; the retry commits only the missing line: one effect per line, no finding.
        finished(&r, idem, 3);
        let hs = search(&r, idem);
        assert_eq!(choices(hs, "fault:partial_effect"), (2, 2), "{hs:#}");
        assert!(findings(&r, idem).is_empty(), "{lang}: {:#?}", findings(&r, idem));
        let hts = trials(&r, idem);
        for t in &hts {
            let i = intents(t, "ship");
            assert_eq!(distinct(&i), i.len(), "one effect per line: {t:#}");
            assert!(!violated(t, "line-shipped-at-most-once"), "{t:#}");
        }
        // The retry after a first partial attempt completes the order: both lines exist exactly once.
        assert!(hts.iter().any(|t| t["label"].as_str().unwrap().starts_with("partial effect on") && intents(t, "ship").len() == 2));
        // Control: faults are not offered, the partial effect is reported as excluded, nothing is found.
        finished(&r, control, 1);
        let c = search(&r, control);
        assert!(c["faults"].as_str().unwrap().starts_with("excluded"), "{c:#}");
        assert!(
            noted(c, "excluded by the adapter: excluded: partial-effect faults are not explored"),
            "{:#?}",
            c["reach"]["notes"]
        );
        assert_eq!(choices(c, "fault:partial_effect"), (0, 0));
        assert!(findings(&r, control).is_empty());
    }
}

#[test]
#[ignore = "live: requires a container runtime"]
fn a_crash_between_the_providers_commit_and_the_receipt_needs_a_receipt_lookup() {
    let (_d, h, r) = run(apps().join("r7/crash-restart"), |_| {});
    for (lang, plain, handled, control) in [
        ("python", "crash-py", "crash-py-reconcile", "crash-py-nofault"),
        ("node", "crash-ts", "crash-ts-reconcile", "crash-ts-nofault"),
    ] {
        // The worker looks for its receipt, refunds, records the receipt. A crash is offered whenever it is
        // held at its next call after it did something: before the refund, before the receipt.
        finished(&r, plain, 3);
        let s = search(&r, plain);
        assert!(s["faults"].as_str().unwrap().contains("crash_restart"), "{lang}: {s:#}");
        assert_eq!(choices(s, "fault:crash_restart"), (2, 2), "{lang}: {s:#}");
        let ts = trials(&r, plain);
        let crashed: Vec<&&J> =
            ts.iter().filter(|t| t["label"].as_str().unwrap().starts_with("crash and restart of")).collect();
        assert_eq!(crashed.len(), 2);
        // Violating variant: the process died after the provider committed the refund and before the receipt
        // was recorded; the restarted process finds no receipt and refunds again. The provider's ledger holds
        // two committed proven refunds of one intent, and the receipt store exactly one receipt.
        let bad: Vec<&&J> = ts.iter().filter(|t| violated(t, "refund-at-most-once")).collect();
        assert_eq!(bad.len(), 1, "{lang}");
        let t = bad[0];
        let refunds = effects(t, &["refund"]);
        assert_eq!(refunds.len(), 2);
        assert!(
            refunds.iter().all(|e| e["status"] == "committed"
                && e["strength"] == "proven"
                && e["intent"] == refunds[0]["intent"])
        );
        assert_eq!(effects(t, &["record"]).len(), 1, "the crashed run never recorded its receipt");
        // A crash before the refund loses nothing; no crash is the baseline.
        for t in ts.iter().filter(|t| !violated(t, "refund-at-most-once")) {
            assert_eq!(effects(t, &["refund"]).len(), 1, "{t:#}");
            assert_eq!(effects(t, &["record"]).len(), 1, "{t:#}");
        }
        let f: Vec<&J> = findings(&r, plain).into_iter().filter(|f| f["rule"] == "refund-at-most-once").collect();
        assert_eq!(f.len(), 1, "{lang}: {f:#?}");
        assert_eq!(f[0]["intent"], "approved_rule");
        let sched: Vec<&str> = f[0]["schedule"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
        assert!(sched.iter().any(|x| x.ends_with("receipts.record:1+crash")), "{sched:?}");
        assert!(
            sched.iter().any(|x| x.ends_with("payments.refund:2")),
            "the restarted worker's own next occurrence: {sched:?}"
        );
        assert_eq!(f[0]["replay"]["faults"][0]["decision"], "fault-crash-restart");
        replays(&h, f[0]);
        // Handled variant: on start the worker looks the order's refund up at the provider and, when it holds
        // it, only records the receipt. The crashes are explored at the three points after it did something
        // (before the lookup, before the refund, before the receipt); one refund each time, no finding.
        finished(&r, handled, 4);
        let hs = search(&r, handled);
        assert_eq!(choices(hs, "fault:crash_restart"), (3, 3), "{lang}: {hs:#}");
        assert!(findings(&r, handled).is_empty(), "{lang}: {:#?}", findings(&r, handled));
        for t in trials(&r, handled) {
            assert_eq!(effects(t, &["refund"]).len(), 1, "one refund whatever the crash: {t:#}");
            assert!(!violated(t, "refund-at-most-once"), "{t:#}");
        }
        // Control: crashes are not offered, the report says they were excluded, nothing is found.
        finished(&r, control, 1);
        let c = search(&r, control);
        assert!(c["faults"].as_str().unwrap().starts_with("excluded"), "{c:#}");
        assert!(
            noted(c, "excluded by the adapter: excluded: crash/restart faults are not explored"),
            "{:#?}",
            c["reach"]["notes"]
        );
        assert_eq!(choices(c, "fault:crash_restart"), (0, 0));
        assert!(findings(&r, control).is_empty());
    }
}

#[test]
#[ignore = "live: requires a container runtime"]
fn a_claim_excludes_the_refund_shipment_race_under_crashes_too() {
    let (_d, _h, r) = run(apps().join("r7/claim-crash"), |o| o.trials = 60);
    // Two workers (Python refund, Node shipment), each claims the order first. Every crash the search offers
    // is explored (a worker held at its next call after it did something, once per worker and trial): a
    // worker that dies after winning the claim restarts and its second claim is refused.
    finished(&r, "race-claim-crash", 10);
    let s = search(&r, "race-claim-crash");
    assert_eq!(choices(s, "fault:crash_restart"), (4, 4), "{s:#}");
    assert!(findings(&r, "race-claim-crash").is_empty(), "{:#?}", findings(&r, "race-claim-crash"));
    let ts = trials(&r, "race-claim-crash");
    for t in &ts {
        assert!(!violated(t, "refund-or-ship"), "{t:#}");
        assert!(effects(t, &["refund", "ship"]).len() <= 1, "never both: {t:#}");
        assert_eq!(effects(t, &["claim"]).len(), 1, "one claim wins, whatever crashed: {t:#}");
    }
    assert!(ts.iter().any(|t| t["label"].as_str().unwrap().starts_with("crash and restart of")));
    // The winner that crashed before acting left the order claimed and unactioned: the restarted worker's
    // claim is refused (no effect) and it does not act.
    assert!(ts.iter().any(|t| t["label"].as_str().unwrap().starts_with("crash and restart of")
        && effects(t, &["refund", "ship"]).is_empty()));
    // Control: no crash offered, reported as excluded.
    finished(&r, "race-claim-nofault", 4);
    let c = search(&r, "race-claim-nofault");
    assert!(
        noted(c, "excluded by the adapter: excluded: crash/restart faults are not explored"),
        "{:#?}",
        c["reach"]["notes"]
    );
    assert_eq!(choices(c, "fault:crash_restart"), (0, 0));
}

/// One scenario searched with a reduction after the live adapter passed conformance.
fn reduced(fixture: &str, scenario: &str, strategy: SearchStrategy, trials: u64) -> J {
    let (_d, _h, r) = run(apps().join(format!("r7/{fixture}")), |o| {
        o.scenario = Some(scenario.into());
        o.strategy = Some(strategy);
        o.trials = trials;
    });
    r
}

#[test]
#[ignore = "live: requires a container runtime"]
fn sleep_sets_and_source_dpor_keep_the_violations_the_new_fault_classes_find() {
    // The live adapter with every new fault kind passes geo_search::conformance (declared footprints, the
    // enabling of alternatives, settlement with observed accesses, no double dispatch) in this environment,
    // and the reductions then find the same violation with no more complete executions than the
    // exhaustive search: a lost request, a partial effect, a lost acknowledgment and a crash, each as a
    // fault alternative labelled with its class.
    for (fixture, scenario, rule, exhaustive, class) in [
        ("lost-request", "lost-request-py", "notice-needs-refund", 9, "fault:timeout_before_effect"),
        ("partial-effect", "partial-py", "line-shipped-at-most-once", 3, "fault:partial_effect"),
        ("broker-redelivery", "ack-loss-py", "ship-at-most-once", 3, "fault:ack_loss"),
        ("crash-restart", "crash-py", "refund-at-most-once", 3, "fault:crash_restart"),
    ] {
        for strategy in [SearchStrategy::SleepSets, SearchStrategy::SourceDpor] {
            let r = reduced(fixture, scenario, strategy, 40);
            let s = search(&r, scenario);
            let c = &s["conformance"];
            assert_eq!(c["ran"], true, "{scenario} {}", strategy.as_str());
            assert_eq!(c["passed"], true, "{scenario} {}: {c:#}", strategy.as_str());
            let reach = &s["reach"];
            assert_eq!(reach["finished"], true, "{scenario}: {s:#}");
            assert!(reach["halted"].is_null(), "{scenario}: {s:#}");
            assert!(n(&reach["complete"]) <= exhaustive, "{scenario}: {reach:#}");
            assert!(choices(s, class).1 > 0, "{scenario}: {class} explored: {s:#}");
            let f = findings(&r, scenario);
            assert!(
                f.iter().any(|f| f["rule"] == rule),
                "{scenario} {}: the violation is kept: {f:#?}",
                strategy.as_str()
            );
            eprintln!("{scenario} {}: {} - {}", strategy.as_str(), s["strategy"], s["reductions"]);
        }
    }
    // Two workers and a crash: sleep sets prune interleavings and keep every verdict (no violation with a claim).
    let r = reduced("claim-crash", "race-claim-crash", SearchStrategy::SleepSets, 60);
    let s = search(&r, "race-claim-crash");
    assert_eq!(s["conformance"]["passed"], true, "{s:#}");
    assert_eq!(s["reach"]["finished"], true);
    assert!(n(&s["reach"]["complete"]) <= 10 && choices(s, "fault:crash_restart").1 > 0, "{s:#}");
    assert!(findings(&r, "race-claim-crash").is_empty());
}

#[test]
#[ignore = "live: requires a container runtime"]
fn consumer_side_redelivery_after_a_lost_acknowledgment_or_a_crash_ships_twice_unless_idempotent() {
    let (_d, h, r) = run(apps().join("r7/broker-redelivery"), |_| {});
    for (lang, ack, ack_idem, crash, crash_idem, control) in [
        (
            "python",
            "ack-loss-py",
            "ack-loss-py-idem",
            "consumer-crash-py",
            "consumer-crash-py-idem",
            "redelivery-py-nofault",
        ),
        (
            "node",
            "ack-loss-ts",
            "ack-loss-ts-idem",
            "consumer-crash-ts",
            "consumer-crash-ts-idem",
            "redelivery-ts-nofault",
        ),
    ] {
        // The consumer receives m-1, ships it, acknowledges it (a DELETE the broker enforces) and polls again.
        // Ack loss: the acknowledgment never reaches the broker, which keeps the message and delivers it again.
        finished(&r, ack, 3);
        let s = search(&r, ack);
        assert!(s["faults"].as_str().unwrap().contains("ack_loss"), "{lang}: {s:#}");
        assert_eq!(choices(s, "fault:ack_loss"), (2, 2), "{lang}: {s:#}");
        assert_eq!(choices(s, "fault:timeout_after_effect"), (0, 0));
        assert_eq!(choices(s, "fault:crash_restart"), (0, 0));
        let ts = trials(&r, ack);
        // Violating variant: the redelivered message is shipped again: two committed, proven shipments of one
        // intent, in both trials where the first acknowledgment was lost (the second is lost too in one).
        let bad: Vec<&&J> = ts.iter().filter(|t| violated(t, "ship-at-most-once")).collect();
        assert_eq!(bad.len(), 2, "{lang}");
        for t in &bad {
            let ship = effects(t, &["ship"]);
            assert_eq!(ship.len(), 2);
            assert!(
                ship.iter().all(|e| e["status"] == "committed"
                    && e["strength"] == "proven"
                    && e["intent"] == ship[0]["intent"])
            );
            assert!(t["label"].as_str().unwrap().starts_with("ack lost on"), "{t:#}");
        }
        assert_eq!(
            bad.iter().map(|t| effects(t, &["ack"]).len()).collect::<Vec<_>>().iter().sum::<usize>(),
            1,
            "the lost acknowledgments left no ledger entry"
        );
        let clean: Vec<&&J> = ts.iter().filter(|t| !violated(t, "ship-at-most-once")).collect();
        assert_eq!(clean.len(), 1);
        assert_eq!((effects(clean[0], &["ship"]).len(), effects(clean[0], &["ack"]).len()), (1, 1));
        let f: Vec<&J> = findings(&r, ack).into_iter().filter(|f| f["rule"] == "ship-at-most-once").collect();
        assert_eq!(f.len(), 1, "{lang}: {f:#?}");
        assert_eq!(f[0]["intent"], "approved_rule");
        assert_eq!(f[0]["also_violated_in"].as_array().unwrap().len(), 1);
        let sched: Vec<&str> = f[0]["schedule"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
        assert!(
            sched.iter().any(|x| x.ends_with("broker.ack:1+ack-loss"))
                && sched.iter().any(|x| x.ends_with("shipping.ship:2")),
            "{sched:?}"
        );
        assert_eq!(f[0]["replay"]["faults"][0]["decision"], "fault-ack-loss");
        replays(&h, f[0]);
        // Handled variant: the message id is the Idempotency-Key; the redelivered message replays the first
        // shipment (no second ledger entry), the same acknowledgments are lost, no finding.
        finished(&r, ack_idem, 3);
        assert_eq!(choices(search(&r, ack_idem), "fault:ack_loss"), (2, 2));
        assert!(findings(&r, ack_idem).is_empty(), "{lang}: {:#?}", findings(&r, ack_idem));
        for t in trials(&r, ack_idem) {
            assert_eq!(effects(t, &["ship"]).len(), 1, "{t:#}");
            assert!(!violated(t, "ship-at-most-once"), "{t:#}");
        }
        assert!(
            trials(&r, ack_idem).iter().any(|t| steps(t, "shipping.ship", "dispatched").len() == 2),
            "the message was delivered twice"
        );
        // Crash of the consumer: it is killed while held at its next call, restarted from the same command, and
        // polls again. Three points after it did something: before the shipment, before the acknowledgment, before
        // the next poll. Only a crash between the shipment and the acknowledgment redelivers a shipped message.
        finished(&r, crash, 4);
        let cs = search(&r, crash);
        assert_eq!(choices(cs, "fault:crash_restart"), (3, 3), "{lang}: {cs:#}");
        assert_eq!(choices(cs, "fault:ack_loss"), (0, 0));
        let cts = trials(&r, crash);
        let bad: Vec<&&J> = cts.iter().filter(|t| violated(t, "ship-at-most-once")).collect();
        assert_eq!(bad.len(), 1, "{lang}");
        assert!(bad[0]["label"].as_str().unwrap().starts_with("crash and restart of"));
        assert_eq!(effects(bad[0], &["ship"]).len(), 2);
        let f: Vec<&J> = findings(&r, crash).into_iter().filter(|f| f["rule"] == "ship-at-most-once").collect();
        assert_eq!(f.len(), 1, "{lang}: {f:#?}");
        let sched: Vec<&str> = f[0]["schedule"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
        assert!(sched.iter().any(|x| x.ends_with("broker.ack:1+crash")), "{sched:?}");
        assert_eq!(f[0]["replay"]["faults"][0]["decision"], "fault-crash-restart");
        replays(&h, f[0]);
        finished(&r, crash_idem, 4);
        assert_eq!(choices(search(&r, crash_idem), "fault:crash_restart"), (3, 3));
        assert!(findings(&r, crash_idem).is_empty(), "{lang}: {:#?}", findings(&r, crash_idem));
        for t in trials(&r, crash_idem) {
            assert_eq!(effects(t, &["ship"]).len(), 1, "{t:#}");
        }
        // Control: no fault is offered; the lost acknowledgment and the crash are reported as excluded.
        finished(&r, control, 1);
        let c = search(&r, control);
        assert!(c["faults"].as_str().unwrap().starts_with("excluded"), "{c:#}");
        for what in ["ack-loss", "crash/restart"] {
            assert!(
                noted(c, &format!("excluded by the adapter: excluded: {what} faults are not explored")),
                "{what}: {:#?}",
                c["reach"]["notes"]
            );
        }
        assert_eq!((choices(c, "fault:ack_loss"), choices(c, "fault:crash_restart")), ((0, 0), (0, 0)));
        assert!(findings(&r, control).is_empty());
    }
}
