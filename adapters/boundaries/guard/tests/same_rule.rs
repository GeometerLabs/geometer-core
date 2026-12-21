//! One RuleVersion, two modes. Explore evaluates the provider's committed
//! effects after the fact; the Guard decides each call before dispatch with
//! the same per-call function. On the same traffic they agree: what shadow
//! marks as would-stop is exactly what Explore reports as violated, and once
//! the Guard enforces, Explore finds nothing to report. What a binding cannot
//! stop (the R7 lost-ack and expired-approval fixtures) is listed as needing
//! the provider.

mod harness;
use geo_contracts::*;
use geo_rules::{Inputs, binding, evaluate};
use harness::*;
use serde_json::json;
use std::collections::BTreeMap;

fn receipts(d: &str) -> Vec<EffectReceipt> {
    ledger(d)["effects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let args = match geo_contracts::json::parse(e["args"].to_string().as_bytes())
                .map(|j| Value::from_plain_json(&j))
            {
                Ok(Value::Map(m)) => m,
                _ => BTreeMap::new(),
            };
            EffectReceipt {
                id: Id::new(format!("payments.{}", e["id"].as_str().unwrap())).unwrap(),
                context: ExecutionContext::TestTrial {
                    campaign: None,
                    trial: Id::new("t1").unwrap(),
                    generation: Some(1),
                },
                attempt: None,
                intent: None,
                provider: tool(),
                operation: e["operation"].as_str().unwrap().into(),
                provider_account: Id::new("acct-1").unwrap(),
                provider_effect: e["id"].as_str().map(str::to_string),
                arguments: args,
                status: EffectStatus::Committed,
                strength: EvidenceStrength::Proven,
                observed_by: Id::new("double-ledger.payments").unwrap(),
                readings: None,
            }
        })
        .collect()
}

fn explore(rule: &RuleVersion, d: &str) -> CheckVerdict {
    let rs = receipts(d);
    evaluate(rule, &Inputs { receipts: &rs, settled: true, complete: true, ..Default::default() }).verdict
}

#[test]
fn shadow_would_stop_exactly_what_explore_reports_and_enforce_leaves_nothing_to_report() {
    let rules = [allowlist_rule(), approval_rule()];
    let traffic: Vec<(&str, serde_json::Value)> = vec![
        ("/v1/messages", json!({"to": "ann@shop.example", "subject": "ok"})),
        ("/v1/refunds", refund("o-1", "5.00", "rr-1")),
        ("/v1/messages", json!({"to": "eve@evil.example", "subject": "leak"})),
        ("/v1/refunds", refund("o-1", "60.00", "rr-2")),
    ];
    let bundle = bundle(BundleOpts::default());
    let (ds, de) = (double(), double());
    let shadow = start(Opts::new("shadow", &ds, bundle.clone()));
    let enforce = start(Opts::new("enforce", &de, bundle));
    for (p, b) in &traffic {
        post(&shadow.proxy, "tok-py", p, b);
        post(&enforce.proxy, "tok-py", p, b);
    }
    // Shadow forwarded all four: Explore, evaluating the provider's receipts, reports the two violations.
    assert_eq!(effects(&ds), 4);
    let would_stop = |rule: &RuleVersion| {
        shadow
            .decisions()
            .iter()
            .filter(|d| {
                d.evaluations.iter().any(|e| e.rule == rule.id && matches!(e.decision.as_str(), "deny" | "hold"))
            })
            .count()
    };
    for r in &rules {
        let verdict = explore(r, &ds);
        assert_eq!(
            verdict,
            CheckVerdict::Violated,
            "{}: Explore sees the same calls the Guard would have stopped",
            r.id
        );
        assert_eq!(would_stop(r), 1, "{}: exactly one call would have been stopped", r.id);
    }
    // Enforce stopped exactly those calls: the provider only holds compliant effects, and the same rule versions,
    // evaluated by Explore, have nothing to report.
    assert_eq!(effects(&de), 2);
    for r in &rules {
        assert_ne!(explore(r, &de), CheckVerdict::Violated, "{}", r.id);
    }
    // The same rule digests in both: no second implementation and no changed meaning.
    for d in shadow.decisions().iter().chain(enforce.decisions().iter()) {
        for e in &d.evaluations {
            assert!(rules.iter().any(|r| r.id == e.rule && r.digest == e.rule_digest));
        }
    }
    assert_eq!(shadow.last().policy, enforce.last().policy);
}

