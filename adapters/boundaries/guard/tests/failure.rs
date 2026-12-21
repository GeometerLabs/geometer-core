//! Q69: evaluation timeout, stale state, upstream outage and a full ledger
//! each follow the declared per-operation policy. Fail-open is recorded as a
//! bypass; a late (async) evaluation is never counted as prevention; an
//! undeclared cause fails closed.

mod harness;
use geo_contracts::*;
use geo_guard::engine::{CallCtx, Eval, Evaluator, RuleEvaluator};
use harness::*;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

/// An evaluator that takes too long (an overloaded or wedged decision path).
struct Slow(Duration);

impl Evaluator for Slow {
    fn evaluate(&self, b: &PolicyBundle, c: &CallCtx<'_>, a: &[Approval]) -> Vec<Eval> {
        std::thread::sleep(self.0);
        RuleEvaluator.evaluate(b, c, a)
    }
}

fn policy() -> Vec<FailPolicyEntry> {
    vec![
        fail("refund", FailCause::EvaluationTimeout, FailAction::FailClosed),
        fail("send", FailCause::EvaluationTimeout, FailAction::FailOpen),
        fail("*", FailCause::StaleState, FailAction::Hold),
        fail("send", FailCause::StaleState, FailAction::FailOpen),
        fail("refund", FailCause::UpstreamOutage, FailAction::FailOpen),
        fail("send", FailCause::LedgerFull, FailAction::FailOpen),
    ]
}

#[test]
fn an_evaluation_timeout_follows_the_declared_policy_per_operation() {
    let d = double();
    let mut o = Opts::new(
        "enforce",
        &d,
        bundle(BundleOpts { eval_timeout_ms: 100, fail_policy: policy(), ..Default::default() }),
    );
    o.evaluator = Some(Arc::new(Slow(Duration::from_millis(400))));
    let g = start(o);
    // Refund: fail-closed. Nothing is sent.
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1"));
    assert_eq!(r.status, 503);
    assert_eq!(effects(&d), 0);
    let dec = g.last();
    assert_eq!((dec.fail_cause, dec.fail_action), (Some(FailCause::EvaluationTimeout), Some(FailAction::FailClosed)));
    assert!(dec.prevented && !dec.dispatched);
    // Send: declared fail-open. The call is forwarded WITHOUT evaluation and recorded as a bypass;
    // even a call the rule would have denied gets through, and that is what "bypass" means.
    let r = post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "someone@evil.example"}));
    assert_eq!(r.status, 200);
    assert_eq!(effects(&d), 1);
    let dec = g.last();
    assert_eq!((dec.fail_cause, dec.fail_action), (Some(FailCause::EvaluationTimeout), Some(FailAction::FailOpen)));
    assert!(dec.dispatched && !dec.prevented);
    assert!(dec.reasons.iter().any(|r| r.contains("WITHOUT protection")));
    let bypasses = g.guard.store.bypasses(10).unwrap();
    assert!(bypasses.iter().any(|b| b.kind == BypassKind::FailOpen && b.decision.as_ref() == Some(&dec.id)));
    // The evaluation finishes late (async): recorded, and never counted as prevention.
    std::thread::sleep(Duration::from_millis(600));
    let bypasses = g.guard.store.bypasses(10).unwrap();
    let late = bypasses
        .iter()
        .find(|b| b.kind == BypassKind::AsyncCheck && b.decision.as_ref() == Some(&dec.id))
        .expect("late evaluation recorded");
    assert!(
        late.detail.contains("not prevention") && late.detail.contains("mail-allowed-recipients deny"),
        "{}",
        late.detail
    );
    assert_eq!(effects(&d), 1, "the late deny did not undo or stop anything");
    // An undeclared cause fails closed (a consequential effect never quietly fails open).
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts { eval_timeout_ms: 100, ..Default::default() }));
    o.evaluator = Some(Arc::new(Slow(Duration::from_millis(400))));
    let g2 = start(o);
    assert_eq!(post(&g2.proxy, "tok-py", "/v1/messages", &json!({"to": "a@shop.example"})).status, 503);
    assert_eq!(effects(&d), 1);
}

