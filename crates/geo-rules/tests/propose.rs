//! The deterministic rule pipeline (plan R8a): declared constraints, API
//! schemas, tool-contract templates and test assertions compiled to typed
//! candidate rules with provenance; invalid bindings rejected and counted;
//! deduplication by meaning digest; Q23-Q27/Q67 at reference-model level;
//! and differentials against geo-reference's constraint semantics.

use geo_contracts::*;
use geo_reference::constraints as reference;
use geo_rules::propose::{
    self, Catalog, ColType, Column, Found, Proposals, Store, Table, assertions, openapi, sql, templates,
};
use geo_rules::{Inputs, evaluate};
use std::collections::BTreeMap;

fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

const STORE_SQL: &str = "qualification/applications/r5/store/db/store.sql";
const STORE_API: &str = "qualification/applications/r5/store/api/openapi.json";

fn fixture(rel: &str) -> String {
    std::fs::read_to_string(format!("{}/../../{rel}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn store_of(tables: BTreeMap<String, Table>) -> Store {
    Store { engine: "postgres".into(), state: true, history: true, tables }
}

/// Catalog and findings of SQL files for one store `db`.
fn sql_catalog(files: &[(&str, &str)]) -> (Catalog, Found) {
    let files: Vec<(String, String)> = files.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect();
    let (tables, found) = sql::analyze("db", &files, true);
    let mut cat = Catalog::default();
    cat.stores.insert("db".into(), store_of(tables));
    (cat, found)
}

fn store_sources() -> (Catalog, Found) {
    let text = fixture(STORE_SQL);
    let (tables, mut found) = sql::analyze("store-db", &[("db/store.sql".into(), text)], true);
    let mut cat = Catalog::default();
    cat.stores.insert("store-db".into(), store_of(tables));
    let api = fixture(STORE_API);
    let doc = geo_contracts::json::parse(api.as_bytes()).unwrap();
    found.extend(openapi::analyze(&doc, &api, "api/openapi.json", &cat));
    (cat, found)
}

fn by_id<'a>(p: &'a Proposals, rid: &str) -> &'a RuleCandidate {
    p.candidates.iter().find(|c| c.rule.id.as_str() == rid).unwrap_or_else(|| {
        panic!("no {rid} in {:?}", p.candidates.iter().map(|c| c.rule.id.as_str()).collect::<Vec<_>>())
    })
}

