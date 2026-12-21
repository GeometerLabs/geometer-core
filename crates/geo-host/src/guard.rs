//! Guard configuration and inspection (R15): the local host is the policy
//! control plane, never the production proxy. It proposes a policy from the
//! project's reviewed rules and tool contracts, asks at most one plain
//! question, writes the bundle and configuration, and reads and answers a
//! separately running `geo-guard` (status, decisions, approvals) through its
//! admin port. Closing the Desktop app does not stop the Guard: it is its own
//! process. Nothing here deploys anything: `setup` only writes files, `start`
//! is a separate explicit action, and production enforcement is a separate,
//! explicit confirmation.
//!
//! Files (per project and tool) live in `<home>/guard/<project>/<tool>/`:
//! `guard.toml`, `bundle.json` (content-addressed), `state.db` (the Guard's
//! own store), `admin.token` and `agents/<id>.token` (0600), `guard.log`.
//! An optional `guard.toml` in the project's declarations folder adds scoped
//! limits and fail-policy choices (see [`Extras`]).

use crate::app::{self, Project};
use crate::home::Home;
use crate::rules;
use anyhow::{Context, Result, bail};
use geo_contracts::*;
use geo_rules::{activation, guard as policy};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const GUARD_BIN: &str = "geo-guard";

// ------------------------------------------------------------- extras

/// Optional project declarations: `guard.toml` next to `rules.toml`.
///
/// ```toml
/// [[limit]]
/// id = "refund-per-order"
/// tool = "payments"
/// operation = "refund"
/// kind = "spend"            # or "count"
/// amount_field = "amount"
/// scope = ["order_id"]
/// cap = "100.00"
/// [[fail]]
/// operation = "*"
/// cause = "evaluation_timeout"   # stale_state | upstream_outage | ledger_full
/// action = "fail_closed"         # fail_open | hold
/// ```
#[derive(Deserialize, Default)]
struct Extras {
    #[serde(default)]
    limit: Vec<LimitDecl>,
    #[serde(default)]
    fail: Vec<FailDecl>,
    #[serde(default)]
    upstream: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct LimitDecl {
    id: String,
    tool: String,
    operation: String,
    kind: String,
    #[serde(default)]
    amount_field: Option<String>,
    #[serde(default)]
    scope: Vec<String>,
    cap: String,
    #[serde(default)]
    window_seconds: Option<u64>,
    #[serde(default)]
    coordination: Option<String>,
}

#[derive(Deserialize)]
struct FailDecl {
    operation: String,
    cause: String,
    action: String,
}

fn extras(root: &Path, decl: Option<&Path>) -> Result<Extras> {
    let d = crate::decl::Declarations::resolve(root, decl)?;
    match std::fs::read_to_string(d.file("guard.toml")) {
        Ok(t) => toml::from_str(&t).context("guard.toml"),
        Err(_) => Ok(Extras::default()),
    }
}

// ------------------------------------------------------------- layout

pub fn root_dir(home: &Home, project: &str) -> PathBuf {
    home.dir.join("guard").join(project)
}

pub(crate) fn tool_dir(home: &Home, project: &str, tool: &str) -> PathBuf {
    root_dir(home, project).join(tool)
}

/// Granting a level was removed (ADR-0069), and with it the reading of `<project>/authority/<tool>.json`, where an earlier
/// version kept the approvals and spend caps a grant added to a tool's bundle. A bundle built now would drop them without
/// a word, which loosens what Guard checks, so building one is refused while such a file is there.
fn refuse_unread_grants(home: &Home, project: &str) -> Result<()> {
    let dir = root_dir(home, project).join("authority");
    let any = std::fs::read_dir(&dir)
        .map(|d| d.flatten().any(|e| e.path().extension().is_some_and(|x| x == "json")))
        .unwrap_or(false);
    if any {
        bail!(
            "An earlier version of Geometer kept approvals and spend caps from autonomy grants in {}. Geometer no longer reads them, so a new bundle would drop them and Guard would check less than before. Nothing was changed. Write the limits you still want as rules or in guard.toml, then move that folder away and run this again.",
            dir.display()
        );
    }
    Ok(())
}

fn read_token(p: &Path) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn write_secret(p: &Path, text: &str) -> Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(p)?;
        f.write_all(text.as_bytes())?;
    }
    #[cfg(not(unix))]
    std::fs::write(p, text)?;
    Ok(())
}

/// A name safe to use as an id: alphanumerics and dashes, starting alphanumeric.
fn slug(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let t = t.trim_matches('-').to_string();
    if t.is_empty() { "project".into() } else { t }
}

fn sha256_hex(s: &str) -> String {
    use sha2::{Digest as _, Sha256};
    hex::encode(Sha256::digest(s.as_bytes()))
}

fn token() -> Result<String> {
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")?
        .read_exact(&mut b)
        .context("no operating-system randomness for credentials")?;
    Ok(format!("gg_{}", hex::encode(b)))
}

/// The first pair of local ports tried for a project's Guard (loopback only), from a hash of the project id.
/// Two projects can hash to the same pair, so this is only where [`choose_ports`] starts looking.
fn first_ports(project: &str, index: usize) -> (u16, u16) {
    let h = Digest::of(project.as_bytes());
    let base = 47000 + (u16::from_str_radix(&h.hex()[..3], 16).unwrap_or(0) % 900) * 2;
    let p = base + (index as u16) * 2;
    (p, p + 1)
}

fn port_of(addr: &str) -> Option<u16> {
    addr.rsplit_once(':').and_then(|(_, p)| p.parse().ok())
}