#[test]
fn a_hold_policy_parks_the_call_until_a_person_approves_that_exact_call() {
    let d = double();
    let mut o = Opts::new(
        "enforce",
        &d,
        bundle(BundleOpts {
            eval_timeout_ms: 100,
            fail_policy: vec![fail("send", FailCause::EvaluationTimeout, FailAction::Hold)],
            ..Default::default()
        }),
    );
    o.evaluator = Some(Arc::new(Slow(Duration::from_millis(300))));
    let g = start(o);
    let call = json!({"to": "a@shop.example", "subject": "hi"});
    let r = post(&g.proxy, "tok-py", "/v1/messages", &call);
    assert_eq!(r.status, 202);
    let id = body(&r)["guard"]["detail"]["approval"].as_str().unwrap().to_string();
    assert_eq!(effects(&d), 0);
    assert_eq!(admin_post(&g, &format!("/admin/approvals/{id}/approve"), &json!({})).status, 200);
    assert_eq!(
        post(&g.proxy, "tok-py", "/v1/messages", &call).status,
        200,
        "the person's approval releases the held call once"
    );
    assert_eq!(effects(&d), 1);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &call).status, 202, "a second call is held again");
}

#[test]
fn a_stale_policy_follows_the_expiry_contract() {
    let d = double();
    let now = 1_800_000_000_000u64;
    let g = start(Opts::new(
        "enforce",
        &d,
        bundle(BundleOpts { valid_until_ms: Some(now + 60_000), fail_policy: policy(), ..Default::default() }),
    ));
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "a@shop.example"})).status, 200);
    let fresh = g.last();
    assert_eq!(fresh.evidence_age_ms, Some(0));
    assert_eq!(fresh.freshness_ms, Some(60_000));
    g.advance(61_000);
    // Past its expiry: send declared fail-open (recorded), refund holds, and the stale evidence is on the decision.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "a@shop.example"})).status, 200);
    let dec = g.last();
    assert_eq!((dec.fail_cause, dec.fail_action), (Some(FailCause::StaleState), Some(FailAction::FailOpen)));
    assert_eq!(dec.evidence_age_ms, Some(61_000));
    assert!(g.guard.store.bypasses(10).unwrap().iter().any(|b| b.kind == BypassKind::FailOpen));
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1")).status, 202);
    assert_eq!(effects(&d), 2);
    let status = admin_get(&g, "/admin/status");
    assert_eq!(status["policy"]["expired"], json!(true));
    // Rolling out a fresh policy restores normal evaluation.
    let v2 = bundle(BundleOpts {
        version: 2,
        valid_until_ms: Some(now + 3_600_000),
        fail_policy: policy(),
        ..Default::default()
    });
    assert_eq!(
        admin_post(&g, "/admin/policy", &json!({"bundle": String::from_utf8(v2.encode()).unwrap()})).status,
        200
    );
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-2")).status, 200);
    assert_eq!(g.last().fail_cause, None);
}

#[test]
fn an_upstream_outage_never_dispatches_and_fail_open_cannot_apply() {
    let dead = port();
    let g = start(Opts::new("enforce", &dead, bundle(BundleOpts { fail_policy: policy(), ..Default::default() })));
    // Refund declared fail-open for an outage: there is no provider to forward to.
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1"));
    assert_eq!(r.status, 502);
    assert!(String::from_utf8_lossy(&r.body).contains("fail-open cannot apply"));
    let dec = g.last();
    assert_eq!((dec.fail_cause, dec.fail_action), (Some(FailCause::UpstreamOutage), Some(FailAction::FailClosed)));
    assert!(!dec.dispatched);
    // A hold policy answers held.
    let g2 = start(Opts::new(
        "enforce",
        &dead,
        bundle(BundleOpts {
            fail_policy: vec![fail("send", FailCause::UpstreamOutage, FailAction::Hold)],
            ..Default::default()
        }),
    ));
    assert_eq!(post(&g2.proxy, "tok-py", "/v1/messages", &json!({"to": "a@shop.example"})).status, 202);
}

