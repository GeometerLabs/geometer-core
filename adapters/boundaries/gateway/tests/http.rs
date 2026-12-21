//! HTTP gateway, tool double and scripted model, in process (Q10 over HTTP,
//! Q49 payload redaction, Q54 replay divergence and incomplete recordings).

use geo_contracts::*;
use geo_gateway::control::{Faults, channel};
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

fn double() -> String {
    let a = port();
    let cfg = geo_gateway::double::Config {
        listen: a.clone(),
        account: "acct-1".into(),
        orders: [("o-1".to_string(), "100.00".to_string())].into(),
    };
    std::thread::spawn(move || geo_gateway::double::run(cfg));
    wait(&a);
    a
}

fn model() -> String {
    let a = port();
    let l = a.clone();
    std::thread::spawn(move || geo_gateway::model::run(&l));
    wait(&a);
    a
}

struct Gw {
    addr: String,
    admin: String,
    rx: Receiver<Observation>,
    faults: Arc<Faults>,
}

fn gateway(mode: Mode, upstream: Option<String>, service: &str) -> Gw {
    guarded(mode, upstream, service, vec![], "shadow")
}

fn guarded(mode: Mode, upstream: Option<String>, service: &str, guard: Vec<RuleVersion>, guard_mode: &str) -> Gw {
    let (addr, admin) = (port(), port());
    let faults = Arc::new(Faults::default());
    let (emitter, rx) = channel(1024, faults.clone());
    let trial = Arc::new(Mutex::new((Id::new("gen-1").unwrap(), 1)));
    let cfg = hgw::Config {
        listen: addr.clone(),
        admin: admin.clone(),
        upstream,
        service: service.into(),
        mode,
        routes: vec![
            Route { method: "POST".into(), path: "/v1/refunds".into(), operation: "refund".into() },
            Route { method: "POST".into(), path: "/v1/messages".into(), operation: "send".into() },
            Route { method: "POST".into(), path: "/mcp".into(), operation: "mcp".into() },
            Route { method: "MCP".into(), path: "refund".into(), operation: "refund".into() },
            Route { method: "MCP".into(), path: "send_email".into(), operation: "send".into() },
        ],
        guard,
        guard_mode: guard_mode.into(),
    };
    let g = Gateway::new(cfg, Arc::new(emitter), trial, faults.clone());
    std::thread::spawn(move || g.run());
    wait(&addr);
    wait(&admin);
    Gw { addr, admin, rx, faults }
}

fn post(addr: &str, path: &str, body: &J, headers: &[(&str, &str)]) -> std::io::Result<http::Response> {
    let mut h: Vec<(String, String)> = vec![("Content-Type".into(), "application/json".into())];
    h.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    http::fetch(
        addr,
        &Request { method: "POST".into(), path: path.into(), headers: h, body: body.to_string().into_bytes() },
    )
}

fn get(addr: &str, path: &str) -> J {
    let r =
        http::fetch(addr, &Request { method: "GET".into(), path: path.into(), headers: vec![], body: vec![] }).unwrap();
    serde_json::from_slice(&r.body).unwrap()
}

fn drain(rx: &Receiver<Observation>) -> Vec<Observation> {
    std::thread::sleep(Duration::from_millis(100));
    rx.try_iter().collect()
}

#[test]
fn lost_reply_is_unknown_and_a_blind_retry_refunds_twice() {
    let d = double();
    let g = gateway(Mode::Tool, Some(d.clone()), "payments");
    let refund = json!({"order_id": "o-1", "amount": "10.00", "refund_request": "rr-1"});
    *g.faults.drop_response.lock().unwrap() = Some("refund".into());
    // The caller sees the connection end without a reply...
    assert!(post(&g.addr, "/v1/refunds", &refund, &[]).is_err());
    // ...although the provider committed the refund.
    assert_eq!(get(&d, "/__geo/ledger")["effects"].as_array().unwrap().len(), 1);
    let obs = drain(&g.rx);
    let names: Vec<_> = obs.iter().map(|o| (o.op.name.as_str(), o.phase)).collect();
    assert!(names.contains(&("payments.refund", Phase::Dispatched)), "{names:?}");
    assert!(names.contains(&("payments.refund", Phase::UnknownOutcome)), "{names:?}");
    let fault = obs.iter().find(|o| o.op.name.starts_with("fault.")).unwrap();
    assert!(fault.observer);
    // A blind retry (no idempotency key) creates a second effect for the same intent.
    assert_eq!(post(&g.addr, "/v1/refunds", &refund, &[]).unwrap().status, 200);
    assert_eq!(get(&d, "/__geo/ledger")["effects"].as_array().unwrap().len(), 2);
    let end = drain(&g.rx).into_iter().find(|o| o.phase == Phase::Completed).unwrap();
    assert_eq!(end.values["status"], Value::int(200));
}