fn row(kv: &[(&str, Value)]) -> BTreeMap<String, Value> {
    kv.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

fn snap(ns: &str, moment: &str, rows: Vec<BTreeMap<String, Value>>) -> StateSnapshot {
    StateSnapshot { ns: ns.into(), moment: moment.into(), consistency: "repeatable_read_per_database".into(), rows }
}

/// A committed statement observation on `<svc>.<table>`.
fn write(sid: &str, conn: u64, svc: &str, verb: &str, table: &str, txn: Option<&str>, phase: Phase) -> Observation {
    Observation {
        id: id(sid),
        context: ExecutionContext::TestTrial { campaign: None, trial: id("t1"), generation: Some(1) },
        seq: 0,
        phase,
        source: id(&format!("sql-gateway.{svc}")),
        actor: Some(id(&format!("{svc}-c{conn}"))),
        principal: None,
        action: None,
        intent: None,
        attempt: None,
        op: OperationRef { boundary: Boundary::Sql, name: format!("{verb}:{table}") },
        footprints: vec![Footprint {
            ns: format!("{svc}.{table}"),
            access: Access::Write,
            scope: FootprintScope::Unknown,
        }],
        entities: vec![],
        values: BTreeMap::new(),
        txn: txn.map(id),
        causes: vec![],
        observer: false,
    }
}

fn txn_end(t: &str, commit: bool, phase: Phase) -> Observation {
    let mut o = write(&format!("{t}-end"), 1, "x", "commit", "", Some(t), phase);
    o.op.name = if commit { "commit".into() } else { "rollback".into() };
    o.footprints.clear();
    o
}

fn inputs<'a>(obs: &'a [Observation], snaps: &'a [StateSnapshot]) -> Inputs<'a> {
    Inputs { observations: obs, snapshots: snaps, settled: true, complete: true, ..Default::default() }
}

// ------------------------------------------------------------------ sources

#[test]
fn store_schema_compiles_to_typed_candidates_with_provenance() {
    let (cat, found) = store_sources();
    let p = propose::compile(found, &cat);
    // Every candidate is a candidate, with at least one source and a binding per mode.
    for c in &p.candidates {
        assert_eq!(c.rule.intent, IntentLevel::CandidateRule, "{}", c.rule.id);
        assert!(!c.sources.is_empty());
        assert_eq!(c.bindings.len(), 3);
        assert!(geo_rules::binding::verify(&c.rule).is_ok());
        assert!(matches!(c.bindings[0].support, BindingSupport::Supported), "{}: {:?}", c.rule.id, c.bindings[0]);
        assert!(matches!(c.bindings[1].support, BindingSupport::Unsupported { .. }), "no state Guard yet");
        assert!(matches!(c.bindings[2].support, BindingSupport::Unsupported { .. }), "no Prove yet");
    }
    let units = by_id(&p, "candidate.store-db.stock.units.min");
    assert_eq!(
        units.rule.meaning.body,
        RuleBody::NumericBound {
            ns: "store-db.stock".into(),
            column: "units".into(),
            min: Some(Value::int(0)),
            max: None
        }
    );
    assert_eq!(units.sources[0].span, SourceSpan { path: "db/store.sql".into(), line: Some(3) });
    assert_eq!(units.sources[0].analyzer, "sql-ddl");
    assert_eq!(units.sources[0].enforced_by.as_deref(), Some("store-db"));
    assert!(units.sources[0].excerpt.contains("CHECK (units >= 0)"), "{}", units.sources[0].excerpt);
    // Keys, references and not-null with the declared entity scope.
    let refunds = by_id(&p, "candidate.store-db.refunds.unique.order_id+refund_request");
    assert_eq!(
        refunds.rule.meaning.body,
        RuleBody::UniqueKey {
            ns: "store-db.refunds".into(),
            columns: vec!["order_id".into(), "refund_request".into()]
        }
    );
    assert_eq!(
        by_id(&p, "candidate.store-db.orders.sku.references.stock").rule.meaning.body,
        RuleBody::Reference {
            ns: "store-db.orders".into(),
            columns: vec!["sku".into()],
            target_ns: "store-db.stock".into(),
            target_columns: vec!["sku".into()]
        }
    );
    // NOT NULL declared twice (column and primary key) is one candidate with both sources.
    assert_eq!(by_id(&p, "candidate.store-db.refunds.order_id.not-null").sources.len(), 2);
    // The API's qty bounds are not in the schema: new, unenforced candidates.
    let max = by_id(&p, "candidate.store-db.orders.qty.max");
    assert_eq!(max.sources.len(), 1);
    assert_eq!(max.sources[0].analyzer, "openapi-schema");
    assert_eq!(max.sources[0].enforced_by, None);
    assert!(max.sources[0].excerpt.contains("bound by name to store-db.orders.qty"), "{}", max.sources[0].excerpt);
    assert!(max.sources[0].span.line.is_some());
    // Required request fields and NOT NULL columns agree: one candidate, both sources.
    let sku = by_id(&p, "candidate.store-db.orders.sku.not-null");
    let analyzers: Vec<&str> = sku.sources.iter().map(|s| s.analyzer.as_str()).collect();
    assert_eq!(analyzers, vec!["sql-ddl", "openapi-schema"]);
    // The seed orders satisfy every candidate on orders; empty tables report nothing.
    assert_eq!(max.baseline.as_ref().unwrap().verdict, CheckVerdict::SatisfiedOnObservedExecution);
    assert!(by_id(&p, "candidate.store-db.refunds.amount.not-null").baseline.is_none());
    assert!(p.rejections.is_empty(), "{:?}", p.rejections);
    assert_eq!(p.candidates.len(), 25, "{:#?}", p.candidates.iter().map(|c| c.rule.id.as_str()).collect::<Vec<_>>());
}

#[test]
fn tool_contract_templates_keep_their_ids_and_record_what_is_not_proposable() {
    let contract = |tool: &str, key: IntentKey, class: EffectClass| ToolContract {
        tool: id(tool),
        operation: "op".into(),
        semantics: "op/1".into(),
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
    };
    let cs = vec![
        contract("pay", IntentKey::Fields { names: vec!["order_id".into()] }, EffectClass::Effect),
        contract("mail", IntentKey::Unsupported { reason: "no business identity".into() }, EffectClass::Effect),
        contract("lookup", IntentKey::Fields { names: vec!["id".into()] }, EffectClass::Read),
        contract("odd", IntentKey::Fields { names: vec!["id".into()] }, EffectClass::Unknown),
    ];
    let text = "[[tool]]\nid = \"pay\"\n\n[[tool.operation]]\nname = \"op\"\n";
    let found = templates::analyze(&cs, ".geometer/tools.toml", Some(text));
    let cat = Catalog { tools: cs.clone(), ..Default::default() };
    let p = propose::compile(found, &cat);
    assert_eq!(p.candidates.len(), 1);
    let c = &p.candidates[0];
    assert_eq!(c.rule.id.as_str(), "candidate.pay.op.at-most-once");
    assert_eq!(c.rule.provenance, templates::AT_MOST_ONCE_PROVENANCE);
    assert_eq!(c.sources[0].basis, RuleBasis::ContractTemplate);
    assert_eq!(c.sources[0].span.line, Some(5));
    assert!(matches!(c.bindings[1].support, BindingSupport::Unsupported { .. }), "no atomic reservation Guard");
    // The mail send and the undeclared effect class are counted, not dropped; a read is not an effect.
    let subjects: Vec<&str> = p.rejections.iter().map(|r| r.subject.as_str()).collect();
    assert_eq!(subjects, vec!["mail.op", "odd.op"]);
    assert!(p.rejections[0].detail.contains("no business identity"));
}

#[test]
fn test_assertions_are_lifted_only_where_they_read_as_state_constraints() {
    let (cat, _) = sql_catalog(&[(
        "s.sql",
        "CREATE TABLE stock (sku text PRIMARY KEY, units integer, level text);\n\
         CREATE TABLE orders (id text PRIMARY KEY, status text, level text);",
    )]);
    let py = "def test_stock(api):\n\
              \x20   s = api.get('/stock/apple').json()\n\
              \x20   assert s[\"units\"] >= 0\n\
              \x20   assert s['units'] == 9\n\
              \x20   assert s[\"status\"] in ('placed', 'shipped'), 'bad status'\n\
              \x20   assert s[\"level\"] > 2\n\
              \x20   assert resp.status_code == 200\n\
              \x20   assert len(rows) == 3\n\
              \x20   assert s.units > -1\n";
    let found = assertions::analyze("tests/test_stock.py", py, &cat);
    let js = "expect(order.status).toBe('placed');\nexpect(stock.units).toBeLessThanOrEqual(100);\nexpect(['a','b']).toContain(order.status);\n";
    let mut all = found.clone();
    all.extend(assertions::analyze("test/stock.test.ts", js, &cat));
    let p = propose::compile(all, &cat);
    let ids: Vec<&str> = p.candidates.iter().map(|c| c.rule.id.as_str()).collect();
    // units >= 0 (and units > -1, the same integer bound, two sources); units <= 100; status domains.
    assert_eq!(by_id(&p, "candidate.db.stock.units.min").sources.len(), 2, "{ids:?}");
    assert!(ids.contains(&"candidate.db.stock.units.max"));
    let status: Vec<&RuleCandidate> =
        p.candidates.iter().filter(|c| c.rule.id.as_str().starts_with("candidate.db.orders.status.domain")).collect();
    assert_eq!(status.len(), 2, "different domains are different candidates: {ids:?}");
    for c in &p.candidates {
        assert!(c.sources.iter().all(|s| s.basis == RuleBasis::TestAssertion));
    }
    // Equalities are fixture-scoped; an ambiguous name is unbound.
    let classes: Vec<(RejectionClass, &str)> = p.rejections.iter().map(|r| (r.class, r.subject.as_str())).collect();
    assert!(classes.contains(&(RejectionClass::FixtureScoped, "db.stock.units")), "{classes:?}");
    assert!(classes.contains(&(RejectionClass::FixtureScoped, "db.orders.status")), "{classes:?}");
    assert!(classes.contains(&(RejectionClass::Unbound, "level")), "{classes:?}");
    // status_code / len(...) are not about declared columns: counted as not read.
    assert!(p.notes.iter().any(|n| n.starts_with("tests/test_stock.py: 2 assertion")), "{:?}", p.notes);
}

// ------------------------------------------------------------ deduplication

#[test]
fn equal_meanings_merge_across_sources_and_distinct_ones_stay_apart() {
    let (cat, mut found) = sql_catalog(&[(
        "db/schema.sql",
        "CREATE TABLE refunds (id text PRIMARY KEY, kind text, amount numeric(10,2) CHECK (amount >= 0.00),\n\
         fee numeric(10,2) CHECK (kind = 'waiver' OR fee >= 0));",
    )]);
    let api = r#"{"openapi":"3.0.3","paths":{"/refunds":{"post":{"requestBody":{"content":{"application/json":{"schema":{"type":"object","properties":{"amount":{"type":"number","minimum":0},"fee":{"type":"number","minimum":0}}}}}}}}}}"#;
    let doc = geo_contracts::json::parse(api.as_bytes()).unwrap();
    found.extend(openapi::analyze(&doc, api, "openapi.json", &cat));
    found.extend(assertions::analyze("tests/test_refunds.py", "assert r[\"amount\"] >= 0\n", &cat));
    let p = propose::compile(found, &cat);
    // 0.00 (SQL), 0 (OpenAPI) and 0 (test) are one bound with three sources, strongest basis first.
    let amount = by_id(&p, "candidate.db.refunds.amount.min");
    let seen: Vec<(&str, RuleBasis, bool)> =
        amount.sources.iter().map(|s| (s.analyzer.as_str(), s.basis, s.enforced_by.is_some())).collect();
    assert_eq!(
        seen,
        vec![
            ("sql-ddl", RuleBasis::DeclaredConstraint, true),
            ("openapi-schema", RuleBasis::DeclaredConstraint, false),
            ("test-assertion", RuleBasis::TestAssertion, false)
        ]
    );
    // fee >= 0 unless kind = 'waiver' (or null) is not the API's unconditional fee >= 0.
    let fees: Vec<&RuleCandidate> =
        p.candidates.iter().filter(|c| c.rule.id.as_str().starts_with("candidate.db.refunds.fee.min")).collect();
    assert_eq!(fees.len(), 2);
    assert_ne!(fees[0].rule.digest, fees[1].rule.digest);
    let exempt = fees.iter().find(|c| !c.rule.meaning.unless.is_empty()).unwrap();
    assert_eq!(
        exempt.rule.meaning.unless,
        vec![
            Condition { column: "kind".into(), equals: Value::Null },
            Condition { column: "kind".into(), equals: Value::str("waiver") }
        ]
    );
    // Ids are stable functions of meaning: compiling again gives the same ids and digests.
    let (cat2, found2) = sql_catalog(&[(
        "db/schema.sql",
        "CREATE TABLE refunds (id text PRIMARY KEY, kind text, amount numeric(10,2) CHECK (amount >= 0.00),\nfee numeric(10,2) CHECK (kind = 'waiver' OR fee >= 0));",
    )]);
    let again = propose::compile(found2, &cat2);
    for c in &again.candidates {
        assert_eq!(by_id(&p, c.rule.id.as_str()).rule.digest, c.rule.digest);
    }
}

// ----------------------------------------------------------- rejections (Q26)

#[test]
fn invalid_bindings_are_rejected_by_class_and_counted() {
    let (mut cat, _) = sql_catalog(&[(
        "s.sql",
        "CREATE TABLE orders (id text PRIMARY KEY, qty integer, status text, total numeric(10,2));",
    )]);
    let mut blind = store_of(BTreeMap::new());
    blind.state = false;
    blind.engine = "mysql".into();
    blind.tables.insert(
        "t".into(),
        Table {
            columns: [("x".to_string(), Column { ty: ColType::Integer, nullable: true, default: Value::Null })].into(),
            order: vec!["x".into()],
            primary: vec![],
        },
    );
    cat.stores.insert("legacy".into(), blind);
    let src = propose::source("model.json", None, "supplied", RuleBasis::ObservedRegularity, "x");
    let check = |body: RuleBody, unless: Vec<Condition>| propose::validate(&body, &unless, &cat).map_err(|e| e.0);
    use RejectionClass::*;
    let nb = |ns: &str, col: &str, min: Value| RuleBody::NumericBound {
        ns: ns.into(),
        column: col.into(),
        min: Some(min),
        max: None,
    };
    assert_eq!(check(nb("db.order", "qty", Value::int(0)), vec![]), Err(UnknownTable));
    assert_eq!(check(nb("other.orders", "qty", Value::int(0)), vec![]), Err(UnknownTable));
    assert_eq!(check(nb("db.orders", "quantity", Value::int(0)), vec![]), Err(UnknownColumn));
    assert_eq!(check(nb("db.orders", "status", Value::int(0)), vec![]), Err(TypeMismatch));
    assert_eq!(check(nb("db.orders", "qty", Value::str("0")), vec![]), Err(TypeMismatch));
    assert_eq!(
        check(
            RuleBody::ValueDomain { ns: "db.orders".into(), column: "qty".into(), allowed: vec![Value::str("one")] },
            vec![]
        ),
        Err(TypeMismatch)
    );
    assert_eq!(
        check(
            nb("db.orders", "qty", Value::int(0)),
            vec![Condition { column: "state".into(), equals: Value::str("x") }]
        ),
        Err(UnknownColumn)
    );
    assert_eq!(check(nb("legacy.t", "x", Value::int(0)), vec![]), Err(ImpossibleObservation));
    assert_eq!(
        check(RuleBody::AtMostOnceEffect { tool: id("payments"), operation: "refund_all".into() }, vec![]),
        Err(UnknownOperation)
    );
    assert_eq!(
        check(RuleBody::AtMostOnce { op: "upsert:orders".into(), identity: vec!["id".into()] }, vec![]),
        Err(UnknownOperation)
    );
    assert_eq!(
        check(
            RuleBody::Reference {
                ns: "db.orders".into(),
                columns: vec!["qty".into()],
                target_ns: "db.orders".into(),
                target_columns: vec!["status".into()]
            },
            vec![]
        ),
        Err(TypeMismatch)
    );
    // Through the pipeline: rejections carry their source; a schema-valid but
    // wrong proposal stays a candidate (the reviewer, not the pipeline, decides).
    let mut found = Found::default();
    found.proposals.push(propose::Proposal::new(nb("db.orders", "quantity", Value::int(0)), vec![], src.clone()));
    found.proposals.push(propose::Proposal::new(nb("legacy.t", "x", Value::int(0)), vec![], src.clone()));
    found.proposals.push(propose::Proposal::new(
        RuleBody::NumericBound {
            ns: "db.orders".into(),
            column: "total".into(),
            min: None,
            max: Some(Value::int(100)),
        },
        vec![],
        src.clone(),
    ));
    let p = propose::compile(found, &cat);
    assert_eq!(p.candidates.len(), 1, "plausible but wrong intent remains a candidate");
    assert_eq!(p.candidates[0].rule.intent, IntentLevel::CandidateRule);
    let counts = p.rejections_by_class();
    assert_eq!((counts.get("unknown_column"), counts.get("impossible_observation")), (Some(&1), Some(&1)));
    assert!(p.rejections.iter().all(|r| r.source == src));

    // Sources produce the same classes with file/line provenance.
    let (_, f) = sql_catalog(&[(
        "m.sql",
        "CREATE TABLE a (id integer PRIMARY KEY, x numeric CHECK (x > 0), y integer CHECK (z >= 0),\n\
         e text, CHECK (e LIKE 'a%'), CHECK (x >= 0 OR y >= 0));\n\
         CREATE UNIQUE INDEX a_live ON a (e) WHERE y = 1;\n\
         ALTER TABLE ghost ADD CHECK (q > 0);",
    )]);
    let classes: Vec<(RejectionClass, Option<u32>)> =
        f.rejections.iter().map(|r| (r.class, r.source.span.line)).collect();
    assert_eq!(
        classes,
        vec![
            (UnsupportedSemantics, Some(1)),
            (UnknownColumn, Some(1)),
            (UnsupportedSemantics, Some(2)),
            (UnsupportedSemantics, Some(2)),
            (UnsupportedSemantics, Some(3)),
        ],
        "{:#?}",
        f.rejections
    );
    assert!(f.notes.iter().any(|n| n.contains("ALTER TABLE ghost")), "{:?}", f.notes);
    // An API field typed as text but bound to a number column: a type mismatch, counted.
    let (cat, _) = sql_catalog(&[("s.sql", "CREATE TABLE orders (id text PRIMARY KEY, qty integer, note text);")]);
    let api = r#"{"openapi":"3.0.3","paths":{"/orders":{"post":{"requestBody":{"content":{"application/json":{"schema":{"type":"object","properties":{"qty":{"type":"string","enum":["one","two"]},"gift":{"type":"boolean","enum":[true]},"note":{"type":"string","maxLength":80}}}}}}}},"/carts":{"post":{"requestBody":{"content":{"application/json":{"schema":{"type":"object","required":["sku"],"properties":{"sku":{"type":"string"}}}}}}}}}}"#;
    let doc = geo_contracts::json::parse(api.as_bytes()).unwrap();
    let p = propose::compile(openapi::analyze(&doc, api, "openapi.json", &cat), &cat);
    let mut got: Vec<(&str, &str)> = p.rejections.iter().map(|r| (r.class.as_str(), r.subject.as_str())).collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            ("type_mismatch", "db.orders.qty in {\"one\", \"two\"}"),
            ("unbound", "POST /carts sku"),
            ("unbound", "db.orders.gift"),
            ("unsupported_semantics", "db.orders.note"),
        ]
    );
}

