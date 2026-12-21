//! The controlled tool world (architecture §6.4): tool and model bindings
//! declared in `.geometer/tools.toml`, their doubles, and the HTTP gateways
//! that answer on the hostnames the application uses (route to double).
//!
//! Business semantics (intent keys, effect classes, receipt lookup) cannot
//! be inferred from tool names, so they are declared per operation; an
//! operation without an intent key is planned with deduplication marked
//! unsupported. Live bindings are refused: nothing here calls a real
//! provider or model.

use crate::runtime::{Env, dk};
use anyhow::{Context, Result, anyhow, bail};
use geo_contracts::intent::material;
use geo_contracts::json::parse;
use geo_contracts::*;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

pub const FILE: &str = ".geometer/tools.toml";
/// The same file inside a declarations directory (an external `.geometer/`).
pub const FILE_NAME: &str = "tools.toml";
/// Port the doubles listen on inside their inner network.
pub const DOUBLE_PORT: u32 = 8080;
/// Gateway admin port (loopback inside the gateway container only).
pub const ADMIN: &str = "127.0.0.1:9901";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    tool: Vec<ToolDecl>,
    #[serde(default)]
    model: Vec<ModelDecl>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolDecl {
    id: String,
    double: String,
    hosts: Vec<String>,
    /// Default 80, or 443 with `tls = true`.
    #[serde(default)]
    port: Option<u32>,
    /// R11 (ADR-0022): the application calls these hosts over `https://`; the gateway terminates
    /// TLS with a certificate from the environment's test CA. A binding on port 443 is a TLS endpoint.
    #[serde(default)]
    tls: bool,
    account: String,
    #[serde(default = "simulated")]
    fidelity: String,
    #[serde(default)]
    orders: BTreeMap<String, String>,
    /// Path of the tool's MCP (streamable HTTP) endpoint, if it has one.
    #[serde(default)]
    mcp_path: Option<String>,
    /// A provider dialect of the recording double (`stripe`: the simulated Stripe, modelled on its public docs).
    #[serde(default)]
    dialect: Option<String>,
    /// This tool shares the world (the one double, so the one ledger) of the named earlier tool: a provider
    /// reached by two hosts, REST and hosted MCP. Its operations join that double; its own hosts still answer.
    #[serde(default)]
    world: Option<String>,
    /// Recording HTTP double (`double = "http"`): a JSON file, relative to
    /// this tools file, with fixture `responses` by concrete `METHOD /path`
    /// and seeded `collections`.
    #[serde(default)]
    fixtures: Option<String>,
    /// Recording double: seeded resources that expire on the virtual clock
    /// (collection -> `{after, set, unset}`), armed at every reset.
    #[serde(default)]
    seed_expiry: BTreeMap<String, toml::Value>,
    /// In-process tools (ADR-0042): the tool world of an agent's own functions, reached by Geometer's
    /// hook inside the agent's process (recording double only). The gateway tells the hook which fault
    /// it permitted, and the double keeps an effect unknown unless the hook reports a run-context change.
    #[serde(default)]
    inprocess: bool,
    /// A twin learned from recorded calls (ADR-0053 M5): its label ("learned from N recorded calls on <date>"). The
    /// double then answers a route or tool it was never shown "not simulated: not in the recording".
    #[serde(default)]
    twin: Option<String>,
    #[serde(default)]
    operation: Vec<OpDecl>,
}

