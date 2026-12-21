//! Guard policy bundles (architecture §18.2 and §19, Q57 and Q67).
//!
//! A bundle is an immutable, content-addressed policy: the reviewed
//! RuleVersions (each with the activation it was reviewed to and its guard
//! binding), the routes that name operations, scoped limits, intent contracts
//! and the declared fail policy. It is built from activations, so a candidate
//! or unreviewed rule can never enter one, and every consumer re-verifies it:
//! the bundle digest, each rule's meaning digest and each activation's pin.
//! The runtime decides with [`crate::calls::decide_call`], the same function
//! Explore applies to receipts afterwards.

use crate::{activation, binding, calls};
use geo_contracts::*;

/// What to put in a bundle. `rules` pairs each RuleVersion with its stored
/// activation; a rule without one is a candidate and is refused.
pub struct BundleSpec {
    pub tenant: Id,
    pub name: Id,
    pub version: u64,
    pub valid_until_ms: Option<u64>,
    pub eval_timeout_ms: u64,
    pub approval_ttl_seconds: u64,
    pub routes: Vec<GuardRoute>,
    pub rules: Vec<(RuleVersion, Option<Activation>)>,
    pub limits: Vec<GuardLimit>,
    pub intents: Vec<GuardIntent>,
    pub fail_policy: Vec<FailPolicyEntry>,
}

/// Content address of a bundle: sha256 of its canonical bytes.
pub fn digest(b: &PolicyBundle) -> Digest {
    Digest::of(&b.encode())
}

/// The guard binding of one rule, given the intent contracts of the bundle.
pub fn guard_binding(r: &RuleVersion, intents: &[GuardIntent]) -> RuleBinding {
    let adapters = vec![Id::new("geo-guard").expect("id")];
    let mut b = binding::bind(r, RuleMode::Guard, adapters);
    if let RuleBody::AtMostOnceEffect { tool, operation } = &r.meaning.body
        && binding::verify(r).is_ok()
    {
        let contract =
            intents.iter().find(|i| &i.tool == tool && &i.operation == operation && !i.key_fields.is_empty());
        match contract {
            Some(i) => {
                b.support = BindingSupport::Supported;
                let how = match (&i.idempotency_header, &i.receipt_lookup) {
                    (Some(h), Some(_)) => format!(
                        "an uncertain earlier attempt is reconciled by receipt lookup or repeated only with the provider's {h}"
                    ),
                    (Some(h), None) => {
                        format!("an uncertain earlier attempt is repeated only with the provider's {h}")
                    }
                    (None, Some(_)) => {
                        "an uncertain earlier attempt is reconciled by receipt lookup, never blindly repeated".into()
                    }
                    (None, None) => "an uncertain earlier attempt is held until a person resolves it (no idempotency or receipt lookup declared)".into(),
                };
                b.coordination = format!(
                    "Guard intent ledger: one durable reservation per {tool}.{operation} intent ({}); {how}",
                    i.key_fields.join("+")
                );
            }
            None => {
                b.support = BindingSupport::Unsupported {
                    reason: format!(
                        "no intent contract for {tool}.{operation}: deduplication is unsupported, never guessed from equal arguments"
                    ),
                };
            }
        }
    } else if calls::per_call(&r.meaning.body) {
        b.coordination = "Guard evaluates each call before dispatch with its exact-call approval store".into();
    }
    b.failure = FailurePolicy::Hold;
    b
}

/// Build a bundle. Refuses a rule that is not reviewed to `guard_shadow` or
/// later for this exact digest; reviewed rules the Guard cannot decide are
/// listed in `unsupported` with the reason, never approximated.
pub fn build(spec: BundleSpec) -> Result<PolicyBundle, String> {
    let mut rules = vec![];
    let mut unsupported = vec![];
    for (r, a) in spec.rules {
        binding::verify(&r)?;
        let Some(a) = a else {
            return Err(format!("rule {} has no review: a candidate cannot enter a policy bundle", r.id));
        };
        if !activation::may_run(&a, &r, RuleMode::Guard, false) {
            return Err(format!(
                "rule {} is {} for {}: only guard_shadow or production rules enter a policy bundle",
                r.id,
                a.state.as_str(),
                a.rule_digest
            ));
        }
        if activation::rejected(&a) {
            return Err(format!("rule {}'s latest review rejected it", r.id));
        }
        let b = guard_binding(&r, &spec.intents);
        match &b.support {
            BindingSupport::Supported => rules.push(BundleRule { rule: r, activation: a.state, binding: b }),
            BindingSupport::Unsupported { reason } => unsupported.push(format!("{}: {reason}", r.id)),
        }
    }
    for l in &spec.limits {
        if l.coordination != "guard_store" {
            unsupported.push(format!(
                "limit {}: the quantity also changes outside the Guard ({}); a reservation here cannot stop overspend",
                l.id, l.coordination
            ));
        }
    }
    let limits: Vec<GuardLimit> = spec.limits.into_iter().filter(|l| l.coordination == "guard_store").collect();
    for l in &limits {
        if l.kind == LimitKind::Spend && l.amount_field.is_none() {
            return Err(format!("limit {} is a spend limit without an amount field", l.id));
        }
        if !matches!(l.cap, Value::Int(_) | Value::Dec(_)) {
            return Err(format!("limit {} needs a numeric cap", l.id));
        }
    }
    let ceiling =
        rules.iter().map(|r| r.activation).min_by_key(|s| activation::rank(*s)).unwrap_or(ActivationState::GuardShadow);
    let b = PolicyBundle {
        tenant: spec.tenant,
        name: spec.name,
        version: spec.version,
        ceiling,
        valid_until_ms: spec.valid_until_ms,
        eval_timeout_ms: spec.eval_timeout_ms,
        approval_ttl_seconds: spec.approval_ttl_seconds,
        routes: spec.routes,
        rules,
        limits,
        intents: spec.intents,
        fail_policy: spec.fail_policy,
        unsupported,
        // Set by the caller that knows the ToolContracts (`with_contract_pins`).
        contract_pins: None,
        // M4: set by the caller (`with_owner`).
        owner: None,
        effective_from_ms: None,
    };
    verify(&b)?;
    Ok(b)
}

