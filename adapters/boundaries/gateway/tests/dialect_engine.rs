//! The pack engine, one data-driven behaviour at a time, with a made-up dialect ("acme") defined inline in the
//! spec (`dialect_def`): nothing here is a real provider.

use geo_gateway::double::recording::{self, Spec};
use geo_gateway::http::{self, Request, Response};
use serde_json::{Value as J, json};
use std::time::Duration;

fn dialect() -> J {
    json!({
        "name": "acme", "label": "simulated, modelled on Acme's public docs", "body": {"form": false},
        "error": {"envelope": {"code": "${code}", "detail": "${message}", "kind": "${type}"}, "keep_if_present": "code",
                  "types": {"404": "missing", "default": "bad_request"},
                  "not_found": {"status": 404, "message": "no ${singular} ${id}", "code": "E404"}},
        "idempotency": {"max_key_len": 8, "scope": "operation", "ttl": 100, "replay_header": ["X-Replayed", "${key}"],
                        "too_long": {"status": 400, "message": "key too long", "code": "E1"},
                        "mismatch": {"status": 409, "message": "key ${key} reused", "code": "E2"}},
        "list": {"envelope": {"results": "${items}", "more": "${has_more}"}, "limit": "per_page", "cursor": "after", "default_limit": 2},
        "ids": {"prefixes": {"orders": "ord_"}, "fallback_chars": 3, "fallback_suffix": "-x"},
        "concurrency": {"request_header": "If-Match", "response_header": "ETag", "version_field": "version",
                        "conflict": {"status": 412, "message": "stale", "code": "E412"},
                        "required": {"status": 428, "message": "If-Match required", "code": "E428"}}
    })
}

