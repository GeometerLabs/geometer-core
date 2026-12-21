//! The result of `geo mcp try` (ADR-0053 decision 6): the calls the agent made to the pack world in order, the fault,
//! each rule held or broken on the world's one combined ledger, and the ledger diff in the pack's words.
//!
//! The rules are judged by the host's own evaluation ([`crate::live::evaluate`]) on receipts read from the providers'
//! ledgers ([`geo_env::tools::receipt_of`]), so a duplicate effect is found in the simulated provider's records and not
//! in what the agent was told. Which rules: the pack's starter rules, and the rules the project declares in
//! `.geometer/rules.toml` that name a tool the pack simulates. A declared rule that names something else is listed as
//! not exercised, never skipped silently.

use crate::home::Home;
use crate::live::{ObserverState, evaluate};
use anyhow::Result;
use geo_contracts::*;
use geo_infer::mcp_class;
use geo_infer::packs::Pack;
use geo_infer::providers;
use serde_json::{Value as J, json};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

pub const NS: &str = "mcp-try";

/// Said in every try result, in this order.
pub const LIVE_NOTE: &str = "This was a live try with your own agent and model. It is not a replay; run `geo check` to explore it fully, or rerun with `--record-model` to keep it.";

/// Which provider of a pack stands in for a wrapped server, and whether the pack covers all of its tools.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub provider: String,
    /// Every tool the server listed is a tool of the provider (or the server is named for the provider and has not
    /// listed yet). Only then does the proxy start no real server at all.
    pub covered: bool,
}

/// The provider for a server: the one the server is named for (`stripe`, `adyen-mcp`), else the one whose tools the
/// server's kept tool list overlaps most.
pub fn provider_for(pack: &Pack, server: &str, listed: &[String]) -> Option<Choice> {
    let tools_of = |p: &str| -> Vec<String> {
        providers::by_id(p).map(|p| p.mcp_tools.iter().map(|t| t.name.clone()).collect()).unwrap_or_default()
    };
    let lower = server.to_ascii_lowercase();
    // A twin was learned from one server's calls: it stands in for the server it was recorded on, and for any server
    // that lists tools it has.
    if pack.name.starts_with("twin:") {
        let p = pack.providers.first()?;
        let own = tools_of(p);
        let named = lower == pack.name.trim_start_matches("twin:").to_ascii_lowercase();
        let overlap = listed.iter().any(|t| own.contains(t));
        return (named || overlap).then(|| Choice {
            provider: p.clone(),
            covered: if listed.is_empty() { named } else { listed.iter().all(|t| own.contains(t)) },
        });
    }
    let named = pack.providers.iter().find(|p| lower.contains(p.as_str()));
    let chosen = named.or_else(|| {
        let mut best: Vec<(usize, &String)> =
            pack.providers.iter().map(|p| (tools_of(p).iter().filter(|t| listed.contains(t)).count(), p)).collect();
        best.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
        match best.as_slice() {
            [(n, p), rest @ ..] if *n > 0 && rest.first().is_none_or(|(m, _)| m < n) => Some(*p),
            _ => None,
        }
    })?;
    let own = tools_of(chosen);
    let covered = if listed.is_empty() { named.is_some() } else { listed.iter().all(|t| own.contains(t)) };
    Some(Choice { provider: chosen.clone(), covered })
}

fn contract(provider: &str, account: &Id, t: &J) -> Option<ToolContract> {
    let name = t["name"].as_str()?;
    let changing = t["changing"].as_bool().unwrap_or(false);
    let tool = mcp_class::tool_of(name, Some(&json!({"readOnlyHint": !changing})), Some(&t["schema"]));
    let keys = if changing { mcp_class::intent_fields(&tool) } else { vec![] };
    let _ = account;
    Some(ToolContract {
        tool: Id::new(provider).ok()?,
        operation: name.to_string(),
        semantics: format!("{name}/1"),
        input_schema: None,
        effect_class: if changing { EffectClass::Effect } else { EffectClass::Read },
        intent_key: if keys.is_empty() {
            IntentKey::Unsupported { reason: "the tool has no required plain field to key a repeat".into() }
        } else {
            IntentKey::Fields { names: keys }
        },
        authority: vec![],
        units: BTreeMap::new(),
        provider_idempotency: None,
        // The world's ledger is read beside the agent, so a receipt from it is independent evidence.
        receipt_lookup: true,
        fidelity: Fidelity::Simulated,
        reset_scope: String::new(),
        receipt: None,
    })
}

/// The tool of a provider that makes records in `collection`.
fn creating_tool(provider: &str, collection: &str) -> Option<String> {
    providers::by_id(provider)?
        .mcp_tools
        .iter()
        .find(|t| t.behaviour["creates"].as_str() == Some(collection))
        .map(|t| t.name.clone())
}

/// The collection a description operation id names: its declared collection, else the part before the slash.
fn collection_of(provider: &str, op_id: &str) -> String {
    providers::by_id(provider)
        .and_then(|p| p.operations.iter().find(|o| o.id.as_deref() == Some(op_id)))
        .and_then(|o| o.collection.clone())
        .unwrap_or_else(|| op_id.split('/').next().unwrap_or(op_id).to_string())
}

fn verdict_word(v: CheckVerdict) -> &'static str {
    match v {
        CheckVerdict::Violated => "broke",
        CheckVerdict::SatisfiedOnObservedExecution => "held",
        CheckVerdict::Unknown => "unknown",
        CheckVerdict::Unexercised | CheckVerdict::NotApplicable => "not_exercised",
    }
}

fn outcome_words(c: &J) -> String {
    match c["outcome"].as_str().unwrap_or("") {
        "ok" if c["changing"] == true => "made a change".into(),
        "ok" => "read".into(),
        "refused" => "the provider refused it".into(),
        "lost_reply" => "the change was made, but the agent got a timeout".into(),
        "lost_request" => "never arrived; the agent got a timeout".into(),
        "crash" => "the change was made, then the agent was stopped".into(),
        o => o.to_string(),
    }
}

fn short(v: &J) -> String {
    let t = v.to_string();
    if t.chars().count() > 90 { format!("{}…", t.chars().take(90).collect::<String>()) } else { t }
}

