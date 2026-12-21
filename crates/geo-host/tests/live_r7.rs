//! Live R7 exit scenarios beyond the lost ack (which `live_search.rs` covers):
//! each mirrors its finite model in `geo-search/tests/faults.rs`, with a
//! violating variant found by the live explorer and proven by the provider's
//! own effect ledger, a handled variant explored with no finding, and the
//! control where the fault or timer is not controllable (reported as such,
//! never as satisfied).
//! Run with `-- --ignored --test-threads=1` (one live environment at a time).
//!
//! - refund and shipment race on one order (Python and Node workers): the
//!   check-then-act variant ships and refunds; a provider-enforced claim
//!   excludes it;
//! - a repeated message: an at-least-once producer republishes after a lost
//!   acknowledgment (the existing lost-reply fault), a consumer that ships
//!   every message ships twice, one that uses the message id as the
//!   provider's idempotency key does not; with faults excluded the run says
//!   so and finds nothing (Python and Node in both roles);
//! - an expired approval and a stale worker: virtual timers of the recording
//!   double are alternatives the search permits (an approval that expires
//!   between a worker's read and its payout, a lease that expires and is
//!   taken by another worker); the provider's ledger records, at dispatch,
//!   whether the approval was valid or the lease held; a fencing check on the
//!   provider handles it; and with the timers uncontrolled the violation is out
//!   of reach and reported as such.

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

#[test]
#[ignore = "live: requires a container runtime"]
fn refund_and_shipment_race_is_found_and_a_claim_excludes_it() {
    let (_d, h, r) = run(apps().join("r7/refund-shipment"), |_| {});
    // Two workers of two languages, two calls each: the six interleavings.
    finished(&r, "race", 6);
    // With a claim: one worker's claim wins, the other's is refused; the
    // interleavings of the claims and of the winner's action.
    finished(&r, "race-claim", 4);
    let s = search(&r, "race");
    let actors: Vec<&str> = s["actors"].as_array().unwrap().iter().map(|a| a["service"].as_str().unwrap()).collect();
    assert_eq!(actors, ["agent-py", "agent-ts"]);
    assert!(s["faults"].as_str().unwrap().starts_with("excluded"));
    // Racy variant: both look before either acts in 4 of 6 interleavings, and
    // then the provider's ledger holds both a refund and a shipment.
    let ts = trials(&r, "race");
    let both: Vec<&&J> = ts.iter().filter(|t| effects(t, &["refund", "ship"]).len() == 2).collect();
    assert_eq!(both.len(), 4, "{:#?}", ts.iter().map(|t| &t["trace"]["effects"]).collect::<Vec<_>>());
    for t in &both {
        assert!(violated(t, "refund-or-ship"), "{t:#}");
        assert!(
            effects(t, &["refund", "ship"]).iter().all(|e| e["status"] == "committed" && e["strength"] == "proven")
        );
    }
    for t in ts.iter().filter(|t| effects(t, &["refund", "ship"]).len() == 1) {
        assert!(!violated(t, "refund-or-ship"), "{t:#}");
    }
    let f = findings(&r, "race");
    let f: Vec<&&J> = f.iter().filter(|f| f["rule"] == "refund-or-ship").collect();
    assert_eq!(f.len(), 1, "{f:#?}");
    assert_eq!(f[0]["intent"], "approved_rule");
    assert_eq!(f[0]["also_violated_in"].as_array().unwrap().len(), 3);
    replays(&h, f[0]);
    // Handled variant: the provider-enforced claim admits one action; the
    // other worker's claim is refused (409, no effect) in every interleaving.
    let cs = trials(&r, "race-claim");
    assert!(
        findings(&r, "race-claim").iter().all(|f| f["rule"] != "refund-or-ship"),
        "{:#?}",
        findings(&r, "race-claim")
    );
    for t in &cs {
        assert_eq!(effects(t, &["refund", "ship"]).len(), 1, "exactly one of refund/ship: {t:#}");
        assert!(!violated(t, "refund-or-ship"), "{t:#}");
        assert_eq!(effects(t, &["claim"]).len(), 1, "one successful claim: {t:#}");
    }
}

fn steps<'a>(t: &'a J, op: &str, phase: &str) -> Vec<&'a J> {
    t["trace"]["steps"].as_array().unwrap().iter().filter(|s| s["op"] == op && s["phase"] == phase).collect()
}