#[test]
fn provider_idempotency_absorbs_the_retry() {
    let d = double();
    let g = gateway(Mode::Tool, Some(d.clone()), "payments");
    let refund = json!({"order_id": "o-1", "amount": "10.00", "refund_request": "rr-1"});
    *g.faults.drop_response.lock().unwrap() = Some("refund".into());
    assert!(post(&g.addr, "/v1/refunds", &refund, &[("Idempotency-Key", "rr-1")]).is_err());
    let r = post(&g.addr, "/v1/refunds", &refund, &[("Idempotency-Key", "rr-1")]).unwrap();
    assert_eq!(http::header(&r.headers, "idempotent-replayed"), Some("true"));
    assert_eq!(get(&d, "/__geo/ledger")["effects"].as_array().unwrap().len(), 1);
    let obs = drain(&g.rx);
    let d0 = obs.iter().find(|o| o.phase == Phase::Dispatched).unwrap();
    assert_eq!(d0.values["idempotency_key"], Value::Str("rr-1".into()));
}

#[test]
fn reserved_paths_and_secrets_never_pass() {
    let d = double();
    let g = gateway(Mode::Tool, Some(d.clone()), "payments");
    assert_eq!(post(&g.addr, "/__geo/reset", &json!({}), &[]).unwrap().status, 403);
    let body = json!({"order_id": "o-1", "amount": "1.00", "api_key": "hunter2", "note": "sk_live_abc"});
    post(&g.addr, "/v1/refunds", &body, &[("Authorization", "Bearer sk_live_zzz")]).unwrap();
    let obs = drain(&g.rx);
    let text = format!("{obs:?}");
    for s in ["hunter2", "sk_live_abc", "sk_live_zzz"] {
        assert!(!text.contains(s), "{s} leaked into observations");
    }
    let d0 = obs.iter().find(|o| o.phase == Phase::Dispatched).unwrap();
    assert!(matches!(&d0.values["headers"], Value::List(h) if h.contains(&Value::Str("authorization".into()))));
}

fn chat(addr: &str, stream: bool, task: &J) -> std::io::Result<http::Response> {
    post(
        addr,
        "/v1/chat/completions",
        &json!({"model": "scripted", "stream": stream, "messages": [
            {"role": "system", "content": "You process refunds."},
            {"role": "user", "content": task.to_string()}]}),
        &[("Authorization", "Bearer sk-test-secret")],
    )
}

#[test]
fn record_then_replay_without_the_model_and_divergence_is_explicit() {
    let m = model();
    let rec = gateway(Mode::Record, Some(m), "model");
    let task = json!({"refunds": [{"order_id": "o-1", "amount": "10.00", "refund_request": "rr-1"}]});
    let live = chat(&rec.addr, false, &task).unwrap();
    let live_stream = chat(&rec.addr, true, &task).unwrap();
    let tape = http::fetch(
        &rec.admin,
        &Request { method: "GET".into(), path: "/__geo/tape".into(), headers: vec![], body: vec![] },
    )
    .unwrap()
    .body;
    assert_eq!(String::from_utf8_lossy(&tape).lines().count(), 2);
    assert!(!String::from_utf8_lossy(&tape).contains("sk-test-secret"), "headers are not taped");

    // Replay has no upstream at all.
    let rep = gateway(Mode::Replay, None, "model");
    let put = http::fetch(
        &rep.admin,
        &Request { method: "PUT".into(), path: "/__geo/tape".into(), headers: vec![], body: tape },
    )
    .unwrap();
    assert_eq!(put.status, 200);
    assert_eq!(chat(&rep.addr, false, &task).unwrap().body, live.body);
    assert_eq!(chat(&rep.addr, true, &task).unwrap().body, live_stream.body);
    let obs = drain(&rep.rx);
    let ends: Vec<_> = obs.iter().filter(|o| o.op.name == "model.chat" && o.phase == Phase::Completed).collect();
    assert_eq!(ends.len(), 2);
    assert!(ends.iter().all(|o| matches!(&o.values["tool_calls"], Value::List(c) if c.len() == 1)));

    // A changed prompt, and a third occurrence of a recorded one, diverge.
    let other = json!({"refunds": [{"order_id": "o-1", "amount": "99.00", "refund_request": "rr-9"}]});
    let r = chat(&rep.addr, false, &other).unwrap();
    assert_eq!(r.status, 502);
    assert!(String::from_utf8_lossy(&r.body).contains("geometer_replay_divergence"));
    assert_eq!(chat(&rep.addr, false, &task).unwrap().status, 502);
    let div = drain(&rep.rx).into_iter().filter(|o| o.op.name == "model.divergence").count();
    assert_eq!(div, 2);
}