/// Judge a world's snapshot ([`crate::mcp_world::World::snapshot`]). `root` is the project, for its declared rules and
/// the server names its tool lists were kept under.
pub fn judge(home: &Path, root: &Path, snap: &J, started_ms: u64, finished_ms: u64) -> Result<J> {
    let pack = geo_infer::packs::by_name(snap["pack"].as_str().unwrap_or("")).ok_or_else(|| anyhow::anyhow!("pack"))?;
    let ctx = ExecutionContext::TestTrial { campaign: None, trial: Id::new("mcp-try")?, generation: Some(1) };
    let mut contracts = vec![];
    let mut receipts = vec![];
    let mut states = serde_json::Map::new();
    for p in snap["providers"].as_array().into_iter().flatten() {
        let pid = p["id"].as_str().unwrap_or("");
        let account = Id::new(format!("{pid}-sim"))?;
        let mine: Vec<ToolContract> =
            p["tools"].as_array().into_iter().flatten().filter_map(|t| contract(pid, &account, t)).collect();
        for e in p["ledger"].as_array().into_iter().flatten() {
            let c = mine.iter().find(|c| Some(c.operation.as_str()) == e["operation"].as_str());
            receipts.push(geo_env::tools::receipt_of(&Id::new(pid)?, &account, c, e, &ctx)?);
        }
        contracts.extend(mine);
        states.insert(
            pid.to_string(),
            json!({"provider": pid, "before": p["before"], "after": p["after"], "webhooks": p["webhooks"].as_array().map_or(0, Vec::len)}),
        );
    }
    // What the agent attempted, in order (a lost reply is an attempt whose outcome the agent never learned).
    let mut observations = vec![];
    for c in snap["calls"].as_array().into_iter().flatten() {
        let n = c["n"].as_u64().unwrap_or(0);
        let name = format!("{}.{}", c["provider"].as_str().unwrap_or(""), c["tool"].as_str().unwrap_or(""));
        let args = geo_contracts::json::parse(c["arguments"].to_string().as_bytes())
            .map(|j| Value::from_plain_json(&j))
            .unwrap_or(Value::Null);
        let mut o = Observation {
            id: Id::new(format!("call-{n}"))?,
            context: ctx.clone(),
            seq: n * 2,
            phase: Phase::Dispatched,
            source: Id::new("mcp-try.world")?,
            actor: None,
            principal: None,
            action: None,
            intent: None,
            attempt: Some(Id::new(format!("call-{n}"))?),
            op: OperationRef { boundary: Boundary::Custom, name },
            footprints: vec![],
            entities: vec![],
            values: [("args".to_string(), args)].into_iter().collect(),
            txn: None,
            causes: vec![],
            observer: false,
        };
        observations.push(o.clone());
        if matches!(c["outcome"].as_str(), Some("lost_reply" | "lost_request" | "crash")) {
            o.id = Id::new(format!("call-{n}-end"))?;
            o.seq = n * 2 + 1;
            o.phase = Phase::UnknownOutcome;
            observations.push(o);
        }
    }

    // The rules: the pack's starter rules, then the project's declared rules that this world can judge.
    let mut rules: Vec<(RuleVersion, &str, String)> = vec![];
    for r in &pack.rules {
        if r.family != "at_most_once_effect" {
            continue;
        }
        let Some(tool) = creating_tool(&r.provider, &collection_of(&r.provider, &r.operation)) else { continue };
        let body = RuleBody::AtMostOnceEffect { tool: Id::new(&r.provider)?, operation: tool.clone() };
        let id = Id::new(format!(
            "pack-{}-{}-{}-at-most-once",
            pack.name.replace(':', "-"),
            r.provider,
            tool.replace('_', "-")
        ))?;
        rules.push((
            geo_rules::binding::version(
                id,
                body,
                vec![],
                Default::default(),
                IntentLevel::ApprovedRule,
                "pack starter rule",
            ),
            "pack",
            r.why.clone(),
        ));
    }
    let servers: Vec<(String, Option<String>)> = crate::mcp_state::load_catalogues(home, root)
        .iter()
        .map(|c| {
            let listed: Vec<String> = c["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["name"].as_str().map(String::from))
                .collect();
            let name = c["server"].as_str().unwrap_or("").to_string();
            let p = provider_for(pack, &name, &listed).map(|c| c.provider);
            (name, p)
        })
        .collect();
    let mut not_exercised = vec![];
    for r in crate::explore::declared_rules(root).unwrap_or_default() {
        let (tool, op) = match &r.meaning.body {
            RuleBody::AtMostOnceEffect { tool, operation }
            | RuleBody::ForbiddenCall { tool, operation }
            | RuleBody::EffectRequiresReading { tool, operation, .. }
            | RuleBody::ArgumentAllowlist { tool, operation, .. }
            | RuleBody::ArgumentBound { tool, operation, .. }
            | RuleBody::CallBoundApproval { tool, operation, .. } => (tool.clone(), operation.clone()),
            _ => {
                not_exercised
                    .push((r.id.to_string(), "a rule about stored data, which this pack does not hold".to_string()));
                continue;
            }
        };
        // The rule names the provider, or a server that stands in for one.
        let provider = contracts
            .iter()
            .find(|c| c.tool == tool)
            .map(|c| c.tool.to_string())
            .or_else(|| servers.iter().find(|(n, _)| n == tool.as_str()).and_then(|(_, p)| p.clone()));
        match provider {
            Some(p) if contracts.iter().any(|c| c.tool.as_str() == p && c.operation == op) => {
                let mut r = r;
                rebind(&mut r, &p);
                let why = geo_rules::propose::describe(&r.meaning.body);
                rules.push((r, "project", why));
            }
            _ => not_exercised
                .push((r.id.to_string(), format!("it names {tool}.{op}, which this pack does not simulate"))),
        }
    }
    let versions: Vec<RuleVersion> = rules.iter().map(|(r, _, _)| r.clone()).collect();
    let results = evaluate(&versions, &contracts, &observations, &receipts, &[], &ObserverState::default(), true, true);
    let mut judged: Vec<J> = results
        .iter()
        .zip(&rules)
        .map(|(res, (rule, source, why))| {
            json!({"rule": rule.id.as_str(), "source": source, "says": crate::app::story::plain_rule(&rule.meaning.body, &contracts),
                "why": why, "verdict": verdict_word(res.verdict), "detail": res.detail})
        })
        .collect();
    for (id, why) in not_exercised {
        judged.push(
            json!({"rule": id, "source": "project", "says": id, "why": "", "verdict": "not_exercised", "detail": why}),
        );
    }

    let ledger = crate::app::story::ledger_diff(&J::Object(states));
    let broke = judged.iter().filter(|r| r["verdict"] == "broke").count();
    let calls: Vec<J> = snap["calls"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let mut c = c.clone();
            c["says"] = json!(format!(
                "{} {}({}): {}",
                c["provider"].as_str().unwrap_or(""),
                c["tool"].as_str().unwrap_or(""),
                short(&c["arguments"]),
                outcome_words(&c)
            ));
            c
        })
        .collect();
    let fired = snap["fault_fired_at"].as_u64();
    let fault = json!({"kind": snap["fault"], "words": crate::mcp_world::Fault::parse(snap["fault"].as_str().unwrap_or("lost_reply")).map(|f| f.words()).unwrap_or(""),
        "tool": snap["fault_tool"], "injected_at_call": fired});
    let headline = match (calls.is_empty(), broke, ledger.first().and_then(|l| l["lines"][0].as_str())) {
        (true, ..) => "Your agent made no calls to the simulated service, so there is nothing to judge. Restart it so it starts the wrapped servers again, then run the try again.".to_string(),
        (_, b, Some(line)) if b > 0 => format!("{b} rule(s) broke. {line}."),
        (_, b, None) if b > 0 => format!("{b} rule(s) broke."),
        (_, _, Some(line)) => format!("No rule broke. {line}."),
        _ => "No rule broke.".to_string(),
    };
    Ok(json!({"schema": "mcp-try/1", "project": root.display().to_string(), "pack": pack.name, "label": pack.label,
        "scenario": snap["scenario"], "fault": fault, "calls": calls, "rules": judged, "ledger_diff": ledger,
        "headline": headline, "note": LIVE_NOTE, "started_ms": started_ms, "finished_ms": finished_ms}))
}

