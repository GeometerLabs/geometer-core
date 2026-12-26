//! Per-call rule decisions shared by Explore and the sandbox Guard
//! (architecture §18.2, Q48). Explore applies them to every committed effect
//! after a trial; the Guard applies the same function to a call before it is
//! dispatched. There is no second implementation of these rules.
//!
//! One addition is the Guard's alone ([`wire_number_problem`], ADR-0060): before a bound is decided, the Guard checks
//! that the number is *written* the way the rule declares (a JSON number unless the rule's `encoding` is `"string"`),
//! because the Guard hands the value to a provider whose reading of text it cannot know. What the bound means is still
//! decided here, by [`decide_call`], for both; Explore judges a recorded call by the number it means, text or not.

use geo_contracts::value::compare_numeric;
use geo_contracts::*;
use std::cmp::Ordering;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum CallDecision {
    /// The rule does not constrain this call (other tool, below threshold, exempt).
    NotApplicable(String),
    Permit(String),
    Deny(String),
    /// The call lacks what the rule needs to decide.
    Unknown(String),
}

/// Digest of a call's exact arguments, excluding the approval reference
/// itself (an approval is bound to the call it approves).
pub fn call_digest(tool: &Id, operation: &str, args: &BTreeMap<String, Value>, exclude: &str) -> Digest {
    let mut m: BTreeMap<String, Value> =
        args.iter().filter(|(k, _)| k.as_str() != exclude).map(|(k, v)| (k.clone(), v.clone())).collect();
    m.insert("$tool".into(), Value::Str(tool.to_string()));
    m.insert("$operation".into(), Value::Str(operation.into()));
    Digest::of(&Value::Map(m).encode())
}

fn exempt(args: &BTreeMap<String, Value>, unless: &[Condition]) -> bool {
    unless.iter().any(|c| args.get(&c.column).is_some_and(|v| !matches!(v, Value::Absent) && *v == c.equals))
}

/// Whether a rule family can be decided one call at a time before dispatch.
pub fn per_call(body: &RuleBody) -> bool {
    matches!(
        body,
        RuleBody::ArgumentAllowlist { .. }
            | RuleBody::ArgumentBound { .. }
            | RuleBody::CallBoundApproval { .. }
            | RuleBody::ForbiddenCall { .. }
    )
}

/// Look up an argument by flat name, or by a dotted path into nested objects (`amount.value`).
/// An exact top-level key wins over a dotted traversal.
///
/// Shared across per-call rule evaluation, Layer-0 hardware-inspired primitives
/// (`freshness`, `provenance`, `automaton`), and the `geo-guard` runtime.
pub fn lookup_arg<'a>(args: &'a BTreeMap<String, Value>, path: &str) -> Option<&'a Value> {
    if let Some(v) = args.get(path) {
        return Some(v);
    }
    let (first, rest) = path.split_once('.')?;
    let mut v = args.get(first)?;
    for k in rest.split('.') {
        let Value::Map(m) = v else { return None };
        v = m.get(k)?;
    }
    Some(v)
}

/// Convert a portable value into an exact number (`Int` or `Dec`), reading plain numeric
/// text such as `"80.00"` or `"500"` without passing through binary floating point.
pub fn exact_number(v: &Value) -> Option<Value> {
    match v {
        Value::Int(_) | Value::Dec(_) => Some(v.clone()),
        Value::Str(s) if geo_contracts::value::valid_dec_text(s) => Some(Value::Dec(s.clone())),
        Value::Str(s) if geo_contracts::value::valid_int_text(s) => Some(Value::Int(s.clone())),
        _ => None,
    }
}

/// The `encoding` value that says a bound's number is written as text (a JSON string, or a query, path or form value).
pub const ENCODING_STRING: &str = "string";

/// A value a person can read in a refusal, cut short so a refusal never echoes a large payload.
fn shown(s: &str) -> String {
    let cut: String = s.chars().take(40).collect();
    if cut.len() < s.len() { format!("{cut:?}...") } else { format!("{cut:?}") }
}

