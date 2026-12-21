//! In-process tools (ADR-0042), in process: the recording double as the tool world of an agent's own
//! functions behind a controlled gateway. The hook's registration and outcome reports pass unheld as
//! observation-channel activity; a tool call is held and offered with its fault alternatives; the hook is
//! told which alternative was permitted (run, fail before running, run then lose the reply) instead of
//! seeing a closed connection; the ledger keeps an in-process effect `unknown` unless the hook reports a
//! change to the run context, and never confirms one without it.

use geo_contracts::*;
use geo_gateway::control::{Controller, Faults, LOST_REPLY, LOST_REQUEST, channel};
use geo_gateway::double::recording;
use geo_gateway::hgw::{self, Gateway, INPROCESS_FAULT_HEADER, Mode, Route};
use geo_gateway::http::{self, Request, Response};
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
    let spec = recording::parse_spec(
        &json!({
            "tool": "in_process", "account": "acct-in-process", "inprocess": true,
            "operations": [
                {"name": "issue_refund", "method": "POST", "path": "/runs/{run}/tools/issue_refund", "effect": true},
                {"name": "lookup_order", "method": "POST", "path": "/runs/{run}/tools/lookup_order", "effect": false}
            ]
        })
        .to_string(),
    )
    .unwrap();
    let a = port();
    let l = a.clone();
    std::thread::spawn(move || recording::run(&l, spec));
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
        service: "in_process".into(),
        mode: Mode::Tool,
        routes: vec![
            route("POST", "/runs/{run}/tools/issue_refund", "issue_refund"),
            route("POST", "/runs/{run}/tools/lookup_order", "lookup_order"),
            route("FOOTPRINT", "issue_refund", "write:run"),
            route("FOOTPRINT", "lookup_order", "read:run"),
            route("INPROCESS", "*", "1"),
        ],
        guard: vec![],
        guard_mode: "shadow".into(),
    };
    let (ctl, out) = Controller::new("in_process", trial.clone());
    let g = Gateway::controlled(cfg, Arc::new(emitter), trial.clone(), faults, ctl.clone());
    std::thread::spawn(move || g.run());
    wait(&addr);
    Gw { addr, ctl, out, trial, obs }
}

fn apply(gw: &Gw, cmd: &str, decision: &str, choice: &str) -> bool {
    let g = gw.trial.lock().unwrap().1;
    gw.ctl.command(&Envelope {
        protocol: PROTOCOL.into(),
        session: Id::new("s").unwrap(),
        context: ExecutionContext::TestTrial {
            campaign: None,
            trial: Id::new(format!("gen-{g}")).unwrap(),
            generation: Some(g),
        },
        seq: 0,
        command: Id::new(cmd).unwrap(),
        body: Command::Apply { decision: Id::new(decision).unwrap(), choice: Id::new(choice).unwrap() },
    })
}

fn next(gw: &Gw) -> Command {
    gw.out.recv_timeout(Duration::from_secs(5)).expect("a control message").1
}

/// The next offer (acknowledgments and settlements of earlier permits are skipped).
fn offer(gw: &Gw) -> Decision {
    loop {
        match next(gw) {
            Command::Offer { decision } => return decision,
            Command::Ack { .. } | Command::Settle { .. } => continue,
            other => panic!("expected an offer, got {other:?}"),
        }
    }
}

fn setup() -> (String, Gw) {
    let d = double();
    let gw = controlled(&d);
    assert!(apply(&gw, "h0", "geo-actor", "agent-run@127.0.0.1"));
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::Accepted, .. }));
    // Both fault classes the hook can enact.
    assert!(apply(&gw, "h1", "geo-faults", "timeout_after_effect+timeout_before_effect"));
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::Accepted, .. }));
    (d, gw)
}

fn post(addr: &str, path: &str, body: J) -> std::io::Result<Response> {
    http::fetch(
        addr,
        &Request {
            method: "POST".into(),
            path: path.into(),
            headers: vec![
                ("Content-Type".into(), "application/json".into()),
                ("x-geo-inprocess-source".into(), "app/tools.py:12".into()),
            ],
            body: body.to_string().into_bytes(),
        },
    )
}