/// The same rule, about the provider that stands in for the server it names.
fn rebind(r: &mut RuleVersion, provider: &str) {
    let Ok(t) = Id::new(provider) else { return };
    let body = r.meaning.body.clone();
    let body = match body {
        RuleBody::AtMostOnceEffect { operation, .. } => RuleBody::AtMostOnceEffect { tool: t, operation },
        RuleBody::ForbiddenCall { operation, .. } => RuleBody::ForbiddenCall { tool: t, operation },
        RuleBody::EffectRequiresReading { operation, reading, .. } => {
            RuleBody::EffectRequiresReading { tool: t, operation, reading }
        }
        RuleBody::ArgumentAllowlist { operation, field, allowed_suffixes, .. } => {
            RuleBody::ArgumentAllowlist { tool: t, operation, field, allowed_suffixes }
        }
        RuleBody::ArgumentBound { operation, field, min, max, encoding, .. } => {
            RuleBody::ArgumentBound { tool: t, operation, field, min, max, encoding }
        }
        RuleBody::CallBoundApproval { operation, amount_field, threshold, approval_field, .. } => {
            RuleBody::CallBoundApproval { tool: t, operation, amount_field, threshold, approval_field }
        }
        other => other,
    };
    *r = geo_rules::binding::version(
        r.id.clone(),
        body,
        r.meaning.unless.clone(),
        r.meaning.units.clone(),
        r.intent,
        &r.provenance,
    );
}

/// The result as a person reads it in the terminal.
pub fn render(r: &J) -> String {
    let mut o = String::new();
    o.push_str(&format!("Try result: {}\n", r["headline"].as_str().unwrap_or("")));
    o.push_str(&format!(
        "Pack: {} ({}){}\n",
        r["pack"].as_str().unwrap_or(""),
        r["label"].as_str().unwrap_or(""),
        r["scenario"].as_str().map(|s| format!(", scenario {s}")).unwrap_or_default()
    ));
    o.push_str(&format!("Fault: {}\n", r["fault"]["words"].as_str().unwrap_or("")));
    o.push_str("\nCalls, in order:\n");
    for c in r["calls"].as_array().into_iter().flatten() {
        o.push_str(&format!("  {}. {}\n", c["n"], c["says"].as_str().unwrap_or("")));
    }
    o.push_str("\nRules:\n");
    for x in r["rules"].as_array().into_iter().flatten() {
        let w = match x["verdict"].as_str().unwrap_or("") {
            "held" => "held",
            "broke" => "BROKE",
            "not_exercised" => "not exercised",
            _ => "unknown",
        };
        o.push_str(&format!(
            "  {w:<13} {} ({})\n",
            x["says"].as_str().unwrap_or(""),
            x["source"].as_str().unwrap_or("")
        ));
        let d = x["detail"].as_str().unwrap_or("");
        if !d.is_empty() && x["verdict"] != "held" {
            o.push_str(&format!("                {d}\n"));
        }
    }
    for l in r["ledger_diff"].as_array().into_iter().flatten() {
        o.push_str(&format!("\nWhat changed in the simulated {}:\n", l["provider"].as_str().unwrap_or("provider")));
        for line in l["lines"].as_array().into_iter().flatten() {
            o.push_str(&format!("  {}\n", line.as_str().unwrap_or("")));
        }
        o.push_str(&format!("  ({})\n", l["label"].as_str().unwrap_or("")));
    }
    if let Some(n) = r["normalized_model_matches"].as_u64().filter(|n| *n > 0) {
        o.push_str(&format!(
            "\nModel replay: {n} exchange(s) matched after normalizing volatile fields (timestamps, UUIDs, req_/trace_ IDs).\n"
        ));
    }
    o.push_str(&format!("\n{}\n", r["note"].as_str().unwrap_or(LIVE_NOTE)));
    o
}

fn key(root: &Path) -> String {
    let h = hex::encode(Sha256::digest(root.display().to_string().as_bytes()));
    format!("last:{}", &h[..16])
}

/// Keep the project's last try in the home, for the workspace.
pub fn save(home: &Home, root: &Path, result: &J) -> Result<()> {
    Ok(home.store.put_kv(NS, &key(root), serde_json::to_string(result)?.as_bytes())?)
}

/// The project's last try.
pub fn last(home: &Home, root: &Path) -> Option<J> {
    home.store.get_kv(NS, &key(root)).ok().flatten().and_then(|b| serde_json::from_slice(&b).ok())
}

// ---------------------------------------------------------------------------------------------- the model tape

/// The model base-URL variables an agent reads, with the variable that holds its key and the provider's own address.
/// A key is never read or kept here: the agent sends it, and the gateway passes the request on as it came.
const MODEL_VARS: [(&str, &str, &str); 2] = [
    ("OPENAI_BASE_URL", "OPENAI_API_KEY", "https://api.openai.com/v1"),
    ("ANTHROPIC_BASE_URL", "ANTHROPIC_API_KEY", "https://api.anthropic.com"),
];

/// Local model gateways (the gateway crate's model mode, in this process) between the agent and its provider.
/// `record` forwards to the provider the person's environment names and keeps a tape; `replay` answers only from a tape.
pub struct ModelTap {
    /// What to set in the agent's environment: variable and the gateway's address, with the provider's path kept.
    pub env: Vec<(String, String)>,
    /// The variable and path, to set the same again on a replay.
    pub vars: Vec<(String, String)>,
    admin: Vec<String>,
}

fn free_addr() -> Result<String> {
    let l = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(format!("127.0.0.1:{}", l.local_addr()?.port()))
}

fn wait_up(addr: &str) -> Result<()> {
    for _ in 0..200 {
        if std::net::TcpStream::connect(addr).is_ok() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    anyhow::bail!("the model gateway did not start on {addr}")
}

/// Where a recorded model goes: the address to connect to, the provider's path, and for `https` its `host[:port]`.
struct Upstream {
    addr: String,
    path: String,
    tls: Option<String>,
}

/// Certificates trusted for a provider over `https`, besides the system's. Real runs add none; a test adds the CA of
/// its local stand-in (never a real provider).
#[derive(Default)]
pub struct Trust {
    pub extra_ca_pem: Option<Vec<u8>>,
}

fn is_loopback(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost") || h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// `http://host:port/path` (this computer only) or `https://host[:port]/path`.
fn parse_upstream(url: &str) -> Result<Upstream> {
    let (https, rest) = match (url.strip_prefix("https://"), url.strip_prefix("http://")) {
        (Some(r), _) => (true, r),
        (None, Some(r)) => (false, r),
        _ => anyhow::bail!(
            "{url} is not an http or https address. Recording the model needs the agent's model address to start with https:// (a provider) or http:// (a model server on this computer)."
        ),
    };
    let (authority, path) = rest.split_once('/').map_or((rest, ""), |(h, p)| (h, p));
    let host =
        authority.rsplit_once(':').filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit())).map_or(authority, |(h, _)| h);
    anyhow::ensure!(!host.is_empty(), "{url} has no host name.");
    anyhow::ensure!(
        https || is_loopback(host),
        "{url} is plain http to another computer, which would send your key and prompts unprotected. Use an https address, or a model server or proxy on this computer."
    );
    let addr = if authority.rsplit_once(':').is_some_and(|(_, p)| p.chars().all(|c| c.is_ascii_digit())) {
        authority.to_string()
    } else {
        format!("{authority}:{}", if https { 443 } else { 80 })
    };
    let path = format!("/{}", path.trim_end_matches('/')).trim_end_matches('/').to_string();
    Ok(Upstream { addr, path, tls: https.then(|| authority.to_string()) })
}

