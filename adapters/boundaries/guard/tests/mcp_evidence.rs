//! ADR-0053 slice M6: one evidence entry per MCP `tools/call` (over HTTP here; the stdio bridge shares the code).
//! The entry holds the server, the tool, the decision, digests of the request and the reply, and the time. Values only
//! with `[mcp] record_values = true`. The chain keeps verifying.

mod harness;
use geo_contracts::*;
use geo_evidence::export::{self, ExportOptions};
use geo_evidence::{Access, Ledger};
use harness::*;
use serde_json::{Value as J, json};

const H: [(&str, &str); 2] = [("Authorization", "Bearer tok-ts"), ("Accept", "application/json, text/event-stream")];

fn session(g: &G) -> String {
    let r = send(
        &g.proxy,
        "POST",
        "/mcp",
        &H,
        Some(&json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}})),
    )
    .unwrap();
    http_header(&r, "mcp-session-id").unwrap()
}

fn call(g: &G, id: u64, name: &str, args: J) -> J {
    let sid = session(g);
    let h = [H[0], H[1], ("Mcp-Session-Id", sid.as_str())];
    let r = send(
        &g.proxy,
        "POST",
        "/mcp",
        &h,
        Some(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}})),
    )
    .unwrap();
    body(&r)
}

/// The `McpCall` entries of the ledger, in order, with the ledger sequence number.
fn mcp_entries(l: &Ledger) -> Vec<(u64, J)> {
    let p = export::pack(l, &Access::Operator, TENANT, &ExportOptions::default()).unwrap();
    p.entries
        .iter()
        .filter(|e| e.body_type == "McpCall")
        .map(|e| (e.seq, serde_json::from_str::<J>(&e.body).unwrap()))
        .collect()
}

fn chain_verifies(l: &Ledger) {
    let anchor = l.anchor(TENANT, "test").unwrap();
    let p = export::pack(l, &Access::Operator, TENANT, &ExportOptions::default()).unwrap();
    let r = geo_verify::verify_pack(&p, &[anchor]);
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
}

fn sha(s: &str) -> String {
    geo_guard::util::sha256_hex(s)
}

#[test]
fn each_decision_kind_leaves_one_entry_with_digests_and_no_values_by_default() {
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    let allowed = call(&g, 1, "send_email", json!({"to": "ann@shop.example"}));
    assert_eq!(allowed["result"]["isError"], json!(false));
    let held = call(&g, 2, "refund", json!({"order_id": "o-77", "amount": "60.00", "refund_request": "rr-77"}));
    assert_eq!(held["result"]["isError"], json!(true), "{held}");
    let refused = call(&g, 3, "send_email", json!({"to": "eve@evil.example"}));
    assert_eq!(refused["result"]["isError"], json!(true), "{refused}");

    let l = g.ledger();
    let e = mcp_entries(&l);
    assert_eq!(e.len(), 3, "{e:?}");
    let by = |n: usize| &e[n].1;
    assert_eq!((by(0)["decision"].as_str(), by(0)["tool"].as_str()), (Some("allowed"), Some("send_email")));
    assert_eq!((by(1)["decision"].as_str(), by(1)["tool"].as_str()), (Some("held"), Some("refund")));
    assert_eq!(by(2)["decision"], json!("refused"));
    // The server's name defaults to the Guard's tool name; every entry says whether it was enforced.
    assert!(e.iter().all(|(_, b)| b["server"] == json!("payments") && b["enforced"] == json!(true)));
    // A reply digest only where the server answered; the digest is that of the reply the agent got.
    assert_eq!(by(0)["reply"], json!("digest"));
    assert_eq!(by(0)["reply_digest"], json!(sha(&allowed.to_string())), "same body as the digest");
    assert_eq!((by(1)["reply"].as_str(), by(2)["reply"].as_str()), (Some("none"), Some("none")));
    assert!(by(1)["reply_digest"].is_null());
    // The request digest is of the call's parameters.
    let params = json!({"name": "send_email", "arguments": {"to": "ann@shop.example"}});
    assert_eq!(by(0)["request_digest"], json!(sha(&params.to_string())));
    // The entry joins its decision (same subject) and holds no values.
    let pack = export::pack(&l, &Access::Operator, TENANT, &ExportOptions::default()).unwrap();
    for en in pack.entries.iter().filter(|x| x.body_type == "McpCall") {
        assert!(pack.entries.iter().any(|x| x.body_type == "GuardDecision" && x.subject == en.subject));
        assert!(en.payload.is_none(), "no payload without the opt-in");
        for needle in ["ann@shop.example", "eve@evil.example", "o-77", "rr-77"] {
            assert!(!en.body.contains(needle), "{needle} in {}", en.body);
        }
    }
    assert!(e.iter().all(|(_, b)| b["values_recorded"] == json!(false)));
    chain_verifies(&l);
}

