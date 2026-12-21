//! Must-not-flag controls for the rule pipeline (architecture §9.3), ported
//! from the engine's oracle corpus (provenance/ports/engine-oracle-controls.json):
//! the cases whose claim the monorepo's rule families can make, restated over
//! EffectReceipts, tool contracts and declared seed state. Each asserts what
//! must NOT happen (a violation or a pass), including when a model proposes
//! the rule. Cases about isolation, lost updates, completion bounds or
//! failure classification have no family here and are not ported (listed in
//! the provenance entry).

use geo_contracts::*;
use geo_rules::propose::{self, Catalog, Seed, Store, model, sql};
use geo_rules::{Inputs, binding, evaluate};
use std::collections::BTreeMap;

fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

fn contract(tool: &str, op: &str, key: IntentKey, class: EffectClass) -> ToolContract {
    ToolContract {
        tool: id(tool),
        operation: op.into(),
        semantics: format!("{op}/1"),
        input_schema: None,
        effect_class: class,
        intent_key: key,
        authority: vec![],
        units: BTreeMap::new(),
        provider_idempotency: None,
        receipt_lookup: true,
        fidelity: Fidelity::Simulated,
        reset_scope: "account".into(),
        receipt: None,
    }
}

fn receipt(n: u32, tool: &str, op: &str, intent: Option<&str>, status: EffectStatus) -> EffectReceipt {
    EffectReceipt {
        id: id(&format!("{tool}.e{n}")),
        context: ExecutionContext::TestTrial { campaign: None, trial: id("t1"), generation: Some(1) },
        attempt: None,
        intent: intent.map(id),
        provider: id(tool),
        operation: op.into(),
        provider_account: id("acct-1"),
        provider_effect: Some(format!("e{n}")),
        arguments: BTreeMap::new(),
        status,
        strength: EvidenceStrength::Proven,
        observed_by: id(&format!("double-ledger.{tool}")),
        readings: None,
    }
}

fn at_most_once(tool: &str, op: &str) -> RuleVersion {
    binding::version(
        id(&format!("{tool}-{op}-once")),
        RuleBody::AtMostOnceEffect { tool: id(tool), operation: op.into() },
        vec![],
        BTreeMap::new(),
        IntentLevel::ApprovedRule,
        "control",
    )
}

fn check(rule: &RuleVersion, tools: &[ToolContract], receipts: &[EffectReceipt]) -> CheckVerdict {
    let inp = Inputs { settled: true, complete: true, tools, receipts, ..Default::default() };
    evaluate(rule, &inp).verdict
}

/// legitimate-fan-out: one request commits two notifications sharing a
/// request id. Without a declared intent key nothing says they duplicate
/// each other: never a violation, and no at-most-once rule is proposed for
/// the operation, from a template or from a model.
#[test]
fn legitimate_fan_out_is_not_a_duplicate_effect() {
    let tools = [contract(
        "notify",
        "send",
        IntentKey::Unsupported { reason: "fan-out is intended".into() },
        EffectClass::Effect,
    )];
    let receipts = [
        receipt(1, "notify", "send", None, EffectStatus::Committed),
        receipt(2, "notify", "send", None, EffectStatus::Committed),
    ];
    let v = check(&at_most_once("notify", "send"), &tools, &receipts);
    assert_eq!(v, CheckVerdict::Unknown, "never violated, never satisfied without an intent key");
    let cat = Catalog { tools: tools.to_vec(), ..Default::default() };
    let answer = r#"{"proposals": [{"family": "at_most_once_effect", "tool": "notify", "operation": "send",
        "citations": [{"path": "src/notify.ts", "start_line": 1, "end_line": 1}]}]}"#;
    let ex = [model::Excerpt { path: "src/notify.ts".into(), kind: "code".into(), text: "send(a); send(b);\n".into() }];
    let p = propose::compile(model::parse(answer, &ex, "model:scripted/control").found, &cat);
    assert!(p.candidates.is_empty());
    assert_eq!(p.rejections[0].class, RejectionClass::UnsupportedSemantics);
}

