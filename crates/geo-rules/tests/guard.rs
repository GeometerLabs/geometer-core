//! Guard policy bundles (R15, Q57, Q67): only reviewed rules enter a bundle,
//! the bundle is content-addressed and re-verified, an undeclared fail policy
//! is fail-closed, and coverage says what a binding stops and what needs the
//! provider.

use geo_contracts::*;
use geo_rules::guard::*;
use geo_rules::{activation, binding};

fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

fn approval_rule() -> RuleVersion {
    binding::version(
        id("large-refund-approval"),
        RuleBody::CallBoundApproval {
            tool: id("payments"),
            operation: "refund".into(),
            amount_field: "amount".into(),
            threshold: Value::Dec("50.00".into()),
            approval_field: "approval".into(),
        },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    )
}

fn once_rule() -> RuleVersion {
    binding::version(
        id("refund-once"),
        RuleBody::AtMostOnceEffect { tool: id("payments"), operation: "refund".into() },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    )
}

fn review(r: &RuleVersion, ok: bool) -> Review {
    Review { reviewer: id("owner"), rule_digest: r.digest.clone(), scope: "s".into(), accepted: ok, note: "n".into() }
}

fn to(r: &RuleVersion, s: ActivationState) -> Activation {
    let mut a = activation::candidate(r);
    for step in [
        ActivationState::IntentReviewed,
        ActivationState::CiEnabled,
        ActivationState::GuardShadow,
        ActivationState::Production,
    ] {
        if activation::rank(a.state) >= activation::rank(s) {
            break;
        }
        a = activation::advance(&a, r, step, review(r, true)).unwrap();
    }
    a
}

fn spec(rules: Vec<(RuleVersion, Option<Activation>)>) -> BundleSpec {
    BundleSpec {
        tenant: id("acme"),
        name: id("refunds"),
        version: 1,
        valid_until_ms: None,
        eval_timeout_ms: 100,
        approval_ttl_seconds: 60,
        routes: vec![],
        rules,
        limits: vec![],
        intents: vec![],
        fail_policy: vec![],
    }
}

#[test]
fn candidates_and_unreviewed_rules_can_never_enter_a_bundle() {
    let r = approval_rule();
    let e = build(spec(vec![(r.clone(), None)])).unwrap_err();
    assert!(e.contains("candidate cannot enter"), "{e}");
    for s in [ActivationState::Candidate, ActivationState::IntentReviewed, ActivationState::CiEnabled] {
        let e = build(spec(vec![(r.clone(), Some(to(&r, s)))])).unwrap_err();
        assert!(e.contains("only guard_shadow or production"), "{s:?}: {e}");
    }
    // A review of a different meaning does not carry over: a changed rule is a new candidate.
    let mut other = approval_rule();
    other.meaning.body = RuleBody::CallBoundApproval {
        tool: id("payments"),
        operation: "refund".into(),
        amount_field: "amount".into(),
        threshold: Value::Dec("500.00".into()),
        approval_field: "approval".into(),
    };
    other.digest = binding::meaning_digest(&other.meaning);
    let stale = to(&r, ActivationState::Production);
    assert!(build(spec(vec![(other, Some(stale))])).is_err());
    // A rejected review withdraws the activation.
    let rej = activation::reject(&to(&r, ActivationState::Production), &r, review(&r, false)).unwrap();
    assert!(build(spec(vec![(r.clone(), Some(rej))])).is_err());
    // A rule whose digest does not match its meaning is refused.
    let mut forged = r.clone();
    forged.digest = Digest::of(b"x");
    let fa = Activation {
        rule: forged.id.clone(),
        rule_digest: forged.digest.clone(),
        state: ActivationState::Production,
        reviews: vec![],
    };
    assert!(build(spec(vec![(forged.clone(), Some(fa))])).is_err());
    // Shadow-reviewed rules build a shadow-only bundle; production-reviewed ones may enforce.
    let shadow = build(spec(vec![(r.clone(), Some(to(&r, ActivationState::GuardShadow)))])).unwrap();
    assert_eq!(shadow.ceiling, ActivationState::GuardShadow);
    assert!(!may_enforce(&shadow));
    let prod = build(spec(vec![(r.clone(), Some(to(&r, ActivationState::Production)))])).unwrap();
    assert!(may_enforce(&prod));
    // The lowest reviewed state in the bundle is the ceiling.
    let mixed = build(spec(vec![
        (r.clone(), Some(to(&r, ActivationState::Production))),
        (once_rule(), Some(to(&once_rule(), ActivationState::GuardShadow))),
    ]));
    assert!(
        mixed.unwrap().unsupported.len() == 1,
        "the at-most-once rule has no intent contract: unsupported, never approximated"
    );
}