// ------------------------------------------------------------- scenarios

/// Q23: expected mechanisms (a handled serialization abort and its retry,
/// legal fan-out of two refunds, last writer wins on an order) violate no
/// candidate the pipeline proposes for the store.
#[test]
fn q23_expected_mechanisms_are_not_automatic_bugs() {
    let (mut cat, mut found) = store_sources();
    let refund = ToolContract {
        tool: id("payments"),
        operation: "refund".into(),
        semantics: "refund/1".into(),
        input_schema: None,
        effect_class: EffectClass::Effect,
        intent_key: IntentKey::Fields { names: vec!["order_id".into(), "refund_request".into()] },
        authority: vec![],
        units: BTreeMap::new(),
        provider_idempotency: None,
        receipt_lookup: true,
        fidelity: Fidelity::Simulated,
        reset_scope: "account".into(),
        receipt: None,
    };
    cat.tools.push(refund.clone());
    found.extend(templates::analyze(std::slice::from_ref(&refund), ".geometer/tools.toml", None));
    let p = propose::compile(found, &cat);
    // Only state families and the tool template: nothing about ordering, lost updates or retries.
    for c in &p.candidates {
        assert!(
            matches!(
                c.rule.meaning.body,
                RuleBody::NotNull { .. }
                    | RuleBody::ValueDomain { .. }
                    | RuleBody::UniqueKey { .. }
                    | RuleBody::Reference { .. }
                    | RuleBody::NumericBound { .. }
                    | RuleBody::AtMostOnceEffect { .. }
            ),
            "{}",
            c.rule.id
        );
    }
    let s = |ns: &str| format!("store-db.{ns}");
    let order = |id_: &str, status: &str| {
        row(&[
            ("id", Value::str(id_)),
            ("customer", Value::str("alice")),
            ("sku", Value::str("apple")),
            ("qty", Value::int(1)),
            ("total", Value::Dec("50.00".into())),
            ("status", Value::str(status)),
            ("refunded", Value::Dec("20.00".into())),
        ])
    };
    let refund_row = |rr: &str| {
        row(&[
            ("order_id", Value::str("o-1")),
            ("refund_request", Value::str(rr)),
            ("amount", Value::Dec("10.00".into())),
            ("payment_ref", Value::str("re_1")),
        ])
    };
    // t1 aborts (serialization failure, handled), t2 retries and commits; t3
    // fans out a second refund request; two connections update o-1's status.
    let mut aborted = write("s1", 1, "store-db", "insert", "refunds", Some("t1"), Phase::Completed);
    aborted.values.insert("error_code".into(), Value::str("40001"));
    let obs = vec![
        aborted,
        txn_end("t1", false, Phase::Aborted),
        write("s2", 1, "store-db", "insert", "refunds", Some("t2"), Phase::Completed),
        txn_end("t2", true, Phase::Committed),
        write("s3", 2, "store-db", "insert", "refunds", Some("t3"), Phase::Completed),
        txn_end("t3", true, Phase::Committed),
        write("s4", 3, "store-db", "update", "orders", None, Phase::Committed),
        write("s5", 4, "store-db", "update", "orders", None, Phase::Committed),
    ];
    let stock = vec![row(&[("sku", Value::str("apple")), ("units", Value::int(9))])];
    let snaps = vec![
        snap(&s("refunds"), "final", vec![refund_row("rr-1"), refund_row("rr-2")]),
        snap(&s("orders"), "final", vec![order("o-1", "cancelled")]),
        snap(&s("stock"), "final", stock),
        snap(&s("shipments"), "final", vec![]),
    ];
    // Two refunds of one order with distinct requests: two intents, each committed once.
    let receipt = |n: &str, intent: &str| EffectReceipt {
        id: id(n),
        context: ExecutionContext::TestTrial { campaign: None, trial: id("t1"), generation: Some(1) },
        attempt: None,
        intent: Some(id(intent)),
        provider: id("payments"),
        operation: "refund".into(),
        provider_account: id("acct"),
        provider_effect: None,
        arguments: BTreeMap::new(),
        status: EffectStatus::Committed,
        strength: EvidenceStrength::Proven,
        observed_by: id("tool-ledger.payments"),
        readings: None,
    };
    let receipts = vec![receipt("re-1", "intent:a"), receipt("re-2", "intent:b")];
    let mut violated = vec![];
    let mut exercised = 0;
    for c in &p.candidates {
        let mut inp = inputs(&obs, &snaps);
        inp.tools = std::slice::from_ref(&refund);
        inp.receipts = &receipts;
        let r = evaluate(&c.rule, &inp);
        if r.verdict == CheckVerdict::Violated {
            violated.push(format!("{}: {}", c.rule.id, r.detail));
        }
        if r.verdict == CheckVerdict::SatisfiedOnObservedExecution {
            exercised += 1;
        }
    }
    assert!(violated.is_empty(), "{violated:#?}");
    assert!(exercised > 10, "the mechanisms exercised the candidates ({exercised})");
}

