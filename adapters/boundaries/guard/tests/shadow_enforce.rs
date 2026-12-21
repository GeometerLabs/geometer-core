//! Q57: shadow versus enforce on the exact same policy and call. Shadow
//! forwards the original request exactly once and records the would-result
//! (and never claims prevention); an enforced denial or hold has no dispatch.

mod harness;
use geo_contracts::*;
use harness::*;
use serde_json::json;

#[test]
fn shadow_forwards_once_where_enforce_stops_the_same_call() {
    let bundle = bundle(BundleOpts::default());
    let (d_shadow, d_enforce) = (double(), double());
    let shadow = start(Opts::new("shadow", &d_shadow, bundle.clone()));
    let enforce = start(Opts::new("enforce", &d_enforce, bundle.clone()));

    // A message to an address the rule does not allow.
    let bad = json!({"to": "someone@evil.example", "subject": "x"});
    let rs = post(&shadow.proxy, "tok-py", "/v1/messages", &bad);
    let re = post(&enforce.proxy, "tok-py", "/v1/messages", &bad);
    assert_eq!(rs.status, 200, "shadow forwards the original request");
    assert_eq!(re.status, 403, "enforce refuses it");
    assert_eq!(effects(&d_shadow), 1, "shadow forwarded exactly once");
    assert_eq!(effects(&d_enforce), 0, "an enforced denial has no dispatch");

    let (s, e) = (shadow.last(), enforce.last());
    assert_eq!(
        (s.policy.clone(), s.call.clone()),
        (e.policy.clone(), e.call.clone()),
        "same policy digest and same call digest"
    );
    assert_eq!((s.outcome, e.outcome), (GuardOutcome::Deny, GuardOutcome::Deny), "the same would-result");
    assert!(!s.enforced && !s.prevented && s.dispatched, "shadow never claims prevention: {s:?}");
    assert!(e.enforced && e.prevented && !e.dispatched, "enforce prevented and did not dispatch: {e:?}");
    assert_eq!(s.evaluations[0].decision, "deny");
    assert_eq!(s.principal.workload.as_str(), "agent-py");
    assert_eq!(s.principal.authentication, Authentication::GatewayVerified);
    assert_eq!(s.principal.delegated_user.as_ref().map(|u| u.as_str()), Some("ann"));

    // A large refund with no approval: a would-hold in shadow (forwarded once,
    // no approval request created), a real hold in enforce (pending, no dispatch).
    let big = refund("o-1", "60.00", "rr-1");
    assert_eq!(post(&shadow.proxy, "tok-py", "/v1/refunds", &big).status, 200);
    assert_eq!(post(&enforce.proxy, "tok-py", "/v1/refunds", &big).status, 202);
    assert_eq!(effects(&d_shadow), 2);
    assert_eq!(effects(&d_enforce), 0);
    let (s, e) = (shadow.last(), enforce.last());
    assert_eq!((s.outcome, e.outcome), (GuardOutcome::Hold, GuardOutcome::Hold));
    assert_eq!(s.call, e.call);
    assert!(s.approval.is_none(), "a shadow hold is hypothetical: no approval request");
    assert!(e.approval.is_some());
    assert_eq!(shadow.guard.store.approvals(None, 10).unwrap().len(), 0);
    assert_eq!(enforce.guard.store.approvals(Some("pending"), 10).unwrap().len(), 1);
    // A small refund: allowed in both, forwarded once each.
    let small = refund("o-1", "5.00", "rr-2");
    assert_eq!(post(&shadow.proxy, "tok-py", "/v1/refunds", &small).status, 200);
    assert_eq!(post(&enforce.proxy, "tok-py", "/v1/refunds", &small).status, 200);
    assert_eq!(effects(&d_shadow), 3);
    assert_eq!(effects(&d_enforce), 1);
    assert_eq!(shadow.last().outcome, GuardOutcome::Allow);
    // The response the agent sees is the provider's, unchanged.
    let r = post(&enforce.proxy, "tok-py", "/v1/refunds", &refund("o-2", "1.00", "rr-9"));
    assert_eq!(body(&r)["object"], json!("refund"));
    // Neither Guard leaked its own credential to the provider.
    assert!(ledger(&d_enforce)["effects"][0]["args"].get("authorization").is_none());
}

#[test]
fn a_bundle_with_shadow_only_rules_cannot_enforce() {
    let b = bundle(BundleOpts { state: ActivationState::GuardShadow, ..Default::default() });
    assert!(!geo_rules::guard::may_enforce(&b));
    let d = double();
    let shadow = start(Opts::new("shadow", &d, b.clone()));
    assert_eq!(post(&shadow.proxy, "tok-py", "/v1/messages", &json!({"to": "a@shop.example"})).status, 200);
    // Enforce refuses to start on it: the review reached guard_shadow, not production.
    let tmp = tempfile::tempdir().unwrap();
    let cfg = geo_guard::config::Config {
        mode: "enforce".into(),
        state: tmp.path().join("s.db"),
        bundle: tmp.path().join("b.json"),
        ..shadow.guard.cfg().as_ref().clone()
    };
    std::fs::write(&cfg.bundle, b.encode()).unwrap();
    let err = geo_guard::engine::Guard::new(cfg, geo_guard::util::system_clock(), None).err().unwrap();
    assert!(err.contains("shadow, not enforce"), "{err}");
}

#[test]
fn mcp_path_is_decided_like_the_rest_path() {
    let bundle = bundle(BundleOpts::default());
    let (ds, de) = (double(), double());
    let shadow = start(Opts::new("shadow", &ds, bundle.clone()));
    let enforce = start(Opts::new("enforce", &de, bundle));
    for (g, d, blocked) in [(&shadow, &ds, false), (&enforce, &de, true)] {
        let init = send(&g.proxy, "POST", "/mcp", &[("Authorization", "Bearer tok-ts"), ("Accept", "application/json, text/event-stream")],
            Some(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}))).unwrap();
        let sid = http::header(&init.headers, "mcp-session-id")
            .expect("the provider's session id passes through")
            .to_string();
        let h = [
            ("Authorization", "Bearer tok-ts"),
            ("Accept", "application/json, text/event-stream"),
            ("Mcp-Session-Id", sid.as_str()),
        ];
        let list =
            send(&g.proxy, "POST", "/mcp", &h, Some(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})))
                .unwrap();
        assert!(
            body(&list)["result"]["tools"].as_array().unwrap().len() >= 2,
            "session messages are plumbing, forwarded"
        );
        let call = send(&g.proxy, "POST", "/mcp", &h, Some(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "send_email", "arguments": {"to": "x@evil.example"}}}))).unwrap();
        let b = body(&call);
        assert_eq!(b["result"]["isError"], json!(blocked), "{b}");
        assert_eq!(effects(d), usize::from(!blocked));
        let dec = g.last();
        assert_eq!(dec.operation, "send");
        assert_eq!(dec.outcome, GuardOutcome::Deny);
        assert_eq!(dec.prevented, blocked);
    }
    use geo_gateway::http;
}
