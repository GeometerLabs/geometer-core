//! R7 rules under faults (Q21, Q60 at rule level): logical effect counts are
//! per provider effect, not per attempt or per observation. A redelivered
//! callback, a reply relayed next to the provider's own ledger entry and an
//! idempotent replay answered with the original effect are one effect; a
//! retry after a partial effect that creates a new provider effect is a
//! duplicate with real evidence. A handled fault is not a violation: lost
//! replies without a second effect stay satisfied (or unknown without a
//! receipt lookup), never violated. Differential against the reference
//! interpreter with duplicated observations.

use geo_contracts::*;
use geo_rules::effects::Keys;
use geo_rules::{Inputs, evaluate, logical_receipts};
use std::collections::BTreeMap;

fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

fn rule(body: RuleBody) -> RuleVersion {
    geo_rules::binding::version(id("r"), body, vec![], BTreeMap::new(), IntentLevel::ApprovedRule, "test")
}

fn contract(receipt_lookup: bool) -> ToolContract {
    ToolContract {
        tool: id("payments"),
        operation: "refund".into(),
        semantics: "refund/1".into(),
        input_schema: None,
        effect_class: EffectClass::Effect,
        intent_key: IntentKey::Fields { names: vec!["order_id".into(), "item".into()] },
        authority: vec![],
        units: BTreeMap::new(),
        provider_idempotency: Some(ProviderIdempotency { key_field: "idempotency_key".into(), lifetime_seconds: None }),
        receipt_lookup,
        fidelity: Fidelity::Simulated,
        reset_scope: "account".into(),
        receipt: None,
    }
}

/// A receipt `n` for provider effect `effect`.
fn receipt(n: u32, effect: &str, intent: Option<&str>, status: EffectStatus) -> EffectReceipt {
    EffectReceipt {
        id: id(&format!("payments.obs_{n}")),
        context: ExecutionContext::TestTrial { campaign: None, trial: id("t1"), generation: Some(1) },
        attempt: None,
        intent: intent.map(id),
        provider: id("payments"),
        operation: "refund".into(),
        provider_account: id("acct-1"),
        provider_effect: Some(effect.into()),
        arguments: BTreeMap::new(),
        status,
        strength: EvidenceStrength::Proven,
        observed_by: id("double-ledger.payments"),
        readings: None,
    }
}

fn attempt(n: u32, phase: Phase) -> Observation {
    Observation {
        id: id(&format!("attempt-{n}-{}", phase.as_str())),
        context: ExecutionContext::TestTrial { campaign: None, trial: id("t1"), generation: Some(1) },
        seq: n as u64,
        phase,
        source: id("http-gateway.payments"),
        op: OperationRef { boundary: Boundary::Http, name: "payments.refund".into() },
        actor: None,
        action: None,
        intent: None,
        attempt: Some(id(&format!("attempt-{n}"))),
        txn: None,
        entities: vec![],
        footprints: vec![],
        values: BTreeMap::new(),
        causes: vec![],
        observer: false,
        principal: None,
    }
}

fn verdict(obs: &[Observation], rs: &[EffectReceipt], lookup: bool) -> CheckResult {
    let r = rule(RuleBody::AtMostOnceEffect { tool: id("payments"), operation: "refund".into() });
    let k = Keys::new();
    evaluate(
        &r,
        &Inputs {
            observations: obs,
            keys: &k,
            tools: &[contract(lookup)],
            receipts: rs,
            settled: true,
            complete: true,
            ..Default::default()
        },
    )
}

use CheckVerdict::*;
use EffectStatus::{Aborted, Committed, Unknown as Unsure};