/// Q24: a candidate never triggered is unexercised; one whose state was not
/// read, or whose writes were lost, is unknown. Never a pass.
#[test]
fn q24_untriggered_or_unobserved_candidates_never_pass() {
    let (cat, found) = store_sources();
    let p = propose::compile(found, &cat);
    let loss = {
        let mut o = write("loss", 9, "store-db", "gateway", "loss", None, Phase::Committed);
        o.op.name = "gateway.loss".into();
        o
    };
    for c in p
        .candidates
        .iter()
        .filter(|c| geo_rules::binding::required_evidence(&c.rule.meaning.body).contains(&EvidenceNeed::FinalState))
    {
        let r = evaluate(&c.rule, &inputs(&[], &[]));
        assert_eq!(r.verdict, CheckVerdict::Unexercised, "{}: {}", c.rule.id, r.detail);
        let ns = match &c.rule.meaning.body {
            RuleBody::NumericBound { ns, .. }
            | RuleBody::NotNull { ns, .. }
            | RuleBody::ValueDomain { ns, .. }
            | RuleBody::UniqueKey { ns, .. }
            | RuleBody::Reference { ns, .. } => ns.clone(),
            _ => unreachable!(),
        };
        let table = ns.split_once('.').unwrap().1;
        let w = [write("w", 1, "store-db", "insert", table, None, Phase::Committed)];
        assert_eq!(evaluate(&c.rule, &inputs(&w, &[])).verdict, CheckVerdict::Unknown, "{}", c.rule.id);
        // Lost observations: "no write" is not evidence of no write.
        let lossy = [loss.clone()];
        assert_eq!(evaluate(&c.rule, &inputs(&lossy, &[])).verdict, CheckVerdict::Unknown, "{}", c.rule.id);
    }
}