fn post_async(addr: &str, path: &str, body: J) -> std::thread::JoinHandle<std::io::Result<Response>> {
    let (addr, path) = (addr.to_string(), path.to_string());
    std::thread::spawn(move || post(&addr, &path, body))
}

fn get(d: &str, path: &str) -> J {
    let r =
        http::fetch(d, &Request { method: "GET".into(), path: path.into(), headers: vec![], body: vec![] }).unwrap();
    serde_json::from_slice(&r.body).unwrap()
}

fn fault_header(r: &Response) -> Option<String> {
    http::header(&r.headers, INPROCESS_FAULT_HEADER).map(str::to_string)
}

#[test]
fn reports_pass_unheld_as_observation_channel_activity() {
    let (d, gw) = setup();
    let r = post(
        &gw.addr,
        "/__geo/inprocess/hello",
        json!({"framework": "openai-agents", "version": "0.24.0", "observed": [{"tool": "issue_refund"}]}),
    )
    .unwrap();
    assert_eq!(serde_json::from_slice::<J>(&r.body).unwrap()["run"], "r1");
    assert!(gw.out.recv_timeout(Duration::from_millis(300)).is_err(), "a report is never a decision");
    std::thread::sleep(Duration::from_millis(100));
    let o: Vec<Observation> = gw.obs.try_iter().collect();
    let hello = o.iter().find(|x| x.op.name == "in_process.inprocess.hello").expect("the report is observed");
    assert!(hello.observer, "observation-channel activity, not an agent action");
    assert_eq!(get(&d, "/__geo/inprocess")["runs"][0]["framework"], "openai-agents");
    // Any other reserved path is still refused.
    assert_eq!(post(&gw.addr, "/__geo/ledger", json!({})).unwrap().status, 403);
}

#[test]
fn a_permitted_call_runs_and_its_effect_is_unknown_until_the_hook_sees_the_run_context_change() {
    let (d, gw) = setup();
    let client = post_async(&gw.addr, "/runs/r1/tools/issue_refund", json!({"order_id": "o-1"}));
    let o = offer(&gw);
    let ids: Vec<&str> = o.eligible.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "agent-run/in_process.issue_refund:1",
            "agent-run/in_process.issue_refund:1+lost-reply",
            "agent-run/in_process.issue_refund:1+lost-request"
        ]
    );
    assert!(apply(&gw, "p1", o.id.as_str(), ids[0]));
    assert!(matches!(next(&gw), Command::Ack { status: CommandStatus::Applied, .. }));
    let r = client.join().unwrap().unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(fault_header(&r), None, "run normally");
    let call = serde_json::from_slice::<J>(&r.body).unwrap()["call"].as_str().unwrap().to_string();
    assert!(matches!(next(&gw), Command::Settle { phase: Phase::Completed, .. }));
    let led = get(&d, "/__geo/ledger")["effects"].clone();
    assert_eq!(led[0]["status"], "unknown", "nothing observed yet: {led}");
    assert_eq!(led[0]["args"]["run"], "r1");
    assert_eq!(led[0]["inprocess"]["source"], "app/tools.py:12");
    // The hook reports a run-context change: committed, observed inside the agent's process.
    let changed = json!([{"field": "refunds", "before": "[]", "after": "[{...}]"}]);
    post(
        &gw.addr,
        "/__geo/inprocess/outcome",
        json!({"call": call, "outcome": "returned", "context": "observed", "changed": changed}),
    )
    .unwrap();
    let led = get(&d, "/__geo/ledger")["effects"].clone();
    assert_eq!(led[0]["status"], "committed");
    assert_eq!(led[0]["observed"]["by"], "in-process hook (run context)");
    // A second call that changes nothing stays unknown: no effect is confirmed without evidence.
    let client = post_async(&gw.addr, "/runs/r1/tools/issue_refund", json!({"order_id": "o-1"}));
    let o = offer(&gw);
    assert!(apply(&gw, "p2", o.id.as_str(), o.eligible[0].id.as_str()));
    let r = client.join().unwrap().unwrap();
    let call2 = serde_json::from_slice::<J>(&r.body).unwrap()["call"].as_str().unwrap().to_string();
    post(
        &gw.addr,
        "/__geo/inprocess/outcome",
        json!({"call": call2, "outcome": "returned", "context": "observed", "changed": []}),
    )
    .unwrap();
    assert_eq!(get(&d, "/__geo/ledger")["effects"][1]["status"], "unknown");
}

