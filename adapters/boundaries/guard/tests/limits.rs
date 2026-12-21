//! Q59: scoped spend limits by atomic reservation in the Guard's durable
//! store. Concurrent agents and replicas (two Guards over one store) can never
//! both pass on a stale read; a limit that cannot be enforced atomically is an
//! unsupported binding.

mod harness;
use geo_contracts::*;
use harness::*;
use serde_json::{Value as J, json};
use std::sync::Arc;

#[test]
fn parallel_agents_across_replicas_never_exceed_the_cap() {
    let d = double();
    let opts =
        || BundleOpts { rules: vec![allowlist_rule()], limits: vec![spend_limit("100.00")], ..Default::default() };
    let r1 = start(Opts::new("enforce", &d, bundle(opts())));
    let mut o2 = Opts::new("enforce", &d, bundle(opts()));
    o2.share = Some((r1.tmp.clone(), 1));
    let r2 = start(o2);
    assert_eq!(r1.guard.store.active().unwrap().unwrap().digest, r2.guard.store.active().unwrap().unwrap().digest);
    let addrs = Arc::new([r1.proxy.clone(), r2.proxy.clone()]);
    // 16 threads, two agents, two replicas: 16 refunds of 30.00 against a 100.00 cap on one order.
    let handles: Vec<_> = (0..16)
        .map(|i| {
            let addrs = addrs.clone();
            std::thread::spawn(move || {
                let token = if i % 2 == 0 { "tok-py" } else { "tok-ts" };
                post(&addrs[i % 2], token, "/v1/refunds", &refund("o-1", "30.00", &format!("rr-{i}"))).status
            })
        })
        .collect();
    let statuses: Vec<u16> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let ok = statuses.iter().filter(|s| **s == 200).count();
    assert_eq!(ok, 3, "exactly three 30.00 refunds fit under 100.00: {statuses:?}");
    assert_eq!(statuses.iter().filter(|s| **s == 403).count(), 13);
    assert_eq!(effects(&d), 3, "the provider saw exactly the admitted calls");
    let key = "enforce|acme|refund-per-order|o-1";
    assert_eq!(r1.guard.store.usage(key).unwrap(), 90_000_000);
    // Another order has its own scope.
    assert_eq!(post(&r2.proxy, "tok-py", "/v1/refunds", &refund("o-2", "30.00", "rr-x")).status, 200);
    // Committed reservations are recorded per decision.
    let committed: usize = r1.decisions().iter().filter(|d| d.dispatched).map(|d| d.reservations.len()).sum();
    assert_eq!(committed, 4);
    // A refusal names the limit and does not consume capacity.
    let r = post(&r1.proxy, "tok-ts", "/v1/refunds", &refund("o-1", "10.00", "rr-y"));
    assert_eq!(r.status, 200, "10.00 remain, 10.00 fits: {}", String::from_utf8_lossy(&r.body));
    let r = post(&r1.proxy, "tok-ts", "/v1/refunds", &refund("o-1", "1.00", "rr-z"));
    assert_eq!(r.status, 403);
    assert!(String::from_utf8_lossy(&r.body).contains("refund-per-order"));
}

#[test]
fn a_released_reservation_returns_capacity_and_an_unknown_one_keeps_it() {
    let d = double();
    // A provider that refuses (unknown order: 404) releases; the slow one is unknown.
    let g = start(Opts::new(
        "enforce",
        &d,
        bundle(BundleOpts { rules: vec![allowlist_rule()], limits: vec![spend_limit("100.00")], ..Default::default() }),
    ));
    let key = "enforce|acme|refund-per-order|o-404";
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-404", "40.00", "rr-1"));
    assert_eq!(r.status, 404, "the provider refused: no effect");
    assert_eq!(g.guard.store.usage(key).unwrap(), 0, "a definite refusal returns the capacity");
    let res = g.guard.store.reservations(g.last().id.as_str()).unwrap();
    assert_eq!(res[0].state, ReservationState::Released);
    // Provider unreachable: nothing sent, capacity returns.
    let dead = start(Opts::new(
        "enforce",
        &port(),
        bundle(BundleOpts { rules: vec![allowlist_rule()], limits: vec![spend_limit("100.00")], ..Default::default() }),
    ));
    assert_eq!(post(&dead.proxy, "tok-py", "/v1/refunds", &refund("o-1", "40.00", "rr-1")).status, 502);
    assert_eq!(dead.guard.store.usage("enforce|acme|refund-per-order|o-1").unwrap(), 0);
    // A lost reply is an unknown outcome: the capacity stays held until reconciliation.
    let lossy = lossy_relay(&d, 1);
    let l = start(Opts::new(
        "enforce",
        &lossy,
        bundle(BundleOpts { rules: vec![allowlist_rule()], limits: vec![spend_limit("100.00")], ..Default::default() }),
    ));
    let r = post(&l.proxy, "tok-py", "/v1/refunds", &refund("o-1", "40.00", "rr-2"));
    assert_eq!(r.status, 504);
    assert_eq!(http_header(&r, "guard-outcome"), Some("unknown".into()));
    assert_eq!(effects(&d), 1, "the provider committed although the reply was lost");
    assert_eq!(
        l.guard.store.usage("enforce|acme|refund-per-order|o-1").unwrap(),
        40_000_000,
        "unknown outcomes keep their capacity"
    );
    assert_eq!(l.guard.store.reservations(l.last().id.as_str()).unwrap()[0].state, ReservationState::Unknown);
}