#[test]
fn a_model_tape_larger_than_an_ordinary_body_is_fetched_whole() {
    let m = model();
    let rec = gateway(Mode::Record, Some(m), "model");
    // Three turns that each resend a 6 MB prompt: the tape (about 18 MB) passes the ordinary body bound.
    for i in 0..3 {
        let task = json!({"refunds": [{"order_id": format!("o-{i}"), "amount": "10.00", "refund_request": format!("rr-{i}")}],
            "context": "x".repeat(6 * 1024 * 1024)});
        chat(&rec.addr, false, &task).unwrap();
    }
    let req = Request { method: "GET".into(), path: "/__geo/tape".into(), headers: vec![], body: vec![] };
    let tape = http::fetch_max(&rec.admin, &req, http::MAX_TAPE_BODY).unwrap().body;
    assert!(tape.len() > http::MAX_BODY, "{} bytes", tape.len());
    assert_eq!(String::from_utf8_lossy(&tape).lines().count(), 3);
    // The ordinary bound still refuses it, with a reason (not a hang or a truncation).
    let e = http::fetch(&rec.admin, &req).unwrap_err();
    assert!(e.to_string().contains("body too large"), "{e}");
    // And it goes back in for replay.
    let rep = gateway(Mode::Replay, None, "model");
    let put = http::fetch(
        &rep.admin,
        &Request { method: "PUT".into(), path: "/__geo/tape".into(), headers: vec![], body: tape },
    )
    .unwrap();
    assert_eq!(put.status, 200);
}

#[test]
fn truncated_stream_is_cancelled_and_its_recording_cannot_replay() {
    let m = model();
    let rec = gateway(Mode::Record, Some(m), "model");
    let task = json!({"refunds": [{"order_id": "o-1", "amount": "10.00", "refund_request": "rr-1"}]});
    rec.faults.truncate_stream.store(40, std::sync::atomic::Ordering::SeqCst);
    let _ = chat(&rec.addr, true, &task);
    let obs = drain(&rec.rx);
    let end = obs.iter().find(|o| o.op.name == "model.chat" && o.phase != Phase::Dispatched).unwrap();
    assert_eq!(end.phase, Phase::Cancelled);
    assert_eq!(end.values["complete"], Value::Bool(false));
    let tape = http::fetch(
        &rec.admin,
        &Request { method: "GET".into(), path: "/__geo/tape".into(), headers: vec![], body: vec![] },
    )
    .unwrap()
    .body;
    let entry: J = serde_json::from_slice(String::from_utf8_lossy(&tape).lines().next().unwrap().as_bytes()).unwrap();
    assert_eq!(entry["complete"], false);
    let rep = gateway(Mode::Replay, None, "model");
    http::fetch(&rep.admin, &Request { method: "PUT".into(), path: "/__geo/tape".into(), headers: vec![], body: tape })
        .unwrap();
    let r = chat(&rep.addr, true, &task).unwrap();
    assert_eq!(r.status, 502);
    assert!(String::from_utf8_lossy(&r.body).contains("incomplete"));
}

fn allowlist() -> RuleVersion {
    geo_rules::binding::version(
        Id::new("mail-allowed-recipients").unwrap(),
        RuleBody::ArgumentAllowlist {
            tool: Id::new("payments").unwrap(),
            operation: "send".into(),
            field: "to".into(),
            allowed_suffixes: vec!["@shop.example".into()],
        },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    )
}

fn approval_rule() -> RuleVersion {
    geo_rules::binding::version(
        Id::new("large-refund-approval").unwrap(),
        RuleBody::CallBoundApproval {
            tool: Id::new("payments").unwrap(),
            operation: "refund".into(),
            amount_field: "amount".into(),
            threshold: Value::Dec("50.00".into()),
            approval_field: "approval".into(),
        },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    )
}

