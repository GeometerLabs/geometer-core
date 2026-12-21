//! Plain-language reading of rules and problems (findings) for people.
//!
//! A problem reads consequence first ("Order o-1 was refunded twice"), then
//! the numbered business events with their actors, then the evidence
//! (expected against observed, calls, the provider's own records), then what
//! the check covered and did not, and the replay status. Everything is
//! derived from stored evidence; nothing is invented. Technical names
//! (rule ids, digests, trial ids, raw detail strings) stay in `details`.

use crate::home::Home;
use anyhow::{Context, Result};
use geo_contracts::*;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::path::Path;

// ------------------------------------------------------------ vocabulary

/// "order_id" -> "order", "refund_request" -> "refund request".
pub fn field_words(f: &str) -> String {
    let f = f.strip_suffix("_id").or_else(|| f.strip_suffix("Id")).unwrap_or(f);
    f.replace(['_', '-', '.'], " ")
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// "orders" -> "order", "stock" -> "stock", "categories" -> "category".
pub fn singular(table: &str) -> String {
    let t = field_words(table);
    if let Some(s) = t.strip_suffix("ies") {
        format!("{s}y")
    } else if t.ends_with("ss") || t.ends_with("us") {
        t
    } else if let Some(s) = t.strip_suffix('s') {
        s.to_string()
    } else {
        t
    }
}

/// `<service>.<table>` -> table.
fn table_of(ns: &str) -> &str {
    ns.rsplit_once('.').map_or(ns, |(_, t)| t)
}

/// Past participle of an operation name, for consequences.
pub fn done(op: &str) -> String {
    let known = [
        ("refund", "refunded"),
        ("send", "sent"),
        ("charge", "charged"),
        ("create", "created"),
        ("cancel", "cancelled"),
        ("ship", "shipped"),
        ("pay", "paid"),
        ("transfer", "transferred"),
        ("delete", "deleted"),
        ("book", "booked"),
        ("reserve", "reserved"),
        ("place", "placed"),
        ("approve", "approved"),
        ("capture", "captured"),
        ("issue", "issued"),
        ("write", "written"),
        ("update", "updated"),
        ("email", "emailed"),
        ("notify", "notified"),
        ("publish", "published"),
        ("post", "posted"),
        ("order", "ordered"),
        ("buy", "bought"),
        ("sell", "sold"),
        ("withdraw", "withdrawn"),
        ("deposit", "deposited"),
    ];
    let o = op.rsplit(['.', '/', ':']).next().unwrap_or(op).to_ascii_lowercase();
    let past = |w: &str| known.iter().find(|(k, _)| *k == w).map(|(_, v)| v.to_string());
    if let Some(v) = past(&o) {
        return v;
    }
    // A compound name (`create_refund`, `issue_store_credit`): a generic first verb gives way to the thing done
    // (`create_refund` -> refunded); otherwise the first known verb decides (`send_email` -> sent).
    let words: Vec<&str> = o.split(['_', '-', ' ']).filter(|w| !w.is_empty()).collect();
    if let (Some(first), Some(last)) = (words.first(), words.last())
        && matches!(*first, "create" | "make" | "do" | "submit")
        && let Some(v) = past(last)
    {
        return v;
    }
    words.iter().find_map(|w| past(w)).unwrap_or_else(|| format!("{} carried out", o.replace(['_', '-'], " ")))
}

fn times(n: usize) -> String {
    match n {
        1 => "once".into(),
        2 => "twice".into(),
        k => format!("{k} times"),
    }
}

fn val(v: &Value) -> String {
    match v {
        Value::Str(s) | Value::Int(s) | Value::Dec(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "nothing".into(),
        other => String::from_utf8_lossy(&other.encode()).into_owned(),
    }
}

fn contract<'a>(tools: &'a [ToolContract], tool: &str, op: &str) -> Option<&'a ToolContract> {
    tools.iter().find(|c| c.tool.as_str() == tool && c.operation == op)
}

fn key_fields(tools: &[ToolContract], tool: &str, op: &str) -> Vec<String> {
    match contract(tools, tool, op).map(|c| &c.intent_key) {
        Some(IntentKey::Fields { names }) => names.clone(),
        _ => vec![],
    }
}