/// Ports named in the other Guards' configurations under this home (every project and tool except `own_dir`).
fn claimed_ports(home: &Home, own_dir: &Path) -> std::collections::BTreeSet<u16> {
    let mut out = std::collections::BTreeSet::new();
    let Ok(projects) = std::fs::read_dir(home.dir.join("guard")) else { return out };
    for pr in projects.flatten() {
        let Ok(tools) = std::fs::read_dir(pr.path()) else { continue };
        for t in tools.flatten() {
            if t.path() == own_dir {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(t.path().join("guard.toml")) else { continue };
            for k in ["listen", "admin_listen", "health_listen"] {
                if let Some(p) = config_value(&text, k).as_deref().and_then(port_of) {
                    out.insert(p);
                }
            }
        }
    }
    out
}

fn bindable(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// The ports for a tool's Guard, chosen at setup and then kept in its guard.toml. An existing
/// configuration keeps its pair (its own Guard may be running on it). Otherwise the project's hashed pair is
/// tried first, then the following pairs: one is taken only if no other Guard here names it and both ports are
/// free to bind right now, so two projects whose hashes collide, or a port something else uses, no longer
/// fight over a port.
fn choose_ports(home: &Home, project: &str, index: usize, dir: &Path) -> Result<(u16, u16)> {
    if let Ok(text) = std::fs::read_to_string(dir.join("guard.toml"))
        && let (Some(l), Some(a)) = (
            config_value(&text, "listen").as_deref().and_then(port_of),
            config_value(&text, "admin_listen").as_deref().and_then(port_of),
        )
    {
        return Ok((l, a));
    }
    let claimed = claimed_ports(home, dir);
    let (first, _) = first_ports(project, index);
    let pairs = 450u16; // 47000..47900, two ports each
    let start = (first - 47000) / 2 % pairs;
    for step in 0..pairs {
        let p = 47000 + ((start + step) % pairs) * 2;
        if !claimed.contains(&p) && !claimed.contains(&(p + 1)) && bindable(p) && bindable(p + 1) {
            return Ok((p, p + 1));
        }
    }
    bail!("no free pair of local ports between 47000 and 47899 for Guard; stop something that uses them")
}

// ---------------------------------------------------------- proposal

struct ToolPlan {
    tool: String,
    /// The tool's contracts: their digests are pinned in the bundle (M3, tool-change policy).
    contracts: Vec<ToolContract>,
    routes: Vec<GuardRoute>,
    intents: Vec<GuardIntent>,
    /// Rules the Guard can decide, with the activation a review has reached.
    rules: Vec<(RuleVersion, Option<Activation>)>,
    /// Reviewed rules for this tool the Guard cannot decide, with the reason.
    unsupported: Vec<(String, String)>,
    limits: Vec<GuardLimit>,
    fail: Vec<FailPolicyEntry>,
    upstream_hint: String,
}

struct Plans {
    project: Project,
    plans: Vec<ToolPlan>,
    tools_all: Vec<ToolContract>,
}

fn routes_of(t: &ToolBinding) -> Vec<GuardRoute> {
    let mut out = vec![];
    for (k, op) in &t.routes {
        if let Some(tool) = k.strip_prefix("MCP ") {
            out.push(GuardRoute { kind: RouteKind::Mcp, method: None, path: tool.to_string(), operation: op.clone() });
        } else if let Some((m, p)) = k.split_once(' ')
            && m.chars().all(|c| c.is_ascii_uppercase())
            && m != "FOOTPRINT"
        {
            out.push(GuardRoute {
                kind: RouteKind::Rest,
                method: Some(m.to_string()),
                path: p.to_string(),
                operation: op.clone(),
            });
        }
    }
    out
}

fn intent_of(c: &ToolContract) -> Option<GuardIntent> {
    let IntentKey::Fields { names } = &c.intent_key else { return None };
    Some(GuardIntent {
        tool: c.tool.clone(),
        operation: c.operation.clone(),
        key_fields: names.clone(),
        idempotency_header: c.provider_idempotency.as_ref().map(|p| p.key_field.clone()),
        // The legacy fields stay empty: a structured declaration (`receipt`) supersedes them.
        receipt_lookup: None,
        receipt_match_field: None,
        retry_safe: c.provider_idempotency.is_some(),
        // M3 (ADR-0039): the contract's declared receipt lookup, the provider's declared key
        // lifetime, and an idempotency key the Guard derives from the action's identity.
        receipt: c.receipt.clone(),
        key_lifetime_seconds: c.provider_idempotency.as_ref().and_then(|p| p.lifetime_seconds),
        derive_key: c.provider_idempotency.as_ref().map(|_| true),
    })
}

fn default_fail() -> Vec<FailPolicyEntry> {
    [
        FailCause::EvaluationTimeout,
        FailCause::StaleState,
        FailCause::UpstreamOutage,
        FailCause::LedgerFull,
        // M5: declared explicitly for new setups (an undeclared cause is fail-closed anyway).
        FailCause::StoreUnavailable,
        FailCause::EvaluationFailed,
        FailCause::ClockUntrusted,
    ]
    .into_iter()
    .map(|cause| FailPolicyEntry { operation: "*".into(), cause, action: FailAction::FailClosed })
    .collect()
}

fn plan(home: &Home, project_id: &str) -> Result<Plans> {
    let p = app::project(home, project_id)?;
    let root = app::live_root(&p)?;
    let decl_dir = p.declarations.as_ref().map(PathBuf::from);
    let decl = crate::decl::Declarations::resolve(&root, decl_dir.as_deref())?;
    let graph = geo_discover::discover(&root, &Default::default())?;
    let spec = geo_env::plan::plan_with_declarations(&root, &graph, decl.for_plan())?.spec;
    let proposed = rules::propose_with(&root, &spec, &decl.file("rules.toml"))?;
    let ex = extras(&root, decl_dir.as_deref())?;
    // Reviewed rules: declared (written by the project) and candidates a person accepted.
    let mut reviewed: Vec<(RuleVersion, Option<Activation>)> = vec![];
    for r in &proposed.declared {
        let a = rules::activation_of(home, &r.digest)?;
        if !a.as_ref().is_some_and(activation::rejected) {
            reviewed.push((r.clone(), a));
        }
    }
    for c in &proposed.proposals.candidates {
        if reviewed.iter().any(|(r, _)| r.digest == c.rule.digest) {
            continue;
        }
        if let Some(a) = rules::activation_of(home, &c.rule.digest)?
            && !activation::rejected(&a)
            && activation::rank(a.state) >= activation::rank(ActivationState::IntentReviewed)
        {
            reviewed.push((c.rule.clone(), Some(a)));
        }
    }
    let tools_all: Vec<ToolContract> = spec.tools.iter().flat_map(|t| t.contracts.clone()).collect();
    let mut plans = vec![];
    for t in &spec.tools {
        let tool = t.tool.as_str().to_string();
        let intents: Vec<GuardIntent> = t.contracts.iter().filter_map(intent_of).collect();
        let mut plan = ToolPlan {
            tool: tool.clone(),
            contracts: t.contracts.clone(),
            routes: routes_of(t),
            intents,
            rules: vec![],
            unsupported: vec![],
            limits: vec![],
            fail: default_fail(),
            upstream_hint: ex
                .upstream
                .get(&tool)
                .cloned()
                .or_else(|| t.hosts.first().map(|h| format!("{h}:80")))
                .unwrap_or_default(),
        };
        for (r, a) in &reviewed {
            let mine = match &r.meaning.body {
                RuleBody::ArgumentAllowlist { tool, .. }
                | RuleBody::ArgumentBound { tool, .. }
                | RuleBody::CallBoundApproval { tool, .. }
                | RuleBody::AtMostOnceEffect { tool, .. }
                | RuleBody::ExclusiveEffects { tool, .. }
                | RuleBody::ForbiddenCall { tool, .. }
                | RuleBody::EffectRequiresReading { tool, .. } => tool.as_str() == plan.tool,
                _ => false,
            };
            if !mine {
                continue;
            }
            match &policy::guard_binding(r, &plan.intents).support {
                BindingSupport::Supported => plan.rules.push((r.clone(), a.clone())),
                BindingSupport::Unsupported { reason } => plan.unsupported.push((r.id.to_string(), reason.clone())),
            }
        }
        for l in ex.limit.iter().filter(|l| l.tool == plan.tool) {
            plan.limits.push(GuardLimit {
                id: Id::new(l.id.clone())?,
                tool: Id::new(l.tool.clone())?,
                operation: l.operation.clone(),
                kind: if l.kind == "count" { LimitKind::Count } else { LimitKind::Spend },
                amount_field: l.amount_field.clone(),
                scope: l.scope.clone(),
                cap: if l.kind == "count" { Value::Int(l.cap.clone()) } else { Value::Dec(l.cap.clone()) },
                window_seconds: l.window_seconds,
                coordination: l.coordination.clone().unwrap_or_else(|| "guard_store".into()),
                reviewed_by: Id::new(rules::default_reviewer())?,
            });
        }
        for f in &ex.fail {
            let (Some(cause), Some(action)) = (FailCause::parse(&f.cause), FailAction::parse(&f.action)) else {
                bail!("guard.toml: unknown fail cause or action {} / {}", f.cause, f.action);
            };
            plan.fail.retain(|e| !(e.operation == f.operation && e.cause == cause));
            plan.fail.push(FailPolicyEntry { operation: f.operation.clone(), cause, action });
        }
        if !plan.rules.is_empty() || !plan.limits.is_empty() || !plan.unsupported.is_empty() {
            plans.push(plan);
        }
    }
    Ok(Plans { project: p, plans, tools_all })
}

fn state_words(a: &Option<Activation>) -> &'static str {
    match a.as_ref().map(|a| a.state) {
        None | Some(ActivationState::Candidate) => "written in your project",
        Some(ActivationState::IntentReviewed) => "you use it",
        Some(ActivationState::CiEnabled) => "a check in CI",
        Some(ActivationState::GuardShadow) => "watched on live traffic",
        Some(ActivationState::Production) => "stopping in production",
    }
}

/// The proposal, in words: what Guard would watch, what it could not cover,
/// and the one question. Writes nothing.
pub fn propose(home: &Home, project_id: &str) -> Result<J> {
    let pl = plan(home, project_id)?;
    let tools = pl.tools_all.clone();
    let mut deployments = vec![];
    for t in &pl.plans {
        let mut rules_j = vec![];
        for (r, a) in &t.rules {
            rules_j.push(json!({"id": r.id.as_str(), "plain": app::story::plain_rule(&r.meaning.body, &tools), "state": state_words(a)}));
        }
        let cannot: Vec<J> = t.unsupported.iter().map(|(id, why)| json!({"id": id, "why": why})).collect();
        deployments.push(json!({
            "tool": t.tool,
            "rules": rules_j,
            "limits": t.limits.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(),
            "cannot_cover": cannot,
            "routes": t.routes.len(),
            "where": t.upstream_hint,
        }));
    }
    let n: usize = pl.plans.iter().map(|t| t.rules.len()).sum();
    let existing = configured(home, project_id)?;
    let question = if n == 0 {
        None
    } else if existing.is_empty() {
        Some(json!({
            "text": format!(
                "Watch {n} rule{} on your live agents' tool calls? Guard will record what it would have stopped and let every call to your listed tools through. Nothing is blocked by your rules and nothing is deployed until you say so.",
                if n == 1 { "" } else { "s" }
            ),
            "options": [
                {"id": "watch", "label": "Watch first (recommended)"},
                {"id": "not_now", "label": "Not now"},
            ],
            "recommended": "watch",
            "detail": "Answering \"Watch first\" records three decisions of yours for each rule: you accept what it means, you turn it on as a check in CI, and you let Guard watch live calls with it. Calls to tools Guard does not know about are refused, because it cannot tell what they do. Stopping calls in production is a separate step you confirm yourself.",
        }))
    } else {
        None
    };
    let headline = if pl.plans.is_empty() {
        "No rule is ready for Guard yet. Use a suggested rule first (Rules), then come back.".to_string()
    } else {
        format!("Guard can watch {n} of your rules before agents act.")
    };
    Ok(
        json!({"headline": headline, "deployments": deployments, "question": question, "configured": !existing.is_empty()}),
    )
}

fn configured(home: &Home, project: &str) -> Result<Vec<String>> {
    let d = root_dir(home, project);
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(&d) {
        for e in rd.flatten() {
            if e.path().join("guard.toml").exists() {
                out.push(e.file_name().to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    Ok(out)
}

// ------------------------------------------------------------- setup

fn reviewer() -> Result<Id> {
    Ok(Id::new(rules::default_reviewer())?)
}

fn advance_to(
    home: &Home,
    r: &RuleVersion,
    current: Option<Activation>,
    target: ActivationState,
    note: &str,
) -> Result<Activation> {
    let mut a = current.unwrap_or_else(|| activation::candidate(r));
    a.rule = r.id.clone();
    for step in [
        ActivationState::IntentReviewed,
        ActivationState::CiEnabled,
        ActivationState::GuardShadow,
        ActivationState::Production,
    ] {
        if activation::rank(a.state) >= activation::rank(target) {
            break;
        }
        if activation::rank(step) != activation::rank(a.state) + 1 {
            continue;
        }
        let review = Review {
            reviewer: reviewer()?,
            rule_digest: r.digest.clone(),
            scope: geo_rules::propose::describe(&r.meaning.body),
            accepted: true,
            note: note.into(),
        };
        a = activation::advance(&a, r, step, review).map_err(|e| anyhow::anyhow!(e))?;
    }
    home.store.put_kv(rules::NS_VERSIONS, r.digest.as_str(), &r.encode())?;
    home.store.put_kv(rules::NS_ACTIVATIONS, r.digest.as_str(), &a.encode())?;
    home.store.event(None, "rule_reviewed", &format!("{} {} -> {}", r.id, r.digest, a.state.as_str()))?;
    Ok(a)
}

fn toml_str(s: &str) -> String {
    format!("{:?}", s)
}

/// Apply the answer to the one question. `watch`: review the rules up to
/// "watched on live traffic", build the bundle, issue an agent credential and
/// write the configuration. It starts nothing.
pub fn setup(home: &Home, project_id: &str, answer: &str, upstream: Option<&str>) -> Result<J> {
    if answer == "watch" {
        refuse_unread_grants(home, project_id)?;
    }
    if answer != "watch" {
        return Ok(json!({"changed": false, "headline": "Nothing changed. Guard stays off."}));
    }
    let pl = plan(home, project_id)?;
    if pl.plans.is_empty() {
        bail!("no rule is ready for Guard yet: use a suggested rule first");
    }
    let mut written = vec![];
    for (i, t) in pl.plans.iter().enumerate() {
        let dir = tool_dir(home, project_id, &t.tool);
        std::fs::create_dir_all(&dir)?;
        let mut reviewed = vec![];
        for (r, a) in &t.rules {
            let from = a.as_ref().map_or(ActivationState::Candidate, |a| a.state);
            let a =
                advance_to(home, r, a.clone(), ActivationState::GuardShadow, "watch on live traffic (Guard setup)")?;
            // M4: each step is its own recorded decision (proposal, meaning, CI check).
            crate::decisions::record_rule_steps(
                home,
                Some(project_id),
                r,
                &crate::decisions::source_actor(None),
                &rules::default_reviewer(),
                from,
                a.state,
                "answered \"Watch first\" in Guard setup",
            )?;
            reviewed.push((r.clone(), Some(a)));
        }
        let version = next_version(&dir);
        let bundle = policy::build(policy::BundleSpec {
            tenant: Id::new(slug(&pl.project.name))?,
            name: Id::new(format!("{}-{}", t.tool, "policy"))?,
            version,
            valid_until_ms: None,
            eval_timeout_ms: 250,
            approval_ttl_seconds: 900,
            routes: t.routes.clone(),
            rules: reviewed,
            limits: t.limits.clone(),
            intents: t.intents.clone(),
            fail_policy: t.fail.clone(),
        })
        .map(|b| policy::with_contract_pins(b, &t.contracts))
        .map_err(|e| anyhow::anyhow!(e))?;
        let digest = policy::digest(&bundle);
        std::fs::write(dir.join("bundle.json"), bundle.encode())?;
        let (listen, admin) = choose_ports(home, project_id, i, &dir)?;
        let admin_token = match read_token(&dir.join("admin.token")) {
            Some(t) => t,
            None => {
                let t = token()?;
                write_secret(&dir.join("admin.token"), &t)?;
                t
            }
        };
        let agent_id = format!("{}-agent", slug(&pl.project.name));
        let agent_token = match read_token(&dir.join("agents").join(format!("{agent_id}.token"))) {
            Some(t) => t,
            None => {
                let t = token()?;
                write_secret(&dir.join("agents").join(format!("{agent_id}.token")), &t)?;
                t
            }
        };
        let tenant = bundle.tenant.to_string();
        let up = upstream.map(str::to_string).unwrap_or_else(|| t.upstream_hint.clone());
        // `https://host[:port]`: TLS to the provider, checked against the system's trusted
        // certificates for that name (M3). A pin or a private CA is added in guard.toml.
        let (up, tls) = match up.strip_prefix("https://") {
            Some(rest) => {
                let hostport = rest.trim_end_matches('/');
                let host = hostport.rsplit_once(':').map_or(hostport, |(h, _)| h).to_string();
                let addr = if hostport.contains(':') { hostport.to_string() } else { format!("{hostport}:443") };
                (addr, format!("\n[upstream_tls]\nserver_name = {}\nsystem_roots = true\npins = []\n", toml_str(&host)))
            }
            None => (up.trim_start_matches("http://").trim_end_matches('/').to_string(), String::new()),
        };
        let cfg = format!(
            "# Written by Geometer. Started only by `geo guard start`; nothing here deploys anything.\nlisten = {}\nadmin_listen = {}\ndeployment = {}\ntenant = {}\ntool = {}\nmode = \"shadow\"\nupstream = {}\nstate = \"state.db\"\nbundle = \"bundle.json\"\nbundle_digest = {}\nfallback_log = \"fallback.log\"\n# Tools and MCP methods the policy does not list are refused, also while watching.\nunlisted_tools = \"deny\"\n{tls}\n[[agents]]\nid = {}\ntoken_sha256 = {}\ntenant = {}\n\n[[admins]]\nid = {}\ntoken_sha256 = {}\n",
            toml_str(&format!("127.0.0.1:{listen}")),
            toml_str(&format!("127.0.0.1:{admin}")),
            toml_str(&format!("guard-{}", t.tool)),
            toml_str(&tenant),
            toml_str(&t.tool),
            toml_str(&up),
            toml_str(digest.as_str()),
            toml_str(&agent_id),
            toml_str(&sha256_hex(&agent_token)),
            toml_str(&tenant),
            toml_str(&rules::default_reviewer()),
            toml_str(&sha256_hex(&admin_token)),
        );
        std::fs::write(dir.join("guard.toml"), cfg)?;
        written.push(json!({"tool": t.tool, "dir": dir.to_string_lossy(), "policy": digest.as_str(), "rules": t.rules.len(),
            "agent_url": format!("http://127.0.0.1:{listen}/_geo_agent/<agent credential in {}>", dir.join("agents").join(format!("{agent_id}.token")).display()),
            "needs_upstream": up.is_empty()}));
    }
    home.store.event(None, "guard_configured", project_id)?;
    Ok(json!({
        "changed": true,
        "headline": "Guard is set up in watch mode. It is not running yet and nothing is blocked.",
        "next": "Start it when you are ready (Guard > Start watching on this computer, or `geo guard start`), and point your agents' tool addresses at it.",
        "deployments": written,
    }))
}

fn next_version(dir: &Path) -> u64 {
    std::fs::read(dir.join("bundle.json")).ok().and_then(|b| PolicyBundle::decode(&b).ok()).map_or(1, |b| b.version + 1)
}

/// Production enforcement: review the rules to `production`, rebuild the
/// bundle and switch the configuration to enforce. It never starts or
/// restarts anything and requires an explicit confirmation.
pub fn promote(home: &Home, project_id: &str, confirm: bool) -> Result<J> {
    if !confirm {
        bail!("stopping calls in production is your decision: confirm it explicitly (--confirm-production)");
    }
    refuse_unread_grants(home, project_id)?;
    let pl = plan(home, project_id)?;
    let mut out = vec![];
    for t in &pl.plans {
        if let Some(v) = promote_plan(home, project_id, t, "geo guard promote --confirm-production", true)? {
            out.push(v);
        }
    }
    home.store.event(None, "guard_production_confirmed", project_id)?;
    Ok(
        json!({"changed": true, "headline": "Guard is set to stop rule-breaking calls. Restart it to apply: this never happens on its own. You are the approver for held calls; you can add others, with limits, on the Guard screen.", "deployments": out}),
    )
}

/// One tool of [`promote`]: rules to production, the bundle rebuilt, the configuration switched to enforce and the local person made the approver.
/// `record`: record the production decision (a rebuild of a tool already enforcing does not).
fn promote_plan(home: &Home, project_id: &str, t: &ToolPlan, how: &str, record: bool) -> Result<Option<J>> {
    {
        let dir = tool_dir(home, project_id, &t.tool);
        let cfg_path = dir.join("guard.toml");
        let Ok(cfg_text) = std::fs::read_to_string(&cfg_path) else { return Ok(None) };
        let mut reviewed = vec![];
        for (r, a) in &t.rules {
            if a.as_ref().is_none_or(|a| activation::rank(a.state) < activation::rank(ActivationState::GuardShadow)) {
                bail!("rule {} has not been watched yet: run setup first", r.id);
            }
            let a = advance_to(
                home,
                r,
                a.clone(),
                ActivationState::Production,
                "stop calls in production (explicit confirmation)",
            )?;
            reviewed.push((r.clone(), Some(a)));
        }
        let old = std::fs::read(dir.join("bundle.json")).ok().and_then(|b| PolicyBundle::decode(&b).ok());
        let bundle = policy::build(policy::BundleSpec {
            tenant: old.as_ref().map_or_else(|| Id::new("local").unwrap(), |b| b.tenant.clone()),
            name: old.as_ref().map_or_else(|| Id::new("policy").unwrap(), |b| b.name.clone()),
            version: next_version(&dir),
            valid_until_ms: old.as_ref().and_then(|b| b.valid_until_ms),
            eval_timeout_ms: old.as_ref().map_or(250, |b| b.eval_timeout_ms),
            approval_ttl_seconds: old.as_ref().map_or(900, |b| b.approval_ttl_seconds),
            routes: t.routes.clone(),
            rules: reviewed,
            limits: t.limits.clone(),
            intents: t.intents.clone(),
            fail_policy: t.fail.clone(),
        })
        .map(|b| policy::with_contract_pins(b, &t.contracts))
        .map_err(|e| anyhow::anyhow!(e))?;
        let digest = policy::digest(&bundle);
        std::fs::write(dir.join("bundle.json"), bundle.encode())?;
        let mut text = set_toml_line(
            &set_toml_line(&cfg_text, "mode", "\"enforce\""),
            "bundle_digest",
            &toml_str(digest.as_str()),
        );
        // M4: no "any admin approves anything". The person who confirms production becomes the
        // named approver for this tool and tenant, with every rule and no amount limit, written
        // out explicitly; others are added (with limits) on the Guard screen or the CLI.
        let me = rules::default_reviewer();
        let role_id = format!("{}-approver", slug(&t.tool));
        let approver_file = dir.join("approvers").join(format!("{me}.token"));
        if !text.contains("[[approvers]]") {
            let tok = match read_token(&approver_file) {
                Some(t) => t,
                None => {
                    let t = token()?;
                    write_secret(&approver_file, &t)?;
                    t
                }
            };
            let ops: Vec<String> = {
                let mut v: Vec<String> = t.routes.iter().map(|r| r.operation.clone()).filter(|o| o != "mcp").collect();
                v.sort();
                v.dedup();
                v
            };
            text.push_str(&format!(
                "\n# Who may approve held calls (M4). Written when production was confirmed: {me} may approve\n# every rule of this tool for this tenant, with no amount limit. Add limits or other approvers\n# on the Guard screen or with `geo guard approver-add`.\n[[roles]]\nid = {}\ntools = [{}]\noperations = [{}]\nrules = [\"*\"]\ntenants = [{}]\n\n[[approvers]]\nid = {}\ntoken_sha256 = {}\nroles = [{}]\n",
                toml_str(&role_id),
                toml_str(&t.tool),
                ops.iter().map(|o| toml_str(o)).collect::<Vec<_>>().join(", "),
                toml_str(bundle.tenant.as_str()),
                toml_str(&me),
                toml_str(&sha256_hex(&tok)),
                toml_str(&role_id),
            ));
        }
        std::fs::write(&cfg_path, text)?;
        if record {
            crate::decisions::record(
                home,
                Some(project_id),
                LifecycleKind::DeployProduction,
                &me,
                &format!("{} Guard", t.tool),
                None,
                crate::decisions::args(&[
                    ("tool", &t.tool),
                    ("policy", digest.as_str()),
                    ("version", &bundle.version.to_string()),
                    ("rules", &t.rules.iter().map(|(r, _)| r.id.to_string()).collect::<Vec<_>>().join(", ")),
                ]),
                t.rules.iter().map(|(r, _)| format!("{} {}", r.id, r.digest)).collect(),
                None,
                bundle.valid_until_ms,
                how,
            )?;
        }
        Ok(Some(json!({"tool": t.tool, "policy": digest.as_str(), "version": bundle.version, "approver": me})))
    }
}

fn set_toml_line(text: &str, key: &str, value: &str) -> String {
    let mut done = false;
    let mut lines: Vec<String> = text
        .lines()
        .map(|l| {
            if !done && l.starts_with(&format!("{key} ")) || l.starts_with(&format!("{key}=")) {
                done = true;
                format!("{key} = {value}")
            } else {
                l.to_string()
            }
        })
        .collect();
    if !done {
        lines.push(format!("{key} = {value}"));
    }
    lines.join("\n") + "\n"
}

/// The bundle of one tool for `geo guard bundle`: built from the project's
/// reviewed rules at their current activation (a shadow bundle when rules are
/// watched, an enforce-capable one only when all are production reviewed).
pub fn bundle(home: &Home, project_id: &str, tool: &str, out: &Path) -> Result<J> {
    refuse_unread_grants(home, project_id)?;
    let pl = plan(home, project_id)?;
    let t = pl.plans.iter().find(|t| t.tool == tool).with_context(|| format!("no rules for tool {tool}"))?;
    let rules = t.rules.clone();
    let b = policy::build(policy::BundleSpec {
        tenant: Id::new(slug(&pl.project.name))?,
        name: Id::new(format!("{tool}-policy"))?,
        version: next_version(&tool_dir(home, project_id, tool)),
        valid_until_ms: None,
        eval_timeout_ms: 250,
        approval_ttl_seconds: 900,
        routes: t.routes.clone(),
        rules,
        limits: t.limits.clone(),
        intents: t.intents.clone(),
        fail_policy: t.fail.clone(),
    })
    .map(|b| policy::with_contract_pins(b, &t.contracts))
    .map_err(|e| anyhow::anyhow!(e))?;
    std::fs::write(out, b.encode())?;
    let cov = policy::coverage(&b);
    Ok(json!({"digest": policy::digest(&b).as_str(), "ceiling": b.ceiling.as_str(), "rules": b.rules.len(),
        "stops_before_dispatch": cov.stops_before_dispatch, "needs_provider_coordination": cov.needs_provider, "unsupported": cov.unsupported}))
}

// ---------------------------------------------------------- runtime

fn config_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"').to_string())
    })
}

struct Deployment {
    tool: String,
    dir: PathBuf,
    admin: String,
    listen: String,
    mode: String,
    upstream: String,
    token: String,
    /// The local person's own approver credential (M4), when they are an approver.
    approver_token: Option<String>,
}

fn deployments(home: &Home, project: &str) -> Result<Vec<Deployment>> {
    let mut out = vec![];
    for tool in configured(home, project)? {
        let dir = tool_dir(home, project, &tool);
        let text = std::fs::read_to_string(dir.join("guard.toml"))?;
        out.push(Deployment {
            tool,
            admin: config_value(&text, "admin_listen").unwrap_or_default(),
            listen: config_value(&text, "listen").unwrap_or_default(),
            mode: config_value(&text, "mode").unwrap_or_default(),
            upstream: config_value(&text, "upstream").unwrap_or_default(),
            token: read_token(&dir.join("admin.token")).unwrap_or_default(),
            approver_token: read_token(&dir.join("approvers").join(format!("{}.token", rules::default_reviewer()))),
            dir,
        });
    }
    Ok(out)
}

/// One request as the local approver (M4): approving is never done with the admin credential.
fn approver_call(d: &Deployment, method: &str, path: &str, body: Option<&J>) -> Result<(u16, J)> {
    let Some(t) = &d.approver_token else {
        bail!(
            "you are not an approver of this Guard yet: confirm production (it makes you one), or ask an admin to add you"
        )
    };
    call_with(d, t, method, path, body)
}

/// One request to a Guard's admin port (blocking, short timeouts).
fn admin_call(d: &Deployment, method: &str, path: &str, body: Option<&J>) -> Result<(u16, J)> {
    call_with(d, &d.token, method, path, body)
}

fn call_with(d: &Deployment, token: &str, method: &str, path: &str, body: Option<&J>) -> Result<(u16, J)> {
    use std::net::{TcpStream, ToSocketAddrs};
    let addr = d.admin.to_socket_addrs()?.next().context("admin address")?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(600))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    let b = body.map(|b| b.to_string()).unwrap_or_default();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
        d.admin,
        token,
        b.len()
    )?;
    let mut buf = vec![];
    s.read_to_end(&mut buf).ok();
    let text = String::from_utf8_lossy(&buf).to_string();
    let (head, rest) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    Ok((status, serde_json::from_str(rest).unwrap_or(J::Null)))
}