#[test]
fn a_bundle_is_content_addressed_and_reverified() {
    let r = approval_rule();
    let b = build(spec(vec![(r.clone(), Some(to(&r, ActivationState::Production)))])).unwrap();
    let d = digest(&b);
    assert_eq!(d, digest(&PolicyBundle::decode(&b.encode()).unwrap()), "identity survives a round trip");
    let mut v2 = b.clone();
    v2.version = 2;
    assert_ne!(digest(&v2), d);
    assert!(verify(&b).is_ok());
    // Tampering with a rule's meaning, its activation or its binding is caught on load.
    let mut t = b.clone();
    t.rules[0].rule.meaning.body = RuleBody::CallBoundApproval {
        tool: id("payments"),
        operation: "refund".into(),
        amount_field: "amount".into(),
        threshold: Value::Dec("5000.00".into()),
        approval_field: "approval".into(),
    };
    assert!(verify(&t).unwrap_err().contains("digest does not match"));
    let mut t = b.clone();
    t.rules[0].activation = ActivationState::CiEnabled;
    assert!(verify(&t).is_err());
    let mut t = b.clone();
    t.rules[0].binding.rule_digest = Digest::of(b"other");
    assert!(verify(&t).is_err());
    let mut t = b.clone();
    t.rules[0].binding.mode = RuleMode::Explore;
    assert!(verify(&t).is_err());
}

#[test]
fn an_undeclared_fail_policy_is_fail_closed() {
    let mut b = build(spec(vec![])).unwrap();
    assert_eq!(fail_action(&b, "refund", FailCause::EvaluationTimeout), FailAction::FailClosed);
    b.fail_policy = vec![
        FailPolicyEntry { operation: "*".into(), cause: FailCause::StaleState, action: FailAction::Hold },
        FailPolicyEntry { operation: "send".into(), cause: FailCause::StaleState, action: FailAction::FailOpen },
    ];
    assert_eq!(fail_action(&b, "refund", FailCause::StaleState), FailAction::Hold);
    assert_eq!(fail_action(&b, "send", FailCause::StaleState), FailAction::FailOpen);
    assert_eq!(fail_action(&b, "send", FailCause::LedgerFull), FailAction::FailClosed);
}

