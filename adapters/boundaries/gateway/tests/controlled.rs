//! Controlled mode, in process (R6/R7 live): tool calls are held before
//! dispatch and offered as decisions; a permit dispatches exactly once, is
//! acknowledged, and settles with the accesses the gateway observed; the
//! lost-reply fault is an alternative; stale, duplicate and unoffered
//! permits never dispatch; a reset releases held calls without dispatch.

use geo_contracts::*;
use geo_gateway::control::{Controller, Faults, LOST_REPLY, channel};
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

struct Gw {
    addr: String,
    ctl: Arc<Controller>,
    out: Receiver<(u64, Command)>,
    trial: Arc<Mutex<(Id, u64)>>,
    obs: Receiver<Observation>,
}

fn route(m: &str, p: &str, op: &str) -> Route {
    Route { method: m.into(), path: p.into(), operation: op.into() }
}

fn controlled(upstream: &str) -> Gw {
    let (addr, admin) = (port(), port());
    let faults = Arc::new(Faults::default());
    let (emitter, obs) = channel(1024, faults.clone());
    let trial = Arc::new(Mutex::new((Id::new("gen-1").unwrap(), 1)));
    let cfg = hgw::Config {
        listen: addr.clone(),
        admin,
        upstream: Some(upstream.into()),
        service: "payments".into(),
        mode: Mode::Tool,
        routes: vec![
            route("POST", "/v1/refunds", "refund"),
            route("GET", "/v1/refunds", "list_refunds"),
            route("POST", "/mcp", "mcp"),
            route("MCP", "refund", "refund"),
            route("FOOTPRINT", "refund", "write:order_id"),
            route("FOOTPRINT", "list_refunds", "read:order_id"),
        ],
        guard: vec![],
        guard_mode: "shadow".into(),
    };
    let (ctl, out) = Controller::new("payments", trial.clone());
    let g = Gateway::controlled(cfg, Arc::new(emitter), trial.clone(), faults, ctl.clone());
    std::thread::spawn(move || g.run());
    wait(&addr);
    Gw { addr, ctl, out, trial, obs }
}

fn ctx(g: u64) -> ExecutionContext {
    ExecutionContext::TestTrial { campaign: None, trial: Id::new(format!("gen-{g}")).unwrap(), generation: Some(g) }
}

fn apply(gw: &Gw, cmd: &str, decision: &Id, choice: &Id) -> bool {
    let g = gw.trial.lock().unwrap().1;
    gw.ctl.command(&Envelope {
        protocol: PROTOCOL.into(),
        session: Id::new("s").unwrap(),
        context: ctx(g),
        seq: 0,
        command: Id::new(cmd).unwrap(),
        body: Command::Apply { decision: decision.clone(), choice: choice.clone() },
    })
}