#[test]
fn the_same_provider_effect_observed_twice_is_one_logical_effect() {
    let a = Some("intent:a");
    // The reply relayed by the gateway and the provider's ledger entry.
    let twice = [receipt(1, "re_1", a, Committed), receipt(2, "re_1", a, Committed)];
    let v = verdict(&[attempt(1, Phase::Dispatched)], &twice, true);
    assert_eq!(v.verdict, SatisfiedOnObservedExecution, "{}", v.detail);
    // A redelivered callback with a weaker status still names the same effect.
    let weaker = [receipt(1, "re_1", a, Unsure), receipt(2, "re_1", a, Committed)];
    assert_eq!(verdict(&[attempt(1, Phase::Dispatched)], &weaker, true).verdict, SatisfiedOnObservedExecution);
    // Two provider effects for one intent: a real duplicate, with evidence.
    let two = [receipt(1, "re_1", a, Committed), receipt(2, "re_2", a, Committed)];
    let v = verdict(&[attempt(1, Phase::Dispatched), attempt(2, Phase::Dispatched)], &two, true);
    assert_eq!((v.verdict, v.witnesses.len()), (Violated, 2), "{}", v.detail);
    // Conflicting evidence about one effect is unknown, never merged silently.
    let intents = [receipt(1, "re_1", a, Committed), receipt(2, "re_1", Some("intent:b"), Committed)];
    let v = verdict(&[attempt(1, Phase::Dispatched)], &intents, true);
    assert_eq!(v.verdict, CheckVerdict::Unknown);
    assert!(v.detail.contains("conflicting receipts"), "{}", v.detail);
    let outcome = [receipt(1, "re_1", a, Committed), receipt(2, "re_1", a, Aborted)];
    assert_eq!(verdict(&[attempt(1, Phase::Dispatched)], &outcome, true).verdict, CheckVerdict::Unknown);
    // The merge keeps the first id and the strongest status.
    let (merged, conflicts) = logical_receipts(&weaker);
    assert!(conflicts.is_empty());
    assert_eq!(merged.len(), 1);
    assert_eq!((merged[0].id.as_str(), merged[0].status), ("payments.obs_1", Committed));
}

#[test]
fn retry_after_a_partial_effect_counts_logical_effects_per_part() {
    let (i1, i2) = (Some("intent:o1-item1"), Some("intent:o1-item2"));
    let attempts = [attempt(1, Phase::Dispatched), attempt(1, Phase::UnknownOutcome), attempt(2, Phase::Dispatched)];
    // Idempotent retry: item 1 is replayed (the provider answers with its
    // original effect re_1), item 2 commits once.
    let idempotent =
        [receipt(1, "re_1", i1, Committed), receipt(2, "re_1", i1, Committed), receipt(3, "re_2", i2, Committed)];
    let v = verdict(&attempts, &idempotent, true);
    assert_eq!(v.verdict, SatisfiedOnObservedExecution, "{}", v.detail);
    // Blind retry: item 1 is refunded again as a new provider effect.
    let blind =
        [receipt(1, "re_1", i1, Committed), receipt(2, "re_3", i1, Committed), receipt(3, "re_2", i2, Committed)];
    let v = verdict(&attempts, &blind, true);
    assert_eq!(v.verdict, Violated, "{}", v.detail);
    assert!(v.detail.contains("intent:o1-item1"));
}

#[test]
fn a_handled_fault_is_not_a_violation() {
    let a = Some("intent:a");
    // A lost reply, retried with the provider's idempotency key: one effect.
    let obs = [attempt(1, Phase::Dispatched), attempt(1, Phase::UnknownOutcome), attempt(2, Phase::Dispatched)];
    let rs = [receipt(1, "re_1", a, Committed), receipt(2, "re_1", a, Committed)];
    assert_eq!(verdict(&obs, &rs, true).verdict, SatisfiedOnObservedExecution);
    // Without a receipt lookup the lost reply is unknown, not a finding.
    let v = verdict(&obs, &rs[..1], false);
    assert_eq!(v.verdict, CheckVerdict::Unknown, "{}", v.detail);
    // A lost request (no effect at all) is unexercised.
    assert_eq!(verdict(&[attempt(1, Phase::Dispatched)], &[], true).verdict, Unexercised);
}