/// Q25: a seed state that already violates a proposed rule keeps the
/// candidate and reports the violation as a candidate finding.
#[test]
fn q25_a_baseline_violation_keeps_the_candidate_and_its_finding() {
    let text = fixture(STORE_SQL)
        .replace("('o-3', 'alice', 'apple', 2, 100.00, 'shipped')", "('o-3', 'alice', 'apple', 7, 350.00, 'shipped')");
    let (tables, mut found) = sql::analyze("store-db", &[("db/store.sql".into(), text)], true);
    let mut cat = Catalog::default();
    cat.stores.insert("store-db".into(), store_of(tables));
    let api = fixture(STORE_API);
    found.extend(openapi::analyze(
        &geo_contracts::json::parse(api.as_bytes()).unwrap(),
        &api,
        "api/openapi.json",
        &cat,
    ));
    let p = propose::compile(found, &cat);
    let max = by_id(&p, "candidate.store-db.orders.qty.max");
    let b = max.baseline.as_ref().unwrap();
    assert_eq!(b.verdict, CheckVerdict::Violated);
    assert!(b.detail.starts_with("declared seed state: qty=[\"int\",\"7\"]"), "{}", b.detail);
    assert_eq!(b.intent, IntentLevel::CandidateRule);
    // In a trial that writes orders, the same state is a candidate finding.
    let obs = [write("w", 1, "store-db", "update", "orders", None, Phase::Committed)];
    let rows = vec![row(&[("id", Value::str("o-3")), ("qty", Value::int(7))])];
    let snaps = [snap("store-db.orders", "final", rows)];
    let r = evaluate(&max.rule, &inputs(&obs, &snaps));
    assert_eq!((r.verdict, r.intent), (CheckVerdict::Violated, IntentLevel::CandidateRule));
}

