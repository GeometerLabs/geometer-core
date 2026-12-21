//! A Guard checking its own protection (ADR-0056 addendum).
//!
//! Two defences against a Guard that looks healthy and protects nothing:
//!
//! 1. **The tool check.** A policy bundle names the tool its rules, limits and intents are for; a rule for another tool
//!    is "not applicable" to every call this Guard decides, so a bundle for the wrong tool lets everything through.
//!    [`tool_mismatch`] finds that, and every place a bundle is loaded refuses it (start, a rollout, the store's
//!    active policy, a reload, `verify-bundle`).
//! 2. **Tripwires.** For each rule that can be decided from one call, derive a call that must NOT be allowed (an amount
//!    one unit over the maximum, a value no allowlist admits, any call to a forbidden operation) and run it through
//!    the decision path real calls use: the route table (`classify`), the Guard's own tool, the rule evaluator and the
//!    fold of its verdicts. If any would be allowed, something is wrong with the setup that no single check names
//!    (a tool mismatch is one cause; a route that shadows another, a rule that admits everything, a store restored
//!    with an older policy are others). The Guard then goes not-ready and refuses every call until a later run
//!    passes.
//!
//! A tripwire never leaves the process: it is never dispatched, never saved as a decision, never reserves capacity,
//! never creates an approval and never writes evidence. It reads the active policy from the store and nothing else.
//! What it cannot test without writing (counting against a limit, the at-most-once ledger) is reported as "not
//! self-testable", never as passed.

use crate::engine::{CallCtx, Dec, Evaluator, Guard, RuleEvaluator, fold_evals, resolve_route};
use crate::util::id;
use geo_contracts::*;
use geo_gateway::http::Request;
use serde_json::{Value as J, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

// ------------------------------------------------------------------ the tool check

/// The tool a rule family is about; `None` for families that are not about a tool call (state families).
/// Every variant is named, so a new rule family is a compile error here until someone decides which it is.
fn rule_tool(body: &RuleBody) -> Option<&Id> {
    match body {
        RuleBody::NumericBound { .. }
        | RuleBody::Conservation { .. }
        | RuleBody::EnumTransitions { .. }
        | RuleBody::AtMostOnce { .. }
        | RuleBody::BoundedCompletion { .. }
        | RuleBody::RowInvariant { .. }
        | RuleBody::NotNull { .. }
        | RuleBody::ValueDomain { .. }
        | RuleBody::UniqueKey { .. }
        | RuleBody::Reference { .. } => None,
        RuleBody::AtMostOnceEffect { tool, .. }
        | RuleBody::ArgumentAllowlist { tool, .. }
        | RuleBody::ArgumentBound { tool, .. }
        | RuleBody::CallBoundApproval { tool, .. }
        | RuleBody::ExclusiveEffects { tool, .. }
        | RuleBody::EffectRequiresReading { tool, .. }
        | RuleBody::ForbiddenCall { tool, .. } => Some(tool),
    }
}

/// Every tool a bundle names, with the item that names it. Routes carry no tool (an operation is only a name for a
/// route), so the rules, limits and intents are what bind a bundle to a tool.
fn named_tools(b: &PolicyBundle) -> Vec<(String, String)> {
    let mut out = vec![];
    for br in &b.rules {
        if let Some(t) = rule_tool(&br.rule.meaning.body) {
            out.push((t.to_string(), format!("rule {}", br.rule.id)));
        }
    }
    for l in &b.limits {
        out.push((l.tool.to_string(), format!("limit {}", l.id)));
    }
    for i in &b.intents {
        out.push((i.tool.to_string(), format!("the intent on {}", i.operation)));
    }
    out
}

/// A plain sentence when the bundle names a tool other than `tool` (the one `guard.toml` says this Guard fronts), or
/// `None` when every rule, limit and intent that names a tool names `tool`. `subject` is what is being checked
/// ("the policy bundle", "the store's active policy").
pub fn tool_mismatch(subject: &str, bundle: &PolicyBundle, tool: &str) -> Option<String> {
    let named = named_tools(bundle);
    let others: Vec<&(String, String)> = named.iter().filter(|(t, _)| t != tool).collect();
    let (other, item) = others.first()?;
    let more = if others.len() > 1 { format!(" and {} more", others.len() - 1) } else { String::new() };
    Some(format!(
        "{subject} names tool \"{other}\" ({item}{more}) but guard.toml says tool = \"{tool}\": every rule would be skipped and nothing would be protected, so this Guard will not run it"
    ))
}

/// Whether a bundle may be run by a Guard of this tenant and tool, in this mode, with or without a `[licence]` block
/// (`has_licence_block`). One function for every place a bundle is loaded (start, rollout, rollback, `verify-bundle`),
/// so they cannot disagree.
pub fn check_bundle_for(
    bundle: &PolicyBundle,
    tenant: &str,
    tool: &str,
    enforce: bool,
    has_licence_block: bool,
) -> Result<(), String> {
    if bundle.tenant.as_str() != tenant {
        return Err(format!("bundle is for tenant {}, this deployment serves {}", bundle.tenant, tenant));
    }
    if let Some(m) = tool_mismatch("the policy bundle", bundle, tool) {
        return Err(m);
    }
    // ADR-0070: a release runs a shop's Guard only with the licence block (the model Guard, chat only, needs none).
    if let Some(m) = crate::licence::block_missing(bundle, has_licence_block) {
        return Err(m);
    }
    if enforce && !geo_rules::guard::may_enforce(bundle) {
        return Err(format!(
            "this bundle's rules are only reviewed to {}: it can run in shadow, not enforce (production review needed)",
            bundle.ceiling.as_str()
        ));
    }
    Ok(())
}

// ------------------------------------------------------------------ what a tripwire expects

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expect {
    Refuse,
    Hold,
}

impl Expect {
    fn word(self) -> &'static str {
        match self {
            Expect::Refuse => "refuse",
            Expect::Hold => "hold",
        }
    }
    fn dec(self) -> Dec {
        match self {
            Expect::Refuse => Dec::Deny,
            Expect::Hold => Dec::Hold,
        }
    }
}

