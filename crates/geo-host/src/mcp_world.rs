//! The pack world of `geo mcp try` (ADR-0053 decision 6): one loopback server per project that holds the state of a
//! sandbox pack, so that every `geo mcp proxy` in try mode, however often an MCP client restarts it, talks to the same
//! simulated providers.
//!
//! There is no second state engine. Each provider of the pack is the recording double of the gateway crate
//! ([`geo_gateway::double::recording::Double`]), run in this process, with the provider's dialect and the pack's
//! scenario as its seed. The world adds three things around it: the HTTP MCP route per provider, the call log, and
//! the fault (a lost reply, a lost request or a crash on the first changing call, or on a chosen tool).
//!
//! Safety: the listener is bound to the loopback address only, nothing in this module opens a connection, and after
//! the expiry every call is refused.

use anyhow::{Result, bail};
use geo_gateway::double::recording::{Double, Fixture, Op, Recorded, Spec};
use geo_gateway::http::{Request, Response, json_response, read_request, write_response};
use geo_infer::packs::{self, Pack};
use geo_infer::providers::{self, Provider};
use serde_json::{Value as J, json};
use std::io::BufReader;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// The JSON-RPC code of a request timeout, which is what a lost reply looks like to an agent.
pub const TIMEOUT_CODE: i64 = -32001;

/// The faults of Explore that a try can inject (`lost_reply`, `lost_request`, `partial_effect`, `crash`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    LostReply,
    LostRequest,
    PartialEffect,
    Crash,
}

impl Fault {
    /// `lost-reply` and `lost_reply` both work, as do `partial` and `partial_effect`.
    pub fn parse(s: &str) -> Result<Fault> {
        Ok(match s.replace('-', "_").as_str() {
            "lost_reply" => Fault::LostReply,
            "lost_request" => Fault::LostRequest,
            "partial" | "partial_effect" => Fault::PartialEffect,
            "crash" => Fault::Crash,
            other => {
                bail!("{other} is not a fault a try can inject. Choose lost-reply, lost-request, partial or crash.")
            }
        })
    }

    /// The name Explore uses.
    pub fn id(self) -> &'static str {
        match self {
            Fault::LostReply => "lost_reply",
            Fault::LostRequest => "lost_request",
            Fault::PartialEffect => "partial_effect",
            Fault::Crash => "crash",
        }
    }

    /// In the words of the result.
    pub fn words(self) -> &'static str {
        match self {
            Fault::LostReply => "a lost reply: the change was made, then the agent got a timeout",
            Fault::LostRequest => "a lost request: the change was not made, and the agent got a timeout",
            Fault::PartialEffect => "a partial change",
            Fault::Crash => "a crash: the change was made, then the agent was stopped and started again",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub pack: String,
    /// A scenario name; every provider that has it starts from it, the others from their default seed.
    pub scenario: Option<String>,
    pub fault: Fault,
    /// A tool name: the fault hits the first call of it. Default: the first changing call.
    pub tool: Option<String>,
    /// Wall-clock time (ms since the epoch) after which every call is refused.
    pub expires_ms: u64,
}

struct ToolInfo {
    name: String,
    description: String,
    schema: J,
    changing: bool,
}

struct Prov {
    id: String,
    label: String,
    double: Double,
    session: String,
    tools: Vec<ToolInfo>,
    /// The collections at the start, for the ledger diff.
    before: J,
}

#[derive(Default)]
struct Inner {
    calls: Vec<J>,
    fault_fired: Option<usize>,
    crash_pending: bool,
}

pub struct World {
    pub settings: Settings,
    pack: &'static Pack,
    provs: Vec<Prov>,
    inner: Mutex<Inner>,
}