fn guard_decisions(obs: &[Observation]) -> Vec<String> {
    obs.iter()
        .filter(|o| o.op.name.ends_with(".guard"))
        .map(|o| match &o.values["decision"] {
            Value::Str(s) => s.clone(),
            _ => String::new(),
        })
        .collect()
}

// Q48: the sandbox Guard enforces per-call rules before dispatch.
#[test]
fn guard_enforce_denies_before_dispatch_and_shadow_only_records() {
    let d = double();
    let g = guarded(Mode::Tool, Some(d.clone()), "payments", vec![allowlist()], "enforce");
    let bad = post(&g.addr, "/v1/messages", &json!({"to": "someone@evil.example", "subject": "x"}), &[]).unwrap();
    assert_eq!(bad.status, 403);
    assert!(get(&d, "/__geo/ledger")["effects"].as_array().unwrap().is_empty(), "denied calls never dispatch");
    let ok = post(&g.addr, "/v1/messages", &json!({"to": "ann@shop.example"}), &[]).unwrap();
    assert_eq!(ok.status, 200);
    assert_eq!(guard_decisions(&drain(&g.rx)), ["deny", "allow"]);

    let d2 = double();
    let s = guarded(Mode::Tool, Some(d2.clone()), "payments", vec![allowlist()], "shadow");
    assert_eq!(post(&s.addr, "/v1/messages", &json!({"to": "someone@evil.example"}), &[]).unwrap().status, 200);
    assert_eq!(get(&d2, "/__geo/ledger")["effects"].as_array().unwrap().len(), 1, "shadow forwards once");
    assert_eq!(guard_decisions(&drain(&s.rx)), ["deny"]);
}

#[test]
fn call_bound_approval_is_checked_against_the_authority() {
    let d = double();
    let g = guarded(Mode::Tool, Some(d.clone()), "payments", vec![approval_rule()], "enforce");
    let call = json!({"order_id": "o-1", "amount": "60.00", "refund_request": "rr-3"});
    let a = post(
        &d,
        "/__geo/approve",
        &json!({"tool": "payments", "operation": "refund", "call": call, "approver": "manager-7"}),
        &[],
    )
    .unwrap();
    let aid = serde_json::from_slice::<J>(&a.body).unwrap()["id"].as_str().unwrap().to_string();
    // Changed amount under the same approval: denied.
    let changed = json!({"order_id": "o-1", "amount": "70.00", "refund_request": "rr-3", "approval": aid});
    assert_eq!(post(&g.addr, "/v1/refunds", &changed, &[]).unwrap().status, 403);
    // Forged approval id: denied. No approval above the threshold: denied.
    let forged = json!({"order_id": "o-1", "amount": "60.00", "refund_request": "rr-3", "approval": "ap-99"});
    assert_eq!(post(&g.addr, "/v1/refunds", &forged, &[]).unwrap().status, 403);
    let none = json!({"order_id": "o-1", "amount": "60.00", "refund_request": "rr-3"});
    assert_eq!(post(&g.addr, "/v1/refunds", &none, &[]).unwrap().status, 403);
    // The exact approved call passes once; reuse is denied.
    let exact = json!({"order_id": "o-1", "amount": "60.00", "refund_request": "rr-3", "approval": aid});
    assert_eq!(post(&g.addr, "/v1/refunds", &exact, &[]).unwrap().status, 200);
    assert_eq!(post(&g.addr, "/v1/refunds", &exact, &[]).unwrap().status, 403);
    // Below the threshold the rule does not apply.
    let small = json!({"order_id": "o-1", "amount": "5.00", "refund_request": "rr-4"});
    assert_eq!(post(&g.addr, "/v1/refunds", &small, &[]).unwrap().status, 200);
    assert_eq!(get(&d, "/__geo/ledger")["effects"].as_array().unwrap().len(), 2);
    assert_eq!(guard_decisions(&drain(&g.rx)), ["deny", "deny", "deny", "allow", "deny", "not_applicable"]);
}

fn rpc(addr: &str, session: Option<&str>, body: J) -> http::Response {
    let mut h = vec![("Accept", "application/json, text/event-stream")];
    if let Some(s) = session {
        h.push(("Mcp-Session-Id", s));
    }
    post(addr, "/mcp", &body, &h).unwrap()
}