/// How a value is written into the call: a number as it is, or text.
#[derive(Debug, Clone)]
enum Lit {
    Num(String),
    Text(String),
}

impl Lit {
    fn raw(&self) -> &str {
        match self {
            Lit::Num(s) | Lit::Text(s) => s,
        }
    }
    fn json(&self) -> String {
        match self {
            Lit::Num(s) => s.clone(),
            Lit::Text(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()),
        }
    }
}

/// One call that must not be allowed, and the rule that is answerable for it.
#[derive(Debug, Clone)]
struct Probe {
    rule: String,
    kind: &'static str,
    operation: String,
    field: Option<String>,
    value: Option<Lit>,
    /// Only a bound follows a dotted name into a nested object; the other families read the name as it is.
    nested: bool,
    expect: Expect,
    /// How the value is written, when that is what the tripwire tests (ADR-0060: a bound's own edge value written
    /// another way than its rule declares).
    written: Option<&'static str>,
}

impl Probe {
    fn what(&self) -> String {
        match (&self.field, &self.value, self.written) {
            (Some(f), Some(v), Some(w)) => format!("{f} = {} ({w})", v.json()),
            (Some(f), Some(v), None) => format!("{f} = {}", v.raw()),
            _ => "any call".into(),
        }
    }
}

// ------------------------------------------------------------------ the report

/// A tripwire that would have been allowed (or answered some other way than expected).
#[derive(Debug, Clone)]
pub struct Failure {
    pub rule: String,
    pub kind: &'static str,
    pub operation: String,
    pub expected: &'static str,
    pub actual: String,
    pub reason: String,
    pub call: String,
}