/// Where Guard's program is: `GEO_GUARD_BIN` (developers, tests), else the one
/// shipped in this install's adapter bundle (installed CLI or the Desktop
/// app), checked against the bundle manifest first; a missing or changed one
/// is refused in words. A development tree has no bundle and looks beside the
/// running program, then on the PATH.
fn guard_bin() -> Result<PathBuf> {
    if let Ok(p) = std::env::var("GEO_GUARD_BIN") {
        return Ok(PathBuf::from(p));
    }
    match crate::bundle::program(GUARD_BIN) {
        Ok(Some(p)) => return Ok(p),
        Ok(None) => {}
        Err(msg) => anyhow::bail!("Guard's program cannot be used: {msg}"),
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let p = dir.join(GUARD_BIN);
        if p.exists() {
            return Ok(p);
        }
    }
    Ok(PathBuf::from(GUARD_BIN))
}

/// How long a Guard told to stop may take to exit: its drain (`drain_ms`, 3 s by default), then up to the provider
/// timeout and 2 s more for calls in flight (as `geo-guard run` does), and a margin. The supervisor gives its child
/// the same time plus one second, so this outlasts it.
fn stop_wait(d: &Deployment) -> Duration {
    let text = std::fs::read_to_string(d.dir.join("guard.toml")).unwrap_or_default();
    let num = |k: &str, default: u64| config_value(&text, k).and_then(|v| v.parse::<u64>().ok()).unwrap_or(default);
    Duration::from_millis(num("drain_ms", 3_000) + num("upstream_timeout_ms", 30_000) + 2_000 + 3_000)
}