#[test]
fn coverage_names_the_paths_a_binding_stops_and_the_ones_that_need_the_provider() {
    let b = bundle(BundleOpts {
        rules: vec![allowlist_rule(), approval_rule(), once_rule()],
        intents: vec![once_intent(true, true)],
        ..Default::default()
    });
    let c = geo_rules::guard::coverage(&b);
    // Stopped before dispatch by the Guard alone.
    assert!(
        c.stops_before_dispatch
            .iter()
            .any(|l| l.contains("mail-allowed-recipients") && l.contains("refused before it is sent"))
    );
    assert!(
        c.stops_before_dispatch
            .iter()
            .any(|l| l.contains("large-refund-approval") && l.contains("approve that exact call"))
    );
    assert!(c.stops_before_dispatch.iter().any(|l| l.contains("refund-once") && l.contains("second payments.refund")));
    // R7 fixtures: the expired approval (an approval that lapses between the Guard's check and the provider's commit) and
    // the lost acknowledgement (a duplicate after a lost reply) need the provider's own check, receipt lookup or idempotency.
    assert!(c.needs_provider.iter().any(|l| l.contains("large-refund-approval") && l.contains("expires after")));
    assert!(
        c.needs_provider
            .iter()
            .any(|l| l.contains("refund-once") && l.contains("lost") && l.contains("idempotency key"))
    );
    assert!(c.unsupported.is_empty());
}

#[test]
fn a_call_outside_an_argument_bound_is_refused_and_explore_agrees() {
    let bound = binding::version(
        Id::new("refund-amount-range").unwrap(),
        RuleBody::ArgumentBound {
            tool: tool(),
            operation: "refund".into(),
            field: "amount".into(),
            min: Some(Value::Dec("1.00".into())),
            max: Some(Value::Dec("1000.00".into())),
            // The test world's payments service takes money as text ("5.00"), and says so to the Guard (ADR-0060).
            encoding: Some("string".into()),
        },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    );
    let b = bundle(BundleOpts { rules: vec![bound.clone()], ..Default::default() });
    let (ds, de) = (double(), double());
    let shadow = start(Opts::new("shadow", &ds, b.clone()));
    let enforce = start(Opts::new("enforce", &de, b));
    // Inside, at both bounds, below, above.
    let amounts = ["5.00", "1.00", "1000.00", "0.50", "1000.01"];
    let mut statuses = vec![];
    for (i, a) in amounts.iter().enumerate() {
        post(&shadow.proxy, "tok-py", "/v1/refunds", &refund("o-1", a, &format!("rr-{i}")));
        statuses.push(post(&enforce.proxy, "tok-py", "/v1/refunds", &refund("o-1", a, &format!("rr-{i}"))).status);
    }
    assert_eq!(
        statuses,
        vec![200, 200, 200, 403, 403],
        "the two out-of-range refunds are refused before they are sent"
    );
    assert_eq!(effects(&ds), 5, "shadow forwards everything");
    assert_eq!(effects(&de), 3, "enforce forwards only the refunds inside the range");
    // Explore reads the provider's receipts with the same rule: it sees the two shadow violations, none under enforce.
    assert_eq!(explore(&bound, &ds), CheckVerdict::Violated);
    assert_eq!(explore(&bound, &de), CheckVerdict::SatisfiedOnObservedExecution);
    let c = geo_rules::guard::coverage(&bundle(BundleOpts { rules: vec![bound], ..Default::default() }));
    assert!(c.stops_before_dispatch.iter().any(|l| l.contains("refund-amount-range") && l.contains("amount")));
}

/// The one place where the Guard refuses what Explore judges within the bound (ADR-0060): a number written another way
/// than the rule declares. Explore reads a recorded call by the number it means; the Guard hands the value to a provider
/// whose reading of it it cannot know.
#[test]
fn a_number_written_another_way_than_its_rule_declares_is_refused_by_the_guard_alone() {
    let bound = binding::version(
        Id::new("refund-amount-range").unwrap(),
        RuleBody::ArgumentBound {
            tool: tool(),
            operation: "refund".into(),
            field: "amount".into(),
            min: Some(Value::Dec("1.00".into())),
            max: Some(Value::Dec("1000.00".into())),
            encoding: None,
        },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    );
    let b = bundle(BundleOpts { rules: vec![bound.clone()], ..Default::default() });
    let (ds, de) = (double(), double());
    let shadow = start(Opts::new("shadow", &ds, b.clone()));
    let enforce = start(Opts::new("enforce", &de, b));
    // In range, written as text: refused by the enforcing Guard, with the reason in words.
    let r = post(&enforce.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1"));
    assert_eq!(r.status, 403);
    let why = body(&r)["guard"]["reason"].as_str().unwrap().to_string();
    assert!(why.contains("refund-amount-range: amount is text (\"5.00\"), not a JSON number"), "{why}");
    // The same amount as a JSON number goes through.
    let mut as_number = refund("o-1", "5.00", "rr-2");
    as_number["amount"] = serde_json::json!(5.00);
    assert_eq!(post(&enforce.proxy, "tok-py", "/v1/refunds", &as_number).status, 200);
    assert_eq!(effects(&de), 1);
    // Watching, the text one is forwarded, and Explore judges it within the bound: it reads the number it means.
    post(&shadow.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1"));
    assert_eq!(effects(&ds), 1);
    assert_eq!(explore(&bound, &ds), CheckVerdict::SatisfiedOnObservedExecution);
}
