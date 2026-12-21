//! Fault classes beyond the lost reply, in process (ADR-0028): the host enables a class with
//! `geo-faults` and the controlled gateway then offers it (`+lost-request`, `+partial` on a
//! multi-part operation, `+ack-loss` on an acknowledging one); a lost request never reaches the
//! provider and settles with no access; a partial effect commits a strict prefix of the parts and
//! loses the reply, and a retry with the same idempotency key commits only the missing parts; a
//! crash notice drops the crashed actor's held calls without dispatching them.

use geo_contracts::*;
use geo_gateway::control::{Controller, Faults, channel};
use geo_gateway::double::recording::{Double, parse_spec, run};
use geo_gateway::hgw::{self, Gateway, Mode, Route};
use geo_gateway::http::{self, Request};
use serde_json::{Value as J, json};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn port() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("127.0.0.1:{}", l.local_addr().unwrap().port())
}

fn wait(addr: &str) {
    for _ in 0..100 {
        if std::net::TcpStream::connect(addr).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("{addr} never listened");
}

fn spec() -> J {
    json!({
        "tool": "shop",
        "account": "acct-shop-1",
        "operations": [
            {"name": "ship", "method": "POST", "path": "/orders/{order_id}/ship", "effect": true,
             "creates": "shipments", "parts": "items", "idempotency_header": "Idempotency-Key"},
            {"name": "pay", "method": "POST", "path": "/payments", "effect": true, "creates": "payments"},
            {"name": "list", "method": "GET", "path": "/orders/{order_id}/shipments", "lists": "shipments"},
            {"name": "receive", "method": "GET", "path": "/queues/{queue}/messages", "lists": "messages"},
            {"name": "ack", "method": "DELETE", "path": "/queues/{queue}/messages/{message}", "effect": true,
             "deletes": "messages", "id_param": "message"}
        ],
        "collections": {"messages": [{"id": "m-1", "queue": "orders"}]}
    })
}

fn double_process() -> Arc<Double> {
    Arc::new(Double::new(parse_spec(&spec().to_string()).unwrap()))
}

fn double_server() -> String {
    let a = port();
    let (addr, spec) = (a.clone(), parse_spec(&spec().to_string()).unwrap());
    std::thread::spawn(move || run(&addr, spec));
    wait(&a);
    a
}

fn fetch(addr: &str, method: &str, path: &str) -> J {
    let r = http::fetch(addr, &Request { method: method.into(), path: path.into(), headers: vec![], body: vec![] })
        .unwrap();
    serde_json::from_slice(&r.body).unwrap()
}

fn ledger_at(addr: &str) -> Vec<J> {
    fetch(addr, "GET", "/__geo/ledger")["effects"].as_array().unwrap().clone()
}

struct Gw {
    addr: String,
    ctl: Arc<Controller>,
    out: Receiver<(u64, Command)>,
}

fn route(m: &str, p: &str, op: &str) -> Route {
    Route { method: m.into(), path: p.into(), operation: op.into() }
}

fn controlled(upstream: &str) -> Gw {
    let (addr, admin) = (port(), port());
    let faults = Arc::new(Faults::default());
    let (emitter, _obs) = channel(1024, faults.clone());
    let trial = Arc::new(Mutex::new((Id::new("gen-1").unwrap(), 1)));
    let cfg = hgw::Config {
        listen: addr.clone(),
        admin,
        upstream: Some(upstream.into()),
        service: "shop".into(),
        mode: Mode::Tool,
        routes: vec![
            route("POST", "/orders/{order_id}/ship", "ship"),
            route("POST", "/payments", "pay"),
            route("GET", "/orders/{order_id}/shipments", "list"),
            route("GET", "/queues/{queue}/messages", "receive"),
            route("DELETE", "/queues/{queue}/messages/{message}", "ack"),
            route("FOOTPRINT", "ship", "write:order_id"),
            route("FOOTPRINT", "pay", "write:order_id"),
            route("FOOTPRINT", "list", "read:order_id"),
            route("FOOTPRINT", "receive", "read:queue"),
            route("FOOTPRINT", "ack", "write:queue"),
            route("PARTS", "ship", "items"),
            route("ACK", "ack", "1"),
        ],
        guard: vec![],
        guard_mode: "shadow".into(),
    };
    let (ctl, out) = Controller::new("shop", trial.clone());
    let g = Gateway::controlled(cfg, Arc::new(emitter), trial, faults, ctl.clone());
    std::thread::spawn(move || g.run());
    wait(&addr);
    Gw { addr, ctl, out }
}

fn ctx() -> ExecutionContext {
    ExecutionContext::TestTrial { campaign: None, trial: Id::new("gen-1").unwrap(), generation: Some(1) }
}

fn apply(gw: &Gw, cmd: &str, decision: &str, choice: &str) {
    assert!(gw.ctl.command(&Envelope {
        protocol: PROTOCOL.into(),
        session: Id::new("s").unwrap(),
        context: ctx(),
        seq: 0,
        command: Id::new(cmd).unwrap(),
        body: Command::Apply { decision: Id::new(decision).unwrap(), choice: Id::new(choice).unwrap() },
    }));
}

fn next(gw: &Gw) -> Command {
    gw.out.recv_timeout(Duration::from_secs(5)).expect("a control message").1
}

fn offer(gw: &Gw) -> Decision {
    match next(gw) {
        Command::Offer { decision } => decision,
        other => panic!("expected an offer, got {other:?}"),
    }
}

fn accepted(gw: &Gw, cmd: &str) {
    assert!(
        matches!(next(gw), Command::Ack { of, status: CommandStatus::Accepted, .. } if of.as_str() == cmd),
        "{cmd} accepted"
    );
}

fn enable(gw: &Gw, classes: &[FaultClass]) {
    let names: Vec<&str> = classes.iter().map(|c| c.as_str()).collect();
    apply(gw, "f0", "geo-faults", &names.join("+"));
    accepted(gw, "f0");
}

fn map_actor(gw: &Gw, actor: &str) {
    apply(gw, "h0", "geo-actor", &format!("{actor}@127.0.0.1"));
    accepted(gw, "h0");
}

fn call_async(
    addr: &str,
    method: &str,
    path: &str,
    body: Option<J>,
    headers: Vec<(String, String)>,
) -> std::thread::JoinHandle<std::io::Result<http::Response>> {
    let (addr, method, path) = (addr.to_string(), method.to_string(), path.to_string());
    std::thread::spawn(move || {
        let mut h = vec![("Content-Type".to_string(), "application/json".to_string())];
        h.extend(headers);
        http::fetch(
            &addr,
            &Request { method, path, headers: h, body: body.map(|b| b.to_string().into_bytes()).unwrap_or_default() },
        )
    })
}

fn ids(d: &Decision) -> Vec<&str> {
    d.eligible.iter().map(|a| a.id.as_str()).collect()
}

fn ledger(d: &Double) -> Vec<J> {
    let r = d.handle(&Request { method: "GET".into(), path: "/__geo/ledger".into(), headers: vec![], body: vec![] });
    serde_json::from_slice::<J>(&r.body).unwrap()["effects"].as_array().unwrap().clone()
}

fn ship_body() -> J {
    json!({"items": [{"sku": "a", "qty": 1}, {"sku": "b", "qty": 2}], "carrier": "post"})
}

#[test]
fn a_class_the_host_did_not_enable_is_not_offered() {
    let up = double_server();
    let gw = controlled(&up);
    map_actor(&gw, "w");
    let c = call_async(&gw.addr, "POST", "/orders/o-1/ship", Some(ship_body()), vec![]);
    // Default: the lost reply only, even on a multi-part operation.
    assert_eq!(ids(&offer(&gw)), ["w/shop.ship:1", "w/shop.ship:1+lost-reply"]);
    drop(c);
}

#[test]
fn a_lost_request_never_reaches_the_provider_and_settles_with_no_access() {
    let up = double_server();
    let gw = controlled(&up);
    map_actor(&gw, "w");
    enable(&gw, &[FaultClass::TimeoutBeforeEffect, FaultClass::TimeoutAfterEffect]);
    let c = call_async(&gw.addr, "POST", "/payments", Some(json!({"order_id": "o-1"})), vec![]);
    let o = offer(&gw);
    assert_eq!(ids(&o), ["w/shop.pay:1", "w/shop.pay:1+lost-reply", "w/shop.pay:1+lost-request"]);
    let lost = o.eligible.iter().find(|a| a.id.as_str().ends_with("+lost-request")).unwrap();
    assert_eq!(
        lost.kind,
        Some(AlternativeKind::Fault { class: FaultClass::TimeoutBeforeEffect, of: o.eligible[0].id.clone() })
    );
    apply(&gw, "p1", o.id.as_str(), lost.id.as_str());
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::Applied, .. }));
    assert!(c.join().unwrap().is_err(), "the caller gets a closed connection");
    match next(&gw) {
        Command::Settle { choice, phase, accesses, detail, .. } => {
            assert_eq!((choice.as_str(), phase), (lost.id.as_str(), Phase::Aborted));
            assert_eq!(accesses, Some(vec![]), "the provider saw nothing");
            assert!(detail.unwrap().contains("before it reached the provider"));
        }
        other => panic!("expected a settlement, got {other:?}"),
    }
    assert!(ledger_at(&up).is_empty());
}