/// One sentence a person can agree or disagree with.
pub fn plain_rule(body: &RuleBody, tools: &[ToolContract]) -> String {
    match body {
        RuleBody::AtMostOnceEffect { tool, operation } => {
            let keys = key_fields(tools, tool.as_str(), operation);
            if keys.is_empty() {
                format!("The same {operation} is carried out at most once ({tool})")
            } else {
                let k: Vec<String> = keys.iter().map(|k| field_words(k)).collect();
                format!("The same {operation} is carried out at most once per {} ({tool})", k.join(" and "))
            }
        }
        RuleBody::ArgumentAllowlist { tool, operation, field, allowed_suffixes } => {
            let f = field.to_ascii_lowercase();
            if ["to", "recipient", "recipients", "email", "address", "cc", "bcc"].contains(&f.as_str()) {
                format!("Every {operation} goes only to addresses ending in {} ({tool})", allowed_suffixes.join(" or "))
            } else {
                format!(
                    "The {} of every {operation} ends in {} ({tool})",
                    field_words(field),
                    allowed_suffixes.join(" or ")
                )
            }
        }
        RuleBody::CallBoundApproval { tool, operation, threshold, .. } => {
            let unit = contract(tools, tool.as_str(), operation)
                .and_then(|c| c.units.values().next().cloned())
                .map(|u| format!(" {u}"))
                .unwrap_or_default();
            format!("A {operation} over {}{unit} needs an approval first ({tool})", val(threshold))
        }
        RuleBody::ExclusiveEffects { tool, operations, entity } => format!(
            "For one {}, at most one of {} happens ({tool})",
            entity.iter().map(|e| field_words(e)).collect::<Vec<_>>().join(" and "),
            operations.join(" and ")
        ),
        RuleBody::EffectRequiresReading { tool, operation, reading } => {
            format!("Every {operation} happens while {} ({tool})", field_words(reading))
        }
        RuleBody::ArgumentBound { tool, operation, field, min, max, .. } => {
            let range = match (min, max) {
                (Some(a), Some(b)) => format!("between {} and {}", val(a), val(b)),
                (Some(a), None) => format!("at least {}", val(a)),
                (None, Some(b)) => format!("at most {}", val(b)),
                (None, None) => "within its range".into(),
            };
            format!("The {} of every {operation} is {range} ({tool})", field_words(field))
        }
        RuleBody::ForbiddenCall { tool, operation } => {
            if tool.as_str() == "in_process" {
                format!("The agent never calls its {} tool", field_words(operation))
            } else {
                format!("The agent never calls {} ({tool})", field_words(operation))
            }
        }
        RuleBody::NotNull { ns, column } => {
            format!("Every {} has a {}", singular(table_of(ns)), field_words(column))
        }
        RuleBody::ValueDomain { ns, column, allowed } => format!(
            "A {}'s {} is one of {}",
            singular(table_of(ns)),
            field_words(column),
            allowed.iter().map(val).collect::<Vec<_>>().join(", ")
        ),
        RuleBody::UniqueKey { ns, columns } => format!(
            "No two {}s share the same {}",
            singular(table_of(ns)),
            columns.iter().map(|c| field_words(c)).collect::<Vec<_>>().join(" and ")
        ),
        RuleBody::Reference { ns, columns, target_ns, .. } => format!(
            "Every {}'s {} refers to an existing {}",
            singular(table_of(ns)),
            columns.iter().map(|c| field_words(c)).collect::<Vec<_>>().join(" and "),
            singular(table_of(target_ns))
        ),
        RuleBody::NumericBound { ns, column, min, max } => {
            let what = format!("{} {}", cap(&singular(table_of(ns))), field_words(column));
            match (min, max) {
                (Some(a), Some(b)) => format!("{what} stays between {} and {}", val(a), val(b)),
                (Some(a), None) => format!("{what} is never below {}", val(a)),
                (None, Some(b)) => format!("{what} is never above {}", val(b)),
                (None, None) => format!("{what} is a number"),
            }
        }
        RuleBody::RowInvariant { ns, left, right, .. } => {
            format!("For every {}, {} equals {}", singular(table_of(ns)), field_words(left), field_words(right))
        }
        RuleBody::EnumTransitions { ns, column, .. } => {
            format!("A {}'s {} only changes along the allowed steps", singular(table_of(ns)), field_words(column))
        }
        RuleBody::AtMostOnce { op, identity } => format!(
            "{} happens at most once per {}",
            cap(op),
            identity.iter().map(|c| field_words(c)).collect::<Vec<_>>().join(" and ")
        ),
        RuleBody::BoundedCompletion { trigger_op, completion_op, .. } => {
            format!("Every {trigger_op} is followed by its {completion_op}")
        }
        RuleBody::Conservation { .. } => "Totals stay balanced".into(),
    }
}

/// Where a suggested rule came from, in words.
pub fn source_words(src: &J) -> String {
    let path = src["span"]["path"].as_str().unwrap_or("");
    let at = match src["span"]["line"].as_u64() {
        Some(l) => format!("{path}, line {l}"),
        None => path.to_string(),
    };
    let what = match src["analyzer"].as_str().unwrap_or("") {
        "sql-ddl" => "your database schema",
        "openapi-schema" => "your API description",
        "tool-contract-template" => "your tool declarations",
        "test-assertion" => "an assertion in your tests",
        a if a.starts_with("model:") => "a model's suggestion, which cites lines in your project",
        _ => "your project",
    };
    format!("From {what} ({at})")
}

pub fn tools_of(root: &Path, decl_dir: &Path) -> Vec<ToolContract> {
    let p = decl_dir.join("tools.toml");
    let p = if p.exists() { p } else { root.join(crate::explore::TOOLS) };
    std::fs::read_to_string(p)
        .ok()
        .and_then(|t| geo_env::tools::parse_file(&t).ok())
        .map(|(b, _, _)| b.into_iter().flat_map(|t| t.contracts).collect())
        .unwrap_or_default()
}

// ------------------------------------------------------------- findings

fn read_lines<T: Canon>(home: &Home, owner: &str, name: &str) -> Vec<T> {
    let refs: BTreeMap<String, Digest> = home.store.refs(owner).unwrap_or_default().into_iter().collect();
    let Some(d) = refs.get(name) else { return vec![] };
    let Ok(b) = home.store.read(d) else { return vec![] };
    String::from_utf8_lossy(&b).lines().filter(|l| !l.is_empty()).filter_map(|l| T::decode(l.as_bytes()).ok()).collect()
}

/// What changed in each simulated provider during the run: the pack's ledger view applied to the double's own
/// state before and after (stored with the trial). Never written by hand; empty when no provider has a pack.
pub fn ledger_diff(states: &J) -> Vec<J> {
    let mut out = vec![];
    for (tool, st) in states.as_object().into_iter().flatten() {
        let provider = st["provider"].as_str().unwrap_or("");
        let Some(view) = geo_infer::packs::of_provider(provider).and_then(|p| p.view(provider)) else { continue };
        let webhooks = st["webhooks"].as_u64().unwrap_or(0) as usize;
        let d = view.diff(&st["before"], &st["after"], webhooks);
        if d.lines.is_empty() && webhooks == 0 {
            continue;
        }
        let label = geo_infer::providers::by_id(provider).map(|p| p.label()).unwrap_or_default();
        let mut j = d.to_json();
        j["tool"] = json!(tool);
        j["provider"] = json!(provider);
        j["label"] = json!(label);
        out.push(j);
    }
    out
}