#[test]
fn coverage_separates_what_the_guard_stops_from_what_needs_the_provider() {
    let (a, o) = (approval_rule(), once_rule());
    let mut s = spec(vec![
        (a.clone(), Some(to(&a, ActivationState::Production))),
        (o.clone(), Some(to(&o, ActivationState::Production))),
    ]);
    s.intents = vec![GuardIntent {
        tool: id("payments"),
        operation: "refund".into(),
        key_fields: vec!["refund_request".into()],
        idempotency_header: Some("Idempotency-Key".into()),
        receipt_lookup: None,
        receipt_match_field: None,
        retry_safe: true,
        receipt: None,
        key_lifetime_seconds: None,
        derive_key: None,
    }];
    let b = build(s).unwrap();
    assert_eq!(b.rules.len(), 2);
    let once = b.rules.iter().find(|r| r.rule.id.as_str() == "refund-once").unwrap();
    assert!(
        once.binding.coordination.contains("intent ledger") && once.binding.coordination.contains("Idempotency-Key")
    );
    let c = coverage(&b);
    // The R7 expired-approval and lost-ack fixtures: the Guard stops the unapproved call and the second
    // dispatch before sending, but an approval expiring after its last check, and a lost reply, need the provider.
    assert!(
        c.stops_before_dispatch
            .iter()
            .any(|l| l.contains("large-refund-approval") && l.contains("checked again when it is used"))
    );
    assert!(c.stops_before_dispatch.iter().any(|l| l.contains("refund-once")));
    assert!(c.needs_provider.iter().any(|l| l.contains("expires after") && l.contains("provider checks the approval")));
    assert!(c.needs_provider.iter().any(|l| l.contains("lost") && l.contains("receipt lookup or idempotency key")));
}

#[test]
fn a_forbidden_call_is_listed_as_stopped_before_dispatch_and_never_as_an_empty_gap() {
    let r = binding::version(
        id("no-payouts"),
        RuleBody::ForbiddenCall { tool: id("payments"), operation: "payout".into() },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    );
    let b = build(spec(vec![(r.clone(), Some(to(&r, ActivationState::Production)))])).unwrap();
    let c = coverage(&b);
    assert!(
        c.stops_before_dispatch.iter().any(|l| l.starts_with("no-payouts:") && l.contains("refused before it is sent")),
        "{:?}",
        c.stops_before_dispatch
    );
    assert!(c.needs_provider.is_empty(), "{:?}", c.needs_provider);
}

#[test]
fn a_forbidden_call_with_exceptions_is_an_exact_allowlist_in_words_and_in_decisions() {
    use geo_rules::calls::{CallDecision, decide_call};
    let unless = vec![
        Condition { column: "phone_number_id".into(), equals: Value::Str("123".into()) },
        Condition { column: "phone_number_id".into(), equals: Value::Str("456".into()) },
    ];
    let body = RuleBody::ForbiddenCall { tool: id("whatsapp"), operation: "send".into() };
    let r = binding::version(
        id("own-number"),
        body.clone(),
        unless.clone(),
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    );
    // The exceptions are part of the rule's identity: the same body without them is another rule.
    let plain =
        binding::version(id("own-number"), body.clone(), vec![], Default::default(), IntentLevel::ApprovedRule, "test");
    assert_ne!(r.digest, plain.digest);
    let b = build(spec(vec![(r.clone(), Some(to(&r, ActivationState::Production)))])).unwrap();
    let line = coverage(&b).stops_before_dispatch.into_iter().find(|l| l.starts_with("own-number:")).unwrap();
    assert!(
        line.contains("unless phone_number_id is exactly one of 2 listed value(s)")
            && !line.contains("whatever its arguments"),
        "{line}"
    );
    // Decisions: the listed values are not covered by the rule; anything else is refused, in words about the field.
    let tool = id("whatsapp");
    let with = |v: Option<Value>| {
        let args = v.map(|v| [("phone_number_id".to_string(), v)].into_iter().collect()).unwrap_or_default();
        decide_call(&body, &unless, &tool, "send", &args, &[], &[])
    };
    assert!(matches!(with(Some(Value::Str("456".into()))), CallDecision::NotApplicable(_)));
    assert!(
        matches!(with(Some(Value::Str("9456".into()))), CallDecision::Deny(m) if m == "phone_number_id 9456 is not one of the allowed values")
    );
    assert!(matches!(with(None), CallDecision::Deny(m) if m.starts_with("no phone_number_id in the call")));
    // Without exceptions the text is the old one.
    let args = Default::default();
    assert!(
        matches!(decide_call(&body, &[], &tool, "send", &args, &[], &[]), CallDecision::Deny(m) if m == "whatsapp.send is never to be called")
    );
}