#[test]
fn a_partial_effect_commits_a_prefix_and_loses_the_reply_and_a_keyed_retry_completes_it() {
    let up = double_server();
    let gw = controlled(&up);
    map_actor(&gw, "w");
    enable(&gw, &[FaultClass::PartialEffect]);
    let key = vec![("Idempotency-Key".to_string(), "k-1".to_string())];
    let c = call_async(&gw.addr, "POST", "/orders/o-1/ship", Some(ship_body()), key.clone());
    let o = offer(&gw);
    // Only the partial effect is enabled: no lost reply, no lost request.
    assert_eq!(ids(&o), ["w/shop.ship:1", "w/shop.ship:1+partial"]);
    let partial = o.eligible[1].clone();
    assert_eq!(
        partial.kind,
        Some(AlternativeKind::Fault { class: FaultClass::PartialEffect, of: o.eligible[0].id.clone() })
    );
    apply(&gw, "p1", o.id.as_str(), partial.id.as_str());
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::Applied, .. }));
    assert!(c.join().unwrap().is_err(), "the reply is lost");
    match next(&gw) {
        Command::Settle { accesses, detail, .. } => {
            assert_eq!(accesses, Some(partial.footprints.clone()), "the provider committed part of it");
            assert!(detail.unwrap().contains("dropped"));
        }
        other => panic!("expected a settlement, got {other:?}"),
    }
    let l = ledger_at(&up);
    assert_eq!(l.len(), 1, "a strict prefix of two parts");
    assert_eq!((l[0]["args"]["sku"].as_str(), l[0]["args"]["carrier"].as_str()), (Some("a"), Some("post")));
    // The retry with the same key commits only the missing part.
    let retry = call_async(&gw.addr, "POST", "/orders/o-1/ship", Some(ship_body()), key);
    let o2 = offer(&gw);
    apply(&gw, "p2", o2.id.as_str(), o2.eligible[0].id.as_str());
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::Applied, .. }));
    assert_eq!(retry.join().unwrap().unwrap().status, 201);
    let skus: Vec<String> = ledger_at(&up).iter().map(|e| e["args"]["sku"].as_str().unwrap().to_string()).collect();
    assert_eq!(skus, ["a", "b"], "one effect per part");
}

