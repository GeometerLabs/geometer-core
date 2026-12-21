//! Who may decide what (M4, ADR-0040): approver roles, their coverage of a held call, the
//! escalation chain of a request, and the checks of an exception. Pure functions over the
//! directory; the store keeps the directory and the engine and admin port call these.
//!
//! - Coverage is necessary, always: a role covers a call only for its listed tenants, tools,
//!   operations and rules (`*` is any, an empty list is none) and up to its ceiling, compared in
//!   the rule's own units (exact decimal, never a float).
//! - A request is assigned to the covering role with the lowest ceiling; only that role's holders
//!   may act at first. Each escalation (time-based) adds the next role of the chain; escalation
//!   never widens what a role covers.
//! - An admin credential alone never approves.

use crate::util;
use geo_contracts::*;
use std::collections::BTreeMap;

/// What a decision is about: one held call (or one exception).
#[derive(Debug, Clone)]
pub struct Subject<'a> {
    pub tenant: &'a str,
    pub tool: &'a str,
    pub operation: &'a str,
    /// The rule that held the call; `None` for a hold no rule caused (a fail policy).
    pub rule: Option<&'a str>,
    pub amount: Option<&'a Value>,
}

fn listed(list: &[String], v: &str) -> bool {
    list.iter().any(|x| x == "*" || x == v)
}

/// Whether `a <= cap`, both exact decimals in the same unit.
pub fn amount_le(a: &Value, cap: &Value) -> Option<bool> {
    Some(util::micros(a)? <= util::micros(cap)?)
}

/// Text of an amount with its unit, for people.
pub fn amount_words(v: &Value, unit: Option<&str>) -> String {
    let t = util::scalar_text(v).unwrap_or_else(|| "?".into());
    match unit {
        Some(u) => format!("{t} {}", u.replace('_', " ")),
        None => t,
    }
}

/// `Ok` when the role covers the subject; otherwise why not, in words.
pub fn covers(role: &ApproverRole, s: &Subject<'_>) -> Result<(), String> {
    if !listed(&role.tenants, s.tenant) {
        return Err(format!("role {} does not cover tenant {}", role.id, s.tenant));
    }
    if !listed(&role.tools, s.tool) {
        return Err(format!("role {} does not cover the tool {}", role.id, s.tool));
    }
    if !listed(&role.operations, s.operation) {
        return Err(format!("role {} does not cover {}", role.id, s.operation));
    }
    match s.rule {
        Some(r) if !listed(&role.rules, r) => return Err(format!("role {} does not cover the rule {r}", role.id)),
        None if !role.rules.iter().any(|x| x == "*") => {
            return Err(format!("role {} covers named rules only, and no rule held this call", role.id));
        }
        _ => {}
    }
    if let Some(cap) = &role.max_amount {
        let unit = role.amount_unit.as_deref();
        match s.amount {
            None => {
                return Err(format!(
                    "role {} may approve up to {}, and this call has no amount to compare",
                    role.id,
                    amount_words(cap, unit)
                ));
            }
            Some(a) => match amount_le(a, cap) {
                Some(true) => {}
                Some(false) => {
                    return Err(format!(
                        "{} is above role {}'s limit of {}",
                        amount_words(a, unit),
                        role.id,
                        amount_words(cap, unit)
                    ));
                }
                None => {
                    return Err(format!(
                        "the amount {} cannot be compared with role {}'s limit",
                        amount_words(a, unit),
                        role.id
                    ));
                }
            },
        }
    }
    Ok(())
}

fn ceiling_rank(r: &ApproverRole) -> (u8, i128, String) {
    match r.max_amount.as_ref().and_then(util::micros) {
        Some(m) => (0, m, r.id.to_string()),
        None => (1, 0, r.id.to_string()),
    }
}

