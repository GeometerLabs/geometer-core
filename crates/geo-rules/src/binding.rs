//! Rule versions and mode bindings (architecture §18.2, qualification Q48).
//!
//! A RuleVersion pins its meaning with a semantics digest. A RuleBinding says
//! how that exact meaning runs in one mode. Modes that cannot honour the
//! meaning are reported unsupported with a reason; they never degrade to a
//! weaker check. Only Explore over recorded trials is implemented here.

use geo_contracts::*;
use std::collections::BTreeMap;

/// Evidence each rule family needs to decide anything but unknown.
pub fn required_evidence(body: &RuleBody) -> Vec<EvidenceNeed> {
    use EvidenceNeed::*;
    let mut v = match body {
        RuleBody::NumericBound { .. }
        | RuleBody::RowInvariant { .. }
        | RuleBody::NotNull { .. }
        | RuleBody::ValueDomain { .. }
        | RuleBody::UniqueKey { .. }
        | RuleBody::Reference { .. } => vec![FinalState],
        RuleBody::Conservation { .. } => vec![BaselineState, FinalState],
        RuleBody::EnumTransitions { .. } => vec![BaselineState],
        RuleBody::AtMostOnce { .. } => vec![],
        RuleBody::BoundedCompletion { .. } => vec![SettledTrial],
        // Tool effects: attempts plus independent receipts; no transactions.
        RuleBody::AtMostOnceEffect { .. }
        | RuleBody::ArgumentAllowlist { .. }
        | RuleBody::ArgumentBound { .. }
        | RuleBody::CallBoundApproval { .. }
        | RuleBody::ExclusiveEffects { .. }
        | RuleBody::EffectRequiresReading { .. } => {
            return vec![StatementHistory, EffectReceipts];
        }
        // A forbidden call is read from the calls themselves: no receipts, no state.
        RuleBody::ForbiddenCall { .. } => {
            return vec![StatementHistory];
        }
    };
    v.extend([StatementHistory, TransactionOutcomes]);
    v
}

pub fn meaning_digest(m: &RuleMeaning) -> Digest {
    Digest::of(&m.encode())
}

/// Build an immutable rule version; its evidence needs are derived from the body.
pub fn version(
    id: Id,
    body: RuleBody,
    unless: Vec<Condition>,
    units: BTreeMap<String, String>,
    intent: IntentLevel,
    provenance: &str,
) -> RuleVersion {
    let evidence = required_evidence(&body);
    let meaning = RuleMeaning { body, unless, units, evidence };
    let digest = meaning_digest(&meaning);
    RuleVersion { id, meaning, digest, intent, provenance: provenance.into() }
}

/// A version whose digest does not match its meaning, or that declares less
/// evidence than its body needs, is refused.
pub fn verify(r: &RuleVersion) -> Result<(), String> {
    if meaning_digest(&r.meaning) != r.digest {
        return Err(format!("rule {} digest does not match its meaning", r.id));
    }
    let missing: Vec<_> = required_evidence(&r.meaning.body)
        .into_iter()
        .filter(|n| !r.meaning.evidence.contains(n))
        .map(|n| n.as_str())
        .collect();
    if !missing.is_empty() {
        return Err(format!("rule {} omits required evidence: {}", r.id, missing.join(", ")));
    }
    Ok(())
}