/// `[tool.operation.receipt]` in tools.toml (see [`geo_contracts::ReceiptLookup`]).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptDecl {
    by_identity: String,
    #[serde(default)]
    by_id: Option<String>,
    identity_field: String,
    identity_arg: String,
    #[serde(default)]
    status_field: Option<String>,
    #[serde(default)]
    confirmed: Vec<String>,
    #[serde(default)]
    pending: Vec<String>,
    #[serde(default)]
    failed: Vec<String>,
    #[serde(default)]
    ambiguous: Vec<String>,
    #[serde(default)]
    page_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpDecl {
    name: String,
    /// REST route `METHOD /path`.
    #[serde(default)]
    http: Option<String>,
    /// MCP tool name for this operation.
    #[serde(default)]
    mcp: Option<String>,
    /// `effect` (default), `read` (default for lists/gets) or `unknown`.
    #[serde(default)]
    effect_class: Option<String>,
    #[serde(default)]
    semantics: Option<String>,
    #[serde(default)]
    intent_key: Vec<String>,
    #[serde(default)]
    intent_unsupported: Option<String>,
    #[serde(default)]
    authority: Vec<String>,
    #[serde(default)]
    units: BTreeMap<String, String>,
    #[serde(default)]
    idempotency_key_header: Option<String>,
    #[serde(default)]
    idempotency_lifetime_seconds: Option<u64>,
    #[serde(default)]
    receipt_lookup: bool,
    /// The structured receipt lookup (M3, ADR-0039): how the provider's own record of the
    /// effect is found and which of its states count as confirmed. Implies `receipt_lookup`.
    #[serde(default)]
    receipt: Option<ReceiptDecl>,
    #[serde(default = "account_scope")]
    reset_scope: String,
    /// Argument fields naming the entity the operation touches (e.g.
    /// `["order_id"]`): the footprint key a controlled gateway offers. One
    /// key shape per tool; without it the scope is unknown.
    #[serde(default)]
    entity_key: Vec<String>,
    /// Zero-configuration onboarding: the operation has no entity fields in
    /// common with the tool's other operations, but its access (read/write)
    /// is known. The footprint is declared with an unknown scope, so a read
    /// stays a read (no lost-reply fault is offered) and conflicts
    /// conservatively with every write of the tool. Ignored with `entity_key`.
    #[serde(default)]
    keyless: bool,
    /// Fault classes (R7, ADR-0028): the request argument holding the parts of a
    /// multi-part operation (a controlled gateway then offers a partial effect:
    /// the recording double commits a strict prefix of the parts), and whether
    /// the operation acknowledges a message (its loss is an ack loss, not a lost request).
    #[serde(default)]
    parts: Option<String>,
    #[serde(default)]
    ack: bool,
    // Recording HTTP double only (see `double::recording` in the gateway):
    // what the operation does to the double's state and how it answers.
    #[serde(default)]
    creates: Option<String>,
    #[serde(default)]
    updates: Option<String>,
    #[serde(default)]
    deletes: Option<String>,
    #[serde(default)]
    lists: Option<String>,
    #[serde(default)]
    gets: Option<String>,
    #[serde(default)]
    resource: Option<toml::Value>,
    #[serde(default)]
    respond: Option<toml::Value>,
    #[serde(default)]
    status: Option<u16>,
    #[serde(default)]
    id_field: Option<String>,
    #[serde(default)]
    id_prefix: Option<String>,
    #[serde(default)]
    id_param: Option<String>,
    #[serde(default)]
    match_fields: Option<Vec<String>>,
    #[serde(default)]
    required: Vec<String>,
    /// Compare-and-set preconditions on the resource an `updates`/`deletes`
    /// operation targets (the double answers 409 and makes no effect).
    #[serde(default)]
    requires: BTreeMap<String, toml::Value>,
    #[serde(default)]
    requires_absent: Vec<String>,
    /// Fields an `updates` operation sets whatever the request says (`state = "closed"`).
    #[serde(default)]
    sets: BTreeMap<String, toml::Value>,
    /// Virtual-time expiry armed when the effect succeeds (`after`, `set`,
    /// `unset`), dispatch-time `guards` (readings the ledger records) and the
    /// request argument that makes them binding (`enforce_if`): R7 timers.
    #[serde(default)]
    expires: Option<toml::Value>,
    #[serde(default)]
    guards: Vec<toml::Value>,
    #[serde(default)]
    enforce_if: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    input_schema: Option<toml::Value>,
    /// Recording double, content negotiation (ADR-0025): the representations of the response the provider's
    /// description declares (media type -> `json` or `text`); the request's `Accept` header picks one.
    #[serde(default)]
    media: BTreeMap<String, String>,
    /// The operation whose items (`filename`, `patch`) a diff or patch representation is generated from.
    #[serde(default)]
    text_from: Option<String>,
    /// A twin's `gets`/`updates`/`deletes` of an id the recording never held: "not simulated" instead of "no such resource".
    #[serde(default)]
    unseen: bool,
    /// A twin's operation that replays only what was recorded: a JSON file of `{arguments, result}` entries.
    #[serde(default)]
    recorded: Option<toml::Value>,
    /// A twin whose recorded ids were whole numbers: new ones are the next whole number of the collection.
    #[serde(default)]
    int_ids: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelDecl {
    id: String,
    hosts: Vec<String>,
    #[serde(default)]
    port: Option<u32>,
    #[serde(default)]
    tls: bool,
    #[serde(default = "scripted")]
    stand_in: String,
    #[serde(default)]
    provider: Option<String>,
}

/// The binding's port: 80 by default, 443 for a TLS endpoint (`tls = true`); TLS on another port
/// is not supported (the port says the endpoint is TLS, and https clients use 443 unless the URL names one).
fn binding_port(id: &str, hosts: &[String], port: Option<u32>, tls: bool) -> Result<u32, String> {
    match (tls, port) {
        (true, None) | (true, Some(crate::tls::TLS_PORT)) => {
            match hosts.iter().find(|h| {
                h.is_empty()
                    || h.parse::<std::net::IpAddr>().is_ok()
                    || !h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
            }) {
                Some(h) => Err(format!("{id}: a TLS endpoint needs DNS hostnames; {h:?} is not one")),
                None => Ok(crate::tls::TLS_PORT),
            }
        }
        (true, Some(p)) => Err(format!("{id}: tls = true serves port 443, not {p}")),
        (false, Some(p)) => Ok(p),
        (false, None) => Ok(default_port()),
    }
}

fn default_port() -> u32 {
    80
}
fn simulated() -> String {
    "simulated".into()
}
fn account_scope() -> String {
    "account".into()
}
fn scripted() -> String {
    "scripted".into()
}

fn id(s: &str) -> Result<Id> {
    Id::new(s).map_err(|e| anyhow!("{s}: {e}"))
}

fn gap(spec: &mut EnvironmentSpec, subject: &str, reason: String) {
    let n = spec.gaps.len() + 1;
    spec.gaps.push(Gap {
        id: Id::new(format!("env-gap-{n}")).unwrap(),
        capability: Capability::Environment,
        subject: subject.into(),
        reason,
        needs_human: true,
    });
}

/// A ledger entry's dispatch-time readings (booleans and integers), if any.
fn readings(v: &serde_json::Value) -> Option<BTreeMap<String, Value>> {
    let m = v.as_object()?;
    let out: BTreeMap<String, Value> = m
        .iter()
        .filter_map(|(k, x)| {
            let v = match x {
                serde_json::Value::Bool(b) => Value::Bool(*b),
                serde_json::Value::Number(n) => Value::int(n.as_i64()? as i128),
                serde_json::Value::String(s) => Value::Str(s.clone()),
                _ => return None,
            };
            Some((k.clone(), v))
        })
        .collect();
    (!out.is_empty()).then_some(out)
}

/// Add the declared tool world to a plan. Problems become gaps; nothing is guessed.
pub fn attach(root: &Path, spec: &mut EnvironmentSpec) {
    attach_file(&root.join(FILE), spec)
}

/// [`attach`] from an explicit declarations file.
pub fn attach_file(p: &Path, spec: &mut EnvironmentSpec) {
    let Ok(text) = std::fs::read_to_string(p) else { return };
    match parse_file_at(&text, p.parent()) {
        Ok((tools, models, problems)) => {
            spec.tools = tools;
            spec.models = models;
            for (subject, reason) in problems {
                gap(spec, &subject, reason);
            }
        }
        Err(e) => gap(spec, FILE, format!("tool world not planned: {e:#}")),
    }
}

type Parsed = (Vec<ToolBinding>, Vec<ModelBinding>, Vec<(String, String)>);

pub fn parse_file(text: &str) -> Result<Parsed> {
    parse_file_at(text, None)
}

/// Seed key holding a recording double's spec (JSON), the double's declared
/// initial state: routes, fixtures and seeded collections.
pub const SPEC_SEED: &str = "double:spec";

/// Seed key naming the tool whose double a tool shares (see the `world` key of a tool).
pub const WORLD_SEED: &str = "double:world";

/// The tool whose double serves `t`: the one it names with `world`, else itself.
fn world_of(t: &ToolBinding) -> &str {
    t.seed.get(WORLD_SEED).map(String::as_str).unwrap_or_else(|| t.tool.as_str())
}

/// Route marker of an in-process tool binding (the gateway's `INPROCESS` route, ADR-0042).
pub const INPROCESS_ROUTE: &str = "INPROCESS";

/// Whether a tool binding is the tool world of an agent's in-process tools (ADR-0042).
pub fn is_inprocess(t: &ToolBinding) -> bool {
    t.routes.contains_key(&format!("{INPROCESS_ROUTE} *"))
}

fn json_of(v: &toml::Value) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
}

/// A JSON document given inline (a TOML table) or as a file relative to the
/// tools file.
fn json_or_file(v: &toml::Value, base: Option<&Path>, what: &str) -> Result<serde_json::Value> {
    match v {
        toml::Value::String(f) => {
            let base = base.ok_or_else(|| anyhow!("{what}: a file reference needs a tools file on disk"))?;
            let text = std::fs::read_to_string(base.join(f)).with_context(|| format!("{what}: reading {f}"))?;
            serde_json::from_str(&text).with_context(|| format!("{what}: {f} is not JSON"))
        }
        other => Ok(json_of(other)),
    }
}