/// The role a new request is assigned to: the covering role with the lowest ceiling (ties by id).
pub fn assign<'a>(roles: &'a [ApproverRole], s: &Subject<'_>) -> Option<&'a ApproverRole> {
    roles.iter().filter(|r| covers(r, s).is_ok()).min_by_key(|r| ceiling_rank(r))
}

/// The escalation chain from a role: it, then each `escalates_to` in turn (no cycles, at most 8).
pub fn chain(roles: &[ApproverRole], start: &Id) -> Vec<Id> {
    let by: BTreeMap<&str, &ApproverRole> = roles.iter().map(|r| (r.id.as_str(), r)).collect();
    let mut out: Vec<Id> = vec![];
    let mut cur = Some(start.clone());
    while let Some(c) = cur {
        if out.contains(&c) || out.len() >= 8 {
            break;
        }
        out.push(c.clone());
        cur = by.get(c.as_str()).and_then(|r| r.escalates_to.clone());
    }
    out
}

/// The roles whose holders may act now: the chain up to and including the current tip. An empty
/// chain (a request made before roles existed) lets any covering role act.
pub fn eligible(chain: &[Id], tip: Option<&Id>) -> Option<Vec<Id>> {
    if chain.is_empty() {
        return None;
    }
    let n = tip.and_then(|t| chain.iter().position(|c| c == t)).unwrap_or(0);
    Some(chain[..=n].to_vec())
}

/// Whether this approver may decide this request now, and as which role.
pub fn may_decide(
    approver: &Approver,
    roles: &[ApproverRole],
    s: &Subject<'_>,
    chain: &[Id],
    tip: Option<&Id>,
) -> Result<Id, String> {
    if approver.disabled_ms.is_some() {
        return Err(format!("{} is no longer an approver", approver.id));
    }
    let by: BTreeMap<&str, &ApproverRole> = roles.iter().map(|r| (r.id.as_str(), r)).collect();
    let allowed = eligible(chain, tip);
    let mut why = vec![];
    let mut later = None;
    for rid in &approver.roles {
        let Some(role) = by.get(rid.as_str()) else { continue };
        match covers(role, s) {
            Ok(()) => match &allowed {
                None => return Ok(rid.clone()),
                Some(a) if a.contains(rid) => return Ok(rid.clone()),
                Some(_) if chain.contains(rid) => later = Some(rid.clone()),
                Some(_) => {
                    why.push(format!("this request goes to {} first", chain.first().map(|c| c.as_str()).unwrap_or("?")))
                }
            },
            Err(e) => why.push(e),
        }
    }
    if let Some(r) = later {
        return Err(format!(
            "this request is waiting for role {}; your role {r} may act once it escalates to it",
            tip.or(chain.first()).map(|t| t.as_str()).unwrap_or("?")
        ));
    }
    if approver.roles.is_empty() {
        return Err(format!("{} holds no role", approver.id));
    }
    Err(if why.is_empty() { format!("{}'s roles do not cover this call", approver.id) } else { why.join("; ") })
}