#[test]
fn a_full_ledger_follows_the_declared_policy_and_the_bypass_goes_to_the_fallback_log() {
    if pg::enabled() {
        // A full disk is simulated with SQLite's page limit; Postgres reports a full disk as error 53100, which
        // maps to the same StoreError::Full (store/pg.rs) and so to the same declared policy.
        eprintln!("skipped on Postgres: the full ledger is simulated with SQLite's max_page_count");
        return;
    }
    let d = double();
    let mut o = Opts::new(
        "enforce",
        &d,
        bundle(BundleOpts {
            rules: vec![allowlist_rule()],
            fail_policy: vec![
                fail("send", FailCause::LedgerFull, FailAction::FailOpen),
                fail("refund", FailCause::LedgerFull, FailAction::FailClosed),
            ],
            ..Default::default()
        }),
    );
    // A tiny database: it fills after a few dozen decisions.
    o.max_page_count = Some(60);
    let g = start(o);
    let mut refused_at = None;
    for i in 0..400 {
        let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "1.00", &format!("rr-{i}")));
        if r.status == 503 {
            refused_at = Some(i);
            assert!(
                String::from_utf8_lossy(&r.body).contains("ledger cannot record"),
                "{}",
                String::from_utf8_lossy(&r.body)
            );
            break;
        }
    }
    let n = refused_at.expect("the ledger filled up");
    assert!(n > 3, "some calls fit before it filled ({n})");
    let sent = effects(&d);
    assert_eq!(sent, n, "the call that could not be recorded was not sent (fail-closed)");
    // The operation declared fail-open goes through, unrecorded in the ledger, and says so in the fallback log.
    let r = post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "a@shop.example"}));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(effects(&d), sent + 1);
    let log = std::fs::read_to_string(g.dir.join("fallback-0.log")).unwrap();
    assert!(log.contains("\"kind\":\"ledger_full\""), "{log}");
    assert!(log.contains("fail_open") && log.contains("fallback_log"), "the bypass says where it was recorded: {log}");
    // Not claimed as recorded in the ledger.
    let ledger_bypasses = g.guard.store.bypasses(10).map(|v| v.len()).unwrap_or(0);
    assert!(!log.is_empty() && ledger_bypasses == 0);
}

/// ADR-0052 slice 6: forwarding anyway when the store or ledger is gone breaks at-most-once and limits, so a bundle
/// that declares it for an operation bound to one is refused, with the reason. Other causes, other operations and
/// fail-closed or hold stay allowed.
#[test]
fn fail_open_on_a_store_bound_operation_is_refused_with_the_reason() {
    // The builder refuses such a bundle too, so set the fail policy on a built one and verify it, as a rollout does.
    let limited = |fp: Vec<FailPolicyEntry>| {
        let mut b = bundle(BundleOpts { limits: vec![spend_limit("100.00")], ..Default::default() });
        b.fail_policy = fp;
        b
    };
    let once = |fp: Vec<FailPolicyEntry>| {
        let mut b = bundle(BundleOpts { intents: vec![once_intent(true, true)], ..Default::default() });
        b.fail_policy = fp;
        b
    };
    let built = std::panic::catch_unwind(|| {
        bundle(BundleOpts {
            limits: vec![spend_limit("100.00")],
            fail_policy: vec![fail("refund", FailCause::StoreUnavailable, FailAction::FailOpen)],
            ..Default::default()
        })
    });
    assert!(built.is_err(), "building such a bundle is refused as well");
    for (b, what) in [
        (limited(vec![fail("refund", FailCause::StoreUnavailable, FailAction::FailOpen)]), "refund"),
        (limited(vec![fail("*", FailCause::LedgerFull, FailAction::FailOpen)]), "refund"),
        (once(vec![fail("*", FailCause::StoreUnavailable, FailAction::FailOpen)]), "refund"),
    ] {
        let e = geo_rules::guard::verify(&b).unwrap_err();
        assert!(e.contains("fail policy") && e.contains(what) && e.contains("fail_closed"), "{e}");
        assert!(e.contains("at most once or counted against a limit"), "{e}");
    }
    // Allowed: another cause, another operation, fail-closed, hold.
    for fp in [
        vec![fail("refund", FailCause::EvaluationTimeout, FailAction::FailOpen)],
        vec![fail("refund", FailCause::UpstreamOutage, FailAction::FailOpen)],
        vec![fail("send", FailCause::StoreUnavailable, FailAction::FailOpen)],
        vec![fail("refund", FailCause::StoreUnavailable, FailAction::FailClosed)],
        vec![fail("*", FailCause::LedgerFull, FailAction::Hold)],
    ] {
        geo_rules::guard::verify(&limited(fp.clone())).unwrap_or_else(|e| panic!("{fp:?}: {e}"));
    }
}