/// [`parse_file`] with fixture files resolved against `base` (the directory
/// of the tools file).
pub fn parse_file_at(text: &str, base: Option<&Path>) -> Result<Parsed> {
    let f: File = toml::from_str(text).context("parsing .geometer/tools.toml")?;
    let mut problems = vec![];
    let mut tools = vec![];
    for t in f.tool {
        let fidelity = match t.fidelity.as_str() {
            "simulated" => Fidelity::Simulated,
            "provider_test_account" => Fidelity::ProviderTestAccount,
            "live" => {
                problems.push((t.id.clone(), "live tool bindings are never provisioned automatically".into()));
                continue;
            }
            other => bail!("{}: unknown fidelity {other}", t.id),
        };
        if fidelity != Fidelity::Simulated {
            problems
                .push((t.id.clone(), "provider test accounts are not supported yet; only simulated doubles".into()));
            continue;
        }
        if !matches!(t.double.as_str(), "payments" | "email" | "http") {
            problems.push((t.id.clone(), format!("no double of kind {}", t.double)));
            continue;
        }
        let port = match binding_port(&t.id, &t.hosts, t.port, t.tls) {
            Ok(p) => p,
            Err(e) => {
                problems.push((t.id.clone(), e));
                continue;
            }
        };
        let recording = t.double == "http";
        if !recording && t.fixtures.is_some() {
            bail!("{}: fixtures are for the recording HTTP double (double = \"http\")", t.id);
        }
        if recording && !t.orders.is_empty() {
            bail!("{}: orders seed the payments double; declare collections in the fixtures file", t.id);
        }
        if t.inprocess && !recording {
            bail!("{}: in-process tools are served by the recording HTTP double (double = \"http\")", t.id);
        }
        let mut contracts = vec![];
        let mut ops_json = vec![];
        let mut routes = BTreeMap::new();
        if t.inprocess {
            routes.insert(format!("{INPROCESS_ROUTE} *"), "1".to_string());
        }
        if let Some(p) = &t.mcp_path {
            routes.insert(format!("POST {p}"), "mcp".to_string());
        }
        for o in t.operation {
            if o.http.is_none() && o.mcp.is_none() {
                bail!("{}.{}: declare http and/or mcp", t.id, o.name);
            }
            let kinds = [&o.creates, &o.updates, &o.deletes, &o.lists, &o.gets].iter().filter(|k| k.is_some()).count();
            let recording_fields = kinds > 0
                || o.resource.is_some()
                || o.respond.is_some()
                || o.status.is_some()
                || o.id_field.is_some()
                || o.id_prefix.is_some()
                || o.id_param.is_some()
                || o.match_fields.is_some()
                || !o.required.is_empty()
                || !o.requires.is_empty()
                || !o.requires_absent.is_empty()
                || !o.sets.is_empty()
                || o.expires.is_some()
                || !o.guards.is_empty()
                || o.enforce_if.is_some()
                || o.input_schema.is_some()
                || !o.media.is_empty()
                || o.text_from.is_some()
                || o.unseen
                || o.recorded.is_some()
                || o.int_ids
                || o.parts.is_some();
            if o.parts.is_some() && o.creates.is_none() {
                bail!("{}.{}: parts need a creates operation (each part is a created resource)", t.id, o.name);
            }
            if !recording && recording_fields {
                bail!("{}.{}: state and response declarations are for the recording HTTP double", t.id, o.name);
            }
            if kinds > 1 {
                bail!("{}.{}: at most one of creates/updates/deletes/lists/gets", t.id, o.name);
            }
            let reads = o.lists.is_some() || o.gets.is_some();
            let effect_class = o.effect_class.clone().unwrap_or_else(|| if reads { "read" } else { "effect" }.into());
            if reads && effect_class != "read" {
                bail!("{}.{}: lists/gets are reads (effect_class = \"read\")", t.id, o.name);
            }
            if let Some(h) = &o.http {
                let (m, path) =
                    h.split_once(' ').ok_or_else(|| anyhow!("{}.{}: http must be 'METHOD /path'", t.id, o.name))?;
                routes.insert(format!("{} {}", m.to_ascii_uppercase(), path), o.name.clone());
            }
            if let Some(tool_name) = &o.mcp {
                if t.mcp_path.is_none() {
                    bail!("{}.{}: mcp tool without the tool's mcp_path", t.id, o.name);
                }
                routes.insert(format!("MCP {tool_name}"), o.name.clone());
            }
            if recording {
                let (method, path) = match &o.http {
                    Some(h) => {
                        let (m, p) = h.split_once(' ').unwrap_or_default();
                        (m.to_ascii_uppercase(), p.to_string())
                    }
                    None => (String::new(), String::new()),
                };
                let respond = o
                    .respond
                    .as_ref()
                    .map(|v| json_or_file(v, base, &format!("{}.{}.respond", t.id, o.name)))
                    .transpose()?;
                // A resource template is a table or (zero-configuration onboarding) a JSON file.
                let resource = o
                    .resource
                    .as_ref()
                    .map(|v| json_or_file(v, base, &format!("{}.{}.resource", t.id, o.name)))
                    .transpose()?;
                let recorded = o
                    .recorded
                    .as_ref()
                    .map(|v| json_or_file(v, base, &format!("{}.{}.recorded", t.id, o.name)))
                    .transpose()?;
                let input_schema = o
                    .input_schema
                    .as_ref()
                    .map(|v| json_or_file(v, base, &format!("{}.{}.input_schema", t.id, o.name)))
                    .transpose()?;
                ops_json.push(serde_json::json!({
                    "name": o.name, "method": method, "path": path, "effect": effect_class != "read",
                    "creates": o.creates, "updates": o.updates, "deletes": o.deletes, "lists": o.lists, "gets": o.gets,
                    "resource": resource, "respond": respond, "status": o.status,
                    "id_field": o.id_field, "id_prefix": o.id_prefix, "id_param": o.id_param, "parts": o.parts,
                    "match_fields": o.match_fields, "required": o.required,
                    "requires": o.requires.iter().map(|(k, v)| (k.clone(), json_of(v))).collect::<BTreeMap<_, _>>(),
                    "requires_absent": o.requires_absent,
                    "sets": o.sets.iter().map(|(k, v)| (k.clone(), json_of(v))).collect::<BTreeMap<_, _>>(),
                    "expires": o.expires.as_ref().map(json_of), "guards": o.guards.iter().map(json_of).collect::<Vec<_>>(),
                    "enforce_if": o.enforce_if,
                    "idempotency_header": o.idempotency_key_header, "mcp": o.mcp, "description": o.description,
                    "input_schema": input_schema, "media": o.media, "text_from": o.text_from,
                    "unseen": o.unseen, "recorded": recorded.unwrap_or(serde_json::json!([])), "int_ids": o.int_ids,
                }));
            }
            if let Some(field) = &o.parts {
                // `PARTS <op>` = the argument holding the parts (partial-effect faults).
                routes.insert(format!("PARTS {}", o.name), field.clone());
            }
            if o.ack {
                routes.insert(format!("ACK {}", o.name), "1".into());
            }
            if !o.entity_key.is_empty() || o.keyless {
                // Travels with the routes (`FOOTPRINT <op>` = `read|write:fields`).
                let access = if effect_class == "read" { "read" } else { "write" };
                routes.insert(format!("FOOTPRINT {}", o.name), format!("{access}:{}", o.entity_key.join(",")));
            }
            let intent_key = match (&o.intent_unsupported, o.intent_key.is_empty()) {
                (Some(r), _) => IntentKey::Unsupported { reason: r.clone() },
                (None, true) => IntentKey::Unsupported { reason: "no intent key declared".into() },
                (None, false) => IntentKey::Fields { names: o.intent_key.clone() },
            };
            contracts.push(ToolContract {
                tool: id(&t.id)?,
                operation: o.name.clone(),
                semantics: o.semantics.unwrap_or_else(|| format!("{}/1", o.name)),
                input_schema: None,
                effect_class: match effect_class.as_str() {
                    "read" => EffectClass::Read,
                    "effect" => EffectClass::Effect,
                    _ => EffectClass::Unknown,
                },
                intent_key,
                authority: o.authority,
                units: o.units,
                provider_idempotency: o
                    .idempotency_key_header
                    .map(|k| ProviderIdempotency { key_field: k, lifetime_seconds: o.idempotency_lifetime_seconds }),
                // A structured declaration always implies the legacy flag (its readers keep working).
                receipt_lookup: o.receipt_lookup || o.receipt.is_some(),
                fidelity,
                reset_scope: o.reset_scope,
                receipt: o.receipt.map(|r| ReceiptLookup {
                    v: 1,
                    by_identity: r.by_identity,
                    by_id: r.by_id,
                    identity_field: r.identity_field,
                    identity_arg: r.identity_arg,
                    status_field: r.status_field,
                    confirmed: r.confirmed,
                    pending: r.pending,
                    failed: r.failed,
                    ambiguous: r.ambiguous,
                    page_cursor: r.page_cursor,
                }),
            });
        }
        let mut seed: BTreeMap<String, String> = t.orders.into_iter().map(|(k, v)| (format!("order:{k}"), v)).collect();
        if recording {
            let fx = match &t.fixtures {
                Some(f) => json_or_file(&toml::Value::String(f.clone()), base, &format!("{}.fixtures", t.id))?,
                None => serde_json::json!({}),
            };
            if let Some(extra) =
                fx.as_object().and_then(|o| o.keys().find(|k| !matches!(k.as_str(), "responses" | "collections")))
            {
                bail!("{}.fixtures: unknown key {extra} (responses, collections)", t.id);
            }
            let spec = serde_json::json!({
                "tool": t.id, "account": t.account, "mcp_path": t.mcp_path, "operations": ops_json,
                "responses": fx.get("responses").cloned().unwrap_or(serde_json::json!({})),
                "collections": fx.get("collections").cloned().unwrap_or(serde_json::json!({})),
                "seed_expiry": t.seed_expiry.iter().map(|(k, v)| (k.clone(), json_of(v))).collect::<BTreeMap<_, _>>(),
                "inprocess": t.inprocess, "dialect": t.dialect, "twin": t.twin,
            });
            seed.insert(SPEC_SEED.into(), serde_json::to_string(&spec)?);
        }
        if let Some(w) = &t.world {
            seed.insert(WORLD_SEED.into(), w.clone());
        }
        tools.push(ToolBinding {
            tool: id(&t.id)?,
            double: t.double,
            hosts: t.hosts,
            port,
            account: id(&t.account)?,
            fidelity,
            contracts,
            routes,
            seed,
        });
    }
    // Tools that share a world (REST and hosted MCP of one provider): their operations join the first tool's
    // double, which then keeps one ledger and one set of collections for the provider.
    for i in 0..tools.len() {
        let Some(w) = tools[i].seed.get(WORLD_SEED).cloned() else { continue };
        let Some(j) = tools.iter().position(|x| x.tool.as_str() == w && !x.seed.contains_key(WORLD_SEED)) else {
            bail!("{}: world = {w:?} names no earlier tool of its own", tools[i].tool);
        };
        let from: serde_json::Value =
            tools[i].seed.get(SPEC_SEED).and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        let mut to: serde_json::Value =
            tools[j].seed.get(SPEC_SEED).and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        if let (Some(a), Some(b)) = (to["operations"].as_array_mut(), from["operations"].as_array()) {
            a.extend(b.iter().cloned());
        }
        if to["mcp_path"].is_null() {
            to["mcp_path"] = from["mcp_path"].clone();
        }
        tools[j].seed.insert(SPEC_SEED.into(), serde_json::to_string(&to)?);
    }
    let mut models = vec![];
    for m in f.model {
        if m.stand_in != "scripted" {
            problems.push((m.id.clone(), format!("no model stand-in {}", m.stand_in)));
            continue;
        }
        let port = match binding_port(&m.id, &m.hosts, m.port, m.tls) {
            Ok(p) => p,
            Err(e) => {
                problems.push((m.id.clone(), e));
                continue;
            }
        };
        models.push(ModelBinding { id: id(&m.id)?, hosts: m.hosts, port, stand_in: m.stand_in, provider: m.provider });
    }
    Ok((tools, models, problems))
}