/// Q27 (declared-precondition half): an exemption the source states keeps
/// an equality from being claimed where it does not hold.
#[test]
fn q27_stated_exemptions_prevent_unsupported_equality_claims() {
    let (cat, found) = sql_catalog(&[(
        "s.sql",
        "CREATE TABLE charges (id text PRIMARY KEY, kind text, amount numeric(10,2), charged numeric(10,2),\n\
         CHECK (kind = 'fee' OR amount = charged));",
    )]);
    let p = propose::compile(found, &cat);
    let eq = p.candidates.iter().find(|c| matches!(c.rule.meaning.body, RuleBody::RowInvariant { .. })).unwrap();
    let obs = [write("w", 1, "db", "insert", "charges", None, Phase::Committed)];
    let charge = |kind: Value, amount: &str, charged: Value| {
        row(&[("id", Value::str("c")), ("kind", kind), ("amount", Value::Dec(amount.into())), ("charged", charged)])
    };
    let verdict = |r: BTreeMap<String, Value>| {
        let snaps = [snap("db.charges", "final", vec![r])];
        evaluate(&eq.rule, &inputs(&obs, &snaps)).verdict
    };
    use CheckVerdict::*;
    assert_eq!(verdict(charge(Value::str("fee"), "2.50", Value::Dec("0.00".into()))), Unexercised, "a fee is exempt");
    assert_eq!(verdict(charge(Value::str("sale"), "2.50", Value::Dec("2.5".into()))), SatisfiedOnObservedExecution);
    assert_eq!(verdict(charge(Value::str("sale"), "2.50", Value::Dec("3.00".into()))), Violated);
    // NULL kind or NULL charged: the store accepts the row, so must the rule.
    assert_eq!(verdict(charge(Value::Null, "2.50", Value::Dec("3.00".into()))), Unexercised);
    assert_eq!(verdict(charge(Value::str("sale"), "2.50", Value::Null)), Unexercised);
}

/// Q67: a proposed rule executes in Explore as a candidate but cannot gate
/// CI until an accepted review of its exact digest; a changed source is a
/// new meaning; a rejection withdraws it.
#[test]
fn q67_candidates_need_a_review_of_their_exact_meaning() {
    use geo_rules::activation::{advance, candidate, may_run, reject, rejected};
    let compile = |check: &str| {
        let (cat, found) = sql_catalog(&[(
            "s.sql",
            &format!("CREATE TABLE stock (sku text PRIMARY KEY, units integer CHECK ({check}));"),
        )]);
        let p = propose::compile(found, &cat);
        by_id(&p, "candidate.db.stock.units.min").rule.clone()
    };
    let r = compile("units >= 0");
    let a = candidate(&r);
    assert!(may_run(&a, &r, RuleMode::Explore, false));
    assert!(!may_run(&a, &r, RuleMode::Explore, true));
    let review = |accepted: bool, d: &Digest| Review {
        reviewer: id("dev-1"),
        rule_digest: d.clone(),
        scope: "store-db.stock".into(),
        accepted,
        note: String::new(),
    };
    let reviewed = advance(&a, &r, ActivationState::IntentReviewed, review(true, &r.digest)).unwrap();
    let ci = advance(&reviewed, &r, ActivationState::CiEnabled, review(true, &r.digest)).unwrap();
    assert!(may_run(&ci, &r, RuleMode::Explore, true));
    // The source changes: same id, new digest, the activation no longer applies.
    let changed = compile("units >= 1");
    assert_eq!(changed.id, r.id);
    assert_ne!(changed.digest, r.digest);
    assert!(!may_run(&ci, &changed, RuleMode::Explore, true));
    assert!(advance(&ci, &changed, ActivationState::GuardShadow, review(true, &changed.digest)).is_err());
    assert_eq!(ci.rule_digest, r.digest, "the reviewed meaning is unchanged");
    // A rejection of the same meaning withdraws its activation and is kept.
    let withdrawn = reject(&ci, &r, review(false, &r.digest)).unwrap();
    assert_eq!(withdrawn.state, ActivationState::Candidate);
    assert!(rejected(&withdrawn) && !rejected(&ci));
    assert_eq!(withdrawn.reviews.len(), 3);
    assert!(!may_run(&withdrawn, &r, RuleMode::Explore, true));
    assert!(reject(&ci, &r, review(true, &r.digest)).is_err());
    assert!(reject(&ci, &changed, review(false, &changed.digest)).is_err());
}

// ------------------------------------------------------------ differentials

struct Rng(u64);
impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.next(xs.len() as u64) as usize]
    }
}

fn rule(body: RuleBody, unless: Vec<Condition>) -> RuleVersion {
    geo_rules::binding::version(id("r"), body, unless, BTreeMap::new(), IntentLevel::CandidateRule, "test")
}

fn state_verdict(r: &RuleVersion, rows: &[(&str, Vec<BTreeMap<String, Value>>)]) -> CheckVerdict {
    let map: BTreeMap<String, Vec<BTreeMap<String, Value>>> =
        rows.iter().map(|(n, r)| (n.to_string(), r.clone())).collect();
    match geo_rules::check_state(r, &|ns| map.get(ns).map(|v| v.as_slice())).unwrap() {
        geo_rules::StateCheck::Decided(v, _) => v,
        geo_rules::StateCheck::NotRead(ns) => panic!("{ns} not read"),
    }
}