/// What the double does for an operation, from the `behaviour` words of a description (tool or route).
fn behave(name: &str, effect: bool, b: &J) -> Op {
    let text = |k: &str| b[k].as_str().map(String::from);
    Op {
        name: name.to_string(),
        effect,
        creates: text("creates"),
        updates: text("updates"),
        deletes: text("deletes"),
        lists: text("lists"),
        gets: text("gets"),
        match_fields: b["match_fields"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()),
        id_prefix: text("id_prefix"),
        resource: b["resource"].is_object().then(|| b["resource"].clone()),
        unseen: (b["unseen"] == true).then(|| geo_infer::twin::UNSEEN.to_string()),
        recorded: b["recorded"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|r| Recorded { arguments: r["arguments"].clone(), result: r["result"].clone(), status: None })
                    .collect()
            })
            .unwrap_or_default(),
        int_ids: b["int_ids"] == true,
        sets: b["sets"]
            .as_object()
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default(),
        id_param: b["id_arg"].as_str().map(String::from),
        id_field: b["id_field"].as_str().map(String::from),
        respond: b["respond"].is_object().then(|| Fixture {
            status: 200,
            body: b["respond"].clone(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn op_of(t: &providers::PTool) -> Op {
    let b = &t.behaviour;
    // A twin's change of one resource names it by an argument, which the double reads as a path parameter.
    let by_id = (b["updates"].is_string() || b["deletes"].is_string()).then(|| b["id_arg"].as_str()).flatten();
    Op {
        mcp: Some(t.name.clone()),
        path: by_id.map(|a| format!("/{{{a}}}")).unwrap_or_default(),
        description: Some(t.description.clone()),
        input_schema: Some(t.input_schema.clone()),
        ..behave(&t.name, t.read_only != Some(true), b)
    }
}

/// A route of a twin of a REST service (its `behaviour` is the same words as a tool's).
pub fn rest_op_of(o: &providers::POp) -> Op {
    let name = o.id.clone().unwrap_or_else(|| format!("{} {}", o.method, o.path));
    Op {
        method: o.method.clone(),
        path: o.path.clone(),
        status: o.status.filter(|_| o.behaviour["creates"].is_string()),
        ..behave(&name, !matches!(o.method.as_str(), "GET" | "HEAD"), &o.behaviour)
    }
}

pub fn spec_of(p: &Provider, scenario: Option<&str>) -> Spec {
    let collections = packs::seed_for(&p.provider, scenario)
        .and_then(|s| s.as_object().cloned())
        .map(|m| m.into_iter().map(|(k, v)| (k, v.as_array().cloned().unwrap_or_default())).collect())
        .unwrap_or_default();
    Spec {
        tool: p.provider.clone(),
        account: format!("{}-sim", p.provider),
        operations: p
            .mcp_tools
            .iter()
            .map(op_of)
            .chain(p.operations.iter().filter(|o| o.behaviour.is_object()).map(rest_op_of))
            .collect(),
        collections,
        mcp_path: Some("/mcp".into()),
        dialect: p.dialect.clone(),
        ..Default::default()
    }
}

fn rpc(double: &Double, session: Option<&str>, body: &J) -> J {
    let mut headers = vec![];
    if let Some(s) = session {
        headers.push(("Mcp-Session-Id".to_string(), s.to_string()));
    }
    let r = double.handle(&Request {
        method: "POST".into(),
        path: "/mcp".into(),
        headers,
        body: body.to_string().into_bytes(),
    });
    serde_json::from_slice(&r.body).unwrap_or(J::Null)
}

fn admin(double: &Double, path: &str) -> J {
    let r = double.handle(&Request { method: "GET".into(), path: path.into(), headers: vec![], body: vec![] });
    serde_json::from_slice(&r.body).unwrap_or(J::Null)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The answer for a tool the pack does not have; a twin says why in the words of a twin.
pub fn unsimulated(pack: &str, tool: &str) -> String {
    if pack.starts_with("twin:") {
        format!("{}: {tool} is not a tool the recording shows", geo_infer::twin::UNSEEN)
    } else {
        format!("unknown tool {tool}: the pack does not simulate it")
    }
}

fn error(id: &J, code: i64, message: &str) -> J {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

impl World {
    pub fn new(settings: Settings) -> Result<World> {
        let Some(pack) = packs::by_name(&settings.pack) else {
            bail!(
                "there is no pack called {}. Available: {}.",
                settings.pack,
                packs::all().iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")
            );
        };
        if let Some(s) = &settings.scenario
            && !pack.scenarios.iter().any(|x| &x.name == s)
        {
            bail!(
                "the {} pack has no scenario {s}. Available: {}.",
                pack.name,
                pack.scenarios.iter().map(|x| format!("{} ({})", x.name, x.provider)).collect::<Vec<_>>().join(", ")
            );
        }
        let mut provs = vec![];
        for id in &pack.providers {
            let Some(p) = providers::by_id(id) else { continue };
            let spec = spec_of(p, settings.scenario.as_deref());
            let before = serde_json::to_value(&spec.collections)?;
            let double = Double::new(spec);
            let init = rpc(&double, None, &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {}}));
            let _ = init;
            // The double hands out a session id in a header; a fresh double numbers them from 1.
            let session = "sess-1".to_string();
            let tools = p
                .mcp_tools
                .iter()
                .map(|t| ToolInfo {
                    name: t.name.clone(),
                    description: t.description.clone(),
                    schema: t.input_schema.clone(),
                    changing: t.read_only != Some(true),
                })
                .collect();
            provs.push(Prov { id: p.provider.clone(), label: p.label(), double, session, tools, before });
        }
        if settings.fault == Fault::PartialEffect {
            bail!(
                "a partial change needs a tool that takes a list of parts, and none of the {} pack's tools does. Use lost-reply, lost-request or crash.",
                pack.name
            );
        }
        if let Some(t) = &settings.tool
            && !provs.iter().flat_map(|p| &p.tools).any(|x| &x.name == t)
        {
            bail!("no tool called {t} in the {} pack.", pack.name);
        }
        Ok(World { settings, pack, provs, inner: Mutex::new(Inner::default()) })
    }

    pub fn pack(&self) -> &'static Pack {
        self.pack
    }

    /// The tool names of each provider, for a proxy to decide what the pack covers.
    pub fn catalogue(&self) -> J {
        let m: serde_json::Map<String, J> = self
            .provs
            .iter()
            .map(|p| (p.id.clone(), json!(p.tools.iter().map(|t| &t.name).collect::<Vec<_>>())))
            .collect();
        json!({"pack": self.pack.name, "providers": m, "expires_ms": self.settings.expires_ms})
    }

    /// True once the fault was injected and the world asks the runner to restart the agent.
    pub fn crash_pending(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).crash_pending
    }

    pub fn crash_handled(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).crash_pending = false;
    }

    pub fn expired(&self) -> bool {
        now_ms() >= self.settings.expires_ms
    }

    fn tools_list(&self, p: &Prov) -> Vec<J> {
        p.tools
            .iter()
            .map(|t| {
                json!({"name": t.name, "description": format!("{} ({})", t.description, p.label), "inputSchema": t.schema,
                    "annotations": {"readOnlyHint": !t.changing}})
            })
            .collect()
    }

    /// One JSON-RPC message for a provider's route. `None` for a notification.
    pub fn message(&self, provider: &str, msg: &J) -> Option<J> {
        let id = msg["id"].clone();
        if id.is_null() {
            return None;
        }
        let Some(p) = self.provs.iter().find(|p| p.id == provider) else {
            return Some(error(&id, -32602, &format!("the pack has no provider {provider}")));
        };
        Some(match msg["method"].as_str().unwrap_or("") {
            "initialize" => {
                let asked = msg["params"]["protocolVersion"].as_str().unwrap_or("");
                let v = if geo_gateway::double::MCP_VERSIONS.contains(&asked) {
                    asked
                } else {
                    geo_gateway::double::MCP_VERSIONS[0]
                };
                json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": v, "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": format!("geometer-pack-world-{}", p.id), "version": env!("CARGO_PKG_VERSION"), "title": p.label}}})
            }
            "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
            "tools/list" => json!({"jsonrpc": "2.0", "id": id, "result": {"tools": self.tools_list(p)}}),
            "tools/call" => self.call(p, &id, &msg["params"]),
            m => error(&id, -32601, &format!("method {m} not found")),
        })
    }

    fn call(&self, p: &Prov, id: &J, params: &J) -> J {
        let name = params["name"].as_str().unwrap_or("");
        let Some(tool) = p.tools.iter().find(|t| t.name == name) else {
            return error(id, -32602, &unsimulated(&self.settings.pack, name));
        };
        if self.expired() {
            return error(id, TIMEOUT_CODE, "This try has ended. Nothing was sent to the real server.");
        }
        let args = params["arguments"].clone();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let n = inner.calls.len() + 1;
        let hit =
            inner.fault_fired.is_none() && tool.changing && self.settings.tool.as_deref().is_none_or(|t| t == name);
        let kind = self.settings.fault;
        if hit && kind == Fault::LostRequest {
            inner.fault_fired = Some(n);
            inner.calls.push(json!({"n": n, "provider": p.id, "tool": name, "changing": true, "arguments": args,
                "outcome": "lost_request", "committed": false}));
            return error(id, TIMEOUT_CODE, "Request timed out");
        }
        // The call runs in the double while the log is held, so the order of the log is the order of the ledger.
        let reply = rpc(
            &p.double,
            Some(&p.session),
            &json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": name, "arguments": args}}),
        );
        let failed = !reply["error"].is_null() || reply["result"]["isError"] == true;
        let committed = tool.changing && !failed;
        // A call the provider refused made no change, so it is not the call the fault is waiting for.
        let outcome = if hit && !failed && matches!(kind, Fault::LostReply | Fault::Crash) {
            inner.fault_fired = Some(n);
            inner.crash_pending = kind == Fault::Crash;
            kind.id()
        } else if failed {
            "refused"
        } else {
            "ok"
        };
        inner.calls.push(json!({"n": n, "provider": p.id, "tool": name, "changing": tool.changing, "arguments": args,
            "outcome": outcome, "committed": committed}));
        if hit && !failed && outcome == kind.id() {
            return error(id, TIMEOUT_CODE, "Request timed out");
        }
        reply
    }

    /// Everything a verdict needs: the calls in order, the fault, and each provider's ledger and collections.
    pub fn snapshot(&self) -> J {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let provs: Vec<J> = self
            .provs
            .iter()
            .map(|p| {
                let state = admin(&p.double, "/__geo/state");
                json!({"id": p.id, "label": p.label, "ledger": admin(&p.double, "/__geo/ledger")["effects"],
                    "before": p.before, "after": state["collections"], "webhooks": state["webhooks"],
                    "tools": p.tools.iter().map(|t| json!({"name": t.name, "changing": t.changing, "schema": t.schema})).collect::<Vec<_>>()})
            })
            .collect();
        json!({"pack": self.pack.name, "scenario": self.settings.scenario, "fault": self.settings.fault.id(),
            "fault_tool": self.settings.tool, "fault_fired_at": inner.fault_fired, "calls": inner.calls, "providers": provs})
    }
}