/// How the model gateway runs in this environment.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ModelMode {
    /// Forward to the local stand-in and keep a tape.
    #[default]
    Record,
    /// Answer only from this tape (JSON lines); no upstream exists.
    Replay(String),
}

/// The receipt of one entry of a double's own ledger (`/__geo/ledger`): what the provider did, read around the
/// application, with the intent derived from the contract's key and never from argument equality. Shared by the
/// environment and by `geo mcp try`'s pack world.
pub fn receipt_of(
    tool: &Id,
    account: &Id,
    contract: Option<&ToolContract>,
    e: &serde_json::Value,
    ctx: &ExecutionContext,
) -> Result<EffectReceipt> {
    let op = e["operation"].as_str().unwrap_or_default().to_string();
    let args = match parse(e["args"].to_string().as_bytes()) {
        Ok(j) => match Value::from_plain_json(&j) {
            Value::Map(m) => m,
            _ => BTreeMap::new(),
        },
        Err(_) => BTreeMap::new(),
    };
    let intent =
        contract.and_then(|c| material(c, None, account, &args).ok()).map(|m| geo_contracts::intent::intent_id(&m));
    let arguments = match geo_gateway_redact(&Value::Map(args.clone())) {
        Value::Map(m) => m,
        _ => BTreeMap::new(),
    };
    let eid = e["id"].as_str().unwrap_or("effect").to_string();
    Ok(EffectReceipt {
        id: id(&format!("{tool}.{eid}"))?,
        context: ctx.clone(),
        attempt: None,
        intent,
        provider: tool.clone(),
        operation: op,
        provider_account: account.clone(),
        provider_effect: Some(eid),
        arguments,
        status: match e["status"].as_str() {
            Some("committed") => EffectStatus::Committed,
            Some("aborted") => EffectStatus::Aborted,
            Some("pending") => EffectStatus::Pending,
            _ => EffectStatus::Unknown,
        },
        strength: if contract.is_some_and(|c| c.receipt_lookup) {
            EvidenceStrength::Proven
        } else {
            EvidenceStrength::Inferred
        },
        observed_by: id(&format!("double-ledger.{tool}"))?,
        // What the provider observed at dispatch (R7 timers): a virtual
        // clock reading and whether the cited approval/lease was valid.
        readings: readings(&e["readings"]),
    })
}