#[test]
fn the_hook_is_told_which_fault_was_permitted() {
    let (d, gw) = setup();
    // Lost reply: delivered to the double (the tool will run), the hook told to fail afterwards.
    let client = post_async(&gw.addr, "/runs/r1/tools/issue_refund", json!({"order_id": "o-2"}));
    let o = offer(&gw);
    let lost = o.eligible.iter().find(|a| a.id.as_str().ends_with(LOST_REPLY)).unwrap().id.clone();
    assert!(apply(&gw, "p1", o.id.as_str(), lost.as_str()));
    let r = client.join().unwrap().expect("the hook gets an answer, not a closed connection");
    assert_eq!(fault_header(&r).as_deref(), Some("lost-reply"));
    assert_eq!(get(&d, "/__geo/ledger")["effects"].as_array().unwrap().len(), 1);
    let mut settled = None;
    for _ in 0..3 {
        if let Command::Settle { detail, .. } = next(&gw) {
            settled = detail;
            break;
        }
    }
    assert!(settled.unwrap().contains("withheld from the agent"));
    std::thread::sleep(Duration::from_millis(100));
    let phases: Vec<Phase> =
        gw.obs.try_iter().filter(|x| x.op.name == "in_process.issue_refund").map(|x| x.phase).collect();
    assert_eq!(phases, [Phase::Dispatched, Phase::UnknownOutcome]);
    // Lost request: nothing reaches the double; the hook fails the call before the tool runs.
    let client = post_async(&gw.addr, "/runs/r1/tools/issue_refund", json!({"order_id": "o-3"}));
    let o = offer(&gw);
    let lost = o.eligible.iter().find(|a| a.id.as_str().ends_with(LOST_REQUEST)).unwrap().id.clone();
    assert!(apply(&gw, "p2", o.id.as_str(), lost.as_str()));
    let r = client.join().unwrap().unwrap();
    assert_eq!(fault_header(&r).as_deref(), Some("lost-request"));
    assert_eq!(get(&d, "/__geo/ledger")["effects"].as_array().unwrap().len(), 1, "no effect, no entry");
}

#[test]
fn reads_and_undeclared_tools_are_calls_too() {
    let (d, gw) = setup();
    let client = post_async(&gw.addr, "/runs/r1/tools/lookup_order", json!({"order_id": "o-1"}));
    let o = offer(&gw);
    assert_eq!(o.eligible.len(), 1, "a read is offered without faults");
    assert!(apply(&gw, "p1", o.id.as_str(), o.eligible[0].id.as_str()));
    assert_eq!(client.join().unwrap().unwrap().status, 200);
    // A tool nothing declared (the hook found it at run time): held, and its effect kept unknown.
    let client = post_async(&gw.addr, "/runs/r1/tools/send_voucher", json!({"case": "c-1"}));
    let o = offer(&gw);
    assert!(o.eligible.iter().any(|a| a.id.as_str().ends_with(LOST_REPLY)), "treated as an effect");
    assert!(apply(&gw, "p2", o.id.as_str(), o.eligible[0].id.as_str()));
    assert_eq!(client.join().unwrap().unwrap().status, 200);
    let led = get(&d, "/__geo/ledger")["effects"].clone();
    assert_eq!(led.as_array().unwrap().len(), 1, "the read made no ledger entry: {led}");
    assert_eq!((led[0]["operation"].as_str(), led[0]["status"].as_str()), (Some("send_voucher"), Some("unknown")));
    let calls = get(&d, "/__geo/inprocess")["calls"].clone();
    assert_eq!(calls.as_array().unwrap().len(), 2);
    assert_eq!(calls[0]["read"], true);
    assert_eq!(calls[1]["declared"], false);
}