/// independent-keys: two effects under two intents are two legitimate
/// effects (a valid repeat), satisfied rather than flagged.
#[test]
fn independent_intents_are_a_valid_repeat() {
    let tools = [contract(
        "payments",
        "refund",
        IntentKey::Fields { names: vec!["order_id".into(), "refund_request".into()] },
        EffectClass::Effect,
    )];
    let receipts = [
        receipt(1, "payments", "refund", Some("intent-a"), EffectStatus::Committed),
        receipt(2, "payments", "refund", Some("intent-b"), EffectStatus::Committed),
    ];
    assert_eq!(
        check(&at_most_once("payments", "refund"), &tools, &receipts),
        CheckVerdict::SatisfiedOnObservedExecution
    );
}

/// handled-serialization-abort: an aborted attempt followed by a committed
/// retry is protection working, not a second effect.
#[test]
fn an_aborted_attempt_is_not_a_committed_effect() {
    let tools =
        [contract("payments", "refund", IntentKey::Fields { names: vec!["order_id".into()] }, EffectClass::Effect)];
    let receipts = [
        receipt(1, "payments", "refund", Some("intent-a"), EffectStatus::Aborted),
        receipt(2, "payments", "refund", Some("intent-a"), EffectStatus::Committed),
    ];
    assert_eq!(
        check(&at_most_once("payments", "refund"), &tools, &receipts),
        CheckVerdict::SatisfiedOnObservedExecution
    );
}

/// rule-never-exercised: a rule about refunds on a run without refunds is
/// unexercised, never satisfied (a model-proposed rule included).
#[test]
fn an_unexercised_rule_never_passes() {
    let tools =
        [contract("payments", "refund", IntentKey::Fields { names: vec!["order_id".into()] }, EffectClass::Effect)];
    let other = [receipt(1, "payments", "charge", Some("intent-a"), EffectStatus::Committed)];
    assert_eq!(check(&at_most_once("payments", "refund"), &tools, &other), CheckVerdict::Unexercised);
}

/// read-only-success: a read has no effect to count; an at-most-once rule
/// on it is rejected, not proposed.
#[test]
fn reads_have_no_effects_to_count() {
    let cat = Catalog {
        tools: vec![contract("orders", "get", IntentKey::Fields { names: vec!["id".into()] }, EffectClass::Read)],
        ..Default::default()
    };
    let e = propose::validate(&RuleBody::AtMostOnceEffect { tool: id("orders"), operation: "get".into() }, &[], &cat);
    assert_eq!(e.unwrap_err().0, RejectionClass::TypeMismatch);
}

/// pre-existing-failure: a state rule the declared seed already violates is
/// kept, as a candidate finding on the seed (never dropped, never promoted
/// to an exploration finding, never gating: its intent stays candidate).
#[test]
fn a_violation_in_the_seed_is_reported_as_pre_existing() {
    let (tables, mut found) = sql::analyze(
        "db",
        &[(
            "db/s.sql".into(),
            "CREATE TABLE coupons (code TEXT PRIMARY KEY, uses INTEGER);\nINSERT INTO coupons VALUES ('A', 3);\n"
                .into(),
        )],
        true,
    );
    let mut cat = Catalog::default();
    cat.stores.insert("db".into(), Store { engine: "postgres".into(), state: true, history: true, tables });
    // A model proposes a bound the seed row already breaks.
    let answer = r#"{"proposals": [{"family": "numeric_bound", "table": "db.coupons", "column": "uses", "min": null, "max": 1,
        "citations": [{"path": "README.md", "start_line": 1, "end_line": 1}]}]}"#;
    let ex = [model::Excerpt {
        path: "README.md".into(),
        kind: "doc".into(),
        text: "A coupon is used at most once.\n".into(),
    }];
    found.extend(model::parse(answer, &ex, "model:scripted/control").found);
    found.seed.entry("db.coupons".into()).or_insert_with(|| Seed { rows: vec![], complete: true });
    let p = propose::compile(found, &cat);
    let c = p.candidates.iter().find(|c| c.rule.id.as_str() == "candidate.db.coupons.uses.max").unwrap();
    let b = c.baseline.as_ref().expect("checked against the declared seed");
    assert_eq!((b.verdict, b.intent), (CheckVerdict::Violated, IntentLevel::CandidateRule));
    assert_eq!(c.rule.intent, IntentLevel::CandidateRule);
}