/// Map the local peer to an actor; the gateway acknowledges it `accepted`.
fn map_actor(gw: &Gw, actor: &str) {
    assert!(apply(gw, "h0", &Id::new("geo-actor").unwrap(), &Id::new(format!("{actor}@127.0.0.1")).unwrap()));
    assert!(matches!(next(gw), Command::Ack { of, status: CommandStatus::Accepted, .. } if of.as_str() == "h0"));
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

fn quiet(gw: &Gw) {
    assert!(gw.out.recv_timeout(Duration::from_millis(300)).is_err(), "no further control message");
}

fn refund_body() -> J {
    json!({"order_id": "o-1", "amount": "10.00", "refund_request": "rr-1"})
}

fn post_async(addr: &str, path: &str, body: J) -> std::thread::JoinHandle<std::io::Result<http::Response>> {
    let addr = addr.to_string();
    let path = path.to_string();
    std::thread::spawn(move || {
        http::fetch(
            &addr,
            &Request {
                method: "POST".into(),
                path,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: body.to_string().into_bytes(),
            },
        )
    })
}

fn ledger(d: &str) -> usize {
    let r =
        http::fetch(d, &Request { method: "GET".into(), path: "/__geo/ledger".into(), headers: vec![], body: vec![] })
            .unwrap();
    serde_json::from_slice::<J>(&r.body).unwrap()["effects"].as_array().unwrap().len()
}

#[test]
fn a_held_call_dispatches_once_on_its_permit_and_settles_with_observed_accesses() {
    let d = double();
    let gw = controlled(&d);
    map_actor(&gw, "refund-task");
    let client = post_async(&gw.addr, "/v1/refunds", refund_body());
    let o = offer(&gw);
    assert_eq!(o.context, ctx(1));
    let ids: Vec<&str> = o.eligible.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["refund-task/payments.refund:1", "refund-task/payments.refund:1+lost-reply"]);
    let a = &o.eligible[0];
    assert_eq!(a.actor.as_ref().unwrap().as_str(), "refund-task");
    assert_eq!(a.enabled_by, Some(vec![]));
    assert!(a.kind.is_none());
    assert_eq!(
        a.footprints,
        vec![Footprint {
            ns: "tool:payments".into(),
            access: Access::Write,
            scope: FootprintScope::Exact { keys: vec![vec![Value::str("o-1")]] },
        }]
    );
    let fault = &o.eligible[1];
    assert_eq!(fault.kind, Some(AlternativeKind::Fault { class: FaultClass::TimeoutAfterEffect, of: a.id.clone() }));
    assert_eq!(fault.footprints, a.footprints);
    // Held: nothing reached the provider and nothing was reported dispatched.
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(ledger(&d), 0);
    assert!(gw.obs.try_iter().all(|x| x.op.name != "payments.refund"));
    assert!(apply(&gw, "p1", &o.id, &a.id));
    assert!(matches!(next(&gw), Command::Ack { of, status: CommandStatus::Applied, .. } if of.as_str() == "p1"));
    let r = client.join().unwrap().unwrap();
    assert_eq!(r.status, 200);
    match next(&gw) {
        Command::Settle { decision, choice, phase, accesses, .. } => {
            assert_eq!((decision, choice, phase), (o.id.clone(), a.id.clone(), Phase::Completed));
            assert_eq!(accesses, Some(a.footprints.clone()));
        }
        other => panic!("expected a settlement, got {other:?}"),
    }
    assert_eq!(ledger(&d), 1);
    quiet(&gw);
    let phases: Vec<Phase> = gw.obs.try_iter().filter(|x| x.op.name == "payments.refund").map(|x| x.phase).collect();
    assert_eq!(phases, [Phase::Dispatched, Phase::Completed]);
}

#[test]
fn the_lost_reply_alternative_commits_at_the_provider_and_the_caller_sees_no_reply() {
    let d = double();
    let gw = controlled(&d);
    map_actor(&gw, "agent");
    let client = post_async(&gw.addr, "/v1/refunds", refund_body());
    let o = offer(&gw);
    let fault = o.eligible.iter().find(|a| a.id.as_str().ends_with(LOST_REPLY)).unwrap().clone();
    assert!(apply(&gw, "p1", &o.id, &fault.id));
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::Applied, .. }));
    assert!(client.join().unwrap().is_err(), "the caller never sees the reply");
    match next(&gw) {
        Command::Settle { choice, phase, accesses, detail, .. } => {
            assert_eq!((choice, phase), (fault.id.clone(), Phase::Completed));
            assert_eq!(accesses, Some(fault.footprints.clone()), "the effect happened");
            assert!(detail.unwrap().contains("dropped"));
        }
        other => panic!("expected a settlement, got {other:?}"),
    }
    assert_eq!(ledger(&d), 1);
    std::thread::sleep(Duration::from_millis(100));
    let phases: Vec<Phase> = gw.obs.try_iter().filter(|x| x.op.name == "payments.refund").map(|x| x.phase).collect();
    assert_eq!(phases, [Phase::Dispatched, Phase::UnknownOutcome]);
    // A blind retry is a new call: the second occurrence of the same lineage.
    let retry = post_async(&gw.addr, "/v1/refunds", refund_body());
    let o2 = offer(&gw);
    assert_eq!(o2.eligible[0].id.as_str(), "agent/payments.refund:2");
    assert!(apply(&gw, "p2", &o2.id, &o2.eligible[0].id));
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::Applied, .. }));
    assert_eq!(retry.join().unwrap().unwrap().status, 200);
    assert!(matches!(next(&gw), Command::Settle { .. }));
    assert_eq!(ledger(&d), 2);
}

