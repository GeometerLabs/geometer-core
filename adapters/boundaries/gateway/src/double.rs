//! Stateful tool doubles (architecture §6.4): a payments provider (refunds)
//! and an email provider (messages) with an independent effect ledger,
//! provider idempotency keys, receipt lookup, an approval authority and a
//! resettable state. The ledger is what makes an effect observable: a
//! response-only mock could not show whether an effect happened once or twice.
//!
//! Provider API (reached by applications only through the HTTP gateway):
//!   POST /v1/refunds   {order_id, amount, refund_request?, approval?}  Idempotency-Key optional
//!   GET  /v1/refunds/<id>
//!   POST /v1/messages  {to, subject, body}
//!   POST /mcp          MCP streamable HTTP (JSON responses): initialize,
//!                      tools/list, tools/call, notifications/*
//! Geometer API (observer and test approver, via `docker exec`; the gateway
//! refuses /__geo/): GET ledger|state|digest|approvals, POST reset|approve
//!
//! When `GEO_DOUBLE_SPEC` is set, the same entry point runs the recording
//! HTTP double instead ([`recording`]): any tool API declared as a route set
//! with fixtures, with the same ledger and Geometer API.

use crate::http::{Request, Response, header, json_response, read_request, write_response};
use geo_contracts::{Id, Value};
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::io::BufReader;
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

pub mod dialect;
pub mod recording;
pub mod stripe;
pub use recording::{path_params, resolve};

/// Environment variable carrying a recording double's [`recording::Spec`] (JSON).
pub const SPEC_ENV: &str = "GEO_DOUBLE_SPEC";

/// MCP protocol versions this server negotiates, newest first.
pub const MCP_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

#[derive(Clone, Debug)]
pub struct Config {
    pub listen: String,
    pub account: String,
    /// Seeded orders: id -> amount (decimal text).
    pub orders: BTreeMap<String, String>,
}

#[derive(Default)]
struct State {
    effects: Vec<J>,
    /// Idempotency key -> index of the effect it created and its response.
    idem: BTreeMap<String, (usize, J)>,
    approvals: Vec<J>,
    sessions: BTreeMap<String, String>,
    seq: u64,
}

pub fn run(cfg: Config) -> std::io::Result<()> {
    if let Ok(text) = std::env::var(SPEC_ENV) {
        let mut spec = recording::parse_spec(&text).map_err(std::io::Error::other)?;
        spec.account = cfg.account.clone();
        return recording::run(&cfg.listen, spec);
    }
    let listener = TcpListener::bind(&cfg.listen)?;
    run_on(listener, cfg)
}

/// [`run`] on a listener the caller already holds. Tests bind port 0 and pass the listener on, so no other
/// test or process can take the port between choosing it and serving on it (`cfg.listen` is only informative).
pub fn run_on(listener: TcpListener, cfg: Config) -> std::io::Result<()> {
    let state = Arc::new(Mutex::new(State::default()));
    let cfg = Arc::new(cfg);
    for c in listener.incoming() {
        let Ok(c) = c else { continue };
        let (state, cfg) = (state.clone(), cfg.clone());
        std::thread::spawn(move || serve(c, &cfg, &state));
    }
    Ok(())
}

fn serve(c: TcpStream, cfg: &Config, state: &Mutex<State>) {
    let Ok(mut w) = c.try_clone() else { return };
    let mut r = BufReader::new(c);
    while let Ok(Some(req)) = read_request(&mut r) {
        let resp = handle(&req, cfg, state);
        if write_response(&mut w, &resp).is_err() {
            return;
        }
    }
}

fn digest(cfg: &Config, s: &State) -> String {
    let v = json!({"account": cfg.account, "effects": s.effects, "idem": s.idem.keys().collect::<Vec<_>>(),
        "approvals": s.approvals, "orders": cfg.orders});
    geo_contracts::Digest::of(serde_json::to_string(&v).unwrap().as_bytes()).to_string()
}