fn spec() -> Spec {
    recording::parse_spec(
        &json!({
            "tool": "acme", "account": "acct-acme", "dialect_def": dialect(),
            "operations": [
                {"name": "create_order", "method": "POST", "path": "/orders", "effect": true, "creates": "orders",
                 "idempotency_header": "Idem", "status": 201, "expires": {"after": 150, "set": {"state": "late"}}},
                {"name": "create_note", "method": "POST", "path": "/notes", "effect": true, "creates": "notes", "idempotency_header": "Idem"},
                {"name": "list_orders", "method": "GET", "path": "/orders", "lists": "orders"},
                {"name": "get_order", "method": "GET", "path": "/orders/{id}", "gets": "orders"},
                {"name": "update_order", "method": "PATCH", "path": "/orders/{id}", "effect": true, "updates": "orders"}
            ],
            "collections": {"orders": [{"id": "ord_seed", "version": 3, "note": "a"}]}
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

fn send(a: &str, method: &str, path: &str, body: J, headers: &[(&str, &str)]) -> Response {
    let mut h = vec![("Content-Type".to_string(), "application/json".to_string())];
    h.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    let body = if body.is_null() { vec![] } else { body.to_string().into_bytes() };
    http::fetch(a, &Request { method: method.into(), path: path.into(), headers: h, body }).unwrap()
}

fn j(r: &Response) -> J {
    serde_json::from_slice(&r.body).unwrap_or(J::Null)
}

fn header<'a>(r: &'a Response, k: &str) -> Option<&'a str> {
    r.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
}

#[test]
fn the_error_envelope_ids_and_not_found_come_from_the_data() {
    let a = start();
    let r = send(&a, "POST", "/orders", json!({"sku": "x"}), &[]);
    assert_eq!(r.status, 201);
    assert!(j(&r)["id"].as_str().unwrap().starts_with("ord_"));
    let r = send(&a, "POST", "/notes", json!({"t": 1}), &[]);
    assert!(j(&r)["id"].as_str().unwrap().starts_with("not-x"), "{}", j(&r));
    let r = send(&a, "GET", "/orders/nope", J::Null, &[]);
    assert_eq!(r.status, 404);
    assert_eq!(j(&r), json!({"code": "E404", "detail": "no order nope", "kind": "missing"}));
    // A body that is not JSON: the generic refusal, in the dialect's shape.
    let r = http::fetch(
        &a,
        &Request { method: "POST".into(), path: "/orders".into(), headers: vec![], body: b"x=1".to_vec() },
    )
    .unwrap();
    assert_eq!((r.status, j(&r)["kind"].as_str()), (400, Some("bad_request")));
}

#[test]
fn idempotency_length_scope_replay_header_and_expiry_come_from_the_data() {
    let a = start();
    let r = send(&a, "POST", "/orders", json!({"sku": "x"}), &[("Idem", "k1")]);
    assert_eq!(r.status, 201);
    let again = send(&a, "POST", "/orders", json!({"sku": "x"}), &[("Idem", "k1")]);
    assert_eq!((header(&again, "X-Replayed"), j(&again)["id"].clone()), (Some("k1"), j(&r)["id"].clone()));
    let other = send(&a, "POST", "/orders", json!({"sku": "y"}), &[("Idem", "k1")]);
    assert_eq!((other.status, j(&other)["code"].as_str()), (409, Some("E2")));
    // The scope is the operation: the same key on another operation is its own request.
    assert_eq!(send(&a, "POST", "/notes", json!({"t": 1}), &[("Idem", "k1")]).status, 201);
    assert_eq!(send(&a, "POST", "/orders", json!({}), &[("Idem", "123456789")]).status, 400);
    // After the virtual clock passes the key's lifetime, the key is free again and a new order is made.
    let timers = j(&send(&a, "GET", "/__geo/timers", J::Null, &[]));
    let t = timers["timers"][0]["timer"].as_str().unwrap().to_string();
    send(&a, "POST", "/__geo/expire", json!({"timer": t}), &[]);
    let fresh = send(&a, "POST", "/orders", json!({"sku": "y"}), &[("Idem", "k1")]);
    assert_eq!(fresh.status, 201);
    assert_ne!(j(&fresh)["id"], j(&r)["id"]);
}

#[test]
fn the_list_envelope_and_pagination_come_from_the_data() {
    let a = start();
    for n in 0..3 {
        send(&a, "POST", "/orders", json!({"n": n}), &[]);
    }
    let p1 = j(&send(&a, "GET", "/orders", J::Null, &[]));
    assert_eq!((p1["results"].as_array().unwrap().len(), p1["more"].clone()), (2, json!(true)));
    let last = p1["results"][1]["id"].as_str().unwrap().to_string();
    let p2 = j(&send(&a, "GET", &format!("/orders?after={last}&per_page=5"), J::Null, &[]));
    assert_eq!((p2["results"].as_array().unwrap().len(), p2["more"].clone()), (2, json!(false)));
}

#[test]
fn concurrency_tokens_refuse_a_stale_update_and_move_the_version() {
    let a = start();
    let g = send(&a, "GET", "/orders/ord_seed", J::Null, &[]);
    assert_eq!(j(&g)["version"], 3);
    // No token: the dialect requires one.
    let r = send(&a, "PATCH", "/orders/ord_seed", json!({"note": "b"}), &[]);
    assert_eq!((r.status, j(&r)["code"].as_str()), (428, Some("E428")));
    // A stale token: refused and nothing changes.
    let r = send(&a, "PATCH", "/orders/ord_seed", json!({"note": "b"}), &[("If-Match", "\"2\"")]);
    assert_eq!((r.status, j(&r)["code"].as_str()), (412, Some("E412")));
    assert_eq!(j(&send(&a, "GET", "/orders/ord_seed", J::Null, &[]))["note"], "a");
    // The current token: applied, the version moves and the new ETag is returned.
    let r = send(&a, "PATCH", "/orders/ord_seed", json!({"note": "b"}), &[("If-Match", "W/\"3\"")]);
    assert_eq!(r.status, 200);
    assert_eq!((header(&r, "ETag"), j(&r)["version"].clone()), (Some("\"4\""), json!(4)));
    // The old token no longer works.
    let r = send(&a, "PATCH", "/orders/ord_seed", json!({"note": "c"}), &[("If-Match", "\"3\"")]);
    assert_eq!(r.status, 412);
}

#[test]
fn an_unknown_dialect_name_is_refused() {
    let e = recording::parse_spec(&json!({"tool": "t", "dialect": "nope"}).to_string()).unwrap_err();
    assert!(e.contains("unknown dialect nope"), "{e}");
}