fn double_name(env: &Env, tool: &str) -> String {
    format!("geo-{}-{tool}-double", env.state.instance)
}

impl Env {
    /// Start doubles and their gateways. Called during provisioning, before
    /// applications start, so tool hostnames resolve from the first request.
    pub(crate) fn start_tool_world(&mut self, log: &dyn Fn(&str)) -> Result<()> {
        if self.spec.tools.is_empty() && self.spec.models.is_empty() {
            return Ok(());
        }
        self.ensure_gateway_image()?;
        self.ensure_tls_ca(log)?; // R11: a test CA when any binding is a TLS endpoint
        let image = self.state.gateway_image.clone().context("gateway image")?;
        for t in self.spec.tools.clone() {
            log(&format!("tool {} ({} double, account {}) on {}", t.tool, t.double, t.account, t.hosts.join(", ")));
            let world = world_of(&t).to_string();
            let shared = world != t.tool.as_str();
            let inner = format!("geo-inner-{}-{}", self.state.instance, world);
            let name = double_name(self, &world);
            if shared {
                // One provider, one double: this tool's hosts are answered by its gateway in front of the first tool's double.
                log(&format!("tool {} shares the world of {world}", t.tool));
                self.state.containers.insert(format!("tool:{}", t.tool), name.clone());
            } else {
                let mut a = vec!["network".to_string(), "create".into(), "--internal".into()];
                a.extend(self.label_args("env-network"));
                a.push(inner.clone());
                dk(&a.iter().map(String::as_str).collect::<Vec<_>>())?;
                let mut a: Vec<String> =
                    vec!["run".into(), "-d".into(), "--name".into(), name.clone(), "--network".into(), inner.clone()];
                a.extend(self.label_args("env-double"));
                a.extend(["--label".into(), format!("{}={}", crate::runtime::LABEL_SERVICE, t.tool)]);
                if let Some(spec) = t.seed.get(SPEC_SEED) {
                    // The recording HTTP double reads its declared routes and fixtures here.
                    a.extend(["-e".into(), format!("GEO_DOUBLE_SPEC={spec}")]);
                }
                a.extend([
                    image.clone(),
                    "double".into(),
                    "--listen".into(),
                    format!("0.0.0.0:{DOUBLE_PORT}"),
                    "--account".into(),
                    t.account.to_string(),
                ]);
                for (k, v) in &t.seed {
                    if let Some(o) = k.strip_prefix("order:") {
                        a.extend(["--order".into(), format!("{o}={v}")]);
                    }
                }
                dk(&a.iter().map(String::as_str).collect::<Vec<_>>())?;
                self.state.containers.insert(format!("tool:{}", t.tool), name.clone());
            }
            let mut routes: Vec<String> = t.routes.iter().map(|(k, v)| format!("{k}={v}")).collect();
            // Sandbox Guard: per-call rules about this tool travel as
            // canonical RuleVersions; the gateway re-verifies their digests.
            for r in self.opts.guard.iter().filter(|r| guards_tool(r, t.tool.as_str())) {
                routes.push(format!("#guard {}", String::from_utf8_lossy(&r.encode())));
            }
            self.start_http_gateway(
                t.tool.as_str(),
                &t.hosts,
                t.port,
                &inner,
                Some(format!("{name}:{DOUBLE_PORT}")),
                "tool",
                &routes,
            )?;
            self.wait_http(&name, "/__geo/digest")?;
            let d = self.tool_digest(t.tool.as_str())?;
            self.state.baseline.insert(format!("tool:{}", t.tool), (d, true));
        }
        for m in self.spec.models.clone() {
            let inner = format!("geo-inner-{}-{}", self.state.instance, m.id);
            let mut a = vec!["network".to_string(), "create".into(), "--internal".into()];
            a.extend(self.label_args("env-network"));
            a.push(inner.clone());
            dk(&a.iter().map(String::as_str).collect::<Vec<_>>())?;
            match self.opts.model_mode.clone() {
                ModelMode::Record => {
                    log(&format!(
                        "model {} recording from the local scripted stand-in on {}",
                        m.id,
                        m.hosts.join(", ")
                    ));
                    let name = format!("geo-{}-{}-standin", self.state.instance, m.id);
                    let mut a: Vec<String> = vec![
                        "run".into(),
                        "-d".into(),
                        "--name".into(),
                        name.clone(),
                        "--network".into(),
                        inner.clone(),
                    ];
                    a.extend(self.label_args("env-double"));
                    a.extend([image.clone(), "model".into(), "--listen".into(), format!("0.0.0.0:{DOUBLE_PORT}")]);
                    dk(&a.iter().map(String::as_str).collect::<Vec<_>>())?;
                    self.state.containers.insert(format!("model:{}", m.id), name.clone());
                    self.start_http_gateway(
                        m.id.as_str(),
                        &m.hosts,
                        m.port,
                        &inner,
                        Some(format!("{name}:{DOUBLE_PORT}")),
                        "record",
                        &[],
                    )?;
                }
                ModelMode::Replay(tape) => {
                    log(&format!("model {} replaying a recorded tape (no upstream) on {}", m.id, m.hosts.join(", ")));
                    self.start_http_gateway(m.id.as_str(), &m.hosts, m.port, &inner, None, "replay", &[])?;
                    self.load_tape(m.id.as_str(), &tape)?;
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn start_http_gateway(
        &mut self,
        service: &str,
        hosts: &[String],
        port: u32,
        inner: &str,
        upstream: Option<String>,
        mode: &str,
        routes: &[String],
    ) -> Result<()> {
        let name = format!("geo-{}-{service}-gw", self.state.instance);
        // R11: a TLS gateway is created, given its leaf certificate by `docker cp`, then started
        // (never through arguments or the environment, which `docker inspect` shows).
        let tls = crate::tls::is_tls_port(port);
        let leaf = if tls { Some(self.issue_gateway_leaf(hosts)?) } else { None };
        let mut a: Vec<String> = vec![if tls { "create".into() } else { "run".into() }];
        if !tls {
            a.push("-d".into());
        }
        a.extend(["--name".into(), name.clone(), "--network".into(), self.state.network.clone()]);
        for h in hosts {
            a.extend(["--network-alias".into(), h.clone()]);
        }
        a.extend(self.label_args("env-gateway"));
        a.extend(["--label".into(), format!("{}={service}", crate::runtime::LABEL_SERVICE)]);
        a.push(self.state.gateway_image.clone().context("gateway image")?);
        a.extend([
            "http".into(),
            "--listen".into(),
            format!("0.0.0.0:{port}"),
            "--admin".into(),
            ADMIN.into(),
            "--service".into(),
            service.into(),
            "--mode".into(),
            mode.into(),
            "--control".into(),
            crate::gateway::CONTROL_SOCKET.into(),
            "--session".into(),
            self.state.instance.clone(),
            "--generation".into(),
            self.state.generation.max(1).to_string(),
        ]);
        if let Some(u) = upstream {
            a.extend(["--upstream".into(), u]);
        }
        if tls {
            a.extend(["--tls-cert".into(), "/tls/leaf.pem".into(), "--tls-key".into(), "/tls/leaf.key".into()]);
            for h in hosts {
                a.extend(["--tls-name".into(), h.to_ascii_lowercase()]);
            }
        }
        if mode == "tool" && self.opts.controlled {
            a.push("--controlled".into());
        }
        let mut guarded = false;
        for r in routes {
            match r.strip_prefix("#guard ") {
                Some(rule) => {
                    a.extend(["--guard-rule".into(), rule.to_string()]);
                    guarded = true;
                }
                None => a.extend(["--route".into(), r.clone()]),
            }
        }
        if guarded {
            a.extend(["--guard-mode".into(), self.opts.guard_mode.clone()]);
        }
        dk(&a.iter().map(String::as_str).collect::<Vec<_>>())?;
        if let Some(scratch) = leaf {
            let r = self.copy_gateway_leaf(&name, &scratch).and_then(|_| dk(&["start", &name]).map(|_| ()));
            if let Err(e) = r {
                // A created container that never started still belongs to this environment.
                let _ = dk(&["rm", "-f", &name]);
                return Err(e.context(format!("starting the TLS gateway of {service}")));
            }
        }
        dk(&["network", "connect", inner, &name])?;
        self.state.gateways.insert(service.to_string(), (name.clone(), inner.to_string()));
        self.wait_http(&name, "/__geo/tape")?;
        Ok(())
    }

    /// One request inside a container with the embedded client (the images
    /// are `FROM scratch`; nothing else is there).
    pub(crate) fn fetch_in(&self, container: &str, method: &str, url: &str, body: Option<&[u8]>) -> Result<Vec<u8>> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut c = Command::new(std::env::var("GEO_DOCKER").unwrap_or_else(|_| "docker".into()))
            .args(["exec", "-i", container, "/geo-gateway", "fetch", method, url])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(b) = body {
            c.stdin.take().unwrap().write_all(b)?;
        } else {
            drop(c.stdin.take());
        }
        let out = c.wait_with_output()?;
        if !out.status.success() {
            bail!("{container}: {method} {url}: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(out.stdout)
    }

    fn wait_http(&self, container: &str, path: &str) -> Result<()> {
        let url = if container.ends_with("-gw") {
            format!("http://{ADMIN}{path}")
        } else {
            format!("http://127.0.0.1:{DOUBLE_PORT}{path}")
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            match self.fetch_in(container, "GET", &url, None) {
                Ok(_) => return Ok(()),
                Err(e) if std::time::Instant::now() > deadline => {
                    return Err(e.context(format!("{container} not ready")));
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(200)),
            }
        }
    }

    fn double_container(&self, tool: &str) -> Result<String> {
        self.state.containers.get(&format!("tool:{tool}")).cloned().ok_or_else(|| anyhow!("no double for {tool}"))
    }

    fn double_get(&self, tool: &str, path: &str) -> Result<serde_json::Value> {
        let b = self.fetch_in(
            &self.double_container(tool)?,
            "GET",
            &format!("http://127.0.0.1:{DOUBLE_PORT}{path}"),
            None,
        )?;
        Ok(serde_json::from_slice(&b)?)
    }

    /// `GET path` on every tool's double, side by side (one `docker exec`
    /// each), in the order of the spec's tools.
    fn double_get_all(&self, path: &str) -> Vec<Result<serde_json::Value>> {
        std::thread::scope(|sc| {
            let hs: Vec<_> =
                self.spec.tools.iter().map(|t| sc.spawn(move || self.double_get(t.tool.as_str(), path))).collect();
            hs.into_iter().map(|h| h.join().expect("double read thread")).collect()
        })
    }

    /// What the in-process hook reported for each in-process tool binding in this trial (ADR-0042):
    /// `[(tool, {runs, calls})]` — the processes registered (framework, version, tools observed and not
    /// observed, with why) and every call it offered with its outcome.
    pub fn inprocess_reports(&self) -> Vec<(String, serde_json::Value)> {
        self.spec
            .tools
            .iter()
            .filter(|t| is_inprocess(t))
            .filter_map(|t| self.double_get(t.tool.as_str(), "/__geo/inprocess").ok().map(|v| (t.tool.to_string(), v)))
            .collect()
    }

    /// The in-process tools' ledger effects with their raw arguments, as the double recorded them
    /// (`[(tool, effect)]`; an effect has `id`, `operation`, `args`, `status`).
    pub fn inprocess_effects(&self) -> Vec<(String, serde_json::Value)> {
        let mut out = vec![];
        for t in self.spec.tools.iter().filter(|t| is_inprocess(t)) {
            let Ok(l) = self.double_get(t.tool.as_str(), "/__geo/ledger") else { continue };
            for e in l["effects"].as_array().cloned().unwrap_or_default() {
                if e["inprocess"].is_object() {
                    out.push((t.tool.to_string(), e));
                }
            }
        }
        out
    }

    pub fn tool_digest(&self, tool: &str) -> Result<String> {
        Ok(self.double_get(tool, "/__geo/digest")?["digest"].as_str().unwrap_or_default().to_string())
    }

    /// Every request a recording double answered (declared or not, matched or
    /// not), with request/response digests and the effect it produced; empty
    /// for doubles without a request log.
    pub fn tool_requests(&self, tool: &str) -> Result<Vec<serde_json::Value>> {
        Ok(self
            .double_get(tool, "/__geo/requests")
            .map(|v| v["requests"].as_array().cloned().unwrap_or_default())
            .unwrap_or_default())
    }

    /// Tools whose recording double has resources that expire on its virtual
    /// clock (a seeded expiry or an operation that arms one): the tools a
    /// controlling host may have timers to offer for.
    pub fn timer_tools(&self) -> Vec<String> {
        self.spec
            .tools
            .iter()
            .filter(|t| {
                t.seed.get(SPEC_SEED).and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok()).is_some_and(|s| {
                    s["seed_expiry"].as_object().is_some_and(|m| !m.is_empty())
                        || s["operations"].as_array().is_some_and(|ops| ops.iter().any(|o| !o["expires"].is_null()))
                })
            })
            .map(|t| t.tool.to_string())
            .collect()
    }

    /// Armed timers of a recording double and its virtual clock: `(now,
    /// [(timer key, collection, id, deadline)])`, earliest deadline first.
    pub fn tool_timers(&self, tool: &str) -> Result<(u64, Vec<(String, u64)>)> {
        let v = self.double_get(tool, "/__geo/timers")?;
        let mut out: Vec<(String, u64)> = v["timers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| Some((t["timer"].as_str()?.to_string(), t["deadline"].as_u64()?)))
            .collect();
        out.sort_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
        Ok((v["now"].as_u64().unwrap_or(0), out))
    }

    /// Expire one armed timer of a recording double (the host controls its
    /// virtual clock): the resource's expiry fields are written and the clock
    /// moves to the timer's deadline. Returns the clock afterwards.
    pub fn tool_expire(&self, tool: &str, timer: &str) -> Result<u64> {
        let body = serde_json::json!({"timer": timer});
        let b = self.fetch_in(
            &self.double_container(tool)?,
            "POST",
            &format!("http://127.0.0.1:{DOUBLE_PORT}/__geo/expire"),
            Some(body.to_string().as_bytes()),
        )?;
        let v: serde_json::Value = serde_json::from_slice(&b)?;
        v["now"].as_u64().context("expire reply without a clock")
    }

    /// The double's state projection (e.g. orders with refunded totals).
    pub fn tool_state(&self, tool: &str) -> Result<serde_json::Value> {
        self.double_get(tool, "/__geo/state")
    }

    /// The worlds of the simulated providers (tools with a dialect), for the problem story's ledger diff: their
    /// provider name, the collections they started from and the collections now, read from the double itself.
    /// `None` when no tool has a dialect.
    pub fn provider_states(&self) -> Option<serde_json::Value> {
        let mut out = serde_json::Map::new();
        for t in &self.spec.tools {
            let Some(spec) = t.seed.get(SPEC_SEED).and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
            else {
                continue;
            };
            let Some(dialect) = spec["dialect"].as_str() else { continue };
            if t.seed.contains_key(WORLD_SEED) {
                continue; // read once, from the tool whose double it is
            }
            if let Ok(now) = self.tool_state(t.tool.as_str()) {
                out.insert(
                    t.tool.to_string(),
                    serde_json::json!({"provider": dialect, "before": spec["collections"], "after": now["collections"],
                        "webhooks": now["webhooks"].as_array().map_or(0, Vec::len)}),
                );
            }
        }
        (!out.is_empty()).then_some(serde_json::Value::Object(out))
    }

    /// What each twin (ADR-0053 M5) in this environment says of itself, read from its double: its label and the calls
    /// it answered "not simulated: not in the recording" so far (method, path or tool). Empty when no tool is a twin.
    pub fn twin_states(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut out = serde_json::Map::new();
        for t in &self.spec.tools {
            let is_twin = t
                .seed
                .get(SPEC_SEED)
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                .is_some_and(|s| s["twin"].is_string());
            if !is_twin {
                continue;
            }
            if let Ok(now) = self.tool_state(t.tool.as_str())
                && now["twin"].is_object()
            {
                out.insert(t.tool.to_string(), now["twin"].clone());
            }
        }
        out
    }

    /// Effect receipts from every double's own ledger (read around the
    /// gateway: independent of what the application was told). Intents are
    /// derived from the tool contracts, never from argument equality.
    pub fn receipts(&self) -> Result<Vec<EffectReceipt>> {
        let mut out = vec![];
        let ctx = ExecutionContext::TestTrial {
            campaign: None,
            trial: Id::new(format!("gen-{}", self.state.generation.max(1)))?,
            generation: Some(self.state.generation.max(1)),
        };
        let ledgers = self.double_get_all("/__geo/ledger");
        for (t, ledger) in self.spec.tools.iter().zip(ledgers) {
            let ledger = ledger?;
            for e in ledger["effects"].as_array().cloned().unwrap_or_default() {
                let op = e["operation"].as_str().unwrap_or_default().to_string();
                let contract = t.contracts.iter().find(|c| c.operation == op);
                // Tools sharing one double each report only the effects of their own operations.
                if contract.is_none() && self.spec.tools.iter().any(|x| world_of(x) == world_of(t) && x.tool != t.tool)
                {
                    continue;
                }
                out.push(receipt_of(&t.tool, &t.account, contract, &e, &ctx)?);
            }
        }
        Ok(out)
    }

    /// Approve one exact call as a human approver would (test authority).
    pub fn approve(&self, tool: &str, operation: &str, call: &serde_json::Value, approver: &str) -> Result<String> {
        let body = serde_json::json!({"tool": tool, "operation": operation, "call": call, "approver": approver});
        let b = self.fetch_in(
            &self.double_container(tool)?,
            "POST",
            &format!("http://127.0.0.1:{DOUBLE_PORT}/__geo/approve"),
            Some(body.to_string().as_bytes()),
        )?;
        let v: serde_json::Value = serde_json::from_slice(&b)?;
        v["id"].as_str().map(str::to_string).context("approval id")
    }

    /// Approvals the tool's approval authority has issued (with their use).
    pub fn approvals(&self) -> Result<Vec<Approval>> {
        let mut out = vec![];
        let all = self.double_get_all("/__geo/approvals");
        for v in all {
            let v = v?;
            for a in v["approvals"].as_array().cloned().unwrap_or_default() {
                let (Some(aid), Some(tool), Some(op), Some(call), Some(approver)) = (
                    a["id"].as_str(),
                    a["tool"].as_str(),
                    a["operation"].as_str(),
                    a["call"].as_str(),
                    a["approver"].as_str(),
                ) else {
                    continue;
                };
                out.push(Approval {
                    id: id(aid)?,
                    tool: id(tool)?,
                    operation: op.into(),
                    call: Digest::parse(call).context("approval digest")?,
                    approver: id(approver)?,
                    consumed_by: a["consumed_by"].as_str().map(str::to_string),
                });
            }
        }
        Ok(out)
    }

    /// Every tool contract in this environment.
    pub fn tool_contracts(&self) -> Vec<ToolContract> {
        self.spec.tools.iter().flat_map(|t| t.contracts.clone()).collect()
    }

    /// The recorded model exchanges of the current trial (JSON lines).
    /// Known secret values in recorded prompts are replaced by references;
    /// replay matching uses the digest taken before redaction.
    pub fn model_tape(&self, model: &str) -> Result<String> {
        let (gw, _) = self.state.gateways.get(model).cloned().ok_or_else(|| anyhow!("no model gateway {model}"))?;
        let raw = self.fetch_in(&gw, "GET", &format!("http://{ADMIN}/__geo/tape"), None).map_err(|e| {
            if format!("{e:#}").contains("body too large") {
                // Said as a reason the check can show, never as a bare transport error.
                // (The bound is the gateway's `MAX_TAPE_BODY`, 512 MB.)
                anyhow!(
                    "the recorded model traffic of this run is larger than Geometer keeps (512 MB), so the run could not be judged; shorten the agent's task or its prompts"
                )
            } else {
                e
            }
        })?;
        let raw = String::from_utf8(raw)?;
        let mut out = String::new();
        for line in raw.lines().filter(|l| !l.trim().is_empty()) {
            let mut v: serde_json::Value = serde_json::from_str(line)?;
            let req = geo_contracts::redact::redact_text(&v["request"].to_string(), &self.opts.secrets.0);
            v["request"] = serde_json::from_str(&req).unwrap_or(serde_json::Value::Null);
            out.push_str(&v.to_string());
            out.push('\n');
        }
        Ok(out)
    }

    /// The endpoint policy the tool world enforces for application containers:
    /// tool and model hostnames are gateway aliases on an internal network
    /// (route to double); everything else has no route.
    pub fn endpoint_policy(&self) -> EndpointPolicy {
        let mut rules = vec![];
        for t in &self.spec.tools {
            for h in &t.hosts {
                rules.push(EndpointRule {
                    host: h.clone(),
                    ports: vec![t.port],
                    action: EndpointAction::RouteToDouble,
                    target: Some(t.tool.clone()),
                });
            }
        }
        for m in &self.spec.models {
            for h in &m.hosts {
                rules.push(EndpointRule {
                    host: h.clone(),
                    ports: vec![m.port],
                    action: EndpointAction::RouteToDouble,
                    target: Some(m.id.clone()),
                });
            }
        }
        let recorded = matches!(self.opts.model_mode, ModelMode::Replay(_)) || !self.spec.models.is_empty();
        EndpointPolicy {
            purpose: EndpointPurpose::Test,
            default: EndpointAction::Deny,
            rules,
            model_access: if recorded { ModelAccess::Recorded } else { ModelAccess::None },
            enforcement: "internal trial network without egress; tool/model hostnames are gateway network aliases; other names get NXDOMAIN from the logging resolver".into(),
        }
    }

    pub fn load_tape(&self, model: &str, tape: &str) -> Result<()> {
        let (gw, _) = self.state.gateways.get(model).cloned().ok_or_else(|| anyhow!("no model gateway {model}"))?;
        self.fetch_in(&gw, "PUT", &format!("http://{ADMIN}/__geo/tape"), Some(tape.as_bytes()))?;
        Ok(())
    }

    /// Reset tool ledgers and verify each against its provisioning digest.
    /// Model replay cursors move with the gateway generation.
    pub(crate) fn reset_tools(&mut self, skip: &[String], fenced: bool) -> Vec<ResetParticipant> {
        // One reset and one digest per double, each through `docker exec`:
        // the doubles are independent, so they run side by side.
        let this = &*self;
        let mut out: Vec<ResetParticipant> = std::thread::scope(|sc| {
            let hs: Vec<_> = this
                .spec
                .tools
                .iter()
                .map(|t| {
                    sc.spawn(move || {
                        let key = format!("tool:{}", t.tool);
                        if skip.iter().any(|s| s == t.tool.as_str()) {
                            return ResetParticipant {
                                resource: t.tool.clone(),
                                method: "skipped".into(),
                                verified: false,
                                detail: "skipped: effect ledger, idempotency keys and outbox from the previous trial may remain"
                                    .into(),
                            };
                        }
                        let base = this.state.baseline.get(&key).map(|b| b.0.clone()).unwrap_or_default();
                        let r = this
                            .double_container(t.tool.as_str())
                            .and_then(|c| {
                                this.fetch_in(
                                    &c,
                                    "POST",
                                    &format!("http://127.0.0.1:{DOUBLE_PORT}/__geo/reset"),
                                    Some(b"{}"),
                                )
                            })
                            .and_then(|_| this.tool_digest(t.tool.as_str()));
                        match r {
                            Ok(d) if d == base => ResetParticipant {
                                resource: t.tool.clone(),
                                method: "ledger_reset".into(),
                                verified: true,
                                detail: format!(
                                    "effect ledger and idempotency keys cleared; state digest equals baseline {}",
                                    &d[..19.min(d.len())]
                                ),
                            },
                            Ok(d) => ResetParticipant {
                                resource: t.tool.clone(),
                                method: "ledger_reset".into(),
                                verified: false,
                                detail: format!("state digest {d} differs from baseline {base}"),
                            },
                            Err(e) => ResetParticipant {
                                resource: t.tool.clone(),
                                method: "failed".into(),
                                verified: false,
                                detail: format!("{e:#}"),
                            },
                        }
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().expect("tool reset thread")).collect()
        });
        for m in &self.spec.models {
            // Supplied-conversation scripts belong to one trial.
            let scripts = match self.state.containers.get(&format!("model:{}", m.id)) {
                Some(c) => self
                    .fetch_in(c, "POST", &format!("http://127.0.0.1:{DOUBLE_PORT}/__geo/reset"), Some(b"{}"))
                    .map_err(|e| format!("{e:#}"))
                    .and_then(|_| {
                        // Scripts the host serves every trial (model-upgrade samples) are loaded
                        // again, so a reset leaves exactly them and nothing from the last trial.
                        for (user, turns) in &self.opts.model_scripts {
                            self.load_model_script(m.id.as_str(), user, turns).map_err(|e| format!("{e:#}"))?;
                        }
                        Ok(if self.opts.model_scripts.is_empty() {
                            "; conversation scripts cleared"
                        } else {
                            "; conversation scripts cleared and the host's scripts loaded"
                        })
                    }),
                None => Ok(""),
            };
            // The gateway learns the new generation over its control channel;
            // without an attached collector the cursor would not move.
            out.push(ResetParticipant {
                resource: m.id.clone(),
                method: "cursor_reset".into(),
                verified: fenced && scripts.is_ok(),
                detail: match (&scripts, fenced) {
                    (Err(e), _) => format!("clearing the stand-in's conversation scripts failed: {e}"),
                    (Ok(s), true) => format!(
                        "replay cursor and recording restart at the new trial generation (fenced over the control channel){s}"
                    ),
                    (Ok(_), false) => "gateway not attached: replay cursor and tape may carry over".into(),
                },
            });
        }
        out
    }
}

/// Receipts keep the provider-recorded arguments, redacted like observations.
fn geo_gateway_redact(v: &Value) -> Value {
    use geo_contracts::redact::{is_secret_key, looks_like_credential};
    match v {
        Value::Map(m) => Value::Map(
            m.iter()
                .map(|(k, x)| {
                    if is_secret_key(k) {
                        (k.clone(), Value::Str("${redacted}".into()))
                    } else {
                        (k.clone(), geo_gateway_redact(x))
                    }
                })
                .collect(),
        ),
        Value::List(xs) => Value::List(xs.iter().map(geo_gateway_redact).collect()),
        Value::Str(s) if looks_like_credential(s) => Value::Str("${redacted}".into()),
        o => o.clone(),
    }
}

/// Whether a rule is a per-call rule about this tool (sandbox Guard).
fn guards_tool(r: &RuleVersion, tool: &str) -> bool {
    match &r.meaning.body {
        RuleBody::ArgumentAllowlist { tool: t, .. }
        | RuleBody::ArgumentBound { tool: t, .. }
        | RuleBody::CallBoundApproval { tool: t, .. } => t.as_str() == tool,
        _ => false,
    }
}