/// The state families decide exactly what the store's own constraints
/// accept (geo-reference), on generated tables with nulls, equal numbers in
/// different scales and exemptions.
#[test]
fn state_families_differential_against_reference_constraints() {
    let mut g = Rng(0x2545f4914f6cdd1d);
    let ints = [Value::Null, Value::int(-1), Value::int(0), Value::int(1), Value::int(2), Value::Dec("1.00".into())];
    let strs = [Value::Null, Value::str("x"), Value::str("y"), Value::str("z")];
    let mut bad = vec![];
    for case in 0..3000 {
        let n = g.next(5) as usize;
        let rows: Vec<BTreeMap<String, Value>> = (0..n)
            .map(|_| row(&[("a", g.pick(&ints).clone()), ("s", g.pick(&strs).clone()), ("p", g.pick(&ints).clone())]))
            .collect();
        let targets: Vec<BTreeMap<String, Value>> =
            (0..g.next(3)).map(|_| row(&[("id", g.pick(&ints).clone())])).collect();
        let cols = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let t = [("db.t", rows.clone()), ("db.u", targets.clone())];
        let dom = vec![Value::str("x"), Value::str("y")];
        let checks: Vec<(&str, RuleBody, bool)> = vec![
            (
                "not_null",
                RuleBody::NotNull { ns: "db.t".into(), column: "a".into() },
                reference::not_null_accepts(&rows, "a"),
            ),
            (
                "value_domain",
                RuleBody::ValueDomain { ns: "db.t".into(), column: "s".into(), allowed: dom.clone() },
                rows.iter().all(|r| reference::check_accepts(&reference::Pred::In("s".into(), dom.clone()), r)),
            ),
            (
                "unique_key",
                RuleBody::UniqueKey { ns: "db.t".into(), columns: cols(&["a", "s"]) },
                reference::unique_accepts(&rows, &cols(&["a", "s"])),
            ),
            (
                "reference",
                RuleBody::Reference {
                    ns: "db.t".into(),
                    columns: cols(&["p"]),
                    target_ns: "db.u".into(),
                    target_columns: cols(&["id"]),
                },
                reference::fk_accepts(&rows, &cols(&["p"]), &targets, &cols(&["id"])),
            ),
            (
                "numeric_bound",
                RuleBody::NumericBound {
                    ns: "db.t".into(),
                    column: "a".into(),
                    min: Some(Value::int(0)),
                    max: Some(Value::Dec("1.5".into())),
                },
                rows.iter().all(|r| {
                    reference::check_accepts(
                        &reference::Pred::Between("a".into(), Value::int(0), Value::Dec("1.5".into())),
                        r,
                    )
                }),
            ),
        ];
        for (name, body, accepts) in checks {
            let got = state_verdict(&rule(body, vec![]), &t);
            let want = if accepts { CheckVerdict::SatisfiedOnObservedExecution } else { CheckVerdict::Violated };
            if got != want {
                bad.push(format!(
                    "case {case} {name}: rules {got:?} reference accepts={accepts} rows={rows:?} targets={targets:?}"
                ));
            }
        }
        // Exempt rows (unless s = 'z') are outside a unique key, as a partial key excludes them.
        let kept: Vec<BTreeMap<String, Value>> =
            rows.iter().filter(|r| r.get("s") != Some(&Value::str("z"))).cloned().collect();
        let got = state_verdict(
            &rule(
                RuleBody::UniqueKey { ns: "db.t".into(), columns: cols(&["a"]) },
                vec![Condition { column: "s".into(), equals: Value::str("z") }],
            ),
            &t,
        );
        let want = if reference::unique_accepts(&kept, &cols(&["a"])) {
            CheckVerdict::SatisfiedOnObservedExecution
        } else {
            CheckVerdict::Violated
        };
        if got != want {
            bad.push(format!("case {case} partial unique: {got:?} vs {want:?}"));
        }
    }
    assert!(bad.is_empty(), "{} disagreements, e.g. {:#?}", bad.len(), &bad[..bad.len().min(5)]);
}

