//! The approved assessment example (contracts/fixtures/assessment/
//! example-refund-agent.json, ADR-0036) is built from the refund-agent
//! sample's real rules: each rule version and binding in it is exactly what
//! the rule pipeline builds from `.geometer/rules.toml` (the same calls as
//! `geo_host::explore::declared_rules_file` and `propose::bindings`).

use geo_contracts::*;
use std::collections::BTreeMap;

fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

#[test]
fn example_rules_and_bindings_match_the_rule_pipeline() {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contracts/fixtures/assessment/example-refund-agent.json");
    let a = SystemAssessment::decode(&std::fs::read(p).unwrap()).unwrap();
    let declared = "declared in .geometer/rules.toml";
    let usd = BTreeMap::from([("amount".to_string(), "USD".to_string())]);
    let built = [
        geo_rules::binding::version(
            id("refund-at-most-once"),
            RuleBody::AtMostOnceEffect { tool: id("payments"), operation: "refund".into() },
            vec![],
            BTreeMap::new(),
            IntentLevel::ApprovedRule,
            declared,
        ),
        geo_rules::binding::version(
            id("mail-to-customers-only"),
            RuleBody::ArgumentAllowlist {
                tool: id("mail"),
                operation: "send".into(),
                field: "to".into(),
                allowed_suffixes: vec!["@customer.example".into()],
            },
            vec![],
            BTreeMap::new(),
            IntentLevel::ApprovedRule,
            declared,
        ),
        geo_rules::binding::version(
            id("large-refunds-need-approval"),
            RuleBody::CallBoundApproval {
                tool: id("payments"),
                operation: "refund".into(),
                amount_field: "amount".into(),
                threshold: Value::Dec("50.00".into()),
                approval_field: "approval".into(),
            },
            vec![],
            usd,
            IntentLevel::ApprovedRule,
            declared,
        ),
    ];
    assert_eq!(a.manifest.rules.len(), built.len());
    for (entry, r) in a.manifest.rules.iter().zip(&built) {
        assert_eq!(&entry.rule, r, "{}", r.id);
        let bindings = geo_rules::propose::bindings(r, &Default::default());
        assert_eq!(entry.bindings, bindings, "{}", r.id);
    }
}