#[test]
fn shadow_counts_would_be_overspend_without_touching_enforcement_state() {
    let d = double();
    let g = start(Opts::new(
        "shadow",
        &d,
        bundle(BundleOpts { rules: vec![allowlist_rule()], limits: vec![spend_limit("100.00")], ..Default::default() }),
    ));
    for i in 0..4 {
        assert_eq!(
            post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "30.00", &format!("rr-{i}"))).status,
            200,
            "shadow always forwards"
        );
    }
    let ds = g.decisions();
    assert_eq!(
        ds.iter().map(|d| d.outcome).collect::<Vec<_>>(),
        [GuardOutcome::Allow, GuardOutcome::Allow, GuardOutcome::Allow, GuardOutcome::Deny]
    );
    assert!(ds[3].reasons.iter().any(|r| r.contains("would be exceeded")));
    assert!(ds.iter().all(|d| d.reservations.is_empty() && !d.prevented), "shadow reserves nothing");
    assert_eq!(g.guard.store.usage("enforce|acme|refund-per-order|o-1").unwrap(), 0);
    assert_eq!(effects(&d), 4);
}

#[test]
fn a_limit_that_cannot_be_enforced_atomically_is_an_unsupported_binding() {
    let mut l = spend_limit("100.00");
    l.coordination = "provider_state".into();
    l.id = Id::new("stock-level").unwrap();
    let b = bundle(BundleOpts { limits: vec![l, spend_limit("100.00")], ..Default::default() });
    assert_eq!(b.limits.len(), 1, "only the guard_store limit is enforced");
    assert!(
        b.unsupported.iter().any(|u| u.contains("stock-level") && u.contains("outside the Guard")),
        "{:?}",
        b.unsupported
    );
    // The same for a rule family a single call cannot decide (a state bound) and for an
    // at-most-once rule with no intent contract: reported, never approximated.
    let numeric = geo_rules::binding::version(
        Id::new("stock-non-negative").unwrap(),
        RuleBody::NumericBound {
            ns: "store-db.stock".into(),
            column: "qty".into(),
            min: Some(Value::int(0)),
            max: None,
        },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    );
    let b = bundle(BundleOpts { rules: vec![numeric, once_rule()], ..Default::default() });
    assert!(b.rules.is_empty());
    assert_eq!(b.unsupported.len(), 2, "{:?}", b.unsupported);
    assert!(b.unsupported[0].contains("stock-non-negative") && b.unsupported[0].contains("reservation"));
    assert!(b.unsupported[1].contains("no intent contract"));
    // A call missing the scope field cannot be limited: refused, not waved through.
    let d = double();
    let g = start(Opts::new(
        "enforce",
        &d,
        bundle(BundleOpts { rules: vec![allowlist_rule()], limits: vec![spend_limit("100.00")], ..Default::default() }),
    ));
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &json!({"amount": "5.00"}));
    assert_eq!(r.status, 403);
    assert!(String::from_utf8_lossy(&r.body).contains("cannot be applied"));
    assert_eq!(effects(&d), 0);
}