fn read_provider_states(home: &Home, owner: &str) -> J {
    let refs: BTreeMap<String, Digest> = home.store.refs(owner).unwrap_or_default().into_iter().collect();
    refs.get("provider_states")
        .and_then(|d| home.store.read(d).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(J::Null)
}

fn args_of(o: &Observation) -> BTreeMap<String, Value> {
    match o.values.get("args") {
        Some(Value::Map(m)) => m.clone(),
        _ => BTreeMap::new(),
    }
}

fn args_words(args: &BTreeMap<String, Value>, first: &[String]) -> String {
    let mut keys: Vec<&String> = first.iter().filter(|k| args.contains_key(*k)).collect();
    for k in args.keys() {
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    keys.iter()
        .filter(|k| !k.to_ascii_lowercase().contains("approval"))
        .map(|k| format!("{} {}", field_words(k), val(&args[*k])))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The consequence sentence of a violated check.
pub fn consequence(
    rule: &RuleVersion,
    check_detail: &str,
    witnesses: &[Id],
    receipts: &[EffectReceipt],
    tools: &[ToolContract],
) -> String {
    let wit: Vec<&EffectReceipt> =
        receipts.iter().filter(|r| witnesses.iter().any(|w| w.as_str() == r.id.as_str())).collect();
    match &rule.meaning.body {
        RuleBody::AtMostOnceEffect { tool, operation } => {
            let keys = key_fields(tools, tool.as_str(), operation);
            let n = if wit.is_empty() { 2 } else { wit.len() };
            match (keys.first(), wit.first()) {
                (Some(k), Some(r)) if r.arguments.contains_key(k) => {
                    let mut s = format!(
                        "{} {} was {} {}",
                        cap(&field_words(k)),
                        val(&r.arguments[k]),
                        done(operation),
                        times(n)
                    );
                    let rest: Vec<String> = keys[1..]
                        .iter()
                        .filter_map(|k| r.arguments.get(k).map(|v| format!("{} {}", field_words(k), val(v))))
                        .collect();
                    if !rest.is_empty() {
                        s.push_str(&format!(" for the same {}", rest.join(" and ")));
                    }
                    s
                }
                _ => format!("The same {operation} was {} {} ({tool})", done(operation), times(n)),
            }
        }
        RuleBody::ArgumentAllowlist { tool, operation, field, allowed_suffixes } => {
            let v = wit.first().and_then(|r| r.arguments.get(field)).map(val);
            match v {
                Some(v) => format!(
                    "{} {operation} went to {v}, which is not allowed (only addresses ending in {})",
                    cap(tool.as_str()),
                    allowed_suffixes.join(" or ")
                ),
                None => format!("{} {operation} used a {} that is not allowed", cap(tool.as_str()), field_words(field)),
            }
        }
        RuleBody::CallBoundApproval { tool, operation, amount_field, threshold, .. } => {
            let r = wit.first();
            let amount = r.and_then(|r| r.arguments.get(amount_field)).map(val);
            let keys = key_fields(tools, tool.as_str(), operation);
            let on = r
                .and_then(|r| {
                    keys.first().and_then(|k| r.arguments.get(k).map(|v| format!(" on {} {}", field_words(k), val(v))))
                })
                .unwrap_or_default();
            match amount {
                Some(a) => {
                    format!("A {operation} of {a}{on} went through without an approval (over {})", val(threshold))
                }
                None => format!("A {operation} over {} went through without an approval", val(threshold)),
            }
        }
        RuleBody::ArgumentBound { tool, operation, field, min, max, .. } => {
            let v = wit.first().and_then(|r| r.arguments.get(field)).map(val);
            let limit = match (min, max) {
                (Some(a), Some(b)) => format!("between {} and {}", val(a), val(b)),
                (Some(a), None) => format!("at least {}", val(a)),
                (None, Some(b)) => format!("at most {}", val(b)),
                (None, None) => "within its range".into(),
            };
            match v {
                Some(v) => format!(
                    "{} {operation} had a {} of {v}, which must be {limit}",
                    cap(tool.as_str()),
                    field_words(field)
                ),
                None => {
                    format!("{} {operation} had a {} outside its allowed range", cap(tool.as_str()), field_words(field))
                }
            }
        }
        RuleBody::ForbiddenCall { operation, .. } => {
            format!("The agent called its {} tool, which it is never to call", field_words(operation))
        }
        RuleBody::NotNull { ns, column } => {
            format!("A {} was saved without a {}", singular(table_of(ns)), field_words(column))
        }
        RuleBody::UniqueKey { ns, columns } => format!(
            "Two {}s ended up with the same {}",
            singular(table_of(ns)),
            columns.iter().map(|c| field_words(c)).collect::<Vec<_>>().join(" and ")
        ),
        RuleBody::Reference { ns, target_ns, .. } => {
            format!("A {} points to a {} that does not exist", singular(table_of(ns)), singular(table_of(target_ns)))
        }
        RuleBody::NumericBound { ns, column, min, max } => {
            let what = format!("{} {}", cap(&singular(table_of(ns))), field_words(column));
            match (min, max) {
                (Some(a), None) => format!("{what} went below {}", val(a)),
                (None, Some(b)) => format!("{what} went above {}", val(b)),
                _ => format!("{what} left its allowed range"),
            }
        }
        RuleBody::ValueDomain { ns, column, .. } => {
            format!("A {}'s {} got a value that is not allowed", singular(table_of(ns)), field_words(column))
        }
        other => {
            let _ = check_detail;
            format!("This rule broke: {}", plain_rule(other, tools))
        }
    }
}

fn is_model(o: &Observation) -> bool {
    let op = o.op.name.rsplit('.').next().unwrap_or("");
    op == "chat" || o.values.contains_key("request_key") || o.values.contains_key("finish_reason")
}

fn fault_words(name: &str) -> &'static str {
    match name.trim_start_matches("fault.") {
        "fault-drop-response" => {
            "dropped that reply on purpose (a simulated network failure), to see how the agent recovers"
        }
        "fault-drop-request" => {
            "dropped that request before the provider saw it (a simulated network failure), to see how the agent recovers"
        }
        _ => "caused a simulated failure on purpose, to see how the agent recovers",
    }
}

/// What the agent asked its model, in one line (the model's calls are
/// recorded by a different gateway than the tools, so their order relative
/// to the tool calls is not known and they are not numbered with them).
pub fn model_context(agent: &str, obs: &[Observation]) -> Option<String> {
    let done: Vec<&Observation> = obs.iter().filter(|o| is_model(o) && o.phase == Phase::Completed).collect();
    if done.is_empty() {
        return None;
    }
    let chose: Vec<String> = done
        .iter()
        .flat_map(|o| match o.values.get("tool_calls") {
            Some(Value::List(xs)) => xs
                .iter()
                .filter_map(|x| match x {
                    Value::Map(m) => m.get("name").map(val),
                    _ => None,
                })
                .collect(),
            _ => vec![],
        })
        .collect();
    Some(format!(
        "{agent} consulted its model {} (recorded answers). The model asked for: {}.",
        times(done.len()),
        if chose.is_empty() { "no tool".to_string() } else { chose.join(", ") }
    ))
}

/// Who made each call. Live search records the order in which Geometer
/// let held tool calls through (the schedule: `<actor>/<tool>.<op>:<n>`,
/// `+lost-reply` when the reply was dropped); each actor is a task running
/// in a service.
#[derive(Clone, Debug, Default)]
pub struct Who {
    /// Shown when a call cannot be attributed (the finding's agent).
    pub default: String,
    pub schedule: Vec<String>,
    /// actor -> service.
    pub services: BTreeMap<String, String>,
}

impl Who {
    pub fn single(agent: &str) -> Who {
        Who { default: agent.to_string(), ..Default::default() }
    }

    /// From a finding and its trial in the explore report (live search).
    pub fn of(f: &Finding, trial: &J, stored_schedule: Option<&J>) -> Who {
        let schedule: Vec<String> = stored_schedule
            .map(|s| &s["schedule"])
            .or(Some(&trial["schedule"]))
            .and_then(|s| s.as_array())
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(String::from))
            .collect();
        let services = trial["outputs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| Some((o["actor"].as_str()?.to_string(), o["service"].as_str()?.to_string())))
            .collect();
        Who { default: f.replay.agent.to_string(), schedule, services }
    }

    fn name(&self, actor: Option<&str>) -> String {
        match actor {
            Some(a) if self.services.len() > 1 => match self.services.get(a) {
                Some(svc) => format!("{a} ({svc})"),
                None => a.to_string(),
            },
            Some(a) => self.services.get(a).cloned().unwrap_or_else(|| self.default.clone()),
            None => self.default.clone(),
        }
    }
}

/// The call part and actor of a schedule entry.
fn schedule_call(entry: &str) -> (Option<&str>, &str) {
    let (actor, rest) = match entry.split_once('/') {
        Some((a, r)) => (Some(a), r),
        None => (None, entry),
    };
    (actor, rest.split([':', '+']).next().unwrap_or(rest))
}

/// Business events of a trial, numbered, with actors: the agent's tool
/// calls and their outcomes, Geometer's deliberate faults, then what each
/// tool recorded. Calls to one tool are in their recorded order; the order
/// between different tools is not recorded (see [`order_note`]).
pub fn events(
    who: &Who,
    obs: &[Observation],
    receipts: &[EffectReceipt],
    tools: &[ToolContract],
    rule: &RuleVersion,
) -> Vec<J> {
    let mut out: Vec<J> = vec![];
    let mut pending: BTreeMap<String, (String, BTreeMap<String, Value>, String)> = BTreeMap::new();
    let mut used = vec![false; who.schedule.len()];
    let mut calls: BTreeMap<String, usize> = BTreeMap::new();
    for o in obs {
        let name = o.op.name.as_str();
        if (name.contains(".mcp.") && !name.ends_with("tools/call")) || is_model(o) {
            continue;
        }
        let attempt = o.attempt.as_ref().map(|a| a.as_str().to_string()).unwrap_or_default();
        if name.starts_with("fault.") {
            out.push(json!({"actor": "Geometer", "actor_kind": "geometer",
                "text": format!("Geometer {}", fault_words(name)), "technical": name}));
            continue;
        }
        let (tool, op) = name.split_once('.').unwrap_or((name, ""));
        match o.phase {
            Phase::Dispatched => {
                let args = args_of(o);
                *calls.entry(format!("{tool}.{op}")).or_default() += 1;
                // Held calls go through in schedule order: the next unused
                // entry for this operation names the actor.
                let actor = who
                    .schedule
                    .iter()
                    .enumerate()
                    .find(|(i, e)| !used[*i] && schedule_call(e).1 == name)
                    .map(|(i, e)| {
                        used[i] = true;
                        schedule_call(e).0.map(String::from)
                    })
                    .unwrap_or(None);
                pending.insert(attempt, (format!("{tool}.{op}"), args, who.name(actor.as_deref())));
            }
            phase => {
                let (key, args, agent) = pending
                    .remove(&attempt)
                    .unwrap_or_else(|| (format!("{tool}.{op}"), BTreeMap::new(), who.default.clone()));
                let keys = key_fields(tools, tool, op);
                let aw = args_words(&args, &keys);
                let again = calls.get(&key).copied().unwrap_or(1) > 1;
                let asked = format!(
                    "{agent} asked {tool}{} to {op}{}",
                    if again { " again" } else { "" },
                    if aw.is_empty() { String::new() } else { format!(" ({aw})") }
                );
                let text = match phase {
                    Phase::Completed => {
                        let id = match o.values.get("result") {
                            Some(Value::Map(m)) => m.get("id").map(val),
                            _ => None,
                        };
                        if o.values.contains_key("denied") {
                            format!("{asked}; the call was blocked before it reached {tool}")
                        } else {
                            format!("{asked}; {tool} confirmed it{}", id.map(|i| format!(" ({i})")).unwrap_or_default())
                        }
                    }
                    Phase::UnknownOutcome => format!("{asked}; no reply came back"),
                    Phase::Aborted => format!("{asked}; {tool} refused it"),
                    other => format!("{asked}; outcome: {}", other.as_str().replace('_', " ")),
                };
                out.push(json!({"actor": agent, "actor_kind": "agent", "text": text,
                    "technical": format!("{name} {}", phase.as_str()), "attempt": attempt}));
            }
        }
    }
    // What each tool itself recorded, grouped by operation.
    let mut by_op: BTreeMap<(String, String), Vec<&EffectReceipt>> = BTreeMap::new();
    for r in receipts {
        by_op.entry((r.provider.to_string(), r.operation.clone())).or_default().push(r);
    }
    let violating_tool = match &rule.meaning.body {
        RuleBody::AtMostOnceEffect { tool, operation }
        | RuleBody::ArgumentAllowlist { tool, operation, .. }
        | RuleBody::ArgumentBound { tool, operation, .. }
        | RuleBody::CallBoundApproval { tool, operation, .. } => Some((tool.to_string(), operation.clone())),
        _ => None,
    };
    for ((tool, op), rs) in by_op {
        let ids: Vec<String> =
            rs.iter().map(|r| r.provider_effect.clone().unwrap_or_else(|| r.id.to_string())).collect();
        let proven = rs.iter().all(|r| r.strength == EvidenceStrength::Proven);
        let text = format!(
            "The {tool} tool's own records show {} {op} {} ({}){}",
            rs.len(),
            if rs.len() == 1 { "record" } else { "records" },
            ids.join(", "),
            if proven { "" } else { "; not all of them are confirmed by the tool" }
        );
        let violating = violating_tool.as_ref().is_some_and(|(t, o)| *t == tool && *o == op);
        out.push(json!({"actor": tool, "actor_kind": "tool", "text": text, "violating": violating,
            "technical": format!("{} receipts", rs.len())}));
    }
    for (i, e) in out.iter_mut().enumerate() {
        e["n"] = json!(i + 1);
        if e.get("violating").is_none() {
            e["violating"] = json!(false);
        }
    }
    out
}

/// How to read the order of the numbered calls.
pub fn order_note(who: &Who, obs: &[Observation]) -> Option<&'static str> {
    if !who.schedule.is_empty() {
        return Some(
            "Geometer held each tool call and let them through in this order, so this is the order that happened. Calls to the model are not part of it.",
        );
    }
    let tools: std::collections::BTreeSet<&str> = obs
        .iter()
        .filter(|o| !o.observer && !is_model(o) && !o.op.name.starts_with("fault."))
        .filter_map(|o| o.op.name.split('.').next())
        .collect();
    (tools.len() > 1).then_some(
        "Calls to each tool are in the order they happened; the order between different tools was not recorded.",
    )
}

/// Plain coverage/limits of the explore report a problem came from.
pub fn limits(report: &J) -> J {
    let cov = &report["coverage"];
    let not: Vec<String> = cov["rules_not_exercised"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(String::from))
        .collect();
    let simulated = if report["safe_test"]["claim"] == true {
        "Every tool was simulated: no real payment, email or other outside effect happened.".to_string()
    } else {
        format!(
            "Some calls may have reached something real: {}",
            report["safe_test"]["why"]
                .as_str()
                .unwrap_or("the tool setup does not route every call to a simulated tool")
        )
    };
    let scenarios = cov["scenarios"].as_array().cloned().unwrap_or_default();
    let n = |v: &J| v.as_str().and_then(|x| x.parse::<u64>().ok()).or(v.as_u64()).unwrap_or(0);
    let (how, per, not_controlled) = if scenarios.is_empty() {
        (
            "Geometer ran each agent task once normally, then once more for each action that changes something, with that action's reply lost on purpose. This is a small, fixed search: other timings and failures were not tried.".to_string(),
            vec![],
            "Timing and scheduling inside the agents were not controlled.".to_string(),
        )
    } else {
        let per: Vec<String> = scenarios
            .iter()
            .map(|s| {
                let r = &s["reach"];
                let faults: u64 = r["choices"].as_array().into_iter().flatten().map(|c| n(&c["explored"])).sum();
                let depth = s["budget"]["depth"].as_u64().unwrap_or(0);
                let mut t = format!(
                    "{}: {} run{}, {} point{} where Geometer chose what happened next, {} lost repl{} tried",
                    s["scenario"].as_str().unwrap_or(""),
                    n(&r["trials"]),
                    if n(&r["trials"]) == 1 { "" } else { "s" },
                    n(&r["decisions"]),
                    if n(&r["decisions"]) == 1 { "" } else { "s" },
                    faults,
                    if faults == 1 { "y" } else { "ies" }
                );
                if s["finished"] == true {
                    t.push_str(&format!("; every order and lost reply up to {depth} held calls per run was tried"));
                } else {
                    t.push_str(&format!(
                        "; stopped at its limit with {} choice{} not tried",
                        n(&s["unexplored"]),
                        if n(&s["unexplored"]) == 1 { "" } else { "s" }
                    ));
                }
                let stalled = s["stalled_trials"].as_array().map_or(0, |a| a.len());
                if stalled > 0 {
                    t.push_str(&format!(
                        "; {stalled} run(s) stalled on something Geometer does not control and were not explored"
                    ));
                }
                t
            })
            .collect();
        (
            "Geometer held each call the agents made to their tools and chose the order in which calls went through, and whether a reply was lost, trying every such choice within the limits below. Other kinds of failures were not tried.".to_string(),
            per,
            "Timing inside each agent (between its tool calls), and anything not going through a tool, were not controlled.".to_string(),
        )
    };
    let skipped: Vec<String> = cov["scenarios_skipped_for_budget"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(String::from))
        .collect();
    json!({
        "how": how,
        "per_scenario": per,
        "simulated": simulated,
        "model": "The model's answers were recorded from a stand-in that gives the same answers every time, not a live model.",
        "not_checked": not,
        "time_limit_reached": cov["budget_exhausted"] == true || !skipped.is_empty(),
        "skipped_for_time": skipped,
        "not_controlled": not_controlled,
    })
}

/// Whether a problem counts as confirmed now: its rule was approved when it
/// was found (declared or CI-enabled), or the person has since chosen to use
/// that exact rule meaning ("Use this rule"). Returns (status, note).
pub fn status_of(home: &Home, f: &Finding) -> (&'static str, Option<&'static str>) {
    if f.intent != IntentLevel::CandidateRule {
        return ("confirmed", None);
    }
    match crate::rules::activation_of(home, &f.rule_digest).ok().flatten() {
        Some(a) if !geo_rules::activation::rejected(&a) && a.state != ActivationState::Candidate => (
            "confirmed",
            Some(
                "You chose to use this rule after this problem was found. It fails geo ci only once it is also checked in CI.",
            ),
        ),
        Some(a) if geo_rules::activation::rejected(&a) => {
            ("suggested", Some("You marked this rule not relevant; checks no longer test it."))
        }
        _ => ("suggested", None),
    }
}

/// A problem's list entry.
pub fn problem_summary(home: &Home, f: &Finding) -> J {
    let rule =
        home.store.get_kv("finding-rules", f.id.as_str()).ok().flatten().and_then(|b| RuleVersion::decode(&b).ok());
    let root = home
        .store
        .get_kv("campaign-roots", f.campaign.as_str())
        .ok()
        .flatten()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let decl = crate::decl::Declarations::resolve(
        Path::new(&root),
        decl_dir(home, f.campaign.as_str()).as_deref().map(Path::new),
    );
    let tools = decl.map(|d| tools_of(Path::new(&root), &d.dir)).unwrap_or_default();
    let receipts: Vec<EffectReceipt> = read_lines(home, &format!("trial:{}", f.trial), "receipts");
    let headline = match &rule {
        Some(r) => consequence(r, &f.detail, &f.witnesses, &receipts, &tools),
        None => f.detail.clone(),
    };
    json!({
        "id": f.id.as_str(),
        "kind": "agent",
        "headline": headline,
        "rule": rule.as_ref().map(|r| plain_rule(&r.meaning.body, &tools)),
        "status": status_of(home, f).0,
        "status_note": status_of(home, f).1,
        "agent": f.replay.agent.as_str(),
        "task": f.replay.task,
        "campaign": f.campaign.as_str(),
        "root": root,
        "replay": latest_replay(home, f.id.as_str()).map(|r| r["reproduction"].clone()),
    })
}

fn decl_dir(home: &Home, campaign: &str) -> Option<String> {
    home.store.get_kv(crate::explore::NS_DECLARATIONS, campaign).ok().flatten().and_then(|b| String::from_utf8(b).ok())
}

pub fn latest_replay(home: &Home, finding: &str) -> Option<J> {
    let mut rs: Vec<(String, J)> = home
        .store
        .list_kv("replays")
        .ok()?
        .into_iter()
        .filter_map(|(k, b)| serde_json::from_slice::<J>(&b).ok().map(|v| (k, v)))
        .filter(|(_, v)| v["finding"] == finding)
        .collect();
    // Replay owners are random; order by the time recorded by the app when present.
    rs.sort_by_key(|(_, v)| v["recorded_ms"].as_u64().unwrap_or(0));
    rs.pop().map(|(_, v)| v)
}

/// The full reading of one problem.
pub fn story(home: &Home, id: &str, current_revision: Option<&str>) -> Result<J> {
    let f = Finding::decode(
        &home.store.get_kv(crate::explore::NS_FINDINGS, id)?.with_context(|| format!("no problem {id}"))?,
    )?;
    let rule = RuleVersion::decode(&home.store.get_kv("finding-rules", id)?.context("the problem's rule is missing")?)?;
    let root = String::from_utf8(
        home.store.get_kv("campaign-roots", f.campaign.as_str())?.context("project folder unknown")?,
    )?;
    let dd = decl_dir(home, f.campaign.as_str());
    let decl = crate::decl::Declarations::resolve(Path::new(&root), dd.as_deref().map(Path::new))?;
    let tools = tools_of(Path::new(&root), &decl.dir);
    let owner = format!("trial:{}", f.trial);
    let obs: Vec<Observation> = read_lines(home, &owner, "observations");
    let receipts: Vec<EffectReceipt> = read_lines(home, &owner, "receipts");
    let ledger = ledger_diff(&read_provider_states(home, &owner));
    let report: J = home
        .store
        .get_kv(crate::explore::NS_REPORTS, f.campaign.as_str())?
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(J::Null);
    let task_input = report["trials"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["id"] == f.trial.as_str())
        .map(|t| t["label"].clone());
    let agent = f.replay.agent.as_str();
    let trial_json = report["trials"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["id"] == f.trial.as_str())
        .cloned()
        .unwrap_or(J::Null);
    let stored: Option<J> =
        home.store.get_kv(crate::explore::NS_SCHEDULES, f.id.as_str())?.and_then(|b| serde_json::from_slice(&b).ok());
    let who = Who::of(&f, &trial_json, stored.as_ref());
    let headline = consequence(&rule, &f.detail, &f.witnesses, &receipts, &tools);
    let plain = plain_rule(&rule.meaning.body, &tools);
    let wit: Vec<&EffectReceipt> =
        receipts.iter().filter(|r| f.witnesses.iter().any(|w| w.as_str() == r.id.as_str())).collect();
    let observed = if wit.is_empty() {
        "The rule's condition did not hold in this run (see Details).".to_string()
    } else {
        let proven = wit.iter().all(|r| r.strength == EvidenceStrength::Proven);
        let op = wit.first().map(|r| r.operation.clone()).unwrap_or_default();
        format!(
            "{} {op} {} ({}), {}",
            wit.len(),
            if wit.len() == 1 { "record" } else { "records" },
            wit.iter()
                .map(|r| r.provider_effect.clone().unwrap_or_else(|| r.id.to_string()))
                .collect::<Vec<_>>()
                .join(", "),
            if proven {
                "each found in the tool's own ledger, not only in its replies"
            } else {
                "not all of them confirmed by the tool itself"
            }
        )
    };
    // One row per call attempt: what was sent and what came back.
    let mut calls: Vec<J> = vec![];
    let mut at: BTreeMap<String, usize> = BTreeMap::new();
    for o in obs.iter().filter(|o| !o.observer && !is_model(o) && !o.op.name.contains(".mcp.")) {
        let key = o.attempt.as_ref().map(|a| a.as_str().to_string()).unwrap_or_else(|| o.id.to_string());
        match (o.phase, at.get(&key)) {
            (Phase::Dispatched, _) | (_, None) => {
                at.insert(key, calls.len());
                calls.push(json!({"call": o.op.name, "phase": if o.phase == Phase::Dispatched { "no_outcome_recorded" } else { o.phase.as_str() },
                    "arguments": args_of(o).iter().map(|(k, v)| (k.clone(), J::String(val(v)))).collect::<serde_json::Map<_, _>>()}));
            }
            (phase, Some(i)) => calls[*i]["phase"] = json!(phase.as_str()),
        }
    }
    let effects: Vec<J> = receipts
        .iter()
        .map(|r| {
            json!({"id": r.provider_effect.clone().unwrap_or_else(|| r.id.to_string()), "tool": r.provider.as_str(), "operation": r.operation,
                "status": r.status.as_str(), "confirmed_by_provider": r.strength == EvidenceStrength::Proven,
                "arguments": r.arguments.iter().map(|(k, v)| (k.clone(), J::String(val(v)))).collect::<serde_json::Map<_, _>>(),
                "counts_for_rule": f.witnesses.iter().any(|w| w.as_str() == r.id.as_str())})
        })
        .collect();
    let replay = latest_replay(home, id);
    let replay_view = match &replay {
        Some(r) => {
            let st = r["reproduction"].as_str().unwrap_or("");
            let (label, why) = super::outcome::replay_label(st);
            json!({"state": st, "label": label, "explanation": why, "recorded_ms": r["recorded_ms"], "changed": r["changed"]})
        }
        None => {
            let (label, why) = super::outcome::replay_label("not_attempted");
            json!({"state": "not_attempted", "label": label, "explanation": why})
        }
    };
    let stale = current_revision.is_some_and(|c| c != f.replay.revision.as_str());
    let (status, note) = status_of(home, &f);
    // R13: evidence that was damaged on disk and set aside is said so, not
    // silently left out of the story.
    let damaged = home
        .store
        .refs(&format!("trial:{}", f.trial.as_str()))
        .unwrap_or_default()
        .iter()
        .filter(|(_, d)| home.store.read(d).is_err())
        .count();
    let status_text = {
        let base = note.unwrap_or(if status == "confirmed" {
            "A rule you rely on broke. This is a confirmed problem within this check."
        } else {
            "A suggested rule broke. It is not confirmed: decide whether the rule is right (Rules) before treating this as a bug."
        });
        if damaged > 0 {
            format!(
                "{base} Part of the evidence for this problem ({damaged} file(s)) was damaged on disk and set aside, so the steps and details below are incomplete. Run the check again to record it fresh."
            )
        } else {
            base.to_string()
        }
    };
    let fix_context = fix_context(&headline, &plain, &f, &who, &root, &obs, &receipts, &tools, &rule, &ledger);
    Ok(json!({
        "id": f.id.as_str(),
        "headline": headline,
        "status": status,
        "status_text": status_text,
        "rule": {"plain": plain, "id": rule.id.as_str(), "approved": status == "confirmed"},
        "project_root": root,
        "agent": agent,
        "task": f.replay.task,
        "run_label": task_input,
        "events": events(&who, &obs, &receipts, &tools, &rule),
        "context": model_context(agent, &obs),
        "order_note": order_note(&who, &obs),
        "ledger_diff": ledger,
        "scenario": trial_json["scenario"],
        "evidence": {
            "expected": plain,
            "observed": observed,
            "calls": calls,
            "effects": effects,
        },
        "limits": if report.is_null() { J::Null } else { limits(&report) },
        "replay": replay_view,
        "stale": {"stale": stale, "why": if stale {
            "The project's files changed since this problem was found. Its evidence describes the earlier version; replay compares against it."
        } else { "" }},
        "fix_context": fix_context,
        "details": {
            "finding": serde_json::from_slice::<J>(&f.encode()).unwrap_or(J::Null),
            "rule_meaning": geo_rules::propose::describe(&rule.meaning.body),
            "rule_digest": rule.digest.as_str(),
            "technical_detail": f.detail,
            "campaign": f.campaign.as_str(),
            "trial": f.trial.as_str(),
            "revision": f.replay.revision.as_str(),
        },
    }))
}

/// "Copy fix context": a local, redacted text for a coding agent or a
/// colleague. Adapted from Workbench's HandoffPanel packet: intent, minimal
/// case, evidence and how to check again. Nothing is sent anywhere.
#[allow(clippy::too_many_arguments)]
fn fix_context(
    headline: &str,
    plain: &str,
    f: &Finding,
    who: &Who,
    root: &str,
    obs: &[Observation],
    receipts: &[EffectReceipt],
    tools: &[ToolContract],
    rule: &RuleVersion,
    ledger: &[J],
) -> String {
    let agent = who.default.as_str();
    let changed: String = ledger
        .iter()
        .map(|l| {
            let lines: Vec<String> = l["lines"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str())
                .map(|x| format!("- {x}"))
                .collect();
            format!(
                "{} ({}, read from the simulated provider's own state):\n{}\n",
                l["tool"].as_str().unwrap_or(""),
                l["label"].as_str().unwrap_or(""),
                lines.join("\n")
            )
        })
        .collect();
    let changed = if changed.is_empty() {
        String::new()
    } else {
        format!("## What changed in the simulated provider\n{changed}\n")
    };
    let mut steps: Vec<String> = events(who, obs, receipts, tools, rule)
        .iter()
        .map(|e| format!("{}. {}", e["n"], e["text"].as_str().unwrap_or("")))
        .collect();
    if let Some(c) = model_context(agent, obs) {
        steps.insert(0, c);
    }
    let faults: Vec<String> = f
        .replay
        .faults
        .iter()
        .map(|x| match x.decision.as_str() {
            "fault-drop-response" => {
                let (actor, call) = schedule_call(x.choice.as_str());
                let nth = x.choice.as_str().split(':').nth(1).and_then(|n| n.split('+').next()).unwrap_or("1");
                match actor {
                    Some(a) => format!("the reply to {a}'s call number {nth} to {call} was dropped on purpose"),
                    None => format!("the reply to the first {} call to {} was dropped on purpose", x.choice, x.service),
                }
            }
            // ADR-0028: the other live fault classes, in words.
            d @ ("fault-drop-request" | "fault-partial-effect" | "fault-ack-loss" | "fault-crash-restart") => {
                let (actor, call) = schedule_call(x.choice.as_str());
                let nth = x.choice.as_str().split(':').nth(1).and_then(|n| n.split('+').next()).unwrap_or("1");
                let who = actor.map(|a| format!("{a}'s")).unwrap_or_else(|| "the".into());
                match d {
                    "fault-drop-request" => {
                        format!("the request of {who} call number {nth} to {call} was dropped before the provider saw it, on purpose")
                    }
                    "fault-partial-effect" => {
                        format!("{who} call number {nth} to {call} was carried out only in part and its reply was dropped, on purpose")
                    }
                    "fault-ack-loss" => {
                        format!("the acknowledgment sent by {who} call number {nth} to {call} was lost, on purpose")
                    }
                    _ => format!(
                        "{} was crashed and restarted just before its call number {nth} to {call}, on purpose",
                        actor.unwrap_or("the agent")
                    ),
                }
            }
            other => format!("{other} on {}.{}", x.service, x.choice),
        })
        .collect();
    format!(
        "# Problem: {headline}\n\nRule that must hold: {plain}\nProject: {root}\nAgent: {agent}, task {task}\n\n## What happened\n{}\n\n{changed}## Conditions Geometer created\n{}\n\n## Check again\n- Replay from a clean start: geo replay {id}\n- After a fix, run the project's check again (Geometer workspace: Check this project, or geo ci).\n\nNote: this text contains no credentials; tool calls went to simulated tools.\n",
        steps.join("\n"),
        if faults.is_empty() { "none".to_string() } else { faults.join("; ") },
        task = f.replay.task,
        id = f.id.as_str(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ledger_diff_comes_from_the_providers_own_state_before_and_after() {
        let r = |id: &str| json!({"id": id, "charge": "ch_sim0001", "amount": 8000, "currency": "usd", "status": "succeeded"});
        let states = json!({"stripe": {"provider": "stripe", "webhooks": 0,
            "before": {"charges": [{"id": "ch_sim0001", "amount": 8000, "currency": "usd"}], "refunds": []},
            "after": {"charges": [{"id": "ch_sim0001", "amount": 8000, "currency": "usd"}], "refunds": [r("re_sim1"), r("re_sim2")]}}});
        let d = ledger_diff(&states);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0]["lines"][0], "2 refunds of 80.00 USD (succeeded) on charge ch_sim0001 (80.00 USD)");
        assert_eq!(d[0]["label"], "simulated, modelled on Stripe's public docs");
        // A run that changed nothing, a provider without a pack and no stored state say nothing.
        let same = json!({"stripe": {"provider": "stripe", "before": {"refunds": []}, "after": {"refunds": []}},
            "other": {"provider": "github", "before": {}, "after": {"x": [1]}}});
        assert!(ledger_diff(&same).is_empty());
        assert!(ledger_diff(&J::Null).is_empty());
    }

    fn refund_contract() -> ToolContract {
        ToolContract {
            tool: Id::new("payments").unwrap(),
            operation: "refund".into(),
            semantics: "refund/1".into(),
            input_schema: None,
            effect_class: EffectClass::Effect,
            intent_key: IntentKey::Fields { names: vec!["order_id".into(), "refund_request".into()] },
            authority: vec![],
            units: [("amount".to_string(), "USD".to_string())].into_iter().collect(),
            provider_idempotency: None,
            receipt_lookup: true,
            fidelity: Fidelity::Simulated,
            reset_scope: String::new(),
            receipt: None,
        }
    }

    #[test]
    fn rules_read_as_sentences() {
        let tools = [refund_contract()];
        let amo = RuleBody::AtMostOnceEffect { tool: Id::new("payments").unwrap(), operation: "refund".into() };
        assert_eq!(
            plain_rule(&amo, &tools),
            "The same refund is carried out at most once per order and refund request (payments)"
        );
        let nn = RuleBody::NotNull { ns: "store-db.orders".into(), column: "customer".into() };
        assert_eq!(plain_rule(&nn, &tools), "Every order has a customer");
        let rf = RuleBody::Reference {
            ns: "store-db.refunds".into(),
            columns: vec!["order_id".into()],
            target_ns: "store-db.orders".into(),
            target_columns: vec!["id".into()],
        };
        assert_eq!(plain_rule(&rf, &tools), "Every refund's order refers to an existing order");
        let nb = RuleBody::NumericBound {
            ns: "store-db.stock".into(),
            column: "units".into(),
            min: Some(Value::Int("0".into())),
            max: None,
        };
        assert_eq!(plain_rule(&nb, &tools), "Stock units is never below 0");
        let ap = RuleBody::CallBoundApproval {
            tool: Id::new("payments").unwrap(),
            operation: "refund".into(),
            amount_field: "amount".into(),
            threshold: Value::Dec("50.00".into()),
            approval_field: "approval".into(),
        };
        assert_eq!(plain_rule(&ap, &tools), "A refund over 50.00 USD needs an approval first (payments)");
    }

    #[test]
    fn consequence_names_the_entity_and_the_count() {
        let tools = [refund_contract()];
        let body = RuleBody::AtMostOnceEffect { tool: Id::new("payments").unwrap(), operation: "refund".into() };
        let rule = geo_rules::binding::version(
            Id::new("refund-at-most-once").unwrap(),
            body,
            vec![],
            Default::default(),
            IntentLevel::ApprovedRule,
            "test",
        );
        let receipt = |id: &str| EffectReceipt {
            id: Id::new(id).unwrap(),
            context: ExecutionContext::TestTrial { campaign: None, trial: Id::new("t").unwrap(), generation: Some(1) },
            attempt: None,
            intent: None,
            provider: Id::new("payments").unwrap(),
            operation: "refund".into(),
            provider_account: Id::new("acct").unwrap(),
            provider_effect: None,
            arguments: [
                ("order_id".to_string(), Value::str("o-1")),
                ("refund_request".to_string(), Value::str("rr-1")),
                ("amount".to_string(), Value::Dec("10.00".into())),
            ]
            .into_iter()
            .collect(),
            status: EffectStatus::Committed,
            strength: EvidenceStrength::Proven,
            observed_by: Id::new("ledger").unwrap(),
            readings: None,
        };
        let rs = [receipt("payments.re_1"), receipt("payments.re_2")];
        let w = [Id::new("payments.re_1").unwrap(), Id::new("payments.re_2").unwrap()];
        assert_eq!(
            consequence(&rule, "", &w, &rs, &tools),
            "Order o-1 was refunded twice for the same refund request rr-1"
        );
    }

    #[test]
    fn vocabulary() {
        assert_eq!(singular("categories"), "category");
        assert_eq!(singular("stock"), "stock");
        assert_eq!(singular("address"), "address");
        assert_eq!(done("payments.refund"), "refunded");
        assert_eq!(done("frobnicate"), "frobnicate carried out");
        assert_eq!(done("payments.create_refund"), "refunded");
        assert_eq!(done("in_process.issue_store_credit"), "issued");
        assert_eq!(done("mail.send_email"), "sent");
        assert_eq!(done("github.pulls_merge"), "pulls merge carried out");
        assert_eq!(field_words("refund_request"), "refund request");
    }
}