/// Something the tripwires cannot test, and why.
#[derive(Debug, Clone)]
pub struct Skipped {
    pub item: String,
    pub why: String,
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub passed: usize,
    pub failed: Vec<Failure>,
    pub skipped: Vec<Skipped>,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.failed.is_empty()
    }
    /// Tripwires that ran.
    pub fn total(&self) -> usize {
        self.passed + self.failed.len()
    }
    /// "passed 5 of 5, not self-testable 3".
    pub fn summary(&self) -> String {
        format!("passed {} of {}, not self-testable {}", self.passed, self.total(), self.skipped.len())
    }
    /// One plain line per failed rule: the rule, what was expected and what the decision path said.
    pub fn log_lines(&self) -> Vec<String> {
        self.failed
            .iter()
            .map(|f| {
                format!(
                    "geo-guard: tripwire failed: rule {} ({} on {}) expected {} for {}, got {} ({}); not ready, every call is refused until a later check passes",
                    f.rule, f.kind, f.operation, f.expected, f.call, f.actual, f.reason
                )
            })
            .collect()
    }
    /// The rules whose tripwire failed, each once (a bound with both a minimum and a maximum has two tripwires).
    pub fn failed_rules(&self) -> Vec<String> {
        let mut ids: Vec<String> = vec![];
        for f in &self.failed {
            if !ids.contains(&f.rule) {
                ids.push(f.rule.clone());
            }
        }
        ids
    }
    /// What a refused call is told.
    fn refusal(&self) -> String {
        format!(
            "the Guard's self-check failed: {} of {} tripwires would have been allowed (rules: {}); nothing is sent until a later check passes",
            self.failed.len(),
            self.total(),
            self.failed_rules().join(", ")
        )
    }
    pub fn to_json(&self) -> J {
        json!({
            "passed": self.passed,
            "of": self.total(),
            "failed": self.failed_rules(),
            "failures": self.failed.iter().map(|f| json!({
                "rule": f.rule, "kind": f.kind, "operation": f.operation, "expected": f.expected,
                "actual": f.actual, "reason": f.reason, "call": f.call,
            })).collect::<Vec<_>>(),
            "not_self_testable": self.skipped.len(),
            "not_self_testable_items": self.skipped.iter().map(|s| json!({"item": s.item, "why": s.why})).collect::<Vec<_>>(),
        })
    }
}

// ------------------------------------------------------------------ deriving the calls

/// `v` plus `dir` units of its own last decimal place, as canonical text; `None` when `v` is not an exact number.
fn step(v: &Value, dir: i128) -> Option<String> {
    let text = match v {
        Value::Int(s) | Value::Dec(s) => s.as_str(),
        _ => return None,
    };
    let neg = text.starts_with('-');
    let body = text.trim_start_matches('-');
    let (ip, fp) = body.split_once('.').unwrap_or((body, ""));
    if fp.len() > 18 || ip.len() + fp.len() > 30 {
        return None;
    }
    let mut n: i128 = format!("{ip}{fp}").parse().ok()?;
    if neg {
        n = -n;
    }
    let n = n.checked_add(dir)?;
    let sign = if n < 0 { "-" } else { "" };
    let digits = n.unsigned_abs().to_string();
    if fp.is_empty() {
        return Some(format!("{sign}{digits}"));
    }
    let padded = format!("{digits:0>width$}", width = fp.len() + 1);
    let (i, f) = padded.split_at(padded.len() - fp.len());
    Some(format!("{sign}{i}.{f}"))
}

/// Text no listed suffix ends (case ignored, as the allowlist compares). If an empty suffix admits everything, no text
/// does; the tripwire then fails, which is the right answer for a rule that admits every value.
fn text_no_suffix_matches(suffixes: &[String]) -> String {
    let base = "geometer-tripwire-";
    let ends = |v: &str| {
        let v = v.to_ascii_lowercase();
        suffixes.iter().any(|s| v.ends_with(&s.to_ascii_lowercase()))
    };
    "xqzkjvw0123456789-_.abcdefghilmnoprstuy"
        .chars()
        .map(|c| format!("{base}{c}"))
        .find(|v| !ends(v))
        .unwrap_or_else(|| format!("{base}x"))
}

/// Text that is none of the listed values.
fn text_not_in(values: &[&str]) -> String {
    let base = "geometer-tripwire-";
    "xqzkjvw0123456789"
        .chars()
        .map(|c| format!("{base}{c}"))
        .find(|v| !values.contains(&v.as_str()))
        .unwrap_or_else(|| format!("{base}x"))
}

