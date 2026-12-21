//! `geo-guard mcp-stdio --config guard.toml -- <command...>`: Guard in front of an MCP server that speaks over stdio
//! (ADR-0052 slice 15; development only until slice 20).
//!
//! The agent starts this bridge in place of the server. The bridge starts the real server as its child and decides
//! every message on the way in:
//!
//! - Each JSON-RPC line the agent writes is handed to [`Guard::handle`] as a synthetic MCP `POST /mcp` carrying the
//!   agent's credential (`GEO_GUARD_AGENT_TOKEN`), so the decision is the one Guard makes over HTTP: the same rules,
//!   approvals, limits, intents, tool pins and evidence. Nothing reaches the child that Guard has not allowed.
//! - Guard's "upstream" is a loopback adapter inside the bridge that writes the allowed line to the child's stdin and
//!   waits for the child's reply with the same id. The child's other lines (notifications, requests it makes of the
//!   client) go straight to the agent.
//! - Lines the agent writes that answer a request of the server's own (no `method`) go straight to the child.
//! - The server's secrets live in `[child_env]` of the configuration, which is resolved here and put in the child's
//!   environment only. The agent's token, and every `GEO_GUARD_*` variable, are removed from it.
//!
//! The protocol channel is stdout, so everything the bridge says about itself goes to stderr. Messages are handled
//! one at a time, in the order they arrive, so a slow call holds up what follows it (Deferred).

use crate::config::Config;
use crate::engine::Guard;
use geo_gateway::http::{self, Request, Response};
use geo_mcp_relay::{Child, Spec, emit, error_line, is_answer, stdout};
use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

const TOKEN_VAR: &str = "GEO_GUARD_AGENT_TOKEN";

/// Run the bridge until the agent closes stdin or the child exits. Returns the process exit code.
pub fn run(mut cfg: Config, command: Vec<String>) -> i32 {
    let Some((program, args)) = command.split_first() else {
        eprintln!("usage: geo-guard mcp-stdio --config <guard.toml> -- <command...>");
        return 2;
    };
    let Some(token) = std::env::var(TOKEN_VAR).ok().filter(|t| !t.is_empty()) else {
        eprintln!("mcp-stdio: set {TOKEN_VAR} to the agent's Guard credential");
        return 2;
    };
    // The child: the bridge's environment without Guard's own variables, plus the server's secrets. Its lines that
    // answer a request Guard let through go back to the adapter; anything else goes to the agent.
    // `geo mcp proxy` names the wrapped server, so the evidence does.
    if let Some(n) = std::env::var("GEO_GUARD_MCP_SERVER").ok().filter(|n| !n.is_empty()) {
        cfg.mcp.server = Some(n);
    }
    let out = stdout();
    let o2 = out.clone();
    let spec = Spec {
        program: program.clone(),
        args: args.to_vec(),
        env: cfg.child_env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        remove_prefix: Some("GEO_GUARD_".into()),
    };
    let (child, reader) = match Child::spawn(&spec, move |line| emit(&o2, &line)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("mcp-stdio: cannot start {program}: {e}");
            return 1;
        }
    };

    // The adapter Guard forwards to: plain HTTP on loopback, for this process only.
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("mcp-stdio: {e}");
            return 1;
        }
    };
    cfg.upstream = listener.local_addr().map(|a| a.to_string()).unwrap_or_default();
    cfg.upstream_tls = None;
    cfg.upstream_client_cert = None;
    let wait = Duration::from_millis(cfg.upstream_timeout_ms.max(1_000));
    let c3 = child.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let c = c3.clone();
            std::thread::spawn(move || adapter(conn, c, wait));
        }
    });

    let g = match Guard::new(cfg, crate::util::system_clock(), None) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("mcp-stdio: cannot start: {e}");
            child.shutdown();
            return 1;
        }
    };
    // Operators reach the admin port (approvals, status) as with any Guard. Each stdio server in guard mode is its own
    // Guard process; when another one (or `geo guard start`) already serves this configuration's ports, this one still
    // decides every call on the shared store, and says where approvals are made.
    let running = match crate::server::start(g.clone()) {
        Ok(r) => Some(r),
        Err(e) => {
            eprintln!(
                "geo-guard mcp-stdio: this configuration's ports are already in use ({e}), so this bridge has no admin port of its own; calls are still decided here, and held calls are approved through the Guard that serves {}",
                g.cfg().admin_listen
            );
            None
        }
    };
    if let Some(r) = &running {
        eprintln!("geo-guard mcp-stdio ready mode={} admin={} pid={}", g.cfg().mode, r.admin, std::process::id());
    }

    let stdin = std::io::stdin();
    for line in stdin.lock().lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        let v: J = serde_json::from_str(&line).unwrap_or(J::Null);
        if is_answer(&v) {
            // The agent answering a request the server made of it: not a call, it goes to the server as it is.
            let _ = child.send(&line);
            continue;
        }
        let resp = g.handle(&Request {
            method: "POST".into(),
            path: "/mcp".into(),
            headers: vec![
                ("Authorization".into(), format!("Bearer {token}")),
                ("Content-Type".into(), "application/json".into()),
                ("Accept".into(), "application/json, text/event-stream".into()),
            ],
            body: line.clone().into_bytes(),
        });
        if let Some(reply) = to_line(&v, &resp) {
            emit(&out, &reply);
        }
    }
    // The agent hung up: stop the server, then Guard.
    child.shutdown();
    let _ = reader.join();
    if let Some(r) = running {
        r.shutdown(0, 2_000);
    }
    0
}