pub(crate) fn guard_gap(body: &RuleBody) -> &'static str {
    match body {
        RuleBody::NumericBound { .. }
        | RuleBody::RowInvariant { .. }
        | RuleBody::NotNull { .. }
        | RuleBody::ValueDomain { .. } => {
            "a pre-effect bound needs the projected post-state with every writer coordinated through a reservation or conditional update"
        }
        RuleBody::UniqueKey { .. } | RuleBody::Reference { .. } => {
            "a pre-effect key check needs every writer to reserve the key (or the store's own constraint) atomically with the write"
        }
        RuleBody::Conservation { .. } => "conservation needs every writer of all terms in one coordinated transaction",
        RuleBody::EnumTransitions { .. } => {
            "a pre-effect transition check needs a conditional update on the current state by every writer"
        }
        RuleBody::AtMostOnce { .. } | RuleBody::AtMostOnceEffect { .. } => {
            "needs an atomic reservation keyed by a ToolContract intent key, plus provider idempotency or reconciliation across commit/ack gaps"
        }
        RuleBody::ExclusiveEffects { .. } => {
            "needs one atomic claim of the entity shared by every writer of the listed operations (a conditional update the provider enforces)"
        }
        RuleBody::EffectRequiresReading { .. } => {
            "needs the provider to check the cited approval or lease when it dispatches (a fencing check), not only a reading afterwards"
        }
        RuleBody::BoundedCompletion { .. } => "a pre-call check cannot prove future completion; monitor only",
        RuleBody::ArgumentAllowlist { .. }
        | RuleBody::ArgumentBound { .. }
        | RuleBody::CallBoundApproval { .. }
        | RuleBody::ForbiddenCall { .. } => "",
    }
}

/// Bind a verified rule version to a mode with the adapters that supply its evidence.
pub fn bind(r: &RuleVersion, mode: RuleMode, adapters: Vec<Id>) -> RuleBinding {
    let support = match (verify(r), mode) {
        (Err(e), _) => BindingSupport::Unsupported { reason: e },
        (Ok(()), RuleMode::Explore) if adapters.is_empty() => BindingSupport::Unsupported {
            reason: format!(
                "no adapter supplies {}",
                r.meaning.evidence.iter().map(|n| n.as_str()).collect::<Vec<_>>().join(", ")
            ),
        },
        (Ok(()), RuleMode::Explore) => BindingSupport::Supported,
        // Per-call rules decide one call from its own arguments (and the
        // approval authority): the sandbox gateway applies them before dispatch.
        (Ok(()), RuleMode::Guard) if crate::calls::per_call(&r.meaning.body) && !adapters.is_empty() => {
            BindingSupport::Supported
        }
        (Ok(()), RuleMode::Guard) if crate::calls::per_call(&r.meaning.body) => BindingSupport::Unsupported {
            reason: "no gateway in front of the tool to decide calls before dispatch".into(),
        },
        (Ok(()), RuleMode::Guard) => BindingSupport::Unsupported {
            reason: format!("the Guard cannot decide this family from one call: {}", guard_gap(&r.meaning.body)),
        },
        (Ok(()), RuleMode::Prove) => BindingSupport::Unsupported {
            reason: "the evidence ledger records calls, Guard decisions and receipts, but nothing evaluates this rule against ledger entries yet; Explore trial records are not a Prove record".into(),
        },
    };
    let failure = match mode {
        RuleMode::Explore => FailurePolicy::Unknown,
        RuleMode::Guard => FailurePolicy::Deny,
        RuleMode::Prove => FailurePolicy::RecordOnly,
    };
    RuleBinding {
        rule: r.id.clone(),
        rule_digest: r.digest.clone(),
        mode,
        adapters,
        projection: match mode {
            RuleMode::Explore => "observer snapshots at baseline and final; gateway statement history".into(),
            _ => String::new(),
        },
        freshness_ms: None,
        coordination: match mode {
            RuleMode::Explore => "none (evaluated after the trial)".into(),
            RuleMode::Guard if crate::calls::per_call(&r.meaning.body) => {
                "sandbox prototype: the tool's HTTP gateway decides each call before dispatch; not production enforcement".into()
            }
            _ => String::new(),
        },
        failure,
        support,
    }
}

/// A binding applies only to the exact version it pins.
pub fn applies(b: &RuleBinding, r: &RuleVersion) -> Result<(), String> {
    if b.rule != r.id || b.rule_digest != r.digest {
        return Err(format!("binding pins {} {} but rule is {} {}", b.rule, b.rule_digest, r.id, r.digest));
    }
    match &b.support {
        BindingSupport::Supported => Ok(()),
        BindingSupport::Unsupported { reason } => Err(format!("{} unsupported: {reason}", b.mode.as_str())),
    }
}