/// Whether `pid` is a live process running Guard for the configuration in `dir` (A16): the pid in `guard.pid` may be
/// stale (a reboot, an exit, the pid reused by another program), and only a Guard of this deployment is signalled.
/// A process that has exited but was not yet reaped (state Z) counts as gone.
pub(crate) fn guard_process(pid: i32, dir: &Path) -> bool {
    if pid <= 0 {
        return false;
    }
    let Some((stat, args)) = crate::procs::stat_and_args(pid) else { return false };
    if stat.starts_with('Z') {
        return false;
    }
    let program = args.split_whitespace().next().unwrap_or("");
    let is_guard = Path::new(program).file_name().is_some_and(|n| n.to_string_lossy().starts_with(GUARD_BIN));
    is_guard && args.contains(&dir.join("guard.toml").display().to_string())
}

fn read_pid(dir: &Path) -> Option<i32> {
    std::fs::read_to_string(dir.join("guard.pid")).ok().and_then(|p| p.trim().parse::<i32>().ok())
}

/// Wait until `alive` turns false or `wait` has passed; returns whether it turned false.
fn wait_until_gone(wait: Duration, mut alive: impl FnMut() -> bool) -> bool {
    let until = std::time::Instant::now() + wait;
    loop {
        if !alive() {
            return true;
        }
        if std::time::Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Start each configured Guard as its own detached process (an explicit
/// action). It keeps running when this process, the CLI or the Desktop exits.
pub fn start(home: &Home, project_id: &str) -> Result<J> {
    start_with(home, project_id, false)
}

/// [`start`], optionally under `geo-guard supervise` (M5): a Guard that crashes is started again
/// with backoff; stopping stops the supervisor and the Guard.
pub fn start_with(home: &Home, project_id: &str, supervise: bool) -> Result<J> {
    let mut out = vec![];
    for d in deployments(home, project_id)? {
        if d.upstream.is_empty() {
            out.push(json!({"tool": d.tool, "started": false, "why": "Guard does not know where this tool runs yet. Tell it with `geo guard setup --upstream host:port`."}));
            continue;
        }
        match admin_call(&d, "GET", "/admin/status", None) {
            // A Guard that was told to stop still answers while it drains (D68): it is not running for long, so wait
            // for it to exit and then start a new one.
            Ok((200, s)) if s["stopping"] == json!(true) => {
                let gone = wait_until_gone(stop_wait(&d), || admin_call(&d, "GET", "/admin/status", None).is_ok());
                if !gone {
                    out.push(json!({"tool": d.tool, "started": false, "why": "a Guard for this tool is still stopping (finishing calls in flight); try again in a moment"}));
                    continue;
                }
            }
            Ok(_) => {
                out.push(json!({"tool": d.tool, "started": false, "why": "already running"}));
                continue;
            }
            Err(_) => {}
        }
        let log = std::fs::OpenOptions::new().create(true).append(true).open(d.dir.join("guard.log"))?;
        let mut cmd = std::process::Command::new(guard_bin()?);
        cmd.args([if supervise { "supervise" } else { "run" }, "--config"])
            .arg(d.dir.join("guard.toml"))
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child =
            cmd.spawn().with_context(|| {
            format!(
                "Guard's program ({GUARD_BIN}) was not found (an installed Geometer ships it in its adapter bundle), so Guard could not start. Install Geometer again with its installer, or set GEO_GUARD_BIN to its location (developers: cargo build -p geo-guard)"
            )
        })?;
        std::fs::write(d.dir.join("guard.pid"), child.id().to_string())?;
        // Reap it when it exits, so a long-lived process (the workspace server) does not keep it as a zombie whose
        // pid still looks alive.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        // Give it a moment to bind, then report what happened in words.
        let mut up = false;
        for _ in 0..40 {
            if admin_call(&d, "GET", "/admin/status", None).is_ok() {
                up = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        out.push(json!({"tool": d.tool, "started": up, "supervised": supervise, "why": if up { "" } else { "it did not come up; see guard.log in its folder" }}));
    }
    Ok(json!({"deployments": out}))
}

/// Stop each Guard that `start` started (D68, A16): the pid in `guard.pid` is signalled only when it is still a Guard
/// of this deployment, then this waits for it to exit (its drain and calls in flight, plus a margin) and removes the
/// file. A Guard that is still there afterwards is named, with `stopped: false`; `not_stopped` lists them.
pub fn stop(home: &Home, project_id: &str) -> Result<J> {
    let mut out = vec![];
    let mut not_stopped = vec![];
    for d in deployments(home, project_id)? {
        let pidf = d.dir.join("guard.pid");
        let pid = read_pid(&d.dir).filter(|&p| guard_process(p, &d.dir));
        let Some(p) = pid else {
            // No Guard of ours: a pid file left behind (an exit, a reboot, a reused pid) is removed, never signalled.
            let _ = std::fs::remove_file(&pidf);
            if admin_call(&d, "GET", "/admin/status", None).is_ok() {
                not_stopped.push(d.tool.clone());
                out.push(json!({"tool": d.tool, "stopped": false, "was_running": true,
                    "why": format!("a Guard answers on {} but `geo guard start` did not start it (for example the login item or a container); stop it where it was started", d.admin)}));
            } else {
                out.push(json!({"tool": d.tool, "stopped": true, "was_running": false, "why": "it was not running"}));
            }
            continue;
        };
        // SAFETY: plain signal delivery to a process checked above to be this deployment's Guard.
        unsafe {
            libc::kill(p, libc::SIGTERM);
        }
        let wait = stop_wait(&d);
        if wait_until_gone(wait, || guard_process(p, &d.dir)) {
            let _ = std::fs::remove_file(&pidf);
            out.push(json!({"tool": d.tool, "stopped": true, "was_running": true, "why": ""}));
        } else {
            not_stopped.push(d.tool.clone());
            out.push(json!({"tool": d.tool, "stopped": false, "was_running": true,
                "why": format!("Guard (pid {p}) is still running {} s after it was asked to stop; see guard.log in its folder, then run `geo guard stop` again", wait.as_secs())}));
        }
    }
    Ok(json!({"deployments": out, "not_stopped": not_stopped}))
}

// ------------------------------------------------------------- views

fn deployment_status(d: &Deployment) -> J {
    match admin_call(d, "GET", "/admin/status", None) {
        Ok((200, s)) => json!({"tool": d.tool, "running": true, "status": s, "listen": d.listen}),
        _ => {
            json!({"tool": d.tool, "running": false, "listen": d.listen, "mode": d.mode, "needs_upstream": d.upstream.is_empty()})
        }
    }
}

/// Plain wording for one decision, consequence first.
pub(crate) fn decision_words(d: &J) -> String {
    let op = d["operation"].as_str().unwrap_or("call");
    let who = d["principal"]["workload"].as_str().unwrap_or("an agent");
    let reason = d["reasons"].as_array().and_then(|r| r.first()).and_then(|r| r.as_str()).unwrap_or("");
    let outcome = d["outcome"].as_str().unwrap_or("");
    let enforced = d["enforced"].as_bool().unwrap_or(false);
    let dispatched = d["dispatched"].as_bool().unwrap_or(false);
    let lead = match (outcome, enforced, dispatched) {
        ("deny", true, false) => format!("Stopped a {op} from {who}"),
        ("hold", true, false) => format!("Held a {op} from {who} for approval"),
        ("deny", false, true) => format!("Would have stopped a {op} from {who} (it was sent: Guard is only watching)"),
        ("hold", false, true) => {
            format!("Would have asked for approval for a {op} from {who} (it was sent: Guard is only watching)")
        }
        (_, _, true) => format!("Let a {op} from {who} through"),
        _ => format!("Did not send a {op} from {who}"),
    };
    if reason.is_empty() { lead } else { format!("{lead}: {reason}") }
}

/// Everything the Guard screen shows.
pub fn view(home: &Home, project_id: &str) -> Result<J> {
    let proposal = propose(home, project_id)?;
    let ds = deployments(home, project_id)?;
    if ds.is_empty() {
        return Ok(json!({
            "state": "not_set_up",
            "headline": proposal["headline"],
            "proposal": proposal,
            "question": proposal["question"],
            "deployments": [],
            "approvals": [],
            "decisions": [],
        }));
    }
    let mut deps = vec![];
    let mut approvals = vec![];
    let mut warnings = vec![];
    let mut directory = vec![];
    let mut exceptions = vec![];
    let mut tool_changes = vec![];
    let mut decisions = vec![];
    let mut running = 0;
    let mut enforcing = false;
    for d in &ds {
        let s = deployment_status(d);
        if s["running"] == true {
            running += 1;
            enforcing |= s["status"]["runtime"]["mode"] == "enforce";
            // M4: the review queue, read as the local approver when there is one (so it says what
            // this person may decide), else as the admin.
            let q = approver_call(d, "GET", "/admin/reviews", None)
                .ok()
                .filter(|(c, _)| *c == 200)
                .or_else(|| admin_call(d, "GET", "/admin/reviews", None).ok());
            if let Some((200, q)) = q {
                for x in q["reviews"].as_array().cloned().unwrap_or_default() {
                    let (asks, principal) = (
                        x["summary"].as_str().unwrap_or("").to_string(),
                        x["agent"].as_str().unwrap_or("").to_string(),
                    );
                    approvals.push(json!({"id": x["id"], "tool": d.tool, "plain": format!("{principal} wants to do: {asks}"),
                        "expires_at_ms": x["expires_at_ms"], "state": "pending",
                        "agent": x["agent"], "details": x["plain_arguments"], "amount": x["amount"], "rule": x["rule"],
                        "rule_digest": x["rule_digest"], "policy_version": x["policy_version"], "policy_age_ms": x["policy_age_ms"],
                        "waiting_for": x["waiting_for"], "escalated": !x["escalated_ms"].is_null(), "stuck": x["stuck"],
                        "you_may_decide": x["you_may_decide"], "why_not": x["why_not"]}));
                }
                for w in q["warnings"].as_array().cloned().unwrap_or_default() {
                    warnings.push(json!({"tool": d.tool, "plain": w}));
                }
            }
            if let Ok((200, dir)) = admin_call(d, "GET", "/admin/directory", None) {
                directory.push(json!({"tool": d.tool, "approvers": dir["approvers"], "roles": dir["roles"],
                    "agents": dir["agents"], "stopped_agents": dir["stopped_agents"],
                    "credentials": dir["credentials"]}));
            }
            if let Ok((200, ex)) = admin_call(d, "GET", "/admin/exceptions", None) {
                for e in ex["exceptions"].as_array().cloned().unwrap_or_default() {
                    if e["active"] == true {
                        exceptions.push(json!({"tool": d.tool, "id": e["id"], "rule": e["rule"], "matches": e["matches"],
                            "approver": e["approver"], "until_ms": e["until_ms"], "reason": e["reason"],
                            "plain": format!("{} may skip \"{}\" for calls with {} until {}, granted by {}: {}",
                                e["agent"].as_str().map(|a| format!("Agent {a}")).unwrap_or_else(|| "Every agent".into()),
                                e["rule"].as_str().unwrap_or(""),
                                e["matches"].as_object().map(|m| m.iter().map(|(k, v)| format!("{k} {}", v.get(1).and_then(|x| x.as_str()).unwrap_or(""))).collect::<Vec<_>>().join(", ")).unwrap_or_default(),
                                e["until_ms"].as_str().unwrap_or(""), e["approver"].as_str().unwrap_or(""), e["reason"].as_str().unwrap_or(""))}));
                    }
                }
            }
            // M3: tools whose definition changed since they were pinned wait for a person.
            if let Ok((200, t)) = admin_call(d, "GET", "/admin/tool-pins", None) {
                for p in t["pins"].as_array().cloned().unwrap_or_default() {
                    if p["state"] == "changed" {
                        let name = p["name"].as_str().unwrap_or("").to_string();
                        let shown = name.trim_start_matches("http:").to_string();
                        tool_changes.push(json!({
                            "tool": d.tool, "name": name,
                            "plain": if p["source"] == "tool_contract" {
                                format!("What Geometer knows about \"{shown}\" changed since Guard was set up: how it works, what it takes or how its result is checked. Calls to it are held until you look at the change.")
                            } else {
                                format!("The tool \"{shown}\" {} since it was first seen. Calls to it are held until you look at the change.", p["summary"].as_str().unwrap_or("changed"))
                            },
                            "before": p["definition"]["description"], "after": p["changed_definition"]["description"],
                        }));
                    }
                }
                if t["unreadable_list"] == true {
                    tool_changes.push(json!({"tool": d.tool, "name": "", "plain": "Guard could not read the list of tools from your tool server, so it cannot tell whether a tool changed. Calls to that server are held until it can read the list again.", "before": null, "after": null}));
                }
            }
            if let Ok((200, r)) = admin_call(d, "GET", "/admin/decisions?limit=20", None) {
                for x in r["decisions"].as_array().cloned().unwrap_or_default() {
                    decisions.push(json!({"id": x["id"], "at_ms": x["at_ms"], "plain": decision_words(&x), "outcome": x["outcome"],
                        "prevented": x["prevented"], "sent": x["dispatched"], "tool": d.tool, "rules": x["evaluations"]}));
                }
            }
        }
        deps.push(s);
    }
    decisions.sort_by(|a, b| {
        b["at_ms"]
            .as_str()
            .unwrap_or("")
            .len()
            .cmp(&a["at_ms"].as_str().unwrap_or("").len())
            .then(b["at_ms"].as_str().cmp(&a["at_ms"].as_str()))
    });
    decisions.truncate(30);
    let (state, headline) = if running == 0 {
        ("stopped", "Guard is set up but not running. Nothing is being watched or stopped.".to_string())
    } else if enforcing {
        ("enforcing", "Guard is stopping rule-breaking calls that go through it before they are sent.".to_string())
    } else {
        ("watching", "Guard is watching. It lets every call through and records what it would have stopped: nothing is blocked yet.".to_string())
    };
    Ok(json!({
        "state": state,
        "headline": headline,
        "deployments": deps,
        "approvals": approvals,
        "review_warnings": warnings,
        "directory": directory,
        "exceptions": exceptions,
        "decisions_recorded": crate::decisions::list(home, Some(project_id))?["decisions"],
        "tool_changes": tool_changes,
        "decisions": decisions,
        "proposal": proposal,
        "question": J::Null,
        "can_confirm_production": !enforcing,
    }))
}

// ------------------------------------------------- directory (M4)

/// The approver directory, credentials and stopped agents of each running Guard.
pub fn directory(home: &Home, project_id: &str) -> Result<J> {
    each(home, project_id, None, "GET", "/admin/directory", &json!({}))
}

/// Add an approver with a new role scoped to one tool (its operations, every rule, this tenant) and
/// an optional limit. The credential is returned once, for that person; it is never stored here.
pub fn add_approver(home: &Home, project_id: &str, tool: &str, approver: &str, max_amount: Option<&str>) -> Result<J> {
    let d = selected(home, project_id, Some(tool))?.remove(0);
    let bundle =
        PolicyBundle::decode(&std::fs::read(d.dir.join("bundle.json"))?).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut ops: Vec<String> = bundle.routes.iter().map(|r| r.operation.clone()).filter(|o| o != "mcp").collect();
    ops.sort();
    ops.dedup();
    let role_id = match max_amount {
        Some(m) => format!("{}-up-to-{}", slug(tool), slug(m)),
        None => format!("{}-approver", slug(tool)),
    };
    let role = json!({"id": role_id, "tools": [tool], "operations": ops, "rules": ["*"], "tenants": [bundle.tenant.as_str()],
        "max_amount": max_amount});
    match admin_call(&d, "POST", "/admin/roles", Some(&role))? {
        (200, _) => {}
        (_, v) => bail!("{}", v["error"].as_str().unwrap_or("the role was refused")),
    }
    match admin_call(
        &d,
        "POST",
        "/admin/approvers",
        Some(&json!({"id": approver, "roles": [role_id], "note": "added from this computer"})),
    )? {
        (200, v) => Ok(json!({"approver": approver, "role": role_id, "token": v["token"],
            "headline": format!("{approver} can now approve held {tool} calls{}. Give them this credential; it is shown once and not kept on this computer.",
                max_amount.map(|m| format!(" up to {m}")).unwrap_or_default())})),
        (_, v) => bail!("{}", v["error"].as_str().unwrap_or("the approver was refused")),
    }
}

/// Remove an approver: their credentials stop working and their approvals are not used any more.
pub fn remove_approver(home: &Home, project_id: &str, approver: &str) -> Result<J> {
    each(home, project_id, None, "POST", &format!("/admin/approvers/{approver}/disable"), &json!({}))
}

/// Stop (or allow again) one agent's new calls on every Guard of the project.
pub fn stop_agent(home: &Home, project_id: &str, agent: &str, on: bool, reason: &str) -> Result<J> {
    each(home, project_id, None, "POST", &format!("/admin/agents/{agent}/stop"), &json!({"on": on, "reason": reason}))
}

/// Issue a new credential for an agent (expiring after `hours`, if given). Shown once.
pub fn issue_agent_credential(
    home: &Home,
    project_id: &str,
    tool: Option<&str>,
    agent: &str,
    hours: Option<u64>,
) -> Result<J> {
    each(
        home,
        project_id,
        tool,
        "POST",
        "/admin/credentials",
        &json!({"kind": "agent", "subject": agent, "ttl_seconds": hours.map(|h| h * 3600), "note": "issued from this computer"}),
    )
}

pub fn revoke_credential(home: &Home, project_id: &str, credential: &str) -> Result<J> {
    each(home, project_id, None, "POST", &format!("/admin/credentials/{credential}/revoke"), &json!({}))
}

/// Grant a time-bounded exception to one rule, as the local approver.
#[allow(clippy::too_many_arguments)]
pub fn grant_exception(
    home: &Home,
    project_id: &str,
    tool: &str,
    rule: &str,
    matches: &BTreeMap<String, String>,
    max_amount: Option<&str>,
    hours: u64,
    reason: &str,
) -> Result<J> {
    grant_exception_for(home, project_id, tool, rule, matches, None, max_amount, hours * 3600, reason)
}

/// [`grant_exception`] for one agent (or every agent) and a duration in seconds.
#[allow(clippy::too_many_arguments)]
pub(crate) fn grant_exception_for(
    home: &Home,
    project_id: &str,
    tool: &str,
    rule: &str,
    matches: &BTreeMap<String, String>,
    agent: Option<&str>,
    max_amount: Option<&str>,
    seconds: u64,
    reason: &str,
) -> Result<J> {
    let d = selected(home, project_id, Some(tool))?.remove(0);
    let mut b =
        json!({"rule": rule, "matches": matches, "max_amount": max_amount, "seconds": seconds, "reason": reason});
    if let Some(a) = agent {
        b["agent"] = json!(a);
    }
    match approver_call(&d, "POST", "/admin/exceptions", Some(&b))? {
        (200, v) => Ok(v),
        (_, v) => bail!("{}", v["error"].as_str().unwrap_or("the exception was refused")),
    }
}

pub fn revoke_exception(home: &Home, project_id: &str, exception: &str) -> Result<J> {
    each(home, project_id, None, "POST", &format!("/admin/exceptions/{exception}/revoke"), &json!({}))
}

/// The review queue of every running Guard, as the local approver (or the admin).
pub fn reviews(home: &Home, project_id: &str) -> Result<J> {
    let mut out = vec![];
    for d in selected(home, project_id, None)? {
        let r =
            approver_call(&d, "GET", "/admin/reviews", None).or_else(|_| admin_call(&d, "GET", "/admin/reviews", None));
        match r {
            Ok((200, v)) => out.push(json!({"tool": d.tool, "result": v})),
            Ok((_, v)) => out.push(json!({"tool": d.tool, "refused": v["error"]})),
            Err(_) => out.push(json!({"tool": d.tool, "not_running": true})),
        }
    }
    Ok(json!({"deployments": out}))
}

/// Accept a tool's changed definition, or keep refusing its calls (M3, tool-change policy).
pub fn review_tool(home: &Home, project_id: &str, name: &str, accept: bool) -> Result<J> {
    let mut last = None;
    for d in deployments(home, project_id)? {
        match admin_call(&d, "POST", "/admin/tool-pins/review", Some(&json!({"name": name, "accept": accept}))) {
            Ok((200, v)) => return Ok(v),
            Ok((404, _)) | Err(_) => continue,
            Ok((_, v)) => last = Some(v["error"].as_str().unwrap_or("refused").to_string()),
        }
    }
    bail!("{}", last.unwrap_or_else(|| format!("no running Guard has a tool called {name}")))
}

/// The tool definitions each running Guard has pinned.
pub fn tools(home: &Home, project_id: &str) -> Result<J> {
    each(home, project_id, None, "GET", "/admin/tool-pins", &json!({}))
}

/// Settle uncertain and acknowledged effects from the provider's own records now (M3). Nothing is
/// sent again.
pub fn reconcile(home: &Home, project_id: &str) -> Result<J> {
    each(home, project_id, None, "POST", "/admin/reconcile", &json!({}))
}

/// Approve, deny or revoke an approval on whichever running Guard holds it.
pub fn decide_approval(home: &Home, project_id: &str, approval: &str, verb: &str) -> Result<J> {
    if !matches!(verb, "approve" | "deny" | "revoke") {
        bail!("unknown decision {verb}");
    }
    let mut last = None;
    for d in deployments(home, project_id)? {
        // Approving and denying need the local approver; revoking only takes authority away.
        let r = if verb == "revoke" {
            admin_call(&d, "POST", &format!("/admin/approvals/{approval}/{verb}"), Some(&json!({})))
        } else {
            approver_call(&d, "POST", &format!("/admin/approvals/{approval}/{verb}"), Some(&json!({})))
        };
        match r {
            Ok((200, v)) => return Ok(v),
            Ok((404, _)) => continue,
            Err(e) => last = Some(e.to_string()),
            Ok((_, v)) => last = Some(v["error"].as_str().unwrap_or("refused").to_string()),
        }
    }
    bail!("{}", last.unwrap_or_else(|| format!("no running Guard has approval {approval}")))
}

fn selected(home: &Home, project_id: &str, tool: Option<&str>) -> Result<Vec<Deployment>> {
    let mut ds = deployments(home, project_id)?;
    ds.retain(|d| tool.is_none_or(|t| d.tool == t));
    if ds.is_empty() {
        bail!("Guard is not set up for this project{}", tool.map(|t| format!(" and tool {t}")).unwrap_or_default());
    }
    Ok(ds)
}

/// Run one admin call on every selected Guard (all of the project's when no
/// tool is named); a Guard that is not running is reported, not skipped silently.
fn each(home: &Home, project_id: &str, tool: Option<&str>, method: &str, path: &str, body: &J) -> Result<J> {
    let mut out = vec![];
    for d in selected(home, project_id, tool)? {
        match admin_call(&d, method, path, Some(body)) {
            Ok((200, v)) => out.push(json!({"tool": d.tool, "result": v})),
            Ok((_, v)) => out.push(json!({"tool": d.tool, "refused": v["error"].as_str().unwrap_or("refused")})),
            Err(_) => out.push(json!({"tool": d.tool, "not_running": true})),
        }
    }
    if out.iter().all(|o| o.get("result").is_none()) {
        bail!("{}", out.iter().map(|o| o.to_string()).collect::<Vec<_>>().join("; "));
    }
    Ok(json!({"deployments": out}))
}

/// The kill switch of the project's Guards (CLI, workspace).
pub fn kill(home: &Home, project_id: &str, tool: Option<&str>, on: bool, reason: &str) -> Result<J> {
    each(home, project_id, tool, "POST", "/admin/kill", &json!({"on": on, "reason": reason}))
}

/// Roll out the bundle file already written for each tool (`geo guard bundle`, setup or promote).
pub fn rollout(home: &Home, project_id: &str, tool: Option<&str>) -> Result<J> {
    let mut out = vec![];
    for d in selected(home, project_id, tool)? {
        let bytes = std::fs::read_to_string(d.dir.join("bundle.json"))?;
        match admin_call(&d, "POST", "/admin/policy", Some(&json!({"bundle": bytes}))) {
            Ok((200, v)) => out.push(json!({"tool": d.tool, "result": v})),
            Ok((_, v)) => out.push(json!({"tool": d.tool, "refused": v["error"].as_str().unwrap_or("refused")})),
            Err(_) => out.push(json!({"tool": d.tool, "not_running": true})),
        }
    }
    Ok(json!({"deployments": out}))
}

pub fn rollback(home: &Home, project_id: &str, tool: Option<&str>) -> Result<J> {
    each(home, project_id, tool, "POST", "/admin/policy/rollback", &json!({}))
}

// ------------------------------------------------- operations (M5)

/// The start-at-login item for a project's Guards: a LaunchAgent on macOS, a systemd user unit on Linux.
/// Written only with `confirm`; without it, what would be written is returned and nothing changes. Geometer
/// never loads or enables it (no launchctl, no systemctl): it takes effect at the next login, after the
/// person enables it on Linux. `remove` deletes it.
pub fn login_item(home: &Home, project_id: &str, confirm: bool, remove: bool) -> Result<J> {
    let os = if cfg!(target_os = "macos") {
        LoginOs::Mac
    } else if cfg!(target_os = "linux") {
        LoginOs::Linux
    } else {
        bail!(
            "A start-at-login item exists only on macOS and Linux in this release. On this system, start Guard with \
             `geo guard start --supervise`, or run `geo-guard supervise --config <guard.toml>` under your own service \
             manager."
        );
    };
    let user_home = std::env::var("HOME").context("HOME is not set")?;
    let bin = if remove { None } else { Some(guard_bin()?) };
    login_item_for(home, project_id, confirm, remove, os, Path::new(&user_home), bin.as_deref())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LoginOs {
    Mac,
    Linux,
}

/// A systemd user unit that runs one Guard: `Type=notify` with a watchdog, so a crash or a hang restarts it.
fn systemd_user_unit(bin: &Path, cfg: &Path) -> String {
    let q = |p: &Path| format!("\"{}\"", p.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\""));
    format!(
        "# Written by Geometer (geo guard login-item). Geometer does not enable or start it:\n# systemctl --user daemon-reload && systemctl --user enable --now <this unit>\n[Unit]\nDescription=Geometer Guard\nAfter=network-online.target\n\n[Service]\nType=notify\nNotifyAccess=main\nExecStart={} run --config {}\nWatchdogSec=30\nRestart=on-failure\nRestartSec=2\nTimeoutStopSec=45\nNoNewPrivileges=yes\n\n[Install]\nWantedBy=default.target\n",
        q(bin),
        q(cfg),
    )
}

pub(crate) fn login_item_for(
    home: &Home,
    project_id: &str,
    confirm: bool,
    remove: bool,
    os: LoginOs,
    user_home: &Path,
    bin: Option<&Path>,
) -> Result<J> {
    let agents = match os {
        LoginOs::Mac => user_home.join("Library").join("LaunchAgents"),
        LoginOs::Linux => user_home.join(".config").join("systemd").join("user"),
    };
    let mut out = vec![];
    for d in deployments(home, project_id)? {
        let label = format!("dev.geometer.guard.{}.{}", slug(project_id), slug(&d.tool));
        let path = match os {
            LoginOs::Mac => agents.join(format!("{label}.plist")),
            LoginOs::Linux => agents.join(format!("geo-guard-{}-{}.service", slug(project_id), slug(&d.tool))),
        };
        if remove {
            let existed = path.exists();
            if existed {
                std::fs::remove_file(&path)?;
            }
            out.push(json!({"tool": d.tool, "removed": existed, "path": path.to_string_lossy()}));
            continue;
        }
        let bin = bin.context("the geo-guard program is needed to write a login item")?.to_path_buf();
        let cfg = d.dir.join("guard.toml");
        let log = d.dir.join("guard.log");
        let esc = |p: &Path| p.to_string_lossy().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let plist = match os {
            LoginOs::Linux => systemd_user_unit(&bin, &cfg),
            LoginOs::Mac => format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key><string>{label}</string>\n  <key>ProgramArguments</key>\n  <array><string>{}</string><string>supervise</string><string>--config</string><string>{}</string></array>\n  <key>RunAtLoad</key><true/>\n  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n  <key>StandardOutPath</key><string>{}</string>\n  <key>StandardErrorPath</key><string>{}</string>\n</dict>\n</plist>\n",
                esc(&bin),
                esc(&cfg),
                esc(&log),
                esc(&log)
            ),
        };
        if !confirm {
            out.push(json!({"tool": d.tool, "written": false, "path": path.to_string_lossy(), "would_write": plist}));
            continue;
        }
        std::fs::create_dir_all(&agents)?;
        std::fs::write(&path, &plist)?;
        out.push(json!({"tool": d.tool, "written": true, "path": path.to_string_lossy()}));
    }
    let when = match os {
        LoginOs::Mac => "the next time you log in to this Mac",
        LoginOs::Linux => "at your next login, once you enable the unit with systemctl --user enable",
    };
    let headline = if remove {
        "Guard will no longer start when you log in. A running Guard is not stopped.".to_string()
    } else if confirm {
        format!(
            "Guard will start, supervised, {when}. Nothing was started or enabled now: run geo guard start --supervise to start it today."
        )
    } else {
        "Nothing was written. This would add a login item that starts Guard, supervised, when you log in. Confirm it with --confirm.".to_string()
    };
    Ok(json!({"headline": headline, "deployments": out}))
}

/// Replace the admin credential without stopping anything (M5): a new one is issued and saved, it is
/// checked, then the configured one is retired and the configuration names the new one.
pub fn rotate_admin(home: &Home, project_id: &str) -> Result<J> {
    let mut out = vec![];
    for mut d in selected(home, project_id, None)? {
        let cfg: toml::Value = toml::from_str(&std::fs::read_to_string(d.dir.join("guard.toml"))?)?;
        let admin_id = cfg["admins"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|a| a["id"].as_str())
            .map(str::to_string)
            .unwrap_or_else(rules::default_reviewer);
        let (code, v) = admin_call(
            &d,
            "POST",
            "/admin/credentials",
            Some(&json!({"kind": "admin", "subject": admin_id, "note": "rotation"})),
        )?;
        if code != 200 {
            bail!("{}: {}", d.tool, v["error"].as_str().unwrap_or("the new credential was refused"));
        }
        let new = v["token"].as_str().unwrap_or_default().to_string();
        let old = std::mem::replace(&mut d.token, new.clone());
        if !matches!(admin_call(&d, "GET", "/admin/status", None), Ok((200, _))) {
            bail!("{}: the new admin credential does not work; the old one is kept", d.tool);
        }
        write_secret(&d.dir.join("admin.token.new"), &new)?;
        std::fs::rename(d.dir.join("admin.token.new"), d.dir.join("admin.token"))?;
        let (code, v) = admin_call(
            &d,
            "POST",
            "/admin/credentials/retire-static",
            Some(&json!({"kind": "admin", "subject": admin_id})),
        )?;
        let cfg_path = d.dir.join("guard.toml");
        let text = std::fs::read_to_string(&cfg_path)?.replace(&sha256_hex(&old), &sha256_hex(&new));
        std::fs::write(&cfg_path, text)?;
        out.push(json!({"tool": d.tool, "rotated": true, "old_retired": code == 200, "detail": v}));
    }
    Ok(
        json!({"headline": "The admin credential was replaced. Guard kept running; the old credential no longer works.", "deployments": out}),
    )
}

/// Replace an agent's credential with an overlap (M5): a new credential is issued and saved in the
/// agent's token file; the old one keeps working for `overlap_minutes`, so the agent can switch.
pub fn rotate_agent(home: &Home, project_id: &str, agent: &str, overlap_minutes: u64) -> Result<J> {
    let mut out = vec![];
    for d in selected(home, project_id, None)? {
        let (code, v) = admin_call(
            &d,
            "POST",
            "/admin/credentials",
            Some(&json!({"kind": "agent", "subject": agent, "note": "rotation"})),
        )?;
        if code != 200 {
            out.push(json!({"tool": d.tool, "refused": v["error"]}));
            continue;
        }
        let new = v["token"].as_str().unwrap_or_default().to_string();
        let file = d.dir.join("agents").join(format!("{agent}.token"));
        write_secret(&file, &new)?;
        let (code, r) = admin_call(
            &d,
            "POST",
            "/admin/credentials/retire-static",
            Some(&json!({"kind": "agent", "subject": agent, "after_seconds": overlap_minutes * 60})),
        )?;
        out.push(json!({"tool": d.tool, "rotated": true, "token_file": file.to_string_lossy(),
            "old_stops_working_at_ms": if code == 200 { r["stops_working_at_ms"].clone() } else { J::Null }}));
    }
    Ok(
        json!({"headline": format!("A new credential for {agent} is saved in its token file. The old one keeps working for {overlap_minutes} minutes: point the agent at the new one before then."), "deployments": out}),
    )
}

/// Back up each running Guard's store and evidence into `<to>/<tool>` (checked with geo-verify).
pub fn backup(home: &Home, project_id: &str, to: &Path) -> Result<J> {
    let mut out = vec![];
    for d in selected(home, project_id, None)? {
        let dir = to.join(&d.tool);
        match admin_call(&d, "POST", "/admin/backup", Some(&json!({"to": dir.to_string_lossy()}))) {
            Ok((200, v)) => out.push(
                json!({"tool": d.tool, "dir": dir.to_string_lossy(), "verification": v["verification"]["result"]}),
            ),
            Ok((_, v)) => out.push(json!({"tool": d.tool, "refused": v["error"]})),
            Err(_) => {
                // A stopped Guard: `geo-guard backup` reads its files (the host never links the Guard).
                let o = std::process::Command::new(guard_bin()?)
                    .args(["backup", "--config"])
                    .arg(d.dir.join("guard.toml"))
                    .arg("--to")
                    .arg(&dir)
                    .output()?;
                let v: J = serde_json::from_slice(&o.stdout).unwrap_or(J::Null);
                if o.status.code() == Some(1) || v.is_null() {
                    out.push(json!({"tool": d.tool, "refused": String::from_utf8_lossy(&o.stderr).trim()}));
                } else {
                    out.push(json!({"tool": d.tool, "dir": dir.to_string_lossy(), "verification": v["verification"]["result"], "stopped": true}));
                }
            }
        }
    }
    Ok(
        json!({"headline": "Backed up. Keep a copy of each anchor.json somewhere other than this computer.", "deployments": out}),
    )
}

#[cfg(test)]
mod port_and_login_tests {
    use super::*;

    fn home() -> (tempfile::TempDir, Home) {
        let t = tempfile::tempdir().unwrap();
        let h = Home::open(t.path()).unwrap();
        (t, h)
    }

    fn write_cfg(h: &Home, project: &str, tool: &str, listen: u16, admin: u16) -> PathBuf {
        let d = tool_dir(h, project, tool);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("guard.toml"),
            format!("listen = \"127.0.0.1:{listen}\"\nadmin_listen = \"127.0.0.1:{admin}\"\nmode = \"shadow\"\nupstream = \"x:1\"\n"),
        )
        .unwrap();
        d
    }

    /// A16: a pid in `guard.pid` that is not this deployment's Guard (an exit, a reboot, a reused pid) is never
    /// signalled, and the stale file is removed.
    #[test]
    fn stop_never_signals_a_pid_that_is_not_this_guard_and_clears_the_stale_file() {
        let (_t, h) = home();
        let free = |_: ()| std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let d = write_cfg(&h, "proj", "payments", free(()), free(()));
        let mut other = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        std::fs::write(d.join("guard.pid"), other.id().to_string()).unwrap();
        assert!(!guard_process(other.id() as i32, &d), "a sleep is not a Guard");
        let v = stop(&h, "proj").unwrap();
        assert_eq!(v["deployments"][0]["stopped"], json!(true), "{v}");
        assert_eq!(v["deployments"][0]["was_running"], json!(false), "{v}");
        assert!(v["not_stopped"].as_array().unwrap().is_empty(), "{v}");
        assert!(!d.join("guard.pid").exists(), "the stale pid file is removed");
        assert!(other.try_wait().unwrap().is_none(), "the unrelated process was not signalled");
        other.kill().unwrap();
        other.wait().unwrap();
        // A pid that no longer exists is not a Guard either.
        std::fs::write(d.join("guard.pid"), other.id().to_string()).unwrap();
        stop(&h, "proj").unwrap();
        assert!(!d.join("guard.pid").exists());
    }

    #[test]
    fn two_projects_whose_hashes_collide_get_different_ports() {
        let (_t, h) = home();
        // Find two project ids that hash to the same first pair.
        let mut seen = BTreeMap::new();
        let (a, b) = (0..5000)
            .find_map(|i| {
                let name = format!("proj-{i}");
                seen.insert(first_ports(&name, 0), name.clone()).map(|prev| (prev, name))
            })
            .expect("a collision among 5000 names in 450 slots");
        assert_eq!(first_ports(&a, 0), first_ports(&b, 0));
        let da = tool_dir(&h, &a, "payments");
        let pa = choose_ports(&h, &a, 0, &da).unwrap();
        write_cfg(&h, &a, "payments", pa.0, pa.1);
        let db = tool_dir(&h, &b, "payments");
        let pb = choose_ports(&h, &b, 0, &db).unwrap();
        assert_ne!(pa, pb);
        assert!(pa.0 != pb.0 && pa.1 != pb.1 && pa.0 != pb.1 && pa.1 != pb.0);
        // Kept: asking again for an existing configuration returns its pair.
        write_cfg(&h, &b, "payments", pb.0, pb.1);
        assert_eq!(choose_ports(&h, &b, 0, &db).unwrap(), pb);
        assert_eq!(choose_ports(&h, &a, 0, &da).unwrap(), pa);
    }

    #[test]
    fn a_port_something_else_is_using_is_skipped() {
        let (_t, h) = home();
        let name = "busy-project";
        let (first, _) = first_ports(name, 0);
        let _hold = std::net::TcpListener::bind(("127.0.0.1", first));
        let p = choose_ports(&h, name, 0, &tool_dir(&h, name, "payments")).unwrap();
        if _hold.is_ok() {
            assert_ne!(p.0, first);
        }
        assert!(bindable(p.0) && bindable(p.1));
    }

    #[test]
    fn the_linux_user_unit_is_written_only_with_confirm_and_never_enabled() {
        let (_t, h) = home();
        write_cfg(&h, "demo", "payments", 47500, 47501);
        let user = tempfile::tempdir().unwrap();
        let fake = user.path().join("geo-guard");
        let unit = user.path().join(".config/systemd/user/geo-guard-demo-payments.service");
        let r = login_item_for(&h, "demo", false, false, LoginOs::Linux, user.path(), Some(&fake)).unwrap();
        assert!(!unit.exists(), "nothing is written without --confirm");
        let text = r["deployments"][0]["would_write"].as_str().unwrap();
        assert!(
            text.contains("Type=notify") && text.contains("WatchdogSec=30") && text.contains("WantedBy=default.target")
        );
        assert!(text.contains(" run --config ") && text.contains("guard.toml"));
        let r = login_item_for(&h, "demo", true, false, LoginOs::Linux, user.path(), Some(&fake)).unwrap();
        assert_eq!(r["deployments"][0]["written"], json!(true));
        assert_eq!(std::fs::read_to_string(&unit).unwrap(), text);
        // Nothing but the unit file was created under the user's home: it was not enabled.
        let wants = user.path().join(".config/systemd/user/default.target.wants");
        assert!(!wants.exists());
        assert!(r["headline"].as_str().unwrap().contains("systemctl --user enable"));
        let r = login_item_for(&h, "demo", false, true, LoginOs::Linux, user.path(), Some(&fake)).unwrap();
        assert_eq!(r["deployments"][0]["removed"], json!(true));
        assert!(!unit.exists());
    }
}