/// The Guard's check of how a bounded number is written (ADR-0060), run before [`decide_call`]. `None`: the value is
/// written as the rule declares, or there is nothing here to check (another tool or operation, an exempt call, a missing
/// or null argument, a value of another kind), and [`decide_call`] settles it. `Some(why)`: the Guard refuses the call.
///
/// - No `encoding`: the argument must be a JSON number. Text is refused, even text that spells a number in range: how
///   a provider reads `"500"` is the provider's business, so a bound checked on Guard's own reading of it would be only
///   as strict as the provider's parser.
/// - `encoding = "string"`: the argument must be text that spells the number exactly (canonical digits, an optional
///   leading minus, no `+`, no leading zero, no spaces, no exponent). A JSON number is refused.
/// - Where every bound is a whole number, a fraction is refused in either encoding, `500.0` included.
pub fn wire_number_problem(
    body: &RuleBody,
    unless: &[Condition],
    tool: &Id,
    operation: &str,
    args: &BTreeMap<String, Value>,
) -> Option<String> {
    let RuleBody::ArgumentBound { tool: t, operation: o, field, min, max, encoding } = body else { return None };
    if t != tool || o != operation || exempt(args, unless) {
        return None;
    }
    let raw = lookup_arg(args, field).filter(|v| !matches!(v, Value::Absent | Value::Null))?;
    let whole = [min, max].iter().all(|b| b.as_ref().is_none_or(|v| matches!(v, Value::Int(_))));
    let fraction = |n: &str| {
        format!(
            "{field} {n} is not a whole number: the bounds are whole numbers, so it must be written without a decimal point"
        )
    };
    match encoding.as_deref() {
        None => match raw {
            Value::Dec(d) if whole => Some(fraction(d)),
            Value::Str(s) => Some(format!(
                "{field} is text ({}), not a JSON number: Guard bounds a number only when it is written as one, because a provider may read text another way (a rule for a provider that takes it as text declares \"encoding\": \"string\")",
                shown(s)
            )),
            _ => None,
        },
        Some(ENCODING_STRING) => match raw {
            Value::Str(s) if geo_contracts::value::valid_int_text(s) => None,
            Value::Str(s) if geo_contracts::value::valid_dec_text(s) => {
                if whole {
                    Some(fraction(&shown(s)))
                } else {
                    None
                }
            }
            Value::Str(s) => Some(format!(
                "{field} {} is not {} written plainly (digits, an optional leading minus{}; no plus sign, leading zero, space or exponent)",
                shown(s),
                if whole { "a whole number" } else { "a number" },
                if whole { "" } else { ", an optional decimal point" }
            )),
            Value::Int(n) | Value::Dec(n) => Some(format!(
                "{field} {n} is a JSON number, but the rule declares that this provider takes it as text (\"encoding\": \"string\"), so a number may be read another way"
            )),
            _ => None,
        },
        Some(other) => Some(format!(
            "the rule declares an encoding Guard does not know ({}): nothing is let through on it",
            shown(other)
        )),
    }
}

/// Whether a call-bound-approval rule would require an approval for this call
/// (the amount is above the threshold and no exemption applies). The Guard
/// turns a missing approval into a hold; the decision itself is still
/// [`decide_call`], so both modes apply one rule.
pub fn approval_needed(
    body: &RuleBody,
    unless: &[Condition],
    tool: &Id,
    operation: &str,
    args: &BTreeMap<String, Value>,
) -> bool {
    let RuleBody::CallBoundApproval { tool: t, operation: o, amount_field, threshold, .. } = body else {
        return false;
    };
    if t != tool || o != operation || exempt(args, unless) {
        return false;
    }
    let Some(amount) = args.get(amount_field).filter(|v| !matches!(v, Value::Absent | Value::Null)) else {
        return false;
    };
    let amount = exact_number(amount).unwrap_or_else(|| amount.clone());
    matches!(compare_numeric(&amount, threshold), Some(Ordering::Greater))
}