/// The checks of a new exception (beyond the approver's coverage of its rule): a non-empty match,
/// a bounded duration and, when the granting role has a ceiling, an exception ceiling within it.
pub fn check_exception(
    ex: &PolicyException,
    granting: &ApproverRole,
    max_seconds: u64,
    now: u64,
) -> Result<(), String> {
    if ex.matches.is_empty() {
        return Err("an exception must name the calls it applies to (at least one argument value): a blanket waiver is not allowed".into());
    }
    if ex.until_ms <= ex.from_ms || ex.until_ms <= now {
        return Err("an exception must end in the future".into());
    }
    if ex.until_ms - ex.from_ms.max(now) > max_seconds * 1000 {
        return Err(format!("an exception may last at most {} hours", max_seconds / 3600));
    }
    if let Some(cap) = &granting.max_amount {
        match &ex.max_amount {
            None => {
                return Err(format!(
                    "role {} has a limit of {}: the exception needs a limit at or below it",
                    granting.id,
                    amount_words(cap, granting.amount_unit.as_deref())
                ));
            }
            Some(m) if amount_le(m, cap) != Some(true) => {
                return Err(format!("the exception's limit is above role {}'s limit", granting.id));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether an active exception applies to a call.
pub fn exception_applies(
    ex: &PolicyException,
    rule: &Id,
    digest: &Digest,
    agent: &Id,
    args: &BTreeMap<String, Value>,
    amount: Option<&Value>,
    now: u64,
) -> bool {
    ex.revoked_ms.is_none()
        && &ex.rule == rule
        && &ex.rule_digest == digest
        && ex.from_ms <= now
        && now < ex.until_ms
        && ex.agent.as_ref().is_none_or(|a| a == agent)
        && !ex.matches.is_empty()
        && ex.matches.iter().all(|(k, v)| {
            args.get(k).is_some_and(|got| {
                got == v || (util::scalar_text(got).is_some() && util::scalar_text(got) == util::scalar_text(v))
            })
        })
        && match &ex.max_amount {
            None => true,
            Some(cap) => amount.and_then(|a| amount_le(a, cap)) == Some(true),
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(id: &str, cap: Option<&str>, up: Option<&str>) -> ApproverRole {
        ApproverRole {
            id: Id::new(id).unwrap(),
            tools: vec!["payments".into()],
            operations: vec!["refund".into()],
            rules: vec!["large".into()],
            tenants: vec!["acme".into()],
            max_amount: cap.map(|c| Value::Int(c.into())),
            amount_unit: Some("usd_cents".into()),
            escalate_after_seconds: Some(600),
            escalates_to: up.map(|u| Id::new(u).unwrap()),
            approvals_needed: None,
        }
    }

    fn subject(amount: &Value) -> Subject<'_> {
        Subject { tenant: "acme", tool: "payments", operation: "refund", rule: Some("large"), amount: Some(amount) }
    }

    #[test]
    fn coverage_is_exact_and_ceilings_compare_in_the_rules_units() {
        let r = role("desk", Some("50000"), None);
        assert!(covers(&r, &subject(&Value::Str("8000".into()))).is_ok());
        let e = covers(&r, &subject(&Value::Str("50001".into()))).unwrap_err();
        assert!(e.contains("above role desk's limit of 50000 usd cents"), "{e}");
        let one = Value::Str("1".into());
        let mut other = subject(&one);
        other.tenant = "globex";
        assert!(covers(&r, &other).is_err());
        let mut no_rule = subject(&one);
        no_rule.rule = None;
        assert!(covers(&r, &no_rule).is_err(), "named rules only");
        let empty = ApproverRole { tools: vec![], ..r.clone() };
        assert!(covers(&empty, &subject(&Value::Str("1".into()))).is_err(), "an empty list covers nothing");
    }

    #[test]
    fn a_request_goes_to_the_lowest_ceiling_and_escalation_adds_the_next_role() {
        let roles = vec![role("desk", Some("50000"), Some("lead")), role("lead", None, None)];
        let a = Value::Str("8000".into());
        assert_eq!(assign(&roles, &subject(&a)).unwrap().id.as_str(), "desk");
        let ch = chain(&roles, &Id::new("desk").unwrap());
        assert_eq!(ch.iter().map(|c| c.as_str()).collect::<Vec<_>>(), vec!["desk", "lead"]);
        let lead = Approver {
            id: Id::new("lin").unwrap(),
            roles: vec![Id::new("lead").unwrap()],
            created_ms: 0,
            created_by: Id::new("o").unwrap(),
            disabled_ms: None,
            note: String::new(),
        };
        let e = may_decide(&lead, &roles, &subject(&a), &ch, Some(&ch[0])).unwrap_err();
        assert!(e.contains("may act once it escalates"), "{e}");
        assert_eq!(may_decide(&lead, &roles, &subject(&a), &ch, Some(&ch[1])).unwrap().as_str(), "lead");
    }
}
