//! `geo-guard compile`: a per-upstream limits spec becomes a policy bundle.
//!
//! The spec is a small JSON contract (schema 1, written up in `docs/guard-limits-spec.md`) that a generator outside
//! this repository fills in with one client's numbers. The compiler refuses anything it does not understand: an
//! unknown field, a duplicate key, a number where an exact amount belongs, a rule that names an operation with no
//! route, a rule that Guard would silently leave out. What it accepts it turns into the same [`PolicyBundle`] that
//! `geo guard bundle` builds from an engine project, with every rule reviewed step by step to `production` in the
//! name of the spec's `reviewed_by`.
//!
//! `reviewed_by` is a declaration. The compiler cannot know that a person looked at the numbers, and it says so in
//! its output.

use geo_contracts::{
    ActivationState, Canon, Condition, FailAction, FailCause, FailPolicyEntry, GuardIntent, GuardLimit, GuardRoute, Id,
    IntentLevel, LimitKind, PolicyBundle, ReceiptLookup, Review, RouteKind, RuleBody, Value,
};
use geo_rules::{activation, binding, guard as policy};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The only spec schema this compiler reads.
pub const SPEC_SCHEMA: u32 = 1;

/// The name the Guard engine uses to exclude an approval reference from a call's digest. Fixed: see the spec doc,
/// "Approvals".
const APPROVAL_FIELD: &str = "approval";

const DEFAULT_APPROVAL_TTL_SECONDS: u64 = 900;
const DEFAULT_EVAL_TIMEOUT_MS: u64 = 250;

