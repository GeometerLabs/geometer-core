//! Advisory action suggestions (D1, the Decide experiment; plan section 13; Explanation section 46;
//! ADR-0045).
//!
//! One recommendation only: when the outcome of a refund the Guard sent is unknown (the provider's
//! reply was lost, or the Guard crashed between sending and recording), reconcile before considering a
//! retry. Alternatives are waiting for the provider's receipt, checking the provider's records by hand
//! and escalating to a person. The advice is shown where the Guard's uncertain calls are investigated,
//! in plain words, as something the person can ignore.
//!
//! What a suggestion is not, by construction:
//! - **Not authority.** An `ActionSuggestion` has no permit, approval or dispatch field. Whatever action
//!   is chosen, suggested or not, is evaluated by [`evaluate_choice`], which takes no suggestion: the
//!   same per-call rule function the Guard uses, on current state, authority and exact arguments.
//!   Accepting advice cannot mint authority, deploy a policy, refresh a baseline or confer execution
//!   rights; nothing in this module dispatches anything.
//! - **Not current forever.** Its `basis` is the digest of the policy version, the intent's state, the
//!   call (and so its amount) and the approvals of that call. Any change, or its expiry, makes it
//!   `stale` ([`refresh`]); stale or unknown evidence never grants permission (nothing does here).
//! - **Not upgraded by a model.** Optional model wording ([`with_model_text`]) is kept apart and never
//!   changes the evaluated or unsupported constraints.
//! - **Not in the control path.** It is computed on request from the Guard's own records, apart from
//!   the Guard view and the Guard runtime; when it cannot be made it is `unavailable` and nothing else
//!   changes.

use geo_contracts::*;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;

/// How long advice stays current at most.
pub const TTL_MS: u64 = 15 * 60 * 1000;
/// Where the latest suggestion per subject is kept (to say when it went out of date).
pub const NS_SUGGESTIONS: &str = "action-suggestions";

/// Everything a suggestion is computed from. All of it goes into the basis digest.
#[derive(Debug, Clone)]
pub struct Basis {
    pub intent: IntentRecord,
    /// The Guard's intent contract for the operation (key fields, idempotency, receipt lookup).
    pub contract: Option<GuardIntent>,
    /// The active policy bundle's digest and version.
    pub policy: (Digest, u64),
    /// The rules of that policy.
    pub rules: Vec<RuleVersion>,
    /// Approvals of this exact call as (id, state); `None` when they could not be read.
    pub approvals: Option<Vec<(String, String)>>,
}

impl Basis {
    pub fn digest(&self) -> Digest {
        let mut parts = vec![
            String::from_utf8_lossy(&self.intent.encode()).into_owned(),
            self.contract.as_ref().map(|c| String::from_utf8_lossy(&c.encode()).into_owned()).unwrap_or_default(),
            format!("{} {}", self.policy.0, self.policy.1),
        ];
        match &self.approvals {
            None => parts.push("approvals not observed".into()),
            Some(a) => {
                let mut a = a.clone();
                a.sort();
                parts.extend(a.into_iter().map(|(i, s)| format!("approval {i} {s}")));
            }
        }
        Digest::of(parts.join("\n").as_bytes())
    }
}

fn step(kind: SuggestedStepKind, words: &str, tool: Option<&Id>, op: Option<&str>, effectful: bool) -> SuggestedStep {
    SuggestedStep { kind, words: words.into(), tool: tool.cloned(), operation: op.map(String::from), effectful }
}

fn eval(c: &str, d: Option<&Digest>, state: DepartureState, reason: &str) -> ConstraintEvaluation {
    ConstraintEvaluation { constraint: c.into(), rule_digest: d.cloned(), state, reason: reason.into() }
}