/// What the agent is told about Guard's HTTP answer: the JSON-RPC body as one line, nothing for an accepted
/// notification, and a JSON-RPC error (with the request's id) for an answer that is not a JSON-RPC message.
fn to_line(request: &J, resp: &Response) -> Option<String> {
    if resp.status == 202 || resp.body.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_slice::<J>(&resp.body)
        && v.get("jsonrpc").is_some()
    {
        return Some(v.to_string());
    }
    let id = request.get("id").cloned().unwrap_or(J::Null);
    // A notification (an object with no id) gets no answer; anything else Guard refused (a batch, a line that is not
    // JSON) is answered with an error that has a null id, as JSON-RPC says.
    if id.is_null() && request.is_object() {
        return None;
    }
    let why = serde_json::from_slice::<J>(&resp.body)
        .ok()
        .and_then(|b| b["error"].as_str().map(str::to_string))
        .unwrap_or_else(|| format!("Guard answered {}", resp.status));
    Some(error_line(&id, -32001, &why, json!({"guard": {"status": resp.status, "sent": "no"}})))
}

/// One connection from Guard's upstream client: each POST is a message for the child.
fn adapter(conn: std::net::TcpStream, child: Arc<Child>, wait: Duration) {
    let Ok(mut w) = conn.try_clone() else { return };
    let mut r = BufReader::new(conn);
    while let Ok(Some(req)) = http::read_request(&mut r) {
        let msg: J = serde_json::from_slice(&req.body).unwrap_or(J::Null);
        let resp = if req.method != "POST" {
            http::json_response(405, &json!({"error": "stdio MCP has no streams: POST only"}))
        } else if msg.get("method").is_some() && !msg["id"].is_null() {
            let rx = child.expect(&msg["id"]);
            let line = msg.to_string();
            if child.send(&line).is_err() {
                child.forget(&msg["id"]);
                http::json_response(502, &json!({"error": "the MCP server has stopped"}))
            } else {
                match rx.recv_timeout(wait) {
                    Ok(reply) => Response {
                        status: 200,
                        headers: vec![("Content-Type".into(), "application/json".into())],
                        body: reply.into_bytes(),
                    },
                    Err(_) => {
                        child.forget(&msg["id"]);
                        http::json_response(504, &json!({"error": "the MCP server did not answer in time"}))
                    }
                }
            }
        } else {
            // A notification: delivered, nothing comes back.
            let _ = child.send(&msg.to_string());
            Response { status: 202, headers: vec![], body: vec![] }
        };
        if http::write_response(&mut w, &resp).is_err() {
            return;
        }
    }
}
