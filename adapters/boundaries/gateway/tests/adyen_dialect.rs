//! The simulated Adyen (modelled on Adyen's public docs): a refund over REST with JSON bodies and the
//! Idempotency-Key header, accepted now (`received`) and settled later by a REFUND webhook, plus the same refund
//! through MCP tools. Everything runs the data in `src/double/dialects/adyen.json`.

use geo_gateway::double::recording::{self, Spec};
use geo_gateway::http::{self, Request, Response};
use serde_json::{Value as J, json};
use std::time::Duration;

fn seed() -> J {
    let d: J = serde_json::from_str(include_str!("../../../discovery/infer/descriptions/adyen.json")).unwrap();
    d["seed"].clone()
}

fn spec() -> Spec {
    recording::parse_spec(
        &json!({
            "tool": "adyen", "account": "acct-adyen", "mcp_path": "/", "dialect": "adyen",
            "operations": [
                {"name": "payments_refunds", "method": "POST", "path": "/v72/payments/{paymentPspReference}/refunds",
                 "effect": true, "creates": "refunds", "id_field": "pspReference", "status": 201,
                 "idempotency_header": "Idempotency-Key", "mcp": "create_refund"},
                {"name": "list_refunds", "mcp": "list_refunds", "lists": "refunds"},
                {"name": "get_refund", "mcp": "get_refund", "gets": "refunds", "id_param": "pspReference", "id_field": "pspReference"},
                {"name": "list_payments", "mcp": "list_payments", "lists": "payments"}
            ],
            "collections": seed()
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

fn post(addr: &str, path: &str, body: J, key: Option<&str>) -> Response {
    let mut h = vec![("Content-Type".to_string(), "application/json".to_string())];
    if let Some(k) = key {
        h.push(("Idempotency-Key".into(), k.into()));
    }
    http::fetch(
        addr,
        &Request { method: "POST".into(), path: path.into(), headers: h, body: body.to_string().into_bytes() },
    )
    .unwrap()
}

fn get(addr: &str, path: &str) -> J {
    let r =
        http::fetch(addr, &Request { method: "GET".into(), path: path.into(), headers: vec![], body: vec![] }).unwrap();
    serde_json::from_slice(&r.body).unwrap_or(J::Null)
}

fn body(r: &Response) -> J {
    serde_json::from_slice(&r.body).unwrap()
}

fn header<'a>(r: &'a Response, k: &str) -> Option<&'a str> {
    r.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
}

fn refund(addr: &str, psp: &str, value: i64, currency: &str, key: Option<&str>) -> Response {
    post(
        addr,
        &format!("/v72/payments/{psp}/refunds"),
        json!({"merchantAccount": "SimulatedMerchant", "reference": "r-1", "amount": {"value": value, "currency": currency}}),
        key,
    )
}

#[test]
fn a_refund_is_received_now_and_settled_later_by_a_webhook() {
    let a = start();
    let r = refund(&a, "PSP_SIM0001", 3000, "EUR", Some("k-1"));
    assert_eq!(r.status, 201, "{}", String::from_utf8_lossy(&r.body));
    let b = body(&r);
    assert_eq!((b["status"].as_str(), b["amount"]["value"].as_i64()), (Some("received"), Some(3000)));
    assert_eq!(b["paymentPspReference"], "PSP_SIM0001");
    assert!(b["pspReference"].as_str().unwrap().starts_with("RFND_SIM"));
    assert_eq!(b["simulated"], "simulated, modelled on Adyen's public docs");
    // The payment's refunded total moves at once; no webhook has been sent yet.
    let st = get(&a, "/__geo/state");
    assert_eq!(st["collections"]["payments"][0]["refundedValue"], 3000);
    assert_eq!(st["webhooks"].as_array().unwrap().len(), 0);
    // The host lets the virtual clock reach the settlement: the refund settles and the event is sent.
    let timers = get(&a, "/__geo/timers");
    let key = timers["timers"][0]["timer"].as_str().unwrap().to_string();
    let e = post(&a, "/__geo/expire", json!({"timer": key}), None);
    assert_eq!(e.status, 200);
    let st = get(&a, "/__geo/state");
    assert_eq!(st["collections"]["refunds"][0]["status"], "settled");
    let w = &st["webhooks"][0];
    assert_eq!((w["eventCode"].as_str(), w["success"].as_str()), (Some("REFUND"), Some("true")));
    assert_eq!(w["originalReference"], "PSP_SIM0001");
    assert_eq!(w["amount"]["value"], 3000);
    assert_eq!(get(&a, "/__geo/webhooks")["webhooks"].as_array().unwrap().len(), 1);
}

#[test]
fn the_idempotency_key_makes_a_repeat_one_refund_and_a_changed_body_is_refused() {
    let a = start();
    let first = refund(&a, "PSP_SIM0001", 2000, "EUR", Some("k-1"));
    let again = refund(&a, "PSP_SIM0001", 2000, "EUR", Some("k-1"));
    assert_eq!(again.status, 201);
    assert_eq!(header(&again, "idempotency-key"), Some("k-1"));
    assert_eq!(body(&again)["pspReference"], body(&first)["pspReference"]);
    assert_eq!(get(&a, "/__geo/ledger")["effects"].as_array().unwrap().len(), 1);
    let other = refund(&a, "PSP_SIM0001", 2500, "EUR", Some("k-1"));
    assert_eq!(other.status, 422);
    let b = body(&other);
    assert_eq!(
        (b["errorCode"].as_str(), b["errorType"].as_str(), b["status"].as_u64()),
        (Some("704"), Some("validation"), Some(422))
    );
    assert_eq!(get(&a, "/__geo/ledger")["effects"].as_array().unwrap().len(), 1);
    // Without a key a repeat is a second refund.
    refund(&a, "PSP_SIM0001", 2000, "EUR", None);
    assert_eq!(get(&a, "/__geo/ledger")["effects"].as_array().unwrap().len(), 2);
    // A key longer than 64 characters is refused.
    let long = "k".repeat(65);
    assert_eq!(refund(&a, "PSP_SIM0001", 100, "EUR", Some(&long)).status, 422);
}

#[test]
fn refusals_use_adyens_envelope() {
    let a = start();
    let r = refund(&a, "PSP_NOPE", 100, "EUR", None);
    assert_eq!(r.status, 422);
    assert_eq!(body(&r)["errorCode"], "905");
    // The currency must be the payment's (a multi-currency account).
    let r = refund(&a, "PSP_SIM0001", 100, "USD", None);
    assert_eq!(r.status, 422);
    assert!(body(&r)["message"].as_str().unwrap().contains("does not match the payment currency EUR"));
    // More than is left.
    let r = refund(&a, "PSP_SIM0001", 8001, "EUR", None);
    assert_eq!(r.status, 422);
    assert_eq!(refund(&a, "PSP_SIM0001", 8000, "EUR", None).status, 201);
    let r = refund(&a, "PSP_SIM0001", 1, "EUR", None);
    assert!(body(&r)["message"].as_str().unwrap().contains("already been fully refunded"));
    // No amount: Adyen needs one.
    let r = post(&a, "/v72/payments/PSP_SIM0002/refunds", json!({"merchantAccount": "SimulatedMerchant"}), None);
    assert_eq!(r.status, 422);
    assert_eq!(get(&a, "/__geo/ledger")["effects"].as_array().unwrap().len(), 1);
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
fn the_mcp_tools_share_the_ledger_with_the_rest_route() {
    let a = start();
    let (r, _) = rpc(
        &a,
        None,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
    );
    let sid = header(&r, "Mcp-Session-Id").unwrap().to_string();
    let call = |id: u32, name: &str, args: J| {
        rpc(
            &a,
            Some(&sid),
            json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}}),
        )
        .1
    };
    let amount = |v: i64| json!({"paymentPspReference": "PSP_SIM0002", "amount": {"value": v, "currency": "USD"}});
    // A lost reply on the agent's side: the same call again is a second refund (the tool carries no key).
    let one = call(2, "create_refund", amount(5000));
    let two = call(3, "create_refund", amount(5000));
    assert_eq!(one["result"]["isError"], false);
    assert_ne!(one["result"]["structuredContent"]["pspReference"], two["result"]["structuredContent"]["pspReference"]);
    // The REST route sees the refunds the tools made: one ledger per provider.
    let third = refund(&a, "PSP_SIM0002", 2000, "USD", None);
    assert_eq!(third.status, 201);
    assert_eq!(get(&a, "/__geo/ledger")["effects"].as_array().unwrap().len(), 3);
    let listed = call(4, "list_refunds", json!({"paymentPspReference": "PSP_SIM0002"}));
    assert_eq!(listed["result"]["structuredContent"]["data"].as_array().unwrap().len(), 3);
    let id = one["result"]["structuredContent"]["pspReference"].as_str().unwrap().to_string();
    let got = call(5, "get_refund", json!({"pspReference": id}));
    assert_eq!(got["result"]["structuredContent"]["amount"]["value"], 5000);
    // 5000 + 5000 + 2000 of 12000 is all there is: one more minor unit is refused.
    let over = call(6, "create_refund", amount(1));
    assert_eq!(over["result"]["isError"], true);
}
