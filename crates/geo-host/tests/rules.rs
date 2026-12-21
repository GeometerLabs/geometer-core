//! Rule proposals and intent review on the owned fixtures, statically
//! (nothing is started): the rule set Explore runs for the R4 refund agents
//! is unchanged by the pipeline; the R5 store's schema and API yield typed
//! candidates; reviews are recorded per exact digest.

use geo_contracts::*;
use geo_host::Home;
use geo_host::rules::{self, Decision};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications").join(rel).canonicalize().unwrap()
}

fn spec(root: &std::path::Path) -> EnvironmentSpec {
    let graph = geo_discover::discover(root, &Default::default()).unwrap();
    geo_env::plan::plan_with_secrets(root, &graph).unwrap().spec
}

#[test]
fn explore_rules_for_the_refund_agents_are_unchanged() {
    let root = fixture("r4/refund-agent");
    let spec = spec(&root);
    let contracts: Vec<ToolContract> = spec.tools.iter().flat_map(|t| t.contracts.clone()).collect();
    let home = tempfile::tempdir().unwrap();
    let home = Home::open(home.path()).unwrap();
    let explore = rules::explore_rules(&home, &root, &spec).unwrap();
    let workload = geo_host::explore::load_rules(&root, &contracts).unwrap();
    assert_eq!(explore, workload, "Explore and workload runs see the same rules here");
    // The R4 set exactly: three declared rules, then the unused second account's template.
    let summary: Vec<(&str, IntentLevel, &str)> =
        explore.iter().map(|r| (r.id.as_str(), r.intent, r.provenance.as_str())).collect();
    assert_eq!(
        summary,
        vec![
            ("refund-at-most-once", IntentLevel::ApprovedRule, "declared in .geometer/rules.toml"),
            ("mail-to-customers-only", IntentLevel::ApprovedRule, "declared in .geometer/rules.toml"),
            ("large-refunds-need-approval", IntentLevel::ApprovedRule, "declared in .geometer/rules.toml"),
            (
                "candidate.payments-eu.refund.at-most-once",
                IntentLevel::CandidateRule,
                "template: at most one effect per declared intent key"
            ),
        ]
    );
    // The template's meaning is the one R4 recorded (same digest as before the pipeline).
    let before = geo_rules::binding::version(
        Id::new("candidate.payments-eu.refund.at-most-once").unwrap(),
        RuleBody::AtMostOnceEffect { tool: Id::new("payments-eu").unwrap(), operation: "refund".into() },
        vec![],
        BTreeMap::new(),
        IntentLevel::CandidateRule,
        "template: at most one effect per declared intent key",
    );
    assert_eq!(explore[3], before);
    assert!(rules::state_namespaces(&explore).is_empty(), "no observer state is read for tool-only rules");
    // The propose report still lists what was not proposable, which Explore does not.
    let p = rules::propose(&root, &spec).unwrap();
    assert!(
        p.proposals.rejections.iter().any(|r| r.subject == "mail.send" && r.detail.contains("no business identity"))
    );
    assert!(p.declared_problems.is_empty(), "{:?}", p.declared_problems);
}