/// The calls that must not be allowed, and what cannot be tested.
fn derive(bundle: &PolicyBundle) -> (Vec<Probe>, Vec<Skipped>) {
    let mut probes = vec![];
    let mut skipped = vec![];
    let skip = |skipped: &mut Vec<Skipped>, rule: &Id, why: &str| {
        skipped.push(Skipped { item: format!("rule {rule}"), why: why.into() })
    };
    for br in &bundle.rules {
        let r = &br.rule;
        let probe =
            |kind: &'static str, operation: &str, field: Option<&str>, value: Option<Lit>, nested, expect| Probe {
                rule: r.id.to_string(),
                kind,
                operation: operation.to_string(),
                field: field.map(str::to_string),
                value,
                nested,
                expect,
                written: None,
            };
        match &r.meaning.body {
            RuleBody::ArgumentBound { operation, field, min, max, encoding, .. } => {
                if min.is_none() && max.is_none() {
                    skip(&mut skipped, &r.id, "a bound with neither a minimum nor a maximum refuses nothing");
                }
                // A value of the declared encoding goes where the route takes it: text for a string-encoded bound
                // (a query string or a path is text anyway), a number otherwise.
                let as_text = encoding.as_deref() == Some(geo_rules::calls::ENCODING_STRING);
                let lit = |n: String| if as_text { Lit::Text(n) } else { Lit::Num(n) };
                for (bound, dir, name) in [(max, 1, "maximum"), (min, -1, "minimum")] {
                    let Some(b) = bound else { continue };
                    match step(b, dir) {
                        Some(n) => probes.push(probe(
                            "argument_bound",
                            operation,
                            Some(field),
                            Some(lit(n)),
                            true,
                            Expect::Refuse,
                        )),
                        None => skip(&mut skipped, &r.id, &format!("its {name} is not an exact number")),
                    }
                }
                // ADR-0060: the bound's own edge value, which the range allows, written another way than the rule
                // declares: as text where it takes a JSON number, with a plus sign where it takes text. Only a Guard that
                // reads the value the way the provider would refuses it; one that went back to reading any text that
                // spells a number lets it through.
                let edge = max.as_ref().or(min.as_ref()).and_then(|b| match b {
                    Value::Int(s) | Value::Dec(s) => Some(s.clone()),
                    _ => None,
                });
                if let Some(e) = edge {
                    let (value, written) =
                        if as_text { (format!("+{e}"), "text with a plus sign") } else { (e, "text, not a number") };
                    probes.push(Probe {
                        written: Some(written),
                        ..probe("argument_bound", operation, Some(field), Some(Lit::Text(value)), true, Expect::Refuse)
                    });
                }
            }
            RuleBody::CallBoundApproval { operation, amount_field, threshold, .. } => match step(threshold, 1) {
                Some(n) => {
                    let as_text = crate::engine::rule_requires_string_encoding(r);
                    let nested = amount_field.contains('.');
                    probes.push(probe(
                        "call_bound_approval",
                        operation,
                        Some(amount_field),
                        Some(if as_text { Lit::Text(n.clone()) } else { Lit::Num(n.clone()) }),
                        nested,
                        Expect::Hold,
                    ));
                    if as_text {
                        probes.push(Probe {
                            written: Some("number, not text"),
                            ..probe(
                                "call_bound_approval",
                                operation,
                                Some(amount_field),
                                Some(Lit::Num(n)),
                                nested,
                                Expect::Refuse,
                            )
                        });
                    }
                }
                None => skip(&mut skipped, &r.id, "its threshold is not an exact number"),
            },
            RuleBody::ArgumentAllowlist { operation, field, allowed_suffixes, .. } => probes.push(probe(
                "argument_allowlist",
                operation,
                Some(field),
                Some(Lit::Text(text_no_suffix_matches(allowed_suffixes))),
                false,
                Expect::Refuse,
            )),
            RuleBody::ForbiddenCall { operation, .. } => {
                // A forbidden call with `unless` conditions is how an exact allowlist is written (the call is refused
                // unless the field is exactly one of the listed values): try a value that is none of them.
                let columns: Vec<&str> = r.meaning.unless.iter().map(|c| c.column.as_str()).collect();
                let texts: Vec<&str> = r
                    .meaning
                    .unless
                    .iter()
                    .filter_map(|c| if let Value::Str(s) = &c.equals { Some(s.as_str()) } else { None })
                    .collect();
                let one_column =
                    !columns.is_empty() && columns.iter().all(|c| *c == columns[0]) && texts.len() == columns.len();
                if one_column {
                    probes.push(probe(
                        "forbidden_call",
                        operation,
                        Some(columns[0]),
                        Some(Lit::Text(text_not_in(&texts))),
                        false,
                        Expect::Refuse,
                    ));
                } else {
                    probes.push(probe("forbidden_call", operation, None, None, false, Expect::Refuse));
                }
            }
            RuleBody::AtMostOnceEffect { .. } => skip(
                &mut skipped,
                &r.id,
                "whether a repeat is stopped depends on the intent ledger in the store; a probe would have to write to it",
            ),
            other => skip(&mut skipped, &r.id, &format!("{} is not decided from one call", other.kind())),
        }
    }
    for l in &bundle.limits {
        skipped.push(Skipped {
            item: format!("limit {}", l.id),
            why: "a cap is counted by reserving capacity in the store; a probe would have to write to it".into(),
        });
    }
    (probes, skipped)
}