#[test]
fn shadow_records_would_have_and_the_server_still_answers() {
    let d = double();
    let g = start(Opts::new("shadow", &d, bundle(BundleOpts::default())));
    call(&g, 1, "refund", json!({"order_id": "o-1", "amount": "60.00", "refund_request": "rr-1"}));
    call(&g, 2, "send_email", json!({"to": "eve@evil.example"}));
    call(&g, 3, "send_email", json!({"to": "ann@shop.example"}));
    let l = g.ledger();
    let e = mcp_entries(&l);
    let kinds: Vec<_> = e.iter().map(|(_, b)| b["decision"].as_str().unwrap().to_string()).collect();
    assert_eq!(kinds, ["would_hold", "would_refuse", "allowed"]);
    assert!(e.iter().all(|(_, b)| b["enforced"] == json!(false) && b["reply"] == json!("digest")));
    assert_eq!(effects(&d), 3, "shadow forwarded every call once");
    chain_verifies(&l);
}

#[test]
fn values_are_kept_only_when_guard_toml_opts_in_and_stay_in_a_payload_apart_from_the_chain() {
    let d = double();
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    o.tweak = Some(Box::new(|c: &mut geo_guard::config::Config| {
        c.mcp.record_values = true;
        c.mcp.server = Some("shop-mail".into());
    }));
    let g = start(o);
    call(&g, 1, "send_email", json!({"to": "ann@shop.example"}));
    let l = g.ledger();
    let e = mcp_entries(&l);
    assert_eq!(e.len(), 1);
    assert_eq!(e[0].1["server"], json!("shop-mail"));
    assert_eq!(e[0].1["values_recorded"], json!(true));
    assert!(!e[0].1.to_string().contains("ann@shop.example"), "the entry's body still holds digests only");
    let v = l.payload(&Access::Operator, TENANT, e[0].0).unwrap();
    let bytes = String::from_utf8(v.bytes.expect("the payload is kept")).unwrap();
    assert!(bytes.contains("ann@shop.example") && bytes.contains("send_email"), "{bytes}");
    assert_eq!(v.commitment_ok, Some(true));
    // Deleting the values leaves the chain intact.
    l.forget_payload(&Access::Operator, TENANT, e[0].0, None, "privacy request").unwrap();
    chain_verifies(&l);
}

#[test]
fn a_reply_that_never_came_is_lost() {
    let d = double();
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    o.tweak = Some(Box::new(|c: &mut geo_guard::config::Config| c.upstream_timeout_ms = 300));
    let g = start(o);
    call(&g, 1, "send_email", json!({"to": "ann@shop.example", "delay_ms": 1500}));
    let e = mcp_entries(&g.ledger());
    assert_eq!(e[0].1["decision"], json!("allowed"));
    assert_eq!(e[0].1["reply"], json!("lost"), "{e:?}");
    assert!(e[0].1["reply_digest"].is_null());
}

#[test]
fn a_server_that_answers_with_an_error_is_recorded_as_error() {
    let d = double();
    let g = start(Opts::new("shadow", &d, bundle(BundleOpts::default())));
    call(&g, 1, "no_such_tool", json!({}));
    let e = mcp_entries(&g.ledger());
    assert_eq!(e[0].1["tool"], json!("no_such_tool"));
    assert_eq!(e[0].1["reply"], json!("error"));
    assert!(e[0].1["reply_digest"].is_string());
}