/// Pin the ToolContract each operation's rules were reviewed against (M3, MintMCP-style
/// tool-change policy for HTTP tools): `operation -> sha256 of the contract's canonical bytes`.
/// A runtime that sees a later bundle pin a different contract for an operation holds that
/// operation's calls until a person reviews the change. An empty map leaves the field absent, so a
/// bundle built without contracts keeps its earlier digest.
pub fn with_contract_pins(mut b: PolicyBundle, contracts: &[ToolContract]) -> PolicyBundle {
    let pins: std::collections::BTreeMap<String, Digest> = contracts
        .iter()
        .filter(|c| b.routes.iter().any(|r| r.operation == c.operation))
        .map(|c| (c.operation.clone(), Digest::of(&c.encode())))
        .collect();
    b.contract_pins = (!pins.is_empty()).then_some(pins);
    b
}

/// Name the policy version's owner and when it may take effect (M4). Both are part of the bundle's
/// identity; absent fields keep an earlier digest.
pub fn with_owner(mut b: PolicyBundle, owner: Option<Id>, effective_from_ms: Option<u64>) -> PolicyBundle {
    b.owner = owner;
    b.effective_from_ms = effective_from_ms;
    b
}

/// Re-verify a bundle a runtime is about to load (never trust a file).
pub fn verify(b: &PolicyBundle) -> Result<(), String> {
    for br in &b.rules {
        binding::verify(&br.rule)?;
        if activation::rank(br.activation) < activation::rank(ActivationState::GuardShadow) {
            return Err(format!(
                "rule {} is only {}: not eligible for a Guard bundle",
                br.rule.id,
                br.activation.as_str()
            ));
        }
        if br.binding.rule_digest != br.rule.digest || br.binding.mode != RuleMode::Guard {
            return Err(format!("binding of {} does not pin this rule's guard meaning", br.rule.id));
        }
        if activation::rank(br.activation) < activation::rank(b.ceiling) {
            return Err(format!("rule {} is below the bundle ceiling {}", br.rule.id, b.ceiling.as_str()));
        }
    }
    if b.eval_timeout_ms == 0 {
        return Err("eval_timeout_ms must be positive".into());
    }
    verify_fail_open(b)
}

/// Operations whose guarantee needs the store: a call that is sent at most once (an intent or an at-most-once
/// rule) or counted against a limit. Without the store the Guard cannot tell a repeat from a first call, or
/// know how much is left, so forwarding anyway breaks the guarantee the bundle was reviewed for.
fn store_bound_operations(b: &PolicyBundle) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = vec![];
    for i in &b.intents {
        v.push((i.tool.to_string(), i.operation.clone()));
    }
    for l in &b.limits {
        v.push((l.tool.to_string(), l.operation.clone()));
    }
    for br in &b.rules {
        if let RuleBody::AtMostOnceEffect { tool, operation } = &br.rule.meaning.body {
            v.push((tool.to_string(), operation.clone()));
        }
    }
    v.sort();
    v.dedup();
    v
}

/// `fail_open` for `store_unavailable` or `ledger_full` is refused on an operation bound to at-most-once or a
/// limit (and so is a `*` entry while the bundle has any such operation), with the reason.
fn verify_fail_open(b: &PolicyBundle) -> Result<(), String> {
    let bound = store_bound_operations(b);
    for e in &b.fail_policy {
        if e.action != FailAction::FailOpen || !matches!(e.cause, FailCause::StoreUnavailable | FailCause::LedgerFull) {
            continue;
        }
        let hit: Vec<String> = bound
            .iter()
            .filter(|(_, op)| e.operation == "*" || *op == e.operation)
            .map(|(tool, op)| format!("{tool}.{op}"))
            .collect();
        if !hit.is_empty() {
            let what =
                if e.cause == FailCause::StoreUnavailable { "the store is unavailable" } else { "the ledger is full" };
            return Err(format!(
                "the fail policy for \"{}\" lets calls through when {what}, but {} is sent at most once or counted against a limit, and Guard cannot keep that promise without its store: use fail_closed (or hold) for {}",
                e.operation,
                hit.join(", "),
                if e.cause == FailCause::StoreUnavailable { "store_unavailable" } else { "ledger_full" }
            ));
        }
    }
    Ok(())
}