#[test]
fn a_limit_refusal_has_its_own_reason_code_real_numbers_and_leaves_the_general_code_alone() {
    let d = double();
    let count = GuardLimit {
        id: Id::new("refunds-per-hour").unwrap(),
        tool: tool(),
        operation: "refund".into(),
        kind: LimitKind::Count,
        amount_field: None,
        scope: vec![],
        cap: Value::Int("2".into()),
        window_seconds: Some(3600),
        coordination: "guard_store".into(),
        reviewed_by: Id::new("owner").unwrap(),
    };
    let g = start(Opts::new(
        "enforce",
        &d,
        bundle(BundleOpts {
            rules: vec![allowlist_rule()],
            limits: vec![spend_limit("100.00"), count],
            ..Default::default()
        }),
    ));
    // Spend: 3 x 30.00 of 100.00 on one order, then 20.00 more does not fit.
    for i in 0..2 {
        assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "30.00", &format!("rr-{i}"))).status, 200);
    }
    // The count limit is reached (two refunds an hour, any order); the spend limit would still allow this one.
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "1.00", "rr-c"));
    assert_eq!(r.status, 403);
    let gd = body(&r)["guard"].clone();
    assert_eq!(
        (gd["code"].as_str(), gd["retry"].as_str(), gd["reason_code"].as_str()),
        (Some("refused_by_policy"), Some("no"), Some("limit_exceeded")),
        "{gd}"
    );
    assert_eq!(
        gd["reason"],
        "limit refunds-per-hour would be exceeded (2 of 2 calls already counted for this scope); refused before dispatch"
    );
    assert_eq!(gd["detail"]["kind"], "count");
    assert_eq!(
        (gd["detail"]["used"].as_str(), gd["detail"]["cap"].as_str(), gd["detail"]["requested"].as_str()),
        (Some("2"), Some("2"), Some("1"))
    );
    assert_eq!(gd["detail"]["window_seconds"], 3600);
    let hour = 3_600_000u64;
    assert_eq!(gd["detail"]["resets_at_ms"], ((g.now() / hour + 1) * hour).to_string());
    // A rule's refusal has no reason_code: only a limit does.
    let r = post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "x@evil.example"}));
    assert_eq!(r.status, 403);
    assert!(body(&r)["guard"].get("reason_code").is_none(), "{}", String::from_utf8_lossy(&r.body));
    // Spend: after the hour, the count window is new and the spend limit (no window) speaks for itself.
    g.advance(hour);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "50.00", "rr-s"));
    assert_eq!(r.status, 403);
    let gd = body(&r)["guard"].clone();
    assert_eq!(gd["reason_code"], "limit_exceeded");
    assert_eq!(
        gd["reason"],
        "limit refund-per-order would be exceeded (60.00 of 100.00 already reserved for this scope; this call adds 50.00); refused before dispatch"
    );
    assert_eq!(gd["detail"]["kind"], "spend");
    assert_eq!(gd["detail"]["scope"], json!(["order_id"]));
    assert_eq!(gd["detail"]["window_seconds"], J::Null);
    assert_eq!(gd["detail"]["resets_at_ms"], J::Null);
}

#[test]
fn spend_limit_with_string_encoding_reads_nested_dotted_amount_and_refuses_json_number() {
    let d = double();
    let mut lim = spend_limit("50.00");
    lim.amount_field = Some(format!("{}money.value", geo_guard::engine::STRING_AMOUNT_PREFIX));
    let g = start(Opts::new("enforce", &d, bundle(BundleOpts { rules: vec![allowlist_rule()], limits: vec![lim], ..Default::default() })));

    // Bare JSON number is refused when encoding is "string".
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &json!({"order_id": "o-1", "amount": "1.00", "money": {"value": 20}, "refund_request_id": "rr-num"}));
    assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
    assert!(String::from_utf8_lossy(&r.body).contains("encoding"));
    assert_eq!(effects(&d), 0);

    // Nested dotted string amount succeeds within cap (even though top-level amount is 1.00), then blocks when cap is exceeded.
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &json!({"order_id": "o-1", "amount": "1.00", "money": {"value": "30.00"}, "refund_request_id": "rr-str-1"}));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &json!({"order_id": "o-1", "amount": "1.00", "money": {"value": "25.00"}, "refund_request_id": "rr-str-2"}));
    assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
    assert!(String::from_utf8_lossy(&r.body).contains("refund-per-order"));
}
