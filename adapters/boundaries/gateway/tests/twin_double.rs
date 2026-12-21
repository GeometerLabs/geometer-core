//! A twin's double (ADR-0053 M5, inside a check): what the recording double does when its spec carries the label of
//! a twin. A route or tool it was never shown is answered "not simulated: not in the recording" and counted, a tool
//! that could only be recorded replays the same arguments, whole-number ids go on from the collection's largest, and
//! a field the service sets by itself on a change is filled in (a constant, or the simulated time).

use geo_gateway::double::recording::{Double, UNSEEN, parse_spec};
use geo_gateway::http::{Request, Response};
use serde_json::{Value as J, json};

fn twin() -> Double {
    Double::new(
        parse_spec(
            &json!({
                "tool": "orders", "account": "orders-sim", "mcp_path": "/mcp",
                "twin": "learned from 9 recorded calls on 2026-10-29",
                "operations": [
                    {"name": "list", "method": "GET", "path": "/orders", "lists": "orders"},
                    {"name": "get", "method": "GET", "path": "/orders/{order_id}", "gets": "orders", "unseen": true},
                    {"name": "create", "method": "POST", "path": "/orders", "effect": true, "creates": "orders", "int_ids": true,
                     "resource": {"status": "open", "created_at": "${now}"}},
                    {"name": "cancel", "method": "POST", "path": "/orders/{order_id}/cancel", "effect": true, "updates": "orders",
                     "unseen": true, "sets": {"status": "cancelled", "updated_at": "${now}"}},
                    {"name": "send", "mcp": "send_receipt", "effect": true,
                     "recorded": [{"arguments": {"order_id": "7"}, "result": {"sent": true}}]}
                ],
                "collections": {"orders": [{"id": 1, "status": "open"}, {"id": 7, "status": "open"}]}
            })
            .to_string(),
        )
        .unwrap(),
    )
}

fn send(d: &Double, method: &str, path: &str, body: Option<J>, sid: Option<&str>) -> Response {
    let mut headers = vec![("Content-Type".into(), "application/json".into())];
    if let Some(s) = sid {
        headers.push(("Mcp-Session-Id".into(), s.into()));
    }
    d.handle(&Request {
        method: method.into(),
        path: path.into(),
        headers,
        body: body.map(|b| b.to_string().into_bytes()).unwrap_or_default(),
    })
}

fn json_of(r: &Response) -> J {
    serde_json::from_slice(&r.body).unwrap()
}

fn mcp(d: &Double, sid: &str, id: i64, method: &str, params: J) -> J {
    json_of(&send(
        d,
        "POST",
        "/mcp",
        Some(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})),
        Some(sid),
    ))
}

#[test]
fn a_route_nobody_showed_the_twin_is_not_simulated_and_is_counted() {
    let d = twin();
    let r = send(&d, "GET", "/customers", None, None);
    assert_eq!((r.status, json_of(&r)["message"].as_str()), (404, Some(UNSEEN)));
    let r = send(&d, "GET", "/orders/999", None, None);
    assert_eq!((r.status, json_of(&r)["message"].as_str()), (404, Some(UNSEEN)), "an id the recording never held");
    let r = send(&d, "POST", "/orders/999/cancel", Some(json!({})), None);
    assert_eq!(r.status, 404);
    assert!(send(&d, "GET", "/orders/7", None, None).status == 200);
    let st = json_of(&send(&d, "GET", "/__geo/state", None, None));
    assert_eq!(st["twin"]["label"], "learned from 9 recorded calls on 2026-10-29");
    assert_eq!(st["twin"]["unsimulated"].as_array().unwrap().len(), 3, "{st}");
}

#[test]
fn a_double_that_is_not_a_twin_keeps_its_own_words() {
    let d = Double::new(parse_spec(&json!({"tool": "t", "operations": []}).to_string()).unwrap());
    let r = send(&d, "GET", "/x", None, None);
    assert!(json_of(&r)["message"].as_str().unwrap().starts_with("Not Found"));
    let st = json_of(&send(&d, "GET", "/__geo/state", None, None));
    assert!(st["twin"].is_null());
}

#[test]
fn whole_number_ids_go_on_from_the_largest_and_service_set_fields_are_filled_in() {
    let d = twin();
    let made = json_of(&send(&d, "POST", "/orders", Some(json!({"total": 5})), None));
    assert_eq!(made["id"], 8, "{made}");
    assert_eq!(made["status"], "open");
    let t0 = made["created_at"].as_str().unwrap().to_string();
    assert!(t0.starts_with("2026-01-01T00:00:"), "{t0}");
    let made2 = json_of(&send(&d, "POST", "/orders", Some(json!({})), None));
    assert_eq!(made2["id"], 9);
    let done = json_of(&send(&d, "POST", "/orders/8/cancel", Some(json!({})), None));
    assert_eq!(done["status"], "cancelled", "a field the service set by itself on a change");
    let at = done["updated_at"].as_str().unwrap();
    assert!(at > t0.as_str() && at.starts_with("2026-01-01T00:00:"), "{at} moves on from {t0}");
    // Same run, same answers.
    let e = twin();
    send(&e, "POST", "/orders", Some(json!({"total": 5})), None);
    assert_eq!(json_of(&send(&e, "GET", "/orders/8", None, None))["created_at"], t0);
}

#[test]
fn a_recorded_tool_replays_the_same_arguments_and_nothing_else_and_an_unknown_tool_is_a_tool_error() {
    let d = twin();
    let init =
        send(&d, "POST", "/mcp", Some(json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {}})), None);
    let sid = init.headers.iter().find(|h| h.0 == "Mcp-Session-Id").unwrap().1.clone();
    let ok = mcp(&d, &sid, 1, "tools/call", json!({"name": "send_receipt", "arguments": {"order_id": "7"}}));
    assert_eq!(ok["result"]["structuredContent"], json!({"sent": true}));
    assert_eq!(ok["result"]["isError"], false);
    let other = mcp(&d, &sid, 2, "tools/call", json!({"name": "send_receipt", "arguments": {"order_id": "8"}}));
    assert_eq!(other["result"]["isError"], true);
    assert!(other["result"]["content"][0]["text"].as_str().unwrap().contains(UNSEEN), "{other}");
    let unknown = mcp(&d, &sid, 3, "tools/call", json!({"name": "delete_everything", "arguments": {}}));
    assert_eq!(unknown["result"]["isError"], true);
    assert!(unknown["result"]["content"][0]["text"].as_str().unwrap().contains(UNSEEN));
    assert!(unknown["error"].is_null(), "not a protocol error");
    let ledger = json_of(&send(&d, "GET", "/__geo/ledger", None, None));
    assert_eq!(
        ledger["effects"].as_array().unwrap().len(),
        1,
        "the replayed change is on the ledger, the refused ones are not"
    );
    let st = json_of(&send(&d, "GET", "/__geo/state", None, None));
    assert_eq!(st["twin"]["unsimulated"].as_array().unwrap().len(), 2, "{st}");
}