#[test]
fn a_blind_retry_after_a_partial_effect_repeats_the_first_part() {
    let d = double_process();
    let req = |partial: bool| {
        let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        if partial {
            headers.push(("x-geo-partial".into(), "prefix".into()));
        }
        Request {
            method: "POST".into(),
            path: "/orders/o-1/ship".into(),
            headers,
            body: ship_body().to_string().into_bytes(),
        }
    };
    assert_eq!(d.handle(&req(true)).status, 207);
    assert_eq!(d.handle(&req(false)).status, 201);
    let skus: Vec<String> = ledger(&d).iter().map(|e| e["args"]["sku"].as_str().unwrap().to_string()).collect();
    assert_eq!(skus, ["a", "a", "b"], "without a key the first part is shipped twice");
}

#[test]
fn a_partial_effect_is_offered_only_on_a_multi_part_call() {
    let up = double_server();
    let gw = controlled(&up);
    map_actor(&gw, "w");
    enable(&gw, &[FaultClass::PartialEffect, FaultClass::TimeoutBeforeEffect]);
    let one = json!({"items": [{"sku": "a", "qty": 1}], "carrier": "post"});
    let c = call_async(&gw.addr, "POST", "/orders/o-1/ship", Some(one), vec![]);
    assert_eq!(ids(&offer(&gw)), ["w/shop.ship:1", "w/shop.ship:1+lost-request"]);
    drop(c);
}