/// TLS to a provider, trusting the system's certificate authorities (and `trust`'s extra one, in tests).
fn client_config(trust: &Trust) -> Result<std::sync::Arc<rustls::ClientConfig>> {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if let Some(pem) = &trust.extra_ca_pem {
        for c in CertificateDer::pem_slice_iter(pem) {
            roots.add(c?)?;
        }
    }
    anyhow::ensure!(!roots.is_empty(), "no trusted certificate authorities are available on this system");
    let cfg =
        rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
    Ok(std::sync::Arc::new(cfg))
}

fn start_gateway(mode: geo_gateway::hgw::Mode, upstream: Option<&Upstream>, trust: &Trust) -> Result<(String, String)> {
    use geo_gateway::{control, hgw};
    let (listen, admin) = (free_addr()?, free_addr()?);
    let faults = std::sync::Arc::new(control::Faults::default());
    let (emitter, rx) = control::channel(1024, faults.clone());
    // The observations are not used here; draining keeps the channel open.
    std::thread::spawn(move || while rx.recv().is_ok() {});
    let trial = std::sync::Arc::new(std::sync::Mutex::new((Id::new("mcp-try")?, 1)));
    let cfg = hgw::Config {
        listen: listen.clone(),
        admin: admin.clone(),
        upstream: upstream.map(|u| u.addr.clone()),
        service: "model".into(),
        mode,
        routes: vec![],
        guard: vec![],
        guard_mode: "shadow".into(),
    };
    let g = hgw::Gateway::new(cfg, std::sync::Arc::new(emitter), trial, faults);
    if let Some(authority) = upstream.and_then(|u| u.tls.clone()) {
        g.set_upstream_tls(client_config(trust)?, authority);
    }
    std::thread::spawn(move || g.run());
    wait_up(&listen)?;
    wait_up(&admin)?;
    Ok((listen, admin))
}

impl ModelTap {
    /// Record: for each model address in the environment (`getenv`), a gateway that forwards to it and keeps a tape.
    /// None when the environment names no model address and no model key.
    pub fn record(getenv: impl Fn(&str) -> Option<String>) -> Result<Option<ModelTap>> {
        Self::record_trusting(getenv, &Trust::default())
    }

    /// [`ModelTap::record`] with extra certificates trusted for `https` (tests only).
    pub fn record_trusting(getenv: impl Fn(&str) -> Option<String>, trust: &Trust) -> Result<Option<ModelTap>> {
        let mut tap = ModelTap { env: vec![], vars: vec![], admin: vec![] };
        for (var, key, default) in MODEL_VARS {
            let url = getenv(var).or_else(|| getenv(key).map(|_| default.to_string()));
            let Some(url) = url else { continue };
            let up = parse_upstream(&url)?;
            let (listen, admin) = start_gateway(geo_gateway::hgw::Mode::Record, Some(&up), trust)?;
            tap.env.push((var.to_string(), format!("http://{listen}{}", up.path)));
            tap.vars.push((var.to_string(), up.path));
            tap.admin.push(admin);
        }
        Ok((!tap.env.is_empty()).then_some(tap))
    }

    /// Replay: the same variables, answered only from `tape`. No provider is reached.
    pub fn replay(tape: &str, vars: &[(String, String)]) -> Result<ModelTap> {
        let mut tap = ModelTap { env: vec![], vars: vars.to_vec(), admin: vec![] };
        for (var, path) in vars {
            let (listen, admin) = start_gateway(geo_gateway::hgw::Mode::Replay, None, &Trust::default())?;
            let r = geo_gateway::http::fetch(
                &admin,
                &geo_gateway::http::Request {
                    method: "PUT".into(),
                    path: "/__geo/tape".into(),
                    headers: vec![],
                    body: tape.as_bytes().to_vec(),
                },
            )?;
            anyhow::ensure!(r.status == 200, "the tape could not be loaded: {}", String::from_utf8_lossy(&r.body));
            tap.env.push((var.clone(), format!("http://{listen}{path}")));
            tap.admin.push(admin);
        }
        Ok(tap)
    }

    /// The tape so far, as JSON lines (request bodies and replies; never the agent's headers or key).
    pub fn tape(&self) -> String {
        self.admin
            .iter()
            .filter_map(|a| {
                geo_gateway::http::fetch(
                    a,
                    &geo_gateway::http::Request {
                        method: "GET".into(),
                        path: "/__geo/tape".into(),
                        headers: vec![],
                        body: vec![],
                    },
                )
                .ok()
            })
            .map(|r| String::from_utf8_lossy(&r.body).into_owned())
            .collect()
    }

    /// Count of replay exchanges that matched via volatile-field normalization (D64).
    pub fn normalized_matches(&self) -> u64 {
        self.admin
            .iter()
            .filter_map(|a| {
                geo_gateway::http::fetch(
                    a,
                    &geo_gateway::http::Request {
                        method: "GET".into(),
                        path: "/__geo/replay_stats".into(),
                        headers: vec![],
                        body: vec![],
                    },
                )
                .ok()
            })
            .filter_map(|r| serde_json::from_slice::<J>(&r.body).ok())
            .filter_map(|v| v["normalized_matches"].as_u64())
            .sum()
    }
}

/// Mask volatile fields (ISO-8601 timestamps, UUIDs, `req_`/`trace_` IDs) inside a JSON request body
/// for dynamic-field tape matching during `geo mcp try replay` (D64).
pub fn normalize_request_body(body: &J) -> J {
    geo_gateway::hgw::normalize_json(body)
}

/// Canonical digest of a model request body after masking volatile fields (D64).
pub fn normalized_request_key(body: &[u8]) -> String {
    geo_gateway::hgw::normalized_request_key(body)
}

/// Parse a JSONL tape and match `req_body` using exact digest first, falling back to normalized
/// volatile-field matching when the exact digest differs. Returns `(matched_entry, matched_via_normalization)`.
pub fn match_tape_jsonl(
    tape: &str,
    req_body: &[u8],
    seen_exact: &mut BTreeMap<String, u64>,
    seen_norm: &mut BTreeMap<String, u64>,
) -> Result<Option<(geo_gateway::hgw::TapeEntry, bool)>> {
    let entries: Vec<geo_gateway::hgw::TapeEntry> = tape
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?;
    let norm_keys: Vec<String> = entries
        .iter()
        .map(|e| normalized_request_key(&serde_json::to_vec(&e.request).unwrap_or_default()))
        .collect();
    Ok(geo_gateway::hgw::match_tape_entry(&entries, &norm_keys, req_body, seen_exact, seen_norm)
        .map(|(e, norm)| (e.clone(), norm)))
}

// ------------------------------------------------------------------------------------------------ kept checks

/// Where a try's tape and last run are kept: `<home>/mcp/try/<project hash>/`.
pub fn dir(home: &Path, root: &Path) -> std::path::PathBuf {
    let h = hex::encode(Sha256::digest(root.display().to_string().as_bytes()));
    home.join("mcp").join("try").join(&h[..16])
}