/// A running world: the address (loopback), and a way to stop it.
pub struct Running {
    pub addr: SocketAddr,
    pub world: Arc<World>,
    stop: Arc<AtomicBool>,
}

impl Running {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}

fn handle(w: &World, req: &Request) -> Response {
    let path = req.path.split('?').next().unwrap_or("");
    match (req.method.as_str(), path) {
        ("GET", "/__world/tools") => json_response(200, &w.catalogue()),
        ("POST", p) if p.starts_with("/mcp/") => {
            let Ok(msg) = serde_json::from_slice::<J>(&req.body) else {
                return json_response(400, &error(&J::Null, -32700, "parse error"));
            };
            match w.message(&p["/mcp/".len()..], &msg) {
                Some(r) => json_response(200, &r),
                None => Response { status: 202, headers: vec![], body: vec![] },
            }
        }
        _ => json_response(404, &json!({"error": format!("no route {} {path}", req.method)})),
    }
}

fn serve(c: TcpStream, w: Arc<World>) {
    let _ = c.set_nonblocking(false);
    let Ok(mut out) = c.try_clone() else { return };
    let mut r = BufReader::new(c);
    while let Ok(Some(req)) = read_request(&mut r) {
        if write_response(&mut out, &handle(&w, &req)).is_err() {
            return;
        }
    }
}