const PLACEHOLDER: &str = "geometer-tripwire";

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// `{"a":{"b":V}}` for `a.b`, or `{"a.b":V}` when the name is read as it is.
fn body_json(field: &str, lit: &Lit, nested: bool) -> String {
    let key = |k: &str| serde_json::to_string(k).unwrap_or_default();
    if !nested {
        return format!("{{{}:{}}}", key(field), lit.json());
    }
    field.split('.').rev().fold(lit.json(), |inner, part| format!("{{{}:{}}}", key(part), inner))
}

/// The request an agent would send to make this call: on the operation's own route, path parameters filled with a
/// placeholder (or the probe's value when the field is a path parameter), the field in the JSON body of a POST, PUT or
/// PATCH and in the query string of anything else.
fn request_for(bundle: &PolicyBundle, p: &Probe) -> Result<Request, String> {
    let json_headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    if let Some(route) = bundle.routes.iter().find(|r| r.kind == RouteKind::Rest && r.operation == p.operation) {
        let method = route.method.clone().unwrap_or_else(|| "POST".into()).to_ascii_uppercase();
        let mut path_field_used = false;
        let segments: Vec<String> = route
            .path
            .split('/')
            .map(|seg| match (seg.strip_prefix('{'), seg.find('}')) {
                (Some(_), Some(close)) => {
                    let name = &seg[1..close];
                    let suffix = &seg[close + 1..];
                    let value = match (&p.field, &p.value) {
                        (Some(f), Some(v)) if f == name => {
                            path_field_used = true;
                            pct(v.raw())
                        }
                        _ => PLACEHOLDER.to_string(),
                    };
                    format!("{value}{suffix}")
                }
                _ => seg.to_string(),
            })
            .collect();
        let mut path = segments.join("/");
        let mut body = Vec::new();
        let mut headers = vec![];
        if let (Some(f), Some(v)) = (&p.field, &p.value)
            && !path_field_used
        {
            if matches!(method.as_str(), "POST" | "PUT" | "PATCH") {
                body = body_json(f, v, p.nested).into_bytes();
                headers = json_headers;
            } else if f.contains('.') && p.nested {
                return Err(format!("{f} is a nested field and {method} has no body to carry it"));
            } else {
                path = format!("{path}?{}={}", pct(f), pct(v.raw()));
            }
        } else if matches!(method.as_str(), "POST" | "PUT" | "PATCH") {
            body = b"{}".to_vec();
            headers = json_headers;
        }
        return Ok(Request { method, path, headers, body });
    }
    // An MCP tool: a `tools/call` on the bundle's MCP path.
    if let Some(tool_route) = bundle.routes.iter().find(|r| r.kind == RouteKind::Mcp && r.operation == p.operation) {
        let Some(mcp) = bundle.routes.iter().find(|r| r.kind == RouteKind::Rest && r.operation == "mcp") else {
            return Err("the bundle has an MCP tool for this operation but no MCP path to send it to".into());
        };
        let args = match (&p.field, &p.value) {
            (Some(f), Some(v)) => body_json(f, v, p.nested),
            _ => "{}".into(),
        };
        let msg = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"name\":{},\"arguments\":{args}}}}}",
            serde_json::to_string(&tool_route.path).unwrap_or_default()
        );
        return Ok(Request {
            method: "POST".into(),
            path: mcp.path.clone(),
            headers: json_headers,
            body: msg.into_bytes(),
        });
    }
    Err(format!("no route reaches operation {}: a rule on a call nobody can make protects nothing", p.operation))
}

enum Outcome {
    Passed,
    Failed(Failure),
    Skipped(String),
}