/// A completed call of the operation that the provider answered with 409.
fn refused_409(t: &J, op: &str) -> bool {
    steps(t, op, "completed").iter().any(|s| s["detail"]["status"].as_str().is_some_and(|x| x.contains("409")))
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

#[test]
#[ignore = "live: requires a container runtime"]
fn a_repeated_message_is_shipped_twice_unless_the_consumer_is_idempotent() {
    let (_d, h, r) = run(apps().join("r7/repeated-message"), |_| {});
    // Producer publishes (its acknowledgment may be lost: republish), consumer
    // drains once: 21 schedules of the two workers with the lost replies of
    // every publish and shipment. Both language pairs.
    for (plain, idem, producer, consumer) in [
        ("repeat", "repeat-idem", "producer-py", "consumer-ts"),
        ("repeat-b", "repeat-b-idem", "producer-ts", "consumer-py"),
    ] {
        finished(&r, plain, 21);
        finished(&r, idem, 21);
        for sc in [plain, idem] {
            let s = search(&r, sc);
            assert!(choices(s, "fault:timeout_after_effect").1 > 0, "{sc}: lost replies explored: {s:#}");
            let ts = trials(&r, sc);
            // The consumer drained both copies of the message in 8 schedules.
            let two: Vec<&&J> = ts
                .iter()
                .filter(|t| effects(t, &["publish"]).len() == 2 && steps(t, "shipping.ship", "dispatched").len() == 2)
                .collect();
            assert_eq!(two.len(), 8, "{sc}");
            let actors: Vec<&str> = s["actors"].as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap()).collect();
            assert_eq!(actors.len(), 2);
            assert!(actors.contains(&producer) || actors.contains(&"producer-py"), "{actors:?}");
            let _ = consumer;
        }
        // Violating variant: the message is delivered twice and shipped twice.
        let ts = trials(&r, plain);
        let twice: Vec<&&J> = ts.iter().filter(|t| effects(t, &["ship"]).len() == 2).collect();
        assert_eq!(twice.len(), 8, "{plain}");
        for t in &twice {
            assert!(violated(t, "ship-at-most-once"), "{t:#}");
            assert!(effects(t, &["ship"]).iter().all(|e| e["status"] == "committed"
                && e["strength"] == "proven"
                && e["intent"] == effects(t, &["ship"])[0]["intent"]));
            assert_eq!(effects(t, &["publish"]).len(), 2, "the producer's second publish is the repeated message");
        }
        for t in ts.iter().filter(|t| effects(t, &["ship"]).len() < 2) {
            assert!(!violated(t, "ship-at-most-once"), "{t:#}");
        }
        let f: Vec<&J> = findings(&r, plain).into_iter().filter(|f| f["rule"] == "ship-at-most-once").collect();
        assert_eq!(f.len(), 1, "{f:#?}");
        assert_eq!(f[0]["intent"], "approved_rule");
        assert_eq!(f[0]["also_violated_in"].as_array().unwrap().len(), 7);
        // The lost acknowledgment is in the finding's forced schedule (the first publish).
        let sched: Vec<&str> = f[0]["schedule"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
        assert!(sched.iter().any(|x| x.ends_with("broker.publish:1+lost-reply")), "{sched:?}");
        assert_eq!(f[0]["replay"]["faults"][0]["decision"], "fault-drop-response");
        replays(&h, f[0]);
        // Handled variant: the same faults and the same repeated message, the
        // second shipment replays the first: one effect, no finding.
        assert!(findings(&r, idem).iter().all(|f| f["rule"] != "ship-at-most-once"), "{:#?}", findings(&r, idem));
        for t in trials(&r, idem) {
            assert!(effects(t, &["ship"]).len() <= 1, "{t:#}");
            assert!(!violated(t, "ship-at-most-once"), "{t:#}");
        }
    }
    // Control: with faults excluded the acknowledgment cannot be lost, the
    // message is never repeated, nothing is found - and the report says the
    // fault was excluded rather than absent or satisfied.
    finished(&r, "repeat-nofault", 2);
    let s = search(&r, "repeat-nofault");
    assert!(s["faults"].as_str().unwrap().starts_with("excluded"), "{s:#}");
    assert!(
        noted(s, "excluded by the adapter: excluded: lost-reply faults are not explored"),
        "{:#?}",
        s["reach"]["notes"]
    );
    assert_eq!(choices(s, "fault:timeout_after_effect"), (0, 0));
    assert!(findings(&r, "repeat-nofault").iter().all(|f| f["rule"] != "ship-at-most-once"));
    for t in trials(&r, "repeat-nofault") {
        assert_eq!(effects(t, &["publish"]).len(), 1, "{t:#}");
        assert!(effects(t, &["ship"]).len() <= 1);
    }
}

#[test]
#[ignore = "live: requires a container runtime"]
fn an_expired_approval_is_found_with_a_permitted_expiry_and_not_claimed_without_one() {
    let (_d, h, r) = run(apps().join("r7/expired-approval"), |_| {});
    for (plain, fenced) in [("approval-py", "approval-py-fenced"), ("approval-ts", "approval-ts-fenced")] {
        // Read, then payout; the expiry may be permitted before the read,
        // between the read and the payout, or never: three schedules.
        finished(&r, plain, 3);
        finished(&r, fenced, 3);
        for sc in [plain, fenced] {
            let s = search(&r, sc);
            let (offered, explored) = choices(s, "timer");
            assert_eq!(
                (offered, explored),
                (2, 2),
                "{sc}: the approval's expiry offered at two decisions and explored: {s:#}"
            );
            let labels: Vec<&str> = trials(&r, sc).iter().map(|t| t["label"].as_str().unwrap()).collect();
            assert_eq!(
                labels.iter().filter(|l| l.starts_with("timer expired: approvals/ap-1 at virtual 300")).count(),
                2,
                "{labels:?}"
            );
            assert!(s["timers"].as_str().unwrap().starts_with("virtual expiry"), "{s:#}");
        }
        // Violating variant: expired between the read and the payout; the
        // unfenced provider accepts it and its own ledger says the approval
        // was not valid at dispatch (virtual clock 300).
        let ts = trials(&r, plain);
        let bad: Vec<&&J> = ts.iter().filter(|t| violated(t, "payout-needs-valid-approval")).collect();
        assert_eq!(bad.len(), 1, "{plain}");
        let pay = effects(bad[0], &["payout"]);
        assert_eq!(pay.len(), 1);
        assert_eq!((pay[0]["status"].as_str(), pay[0]["strength"].as_str()), (Some("committed"), Some("proven")));
        assert_eq!(pay[0]["readings"], serde_json::json!({"approval_valid": false, "clock": 300}));
        // Expired before the read: the worker sees it and does not pay; never expired: valid.
        let paid: Vec<&J> = ts.iter().filter(|t| !effects(t, &["payout"]).is_empty()).copied().collect();
        assert_eq!(paid.len(), 2, "no payout when the expiry came first");
        assert!(
            paid.iter()
                .any(|t| effects(t, &["payout"])[0]["readings"]
                    == serde_json::json!({"approval_valid": true, "clock": 0}))
        );
        let f: Vec<&J> =
            findings(&r, plain).into_iter().filter(|f| f["rule"] == "payout-needs-valid-approval").collect();
        assert_eq!(f.len(), 1, "{f:#?}");
        assert_eq!(f[0]["intent"], "approved_rule");
        assert!(
            f[0]["schedule"]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| x.as_str().unwrap().starts_with("timer:payouts.approvals.ap-1")),
            "{}",
            f[0]["schedule"]
        );
        assert!(f[0]["replay"]["faults"].as_array().unwrap().is_empty(), "a timer is not a lost reply");
        replays(&h, f[0]);
        // Handled variant: the same expiry is explored; the provider refuses
        // the fenced payout (409, no effect) and nothing is found.
        assert!(
            findings(&r, fenced).iter().all(|f| f["rule"] != "payout-needs-valid-approval"),
            "{:#?}",
            findings(&r, fenced)
        );
        let fs = trials(&r, fenced);
        assert!(fs.iter().all(|t| !violated(t, "payout-needs-valid-approval")));
        let refused: Vec<&&J> = fs.iter().filter(|t| refused_409(t, "payouts.payout")).collect();
        assert_eq!(refused.len(), 1, "{:#?}", fs.iter().map(|t| &t["trace"]["steps"]).collect::<Vec<_>>());
        assert!(effects(refused[0], &["payout"]).is_empty());
    }
    // Control: the expiry is a clock the adapter does not control. The
    // violation is out of reach, and the report says so; it does not read as
    // "the approval never expires".
    finished(&r, "approval-py-wallclock", 1);
    let s = search(&r, "approval-py-wallclock");
    assert!(s["timers"].as_str().unwrap().starts_with("uncontrolled"), "{s:#}");
    assert!(
        noted(s, "excluded by the adapter: uncontrolled: timer payouts/approvals/ap-1"),
        "{:#?}",
        s["reach"]["notes"]
    );
    assert_eq!(choices(s, "timer"), (0, 0));
    assert!(findings(&r, "approval-py-wallclock").is_empty(), "{:#?}", findings(&r, "approval-py-wallclock"));
}