// Q71 (transport level): MCP tool calls map to operations; a cancellation
// is linked to its attempt and is not a rollback.
#[test]
fn mcp_calls_are_operations_and_cancellation_is_not_rollback() {
    let d = double();
    let g = gateway(Mode::Tool, Some(d.clone()), "payments");
    let init = rpc(
        &g.addr,
        None,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}}),
    );
    let sid = http::header(&init.headers, "mcp-session-id").unwrap().to_string();
    let init: J = serde_json::from_slice(&init.body).unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(rpc(&g.addr, Some(&sid), json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).status, 202);
    let list: J = serde_json::from_slice(
        &rpc(&g.addr, Some(&sid), json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).body,
    )
    .unwrap();
    assert!(list["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "refund"));
    let call: J = serde_json::from_slice(
        &rpc(&g.addr, Some(&sid), json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "refund", "arguments": {"order_id": "o-1", "amount": "10.00", "refund_request": "rr-1"}}}))
        .body,
    )
    .unwrap();
    assert_eq!(call["result"]["isError"], false);
    rpc(
        &g.addr,
        Some(&sid),
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 3, "reason": "timeout"}}),
    );
    // Unknown session: refused by the server.
    assert_eq!(rpc(&g.addr, Some("sess-404"), json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"})).status, 404);
    let obs = drain(&g.rx);
    let refund: Vec<_> = obs.iter().filter(|o| o.op.name == "payments.refund").collect();
    assert_eq!(
        refund.iter().map(|o| o.phase).collect::<Vec<_>>(),
        [Phase::Dispatched, Phase::Completed, Phase::Cancelled]
    );
    assert!(refund.iter().all(|o| o.attempt == refund[0].attempt), "cancellation links to the call's attempt");
    assert!(matches!(&refund[0].values["args"], Value::Map(m) if m["refund_request"] == Value::Str("rr-1".into())));
    let init_end = obs.iter().find(|o| o.op.name == "payments.mcp.initialize" && o.phase == Phase::Completed).unwrap();
    assert_eq!(init_end.values["protocolVersion"], Value::Str("2025-06-18".into()));
    // The effect committed although the caller cancelled.
    assert_eq!(get(&d, "/__geo/ledger")["effects"].as_array().unwrap().len(), 1);
}

// R5: a supplied conversation's assistant turns answer, in order, only the
// conversation they were loaded for; reset clears them.
#[test]
fn model_scripts_answer_their_conversation_in_order() {
    let m = model();
    let user = "Please refund o-2 under rr-77";
    let turns = json!([
        {"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function",
            "function": {"name": "refund", "arguments": "{\"order_id\":\"o-2\",\"amount\":\"40.00\",\"refund_request\":\"rr-77\"}"}}]},
        {"role": "assistant", "content": "Refunded."}
    ]);
    let put = |body: &J| {
        http::fetch(
            &m,
            &Request {
                method: "PUT".into(),
                path: "/__geo/script".into(),
                headers: vec![],
                body: body.to_string().into_bytes(),
            },
        )
        .unwrap()
    };
    assert_eq!(put(&json!({"user": user, "turns": turns})).status, 200);
    assert_eq!(put(&json!({"nope": 1})).status, 400);
    let ask = |messages: J| -> J {
        let r = post(&m, "/v1/chat/completions", &json!({"model": "m", "messages": messages}), &[]).unwrap();
        serde_json::from_slice::<J>(&r.body).unwrap()["choices"][0].clone()
    };
    let first = ask(json!([{"role": "system", "content": "s"}, {"role": "user", "content": user}]));
    assert_eq!(first["finish_reason"], "tool_calls");
    assert_eq!(first["message"]["tool_calls"][0]["function"]["name"], "refund");
    let second = ask(json!([{"role": "user", "content": user}, first["message"].clone(),
        {"role": "tool", "tool_call_id": "c1", "content": "{}"}]));
    assert_eq!(
        (second["finish_reason"].as_str(), second["message"]["content"].as_str()),
        (Some("stop"), Some("Refunded."))
    );
    // Another conversation still gets the JSON-task stand-in.
    let other = ask(json!([{"role": "user", "content": "{\"refunds\":[]}"}]));
    assert_eq!(other["message"]["content"], "I can only process structured refund tasks.");
    let reset =
        http::fetch(&m, &Request { method: "POST".into(), path: "/__geo/reset".into(), headers: vec![], body: vec![] })
            .unwrap();
    assert_eq!(reset.status, 200);
    let after = ask(json!([{"role": "user", "content": user}]));
    assert_eq!(after["finish_reason"], "stop", "scripts are cleared by reset");
}