// ------------------------------------------------------------------ the spec

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub schema: u32,
    pub tenant: String,
    pub tool: String,
    pub name: String,
    pub version: u64,
    pub reviewed_by: String,
    #[serde(default)]
    pub approval_ttl_seconds: Option<u64>,
    #[serde(default)]
    pub eval_timeout_ms: Option<u64>,
    #[serde(default)]
    pub valid_until_ms: Option<u64>,
    pub routes: Vec<RouteSpec>,
    #[serde(default)]
    pub rules: Vec<RuleSpec>,
    #[serde(default)]
    pub limits: Vec<LimitSpec>,
    #[serde(default)]
    pub intents: Vec<IntentSpec>,
    #[serde(default)]
    pub fail_policy: Vec<FailSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteSpec {
    pub method: String,
    pub path: String,
    pub operation: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RuleSpec {
    ArgumentBound {
        id: String,
        operation: String,
        field: String,
        #[serde(default)]
        min: Option<String>,
        #[serde(default)]
        max: Option<String>,
        #[serde(default)]
        units: BTreeMap<String, String>,
        /// How the provider takes the number on the wire (ADR-0060): `"number"` (the default: a JSON number) or
        /// `"string"` (text that spells it exactly, as a query string, a path, a form body or a provider that wants a
        /// JSON string does). Guard refuses a value written any other way.
        #[serde(default)]
        encoding: Option<String>,
    },
    ArgumentAllowlist {
        id: String,
        operation: String,
        field: String,
        /// `"suffix"` (the default: the value must END with one of `allowed_suffixes`) or `"exact"` (the value must BE
        /// one of `allowed_values`). Exact is compiled as a forbidden call with `unless` conditions, so the bundle
        /// schema is unchanged.
        #[serde(default, rename = "match")]
        match_mode: Option<String>,
        #[serde(default)]
        allowed_suffixes: Vec<String>,
        #[serde(default)]
        allowed_values: Vec<String>,
    },
    CallBoundApproval {
        id: String,
        operation: String,
        amount_field: String,
        threshold: String,
        #[serde(default)]
        units: BTreeMap<String, String>,
        /// How the provider takes `amount_field` on the wire (D81): `"number"` (default) or `"string"` (text that
        /// spells the number exactly; bare JSON numbers are refused).
        #[serde(default)]
        encoding: Option<String>,
    },
    AtMostOnceEffect {
        id: String,
        operation: String,
    },
    ForbiddenCall {
        id: String,
        operation: String,
    },
}

impl RuleSpec {
    fn id(&self) -> &str {
        match self {
            RuleSpec::ArgumentBound { id, .. }
            | RuleSpec::ArgumentAllowlist { id, .. }
            | RuleSpec::CallBoundApproval { id, .. }
            | RuleSpec::AtMostOnceEffect { id, .. }
            | RuleSpec::ForbiddenCall { id, .. } => id,
        }
    }
    fn operation(&self) -> &str {
        match self {
            RuleSpec::ArgumentBound { operation, .. }
            | RuleSpec::ArgumentAllowlist { operation, .. }
            | RuleSpec::CallBoundApproval { operation, .. }
            | RuleSpec::AtMostOnceEffect { operation, .. }
            | RuleSpec::ForbiddenCall { operation, .. } => operation,
        }
    }
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LimitKindSpec {
    Spend,
    Count,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitSpec {
    pub id: String,
    pub kind: LimitKindSpec,
    pub operation: String,
    #[serde(default)]
    pub amount_field: Option<String>,
    #[serde(default)]
    pub scope: Vec<String>,
    pub cap: String,
    #[serde(default)]
    pub window_seconds: Option<u64>,
    /// For `spend` limits (D81): `"number"` (default) or `"string"` (text that spells the number exactly; bare JSON
    /// numbers are refused). Refused on `count` limits.
    #[serde(default)]
    pub encoding: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntentSpec {
    pub operation: String,
    pub key_fields: Vec<String>,
    #[serde(default)]
    pub idempotency_header: Option<String>,
    #[serde(default)]
    pub retry_safe: bool,
    #[serde(default)]
    pub derive_key: Option<bool>,
    #[serde(default)]
    pub key_lifetime_seconds: Option<u64>,
    #[serde(default)]
    pub receipt: Option<ReceiptSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptSpec {
    pub v: u32,
    pub by_identity: String,
    #[serde(default)]
    pub by_id: Option<String>,
    pub identity_field: String,
    pub identity_arg: String,
    #[serde(default)]
    pub status_field: Option<String>,
    #[serde(default)]
    pub confirmed: Vec<String>,
    #[serde(default)]
    pub pending: Vec<String>,
    #[serde(default)]
    pub failed: Vec<String>,
    #[serde(default)]
    pub ambiguous: Vec<String>,
    #[serde(default)]
    pub page_cursor: Option<String>,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CauseSpec {
    EvaluationTimeout,
    StaleState,
    UpstreamOutage,
    LedgerFull,
    StoreUnavailable,
    EvaluationFailed,
    ClockUntrusted,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ActionSpec {
    FailOpen,
    FailClosed,
    Hold,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailSpec {
    pub operation: String,
    pub cause: CauseSpec,
    pub action: ActionSpec,
}

// ------------------------------------------------------------- validation

/// Collects every problem, so a generator sees them all at once.
#[derive(Default)]
struct Problems(Vec<String>);

impl Problems {
    fn add(&mut self, at: impl std::fmt::Display, msg: impl std::fmt::Display) {
        self.0.push(format!("{at}: {msg}"));
    }
}

fn operation_name_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_lowercase()
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

fn param_name_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

fn header_name_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

/// One path segment of a route: a literal, `{name}`, or `{name}literal`. Returns the parameter name, if any.
fn segment(seg: &str) -> Result<Option<&str>, String> {
    if !seg.contains(['{', '}']) {
        return if seg.is_empty() { Err("an empty segment".into()) } else { Ok(None) };
    }
    let Some(rest) = seg.strip_prefix('{') else {
        return Err(format!("segment {seg:?}: a parameter must start the segment, as {{name}}"));
    };
    let Some((name, suffix)) = rest.split_once('}') else { return Err(format!("segment {seg:?}: unclosed {{")) };
    if !param_name_ok(name) {
        return Err(format!("segment {seg:?}: {name:?} is not a parameter name (letters, digits and _)"));
    }
    if suffix.contains(['{', '}']) {
        return Err(format!("segment {seg:?}: one parameter per segment"));
    }
    Ok(Some(name))
}

fn check_path(path: &str) -> Result<BTreeSet<String>, String> {
    if !path.starts_with('/') {
        return Err("a path starts with /".into());
    }
    if path.contains(['?', '#', ' ']) {
        return Err("a path holds no query (?), fragment (#) or space: a query string is not part of a route".into());
    }
    if path == "/" {
        return Ok(BTreeSet::new());
    }
    if path.ends_with('/') {
        return Err("a path does not end with / (Guard matches the path as the agent sends it)".into());
    }
    let mut params = BTreeSet::new();
    for seg in path[1..].split('/') {
        if seg == "." || seg == ".." {
            return Err("a path holds no . or .. segment".into());
        }
        if let Some(name) = segment(seg)?
            && !params.insert(name.to_string())
        {
            return Err(format!("the parameter {name} appears twice"));
        }
    }
    Ok(params)
}

/// Whether one request path could match both templates (same shape, every segment pair compatible).
fn overlaps(a: &str, b: &str) -> bool {
    let (sa, sb): (Vec<&str>, Vec<&str>) = (a.split('/').collect(), b.split('/').collect());
    sa.len() == sb.len() && sa.iter().zip(&sb).all(|(x, y)| x.contains('{') || y.contains('{') || x == y)
}

/// Literal segments, the engine's score for picking among routes that match one path.
fn literals(p: &str) -> usize {
    p.split('/').filter(|s| !s.is_empty() && !s.contains('{')).count()
}

/// An exact amount: `valid_int_text` or `valid_dec_text`, at most six decimals (the engine reckons spend in
/// millionths). Returns the contract value and the amount in millionths.
fn amount(s: &str) -> Result<(Value, i128), String> {
    let v = if geo_contracts::value::valid_int_text(s) {
        Value::Int(s.into())
    } else if geo_contracts::value::valid_dec_text(s) {
        Value::Dec(s.into())
    } else {
        return Err(format!(
            "{s:?} is not an exact decimal: digits with an optional minus and decimal point, no exponent, plus sign, spaces, thousands separators or leading zeros"
        ));
    };
    match crate::util::micros_text(s) {
        Some(m) => Ok((v, m)),
        None => Err(format!("{s:?} has more than six decimal places or is too large")),
    }
}

fn validate(spec: &Spec) -> Vec<String> {
    let mut p = Problems::default();
    if spec.schema != SPEC_SCHEMA {
        p.add("schema", format!("this compiler reads schema {SPEC_SCHEMA}, not {}", spec.schema));
    }
    for (what, v) in
        [("tenant", &spec.tenant), ("tool", &spec.tool), ("name", &spec.name), ("reviewed_by", &spec.reviewed_by)]
    {
        if !Id::valid(v) {
            p.add(
                what,
                format!("{v:?} is not an id (letters, digits and . _ : / @ + -, starting with a letter or digit)"),
            );
        }
    }
    if spec.version == 0 {
        p.add("version", "must be 1 or more, and higher than the version already deployed");
    }
    let ttl = spec.approval_ttl_seconds.unwrap_or(DEFAULT_APPROVAL_TTL_SECONDS);
    if !(60..=7 * 86_400).contains(&ttl) {
        p.add("approval_ttl_seconds", "must be between 60 and 604800 (a person needs time to answer, and the approval must outlast the upstream timeout)");
    }
    if spec.eval_timeout_ms.is_some_and(|t| t == 0 || t > 10_000) {
        p.add("eval_timeout_ms", "must be between 1 and 10000");
    }

    // Routes.
    if spec.routes.is_empty() {
        p.add("routes", "at least one route: a call with no route is refused as unlisted");
    }
    let mut ops: BTreeSet<&str> = BTreeSet::new();
    let mut seen: BTreeSet<(String, &str)> = BTreeSet::new();
    for (i, r) in spec.routes.iter().enumerate() {
        let at = format!("routes[{i}] ({} {})", r.method, r.path);
        if !matches!(r.method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
            p.add(&at, "method must be one of GET, POST, PUT, PATCH, DELETE (capitals)");
        }
        if let Err(e) = check_path(&r.path) {
            p.add(&at, e);
        }
        if !operation_name_ok(&r.operation) || r.operation == "mcp" {
            p.add(
                &at,
                format!(
                    "operation {:?} must be lower-case letters, digits and _, starting with a letter (and not \"mcp\")",
                    r.operation
                ),
            );
        }
        if !seen.insert((r.method.clone(), r.path.as_str())) {
            p.add(&at, "the same method and path appear twice");
        }
        ops.insert(r.operation.as_str());
    }
    for (i, a) in spec.routes.iter().enumerate() {
        for (j, b) in spec.routes.iter().enumerate().skip(i + 1) {
            if a.method == b.method
                && a.path != b.path
                && overlaps(&a.path, &b.path)
                && literals(&a.path) == literals(&b.path)
            {
                p.add(
                    format!("routes[{i}] and routes[{j}]"),
                    format!(
                        "{} and {} can match the same request equally well; Guard would pick by order",
                        a.path, b.path
                    ),
                );
            }
        }
    }
    let known = |op: &str| ops.contains(op);

    // Rules.
    if spec.rules.is_empty() {
        p.add("rules", "at least one rule: a bundle with no reviewed rule cannot run in enforce mode (its ceiling would be guard_shadow)");
    }
    let mut ids: BTreeSet<&str> = BTreeSet::new();
    let mut approvals: BTreeSet<&str> = BTreeSet::new();
    let mut once_ops: BTreeSet<&str> = BTreeSet::new();
    for (i, r) in spec.rules.iter().enumerate() {
        let at = format!("rules[{i}] ({})", r.id());
        if !Id::valid(r.id()) {
            p.add(&at, "the id is not an id");
        } else if !ids.insert(r.id()) {
            p.add(&at, "the id is used twice (rule and limit ids share one namespace)");
        }
        if !known(r.operation()) {
            p.add(&at, format!("operation {:?} has no route: a rule on an operation nobody can reach protects nothing; add its route or remove the rule", r.operation()));
        }
        match r {
            RuleSpec::ArgumentBound { operation, field, min, max, encoding, .. } => {
                if field.is_empty() {
                    p.add(&at, "field is empty");
                }
                match encoding.as_deref() {
                    None | Some("number") => {
                        // Every value Guard can read from a path or a query string is text, so a bound that wants a
                        // JSON number there would refuse every call.
                        let routes: Vec<&RouteSpec> =
                            spec.routes.iter().filter(|r| &r.operation == operation).collect();
                        let in_path = routes.iter().any(|r| {
                            check_path(&r.path).is_ok_and(|ps| ps.contains(field.split('.').next().unwrap_or("")))
                        });
                        if in_path {
                            p.add(&at, format!("{field} is a path parameter, which is always text: a bound that wants a JSON number would refuse every call. Declare \"encoding\": \"string\" if the number is written in the path"));
                        } else if !routes.is_empty() && routes.iter().all(|r| r.method == "GET") {
                            p.add(&at, format!("{operation} is only reached by GET, so {field} can only come from the query string, which is always text: a bound that wants a JSON number would refuse every call. Declare \"encoding\": \"string\""));
                        }
                    }
                    Some(geo_rules::calls::ENCODING_STRING) => {}
                    Some(other) => p.add(
                        &at,
                        format!("encoding must be \"number\" (a JSON number, the default) or \"string\" (text that spells the number exactly), not {other:?}"),
                    ),
                }
                let mut bounds = vec![];
                for (name, v) in [("min", min), ("max", max)] {
                    if let Some(v) = v {
                        match amount(v) {
                            Ok((_, m)) => bounds.push(m),
                            Err(e) => p.add(&at, format!("{name}: {e}")),
                        }
                    }
                }
                if min.is_none() && max.is_none() {
                    p.add(&at, "needs a min, a max or both");
                }
                if let [lo, hi] = bounds[..]
                    && lo > hi
                {
                    p.add(&at, "min is above max");
                }
            }
            RuleSpec::ArgumentAllowlist { field, match_mode, allowed_suffixes, allowed_values, .. } => {
                if field.is_empty() {
                    p.add(&at, "field is empty");
                }
                let bad =
                    |v: &Vec<String>| v.is_empty() || v.len() > 50 || v.iter().any(|s| s.is_empty() || s.len() > 200);
                match match_mode.as_deref() {
                    None | Some("suffix") => {
                        if bad(allowed_suffixes) {
                            p.add(
                                &at,
                                "allowed_suffixes needs one or more non-empty strings of at most 200 characters",
                            );
                        }
                        if !allowed_values.is_empty() {
                            p.add(&at, "allowed_values belongs to \"match\": \"exact\"; this rule matches the end of a value, so list allowed_suffixes");
                        }
                    }
                    Some("exact") => {
                        if bad(allowed_values) {
                            p.add(&at, "\"match\": \"exact\" needs allowed_values: one to fifty non-empty strings of at most 200 characters");
                        }
                        if !allowed_suffixes.is_empty() {
                            p.add(&at, "allowed_suffixes belongs to the default \"match\": \"suffix\"; an exact rule lists allowed_values");
                        }
                        if allowed_values.iter().collect::<std::collections::BTreeSet<_>>().len()
                            != allowed_values.len()
                        {
                            p.add(&at, "allowed_values lists a value twice");
                        }
                        if field.contains('.') {
                            p.add(&at, "an exact rule reads the argument named field as written; a dotted (nested) name is not followed");
                        }
                    }
                    Some(other) => p.add(&at, format!("match must be \"suffix\" or \"exact\", not {other:?}")),
                }
            }
            RuleSpec::CallBoundApproval { operation, amount_field, threshold, encoding, .. } => {
                if amount_field.is_empty() {
                    p.add(&at, "amount_field is empty");
                }
                match encoding.as_deref() {
                    None | Some("number") | Some(geo_rules::calls::ENCODING_STRING) => {}
                    Some(other) => p.add(
                        &at,
                        format!("encoding must be \"number\" (a JSON number, the default) or \"string\" (text that spells the number exactly), not {other:?}"),
                    ),
                }
                match amount(threshold) {
                    Ok((_, m)) if m < 0 => p.add(&at, "threshold is negative"),
                    Ok(_) => {}
                    Err(e) => p.add(&at, format!("threshold: {e}")),
                }
                if !approvals.insert(operation.as_str()) {
                    p.add(&at, format!("a second call_bound_approval on {operation}"));
                }
            }
            RuleSpec::AtMostOnceEffect { operation, .. } => {
                if !once_ops.insert(operation.as_str()) {
                    p.add(&at, format!("a second at_most_once_effect on {operation}"));
                }
                let has = spec.intents.iter().any(|t| &t.operation == operation && !t.key_fields.is_empty());
                if !has {
                    p.add(&at, format!("needs an entry in intents for {operation} with key_fields: without one Guard cannot tell a repeat from a first call, and would leave this rule out of the bundle"));
                }
            }
            RuleSpec::ForbiddenCall { .. } => {}
        }
    }

    // Limits.
    for (i, l) in spec.limits.iter().enumerate() {
        let at = format!("limits[{i}] ({})", l.id);
        if !Id::valid(&l.id) {
            p.add(&at, "the id is not an id");
        } else if !ids.insert(l.id.as_str()) {
            p.add(&at, "the id is used twice (rule and limit ids share one namespace)");
        }
        if !known(&l.operation) {
            p.add(&at, format!("operation {:?} has no route", l.operation));
        }
        match l.kind {
            LimitKindSpec::Spend => {
                if l.amount_field.as_deref().is_none_or(str::is_empty) {
                    p.add(&at, "a spend limit needs amount_field");
                }
                match l.encoding.as_deref() {
                    None | Some("number") | Some(geo_rules::calls::ENCODING_STRING) => {}
                    Some(other) => p.add(
                        &at,
                        format!("encoding must be \"number\" (a JSON number, the default) or \"string\" (text that spells the number exactly), not {other:?}"),
                    ),
                }
                match amount(&l.cap) {
                    Ok((_, m)) if m <= 0 => {
                        p.add(&at, "cap must be above zero (to stop an operation altogether use a forbidden_call rule)")
                    }
                    Ok((_, m)) if i64::try_from(m).is_err() => p.add(&at, "cap is too large"),
                    Ok(_) => {}
                    Err(e) => p.add(&at, format!("cap: {e}")),
                }
            }
            LimitKindSpec::Count => {
                if l.amount_field.is_some() {
                    p.add(&at, "a count limit has no amount_field");
                }
                if l.encoding.is_some() {
                    p.add(&at, "a count limit has no encoding");
                }
                // The engine reads a count cap only as an integer; anything else becomes 0 and refuses every call.
                match l.cap.parse::<i64>() {
                    Ok(n) if n > 0 && geo_contracts::value::valid_int_text(&l.cap) => {}
                    _ => p.add(&at, format!("cap {:?} must be a whole number above zero, written without a decimal point (to stop an operation altogether use a forbidden_call rule)", l.cap)),
                }
            }
        }
        if l.scope.iter().any(String::is_empty) {
            p.add(&at, "scope holds an empty field name");
        }
        if l.window_seconds.is_some_and(|w| w == 0 || w > 366 * 86_400) {
            p.add(&at, "window_seconds must be between 1 and 31622400; leave it out for a cap that never resets");
        }
    }

    // Intents.
    let mut intent_ops: BTreeSet<&str> = BTreeSet::new();
    for (i, t) in spec.intents.iter().enumerate() {
        let at = format!("intents[{i}] ({})", t.operation);
        if !known(&t.operation) {
            p.add(&at, format!("operation {:?} has no route", t.operation));
        }
        if !intent_ops.insert(t.operation.as_str()) {
            p.add(&at, "a second intent for this operation");
        }
        if !once_ops.contains(t.operation.as_str()) {
            p.add(&at, "there is no at_most_once_effect rule for this operation, so the intent would never be used");
        }
        if t.key_fields.is_empty() || t.key_fields.iter().any(String::is_empty) {
            p.add(&at, "key_fields needs one or more field names (a path parameter or a body field)");
        }
        if t.key_fields.iter().collect::<BTreeSet<_>>().len() != t.key_fields.len() {
            p.add(&at, "key_fields repeats a field");
        }
        match &t.idempotency_header {
            Some(h) if !header_name_ok(h) => p.add(&at, format!("idempotency_header {h:?} is not a header name")),
            None => {
                if t.retry_safe || t.derive_key == Some(true) || t.key_lifetime_seconds.is_some() {
                    p.add(&at, "retry_safe, derive_key and key_lifetime_seconds need an idempotency_header");
                }
            }
            Some(_) => {}
        }
        if t.key_lifetime_seconds == Some(0) {
            p.add(&at, "key_lifetime_seconds must be above zero");
        }
        if let Some(r) = &t.receipt {
            if r.v != 1 {
                p.add(&at, "receipt.v must be 1");
            }
            if !r.by_identity.starts_with('/') || r.by_id.as_deref().is_some_and(|b| !b.starts_with('/')) {
                p.add(&at, "receipt paths start with /");
            }
            if r.identity_field.is_empty() || r.identity_arg.is_empty() {
                p.add(&at, "receipt.identity_field and receipt.identity_arg are needed");
            }
        }
    }

    // Fail policy.
    let mut fail_seen: BTreeSet<(&str, u8)> = BTreeSet::new();
    for (i, f) in spec.fail_policy.iter().enumerate() {
        let at = format!("fail_policy[{i}] ({} {:?})", f.operation, f.cause);
        if f.operation != "*" && !known(&f.operation) {
            p.add(&at, format!("operation {:?} has no route (use \"*\" for every operation)", f.operation));
        }
        if f.action == ActionSpec::FailOpen {
            p.add(&at, "fail_open is not accepted in schema 1: Guard failing closed is the production minimum. Use fail_closed (the default when an entry is missing) or hold");
        }
        if !fail_seen.insert((f.operation.as_str(), f.cause as u8)) {
            p.add(&at, "the same operation and cause appear twice");
        }
    }
    p.0
}

// ------------------------------------------------------------------ build

fn cause(c: CauseSpec) -> FailCause {
    match c {
        CauseSpec::EvaluationTimeout => FailCause::EvaluationTimeout,
        CauseSpec::StaleState => FailCause::StaleState,
        CauseSpec::UpstreamOutage => FailCause::UpstreamOutage,
        CauseSpec::LedgerFull => FailCause::LedgerFull,
        CauseSpec::StoreUnavailable => FailCause::StoreUnavailable,
        CauseSpec::EvaluationFailed => FailCause::EvaluationFailed,
        CauseSpec::ClockUntrusted => FailCause::ClockUntrusted,
    }
}

fn action(a: ActionSpec) -> FailAction {
    match a {
        ActionSpec::FailOpen => FailAction::FailOpen,
        ActionSpec::FailClosed => FailAction::FailClosed,
        ActionSpec::Hold => FailAction::Hold,
    }
}

fn num(s: &str) -> Value {
    amount(s).map(|(v, _)| v).unwrap_or_else(|_| Value::Str(s.into()))
}

/// A rule's body, its `unless` conditions and its units. An exact allowlist is a forbidden call that is not applicable
/// when the field is exactly one of the listed values: no new rule family, so the bundle schema, the rule digest and
/// every reader of a bundle (the verifier included) stay as they are. A missing field, another value or another type
/// refuses the call.
fn rule_body(tool: &Id, r: &RuleSpec) -> (RuleBody, Vec<Condition>, BTreeMap<String, String>) {
    let op = |o: &str| o.to_string();
    match r {
        RuleSpec::ArgumentAllowlist { operation, field, match_mode: Some(m), allowed_values, .. } if m == "exact" => (
            RuleBody::ForbiddenCall { tool: tool.clone(), operation: op(operation) },
            allowed_values.iter().map(|v| Condition { column: field.clone(), equals: Value::Str(v.clone()) }).collect(),
            BTreeMap::new(),
        ),
        other => {
            let (body, units) = rule_body_plain(tool, other);
            (body, vec![], units)
        }
    }
}

fn rule_body_plain(tool: &Id, r: &RuleSpec) -> (RuleBody, BTreeMap<String, String>) {
    let op = |o: &str| o.to_string();
    match r {
        RuleSpec::ArgumentBound { operation, field, min, max, units, encoding, .. } => (
            RuleBody::ArgumentBound {
                tool: tool.clone(),
                operation: op(operation),
                field: field.clone(),
                min: min.as_deref().map(num),
                max: max.as_deref().map(num),
                // "number" is the default and is written as absent, so a spec that says it keeps the digest of one
                // that does not.
                encoding: encoding.as_deref().filter(|e| *e != "number").map(str::to_string),
            },
            units.clone(),
        ),
        RuleSpec::ArgumentAllowlist { operation, field, allowed_suffixes, .. } => (
            RuleBody::ArgumentAllowlist {
                tool: tool.clone(),
                operation: op(operation),
                field: field.clone(),
                allowed_suffixes: allowed_suffixes.clone(),
            },
            BTreeMap::new(),
        ),
        RuleSpec::CallBoundApproval { operation, amount_field, threshold, units, encoding, .. } => {
            let mut u = units.clone();
            if encoding.as_deref() == Some(geo_rules::calls::ENCODING_STRING) {
                u.insert(crate::engine::STRING_ENCODING_UNIT_KEY.into(), geo_rules::calls::ENCODING_STRING.into());
            }
            (
                RuleBody::CallBoundApproval {
                    tool: tool.clone(),
                    operation: op(operation),
                    amount_field: amount_field.clone(),
                    threshold: num(threshold),
                    approval_field: APPROVAL_FIELD.into(),
                },
                u,
            )
        }
        RuleSpec::AtMostOnceEffect { operation, .. } => {
            (RuleBody::AtMostOnceEffect { tool: tool.clone(), operation: op(operation) }, BTreeMap::new())
        }
        RuleSpec::ForbiddenCall { operation, .. } => {
            (RuleBody::ForbiddenCall { tool: tool.clone(), operation: op(operation) }, BTreeMap::new())
        }
    }
}

/// Review one rule step by step to `production`, in the name of the spec's reviewer.
fn reviewed_to_production(
    rule: &geo_contracts::RuleVersion,
    reviewer: &Id,
    scope: &str,
    note: &str,
) -> Result<geo_contracts::Activation, String> {
    let mut a = activation::candidate(rule);
    for step in [
        ActivationState::IntentReviewed,
        ActivationState::CiEnabled,
        ActivationState::GuardShadow,
        ActivationState::Production,
    ] {
        let review = Review {
            reviewer: reviewer.clone(),
            rule_digest: rule.digest.clone(),
            scope: scope.into(),
            accepted: true,
            note: note.into(),
        };
        a = activation::advance(&a, rule, step, review)?;
    }
    Ok(a)
}

/// What a successful compile gives back.
#[derive(Debug)]
pub struct Compiled {
    pub bundle: PolicyBundle,
    /// The summary `geo-guard compile` prints (the keys `geo guard bundle` prints, plus the spec's identity).
    pub report: J,
}

/// Compile a spec's bytes. All problems are returned together.
pub fn compile(bytes: &[u8]) -> Result<Compiled, Vec<String>> {
    // Exactly readable first: a duplicate key would be read differently by two parsers.
    geo_contracts::json::parse(bytes).map_err(|e| {
        vec![format!(
            "the spec is not exactly readable JSON (a duplicate key, trailing data or an unsupported number): {e}"
        )]
    })?;
    let spec: Spec =
        serde_json::from_slice(bytes).map_err(|e| vec![format!("the spec does not fit schema {SPEC_SCHEMA}: {e}")])?;
    let problems = validate(&spec);
    if !problems.is_empty() {
        return Err(problems);
    }
    build(&spec).map_err(|e| vec![e])
}

fn build(spec: &Spec) -> Result<Compiled, String> {
    let id = |s: &str| Id::new(s).map_err(|e| e.to_string());
    let (tenant, tool, name, reviewer) = (id(&spec.tenant)?, id(&spec.tool)?, id(&spec.name)?, id(&spec.reviewed_by)?);
    let scope = format!("{}/{}", spec.tenant, spec.tool);
    let note = format!("declared reviewed in the limits spec {} version {}", spec.name, spec.version);
    // No hash of the spec here: spacing in the file must not change the bundle's digest.
    let provenance =
        format!("geo-guard compile: {} version {}, reviewed by {}", spec.name, spec.version, spec.reviewed_by);

    let mut rules = vec![];
    for r in &spec.rules {
        let (body, unless, units) = rule_body(&tool, r);
        let rv = binding::version(id(r.id())?, body, unless, units, IntentLevel::ApprovedRule, &provenance);
        let act = reviewed_to_production(&rv, &reviewer, &scope, &note)?;
        rules.push((rv, Some(act)));
    }
    let limits = spec
        .limits
        .iter()
        .map(|l| {
            Ok(GuardLimit {
                id: id(&l.id)?,
                tool: tool.clone(),
                operation: l.operation.clone(),
                kind: match l.kind {
                    LimitKindSpec::Spend => LimitKind::Spend,
                    LimitKindSpec::Count => LimitKind::Count,
                },
                amount_field: if l.kind == LimitKindSpec::Spend
                    && l.encoding.as_deref() == Some(geo_rules::calls::ENCODING_STRING)
                {
                    l.amount_field.as_ref().map(|f| format!("{}{f}", crate::engine::STRING_AMOUNT_PREFIX))
                } else {
                    l.amount_field.clone()
                },
                scope: l.scope.clone(),
                cap: num(&l.cap),
                window_seconds: l.window_seconds,
                coordination: "guard_store".into(),
                reviewed_by: reviewer.clone(),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let intents = spec
        .intents
        .iter()
        .map(|t| GuardIntent {
            tool: tool.clone(),
            operation: t.operation.clone(),
            key_fields: t.key_fields.clone(),
            idempotency_header: t.idempotency_header.clone(),
            receipt_lookup: None,
            receipt_match_field: None,
            retry_safe: t.retry_safe,
            receipt: t.receipt.as_ref().map(|r| ReceiptLookup {
                v: r.v,
                by_identity: r.by_identity.clone(),
                by_id: r.by_id.clone(),
                identity_field: r.identity_field.clone(),
                identity_arg: r.identity_arg.clone(),
                status_field: r.status_field.clone(),
                confirmed: r.confirmed.clone(),
                pending: r.pending.clone(),
                failed: r.failed.clone(),
                ambiguous: r.ambiguous.clone(),
                page_cursor: r.page_cursor.clone(),
            }),
            key_lifetime_seconds: t.key_lifetime_seconds,
            derive_key: t.derive_key,
        })
        .collect();
    let routes = spec
        .routes
        .iter()
        .map(|r| GuardRoute {
            kind: RouteKind::Rest,
            method: Some(r.method.clone()),
            path: r.path.clone(),
            operation: r.operation.clone(),
        })
        .collect();
    let fail_policy = spec
        .fail_policy
        .iter()
        .map(|f| FailPolicyEntry { operation: f.operation.clone(), cause: cause(f.cause), action: action(f.action) })
        .collect();

    let bundle = policy::build(policy::BundleSpec {
        tenant,
        name,
        version: spec.version,
        valid_until_ms: spec.valid_until_ms,
        eval_timeout_ms: spec.eval_timeout_ms.unwrap_or(DEFAULT_EVAL_TIMEOUT_MS),
        approval_ttl_seconds: spec.approval_ttl_seconds.unwrap_or(DEFAULT_APPROVAL_TTL_SECONDS),
        routes,
        rules,
        limits,
        intents,
        fail_policy,
    })?;
    // A rule or limit Guard cannot decide is left out of the bundle and listed here. A spec that promised it is
    // refused rather than shipped with the promise missing.
    if !bundle.unsupported.is_empty() {
        return Err(format!(
            "Guard cannot enforce everything the spec promises, so no bundle was written: {}",
            bundle.unsupported.join("; ")
        ));
    }
    if !policy::may_enforce(&bundle) {
        return Err("the bundle's ceiling is below production, so it could not run in enforce mode".into());
    }
    // The bundle must hold up to its own tripwires: a rule that would not refuse its own boundary value is refused here
    // rather than discovered by a Guard. (What a tripwire cannot test is listed in the summary, not passed.)
    let tripwires = crate::selfcheck::run(&bundle, &tool_id(spec)?, true);
    if !tripwires.ok() {
        return Err(format!(
            "a rule of this spec would not hold, so no bundle was written: {}",
            tripwires
                .failed
                .iter()
                .map(|f| format!("{} expected {} for {}, got {} ({})", f.rule, f.expected, f.call, f.actual, f.reason))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    let cov = policy::coverage(&bundle);
    let report = json!({
        "digest": policy::digest(&bundle).as_str(),
        "ceiling": bundle.ceiling.as_str(),
        "tenant": spec.tenant,
        "tool": spec.tool,
        "name": spec.name,
        "version": spec.version,
        "rules": bundle.rules.len(),
        "limits": bundle.limits.len(),
        "routes": bundle.routes.len(),
        "reviewed_by": spec.reviewed_by,
        "review": "declared in the spec; compile does not check that a person reviewed these numbers",
        "stops_before_dispatch": cov.stops_before_dispatch,
        "needs_provider_coordination": cov.needs_provider,
        "unsupported": cov.unsupported,
        "tripwires": tripwires.to_json(),
    });
    Ok(Compiled { bundle, report })
}

fn tool_id(spec: &Spec) -> Result<Id, String> {
    Id::new(spec.tool.as_str()).map_err(|e| e.to_string())
}

/// `geo-guard compile --spec <spec.json> --out <bundle.json>`: read, compile, write. The output file is written
/// whole (a temporary file, then a rename) and only when the compile succeeded, so a reload never sees half a bundle.
pub fn compile_file(spec: &Path, out: &Path) -> Result<J, Vec<String>> {
    let bytes = std::fs::read(spec).map_err(|e| vec![format!("{}: {e}", spec.display())])?;
    let compiled = compile(&bytes)?;
    let tmp = out.with_extension("json.tmp");
    std::fs::write(&tmp, compiled.bundle.encode()).map_err(|e| vec![format!("{}: {e}", tmp.display())])?;
    std::fs::rename(&tmp, out).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        vec![format!("{}: {e}", out.display())]
    })?;
    Ok(compiled.report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Razorpay-shaped spec: the shape the pathway generator fills in.
    fn razorpay() -> J {
        json!({
            "schema": 1,
            "tenant": "glow-salon",
            "tool": "razorpay",
            "name": "glow-salon-razorpay",
            "version": 3,
            "reviewed_by": "builder-arjun",
            "approval_ttl_seconds": 900,
            "routes": [
                {"method": "POST", "path": "/v1/payment_links", "operation": "create_link"},
                {"method": "GET", "path": "/v1/payment_links/{id}", "operation": "read_link"},
                {"method": "POST", "path": "/v1/payments/{payment_id}/refund", "operation": "refund"},
                {"method": "POST", "path": "/v1/payouts", "operation": "payout"}
            ],
            "rules": [
                {"id": "deposit-amount", "kind": "argument_bound", "operation": "create_link", "field": "amount",
                 "min": "100", "max": "50000", "units": {"amount": "paise"}},
                {"id": "refund-limit", "kind": "call_bound_approval", "operation": "refund", "amount_field": "amount",
                 "threshold": "50000", "units": {"amount": "paise"}},
                {"id": "refund-once", "kind": "at_most_once_effect", "operation": "refund"},
                {"id": "no-payouts", "kind": "forbidden_call", "operation": "payout"}
            ],
            "limits": [
                {"id": "refunds-per-day", "kind": "spend", "operation": "refund", "amount_field": "amount",
                 "scope": [], "cap": "500000", "window_seconds": 86400},
                {"id": "links-per-hour", "kind": "count", "operation": "create_link", "scope": [], "cap": "60",
                 "window_seconds": 3600}
            ],
            "intents": [{"operation": "refund", "key_fields": ["payment_id"]}],
            "fail_policy": []
        })
    }

    fn compile_json(v: &J) -> Result<Compiled, Vec<String>> {
        compile(v.to_string().as_bytes())
    }

    fn refused(v: &J) -> String {
        match compile_json(v) {
            Ok(_) => panic!("expected a refusal"),
            Err(e) => e.join("\n"),
        }
    }

    /// `spec` with the JSON pointer `at` replaced by `to`.
    fn with(at: &str, to: J) -> J {
        let mut v = razorpay();
        *v.pointer_mut(at).unwrap_or_else(|| panic!("no {at}")) = to;
        v
    }

    #[test]
    fn a_razorpay_spec_compiles_to_a_production_bundle() {
        let c = compile_json(&razorpay()).unwrap();
        let b = &c.bundle;
        assert_eq!(b.tenant.as_str(), "glow-salon");
        assert_eq!(b.name.as_str(), "glow-salon-razorpay");
        assert_eq!(b.version, 3);
        assert_eq!(b.rules.len(), 4);
        assert_eq!(b.limits.len(), 2);
        assert_eq!(b.routes.len(), 4);
        assert!(b.unsupported.is_empty());
        assert_eq!(b.ceiling, ActivationState::Production);
        assert!(policy::may_enforce(b));
        assert_eq!(b.approval_ttl_seconds, 900);
        // Every rule was reviewed through all four steps by the named reviewer, and none is left a candidate.
        for br in &b.rules {
            assert_eq!(br.activation, ActivationState::Production, "{}", br.rule.id);
        }
        // The summary has the keys `geo guard bundle` prints.
        for k in ["digest", "ceiling", "rules", "stops_before_dispatch", "needs_provider_coordination", "unsupported"] {
            assert!(c.report.get(k).is_some(), "{k}");
        }
        assert_eq!(c.report["digest"], policy::digest(b).as_str());
        assert_eq!(c.report["ceiling"], "production");
        assert!(c.report["stops_before_dispatch"].as_array().unwrap().len() >= 5);
    }

    #[test]
    fn every_rule_carries_four_accepted_reviews_by_the_named_reviewer() {
        let spec: Spec = serde_json::from_value(razorpay()).unwrap();
        let tool = Id::new("razorpay").unwrap();
        let (body, unless, units) = rule_body(&tool, &spec.rules[3]);
        let rv = binding::version(Id::new("no-payouts").unwrap(), body, unless, units, IntentLevel::ApprovedRule, "t");
        let a = reviewed_to_production(&rv, &Id::new("builder-arjun").unwrap(), "glow-salon/razorpay", "n").unwrap();
        assert_eq!(a.state, ActivationState::Production);
        assert_eq!(a.reviews.len(), 4);
        assert!(a.reviews.iter().all(|r| r.accepted && r.reviewer.as_str() == "builder-arjun"));
    }

    #[test]
    fn the_bundle_survives_encode_decode_verify() {
        let c = compile_json(&razorpay()).unwrap();
        let again = PolicyBundle::decode(&c.bundle.encode()).unwrap();
        policy::verify(&again).unwrap();
        assert_eq!(policy::digest(&again), policy::digest(&c.bundle));
    }

    #[test]
    fn compiling_twice_gives_the_same_bytes_whatever_the_spacing() {
        let a = compile_json(&razorpay()).unwrap();
        let b = compile_json(&razorpay()).unwrap();
        assert_eq!(a.bundle.encode(), b.bundle.encode());
        // The same spec, pretty-printed.
        let pretty = serde_json::to_string_pretty(&razorpay()).unwrap();
        let c = compile(pretty.as_bytes()).unwrap();
        assert_eq!(c.bundle.encode(), a.bundle.encode());
        assert_eq!(c.report["digest"], a.report["digest"]);
    }

    #[test]
    fn a_changed_number_changes_the_digest() {
        let a = compile_json(&razorpay()).unwrap();
        let b = compile_json(&with("/rules/0/max", json!("60000"))).unwrap();
        assert_ne!(a.report["digest"], b.report["digest"]);
    }

    #[test]
    fn unknown_fields_are_refused_at_every_level() {
        for at in ["", "/routes/0", "/rules/0", "/rules/2", "/limits/0", "/intents/0"] {
            let mut v = razorpay();
            let target = if at.is_empty() { &mut v } else { v.pointer_mut(at).unwrap() };
            target.as_object_mut().unwrap().insert("surprise".into(), json!(1));
            let e = refused(&v);
            assert!(e.contains("surprise"), "{at}: {e}");
        }
        let mut v = razorpay();
        v["fail_policy"] =
            json!([{"operation": "*", "cause": "store_unavailable", "action": "fail_closed", "why": "x"}]);
        assert!(refused(&v).contains("why"));
    }

    #[test]
    fn a_duplicate_key_is_refused() {
        let text = r#"{"schema":1,"schema":1,"tenant":"a"}"#;
        let e = compile(text.as_bytes()).unwrap_err().join("\n");
        assert!(e.contains("exactly readable"), "{e}");
    }

    #[test]
    fn the_wrong_schema_is_refused() {
        assert!(refused(&with("/schema", json!(2))).contains("schema 1"));
    }

    #[test]
    fn a_rule_on_an_operation_with_no_route_is_refused() {
        let e = refused(&with("/rules/3/operation", json!("chargeback")));
        assert!(e.contains("no-payouts") && e.contains("has no route"), "{e}");
        let e = refused(&with("/limits/1/operation", json!("nowhere")));
        assert!(e.contains("links-per-hour") && e.contains("has no route"), "{e}");
        let e = refused(&with("/intents/0/operation", json!("nowhere")));
        assert!(e.contains("intents[0]") && e.contains("has no route"), "{e}");
    }

    #[test]
    fn amounts_must_be_exact_decimal_strings() {
        // A JSON number is not an amount.
        let e = refused(&with("/rules/0/max", json!(50000)));
        assert!(e.contains("expected a string"), "{e}");
        for bad in ["1e3", "050", ".5", "+5", "1,000", " 5", "5 ", "5.", "NaN", "0x10", "-0", "1.0000001", ""] {
            let e = refused(&with("/rules/0/max", json!(bad)));
            assert!(e.contains("deposit-amount"), "{bad:?}: {e}");
        }
        for ok in ["50000", "500.50", "0", "-5", "0.000001"] {
            let mut v = razorpay();
            v["rules"][0].as_object_mut().unwrap().remove("min");
            v["rules"][0]["max"] = json!(ok);
            compile_json(&v).unwrap_or_else(|e| panic!("{ok}: {e:?}"));
        }
        assert!(refused(&with("/rules/1/threshold", json!("-1"))).contains("negative"));
    }

    #[test]
    fn a_bound_needs_a_side_and_min_may_not_pass_max() {
        let mut v = razorpay();
        v["rules"][0].as_object_mut().unwrap().remove("min");
        v["rules"][0].as_object_mut().unwrap().remove("max");
        assert!(refused(&v).contains("min, a max or both"));
        let mut v = razorpay();
        v["rules"][0]["min"] = json!("60000");
        assert!(refused(&v).contains("min is above max"));
    }

    #[test]
    fn count_caps_are_whole_numbers_above_zero() {
        for bad in ["60.0", "0", "-3", "abc", "1e2", "060"] {
            let e = refused(&with("/limits/1/cap", json!(bad)));
            assert!(e.contains("links-per-hour") && e.contains("whole number"), "{bad:?}: {e}");
        }
    }

    #[test]
    fn spend_caps_are_decimals_above_zero_and_need_an_amount_field() {
        assert!(refused(&with("/limits/0/cap", json!("0"))).contains("above zero"));
        assert!(refused(&with("/limits/0/cap", json!("-5"))).contains("above zero"));
        assert!(refused(&with("/limits/0/cap", json!("5e5"))).contains("cap"));
        compile_json(&with("/limits/0/cap", json!("5000.50"))).unwrap();
        let mut v = razorpay();
        v["limits"][0].as_object_mut().unwrap().remove("amount_field");
        assert!(refused(&v).contains("needs amount_field"));
        let mut v = razorpay();
        v["limits"][1]["amount_field"] = json!("amount");
        assert!(refused(&v).contains("no amount_field"));
    }

    #[test]
    fn a_window_may_not_be_zero() {
        assert!(refused(&with("/limits/0/window_seconds", json!(0))).contains("window_seconds"));
    }

    #[test]
    fn at_most_once_without_an_intent_is_refused_not_dropped() {
        let mut v = razorpay();
        v["intents"] = json!([]);
        let e = refused(&v);
        assert!(e.contains("refund-once") && e.contains("intents"), "{e}");
        // Without the guard in the compiler, Guard itself would have left the rule out:
        let spec: Spec = serde_json::from_value(v).unwrap();
        assert!(build(&spec).is_err(), "the build step also refuses an unsupported rule");
    }

    #[test]
    fn an_intent_without_a_rule_is_refused() {
        let mut v = razorpay();
        v["rules"].as_array_mut().unwrap().remove(2);
        let e = refused(&v);
        assert!(e.contains("would never be used"), "{e}");
    }

    #[test]
    fn idempotency_settings_need_their_header() {
        let mut v = razorpay();
        v["intents"][0]["derive_key"] = json!(true);
        assert!(refused(&v).contains("need an idempotency_header"));
        v["intents"][0]["idempotency_header"] = json!("X-Refund-Idempotency");
        let c = compile_json(&v).unwrap();
        assert_eq!(c.bundle.intents[0].idempotency_header.as_deref(), Some("X-Refund-Idempotency"));
        assert_eq!(c.bundle.intents[0].derive_key, Some(true));
        assert!(!c.bundle.intents[0].retry_safe, "retry_safe stays false unless the spec says so");
    }

    #[test]
    fn a_receipt_lookup_is_passed_through() {
        let mut v = razorpay();
        v["intents"][0]["receipt"] = json!({
            "v": 1, "by_identity": "/v1/payments/{payment_id}/refunds", "identity_field": "receipt",
            "identity_arg": "receipt", "status_field": "status", "confirmed": ["processed"], "pending": ["pending"]
        });
        let c = compile_json(&v).unwrap();
        let r = c.bundle.intents[0].receipt.as_ref().unwrap();
        assert_eq!(r.by_identity, "/v1/payments/{payment_id}/refunds");
        assert_eq!(r.confirmed, vec!["processed".to_string()]);
        v["intents"][0]["receipt"]["v"] = json!(2);
        assert!(refused(&v).contains("receipt.v"));
    }

    #[test]
    fn fail_open_is_refused_and_the_others_are_kept() {
        let mut v = razorpay();
        v["fail_policy"] = json!([{"operation": "*", "cause": "upstream_outage", "action": "fail_open"}]);
        assert!(refused(&v).contains("fail_open is not accepted"));
        v["fail_policy"] = json!([
            {"operation": "*", "cause": "store_unavailable", "action": "fail_closed"},
            {"operation": "refund", "cause": "upstream_outage", "action": "hold"}
        ]);
        let c = compile_json(&v).unwrap();
        assert_eq!(c.bundle.fail_policy.len(), 2);
        assert_eq!(policy::fail_action(&c.bundle, "refund", FailCause::UpstreamOutage), FailAction::Hold);
        assert_eq!(policy::fail_action(&c.bundle, "create_link", FailCause::UpstreamOutage), FailAction::FailClosed);
        v["fail_policy"] = json!([{"operation": "nowhere", "cause": "upstream_outage", "action": "hold"}]);
        assert!(refused(&v).contains("has no route"));
        v["fail_policy"] = json!([{"operation": "*", "cause": "...", "action": "fail_closed"}]);
        assert!(refused(&v).contains("unknown variant"));
    }

    #[test]
    fn a_bundle_with_no_rule_is_refused_because_it_could_not_enforce() {
        let mut v = razorpay();
        v["rules"] = json!([]);
        v["intents"] = json!([]);
        let e = refused(&v);
        assert!(e.contains("cannot run in enforce"), "{e}");
    }

    #[test]
    fn routes_are_checked() {
        for (path, why) in [
            ("v1/x", "starts with /"),
            ("/v1/x?a=1", "query"),
            ("/v1/x/", "does not end with /"),
            ("/v1//x", "empty segment"),
            ("/v1/{id", "unclosed"),
            ("/v1/{i-d}", "not a parameter name"),
            ("/v1/{a}/{a}", "twice"),
            ("/v1/../x", ".."),
            ("/v1/x{id}", "must start the segment"),
        ] {
            let e = refused(&with("/routes/1/path", json!(path)));
            assert!(e.contains(why), "{path}: {e}");
        }
        assert!(refused(&with("/routes/1/method", json!("get"))).contains("capitals"));
        assert!(refused(&with("/routes/1/operation", json!("mcp"))).contains("operation"));
        assert!(refused(&with("/routes/1/operation", json!("Read Link"))).contains("operation"));
    }

    #[test]
    fn two_routes_that_match_a_request_equally_are_refused() {
        let mut v = razorpay();
        v["routes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"method": "GET", "path": "/v1/payment_links/{other}", "operation": "x"}));
        assert!(refused(&v).contains("equally well"));
        // A more specific route beside a template is fine: the literal one wins.
        let mut v = razorpay();
        v["routes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"method": "GET", "path": "/v1/payment_links/latest", "operation": "latest"}));
        compile_json(&v).unwrap();
        // The same path with another method is a different route.
        let mut v = razorpay();
        v["routes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"method": "DELETE", "path": "/v1/payment_links/{id}", "operation": "drop_link"}));
        compile_json(&v).unwrap();
        // The same method and path twice is not.
        let mut v = razorpay();
        v["routes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"method": "POST", "path": "/v1/payouts", "operation": "payout"}));
        assert!(refused(&v).contains("twice"));
    }

    #[test]
    fn ids_and_names_are_checked_and_ids_are_not_shared_between_a_rule_and_a_limit() {
        assert!(refused(&with("/tenant", json!("glow salon"))).contains("tenant"));
        assert!(refused(&with("/version", json!(0))).contains("version"));
        assert!(refused(&with("/limits/0/id", json!("deposit-amount"))).contains("used twice"));
        assert!(refused(&with("/approval_ttl_seconds", json!(5))).contains("approval_ttl_seconds"));
    }

    #[test]
    fn a_second_approval_or_once_rule_on_one_operation_is_refused() {
        let mut v = razorpay();
        let again = v["rules"][1].clone();
        let mut again = again;
        again["id"] = json!("refund-limit-2");
        v["rules"].as_array_mut().unwrap().push(again);
        assert!(refused(&v).contains("second call_bound_approval"));
    }

    #[test]
    fn an_allowlist_rule_pins_a_path_parameter() {
        let mut v = razorpay();
        v["routes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"method": "GET", "path": "/cal/{calendarId}/events", "operation": "list"}));
        v["rules"].as_array_mut().unwrap().push(
            json!({"id": "calendar-pin", "kind": "allowlist_typo", "operation": "list", "field": "calendarId", "allowed_suffixes": ["shop@example.com"]}),
        );
        assert!(refused(&v).contains("unknown variant"));
        v["rules"][4]["kind"] = json!("argument_allowlist");
        let c = compile_json(&v).unwrap();
        assert_eq!(c.bundle.rules.len(), 5);
        v["rules"][4]["allowed_suffixes"] = json!([]);
        assert!(refused(&v).contains("allowed_suffixes"));
    }

    fn with_calendar_pin(pin: J) -> J {
        let mut v = razorpay();
        v["routes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"method": "GET", "path": "/cal/{calendarId}/events", "operation": "list"}));
        v["rules"].as_array_mut().unwrap().push(pin);
        v
    }

    #[test]
    fn an_exact_allowlist_is_a_forbidden_call_that_does_not_apply_to_the_listed_values_only() {
        use geo_rules::calls::{CallDecision, decide_call};
        let v = with_calendar_pin(json!({"id": "calendar-pin", "kind": "argument_allowlist", "operation": "list",
            "field": "calendarId", "match": "exact", "allowed_values": ["shop@example.com", "spare@example.com"]}));
        let c = compile_json(&v).unwrap();
        let r = &c.bundle.rules.last().unwrap().rule;
        assert!(matches!(&r.meaning.body, RuleBody::ForbiddenCall { operation, .. } if operation == "list"));
        assert_eq!(r.meaning.unless.len(), 2);
        let tool = Id::new("razorpay").unwrap();
        let decide = |args: &[(&str, Value)]| {
            let args = args.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
            decide_call(&r.meaning.body, &r.meaning.unless, &tool, "list", &args, &[], &[])
        };
        let s = |t: &str| Value::Str(t.into());
        assert!(matches!(decide(&[("calendarId", s("shop@example.com"))]), CallDecision::NotApplicable(_)));
        assert!(matches!(decide(&[("calendarId", s("spare@example.com"))]), CallDecision::NotApplicable(_)));
        // What the suffix form let through: a longer value that ends the same way, another case, another type, nothing.
        for bad in [s("evilshop@example.com"), s("shop@example.com.evil"), s("SHOP@example.com"), s(""), Value::int(5)]
        {
            let d = decide(&[("calendarId", bad.clone())]);
            assert!(matches!(&d, CallDecision::Deny(m) if m.contains("calendarId")), "{bad:?}: {d:?}");
        }
        assert!(matches!(decide(&[]), CallDecision::Deny(m) if m.contains("no calendarId")));
        // The same field on another operation is not this rule's business.
        let other = decide_call(&r.meaning.body, &r.meaning.unless, &tool, "read_link", &BTreeMap::new(), &[], &[]);
        assert!(matches!(other, CallDecision::NotApplicable(_)));
        // And the bundle holds up to its own tripwires.
        assert_eq!(c.report["tripwires"]["failed"], json!([]));
    }

    #[test]
    fn the_exact_form_is_strict_about_what_it_is_given() {
        let pin = |extra: J| {
            let mut p =
                json!({"id": "calendar-pin", "kind": "argument_allowlist", "operation": "list", "field": "calendarId"});
            for (k, v) in extra.as_object().unwrap() {
                p[k] = v.clone();
            }
            with_calendar_pin(p)
        };
        assert!(refused(&pin(json!({"match": "exact"}))).contains("needs allowed_values"));
        assert!(refused(&pin(json!({"match": "exact", "allowed_values": []}))).contains("needs allowed_values"));
        assert!(refused(&pin(json!({"match": "exact", "allowed_values": [""]}))).contains("needs allowed_values"));
        assert!(
            refused(&pin(json!({"match": "exact", "allowed_values": ["a"], "allowed_suffixes": ["a"]})))
                .contains("allowed_suffixes belongs")
        );
        assert!(refused(&pin(json!({"match": "exact", "allowed_values": ["a", "a"]}))).contains("twice"));
        assert!(refused(&pin(json!({"match": "exact", "allowed_values": ["a"], "field": "a.b"}))).contains("dotted"));
        assert!(refused(&pin(json!({"match": "prefix", "allowed_values": ["a"]}))).contains("match must be"));
        assert!(
            refused(&pin(json!({"allowed_suffixes": ["a"], "allowed_values": ["a"]})))
                .contains("allowed_values belongs")
        );
        assert!(
            refused(&pin(json!({"match": "exact", "allowed_values": ["a"], "allowed_prefixes": ["a"]})))
                .contains("allowed_prefixes")
        );
        // "suffix" spelled out is the default.
        compile_json(&pin(json!({"match": "suffix", "allowed_suffixes": ["a"]}))).unwrap();
        // The two forms are different rules: their digests differ.
        let d = |p: J| policy::digest(&compile_json(&pin(p)).unwrap().bundle);
        assert_ne!(
            d(json!({"match": "exact", "allowed_values": ["shop@example.com"]})),
            d(json!({"allowed_suffixes": ["shop@example.com"]}))
        );
    }

    #[test]
    fn the_summary_says_what_the_tripwires_covered_and_what_they_cannot() {
        // The compiler runs the bundle's tripwires on its own output (a rule that would not refuse its boundary value
        // is refused here); the summary says how many ran and what cannot be tested without writing.
        let c = compile_json(&razorpay()).unwrap();
        let t = &c.report["tripwires"];
        // deposit-amount: max + 1, min - 1 and its max written as text (ADR-0060); refund-limit; no-payouts.
        assert_eq!((t["passed"].clone(), t["of"].clone(), t["failed"].clone()), (json!(5), json!(5), json!([])), "{t}");
        // refund-once (the intent ledger) and every limit (counted by reserving capacity).
        assert_eq!(t["not_self_testable"], json!(1 + razorpay()["limits"].as_array().unwrap().len()));
    }

    #[test]
    fn a_bound_declares_how_the_provider_writes_its_number() {
        // ADR-0060. The default reads a JSON number, and writing "number" changes nothing, not even the digest.
        let enc_as = |e: J| {
            let mut v = razorpay();
            v["rules"][0]["encoding"] = e;
            v
        };
        let plain = compile_json(&razorpay()).unwrap();
        let said = compile_json(&enc_as(json!("number"))).unwrap();
        assert_eq!(policy::digest(&plain.bundle), policy::digest(&said.bundle));
        let enc = |c: &Compiled| match &c.bundle.rules[0].rule.meaning.body {
            RuleBody::ArgumentBound { encoding, .. } => encoding.clone(),
            _ => panic!("not a bound"),
        };
        assert_eq!(enc(&plain), None);
        // "string" is a different rule: its digest differs, so a review covers whether text passes.
        let text = compile_json(&enc_as(json!("string"))).unwrap();
        assert_eq!(enc(&text).as_deref(), Some("string"));
        assert_ne!(policy::digest(&plain.bundle), policy::digest(&text.bundle));
        assert!(refused(&enc_as(json!("text"))).contains("encoding must be \"number\""));
        // A number in the path or in a GET's query string is always text: a bound that wants a JSON number there would
        // refuse every call, so the spec is refused and told what to declare.
        let mut v = razorpay();
        v["rules"][0] =
            json!({"id": "b", "kind": "argument_bound", "operation": "refund", "field": "payment_id", "max": "9"});
        let e = refused(&v);
        assert!(
            e.contains("rules[0] (b): payment_id is a path parameter") && e.contains("\"encoding\": \"string\""),
            "{e}"
        );
        v["rules"][0] =
            json!({"id": "b", "kind": "argument_bound", "operation": "read_link", "field": "count", "max": "9"});
        let e = refused(&v);
        assert!(e.contains("read_link is only reached by GET") && e.contains("\"encoding\": \"string\""), "{e}");
        v["rules"][0]["encoding"] = json!("string");
        compile_json(&v).unwrap();
    }

    #[test]
    fn the_approval_field_is_fixed_and_never_in_the_spec() {
        let c = compile_json(&razorpay()).unwrap();
        let field = c.bundle.rules.iter().find_map(|r| match &r.rule.meaning.body {
            RuleBody::CallBoundApproval { approval_field, .. } => Some(approval_field.clone()),
            _ => None,
        });
        assert_eq!(field.as_deref(), Some("approval"));
        let mut v = razorpay();
        v["rules"][1]["approval_field"] = json!("geo_approval");
        assert!(refused(&v).contains("approval_field"));
    }

    #[test]
    fn compile_file_writes_whole_files_and_nothing_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let (spec, out) = (dir.path().join("spec.json"), dir.path().join("bundle.json"));
        std::fs::write(&spec, razorpay().to_string()).unwrap();
        let r = compile_file(&spec, &out).unwrap();
        let written = std::fs::read(&out).unwrap();
        let decoded = PolicyBundle::decode(&written).unwrap();
        assert_eq!(policy::digest(&decoded).as_str(), r["digest"]);
        assert!(!dir.path().join("bundle.json.tmp").exists());
        // A refused spec leaves the earlier bundle alone.
        std::fs::write(&spec, with("/version", json!(0)).to_string()).unwrap();
        assert!(compile_file(&spec, &out).is_err());
        assert_eq!(std::fs::read(&out).unwrap(), written);
        assert!(compile_file(&dir.path().join("missing.json"), &out).is_err());
    }

    #[test]
    fn d81_string_encoding_on_call_bound_approval_and_spend_limits_and_nested_fields() {
        let base = razorpay();
        let d_base = policy::digest(&compile_json(&base).unwrap().bundle);

        // Explicit "number" keeps the exact same digest as absent.
        let mut with_num = base.clone();
        with_num["rules"][1]["encoding"] = json!("number");
        with_num["limits"][0]["encoding"] = json!("number");
        assert_eq!(policy::digest(&compile_json(&with_num).unwrap().bundle), d_base);

        // "encoding": "string" and nested dotted amount.value compile cleanly and pass tripwires.
        let mut nested = base.clone();
        nested["rules"][1]["amount_field"] = json!("amount.value");
        nested["rules"][1]["encoding"] = json!("string");
        nested["limits"][0]["amount_field"] = json!("amount.value");
        nested["limits"][0]["encoding"] = json!("string");
        let b = compile_json(&nested).expect("compiles cleanly").bundle;
        assert_ne!(policy::digest(&b), d_base);
        let cba = b.rules.iter().find(|r| r.rule.id.as_str() == "refund-limit").unwrap();
        assert!(crate::engine::rule_requires_string_encoding(&cba.rule));
        let spend = b.limits.iter().find(|l| l.id.as_str() == "refunds-per-day").unwrap();
        assert_eq!(
            crate::engine::parse_limit_amount_field(spend.amount_field.as_deref().unwrap()),
            ("amount.value", true)
        );
        // Tripwires pass on nested dotted string call_bound_approval!
        let rep = crate::selfcheck::run(&b, &Id::new("razorpay").unwrap(), true);
        assert!(rep.ok(), "tripwires failed: {:?}", rep.failed);

        // Invalid encoding on call_bound_approval or spend is refused; encoding on count limit is refused.
        let mut bad_cba = base.clone();
        bad_cba["rules"][1]["encoding"] = json!("float");
        assert!(refused(&bad_cba).contains("encoding must be"));

        let mut bad_spend = base.clone();
        bad_spend["limits"][0]["encoding"] = json!("decimal");
        assert!(refused(&bad_spend).contains("encoding must be"));

        let mut bad_count = base.clone();
        bad_count["limits"][1]["encoding"] = json!("string");
        assert!(refused(&bad_count).contains("count limit has no encoding"));
    }
}