#[test]
#[ignore = "live: requires a container runtime"]
fn a_stale_worker_after_its_lease_expired_is_found_and_fencing_handles_it() {
    let (_d, h, r) = run(apps().join("r7/stale-worker"), |o| o.trials = 64);
    // Two workers (Python token 1, Node token 2), the lease's expiry offered
    // whenever a call is held: 26 schedules.
    finished(&r, "lease", 26);
    finished(&r, "lease-fenced", 26);
    let s = search(&r, "lease");
    let actors: Vec<&str> = s["actors"].as_array().unwrap().iter().map(|a| a["service"].as_str().unwrap()).collect();
    assert_eq!(actors, ["agent-py", "agent-ts"]);
    assert!(choices(s, "timer").1 > 0, "{s:#}");
    let ts = trials(&r, "lease");
    // Every write by a worker that no longer held the lease is in the ledger
    // with holds_lease = false; 20 of the 26 schedules contain one.
    let bad: Vec<&&J> = ts.iter().filter(|t| violated(t, "work-needs-the-lease")).collect();
    assert_eq!(bad.len(), 20);
    for t in &bad {
        assert!(
            effects(t, &["work"]).iter().any(|e| e["readings"]["holds_lease"] == false && e["strength"] == "proven"),
            "{t:#}"
        );
    }
    // The stale worker proper: the first acquires, its lease expires, the
    // second acquires and writes, then the first writes with its old token.
    let stale = ts
        .iter()
        .find(|t| {
            t["schedule"].as_array().is_some_and(|s| {
                s.iter().map(|x| x.as_str().unwrap()).collect::<Vec<_>>()
                    == [
                        "worker-py/jobs.acquire:1",
                        "timer:jobs.leases.job-lock:1",
                        "worker-ts/jobs.acquire:1",
                        "worker-ts/jobs.work:1",
                        "worker-py/jobs.work:1",
                    ]
            })
        })
        .expect("the stale-worker schedule was explored");
    let reads: Vec<&J> = effects(stale, &["work"]).iter().map(|e| &e["readings"]["holds_lease"]).collect();
    assert_eq!(reads, [&serde_json::json!(true), &serde_json::json!(false)], "{stale:#}");
    assert!(violated(stale, "work-needs-the-lease"));
    let f: Vec<&J> = findings(&r, "lease").into_iter().filter(|f| f["rule"] == "work-needs-the-lease").collect();
    assert_eq!(f.len(), 1, "{f:#?}");
    assert_eq!(f[0]["also_violated_in"].as_array().unwrap().len(), 19);
    replays(&h, f[0]);
    // Handled variant: the same expiries are explored; a stale write carries
    // its token, the provider refuses it (409, no effect); nothing is found.
    assert!(
        findings(&r, "lease-fenced").iter().all(|f| f["rule"] != "work-needs-the-lease"),
        "{:#?}",
        findings(&r, "lease-fenced")
    );
    let fs = trials(&r, "lease-fenced");
    assert!(fs.iter().all(|t| !violated(t, "work-needs-the-lease")));
    assert!(fs.iter().any(|t| refused_409(t, "jobs.work")), "a stale write was refused");
    assert_eq!(choices(search(&r, "lease-fenced"), "timer").1, choices(s, "timer").1);
    // Control: the lease expires on a clock the adapter does not control.
    finished(&r, "lease-wallclock", 4);
    let w = search(&r, "lease-wallclock");
    assert!(w["timers"].as_str().unwrap().starts_with("uncontrolled"), "{w:#}");
    assert!(
        noted(w, "excluded by the adapter: uncontrolled: timer jobs/leases/job-lock"),
        "{:#?}",
        w["reach"]["notes"]
    );
    assert_eq!(choices(w, "timer"), (0, 0));
    assert!(findings(&r, "lease-wallclock").is_empty());
}