#[test]
fn duplicate_stale_unoffered_and_second_permits_never_dispatch() {
    let d = double();
    let gw = controlled(&d);
    let client = post_async(&gw.addr, "/v1/refunds", refund_body());
    let o = offer(&gw);
    let a = o.eligible[0].clone();
    // Unmapped peer: an actor of its own with unknown causality.
    assert_eq!(a.actor.as_ref().unwrap().as_str(), "peer-127.0.0.1");
    assert_eq!(a.enabled_by, None);
    // Unoffered decision and an ineligible choice.
    assert!(apply(&gw, "x0", &Id::new("never-offered").unwrap(), &a.id));
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::RejectedInvalid, .. }));
    assert!(apply(&gw, "x1", &o.id, &Id::new("not-eligible").unwrap()));
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::RejectedInvalid, .. }));
    // A permit carrying another generation's context.
    let stale = gw.ctl.command(&Envelope {
        protocol: PROTOCOL.into(),
        session: Id::new("s").unwrap(),
        context: ctx(0),
        seq: 0,
        command: Id::new("x2").unwrap(),
        body: Command::Apply { decision: o.id.clone(), choice: a.id.clone() },
    });
    assert!(stale);
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::RejectedStale, .. }));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(ledger(&d), 0);
    // The permit, its byte-identical retransmission and a second permit.
    assert!(apply(&gw, "x3", &o.id, &a.id));
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::Applied, .. }));
    assert!(apply(&gw, "x3", &o.id, &a.id));
    let fault = Id::new(format!("{}{LOST_REPLY}", a.id)).unwrap();
    assert!(apply(&gw, "x4", &o.id, &fault));
    assert_eq!(client.join().unwrap().unwrap().status, 200);
    let mut acks = vec![];
    let mut settles = 0;
    while let Ok((_, c)) = gw.out.recv_timeout(Duration::from_millis(400)) {
        match c {
            Command::Ack { status, .. } => acks.push(status),
            Command::Settle { .. } => settles += 1,
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(acks, [CommandStatus::Duplicate, CommandStatus::Duplicate]);
    assert_eq!(settles, 1);
    assert_eq!(ledger(&d), 1, "dispatched exactly once");
}

#[test]
fn a_reset_releases_held_calls_without_dispatch() {
    let d = double();
    let gw = controlled(&d);
    let client = post_async(&gw.addr, "/v1/refunds", refund_body());
    let o = offer(&gw);
    assert_eq!(gw.ctl.held(), 1);
    *gw.trial.lock().unwrap() = (Id::new("gen-2").unwrap(), 2);
    gw.ctl.reset(2);
    assert!(client.join().unwrap().is_err(), "the held caller sees its connection close");
    assert_eq!(gw.ctl.held(), 0);
    // The old decision cannot be applied in the new generation.
    assert!(apply(&gw, "y0", &o.id, &o.eligible[0].id));
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::RejectedInvalid, .. }));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(ledger(&d), 0);
}