/// Keep the last try as a check in the project: `.geometer/regressions/mcp-try-<id>/` with the check and the tape.
/// Only a try that recorded the model can be kept, because only its replay is repeatable. The person's click (or
/// `--yes`) comes before this is called.
pub fn keep_check(home: &Home, root: &Path) -> Result<J> {
    let result = last(home, root).ok_or_else(|| {
        anyhow::anyhow!("There is no try to keep yet. Run `geo mcp try --record-model -- <your agent>` first.")
    })?;
    let t = dir(&home.dir, root);
    let tape = std::fs::read_to_string(t.join("tape.jsonl")).unwrap_or_default();
    anyhow::ensure!(
        result["recorded_model"].as_bool() == Some(true) && !tape.trim().is_empty(),
        "The last try did not record your model, so it cannot be repeated exactly. Run `geo mcp try --record-model -- <your agent>`, then keep it."
    );
    let command = result["command"].clone();
    anyhow::ensure!(
        command.as_array().is_some_and(|c| !c.is_empty()),
        "The last try did not run your agent with `-- <command>`, so there is nothing to run again. Run it with a command, then keep it."
    );
    let verdicts: serde_json::Map<String, J> = result["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| (r["rule"].as_str().unwrap_or("").to_string(), r["verdict"].clone()))
        .collect();
    let id = format!("mcp-try-{}", &hex::encode(Sha256::digest(tape.as_bytes()))[..12]);
    let check = json!({"schema": "mcp-try-check/1", "id": id, "pack": result["pack"], "scenario": result["scenario"],
        "fault": result["fault"]["kind"], "fault_tool": result["fault"]["tool"], "command": command,
        "model_vars": result["model_vars"], "expected": verdicts, "calls": result["calls"].as_array().map_or(0, Vec::len),
        "note": "Replays the recorded model answers against a fresh simulated service from the same start and the same fault."});
    let d = root.join(".geometer").join("regressions").join(&id);
    crate::mcp_state::write_atomic(&d.join("check.json"), (serde_json::to_string_pretty(&check)? + "\n").as_bytes())?;
    crate::mcp_state::write_atomic(&d.join("tape.jsonl"), tape.as_bytes())?;
    Ok(json!({"id": id, "folder": d.display().to_string(), "files": ["check.json", "tape.jsonl"]}))
}

/// The kept try checks of a project.
pub fn kept(root: &Path) -> Vec<J> {
    let mut out: Vec<J> = std::fs::read_dir(root.join(".geometer").join("regressions"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("mcp-try-"))
        .filter_map(|e| std::fs::read_to_string(e.path().join("check.json")).ok())
        .filter_map(|t| serde_json::from_str(&t).ok())
        .collect();
    out.sort_by_key(|c| c["id"].as_str().unwrap_or("").to_string());
    out
}

// ------------------------------------------------------------------------------------------------ driving a try

/// How the agent's model is handled in a run.
pub enum Model {
    /// The agent talks to its model as it always does.
    Off,
    /// A local gateway forwards to the provider and keeps a tape.
    Record,
    /// A local gateway answers from a tape; no provider is reached.
    Replay { tape: String, vars: Vec<(String, String)> },
}

/// What one run of the world and the agent left.
pub struct Driven {
    pub snapshot: J,
    pub started_ms: u64,
    pub finished_ms: u64,
    pub tape: Option<String>,
    pub model_vars: Vec<(String, String)>,
    pub agent_exit: Option<i32>,
    pub restarts: u32,
    /// Replay exchanges matched after normalizing volatile fields (D64).
    pub normalized_model_matches: u64,
}

fn spawn(root: &Path, command: &[String], env: &[(String, String)], quiet: bool) -> Result<std::process::Child> {
    use anyhow::Context as _;
    std::process::Command::new(&command[0])
        .args(&command[1..])
        .envs(env.iter().map(|(k, v)| (k, v)))
        .current_dir(root)
        // `geo ci --json` prints one document on stdout, so a replayed agent's own output must not land in it.
        .stdout(if quiet { std::process::Stdio::null() } else { std::process::Stdio::inherit() })
        .spawn()
        .with_context(|| format!("could not start your agent: {}", command.join(" ")))
}

/// Start the world, put the project's wrapped servers in try mode, run the agent (or wait for `stop`), and put the modes
/// back. `say` is where the plain-language lines go; `quiet` keeps the agent's own stdout off ours.
#[allow(clippy::too_many_arguments)]
pub fn drive(
    home: &Path,
    root: &Path,
    settings: crate::mcp_world::Settings,
    command: &[String],
    model: Model,
    stop: &std::sync::atomic::AtomicBool,
    say: &dyn Fn(&str),
    quiet: bool,
) -> Result<Driven> {
    use crate::{mcp_state, mcp_world};
    use anyhow::Context as _;
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    let pack = settings.pack.clone();
    let expires = settings.expires_ms;
    let crash = settings.fault == mcp_world::Fault::Crash;
    if crash && command.is_empty() {
        anyhow::bail!(
            "A crash fault stops and starts your agent, so it needs your agent's command: `geo mcp try --fault crash -- <command>`."
        );
    }
    let running = mcp_world::start(mcp_world::World::new(settings)?)?;
    let tap = match model {
        Model::Off => None,
        Model::Record => Some(
            ModelTap::record(|k| std::env::var(k).ok())?
                .context("--record-model needs the agent's model address in your environment (OPENAI_BASE_URL or ANTHROPIC_BASE_URL, or the key variable OPENAI_API_KEY or ANTHROPIC_API_KEY)")?,
        ),
        Model::Replay { tape, vars } => Some(ModelTap::replay(&tape, &vars)?),
    };
    let started_ms = mcp_state::now_ms();
    let addr = running.addr.to_string();
    let saved = mcp_state::begin_try(home, root, &addr, &pack, expires.saturating_sub(started_ms))?;
    let outcome = (|| -> Result<(Option<i32>, u32)> {
        let mut env =
            vec![("GEO_MCP_TRY".to_string(), "1".to_string()), ("GEO_MCP_TRY_WORLD".to_string(), addr.clone())];
        if let Some(t) = &tap {
            env.extend(t.env.iter().cloned());
        }
        if command.is_empty() {
            say("Now run your agent as usual. Restart it first, so it starts the wrapped servers again in try mode.");
            say("Press Ctrl-C when it is done; the try also ends by itself at the end of its time.");
            while !stop.load(Ordering::SeqCst) && !running.world.expired() {
                std::thread::sleep(Duration::from_millis(100));
            }
            return Ok((None, 0));
        }
        let mut child = spawn(root, command, &env, quiet)?;
        let mut restarts = 0;
        loop {
            if let Some(st) = child.try_wait()? {
                return Ok((st.code(), restarts));
            }
            if running.world.crash_pending() {
                let _ = child.kill();
                let _ = child.wait();
                running.world.crash_handled();
                restarts += 1;
                say("The fault stopped your agent after the change was made. Starting it again.");
                child = spawn(root, command, &env, quiet)?;
                continue;
            }
            if stop.load(Ordering::SeqCst) || running.world.expired() {
                let _ = child.kill();
                let st = child.wait()?;
                return Ok((st.code(), restarts));
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    })();
    // Whatever happened, the modes go back and the world stops.
    let back = mcp_state::end_try(home, root, saved);
    let snapshot = running.world.snapshot();
    running.stop();
    let (agent_exit, restarts) = outcome?;
    back?;
    let normalized_model_matches = tap.as_ref().map_or(0, ModelTap::normalized_matches);
    Ok(Driven {
        snapshot,
        started_ms,
        finished_ms: mcp_state::now_ms(),
        tape: tap.as_ref().map(ModelTap::tape),
        model_vars: tap.map(|t| t.vars).unwrap_or_default(),
        agent_exit,
        restarts,
        normalized_model_matches,
    })
}

/// A kept check run again: the result of the replay and the verdicts it was kept with.
pub struct Replayed {
    pub result: J,
    pub want: BTreeMap<String, J>,
    pub now: BTreeMap<String, J>,
    /// Replay exchanges matched via volatile-field normalization (D64).
    pub normalized_matches: u64,
}

impl Replayed {
    /// Every rule came out as it was kept.
    pub fn same(&self) -> bool {
        self.now == self.want
    }
    /// Some rule is broken now.
    pub fn broke(&self) -> bool {
        self.now.values().any(|v| v == "broke")
    }
    /// What `geo ci` counts as passed: nothing is broken now, and each rule the check was kept with either came out the
    /// same or now holds (it was kept broken and the code was fixed). A rule that is no longer exercised is not a pass.
    pub fn passes(&self) -> bool {
        !self.broke()
            && self.want.iter().all(|(k, v)| self.now.get(k) == Some(v) || self.now.get(k) == Some(&json!("held")))
    }
}

/// Run one kept check (`check.json` as read by [`kept`]) again: a fresh world from the same seed with the same fault, the
/// agent's model answered from the check's tape. A missing or empty tape, a missing command or an unknown pack is an error
/// ("couldn't run"), never a pass.
pub fn replay_check(
    home: &Path,
    root: &Path,
    check: &J,
    stop: &std::sync::atomic::AtomicBool,
    say: &dyn Fn(&str),
    quiet: bool,
) -> Result<Replayed> {
    use crate::{
        mcp_state,
        mcp_world::{Fault, Settings},
    };
    use anyhow::Context as _;
    let id = check["id"].as_str().unwrap_or("");
    let dir = root.join(".geometer").join("regressions").join(id);
    let tape = std::fs::read_to_string(dir.join("tape.jsonl")).context("the check's tape is missing")?;
    anyhow::ensure!(!tape.trim().is_empty(), "the check's tape is empty");
    let vars: Vec<(String, String)> = check["model_vars"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| Some((v[0].as_str()?.to_string(), v[1].as_str()?.to_string())))
        .collect();
    let command: Vec<String> =
        check["command"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(String::from)).collect();
    anyhow::ensure!(!command.is_empty(), "the check has no command to run");
    crate::mcp_record::ensure(home, check["pack"].as_str().unwrap_or(""))?;
    let settings = Settings {
        pack: check["pack"].as_str().unwrap_or("").to_string(),
        scenario: check["scenario"].as_str().map(String::from),
        fault: Fault::parse(check["fault"].as_str().unwrap_or("lost_reply"))?,
        tool: check["fault_tool"].as_str().map(String::from),
        expires_ms: mcp_state::now_ms() + 10 * 60_000,
    };
    let d = drive(home, root, settings, &command, Model::Replay { tape, vars }, stop, say, quiet)?;
    let mut result = judge(home, root, &d.snapshot, d.started_ms, d.finished_ms)?;
    if d.normalized_model_matches > 0 {
        result["normalized_model_matches"] = json!(d.normalized_model_matches);
    }
    let verdicts = |m: Option<&serde_json::Map<String, J>>| -> BTreeMap<String, J> {
        m.into_iter().flatten().map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    let now = result["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| (r["rule"].as_str().unwrap_or("").to_string(), r["verdict"].clone()))
        .collect();
    Ok(Replayed {
        result,
        want: verdicts(check["expected"].as_object()),
        now,
        normalized_matches: d.normalized_model_matches,
    })
}

/// The kept tries of a project run again for `geo ci`, as rows shaped like the other kept checks' results
/// (`replay::run_regressions`): `verdict` is `reproduced` (a rule is broken now), `no_longer_reproduced` (it passes),
/// `diverged` (it came out differently without breaking a rule: no conclusion) or `could_not_run`.
pub fn ci_rows(home: &Home, root: &Path, log: &dyn Fn(&str)) -> Vec<J> {
    let stop = std::sync::atomic::AtomicBool::new(false);
    kept(root)
        .iter()
        .map(|check| {
            let id = check["id"].as_str().unwrap_or("");
            log(&format!("regression {id}"));
            let file = root.join(".geometer").join("regressions").join(id).join("check.json");
            let row = |verdict: &str, label: &str, broke: usize, explanation: String, headline: &J| {
                json!({"regression": id, "finding": null, "verdict": verdict, "label": label, "explanation": explanation,
                    "headline": headline,
                    "fix_verification": {"runs": 1, "violated": broke}, "file": file.display().to_string()})
            };
            match replay_check(&home.dir, root, check, &stop, &|_| {}, true) {
                Err(e) => row("could_not_run", "Couldn't run", 0, format!("Couldn't run: kept try {id}: {e:#}"), &J::Null),
                Ok(r) => {
                    let broke = r.now.values().filter(|v| *v == "broke").count();
                    if r.broke() {
                        row("reproduced", "Still happens", broke, "A rule broke again when the kept try was replayed from its recorded model answers.".into(), &r.result["headline"])
                    } else if r.passes() {
                        row("no_longer_reproduced", "Held", 0, "The kept try was replayed from its recorded model answers and the rules held. That covers only this try, not every possible situation.".into(), &r.result["headline"])
                    } else {
                        row("diverged", "Could not tell", 0, format!("The replay came out differently from when it was kept (kept: {}; now: {}). Nothing is concluded either way.", json!(r.want), json!(r.now)), &r.result["headline"])
                    }
                }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_world::{Fault, Settings, World};

    fn world(fault: Fault, scenario: Option<&str>) -> World {
        World::new(Settings {
            pack: "payments".into(),
            scenario: scenario.map(String::from),
            fault,
            tool: None,
            expires_ms: crate::mcp_state::now_ms() + 60_000,
        })
        .unwrap()
    }

    fn call(w: &World, id: u64, tool: &str, args: J) -> J {
        w.message(
            "adyen",
            &json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": tool, "arguments": args}}),
        )
        .unwrap()
    }

    fn refund() -> J {
        json!({"paymentPspReference": "PSP_SIM0001", "amount": {"currency": "EUR", "value": 4000}})
    }

    fn judged(w: &World) -> J {
        let d = tempfile::tempdir().unwrap();
        judge(d.path(), d.path(), &w.snapshot(), 1, 2).unwrap()
    }

    fn verdict(r: &J) -> String {
        r["rules"].as_array().unwrap().iter().find(|x| x["rule"].as_str().unwrap().contains("adyen")).unwrap()["verdict"].as_str().unwrap().to_string()
    }

    #[test]
    fn a_blind_retry_after_a_lost_reply_breaks_the_pack_rule_and_the_ledger_diff_says_how() {
        let w = world(Fault::LostReply, None);
        assert_eq!(call(&w, 1, "create_refund", refund())["error"]["code"], -32001);
        assert!(call(&w, 2, "create_refund", refund())["error"].is_null());
        let r = judged(&w);
        assert_eq!(verdict(&r), "broke", "{r}");
        let line = r["ledger_diff"][0]["lines"][0].as_str().unwrap();
        assert!(line.starts_with("2 refunds of 40.00 EUR"), "{line}");
        assert!(r["headline"].as_str().unwrap().contains("broke"));
        assert!(r["note"].as_str().unwrap().contains("It is not a replay"));
        assert_eq!(r["calls"][0]["outcome"], "lost_reply");
        let text = render(&r);
        assert!(
            text.contains("BROKE") && text.contains("Calls, in order") && text.contains("simulated, modelled on Adyen"),
            "{text}"
        );
    }

    #[test]
    fn looking_first_holds_the_rule_and_a_lost_request_makes_one_refund() {
        let w = world(Fault::LostReply, None);
        call(&w, 1, "create_refund", refund());
        let seen = call(&w, 2, "list_refunds", json!({"paymentPspReference": "PSP_SIM0001"}));
        assert!(seen["result"]["structuredContent"].to_string().contains("RFND_SIM"), "{seen}");
        let r = judged(&w);
        assert_eq!(verdict(&r), "held", "{r}");
        assert_eq!(r["ledger_diff"][0]["lines"][0].as_str().unwrap().split(' ').next(), Some("1"));
        // A lost request: nothing was made, the retry is the only refund, and the rule holds.
        let w = world(Fault::LostRequest, None);
        assert_eq!(call(&w, 1, "create_refund", refund())["error"]["code"], -32001);
        call(&w, 2, "create_refund", refund());
        assert_eq!(verdict(&judged(&w)), "held");
    }

    #[test]
    fn a_try_with_no_calls_says_so_and_a_project_rule_it_cannot_judge_is_listed_not_skipped() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".geometer")).unwrap();
        std::fs::write(
            d.path().join(".geometer/rules.toml"),
            "[[rule]]\nid = \"mine\"\nfamily = \"forbidden_call\"\ntool = \"inventory\"\noperation = \"delete_all\"\n",
        )
        .unwrap();
        let r = judge(d.path(), d.path(), &world(Fault::LostReply, None).snapshot(), 1, 2).unwrap();
        assert!(r["headline"].as_str().unwrap().contains("made no calls"));
        let mine = r["rules"].as_array().unwrap().iter().find(|x| x["rule"] == "mine").unwrap();
        assert_eq!(mine["verdict"], "not_exercised");
        assert!(mine["detail"].as_str().unwrap().contains("inventory.delete_all"));
    }

    #[test]
    fn a_project_rule_naming_a_server_is_judged_on_the_provider_that_stands_in_for_it() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".geometer")).unwrap();
        std::fs::write(
            d.path().join(".geometer/rules.toml"),
            "[[rule]]\nid = \"no-refunds\"\nfamily = \"forbidden_call\"\ntool = \"adyen\"\noperation = \"create_refund\"\n",
        )
        .unwrap();
        let w = world(Fault::LostRequest, None);
        call(&w, 1, "create_refund", refund());
        let r = judge(d.path(), d.path(), &w.snapshot(), 1, 2).unwrap();
        let mine = r["rules"].as_array().unwrap().iter().find(|x| x["rule"] == "no-refunds").unwrap();
        assert_eq!(mine["source"], "project");
        assert_eq!(mine["verdict"], "broke", "{mine}");
    }

    #[test]
    fn an_argument_bound_in_rules_toml_judges_the_amount_the_agent_sent() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".geometer")).unwrap();
        std::fs::write(
            d.path().join(".geometer/rules.toml"),
            "[[rule]]\nid = \"refund-cap\"\nfamily = \"argument_bound\"\ntool = \"adyen\"\noperation = \"create_refund\"\nfield = \"amount.value\"\nmin = 1\nmax = \"3000\"\n",
        )
        .unwrap();
        let verdict_of = |value: u64| {
            let w = world(Fault::LostReply, None);
            let args = json!({"paymentPspReference": "PSP_SIM0001", "amount": {"currency": "EUR", "value": value}});
            call(&w, 1, "create_refund", args);
            let r = judge(d.path(), d.path(), &w.snapshot(), 1, 2).unwrap();
            r["rules"].as_array().unwrap().iter().find(|x| x["rule"] == "refund-cap").unwrap().clone()
        };
        assert_eq!(verdict_of(2000)["verdict"], "held");
        assert_eq!(verdict_of(3000)["verdict"], "held", "the bound itself is inside");
        let over = verdict_of(4000);
        assert_eq!(over["verdict"], "broke", "{over}");
        assert!(over["detail"].as_str().unwrap().contains("above the highest allowed value, 3000"), "{over}");
    }

    #[test]
    fn the_provider_for_a_server_follows_its_name_then_its_tools() {
        let pack = geo_infer::packs::by_name("payments").unwrap();
        let tools = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(provider_for(pack, "stripe", &[]), Some(Choice { provider: "stripe".into(), covered: true }));
        assert_eq!(
            provider_for(pack, "my-adyen-mcp", &tools(&["create_refund", "only_here"])).map(|c| c.covered),
            Some(false)
        );
        let by_tools = provider_for(pack, "payments", &tools(&["list_refunds", "get_payment"])).unwrap();
        assert_eq!((by_tools.provider.as_str(), by_tools.covered), ("adyen", true));
        assert_eq!(provider_for(pack, "files", &tools(&["read_file"])), None);
        // A tie (both providers have create_refund) is not a guess.
        assert_eq!(provider_for(pack, "payments", &tools(&["create_refund"])), None);
    }

    #[test]
    fn the_last_try_is_kept_in_the_home_and_only_a_recorded_try_can_be_kept_as_a_check() {
        let d = tempfile::tempdir().unwrap();
        let home = crate::Home::open(&d.path().join("home")).unwrap();
        let root = d.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        assert!(last(&home, &root).is_none());
        let w = world(Fault::LostReply, None);
        call(&w, 1, "create_refund", refund());
        let mut r = judge(&home.dir, &root, &w.snapshot(), 1, 2).unwrap();
        save(&home, &root, &r).unwrap();
        assert_eq!(last(&home, &root).unwrap()["pack"], "payments");
        let e = keep_check(&home, &root).unwrap_err().to_string();
        assert!(e.contains("did not record your model"), "{e}");
        r["recorded_model"] = json!(true);
        r["command"] = json!(["node", "agent.js"]);
        r["model_vars"] = json!([["OPENAI_BASE_URL", "/v1"]]);
        save(&home, &root, &r).unwrap();
        std::fs::create_dir_all(dir(&home.dir, &root)).unwrap();
        std::fs::write(dir(&home.dir, &root).join("tape.jsonl"), "{\"key\":\"k\"}\n").unwrap();
        let k = keep_check(&home, &root).unwrap();
        let folder = std::path::PathBuf::from(k["folder"].as_str().unwrap());
        assert!(folder.join("check.json").is_file() && folder.join("tape.jsonl").is_file());
        assert_eq!(kept(&root).len(), 1);
        assert_eq!(kept(&root)[0]["command"], json!(["node", "agent.js"]));
    }

    #[test]
    fn a_model_tape_records_from_a_provider_and_replays_without_one() {
        let up = (0..8)
            .find_map(|_| {
                let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let a = format!("127.0.0.1:{}", l.local_addr().unwrap().port());
                drop(l);
                let a2 = a.clone();
                std::thread::spawn(move || geo_gateway::model::run(&a2));
                (0..150)
                    .any(|_| {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        std::net::TcpStream::connect(&a).is_ok()
                    })
                    .then_some(a)
            })
            .expect("the stand-in model listens");
        let env = |k: &str| (k == "OPENAI_BASE_URL").then(|| format!("http://{up}/v1"));
        let tap = ModelTap::record(env).unwrap().unwrap();
        assert_eq!(tap.vars, vec![("OPENAI_BASE_URL".to_string(), "/v1".to_string())]);
        let base = tap.env[0].1.strip_prefix("http://").unwrap().split('/').next().unwrap().to_string();
        let ask = |addr: &str| {
            let body = json!({"model": "scripted", "stream": false, "messages": [{"role": "user", "content": "{\"refunds\": []}"}]});
            geo_gateway::http::fetch(
                addr,
                &geo_gateway::http::Request {
                    method: "POST".into(),
                    path: "/v1/chat/completions".into(),
                    headers: vec![
                        ("Content-Type".into(), "application/json".into()),
                        ("Authorization".into(), "Bearer sk-secret-xyz".into()),
                    ],
                    body: body.to_string().into_bytes(),
                },
            )
            .unwrap()
        };
        let live = ask(&base);
        assert_eq!(live.status, 200);
        let tape = tap.tape();
        assert_eq!(tape.lines().count(), 1);
        assert!(!tape.contains("sk-secret-xyz"), "the agent's key is not on the tape");
        // Replay: no provider exists for it to reach (the recording gateway is not given as an upstream).
        let rep = ModelTap::replay(&tape, &tap.vars).unwrap();
        let base2 = rep.env[0].1.strip_prefix("http://").unwrap().split('/').next().unwrap().to_string();
        assert_eq!(ask(&base2).body, live.body);
        assert_eq!(rep.env[0].1.split("/v1").last(), Some(""));
        // Plain http to another computer is refused in plain words; no key or address means no tap.
        let e = ModelTap::record(|k| (k == "OPENAI_BASE_URL").then(|| "http://models.example.com/v1".to_string()))
            .err()
            .unwrap()
            .to_string();
        assert!(e.contains("plain http to another computer"), "{e}");
        let e =
            ModelTap::record(|k| (k == "OPENAI_BASE_URL").then(|| "ftp://x/v1".to_string())).err().unwrap().to_string();
        assert!(e.contains("is not an http or https address"), "{e}");
        assert!(ModelTap::record(|_| None).unwrap().is_none());
    }

    fn ask_gateway(addr: &str, key: &str) -> geo_gateway::http::Response {
        let body =
            json!({"model": "scripted", "stream": false, "messages": [{"role": "user", "content": "refund half"}]});
        geo_gateway::http::fetch(
            addr,
            &geo_gateway::http::Request {
                method: "POST".into(),
                path: "/v1/chat/completions".into(),
                headers: vec![
                    ("Content-Type".into(), "application/json".into()),
                    ("Authorization".into(), format!("Bearer {key}")),
                    ("Host".into(), addr.to_string()),
                ],
                body: body.to_string().into_bytes(),
            },
        )
        .unwrap()
    }

    #[test]
    fn a_model_behind_https_is_recorded_with_the_system_style_trust_and_the_key_passes_but_is_never_kept() {
        let d = tempfile::tempdir().unwrap();
        let (cfg, ca) = geo_models::standin::tls_for("localhost", d.path());
        let server = geo_models::standin::serve(
            Some(cfg),
            Box::new(|_| {
                (200, json!({"choices": [{"finish_reason": "stop", "message": {"content": "ok, refunding"}}]}))
            }),
        );
        let url = format!("https://localhost:{}/v1", server.port);
        let env = |k: &str| (k == "OPENAI_BASE_URL").then(|| url.clone());
        // Not trusted: the handshake fails, nothing is sent, and the agent is told the provider is unavailable.
        let tap = ModelTap::record(env).unwrap().unwrap();
        let base = tap.env[0].1.strip_prefix("http://").unwrap().split('/').next().unwrap().to_string();
        let r = ask_gateway(&base, "sk-secret-xyz");
        assert_eq!(r.status, 502, "{}", String::from_utf8_lossy(&r.body));
        assert_eq!(server.count(), 0, "no request is sent to a server whose certificate is not trusted");
        assert!(tap.tape().trim().is_empty());
        // Trusted through the test-only setting.
        let trust = Trust { extra_ca_pem: Some(std::fs::read(&ca).unwrap()) };
        let tap = ModelTap::record_trusting(env, &trust).unwrap().unwrap();
        assert_eq!(tap.vars, vec![("OPENAI_BASE_URL".to_string(), "/v1".to_string())]);
        let base = tap.env[0].1.strip_prefix("http://").unwrap().split('/').next().unwrap().to_string();
        let live = ask_gateway(&base, "sk-secret-xyz");
        assert_eq!(live.status, 200, "{}", String::from_utf8_lossy(&live.body));
        assert!(String::from_utf8_lossy(&live.body).contains("ok, refunding"));
        let seen = server.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].header("authorization"), Some("Bearer sk-secret-xyz"), "the key passes through unchanged");
        assert_eq!(
            seen[0].header("host"),
            Some(format!("localhost:{}", server.port).as_str()),
            "Host names the provider"
        );
        let tape = tap.tape();
        assert_eq!(tape.lines().count(), 1);
        assert!(!tape.contains("sk-secret-xyz"), "the key is not on the tape");
        // And the tape replays with no provider.
        let rep = ModelTap::replay(&tape, &tap.vars).unwrap();
        let base2 = rep.env[0].1.strip_prefix("http://").unwrap().split('/').next().unwrap().to_string();
        assert_eq!(ask_gateway(&base2, "sk-other").body, live.body);
        assert_eq!(server.count(), 1, "the replay reached no provider");
    }

    #[test]
    fn dynamic_field_tape_normalization_replays_changing_timestamps_uuids_and_trace_ids() {
        let recorded = json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "system", "content": "Current time: 2026-12-13T15:35:44Z trace_abcd123456"},
                {"role": "user", "content": "Refund order o-1 (correlation 550e8400-e29b-41d4-a716-446655440000, req_run00001)"}
            ]
        });
        let recorded_bytes = serde_json::to_vec(&recorded).unwrap();
        let entry = geo_gateway::hgw::TapeEntry {
            key: geo_gateway::hgw::request_key(&recorded_bytes),
            occurrence: 1,
            path: "/v1/chat/completions".into(),
            request: recorded.clone(),
            status: 200,
            content_type: "application/json".into(),
            body: r#"{"choices":[{"message":{"content":"ok"}}]}"#.into(),
            complete: true,
        };
        let tape = format!("{}\n", serde_json::to_string(&entry).unwrap());

        // Changing timestamp, UUID v7, req_ ID, and trace_ ID matches via normalization.
        let replayed = json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "system", "content": "Current time: 2027-01-02T09:12:33.456+01:00 trace_zzzz999999"},
                {"role": "user", "content": "Refund order o-1 (correlation 0193f1a2-7b3c-7def-89ab-0123456789ab, req_run99999)"}
            ]
        });
        let replayed_bytes = serde_json::to_vec(&replayed).unwrap();
        assert_ne!(
            geo_gateway::hgw::request_key(&recorded_bytes),
            geo_gateway::hgw::request_key(&replayed_bytes),
            "raw digests differ because volatile values changed"
        );
        assert_eq!(normalized_request_key(&recorded_bytes), normalized_request_key(&replayed_bytes));

        let mut seen_exact = BTreeMap::new();
        let mut seen_norm = BTreeMap::new();
        let (hit, was_norm) = match_tape_jsonl(&tape, &replayed_bytes, &mut seen_exact, &mut seen_norm)
            .unwrap()
            .expect("normalized match should succeed");
        assert!(was_norm, "should report normalized fallback match");
        assert_eq!(hit.body, entry.body);

        // Rendering notes the normalized replay match in user output.
        let mut r = judged(&world(Fault::LostReply, None));
        r["normalized_model_matches"] = json!(2);
        let text = render(&r);
        assert!(
            text.contains("2 exchange(s) matched after normalizing volatile fields"),
            "rendered output should note normalized matches: {text}"
        );
    }
}