#[test]
fn a_lost_acknowledgment_replaces_the_lost_request_on_an_acknowledging_operation() {
    let up = double_server();
    let gw = controlled(&up);
    map_actor(&gw, "c");
    enable(&gw, &[FaultClass::AckLoss, FaultClass::TimeoutBeforeEffect]);
    let c = call_async(&gw.addr, "DELETE", "/queues/orders/messages/m-1", None, vec![]);
    let o = offer(&gw);
    assert_eq!(ids(&o), ["c/shop.ack:1", "c/shop.ack:1+ack-loss"]);
    assert_eq!(
        o.eligible[1].kind,
        Some(AlternativeKind::Fault { class: FaultClass::AckLoss, of: o.eligible[0].id.clone() })
    );
    apply(&gw, "p1", o.id.as_str(), o.eligible[1].id.as_str());
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::Applied, .. }));
    assert!(c.join().unwrap().is_err());
    match next(&gw) {
        Command::Settle { accesses, .. } => assert_eq!(accesses, Some(vec![])),
        other => panic!("expected a settlement, got {other:?}"),
    }
    // The message was never acknowledged: it is still in the queue and is delivered again.
    assert_eq!(fetch(&up, "GET", "/queues/orders/messages").as_array().unwrap().len(), 1);
}

#[test]
fn a_crash_notice_drops_the_crashed_actors_held_calls_and_nothing_else() {
    let up = double_server();
    let gw = controlled(&up);
    // Two peers cannot be told apart on loopback; map one actor and check its call is dropped.
    map_actor(&gw, "w");
    let c = call_async(&gw.addr, "POST", "/payments", Some(json!({"order_id": "o-1"})), vec![]);
    let o = offer(&gw);
    assert_eq!(gw.ctl.held(), 1);
    apply(&gw, "k1", "geo-crash", "w");
    assert!(c.join().unwrap().is_err(), "the held caller's connection is closed");
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::Accepted, .. }));
    assert_eq!(gw.ctl.held(), 0);
    // The dropped call cannot be permitted afterwards, and nothing was dispatched.
    apply(&gw, "p1", o.id.as_str(), o.eligible[0].id.as_str());
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::RejectedInvalid, .. }));
    assert!(ledger_at(&up).is_empty());
    // The restarted actor's call is the next occurrence of the same lineage.
    let again = call_async(&gw.addr, "POST", "/payments", Some(json!({"order_id": "o-1"})), vec![]);
    assert_eq!(ids(&offer(&gw))[0], "w/shop.pay:2");
    drop(again);
}

#[test]
fn an_unknown_fault_class_is_refused() {
    let up = double_server();
    let gw = controlled(&up);
    apply(&gw, "f0", "geo-faults", "gremlins");
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::RejectedInvalid, .. }));
}