#[test]
fn reads_offer_no_fault_and_mcp_session_messages_pass_through() {
    let d = double();
    let gw = controlled(&d);
    map_actor(&gw, "agent");
    // A lookup keyed by its query parameter.
    let addr = gw.addr.clone();
    let lookup = std::thread::spawn(move || {
        http::fetch(
            &addr,
            &Request { method: "GET".into(), path: "/v1/refunds?order_id=o-1".into(), headers: vec![], body: vec![] },
        )
    });
    let o = offer(&gw);
    assert_eq!(o.eligible.len(), 1, "a read has no lost-reply fault");
    let a = &o.eligible[0];
    assert_eq!(a.id.as_str(), "agent/payments.list_refunds:1");
    assert_eq!(a.footprints[0].access, Access::Read);
    assert_eq!(a.footprints[0].scope, FootprintScope::Exact { keys: vec![vec![Value::str("o-1")]] });
    assert!(apply(&gw, "p0", &o.id, &a.id));
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::Applied, .. }));
    lookup.join().unwrap().unwrap();
    assert!(matches!(next(&gw), Command::Settle { accesses: Some(_), .. }));
    // MCP initialize is session plumbing: answered without a decision.
    let init = post_async(
        &gw.addr,
        "/mcp",
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
    );
    let r = init.join().unwrap().unwrap();
    assert_eq!(r.status, 200);
    // So is the transport's GET on the MCP endpoint (an SSE stream the double refuses).
    let addr = gw.addr.clone();
    let sse = std::thread::spawn(move || {
        http::fetch(&addr, &Request { method: "GET".into(), path: "/mcp".into(), headers: vec![], body: vec![] })
    });
    assert_eq!(sse.join().unwrap().unwrap().status, 405);
    quiet(&gw);
    let sid = http::header(&r.headers, "mcp-session-id").unwrap().to_string();
    // tools/call is held like a REST call; its footprints come from the MCP arguments.
    let addr = gw.addr.clone();
    let call = std::thread::spawn(move || {
        http::fetch(
            &addr,
            &Request {
                method: "POST".into(),
                path: "/mcp".into(),
                headers: vec![("Content-Type".into(), "application/json".into()), ("Mcp-Session-Id".into(), sid)],
                body: json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                    "params": {"name": "refund", "arguments": refund_body()}})
                .to_string()
                .into_bytes(),
            },
        )
    });
    let o = offer(&gw);
    assert_eq!(o.eligible[0].id.as_str(), "agent/payments.refund:1");
    assert_eq!(o.eligible[0].footprints[0].scope, FootprintScope::Exact { keys: vec![vec![Value::str("o-1")]] });
    assert!(apply(&gw, "p1", &o.id, &o.eligible[0].id));
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::Applied, .. }));
    assert_eq!(call.join().unwrap().unwrap().status, 200);
    assert!(matches!(next(&gw), Command::Settle { .. }));
    assert_eq!(ledger(&d), 1);
}

#[test]
fn two_callers_are_offered_together_in_interleaving_order() {
    let d = double();
    let gw = controlled(&d);
    map_actor(&gw, "agent");
    let c1 = post_async(&gw.addr, "/v1/refunds", refund_body());
    let o1 = offer(&gw);
    let c2 =
        post_async(&gw.addr, "/v1/refunds", json!({"order_id": "o-1", "amount": "5.00", "refund_request": "rr-2"}));
    let o2 = offer(&gw);
    assert_eq!(o2.eligible.len(), 4, "both calls and both faults");
    assert!(o2.eligible[..2].iter().all(|a| a.kind.is_none()), "ordinary alternatives first");
    // A permit under the earlier decision is still valid while the call is held.
    assert!(apply(&gw, "p1", &o1.id, &o1.eligible[0].id));
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::Applied, .. }));
    let mut rest = None;
    for _ in 0..2 {
        match next(&gw) {
            Command::Offer { decision } => rest = Some(decision),
            Command::Settle { .. } => {}
            other => panic!("unexpected {other:?}"),
        }
    }
    let rest = rest.expect("the remaining call is re-offered");
    assert_eq!(rest.eligible.len(), 2);
    assert!(apply(&gw, "p2", &rest.id, &rest.eligible[0].id));
    c1.join().unwrap().unwrap();
    c2.join().unwrap().unwrap();
    assert_eq!(ledger(&d), 2);
}