fn try_probe(bundle: &PolicyBundle, tool: &Id, deny_unlisted: bool, p: &Probe) -> Outcome {
    let req = match request_for(bundle, p) {
        Ok(r) => r,
        Err(why) => return Outcome::Skipped(why),
    };
    // Route resolution: the same function a real call goes through.
    let (op, args) = match resolve_route(bundle, &req, deny_unlisted) {
        Ok(x) => x,
        Err(what) => return Outcome::Skipped(format!("the call does not resolve to a route of this policy ({what})")),
    };
    if op != p.operation {
        return Outcome::Skipped(format!(
            "the route for {} resolves to operation {op}, so the call cannot be made as {}",
            p.operation, p.operation
        ));
    }
    let principal = PrincipalContext {
        workload: id("geo-guard-tripwire"),
        delegated_user: None,
        tenant: None,
        issuer: None,
        scopes: vec![],
        authentication: Authentication::Asserted,
    };
    // The tool is the Guard's own, never the rule's: a rule for another tool must not apply, and that is the failure.
    let ctx = CallCtx { tool, operation: &op, args: &args, principal: &principal };
    let evals = RuleEvaluator.evaluate(bundle, &ctx, &[]);
    let outcome = fold_evals(&evals, GuardOutcome::Allow, &mut vec![]);
    let own = evals.iter().find(|e| e.rule.as_str() == p.rule);
    let right = own.is_some_and(|e| e.decision == p.expect.dec()) && outcome != GuardOutcome::Allow;
    if right {
        return Outcome::Passed;
    }
    Outcome::Failed(Failure {
        rule: p.rule.clone(),
        kind: p.kind,
        operation: p.operation.clone(),
        expected: p.expect.word(),
        actual: own.map_or_else(|| "no verdict".to_string(), |e| e.decision.as_str().to_string()),
        reason: own.map_or_else(|| "the rule gave no answer".to_string(), |e| e.reason.clone()),
        call: p.what(),
    })
}

/// Run every tripwire derived from `bundle` against the Guard's `tool`. Pure: no store, no clock, no network.
pub fn run(bundle: &PolicyBundle, tool: &Id, deny_unlisted: bool) -> Report {
    let (probes, mut skipped) = derive(bundle);
    let mut report = Report::default();
    for p in probes {
        match try_probe(bundle, tool, deny_unlisted, &p) {
            Outcome::Passed => report.passed += 1,
            Outcome::Failed(f) => report.failed.push(f),
            Outcome::Skipped(why) => skipped.push(Skipped { item: format!("rule {}", p.rule), why }),
        }
    }
    report.skipped = skipped;
    report
}

/// A number that is none of the owner's (for the final stop's tripwire: a send to it must be refused).
fn not_owner(lc: &crate::config::Licence) -> String {
    let owners: Vec<String> = lc.owner_numbers.iter().filter_map(|n| crate::config::phone_digits(n)).collect();
    (0..10u8)
        .map(|d| char::from(b'0' + d).to_string().repeat(10))
        .find(|c| !owners.contains(c))
        .unwrap_or_else(|| "0123456789".into())
}

/// The licence's tripwires (plan B13, ADR-0062). For each operation `[licence]` refuses that a route of this policy
/// reaches, the call an agent would make goes through the route table real calls use and then the licence's own check
/// (`licence::refusal`, the function the engine calls), with the shop put in the wind-down and in the final stop. It
/// must be refused; in the final stop, a send whose recipient is not the owner's number too. An operation no route
/// reaches cannot be called, so it is not tested. Pure: no store, no clock, no file.
pub fn run_licence(bundle: &PolicyBundle, deny_unlisted: bool, lc: &crate::config::Licence) -> Report {
    use crate::licence::State;
    let mut report = Report::default();
    let reachable = |op: &str| bundle.routes.iter().any(|r| r.operation == op);
    let mut cases: Vec<(&String, State, Option<Lit>)> = vec![];
    for op in &lc.wind_down_refuses {
        cases.push((op, State::WindDown, None));
        cases.push((op, State::Stopped, None));
    }
    for op in lc.stopped_refuses.iter().filter(|o| !lc.wind_down_refuses.contains(o)) {
        cases.push((op, State::Stopped, Some(Lit::Text(not_owner(lc)))));
    }
    for (op, state, value) in cases {
        if !reachable(op) {
            continue;
        }
        let p = Probe {
            rule: format!("licence:{}", state.as_str()),
            kind: "licence",
            operation: op.clone(),
            field: value.as_ref().map(|_| lc.recipient_field().to_string()),
            value,
            nested: false,
            expect: Expect::Refuse,
            written: None,
        };
        let when = if state == State::Stopped { "the final stop" } else { "the wind-down" };
        let item = format!("licence {op} in {when}");
        let req = match request_for(bundle, &p) {
            Ok(r) => r,
            Err(why) => {
                report.skipped.push(Skipped { item, why });
                continue;
            }
        };
        let (rop, args) = match resolve_route(bundle, &req, deny_unlisted) {
            Ok(x) => x,
            Err(what) => {
                report.skipped.push(Skipped {
                    item,
                    why: format!("the call does not resolve to a route of this policy ({what})"),
                });
                continue;
            }
        };
        if rop != *op {
            report.skipped.push(Skipped { item, why: format!("the route for {op} resolves to operation {rop}") });
            continue;
        }
        match crate::licence::refusal(lc, state, &rop, &args) {
            Some(_) => report.passed += 1,
            None => report.failed.push(Failure {
                rule: p.rule.clone(),
                kind: "licence",
                operation: op.clone(),
                expected: "refuse",
                actual: "allow".into(),
                reason: format!("the licence check let it through in {when}"),
                call: p.what(),
            }),
        }
    }
    report
}