/// Whether every rule was reviewed to `production`: only such a bundle may run
/// in enforce mode. An empty bundle records its ceiling as `guard_shadow`.
pub fn may_enforce(b: &PolicyBundle) -> bool {
    activation::rank(b.ceiling) >= activation::rank(ActivationState::Production)
}

/// The declared action for one operation and cause: an exact operation entry,
/// else the `*` entry, else fail-closed (a consequential effect never quietly
/// fails open).
pub fn fail_action(b: &PolicyBundle, operation: &str, cause: FailCause) -> FailAction {
    b.fail_policy
        .iter()
        .find(|e| e.cause == cause && e.operation == operation)
        .or_else(|| b.fail_policy.iter().find(|e| e.cause == cause && e.operation == "*"))
        .map_or(FailAction::FailClosed, |e| e.action)
}

/// What a bundle stops before dispatch and what still needs provider
/// coordination, in plain words (per rule, limit and unsupported binding).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Coverage {
    pub stops_before_dispatch: Vec<String>,
    pub needs_provider: Vec<String>,
    pub unsupported: Vec<String>,
}

pub fn coverage(b: &PolicyBundle) -> Coverage {
    let mut c = Coverage::default();
    for br in &b.rules {
        let r = &br.rule;
        match &r.meaning.body {
            RuleBody::ArgumentAllowlist { tool, operation, field, .. } => {
                c.stops_before_dispatch.push(format!(
                    "{}: a {tool}.{operation} call whose {field} is outside the allowed set is refused before it is sent",
                    r.id
                ));
            }
            RuleBody::ArgumentBound { tool, operation, field, .. } => {
                c.stops_before_dispatch.push(format!(
                    "{}: a {tool}.{operation} call whose {field} is outside its allowed range is refused before it is sent",
                    r.id
                ));
            }
            RuleBody::CallBoundApproval { tool, operation, amount_field, .. } => {
                c.stops_before_dispatch.push(format!(
                    "{}: a {tool}.{operation} call with a large {amount_field} waits for a person to approve that exact call; the approval is checked again when it is used and works once",
                    r.id
                ));
                c.needs_provider.push(format!(
                    "{}: an approval that expires after the Guard's last check but before the provider commits is only caught if the provider checks the approval when it dispatches",
                    r.id
                ));
            }
            RuleBody::AtMostOnceEffect { tool, operation } => {
                c.stops_before_dispatch.push(format!(
                    "{}: a second {tool}.{operation} for an intent the Guard already sent is refused or held before it is sent",
                    r.id
                ));
                c.needs_provider.push(format!(
                    "{}: when a reply is lost the first attempt's outcome is unknown; only the provider's receipt lookup or idempotency key can show whether it happened (the Guard never repeats it blindly)",
                    r.id
                ));
            }
            RuleBody::ForbiddenCall { tool, operation } if !r.meaning.unless.is_empty() => {
                let mut columns: Vec<&str> = r.meaning.unless.iter().map(|c| c.column.as_str()).collect();
                columns.dedup();
                c.stops_before_dispatch.push(format!(
                    "{}: a {tool}.{operation} call is refused before it is sent unless {} is exactly one of {} listed value(s)",
                    r.id,
                    columns.join(" and "),
                    r.meaning.unless.len()
                ));
            }
            RuleBody::ForbiddenCall { tool, operation } => {
                c.stops_before_dispatch.push(format!(
                    "{}: a {tool}.{operation} call is refused before it is sent, whatever its arguments",
                    r.id
                ));
            }
            other => {
                // A family with no gap to name adds nothing here (a per-call rule says what it stops above).
                let gap = binding::guard_gap(other);
                if !gap.is_empty() {
                    c.needs_provider.push(format!("{}: {gap}", r.id));
                }
            }
        }
    }
    for l in &b.limits {
        c.stops_before_dispatch.push(format!(
            "{}: {} of {}.{} per {} above the cap is refused before it is sent (atomic reservation in the Guard's store)",
            l.id,
            if l.kind == LimitKind::Spend { "spending" } else { "calls" },
            l.tool,
            l.operation,
            if l.scope.is_empty() { "tenant".to_string() } else { l.scope.join("+") }
        ));
        c.needs_provider.push(format!("{}: only writers that go through this Guard are counted", l.id));
    }
    c.unsupported = b.unsupported.clone();
    c
}