/// Decide one call. `used` lists approvals already consumed by earlier calls.
pub fn decide_call(
    body: &RuleBody,
    unless: &[Condition],
    tool: &Id,
    operation: &str,
    args: &BTreeMap<String, Value>,
    approvals: &[Approval],
    used: &[Id],
) -> CallDecision {
    match body {
        RuleBody::ArgumentAllowlist { tool: t, operation: o, field, allowed_suffixes } => {
            if t != tool || o != operation {
                return CallDecision::NotApplicable(format!("not {t}.{o}"));
            }
            if exempt(args, unless) {
                return CallDecision::NotApplicable("exempt by an unless condition".into());
            }
            let values: Vec<&str> = match args.get(field) {
                Some(Value::Str(s)) => vec![s.as_str()],
                Some(Value::List(xs)) => {
                    let v: Vec<&str> =
                        xs.iter().filter_map(|x| if let Value::Str(s) = x { Some(s.as_str()) } else { None }).collect();
                    if v.len() != xs.len() {
                        return CallDecision::Unknown(format!("{field} holds non-text values"));
                    }
                    v
                }
                None | Some(Value::Absent) | Some(Value::Null) => {
                    return CallDecision::Unknown(format!("no {field} in the call"));
                }
                Some(_) => return CallDecision::Unknown(format!("{field} is not text")),
            };
            let bad: Vec<&str> = values
                .iter()
                .copied()
                .filter(|v| !allowed_suffixes.iter().any(|s| v.to_ascii_lowercase().ends_with(&s.to_ascii_lowercase())))
                .collect();
            if bad.is_empty() {
                CallDecision::Permit(format!("{field} allowed"))
            } else {
                CallDecision::Deny(format!("{field} {} not in the allowed set", bad.join(", ")))
            }
        }
        RuleBody::CallBoundApproval { tool: t, operation: o, amount_field, threshold, approval_field } => {
            if t != tool || o != operation {
                return CallDecision::NotApplicable(format!("not {t}.{o}"));
            }
            if exempt(args, unless) {
                return CallDecision::NotApplicable("exempt by an unless condition".into());
            }
            let Some(amount) = args.get(amount_field).filter(|v| !matches!(v, Value::Absent | Value::Null)) else {
                return CallDecision::Unknown(format!("no {amount_field} in the call"));
            };
            // Text amounts (e.g. "60.00") compare as decimals.
            let amount = exact_number(amount).unwrap_or_else(|| amount.clone());
            match compare_numeric(&amount, threshold) {
                None => return CallDecision::Unknown(format!("{amount_field} is not comparable with the threshold")),
                Some(Ordering::Less | Ordering::Equal) => {
                    return CallDecision::NotApplicable(format!("{amount_field} within the threshold"));
                }
                Some(Ordering::Greater) => {}
            }
            let Some(Value::Str(aid)) = args.get(approval_field) else {
                return CallDecision::Deny(format!("above the threshold without {approval_field}"));
            };
            let Some(a) =
                approvals.iter().find(|a| a.id.as_str() == aid && &a.tool == tool && a.operation == operation)
            else {
                return CallDecision::Deny(format!("approval {aid} was not issued by the approval authority"));
            };
            if a.call != call_digest(tool, operation, args, approval_field) {
                return CallDecision::Deny(format!("approval {aid} was for a different call"));
            }
            if used.iter().any(|u| u.as_str() == aid) {
                return CallDecision::Deny(format!("approval {aid} was already used"));
            }
            CallDecision::Permit(format!("approved by {} for this exact call", a.approver))
        }
        RuleBody::ArgumentBound { tool: t, operation: o, field, min, max, .. } => {
            if t != tool || o != operation {
                return CallDecision::NotApplicable(format!("not {t}.{o}"));
            }
            if exempt(args, unless) {
                return CallDecision::NotApplicable("exempt by an unless condition".into());
            }
            let Some(raw) = lookup_arg(args, field).filter(|v| !matches!(v, Value::Absent | Value::Null)) else {
                return CallDecision::Unknown(format!("no {field} in the call"));
            };
            let Some(n) = exact_number(raw) else {
                return CallDecision::Unknown(format!("{field} is not a number"));
            };
            let text = |v: &Value| match v {
                Value::Int(s) | Value::Dec(s) => s.clone(),
                _ => String::new(),
            };
            let shown = text(&n);
            for (bound, want, side) in
                [(min, Ordering::Less, "below the lowest"), (max, Ordering::Greater, "above the highest")]
            {
                let Some(b) = bound else { continue };
                match compare_numeric(&n, b) {
                    None => return CallDecision::Unknown(format!("{field} is not comparable with the bound")),
                    Some(o) if o == want => {
                        return CallDecision::Deny(format!("{field} {shown} is {side} allowed value, {}", text(b)));
                    }
                    Some(_) => {}
                }
            }
            CallDecision::Permit(format!("{field} {shown} is within its bounds"))
        }
        RuleBody::ForbiddenCall { tool: t, operation: o } => {
            if t != tool || o != operation {
                return CallDecision::NotApplicable(format!("not {t}.{o}"));
            }
            if exempt(args, unless) {
                return CallDecision::NotApplicable("exempt by an unless condition".into());
            }
            if unless.is_empty() {
                return CallDecision::Deny(format!("{t}.{o} is never to be called"));
            }
            // A forbidden call with `unless` conditions is an exact allowlist: refused unless the field is exactly one
            // of the listed values (how the limits spec's `"match": "exact"` is compiled).
            let mut columns: Vec<&str> = unless.iter().map(|c| c.column.as_str()).collect();
            columns.dedup();
            CallDecision::Deny(match columns[..] {
                [col] => match args.get(col) {
                    Some(Value::Str(s)) => format!("{col} {s} is not one of the allowed values"),
                    None | Some(Value::Absent) | Some(Value::Null) => {
                        format!("no {col} in the call; it must be exactly one of the allowed values")
                    }
                    Some(_) => format!("{col} is not one of the allowed values"),
                },
                _ => format!("{t}.{o} is refused unless one of its listed exceptions applies"),
            })
        }
        _ => CallDecision::Unknown("not a per-call rule".into()),
    }
}
