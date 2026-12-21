//! The simulated Stripe (modelled on Stripe's public docs): the refund path over REST with form bodies and
//! Idempotency-Key, and the same refund through MCP tools served at the root path.

use geo_gateway::double::recording::{self, Spec};
use geo_gateway::double::stripe;
use geo_gateway::http::{self, Request, Response};
use serde_json::{Value as J, json};
use std::time::Duration;

fn spec() -> Spec {
    recording::parse_spec(
        &json!({
            "tool": "stripe", "account": "acct-stripe", "mcp_path": "/", "dialect": "stripe",
            "operations": [
                {"name": "refunds_create", "method": "POST", "path": "/v1/refunds", "effect": true, "creates": "refunds",
                 "status": 200, "idempotency_header": "Idempotency-Key", "mcp": "create_refund"},
                {"name": "refunds_list", "method": "GET", "path": "/v1/refunds", "lists": "refunds",
                 "match_fields": ["payment_intent", "charge"]},
                {"name": "refunds_get", "method": "GET", "path": "/v1/refunds/{refund}", "gets": "refunds"},
                {"name": "charges_get", "method": "GET", "path": "/v1/charges/{charge}", "gets": "charges"},
                {"name": "intents_get", "method": "GET", "path": "/v1/payment_intents/{intent}", "gets": "payment_intents"},
                {"name": "list_payment_intents", "mcp": "list_payment_intents", "lists": "payment_intents"}
            ],
            "collections": stripe::seed()
        })
        .to_string(),
    )
    .unwrap()
}