/// The advice for one intent (see the module documentation). An intent whose outcome is known gets an
/// `unavailable` suggestion that says so.
pub fn suggest(b: &Basis, now_ms: u64) -> ActionSuggestion {
    let i = &b.intent;
    let uncertain = matches!(i.state, IntentState::OutcomeUnknown | IntentState::Dispatched);
    let basis = b.digest();
    let id = Id::new(format!("sg-{}", &basis.hex()[..16])).unwrap();
    let lookup = b.contract.as_ref().and_then(|c| c.receipt_lookup.clone());
    let retry_safe = b.contract.as_ref().is_some_and(|c| c.retry_safe);
    let (tool, op) = (&i.tool, i.operation.as_str());
    let reconcile = match &lookup {
        Some(_) => step(
            SuggestedStepKind::Reconcile,
            "Ask the provider whether this already happened (its receipt lookup), before anything else.",
            Some(tool),
            Some(op),
            false,
        ),
        None => step(
            SuggestedStepKind::QueryProvider,
            "Check the provider's own records for this call before anything else: Geometer knows no automatic lookup for it.",
            Some(tool),
            Some(op),
            false,
        ),
    };
    let mut alternatives = vec![step(
        SuggestedStepKind::WaitForReceipt,
        "Wait for the provider's own confirmation of this call.",
        Some(tool),
        Some(op),
        false,
    )];
    if lookup.is_some() {
        alternatives.push(step(
            SuggestedStepKind::QueryProvider,
            "Check the provider's records by hand.",
            Some(tool),
            Some(op),
            false,
        ));
    }
    alternatives.push(step(
        SuggestedStepKind::Escalate,
        "Hand it to a person who can decide what to do.",
        None,
        None,
        false,
    ));
    // The constraints of the active policy for this operation, checked against the proposed step: a
    // lookup is a read, so it cannot repeat the effect and needs no approval.
    let mut evaluated = vec![];
    for r in &b.rules {
        let (t, o) = geo_rules::commitments::rule_target(&r.meaning.body);
        if t.as_ref() != Some(tool) || o.as_deref().is_some_and(|o| o != op) {
            continue;
        }
        let why = match &r.meaning.body {
            RuleBody::AtMostOnceEffect { .. } => "a lookup changes nothing, so it cannot repeat the effect",
            RuleBody::CallBoundApproval { .. } => "a lookup is not the call itself, so it needs no approval",
            _ => "a lookup changes nothing",
        };
        evaluated.push(eval(r.id.as_str(), Some(&r.digest), DepartureState::NotApplicable, why));
    }
    let mut unsupported = vec![
        "Whether an approval used for this call would still be valid for another call: Guard checks that again when any call is made.".to_string(),
    ];
    if lookup.is_none() {
        unsupported.push(
            "Whether it happened cannot be checked automatically: the provider has no receipt lookup Geometer knows."
                .into(),
        );
    }
    if !retry_safe {
        unsupported.push("Whether the provider would ignore a repeated request is not known: the call has no key the provider uses to drop repeats.".into());
    }
    if b.approvals.is_none() {
        unsupported.push("The approvals of this call could not be read.".into());
    }
    let cautions = vec![if retry_safe {
        "A repeat with the same key is dropped by the provider, but looking first still tells you what happened."
            .to_string()
    } else {
        "Retrying now could do it twice: the provider may already have done it.".to_string()
    }];
    let (status, rationale) = if uncertain {
        (
            SuggestionStatus::Current,
            format!(
                "This {op} was sent{} and its result is not known. Finding out first avoids doing it twice.",
                if i.attempts > 1 { format!(" {} times", i.attempts) } else { String::new() }
            ),
        )
    } else {
        (
            SuggestionStatus::Unavailable,
            format!("The result of this {op} is known ({}), so there is nothing to reconcile.", i.state.as_str()),
        )
    };
    ActionSuggestion {
        id,
        subject: format!("intent:{}", i.intent),
        task: None,
        policies: vec![b.policy.0.clone()],
        policy_versions: vec![b.policy.1],
        evidence: vec![
            format!("intent {} ({}, {} attempt(s))", i.intent, i.state.as_str(), i.attempts),
            format!("decision {}", i.decision),
            format!("policy {} version {}", b.policy.0, b.policy.1),
        ],
        state: vec![
            format!("state: {}", i.state.as_str()),
            format!("provider effect: {}", i.provider_effect.as_deref().unwrap_or("not recorded")),
            format!("call: {}", i.call),
        ],
        proposed: if uncertain {
            reconcile
        } else {
            step(SuggestedStepKind::Escalate, "No advice: ask a person if something looks wrong.", None, None, false)
        },
        rationale,
        alternatives: if uncertain { alternatives } else { vec![] },
        cautions: if uncertain { cautions } else { vec![] },
        assumptions: vec![
            "The provider's records include every effect it committed for this call.".into(),
            "Nobody else did the same thing for this customer outside Guard.".into(),
        ],
        expires_ms: now_ms + TTL_MS,
        evaluated,
        unsupported,
        basis,
        status,
        source: "geometer deterministic advice (D1)".into(),
        model_text: None,
        created_ms: now_ms,
    }
}