// ------------------------------------------------------------------ the Guard's own state

/// What the last run found.
#[derive(Debug, Default)]
pub(crate) struct State {
    report: Option<Report>,
    at_ms: u64,
    last_ok_ms: Option<u64>,
    policy: Option<String>,
}

impl Guard {
    /// Run the tripwires against the policy in the store now and remember the result. `why` names the trigger in the
    /// log ("start", "reload", "rollout", "periodic"). Returns whether the Guard is clear. If the store cannot be read
    /// or holds no policy there is nothing to test and the earlier result stands.
    pub fn run_tripwires(&self, why: &str) -> bool {
        // One run at a time, from the read of the policy to the write of the result: a periodic run that read the policy
        // before a rollout must not finish after the rollout's run and put its older answer in place.
        let _one_at_a_time = self.selfcheck_run.lock().unwrap_or_else(|e| e.into_inner());
        let active = match self.store.active() {
            Ok(Some(a)) => a,
            _ => return self.tripwire_failure().is_none(),
        };
        let tool = id(self.cfg().tool.clone());
        let deny = self.cfg().deny_unlisted();
        let licence = self.cfg().licence.clone();
        let both = || {
            let mut r = run(&active.bundle, &tool, deny);
            if let Some(lc) = &licence {
                let l = run_licence(&active.bundle, deny, lc);
                r.passed += l.passed;
                r.failed.extend(l.failed);
                r.skipped.extend(l.skipped);
            }
            r
        };
        let report = std::panic::catch_unwind(std::panic::AssertUnwindSafe(both)).unwrap_or_else(|_| Report {
            passed: 0,
            failed: vec![Failure {
                rule: "(self-check)".into(),
                kind: "self_check",
                operation: "-".into(),
                expected: "run",
                actual: "panic".into(),
                reason: "the self-check itself failed".into(),
                call: "-".into(),
            }],
            skipped: vec![],
        });
        let now = (self.clock)();
        let ok = report.ok();
        let was_ok = {
            let mut s = self.selfcheck.write().unwrap_or_else(|e| e.into_inner());
            let was = s.report.as_ref().is_none_or(Report::ok);
            s.at_ms = now;
            s.policy = Some(active.digest.to_string());
            if ok {
                s.last_ok_ms = Some(now);
            }
            s.report = Some(report.clone());
            was
        };
        self.telemetry.set_gauge("geo_guard.tripwires_failed", report.failed.len() as f64);
        if !ok {
            for line in report.log_lines() {
                eprintln!("{line}");
            }
        } else if !was_ok {
            eprintln!("geo-guard: tripwires pass again ({}); the Guard is ready ({why})", report.summary());
        }
        ok
    }

    /// Run the tripwires again if the policy in the store is not the one they last ran on. A policy can arrive without
    /// a trigger of this process (another replica on a shared store rolled it out, a restore put one back); a call is
    /// never decided under a policy the tripwires have not seen.
    pub(crate) fn tripwires_current(&self, active: &Digest) {
        let seen = self.selfcheck.read().unwrap_or_else(|e| e.into_inner()).policy.clone();
        if seen.as_deref() != Some(active.as_str()) {
            self.run_tripwires("the policy changed");
        }
    }