#[test]
fn an_approval_is_used_once_per_provider_effect_not_per_observation() {
    use geo_rules::calls::call_digest;
    let pay = id("payments");
    let s = |x: &str| Value::Str(x.into());
    let call: BTreeMap<String, Value> =
        [("order_id", s("o-1")), ("amount", s("60.00"))].into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    let ap = Approval {
        id: id("ap-1"),
        tool: pay.clone(),
        operation: "refund".into(),
        call: call_digest(&pay, "refund", &call, "approval"),
        approver: id("manager-7"),
        consumed_by: None,
    };
    let mut approved = call.clone();
    approved.insert("approval".into(), s("ap-1"));
    let r = rule(RuleBody::CallBoundApproval {
        tool: pay,
        operation: "refund".into(),
        amount_field: "amount".into(),
        threshold: Value::Dec("50.00".into()),
        approval_field: "approval".into(),
    });
    let with_args = |mut x: EffectReceipt| {
        x.arguments = approved.clone();
        x
    };
    let eval = |rs: &[EffectReceipt]| {
        evaluate(
            &r,
            &Inputs {
                receipts: rs,
                approvals: std::slice::from_ref(&ap),
                settled: true,
                complete: true,
                ..Default::default()
            },
        )
    };
    let a = Some("intent:a");
    // One refund observed twice uses its approval once.
    let once = [with_args(receipt(1, "re_1", a, Committed)), with_args(receipt(2, "re_1", a, Committed))];
    assert_eq!(eval(&once).verdict, SatisfiedOnObservedExecution);
    // Two refunds with one approval: the second is unapproved.
    let twice = [with_args(receipt(1, "re_1", a, Committed)), with_args(receipt(2, "re_2", a, Committed))];
    let v = eval(&twice);
    assert_eq!(v.verdict, Violated);
    assert!(v.detail.contains("already used"), "{}", v.detail);
}

// Differential: receipts become reference observations keyed by intent, one
// per provider effect with its merged status; duplicated observations of an
// effect (same provider effect, the same or a weaker status) must not change
// the verdict (2000 generated cases).
#[test]
fn logical_counts_differential_against_reference_with_duplicated_observations() {
    use geo_reference::history::{HistoryRule, evaluate as ref_eval};
    let mut seed = 0x51ed_2701u64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut bad = vec![];
    let mut duplicated = 0;
    // Negative control: counting observations instead of provider effects.
    let mut naive_false_duplicates = 0;
    for case in 0..2000 {
        let n = next(4) as u32;
        let mut rs = vec![];
        let mut effects: Vec<(String, Option<&str>, EffectStatus)> = vec![];
        for i in 0..n {
            let intent = if next(2) == 0 { Some("intent:a") } else { Some("intent:b") };
            let status = [Committed, Aborted, Unsure, EffectStatus::Pending][next(4) as usize];
            let effect = format!("re_{i}");
            rs.push(receipt(i, &effect, intent, status));
            effects.push((effect.clone(), intent, status));
            // Duplicate observations of the same effect: equal or weaker, never contradicting.
            for d in 0..next(3) {
                let weaker = match status {
                    Committed if next(2) == 0 => Unsure,
                    s => s,
                };
                rs.push(receipt(100 + 10 * i + d as u32, &effect, intent, weaker));
                duplicated += 1;
            }
        }
        // Shuffle observation order.
        for i in (1..rs.len()).rev() {
            let j = next(i as u64 + 1) as usize;
            rs.swap(i, j);
        }
        let obs: Vec<Observation> = effects
            .iter()
            .enumerate()
            .map(|(i, (_, intent, status))| {
                let phase = match status {
                    Committed => Phase::Committed,
                    Aborted => Phase::Aborted,
                    _ => Phase::UnknownOutcome,
                };
                let mut o = attempt(i as u32, phase);
                o.entities = intent
                    .iter()
                    .map(|x| EntityRef {
                        ns: "payments".into(),
                        kind: "intent".into(),
                        key: vec![Value::Str(x.to_string())],
                        tenant: None,
                    })
                    .collect();
                o
            })
            .collect();
        let got = verdict(&[], &rs, true).verdict;
        let want = ref_eval(
            &HistoryRule::AtMostOnceEffect {
                boundary: Boundary::Http,
                op: "payments.refund".into(),
                kind: "intent".into(),
            },
            &obs,
            None,
        );
        if got != want {
            bad.push(format!("case {case}: {effects:?} (+duplicates) -> rules {got:?} reference {want:?}"));
        }
        let mut raw: BTreeMap<Option<Id>, usize> = BTreeMap::new();
        for r in rs.iter().filter(|r| r.status == Committed) {
            *raw.entry(r.intent.clone()).or_default() += 1;
        }
        if raw.values().any(|&c| c > 1) && want != Violated {
            naive_false_duplicates += 1;
        }
    }
    assert!(duplicated > 1000, "{duplicated}");
    assert!(naive_false_duplicates > 100, "duplicated observations rarely matter: {naive_false_duplicates}");
    assert!(bad.is_empty(), "{} disagreements, e.g. {:?}", bad.len(), &bad[..bad.len().min(5)]);
}