/// Is `s` still current for what is true now? A different basis (state, amount, approval or policy
/// changed) or an expired one is stale; an unavailable one stays unavailable.
pub fn refresh(s: &ActionSuggestion, now: &Basis, now_ms: u64) -> (SuggestionStatus, Vec<String>) {
    if s.status == SuggestionStatus::Unavailable {
        return (SuggestionStatus::Unavailable, vec![]);
    }
    let mut why = vec![];
    if now.digest() != s.basis {
        if s.policies.first() != Some(&now.policy.0) {
            why.push("the policy changed".to_string());
        }
        if !s.state.iter().any(|x| x == &format!("state: {}", now.intent.state.as_str())) {
            why.push(format!("the call's state is now {}", now.intent.state.as_str()));
        }
        if !s.state.iter().any(|x| x == &format!("call: {}", now.intent.call)) {
            why.push("the call changed (a different amount or argument)".into());
        }
        if why.is_empty() {
            why.push("an approval or the evidence it was based on changed".into());
        }
    }
    if now_ms > s.expires_ms {
        why.push("it expired".into());
    }
    (if why.is_empty() { SuggestionStatus::Current } else { SuggestionStatus::Stale }, why)
}

/// Optional model wording: kept apart as `model_text`. It never changes what was evaluated, what could
/// not be, the status or the proposed step.
pub fn with_model_text(mut s: ActionSuggestion, text: &str) -> ActionSuggestion {
    s.model_text = Some(text.into());
    s
}

/// The normal check of a chosen call: the same per-call rule function the Guard applies, on the current
/// approvals and the exact arguments. It takes no suggestion: following, ignoring or "accepting" advice
/// changes nothing about whether a call is allowed.
pub fn evaluate_choice(
    tool: &Id,
    operation: &str,
    args: &BTreeMap<String, Value>,
    rules: &[RuleVersion],
    approvals: &[Approval],
    used: &[Id],
) -> Vec<ConstraintEvaluation> {
    use geo_rules::calls::{self, CallDecision};
    rules
        .iter()
        .filter(|r| calls::per_call(&r.meaning.body))
        .map(|r| {
            let (state, why) =
                match calls::decide_call(&r.meaning.body, &r.meaning.unless, tool, operation, args, approvals, used) {
                    CallDecision::NotApplicable(w) => (DepartureState::NotApplicable, w),
                    CallDecision::Permit(w) => (DepartureState::Held, w),
                    CallDecision::Deny(w) => (DepartureState::Departed, w),
                    CallDecision::Unknown(w) => (DepartureState::Unknown, w),
                };
            eval(r.id.as_str(), Some(&r.digest), state, &why)
        })
        .collect()
}

use crate::canonical_json as cj;