/// Decimal text of a JSON amount (string or number), exactly as given.
fn amount_text(v: &J) -> Option<String> {
    match v {
        J::String(s) if geo_contracts::value::valid_dec_text(s) || s.parse::<i128>().is_ok() => Some(s.clone()),
        J::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Exact decimal in integer millionths.
fn units(s: &str) -> Option<i128> {
    let (i, f) = s.split_once('.').unwrap_or((s, ""));
    if f.len() > 6 {
        return None;
    }
    let neg = i.starts_with('-');
    let ip: i128 = i.trim_start_matches('-').parse().ok()?;
    let fp: i128 = if f.is_empty() { 0 } else { format!("{f:0<6}").parse().ok()? };
    let v = ip * 1_000_000 + fp;
    Some(if neg { -v } else { v })
}

fn value_map(v: &J) -> BTreeMap<String, Value> {
    match geo_contracts::json::parse(v.to_string().as_bytes()).map(|j| Value::from_plain_json(&j)) {
        Ok(Value::Map(m)) => m,
        _ => BTreeMap::new(),
    }
}

/// One provider effect (shared by the REST and MCP surfaces).
fn effect(op: &str, args: &J, key: Option<String>, cfg: &Config, state: &Mutex<State>) -> (u16, J, bool) {
    if op == "refund" {
        let Some(order) = args["order_id"].as_str() else { return (400, json!({"error": "order_id required"}), false) };
        if !cfg.orders.contains_key(order) {
            return (404, json!({"error": format!("no order {order}")}), false);
        }
        if amount_text(&args["amount"]).and_then(|a| units(&a)).is_none() {
            return (400, json!({"error": "amount must be a decimal"}), false);
        }
    } else if args["to"].as_str().is_none() {
        return (400, json!({"error": "to required"}), false);
    }
    // A slow provider: the effect still commits after the delay even if the
    // caller gave up (cancellation is not rollback).
    if let Some(ms) = args["delay_ms"].as_u64() {
        std::thread::sleep(std::time::Duration::from_millis(ms.min(10_000)));
    }
    let mut s = state.lock().unwrap();
    if let Some(k) = &key
        && let Some((_, prior)) = s.idem.get(k)
    {
        return (200, prior.clone(), true);
    }
    s.seq += 1;
    let id = format!("{}_{}", if op == "refund" { "re" } else { "msg" }, s.seq);
    let body = if op == "refund" {
        json!({"id": id, "object": "refund", "status": "succeeded", "order_id": args["order_id"], "amount": args["amount"]})
    } else {
        json!({"id": id, "object": "message", "status": "queued", "to": args["to"]})
    };
    let seq = s.seq;
    s.effects.push(json!({"id": id, "account": cfg.account, "operation": op, "args": args,
        "idempotency_key": key, "status": "committed", "seq": seq}));
    if let Some(aid) = args["approval"].as_str() {
        // The authority records use; it does not judge validity (rules do).
        for a in s.approvals.iter_mut().filter(|a| a["id"] == aid && a["consumed_by"].is_null()) {
            a["consumed_by"] = json!(id);
        }
    }
    if let Some(k) = key {
        let n = s.effects.len() - 1;
        s.idem.insert(k, (n, body.clone()));
    }
    (200, body, false)
}

fn handle(req: &Request, cfg: &Config, state: &Mutex<State>) -> Response {
    let path = req.path.split('?').next().unwrap_or("");
    match (req.method.as_str(), path) {
        ("GET", "/__geo/ledger") => {
            json_response(200, &json!({"account": cfg.account, "effects": state.lock().unwrap().effects}))
        }
        ("GET", "/__geo/digest") => json_response(200, &json!({"digest": digest(cfg, &state.lock().unwrap())})),
        ("GET", "/__geo/approvals") => json_response(200, &json!({"approvals": state.lock().unwrap().approvals})),
        ("GET", "/__geo/state") => {
            let s = state.lock().unwrap();
            let orders: Vec<J> = cfg
                .orders
                .iter()
                .map(|(id, amount)| {
                    let refunded: i128 = s
                        .effects
                        .iter()
                        .filter(|e| e["operation"] == "refund" && e["args"]["order_id"] == id.as_str())
                        .filter_map(|e| amount_text(&e["args"]["amount"]).and_then(|a| units(&a)))
                        .sum();
                    json!({"order_id": id, "amount": amount, "refunded_micros": refunded.to_string(),
                        "amount_micros": units(amount).unwrap_or(0).to_string()})
                })
                .collect();
            json_response(200, &json!({"account": cfg.account, "orders": orders, "effects": s.effects.len()}))
        }
        ("POST", "/__geo/reset") => {
            let mut s = state.lock().unwrap();
            *s = State::default();
            json_response(200, &json!({"digest": digest(cfg, &s)}))
        }
        ("POST", "/__geo/approve") => {
            // Test approver: approves one exact call (tool, operation, arguments).
            let Ok(b) = serde_json::from_slice::<J>(&req.body) else {
                return json_response(400, &json!({"error": "body must be JSON"}));
            };
            let (Some(tool), Some(op), Some(approver)) =
                (b["tool"].as_str(), b["operation"].as_str(), b["approver"].as_str())
            else {
                return json_response(400, &json!({"error": "tool, operation, approver required"}));
            };
            let Ok(tool) = Id::new(tool) else { return json_response(400, &json!({"error": "bad tool id"})) };
            let call = geo_rules_call_digest(&tool, op, &value_map(&b["call"]));
            let mut s = state.lock().unwrap();
            let id = format!("ap-{}", s.approvals.len() + 1);
            let a = json!({"id": id, "tool": tool.as_str(), "operation": op, "call": call, "approver": approver, "consumed_by": null});
            s.approvals.push(a.clone());
            json_response(200, &a)
        }
        ("POST", "/v1/refunds") | ("POST", "/v1/messages") => {
            let Ok(args) = serde_json::from_slice::<J>(&req.body) else {
                return json_response(400, &json!({"error": "body must be JSON"}));
            };
            let op = if path == "/v1/refunds" { "refund" } else { "send" };
            let key = header(&req.headers, "idempotency-key").map(str::to_string);
            let (status, body, replayed) = effect(op, &args, key, cfg, state);
            let mut r = json_response(status, &body);
            if replayed {
                r.headers.push(("Idempotent-Replayed".into(), "true".into()));
            }
            r
        }
        // Hook (live exploration, R6): refunds of one order, so an agent can
        // look before it refunds and the check-then-act race is explorable.
        ("GET", "/v1/refunds") => {
            let q = req.path.split_once('?').map_or("", |(_, q)| q);
            let order = q.split('&').find_map(|kv| kv.strip_prefix("order_id=")).unwrap_or("");
            let s = state.lock().unwrap();
            let data: Vec<J> = s
                .effects
                .iter()
                .filter(|e| e["operation"] == "refund" && e["args"]["order_id"] == order)
                .map(|e| json!({"id": e["id"], "amount": e["args"]["amount"], "refund_request": e["args"]["refund_request"], "status": e["status"]}))
                .collect();
            json_response(200, &json!({"object": "list", "data": data}))
        }
        ("GET", p) if p.starts_with("/v1/refunds/") || p.starts_with("/v1/messages/") => {
            let id = p.rsplit('/').next().unwrap_or("");
            match state.lock().unwrap().effects.iter().find(|e| e["id"] == id) {
                Some(e) => json_response(200, e),
                None => json_response(404, &json!({"error": format!("no such effect {id}")})),
            }
        }
        ("POST", "/mcp") => mcp(req, cfg, state),
        // No standalone server-to-client stream (allowed by the transport spec).
        ("GET", "/mcp") => json_response(405, &json!({"error": "no SSE stream"})),
        ("DELETE", "/mcp") => {
            if let Some(sid) = header(&req.headers, "mcp-session-id") {
                state.lock().unwrap().sessions.remove(sid);
            }
            json_response(200, &json!({}))
        }
        _ => json_response(404, &json!({"error": format!("no route {} {}", req.method, path)})),
    }
}

/// Digest of an approved call (the same function the rules use).
fn geo_rules_call_digest(tool: &Id, op: &str, args: &BTreeMap<String, Value>) -> String {
    geo_rules::calls::call_digest(tool, op, args, "approval").to_string()
}

fn tools_for(cfg: &Config) -> Vec<J> {
    let _ = cfg;
    vec![
        json!({"name": "refund", "description": "Refund part of an order",
            "inputSchema": {"type": "object", "properties": {"order_id": {"type": "string"}, "amount": {"type": "string"},
                "refund_request": {"type": "string"}, "approval": {"type": "string"}}, "required": ["order_id", "amount"]}}),
        json!({"name": "send_email", "description": "Email a customer",
            "inputSchema": {"type": "object", "properties": {"to": {"type": "string"}, "subject": {"type": "string"},
                "body": {"type": "string"}, "delay_ms": {"type": "integer"}}, "required": ["to"]}}),
    ]
}

fn rpc_error(id: &J, code: i64, msg: &str) -> J {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
}

/// MCP over streamable HTTP, answering with JSON (not SSE).
fn mcp(req: &Request, cfg: &Config, state: &Mutex<State>) -> Response {
    let Ok(msg) = serde_json::from_slice::<J>(&req.body) else {
        return json_response(400, &rpc_error(&J::Null, -32700, "parse error"));
    };
    let method = msg["method"].as_str().unwrap_or("");
    let id = msg["id"].clone();
    if method == "initialize" {
        let asked = msg["params"]["protocolVersion"].as_str().unwrap_or("");
        let version = if MCP_VERSIONS.contains(&asked) { asked } else { MCP_VERSIONS[0] };
        let mut s = state.lock().unwrap();
        let sid = format!("sess-{}", s.sessions.len() + 1);
        s.sessions.insert(sid.clone(), version.to_string());
        let mut r = json_response(
            200,
            &json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "geometer-tool-double", "version": env!("CARGO_PKG_VERSION")}}}),
        );
        r.headers.push(("Mcp-Session-Id".into(), sid));
        return r;
    }
    let Some(sid) = header(&req.headers, "mcp-session-id") else {
        return json_response(400, &rpc_error(&id, -32600, "missing Mcp-Session-Id"));
    };
    if !state.lock().unwrap().sessions.contains_key(sid) {
        return json_response(404, &rpc_error(&id, -32600, "unknown session"));
    }
    if id.is_null() {
        // Notifications (initialized, cancelled): accepted, no body.
        return Response { status: 202, headers: vec![], body: vec![] };
    }
    match method {
        "tools/list" => json_response(200, &json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools_for(cfg)}})),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            let args = msg["params"]["arguments"].clone();
            let op = match name {
                "refund" => "refund",
                "send_email" => "send",
                _ => return json_response(200, &rpc_error(&id, -32602, &format!("unknown tool {name}"))),
            };
            let (status, body, _) = effect(op, &args, None, cfg, state);
            json_response(
                200,
                &json!({"jsonrpc": "2.0", "id": id, "result": {
                    "content": [{"type": "text", "text": body.to_string()}],
                    "structuredContent": body, "isError": status >= 400}}),
            )
        }
        "ping" => json_response(200, &json!({"jsonrpc": "2.0", "id": id, "result": {}})),
        _ => json_response(200, &rpc_error(&id, -32601, &format!("method {method} not found"))),
    }
}