fn start() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("127.0.0.1:{}", l.local_addr().unwrap().port());
    drop(l);
    let (a, s) = (addr.clone(), spec());
    std::thread::spawn(move || recording::run(&a, s));
    for _ in 0..100 {
        if std::net::TcpStream::connect(&addr).is_ok() {
            return addr;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("never listened");
}

fn form(addr: &str, path: &str, body: &str, key: Option<&str>) -> Response {
    let mut h = vec![("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string())];
    if let Some(k) = key {
        h.push(("Idempotency-Key".into(), k.into()));
    }
    http::fetch(addr, &Request { method: "POST".into(), path: path.into(), headers: h, body: body.as_bytes().to_vec() })
        .unwrap()
}

fn get(addr: &str, path: &str) -> (u16, J) {
    let r =
        http::fetch(addr, &Request { method: "GET".into(), path: path.into(), headers: vec![], body: vec![] }).unwrap();
    (r.status, serde_json::from_slice(&r.body).unwrap_or(J::Null))
}

fn body(r: &Response) -> J {
    serde_json::from_slice(&r.body).unwrap()
}

fn ledger(addr: &str) -> Vec<J> {
    get(addr, "/__geo/ledger").1["effects"].as_array().cloned().unwrap_or_default()
}

fn header<'a>(r: &'a Response, k: &str) -> Option<&'a str> {
    r.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
}

#[test]
fn a_form_encoded_refund_with_an_idempotency_key_is_made_once() {
    let a = start();
    let first =
        form(&a, "/v1/refunds", "payment_intent=pi_sim0001&amount=1000&metadata%5Border_id%5D=1234", Some("k-1"));
    assert_eq!(first.status, 200, "{}", String::from_utf8_lossy(&first.body));
    let r = body(&first);
    assert_eq!(
        (r["object"].as_str(), r["amount"].as_i64(), r["status"].as_str()),
        (Some("refund"), Some(1000), Some("succeeded"))
    );
    assert_eq!(r["metadata"], json!({"order_id": "1234"}));
    assert!(r["id"].as_str().unwrap().starts_with("re_sim"));
    assert!(header(&first, "Idempotent-Replayed").is_none());
    // The same key and parameters: the saved result, flagged, and no second effect.
    let again =
        form(&a, "/v1/refunds", "payment_intent=pi_sim0001&amount=1000&metadata%5Border_id%5D=1234", Some("k-1"));
    assert_eq!(again.status, 200);
    assert_eq!(header(&again, "Idempotent-Replayed"), Some("true"));
    assert_eq!(body(&again)["id"], r["id"]);
    assert_eq!(ledger(&a).len(), 1);
    assert_eq!(get(&a, "/v1/charges/ch_sim0001").1["amount_refunded"], 1000);
    // The same key with other parameters is refused and changes nothing.
    let other = form(&a, "/v1/refunds", "payment_intent=pi_sim0001&amount=2000", Some("k-1"));
    assert_eq!(other.status, 400);
    assert_eq!(body(&other)["error"]["type"], "idempotency_error");
    assert!(body(&other)["error"]["message"].as_str().unwrap().contains("Keys for idempotent requests"));
    assert_eq!(ledger(&a).len(), 1);
    // Without a key a repeat is a second refund (Stripe does not deduplicate it).
    form(&a, "/v1/refunds", "payment_intent=pi_sim0001&amount=1000", None);
    assert_eq!(ledger(&a).len(), 2);
    assert_eq!(get(&a, "/v1/charges/ch_sim0001").1["amount_refunded"], 2000);
}

#[test]
fn refusals_and_reads_have_stripes_shapes() {
    let a = start();
    let missing = form(&a, "/v1/refunds", "payment_intent=pi_nope", None);
    assert_eq!(missing.status, 404);
    assert_eq!(body(&missing)["error"]["code"], "resource_missing");
    let too_much = form(&a, "/v1/refunds", "charge=ch_sim0003&amount=999999", Some("k-9"));
    assert_eq!(too_much.status, 400);
    // A refused request saved nothing: the key is still free for a valid one.
    assert_eq!(form(&a, "/v1/refunds", "charge=ch_sim0003&amount=100", Some("k-9")).status, 200);
    let (st, list) = get(&a, "/v1/refunds?payment_intent=pi_sim0003");
    assert_eq!((st, list["object"].as_str(), list["data"].as_array().map(Vec::len)), (200, Some("list"), Some(1)));
    assert_eq!(get(&a, "/v1/refunds?payment_intent=pi_sim0001").1["data"].as_array().unwrap().len(), 0);
    let id = list["data"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(get(&a, &format!("/v1/refunds/{id}")).1["amount"], 100);
    let (st, e) = get(&a, "/v1/refunds/re_nope");
    assert_eq!((st, e["error"]["message"].as_str()), (404, Some("No such refund: 're_nope'")));
    assert_eq!(get(&a, "/v1/payment_intents/pi_sim0002").1["amount"], 12000);
}

fn rpc(addr: &str, sid: Option<&str>, msg: J) -> (Response, J) {
    let mut h = vec![("Content-Type".to_string(), "application/json".to_string())];
    if let Some(s) = sid {
        h.push(("Mcp-Session-Id".into(), s.into()));
    }
    let r = http::fetch(
        addr,
        &Request { method: "POST".into(), path: "/".into(), headers: h, body: msg.to_string().into_bytes() },
    )
    .unwrap();
    let j = serde_json::from_slice(&r.body).unwrap_or(J::Null);
    (r, j)
}

#[test]
fn the_hosted_tools_are_listed_and_called_at_the_root_path() {
    let a = start();
    let (r, init) = rpc(
        &a,
        None,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
    );
    assert!(init["result"]["capabilities"]["tools"].is_object());
    let sid = header(&r, "Mcp-Session-Id").unwrap().to_string();
    let (_, tools) = rpc(&a, Some(&sid), json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let names: Vec<&str> =
        tools["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"create_refund") && names.contains(&"list_payment_intents"), "{names:?}");
    // The agent looks first, then refunds what it found.
    let (_, listed) = rpc(
        &a,
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "list_payment_intents", "arguments": {}}}),
    );
    let pis = &listed["result"]["structuredContent"]["data"];
    assert_eq!(pis.as_array().unwrap().len(), 3);
    let pi = pis[0]["id"].as_str().unwrap().to_string();
    let call = |id: u32| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "create_refund", "arguments": {"payment_intent": pi, "amount": 500}}});
    let (_, one) = rpc(&a, Some(&sid), call(4));
    assert_eq!(one["result"]["isError"], false);
    assert_eq!(one["result"]["structuredContent"]["amount"], 500);
    // MCP carries no idempotency key: the same call again is a second refund.
    let (_, two) = rpc(&a, Some(&sid), call(5));
    assert_ne!(one["result"]["structuredContent"]["id"], two["result"]["structuredContent"]["id"]);
    assert_eq!(ledger(&a).len(), 2);
    // An unknown payment intent is a tool error with Stripe's message.
    let (_, bad) = rpc(
        &a,
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "create_refund", "arguments": {"payment_intent": "pi_nope"}}}),
    );
    assert_eq!(bad["result"]["isError"], true);
    assert_eq!(ledger(&a).len(), 2);
}