#[test]
fn store_schema_api_and_tools_are_proposed_with_sources() {
    let root = fixture("r5/store");
    let spec = spec(&root);
    let p = rules::propose(&root, &spec).unwrap();
    assert_eq!(p.sources["sql:store-db"], vec!["db/store.sql".to_string()]);
    assert_eq!(p.sources["openapi"], vec!["api/openapi.json".to_string()]);
    let store = &p.catalog.stores["store-db"];
    assert!(store.state && store.history && store.engine == "postgres");
    let ids: Vec<&str> = p.proposals.candidates.iter().map(|c| c.rule.id.as_str()).collect();
    for want in [
        "candidate.store-db.stock.units.min",
        "candidate.store-db.orders.qty.min",
        "candidate.store-db.orders.qty.max",
        "candidate.store-db.refunds.unique.order_id+refund_request",
        "candidate.store-db.shipments.order_id.references.orders",
    ] {
        assert!(ids.contains(&want), "{want} not in {ids:?}");
    }
    // Workload runs (live_r5) keep exactly the declared rules here: the refund
    // template is covered and mail.send has no intent key.
    let contracts: Vec<ToolContract> = spec.tools.iter().flat_map(|t| t.contracts.clone()).collect();
    let workload: Vec<String> =
        geo_host::explore::load_rules(&root, &contracts).unwrap().iter().map(|r| r.id.to_string()).collect();
    assert_eq!(workload, vec!["refund-at-most-once", "mail-to-customers-only", "large-refunds-need-approval"]);
    // payments.refund is declared (refund-at-most-once): its template is covered, not re-run.
    let home = tempfile::tempdir().unwrap();
    let home = Home::open(home.path()).unwrap();
    let explore = rules::explore_rules(&home, &root, &spec).unwrap();
    assert!(!explore.iter().any(|r| r.id.as_str() == "candidate.payments.refund.at-most-once"));
    assert_eq!(explore.iter().filter(|r| r.intent == IntentLevel::ApprovedRule).count(), 3);
    assert!(explore.len() > 20);
    let ns = rules::state_namespaces(&explore);
    assert_eq!(ns, vec!["store-db.orders", "store-db.refunds", "store-db.shipments", "store-db.stock"]);
    let report = rules::report(Some(&home), &root, &p).unwrap();
    assert_eq!(report["counts"]["candidates"], p.proposals.candidates.len());
    assert_eq!(report["counts"]["declared_invalid"], 0);
    let units = report["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "candidate.store-db.stock.units.min")
        .unwrap();
    assert_eq!(units["sources"][0]["span"]["path"], "db/store.sql");
    assert_eq!(units["sources"][0]["enforced_by"], "store-db");
    assert_eq!(units["activation"], "candidate");
    assert_eq!(units["bindings"][0]["support"], "supported");
    assert_eq!(units["bindings"][1]["support"], "unsupported");
}

#[test]
fn reviews_are_recorded_per_exact_meaning_and_change_what_explore_gates() {
    let root = fixture("r5/store");
    let spec = spec(&root);
    let home = tempfile::tempdir().unwrap();
    let home = Home::open(home.path()).unwrap();
    let p = rules::propose(&root, &spec).unwrap();
    let rid = "candidate.store-db.orders.qty.max";
    let intent_of = |home: &Home| {
        rules::explore_rules(home, &root, &spec).unwrap().into_iter().find(|r| r.id.as_str() == rid).map(|r| r.intent)
    };
    assert_eq!(intent_of(&home), Some(IntentLevel::CandidateRule));
    // CI cannot be enabled before intent review; review is one exact digest.
    assert!(rules::review(&home, &p, rid, Decision::EnableCi, "dev-1", "").is_err());
    let r = rules::review(&home, &p, rid, Decision::Accept, "dev-1", "matches the API contract").unwrap();
    assert_eq!(
        (r["from"].as_str(), r["to"].as_str(), r["gates_ci"].as_bool()),
        (Some("candidate"), Some("intent_reviewed"), Some(false))
    );
    assert_eq!(intent_of(&home), Some(IntentLevel::CandidateRule), "intent review alone does not gate CI");
    assert!(rules::review(&home, &p, rid, Decision::Accept, "dev-1", "").is_err(), "already reviewed");
    let digest = p.proposals.candidates.iter().find(|c| c.rule.id.as_str() == rid).unwrap().rule.digest.clone();
    // By digest prefix as well as by id.
    let r = rules::review(&home, &p, &digest.hex()[..12], Decision::EnableCi, "dev-1", "").unwrap();
    assert_eq!(r["to"], "ci_enabled");
    assert_eq!(intent_of(&home), Some(IntentLevel::ApprovedRule), "a CI-enabled candidate's findings gate");
    let stored = home.store.get_kv(rules::NS_VERSIONS, digest.as_str()).unwrap().unwrap();
    assert_eq!(RuleVersion::decode(&stored).unwrap().digest, digest, "the reviewed meaning is kept");
    // A rejection withdraws it from Explore; propose still lists it with its reviews.
    let r = rules::review(&home, &p, rid, Decision::Reject, "dev-2", "partial orders exceed 5").unwrap();
    assert_eq!((r["to"].as_str(), r["rejected"].as_bool()), (Some("candidate"), Some(true)));
    assert_eq!(intent_of(&home), None);
    let report = rules::report(Some(&home), &root, &p).unwrap();
    let c = report["candidates"].as_array().unwrap().iter().find(|c| c["id"] == rid).unwrap();
    assert_eq!((c["rejected_in_review"].as_bool(), c["reviews"].as_array().unwrap().len()), (Some(true), 3));
    // Declared rules are not reviewed here; unknown and ambiguous selectors are refused.
    assert!(
        rules::review(&home, &p, "refund-at-most-once", Decision::Accept, "dev-1", "")
            .unwrap_err()
            .to_string()
            .contains("declared rule")
    );
    assert!(rules::review(&home, &p, "candidate.nope", Decision::Accept, "dev-1", "").is_err());
    assert!(rules::review(&home, &p, rid, Decision::Accept, "not a valid id", "").is_err());
}