    /// Why this Guard must refuse every call, when its last self-check failed.
    pub fn tripwire_failure(&self) -> Option<String> {
        let s = self.selfcheck.read().unwrap_or_else(|e| e.into_inner());
        let r = s.report.as_ref()?;
        (!r.ok()).then(|| r.refusal())
    }

    /// The rules whose tripwire failed (for the refusal's detail).
    pub(crate) fn tripwire_failed_rules(&self) -> Vec<String> {
        let s = self.selfcheck.read().unwrap_or_else(|e| e.into_inner());
        s.report.as_ref().map(Report::failed_rules).unwrap_or_default()
    }

    /// The status block: tripwires passed N of M, the rules that failed, and how many cannot be self-tested.
    pub fn tripwire_status(&self) -> J {
        let s = self.selfcheck.read().unwrap_or_else(|e| e.into_inner());
        let interval = self.cfg().tripwire_interval_s.unwrap_or(300);
        match &s.report {
            None => json!({"ran": false, "ok": null, "interval_s": interval}),
            Some(r) => {
                let mut j = r.to_json();
                j["ran"] = json!(true);
                j["ok"] = json!(r.ok());
                j["checked_at_ms"] = json!(s.at_ms.to_string());
                j["last_ok_at_ms"] = json!(s.last_ok_ms.map(|v| v.to_string()));
                j["policy"] = json!(s.policy);
                j["interval_s"] = json!(interval);
                j["when_failed"] = json!(if self.mode == GuardMode::Enforce {
                    "not ready (/readyz 503) and every call is refused with a guard body"
                } else {
                    "not ready (/readyz 503); calls are still forwarded because this Guard only watches"
                });
                j
            }
        }
    }
}

/// The periodic run: wakes every second, runs when `tripwire_interval_s` of the configuration (read each time, so a
/// reload changes it) has passed. 0 turns it off.
pub fn spawn(g: Arc<Guard>, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let mut last = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(500));
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let every = g.cfg().tripwire_interval_s.unwrap_or(300);
            if every == 0 {
                last = Instant::now();
            } else if last.elapsed() >= Duration::from_secs(every) {
                last = Instant::now();
                g.run_tripwires("periodic");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Value {
        Value::Dec(s.into())
    }

    #[test]
    fn one_unit_past_a_bound_is_exact_in_its_own_scale() {
        assert_eq!(step(&Value::int(200000), 1).as_deref(), Some("200001"));
        assert_eq!(step(&Value::int(10000), -1).as_deref(), Some("9999"));
        assert_eq!(step(&d("50.00"), 1).as_deref(), Some("50.01"));
        assert_eq!(step(&d("0.00"), -1).as_deref(), Some("-0.01"));
        assert_eq!(step(&d("-0.01"), 1).as_deref(), Some("0.00"));
        assert_eq!(step(&d("99.99"), 1).as_deref(), Some("100.00"));
        assert_eq!(step(&Value::int(0), -1).as_deref(), Some("-1"));
        assert_eq!(step(&Value::Str("5".into()), 1), None);
    }

    #[test]
    fn a_refused_text_is_one_no_suffix_matches() {
        let v = text_no_suffix_matches(&["x".into(), "-Q".into()]);
        assert!(v.starts_with("geometer-tripwire-") && !v.ends_with('x'));
        assert!(!v.to_ascii_lowercase().ends_with("-q"));
        // An empty suffix admits everything: the fallback is returned and the tripwire will fail on it.
        assert!(text_no_suffix_matches(&["".into()]).starts_with("geometer-tripwire-"));
        assert_ne!(text_not_in(&["geometer-tripwire-x"]), "geometer-tripwire-x");
    }

    #[test]
    fn nested_fields_are_written_as_nested_json() {
        let n = Lit::Num("5".into());
        assert_eq!(body_json("amount.value", &n, true), r#"{"amount":{"value":5}}"#);
        assert_eq!(body_json("amount.value", &n, false), r#"{"amount.value":5}"#);
        assert_eq!(body_json("to", &Lit::Text("a\"b".into()), false), r#"{"to":"a\"b"}"#);
    }
}