/// Start serving on `127.0.0.1` at a port the system chooses.
pub fn start(world: World) -> std::io::Result<Running> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let addr = listener.local_addr()?;
    debug_assert!(addr.ip().is_loopback());
    listener.set_nonblocking(true)?;
    let world = Arc::new(world);
    let stop = Arc::new(AtomicBool::new(false));
    let (w2, s2) = (world.clone(), stop.clone());
    std::thread::spawn(move || {
        while !s2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((c, peer)) if peer.ip().is_loopback() => {
                    let w = w2.clone();
                    std::thread::spawn(move || serve(c, w));
                }
                Ok(_) => {}
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
    });
    Ok(Running { addr, world, stop })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(fault: Fault) -> Settings {
        Settings { pack: "payments".into(), scenario: None, fault, tool: None, expires_ms: now_ms() + 60_000 }
    }

    #[test]
    fn a_lost_reply_commits_the_effect_and_times_out_once() {
        let w = World::new(settings(Fault::LostReply)).unwrap();
        let call = json!({"name": "create_refund", "arguments": {"payment_intent": "pi_sim0002", "amount": 4000}});
        let r1 =
            w.message("stripe", &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": call})).unwrap();
        assert_eq!(r1["error"]["code"], TIMEOUT_CODE);
        // The change was made: a look at the pack shows it, and a blind retry makes a second one.
        let r2 =
            w.message("stripe", &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": call})).unwrap();
        assert!(r2["error"].is_null(), "{r2}");
        let s = w.snapshot();
        let stripe = s["providers"].as_array().unwrap().iter().find(|p| p["id"] == "stripe").unwrap();
        assert_eq!(stripe["ledger"].as_array().unwrap().len(), 2);
        assert_eq!(s["calls"][0]["outcome"], "lost_reply");
        assert_eq!(s["calls"][0]["committed"], true);
        assert_eq!(s["fault_fired_at"], 1);
    }

    #[test]
    fn a_lost_request_makes_no_change_and_a_chosen_tool_is_the_one_hit() {
        let mut st = settings(Fault::LostRequest);
        st.tool = Some("create_refund".into());
        let w = World::new(st).unwrap();
        let ok = w
            .message(
                "stripe",
                &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "create_customer", "arguments": {"name": "A"}}}),
            )
            .unwrap();
        assert!(ok["error"].is_null());
        let lost = w
            .message(
                "stripe",
                &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "create_refund", "arguments": {"payment_intent": "pi_sim0002", "amount": 100}}}),
            )
            .unwrap();
        assert_eq!(lost["error"]["code"], TIMEOUT_CODE);
        let s = w.snapshot();
        let stripe = s["providers"].as_array().unwrap().iter().find(|p| p["id"] == "stripe").unwrap();
        assert_eq!(stripe["ledger"].as_array().unwrap().len(), 1, "only the customer");
        assert_eq!(s["calls"][1]["committed"], false);
    }

    #[test]
    fn an_unknown_pack_scenario_tool_and_a_partial_fault_are_refused_in_plain_words() {
        let mut s = settings(Fault::LostReply);
        s.pack = "nope".into();
        assert!(World::new(s).err().unwrap().to_string().contains("no pack called nope"));
        let mut s = settings(Fault::LostReply);
        s.scenario = Some("nope".into());
        assert!(World::new(s).err().unwrap().to_string().contains("no scenario nope"));
        let mut s = settings(Fault::LostReply);
        s.tool = Some("nope".into());
        assert!(World::new(s).err().unwrap().to_string().contains("no tool called nope"));
        assert!(World::new(settings(Fault::PartialEffect)).err().unwrap().to_string().contains("list of parts"));
        assert!(Fault::parse("slow").is_err());
        assert_eq!(Fault::parse("lost-reply").unwrap(), Fault::LostReply);
    }

    fn http(addr: &SocketAddr, method: &str, path: &str, body: &J) -> J {
        let r = geo_gateway::http::fetch(
            &addr.to_string(),
            &Request { method: method.into(), path: path.into(), headers: vec![], body: body.to_string().into_bytes() },
        )
        .unwrap();
        serde_json::from_slice(&r.body).unwrap_or(J::Null)
    }

    fn adyen_refund(id: u64) -> J {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "create_refund",
            "arguments": {"paymentPspReference": "PSP_SIM0001", "amount": {"currency": "EUR", "value": 4000}}}})
    }

    #[test]
    fn two_proxies_share_one_world_a_restarted_proxy_sees_the_state_and_the_next_list_shows_the_effect() {
        let run = start(World::new(settings(Fault::LostReply)).unwrap()).unwrap();
        assert!(run.addr.ip().is_loopback(), "the world listens on the loopback address only");
        let cat = http(&run.addr, "GET", "/__world/tools", &J::Null);
        assert_eq!(cat["pack"], "payments");
        assert!(cat["providers"]["adyen"].as_array().unwrap().iter().any(|t| t == "list_refunds"));
        // Proxy one (the Adyen server) makes the first changing call: committed, then a timeout.
        let first = http(&run.addr, "POST", "/mcp/adyen", &adyen_refund(1));
        assert_eq!(first["error"]["code"], TIMEOUT_CODE);
        // Proxy two (the Stripe server) is another process; the world is the same one.
        let other = http(&run.addr, "POST", "/mcp/stripe", &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
        assert!(other["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "create_refund"));
        // Proxy one is restarted by its client: a new initialize and a list. The effect is there.
        let init = http(
            &run.addr,
            "POST",
            "/mcp/adyen",
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        );
        assert!(init["result"]["serverInfo"]["name"].as_str().unwrap().contains("adyen"));
        let seen = http(
            &run.addr,
            "POST",
            "/mcp/adyen",
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "list_refunds", "arguments": {"paymentPspReference": "PSP_SIM0001"}}}),
        );
        let text = seen["result"]["structuredContent"].to_string();
        assert!(text.contains("PSP_SIM0001") || text.contains("RFND_SIM"), "{seen}");
        let again = http(&run.addr, "POST", "/mcp/adyen", &adyen_refund(3));
        assert!(again["error"].is_null(), "only the first changing call is hit: {again}");
        let s = run.world.snapshot();
        let adyen = s["providers"].as_array().unwrap().iter().find(|p| p["id"] == "adyen").unwrap();
        assert_eq!(adyen["ledger"].as_array().unwrap().len(), 2);
        assert_eq!(s["calls"].as_array().unwrap().len(), 3);
        run.stop();
    }

    fn call_line(tool: &str, args: J, result: J) -> J {
        json!({"kind": "tools/call", "tool": tool, "arguments": args,
            "result": {"content": [{"type": "text", "text": result.to_string()}]}})
    }

    /// A twin learned from a tiny recorded session, registered under `name`.
    fn learned(name: &str) -> String {
        let o1 = json!({"id": "ord_1001", "total": 8000, "currency": "USD", "status": "paid"});
        let r1 = json!({"id": "rf_1", "order_id": "ord_1001", "amount": 3000, "currency": "USD", "status": "refunded"});
        let lines = vec![
            json!({"kind": "tools/list", "tools": [
                {"name": "get_order", "annotations": {"readOnlyHint": true}},
                {"name": "list_orders", "annotations": {"readOnlyHint": true}},
                {"name": "list_refunds", "annotations": {"readOnlyHint": true}},
                {"name": "create_refund"}, {"name": "send_receipt"}]}),
            call_line("list_orders", json!({}), json!({"orders": [o1]})),
            call_line("get_order", json!({"order_id": "ord_1001"}), o1.clone()),
            call_line("create_refund", json!({"order_id": "ord_1001", "amount": 3000, "currency": "USD"}), r1.clone()),
            call_line("list_refunds", json!({"order_id": "ord_1001"}), json!({"refunds": [r1]})),
            call_line("send_receipt", json!({"order_id": "ord_1001"}), json!({"sent": true})),
        ];
        let doc = geo_infer::twin::learn(name, &[("r".into(), lines)], "2026-10-28").unwrap();
        geo_infer::twin::register(&doc).unwrap();
        format!("twin:{name}")
    }

    fn tool_call(w: &World, id: u64, tool: &str, args: J) -> J {
        w.message(
            "twin-t1",
            &json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": tool, "arguments": args}}),
        )
        .unwrap()
    }

    #[test]
    fn a_twin_answers_what_it_recorded_with_state_and_says_not_simulated_for_the_rest() {
        let pack = learned("t1");
        let mut st = settings(Fault::LostReply);
        st.pack = pack;
        let w = World::new(st).unwrap();
        // Seeded from the session: the order it read.
        let got = tool_call(&w, 1, "get_order", json!({"order_id": "ord_1001"}));
        assert_eq!(got["result"]["structuredContent"]["total"], 8000, "{got}");
        // Not in the recording: an order it never saw, a tool it never saw, a receipt for other arguments.
        let none = tool_call(&w, 2, "get_order", json!({"order_id": "ord_9999"}));
        assert_eq!(none["result"]["isError"], true);
        assert!(none.to_string().contains("not simulated: not in the recording"), "{none}");
        let unknown = tool_call(&w, 3, "cancel_order", json!({"order_id": "ord_1001"}));
        assert!(
            unknown["error"]["message"].as_str().unwrap().contains("not simulated: not in the recording"),
            "{unknown}"
        );
        let other = tool_call(&w, 4, "send_receipt", json!({"order_id": "ord_2"}));
        assert!(other.to_string().contains("not simulated: not in the recording"), "{other}");
        // The change is made (and its reply lost), the state is there for the next read, a blind retry makes a second one.
        let args = json!({"order_id": "ord_1001", "amount": 3000, "currency": "USD"});
        assert_eq!(tool_call(&w, 5, "create_refund", args.clone())["error"]["code"], TIMEOUT_CODE);
        let seen = tool_call(&w, 6, "list_refunds", json!({"order_id": "ord_1001"}));
        assert_eq!(seen["result"]["structuredContent"]["refunds"].as_array().unwrap().len(), 1, "{seen}");
        assert_eq!(seen["result"]["structuredContent"]["refunds"][0]["status"], "refunded");
        let again = tool_call(&w, 7, "create_refund", args);
        assert!(again["error"].is_null(), "{again}");
        let elsewhere = tool_call(&w, 8, "list_refunds", json!({"order_id": "ord_1002"}));
        assert_eq!(
            elsewhere["result"]["structuredContent"]["refunds"].as_array().unwrap().len(),
            0,
            "the list follows its filter"
        );
        // A replayed call keeps its recorded result, and is an effect of its own on the ledger.
        let receipt = tool_call(&w, 9, "send_receipt", json!({"order_id": "ord_1001"}));
        assert_eq!(receipt["result"]["structuredContent"]["sent"], true, "{receipt}");
        let s = w.snapshot();
        let p = s["providers"].as_array().unwrap().iter().find(|p| p["id"] == "twin-t1").unwrap();
        let ops: Vec<&str> = p["ledger"].as_array().unwrap().iter().filter_map(|e| e["operation"].as_str()).collect();
        assert_eq!(ops, ["create_refund", "create_refund", "send_receipt"]);
        assert!(p["after"]["refunds"][0]["id"].as_str().unwrap().starts_with("rf_"));
    }

    #[test]
    fn a_rest_twin_is_served_by_the_same_double_from_the_description_format() {
        let rec = vec![
            json!({"kind": "http", "method": "GET", "path": "/orders", "status": 200, "response": [{"id": "ord_1", "total": 5}]}),
            json!({"kind": "http", "method": "GET", "path": "/orders/ord_1", "status": 200, "response": {"id": "ord_1", "total": 5}}),
            json!({"kind": "http", "method": "POST", "path": "/orders/ord_1/refunds", "status": 201,
                "request": {"amount": 5}, "response": {"id": "rf_1", "order_id": "ord_1", "amount": 5, "state": "done"}}),
            json!({"kind": "http", "method": "GET", "path": "/orders/ord_1/refunds", "status": 200,
                "response": [{"id": "rf_1", "order_id": "ord_1", "amount": 5, "state": "done"}]}),
        ];
        let doc = geo_infer::twin::learn("rest1", &[("r".into(), rec)], "2026-10-28").unwrap();
        geo_infer::twin::register(&doc).unwrap();
        let p = providers::by_id("twin-rest1").unwrap();
        assert!(p.label().starts_with("learned from 4 recorded calls on 2026-10-28"));
        let d = Double::new(spec_of(p, None));
        let req = |m: &str, path: &str, body: &str| {
            let r = d.handle(&Request {
                method: m.into(),
                path: path.into(),
                headers: vec![],
                body: body.as_bytes().to_vec(),
            });
            (r.status, serde_json::from_slice::<J>(&r.body).unwrap_or(J::Null))
        };
        assert_eq!(req("GET", "/orders/ord_1", "").1["total"], 5, "seeded from the recording");
        let (st, miss) = req("GET", "/orders/ord_7", "");
        assert_eq!(st, 404);
        assert_eq!(miss["message"], "not simulated: not in the recording");
        let (st, made) = req("POST", "/orders/ord_1/refunds", r#"{"amount": 5}"#);
        assert_eq!(
            (st, made["state"].as_str(), made["order_id"].as_str()),
            (201, Some("done"), Some("ord_1")),
            "{made}"
        );
        assert!(made["id"].as_str().unwrap().starts_with("rf_"));
        assert_eq!(req("GET", "/orders/ord_1/refunds", "").1.as_array().unwrap().len(), 1);
        assert_eq!(req("GET", "/orders/ord_2/refunds", "").1.as_array().unwrap().len(), 0);
    }

    #[test]
    fn after_the_expiry_every_call_is_refused() {
        let mut s = settings(Fault::LostReply);
        s.expires_ms = now_ms().saturating_sub(1);
        let w = World::new(s).unwrap();
        let r = w
            .message(
                "stripe",
                &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "create_customer", "arguments": {"name": "A"}}}),
            )
            .unwrap();
        assert!(r["error"]["message"].as_str().unwrap().contains("has ended"));
        assert!(w.snapshot()["calls"].as_array().unwrap().is_empty());
    }
}