/// Generated CHECK constraints, rendered to SQL, parsed and compiled by the
/// pipeline, reject exactly the rows the reference three-valued evaluation
/// rejects (or are rejected as unsupported, never approximated).
#[test]
fn check_constraints_compile_to_rules_that_agree_with_sql_semantics() {
    use reference::{CmpOp, Pred};
    let mut g = Rng(0x9e3779b97f4a7c15);
    let lit = |v: &Value| match v {
        Value::Int(s) | Value::Dec(s) => s.clone(),
        Value::Str(s) => format!("'{s}'"),
        _ => unreachable!(),
    };
    fn sql(p: &Pred, lit: &dyn Fn(&Value) -> String) -> String {
        match p {
            Pred::Cmp(c, op, v) => format!("{c} {} {}", op.sql(), lit(v)),
            Pred::ColEq(a, b) => format!("{a} = {b}"),
            Pred::Between(c, lo, hi) => format!("{c} BETWEEN {} AND {}", lit(lo), lit(hi)),
            Pred::In(c, vs) => format!("{c} IN ({})", vs.iter().map(lit).collect::<Vec<_>>().join(", ")),
            Pred::IsNull(c) => format!("{c} IS NULL"),
            Pred::IsNotNull(c) => format!("{c} IS NOT NULL"),
            Pred::And(a, b) => format!("({}) AND ({})", sql(a, lit), sql(b, lit)),
            Pred::Or(a, b) => format!("({}) OR ({})", sql(a, lit), sql(b, lit)),
        }
    }
    let nums = [Value::int(-2), Value::int(0), Value::int(3), Value::Dec("1.5".into()), Value::Dec("-0.25".into())];
    let texts = [Value::str("x"), Value::str("y"), Value::str("z")];
    let ops = [CmpOp::Lt, CmpOp::Le, CmpOp::Gt, CmpOp::Ge, CmpOp::Eq, CmpOp::Ne];
    let core = |g: &mut Rng| -> Pred {
        match g.next(8) {
            0 | 1 => Pred::Cmp(g.pick(&["a", "n", "b"]).to_string(), *g.pick(&ops), g.pick(&nums).clone()),
            2 => {
                let (x, y) = (g.pick(&nums).clone(), g.pick(&nums).clone());
                Pred::Between(g.pick(&["a", "b"]).to_string(), x, y)
            }
            3 => Pred::In("s".into(), (0..1 + g.next(2)).map(|_| g.pick(&texts).clone()).collect()),
            4 => Pred::Cmp("s".into(), *g.pick(&[CmpOp::Eq, CmpOp::Ne]), g.pick(&texts).clone()),
            5 => Pred::IsNotNull(g.pick(&["a", "s", "b"]).to_string()),
            6 => Pred::ColEq("a".into(), g.pick(&["n", "b"]).to_string()),
            _ => Pred::In("a".into(), vec![g.pick(&nums).clone(), g.pick(&nums).clone()]),
        }
    };
    let exemption = |g: &mut Rng| -> Pred {
        match g.next(3) {
            0 => Pred::Cmp("s".into(), CmpOp::Eq, g.pick(&texts).clone()),
            1 => Pred::IsNull(g.pick(&["a", "s", "b"]).to_string()),
            _ => Pred::Cmp("n".into(), CmpOp::Eq, Value::int(g.next(3) as i128)),
        }
    };
    let (mut compiled, mut unsupported, mut rows_checked) = (0, 0, 0);
    let mut bad = vec![];
    for case in 0..1500 {
        let c1 = core(&mut g);
        let pred = match g.next(5) {
            0 => c1,
            1 => Pred::Or(Box::new(exemption(&mut g)), Box::new(c1)),
            2 => Pred::Or(Box::new(c1), Box::new(Pred::Or(Box::new(exemption(&mut g)), Box::new(exemption(&mut g))))),
            3 => Pred::And(Box::new(c1), Box::new(core(&mut g))),
            _ => Pred::Or(Box::new(exemption(&mut g)), Box::new(Pred::And(Box::new(c1), Box::new(core(&mut g))))),
        };
        let ddl = format!(
            "CREATE TABLE t (id integer PRIMARY KEY, a integer, n integer NOT NULL, b numeric(10,2), s text, CHECK ({}));",
            sql(&pred, &lit)
        );
        let (cat, found) = sql_catalog(&[("gen.sql", &ddl)]);
        if !found.rejections.is_empty() {
            unsupported += 1;
            continue;
        }
        let p = propose::compile(found, &cat);
        if !p.rejections.is_empty() {
            unsupported += 1;
            continue;
        }
        compiled += 1;
        for _ in 0..40 {
            let pick_num = |g: &mut Rng, nullable: bool| {
                if nullable && g.next(4) == 0 {
                    Value::Null
                } else {
                    g.pick(&[Value::int(-2), Value::int(0), Value::int(1), Value::int(3), Value::int(4)]).clone()
                }
            };
            let b = match g.next(5) {
                0 => Value::Null,
                _ => g
                    .pick(&[
                        Value::Dec("-0.25".into()),
                        Value::Dec("0.00".into()),
                        Value::Dec("1.50".into()),
                        Value::Dec("3.00".into()),
                        Value::Dec("2.10".into()),
                    ])
                    .clone(),
            };
            let s = if g.next(4) == 0 { Value::Null } else { g.pick(&texts).clone() };
            let r = row(&[
                ("id", Value::int(1)),
                ("a", pick_num(&mut g, true)),
                ("n", pick_num(&mut g, false)),
                ("b", b),
                ("s", s),
            ]);
            let accepts = reference::check_accepts(&pred, &r);
            let verdicts: Vec<CheckVerdict> =
                p.candidates.iter().map(|c| state_verdict(&c.rule, &[("db.t", vec![r.clone()])])).collect();
            if verdicts.contains(&CheckVerdict::Unknown) {
                bad.push(format!("case {case}: unknown on a complete row {r:?} for {ddl}"));
            }
            let ours = !verdicts.contains(&CheckVerdict::Violated);
            if ours != accepts {
                bad.push(format!(
                    "case {case}: {ddl}\n  row {r:?}: store accepts={accepts}, rules accept={ours}\n  rules {:?}",
                    p.candidates
                        .iter()
                        .map(|c| (propose::describe(&c.rule.meaning.body), &c.rule.meaning.unless))
                        .collect::<Vec<_>>()
                ));
            }
            rows_checked += 1;
        }
    }
    assert!(bad.is_empty(), "{} disagreements, e.g.\n{}", bad.len(), bad[..bad.len().min(4)].join("\n"));
    assert!(
        compiled > 600,
        "compiled {compiled}, unsupported {unsupported}: the generator must mostly produce supported CHECKs"
    );
    assert!(unsupported > 50, "unsupported forms (strict decimal bounds, <>, multi-core disjunctions) are exercised");
    assert!(rows_checked > 20000);
}

/// NOT NULL, UNIQUE and FOREIGN KEY declared in DDL agree with the reference
/// on generated table states.
#[test]
fn key_constraints_compile_to_rules_that_agree_with_sql_semantics() {
    let (cat, found) = sql_catalog(&[(
        "k.sql",
        "CREATE TABLE u (id integer PRIMARY KEY);\n\
         CREATE TABLE t (id integer PRIMARY KEY, a integer NOT NULL, b text, p integer REFERENCES u, UNIQUE (b, a));",
    )]);
    let p = propose::compile(found, &cat);
    let mut g = Rng(0xdeadbeefcafe);
    let vals = [Value::Null, Value::int(1), Value::int(2), Value::Dec("2.0".into())];
    let texts = [Value::Null, Value::str("x"), Value::str("y")];
    let mut bad = vec![];
    for case in 0..3000 {
        let rows: Vec<BTreeMap<String, Value>> = (0..g.next(4))
            .map(|i| {
                row(&[
                    ("id", Value::int(i as i128)),
                    ("a", g.pick(&vals).clone()),
                    ("b", g.pick(&texts).clone()),
                    ("p", g.pick(&vals).clone()),
                ])
            })
            .collect();
        let us: Vec<BTreeMap<String, Value>> =
            (0..g.next(3)).map(|i| row(&[("id", Value::int(i as i128 + 1))])).collect();
        let cols = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let accepts = reference::not_null_accepts(&rows, "a")
            && reference::unique_accepts(&rows, &cols(&["b", "a"]))
            && reference::unique_accepts(&rows, &cols(&["id"]))
            && reference::fk_accepts(&rows, &cols(&["p"]), &us, &cols(&["id"]))
            && reference::not_null_accepts(&rows, "id");
        let ours =
            p.candidates.iter().filter(|c| propose::describe(&c.rule.meaning.body).starts_with("db.t")).all(|c| {
                state_verdict(&c.rule, &[("db.t", rows.clone()), ("db.u", us.clone())]) != CheckVerdict::Violated
            });
        if ours != accepts {
            bad.push(format!("case {case}: store accepts={accepts}, rules={ours}: {rows:?} / {us:?}"));
        }
    }
    assert!(bad.is_empty(), "{} disagreements, e.g. {:#?}", bad.len(), &bad[..bad.len().min(3)]);
}