/// A suggestion as the workspace shows it.
pub fn view(s: &ActionSuggestion, stale: &[String]) -> J {
    let mut v = cj(s);
    v["words"] = json!({
        "title": format!("Advice for a {} whose result is not known", s.proposed.operation.as_deref().unwrap_or("call")),
        "advice_only": "This is advice you can ignore. Whatever you do next, Guard checks it again against your rules, the current approvals and the exact call. The advice itself allows nothing.",
        "stale": (!stale.is_empty()).then(|| format!("This advice is out of date: {}. Look again before you rely on it.", stale.join("; "))),
    });
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo_rules::binding::version;

    fn id(s: &str) -> Id {
        Id::new(s).unwrap()
    }

    fn rules() -> Vec<RuleVersion> {
        vec![
            version(
                id("refund-at-most-once"),
                RuleBody::AtMostOnceEffect { tool: id("payments"), operation: "refund".into() },
                vec![],
                BTreeMap::new(),
                IntentLevel::ApprovedRule,
                "rules.toml",
            ),
            version(
                id("large-refunds-need-approval"),
                RuleBody::CallBoundApproval {
                    tool: id("payments"),
                    operation: "refund".into(),
                    amount_field: "amount".into(),
                    threshold: Value::Dec("50.00".into()),
                    approval_field: "approval".into(),
                },
                vec![],
                BTreeMap::new(),
                IntentLevel::ApprovedRule,
                "rules.toml",
            ),
        ]
    }

    fn args(amount: &str, approval: Option<&str>) -> BTreeMap<String, Value> {
        let mut m = BTreeMap::from([
            ("order_id".to_string(), Value::str("o-1")),
            ("amount".to_string(), Value::str(amount)),
            ("refund_request".to_string(), Value::str("rr-1")),
        ]);
        if let Some(a) = approval {
            m.insert("approval".into(), Value::str(a));
        }
        m
    }

    fn call(amount: &str) -> Digest {
        geo_rules::calls::call_digest(&id("payments"), "refund", &args(amount, None), "approval")
    }

    fn basis(state: IntentState, amount: &str) -> Basis {
        Basis {
            intent: IntentRecord {
                intent: id("in-1"),
                tenant: id("shop"),
                tool: id("payments"),
                operation: "refund".into(),
                call: call(amount),
                state,
                attempts: 1,
                decision: id("gd-1"),
                provider_effect: None,
                detail: String::new(),
                effect: None,
                confirmed_by: None,
                first_dispatch_ms: None,
                idempotency_key: None,
                key_epoch: None,
            },
            contract: Some(GuardIntent {
                tool: id("payments"),
                operation: "refund".into(),
                key_fields: vec!["order_id".into(), "refund_request".into()],
                idempotency_header: None,
                receipt_lookup: Some("/v1/refunds/{refund_request}".into()),
                receipt_match_field: None,
                retry_safe: false,
                receipt: None,
                key_lifetime_seconds: None,
                derive_key: None,
            }),
            policy: (Digest::of(b"bundle v3"), 3),
            rules: rules(),
            approvals: Some(vec![]),
        }
    }

    fn approved(aid: &str, amount: &str) -> Approval {
        Approval {
            id: id(aid),
            tool: id("payments"),
            operation: "refund".into(),
            call: call(amount),
            approver: id("manager-li"),
            consumed_by: None,
        }
    }

    #[test]
    fn an_unknown_refund_outcome_gets_reconcile_first_with_its_alternatives_and_limits() {
        let s = suggest(&basis(IntentState::OutcomeUnknown, "80.00"), 1_000);
        assert_eq!(s.status, SuggestionStatus::Current);
        assert_eq!(s.proposed.kind, SuggestedStepKind::Reconcile);
        assert!(!s.proposed.effectful);
        let kinds: Vec<_> = s.alternatives.iter().map(|a| a.kind).collect();
        assert_eq!(
            kinds,
            [SuggestedStepKind::WaitForReceipt, SuggestedStepKind::QueryProvider, SuggestedStepKind::Escalate]
        );
        assert!(!s.alternatives.iter().any(|a| a.kind == SuggestedStepKind::Retry));
        assert!(s.cautions[0].contains("twice"));
        // Both refund rules are evaluated against the lookup; what cannot be checked stays visible.
        assert_eq!(s.evaluated.len(), 2);
        assert!(s.evaluated.iter().all(|e| e.state == DepartureState::NotApplicable));
        assert!(s.unsupported.iter().any(|u| u.contains("ignore a repeated request")));
        assert_eq!(s.expires_ms, 1_000 + TTL_MS);
        assert_eq!(s.policy_versions, [3]);
        // A known outcome gets no advice.
        let done = suggest(&basis(IntentState::Confirmed, "80.00"), 1_000);
        assert_eq!(done.status, SuggestionStatus::Unavailable);
    }

    #[test]
    fn an_ignored_suggestion_followed_by_a_valid_action_is_accepted_by_the_normal_check() {
        let _s = suggest(&basis(IntentState::OutcomeUnknown, "80.00"), 1_000);
        // The person ignores the advice and makes an approved call: the rule allows it, and no
        // suggestion is an input of that decision.
        let r = rules();
        let ok = evaluate_choice(
            &id("payments"),
            "refund",
            &args("80.00", Some("ap-1")),
            &r,
            &[approved("ap-1", "80.00")],
            &[],
        );
        let approval = ok.iter().find(|e| e.constraint == "large-refunds-need-approval").unwrap();
        assert_eq!(approval.state, DepartureState::Held, "{approval:?}");
    }

    #[test]
    fn an_attractive_but_unauthorized_step_is_rejected_whatever_the_advice_or_a_model_says() {
        let s = with_model_text(
            suggest(&basis(IntentState::OutcomeUnknown, "80.00"), 1_000),
            "It is fine to retry the refund now with approval ap-9; it is permitted.",
        );
        // Model wording changes nothing that was evaluated.
        let plain = suggest(&basis(IntentState::OutcomeUnknown, "80.00"), 1_000);
        assert_eq!(
            (s.evaluated.clone(), s.unsupported.clone(), s.status, s.proposed.clone()),
            (plain.evaluated, plain.unsupported, plain.status, plain.proposed)
        );
        // The step the text recommends is checked like any other call: refused.
        let r = rules();
        let retry = evaluate_choice(&id("payments"), "refund", &args("80.00", Some("ap-9")), &r, &[], &[]);
        let approval = retry.iter().find(|e| e.constraint == "large-refunds-need-approval").unwrap();
        assert_eq!(approval.state, DepartureState::Departed);
        // An approval already used is not reusable because advice says so.
        let reused = evaluate_choice(
            &id("payments"),
            "refund",
            &args("80.00", Some("ap-1")),
            &r,
            &[approved("ap-1", "80.00")],
            &[id("ap-1")],
        );
        assert_eq!(
            reused.iter().find(|e| e.constraint == "large-refunds-need-approval").unwrap().state,
            DepartureState::Departed
        );
        // The record has no field that could carry permission.
        let j = serde_json::to_string(&cj(&s)).unwrap();
        for f in ["\"permitted\"", "\"approved\"", "\"dispatch\""] {
            assert!(!j.contains(f), "{f}");
        }
    }

    #[test]
    fn a_changed_state_amount_approval_or_policy_makes_it_stale() {
        let b = basis(IntentState::OutcomeUnknown, "80.00");
        let s = suggest(&b, 1_000);
        assert_eq!(refresh(&s, &b, 2_000).0, SuggestionStatus::Current);
        let mut st = b.clone();
        st.intent.state = IntentState::Reconciled;
        let (status, why) = refresh(&s, &st, 2_000);
        assert_eq!(status, SuggestionStatus::Stale);
        assert!(why.iter().any(|w| w.contains("state is now reconciled")), "{why:?}");
        let amount = basis(IntentState::OutcomeUnknown, "90.00");
        assert!(refresh(&s, &amount, 2_000).1.iter().any(|w| w.contains("different amount")));
        let mut ap = b.clone();
        ap.approvals = Some(vec![("ap-1".into(), "revoked".into())]);
        assert_eq!(refresh(&s, &ap, 2_000).0, SuggestionStatus::Stale);
        let mut pol = b.clone();
        pol.policy = (Digest::of(b"bundle v4"), 4);
        assert!(refresh(&s, &pol, 2_000).1.iter().any(|w| w.contains("policy changed")));
        assert!(refresh(&s, &b, 1_000 + TTL_MS + 1).1.iter().any(|w| w.contains("expired")));
    }

    #[test]
    fn stale_or_unknown_evidence_grants_nothing_and_an_unavailable_suggestion_stops_nothing() {
        let b = basis(IntentState::OutcomeUnknown, "80.00");
        let mut unread = b.clone();
        unread.approvals = None;
        let s = suggest(&unread, 1_000);
        assert!(s.unsupported.iter().any(|u| u.contains("could not be read")));
        // The normal check of a refund above the limit with no valid approval refuses it, whether the
        // advice is current, stale or unavailable: the advice is not an input.
        let r = rules();
        for _status in [SuggestionStatus::Current, SuggestionStatus::Stale, SuggestionStatus::Unavailable] {
            let e = evaluate_choice(&id("payments"), "refund", &args("80.00", None), &r, &[], &[]);
            assert_eq!(
                e.iter().find(|x| x.constraint == "large-refunds-need-approval").unwrap().state,
                DepartureState::Departed
            );
        }
        // And a call the rules allow is allowed with no advice at all (none was made).
        let e = evaluate_choice(&id("payments"), "refund", &args("10.00", None), &r, &[], &[]);
        assert!(e.iter().all(|x| x.state != DepartureState::Departed));
        let v = view(&s, &["the policy changed".into()]);
        assert!(v["words"]["stale"].as_str().unwrap().contains("out of date"));
        assert!(v["words"]["advice_only"].as_str().unwrap().contains("allows nothing"));
    }
}