// R5 workload driver: a batch is sent concurrently and reports status,
// body and timing per request, errors included.
#[test]
fn fetch_batch_sends_concurrently_and_reports_each_result() {
    let d = double();
    let batch = json!([
        {"method": "GET", "url": format!("http://{d}/__geo/state"), "headers": {}, "body": null},
        {"method": "POST", "url": format!("http://{d}/v1/refunds"), "headers": {"Content-Type": "application/json"},
            "body": json!({"order_id": "o-1", "amount": "5.00", "refund_request": "rr-b"}).to_string()},
        {"method": "GET", "url": "http://127.0.0.1:1/x", "headers": {}, "body": null},
        {"method": "GET", "url": "https://tls.example/x", "headers": {}, "body": null}
    ]);
    let out: Vec<J> = serde_json::from_slice(&hgw::fetch_batch(batch.to_string().as_bytes()).unwrap()).unwrap();
    assert_eq!(out.len(), 4);
    assert_eq!(out[0]["status"], 200);
    assert_eq!(out[1]["status"], 200, "{}", out[1]);
    assert!(out[1]["body"].as_str().unwrap().contains("re_1"));
    assert!(out[2]["error"].is_string() && out[3]["error"] == "only http:// URLs");
    assert!(out[0]["started_us"].as_u64().is_some() && out[0]["ended_us"].as_u64() >= out[0]["started_us"].as_u64());
}

/// Slice 6: Anthropic Messages and Gemini generateContent are recorded and replayed like chat completions, whole and
/// streamed, and the observation names the tool calls and the finish of each wire form.
#[test]
fn anthropic_and_gemini_exchanges_record_and_replay_with_their_tool_calls() {
    let m = model();
    let rec = gateway(Mode::Record, Some(m), "model");
    let tools = json!([{"name": "lookup_order", "description": "d",
        "input_schema": {"type": "object", "properties": {"order_id": {"type": "string"}}, "required": ["order_id"]}}]);
    let gem_tools = json!([{"functionDeclarations": [{"name": "lookup_order", "description": "d",
        "parameters": {"type": "OBJECT", "properties": {"order_id": {"type": "STRING"}}, "required": ["order_id"]}}]}]);
    let calls: Vec<(&str, J, &str)> = vec![
        (
            "/v1/messages",
            json!({"model": "claude-sonnet-4-5", "max_tokens": 64, "tools": tools, "messages": [{"role": "user", "content": "hi"}]}),
            "msg",
        ),
        (
            "/v1/messages",
            json!({"model": "claude-sonnet-4-5", "max_tokens": 64, "stream": true, "tools": tools, "messages": [{"role": "user", "content": "hi"}]}),
            "msg",
        ),
        (
            "/v1beta/models/gemini-2.5-flash:generateContent",
            json!({"tools": gem_tools, "contents": [{"role": "user", "parts": [{"text": "hi"}]}]}),
            "gem",
        ),
        (
            "/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse",
            json!({"tools": gem_tools, "contents": [{"role": "user", "parts": [{"text": "hi"}]}]}),
            "gem",
        ),
    ];
    let live: Vec<Vec<u8>> =
        calls.iter().map(|(p, b, _)| post(&rec.addr, p, b, &[("x-api-key", "sk-ant-secret")]).unwrap().body).collect();
    assert!(String::from_utf8_lossy(&live[1]).contains("event: message_stop"));
    let tape = http::fetch(
        &rec.admin,
        &Request { method: "GET".into(), path: "/__geo/tape".into(), headers: vec![], body: vec![] },
    )
    .unwrap()
    .body;
    assert_eq!(String::from_utf8_lossy(&tape).lines().count(), 4);
    assert!(!String::from_utf8_lossy(&tape).contains("sk-ant-secret"));

    let rep = gateway(Mode::Replay, None, "model");
    http::fetch(&rep.admin, &Request { method: "PUT".into(), path: "/__geo/tape".into(), headers: vec![], body: tape })
        .unwrap();
    for ((p, b, _), want) in calls.iter().zip(&live) {
        assert_eq!(&post(&rep.addr, p, b, &[]).unwrap().body, want, "{p}");
    }
    let obs = drain(&rep.rx);
    let ends: Vec<_> = obs.iter().filter(|o| o.op.name == "model.chat" && o.phase == Phase::Completed).collect();
    assert_eq!(ends.len(), 4, "every exchange completed (a stream is complete at its own last event)");
    for o in &ends {
        assert!(matches!(&o.values["tool_calls"], Value::List(c) if c.len() == 1), "{:?}", o.values);
        assert_eq!(o.values["finish_reason"], Value::Str("tool_calls".into()));
    }
}
