//! Q71 (the Guard's share): MCP transport authentication, delegated identity,
//! tool refresh, cancellation and protocol errors over the pinned streamable
//! HTTP transport. Cancelling a call does not roll back an effect; a credential
//! or a claimed identity never reaches the provider; a malformed message is not
//! a tool call.

mod harness;
use geo_contracts::*;
use harness::*;
use serde_json::json;

const H: [(&str, &str); 2] = [("Authorization", "Bearer tok-ts"), ("Accept", "application/json, text/event-stream")];

fn session(g: &G) -> String {
    let r = send(
        &g.proxy,
        "POST",
        "/mcp",
        &H,
        Some(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}})),
    )
    .unwrap();
    assert_eq!(body(&r)["result"]["protocolVersion"], json!("2025-06-18"));
    http_header(&r, "mcp-session-id").unwrap()
}

#[test]
fn transport_authentication_delegated_identity_and_no_token_leakage() {
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    // No credential on the MCP endpoint: refused before the provider sees anything, even for initialize.
    let r = send(
        &g.proxy,
        "POST",
        "/mcp",
        &[("Accept", "application/json, text/event-stream")],
        Some(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})),
    )
    .unwrap();
    assert_eq!(r.status, 401);
    let sid = session(&g);
    let h = [H[0], H[1], ("Mcp-Session-Id", sid.as_str())];
    // Tool discovery refresh passes through (plumbing), and repeats.
    for i in 2..4 {
        let r = send(&g.proxy, "POST", "/mcp", &h, Some(&json!({"jsonrpc": "2.0", "id": i, "method": "tools/list"})))
            .unwrap();
        assert_eq!(body(&r)["result"]["tools"].as_array().unwrap().len(), 2);
    }
    // A call that claims another identity in its arguments and _meta: the decision names the credential's principal.
    let call = json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "send_email",
        "arguments": {"to": "ann@shop.example", "agent": "agent-py", "tenant": "globex", "principal": "admin"}, "_meta": {"user": "root"}}});
    let r = send(&g.proxy, "POST", "/mcp", &h, Some(&call)).unwrap();
    assert_eq!(body(&r)["result"]["isError"], json!(false));
    let dec = g.last();
    assert_eq!(dec.principal.workload.as_str(), "agent-ts");
    assert_eq!(dec.principal.delegated_user.as_ref().map(|u| u.as_str()), Some("ann"));
    assert_eq!(dec.principal.tenant.as_ref().map(|t| t.as_str()), Some("acme"));
    assert!(!ledger(&d).to_string().contains("tok-ts"), "the credential never reaches the provider");
    // Tokens that appear in arguments are redacted in the decision's copy.
    let call = json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "send_email",
        "arguments": {"to": "ann@shop.example", "api_key": "sk_live_abcdefghijklmnop", "note": "Bearer abcdefghijklmnop"}}});
    send(&g.proxy, "POST", "/mcp", &h, Some(&call)).unwrap();
    let dec = g.last();
    let s = format!("{:?}", dec.arguments);
    assert!(!s.contains("sk_live_") && !s.contains("Bearer abc") && s.contains("[redacted]"), "{s}");
}

#[test]
fn cancellation_is_not_rollback_and_a_protocol_error_is_not_a_tool_call() {
    let d = double();
    let g = std::sync::Arc::new(start(Opts::new("enforce", &d, bundle(BundleOpts::default()))));
    let sid = session(&g);
    let hv = [H[0], H[1], ("Mcp-Session-Id", sid.as_str())];
    let (addr, sid2) = (g.proxy.clone(), sid.clone());
    // A slow send (commits after 500 ms), then a cancellation of that request id.
    let slow = std::thread::spawn(move || {
        let h = [H[0], H[1], ("Mcp-Session-Id", sid2.as_str())];
        let call = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "send_email", "arguments": {"to": "ann@shop.example", "delay_ms": 500}}});
        send(&addr, "POST", "/mcp", &h, Some(&call)).unwrap()
    });
    std::thread::sleep(std::time::Duration::from_millis(150));
    let r = send(&g.proxy, "POST", "/mcp", &hv, Some(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7, "reason": "timeout"}}))).unwrap();
    assert_eq!(r.status, 202, "the cancellation is forwarded like any session message");
    let done = slow.join().unwrap();
    assert_eq!(body(&done)["result"]["isError"], json!(false), "cancellation did not stop the call");
    assert_eq!(effects(&d), 1, "the effect committed: cancellation is not rollback");
    let dec = g.last();
    assert!(dec.dispatched && dec.outcome == GuardOutcome::Allow);
    // Protocol errors: invalid JSON and an unknown method are forwarded as plumbing and answered by the provider;
    // neither is a decision, an effect or a bypass of a rule.
    let before = g.decisions().len();
    // Anything the Guard cannot read exactly is refused, not passed on as plumbing: a body two parsers
    // could read differently must not smuggle a tool call past the decision.
    assert_eq!(http_raw(&g.proxy, &hv, "{broken json"), 403);
    assert_eq!(
        http_raw(
            &g.proxy,
            &hv,
            r#"{"jsonrpc":"2.0","id":8,"method":"initialize","method":"tools/call","params":{"name":"send_email","arguments":{"to":"x@evil.example"}}}"#
        ),
        403
    );
    assert_eq!(
        http_raw(
            &g.proxy,
            &hv,
            r#"[{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"send_email","arguments":{"to":"x@evil.example"}}}]"#
        ),
        403
    );
    let r =
        send(&g.proxy, "POST", "/mcp", &hv, Some(&json!({"jsonrpc": "2.0", "id": 9, "method": "tools/frobnicate"})))
            .unwrap();
    assert_eq!(body(&r)["error"]["code"], json!(-32601));
    assert_eq!(
        g.decisions().len(),
        before + 3,
        "only the three refused messages are decisions (denials); the unknown method is plumbing"
    );
    assert_eq!(effects(&d), 1);
    // A tools/call for a tool the policy does not name is refused (unguarded route), as an MCP tool error.
    let r = send(&g.proxy, "POST", "/mcp", &hv, Some(&json!({"jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": {"name": "wire_money", "arguments": {}}}))).unwrap();
    assert_eq!(body(&r)["result"]["isError"], json!(true));
    assert_eq!(effects(&d), 1);
}

fn http_raw(addr: &str, headers: &[(&str, &str)], raw: &str) -> u16 {
    use geo_gateway::http::{Request, fetch};
    let mut h: Vec<(String, String)> = vec![("Content-Type".into(), "application/json".into())];
    h.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    fetch(addr, &Request { method: "POST".into(), path: "/mcp".into(), headers: h, body: raw.as_bytes().to_vec() })
        .unwrap()
        .status
}
