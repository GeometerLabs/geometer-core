//! Workload graphs, generators, composition, Q16 classification, Q14
//! contention and the importers, on hand-built inputs (no runtime).

use geo_contracts::*;
use geo_workloads::classify::{NodeEvidence, classify};
use geo_workloads::compose::{Link, Part, compose, contention_links, with_retry};
use geo_workloads::contention::{Who, contention};
use geo_workloads::import::{self, Config};
use geo_workloads::*;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;

fn i(s: &str) -> Id {
    Id::new(s).unwrap()
}

fn lit(v: Value) -> Binding {
    Binding::Literal { value: v }
}

// ---------------------------------------------------------------- graphs

fn two_step() -> WorkloadRecipe {
    let mut a = new_node("place", "alice", Boundary::Http, "api:POST /orders");
    a.inputs.insert("body.sku".into(), Binding::Slot { slot: i("sku") });
    a.outputs.insert("order_id".into(), i("order"));
    let mut b = new_node("cancel", "alice", Boundary::Http, "api:POST /orders/{order_id}/cancel");
    b.inputs.insert("path.order_id".into(), Binding::Output { node: i("place"), path: vec!["order_id".into()] });
    let g = ActionGraph {
        id: i("g"),
        actors: vec![actor("alice", None)],
        slots: vec![slot("sku", "entity:sku"), slot("order", "entity:order")],
        nodes: vec![a, b],
    };
    recipe(
        "customer",
        g,
        vec![WorkloadSource::Schema],
        vec![],
        [("sku".to_string(), Value::str("apple"))].into(),
        vec![],
    )
}

#[test]
fn graphs_schedule_by_outputs_and_reject_cycles_and_unknown_names() {
    let r = two_step();
    assert!(validate(&r.graph).is_empty());
    assert_eq!(waves(&r.graph).unwrap(), vec![vec![i("place")], vec![i("cancel")]]);
    let mut bad = r.graph.clone();
    bad.nodes[0].after = vec![i("cancel")];
    assert!(validate(&bad).iter().any(|p| p.contains("cycle")), "{:?}", validate(&bad));
    let mut bad = r.graph.clone();
    bad.nodes[1].inputs.insert("x".into(), Binding::Slot { slot: i("nope") });
    bad.nodes[1].actor = i("mallory");
    let p = validate(&bad);
    assert!(
        p.iter().any(|x| x.contains("unknown slot nope")) && p.iter().any(|x| x.contains("unknown actor")),
        "{p:?}"
    );
}

#[test]
fn inputs_resolve_from_slots_outputs_and_generators() {
    let r = two_step();
    let outputs: BTreeMap<Id, J> = [(i("place"), json!({"order_id": "o-5"}))].into();
    let res = Resolver { params: &r.parameters, outputs: &outputs, seed: "t1" };
    let place = resolve(&r.graph.nodes[0], &res).unwrap();
    assert_eq!(assemble(&place), json!({"body": {"sku": "apple"}}));
    let cancel = resolve(&r.graph.nodes[1], &res).unwrap();
    assert_eq!(cancel["path.order_id"], json!("o-5"));
    // A missing producer output is an error, not a guess.
    let none = BTreeMap::new();
    let err = resolve(&r.graph.nodes[1], &Resolver { params: &r.parameters, outputs: &none, seed: "t1" }).unwrap_err();
    assert!(err.to_string().contains("produced no output"));
    // Whole value first, then refinements; numeric segments index arrays.
    let m: BTreeMap<String, J> = [
        ("input".to_string(), json!({"refunds": [{"order_id": "o-1", "amount": "10.00"}]})),
        ("input.refunds.0.amount".to_string(), json!("50.01")),
    ]
    .into();
    assert_eq!(assemble(&m), json!({"input": {"refunds": [{"order_id": "o-1", "amount": "50.01"}]}}));
}

#[test]
fn a_retry_repeats_the_same_generated_intent() {
    let mut n = new_node("refund", "agent", Boundary::Process, "agent:run {input}");
    n.inputs.insert(
        "input.refund_request".into(),
        Binding::Generated { generator: i("fresh"), params: [("prefix".to_string(), Value::str("rr"))].into() },
    );
    let g = ActionGraph { id: i("g"), actors: vec![actor("agent", None)], slots: vec![], nodes: vec![n] };
    let r = recipe("r", g, vec![WorkloadSource::Task], vec![], BTreeMap::new(), vec![]);
    let r = with_retry(&r, "refund", Expectation::IdempotentNoop).unwrap();
    let outputs = BTreeMap::new();
    let res = Resolver { params: &r.parameters, outputs: &outputs, seed: "trial-9" };
    let a = resolve(&r.graph.nodes[0], &res).unwrap();
    let b = resolve(&r.graph.nodes[1], &res).unwrap();
    assert_eq!(a, b);
    assert_eq!(r.graph.nodes[1].retry_of, Some(i("refund")));
    assert_eq!(waves(&r.graph).unwrap().len(), 2);
    let other =
        resolve(&r.graph.nodes[0], &Resolver { params: &r.parameters, outputs: &outputs, seed: "trial-10" }).unwrap();
    assert_ne!(a, other, "fresh identities differ between trials");
}

// ----------------------------------------------------------- composition

fn agent_refund() -> WorkloadRecipe {
    let mut n = new_node("refund", "agent", Boundary::Process, "agent-ts:node /app/agent.mjs {input}");
    n.inputs.insert("input.refunds.0.order_id".into(), Binding::Slot { slot: i("order") });
    let g = ActionGraph {
        id: i("a"),
        actors: vec![actor("agent", None)],
        slots: vec![slot("order", "entity:order")],
        nodes: vec![n],
    };
    recipe("agent", g, vec![WorkloadSource::Task], vec![], [("order".to_string(), Value::str("o-1"))].into(), vec![])
}

#[test]
fn composition_links_producers_to_consumers_and_keeps_workflows_apart() {
    let (c, a) = (two_step(), agent_refund());
    let parts = [Part { workflow: "customer", recipe: &c }, Part { workflow: "agent", recipe: &a }];
    let (links, notes) = contention_links(&parts);
    assert!(notes.is_empty(), "{notes:?}");
    let g = compose("refund-vs-cancel", &parts, &links).unwrap();
    let refund = node(&g.graph, "agent/refund").unwrap();
    assert_eq!(
        refund.inputs["input.refunds.0.order_id"],
        Binding::Output { node: i("customer/place"), path: vec!["order_id".into()] }
    );
    assert_eq!(refund.workflow, Some(i("agent")));
    assert_eq!(node(&g.graph, "customer/cancel").unwrap().workflow, Some(i("customer")));
    // The agent now waits for the order to exist, then runs beside the cancel.
    let w = waves(&g.graph).unwrap();
    assert_eq!(w[0], vec![i("customer/place")]);
    assert!(w[1].contains(&i("agent/refund")) && w[1].contains(&i("customer/cancel")));
    assert!(g.sources.contains(&WorkloadSource::Composed));
    // Parameters stay per workflow unless linked.
    assert_eq!(g.parameters.get("customer/sku"), Some(&Value::str("apple")));
    assert!(!g.parameters.contains_key("agent/order"), "the consumer takes the produced order, not its fixture");
}

#[test]
fn composition_refuses_type_mismatches_and_ambiguous_entities() {
    let (c, a) = (two_step(), agent_refund());
    let parts = [Part { workflow: "customer", recipe: &c }, Part { workflow: "agent", recipe: &a }];
    let e = compose(
        "x",
        &parts,
        &[Link::Share {
            slot: "s".into(),
            members: vec![("customer".into(), "sku".into()), ("agent".into(), "order".into())],
        }],
    );
    assert!(e.unwrap_err().to_string().contains("different types"));
    // A workflow with two orders is not collapsed onto one entity.
    let mut two = agent_refund();
    two.graph.slots.push(slot("order2", "entity:order"));
    let mut n2 = two.graph.nodes[0].clone();
    n2.id = i("refund2");
    n2.inputs.insert("input.refunds.0.order_id".into(), Binding::Slot { slot: i("order2") });
    two.graph.nodes.push(n2);
    let parts = [Part { workflow: "customer", recipe: &c }, Part { workflow: "agent", recipe: &two }];
    let (links, notes) = contention_links(&parts);
    assert!(links.is_empty(), "{links:?}");
    assert!(notes[0].contains("2 slots of entity order"), "{notes:?}");
    // The same workflow name twice is refused.
    let parts = [Part { workflow: "a", recipe: &c }, Part { workflow: "a", recipe: &c }];
    assert!(compose("x", &parts, &[]).is_err());
}

// --------------------------------------------------------- Q16 classifier

#[allow(clippy::too_many_arguments)]
fn stmt(
    sid: &str,
    seq: u64,
    name: &str,
    phase: Phase,
    txn: Option<&str>,
    wh: &[(&str, Value)],
    rows: Option<i128>,
    action: Option<&str>,
) -> Observation {
    let mut values = BTreeMap::new();
    if !wh.is_empty() {
        values.insert("where".into(), Value::Map(wh.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()));
    }
    if let Some(r) = rows {
        values.insert("rows_affected".into(), Value::int(r));
    }
    let table = name.split_once(':').map(|x| x.1);
    Observation {
        id: i(sid),
        context: ExecutionContext::TestTrial { campaign: None, trial: i("t1"), generation: Some(1) },
        seq,
        phase,
        source: i("pg-gateway.db"),
        actor: Some(i("db-c1")),
        principal: None,
        action: action.map(i),
        intent: None,
        attempt: None,
        op: OperationRef { boundary: Boundary::Sql, name: name.into() },
        footprints: table
            .map(|t| Footprint {
                ns: format!("db.{t}"),
                access: Access::ReadWrite,
                scope: if wh.is_empty() {
                    FootprintScope::Unknown
                } else {
                    FootprintScope::Predicate { expr: "k".into() }
                },
            })
            .into_iter()
            .collect(),
        entities: vec![],
        values,
        txn: txn.map(i),
        causes: vec![],
        observer: false,
    }
}

fn ev<'a>(n: &'a ActionNode, status: i64, stmts: Vec<&'a Observation>, all: &'a [Observation]) -> NodeEvidence<'a> {
    NodeEvidence {
        node: n,
        status: Some(status),
        statements: stmts,
        all,
        new_receipts: 0,
        completion: None,
        attribution: Attribution::Carrier,
        complete: true,
        unobserved: &[],
    }
}

#[test]
fn q16_outcomes_come_from_committed_effects_not_status() {
    let n = new_node("n", "a", Boundary::Http, "api:POST /x");
    // A 2xx read: nothing written.
    let all = vec![stmt("s1", 1, "select:orders", Phase::Committed, None, &[], None, Some("n"))];
    assert_eq!(classify(&ev(&n, 200, vec![], &all)).observed, Expectation::Read);
    // A write in a committed transaction.
    let all = vec![
        stmt("s1", 1, "update:orders", Phase::Completed, Some("t1"), &[("id", Value::str("o-4"))], Some(1), Some("n")),
        stmt("s2", 2, "commit", Phase::Committed, Some("t1"), &[], None, None),
    ];
    let o = classify(&ev(&n, 200, vec![&all[0]], &all));
    assert_eq!((o.observed, o.committed), (Expectation::Write, 1));
    // An idempotent no-op: the update matched nothing.
    let all = vec![
        stmt("s1", 1, "update:orders", Phase::Completed, Some("t1"), &[("id", Value::str("o-4"))], Some(0), Some("n")),
        stmt("s2", 2, "commit", Phase::Committed, Some("t1"), &[], None, None),
    ];
    assert_eq!(classify(&ev(&n, 200, vec![&all[0]], &all)).observed, Expectation::IdempotentNoop);
    // An intentional rejection: 409 and the transaction rolled back.
    let all = vec![
        stmt("s1", 1, "update:orders", Phase::Completed, Some("t1"), &[("id", Value::str("o-4"))], Some(1), Some("n")),
        stmt("s2", 2, "rollback", Phase::Aborted, Some("t1"), &[], None, None),
    ];
    let o = classify(&ev(&n, 409, vec![&all[0]], &all));
    assert_eq!(o.observed, Expectation::Rejection, "{}", o.detail);
    // An error status with a committed effect is a (partial) write.
    let all = vec![stmt("s1", 1, "insert:audit", Phase::Committed, None, &[], Some(1), Some("n"))];
    let o = classify(&ev(&n, 500, vec![&all[0]], &all));
    assert!(o.observed == Expectation::Write && o.detail.contains("partial"), "{}", o.detail);
    // An acknowledgment: async only when the completion is seen later.
    let mut ack = new_node("ship", "a", Boundary::Http, "api:POST /ship");
    ack.expect = Some(Expectation::AsyncAck);
    let e = |seen| NodeEvidence { completion: Some(seen), ..ev(&ack, 202, vec![], &[]) };
    assert_eq!(classify(&e(true)).observed, Expectation::AsyncAck);
    let o = classify(&e(false));
    assert!(o.observed == Expectation::Unknown && o.detail.contains("not a read"), "{}", o.detail);
    // A 2xx with no effect is not assumed to be a write: the mismatch is shown.
    let mut w = new_node("w", "a", Boundary::Http, "api:POST /x");
    w.expect = Some(Expectation::Write);
    let o = classify(&ev(&w, 201, vec![], &[]));
    assert!(o.observed == Expectation::Read && o.detail.starts_with("expected write, observed read"), "{}", o.detail);
    // Lost observations or unattributable effects classify as unknown.
    let o = classify(&NodeEvidence { complete: false, ..ev(&n, 200, vec![], &[]) });
    assert_eq!(o.observed, Expectation::Unknown);
    let o = classify(&NodeEvidence { attribution: Attribution::None, ..ev(&n, 200, vec![], &[]) });
    assert_eq!(o.observed, Expectation::Unknown);
    // Unobserved stores: a POST with no observed effect is not a read.
    let cache = vec!["redis".to_string()];
    let o = classify(&NodeEvidence { unobserved: &cache, ..ev(&n, 200, vec![], &[]) });
    assert!(o.observed == Expectation::Unknown && o.detail.contains("redis not observed"), "{}", o.detail);
    let mut get = new_node("g", "a", Boundary::Http, "api:GET /x");
    get.expect = Some(Expectation::Read);
    assert_eq!(
        classify(&NodeEvidence { unobserved: &cache, ..ev(&get, 200, vec![], &[]) }).observed,
        Expectation::Read
    );
    // A retry with no new provider effect is a no-op.
    let mut r = new_node("r", "a", Boundary::Process, "agent:run");
    r.retry_of = Some(i("n"));
    let o = classify(&NodeEvidence { status: Some(0), ..ev(&r, 0, vec![], &[]) });
    assert_eq!(o.observed, Expectation::IdempotentNoop);
}

#[test]
fn completion_matching_uses_the_nodes_own_values() {
    let c = Completion {
        op: OperationRef { boundary: Boundary::Sql, name: "insert:shipments".into() },
        matches: BTreeMap::new(),
        within_ms: 1000,
    };
    let mut o = stmt("s1", 3, "insert:shipments", Phase::Committed, None, &[], Some(1), None);
    o.values.insert("params".into(), Value::List(vec![Value::str("o-5"), Value::str("sent")]));
    let all = vec![o];
    let want = |v: &str| -> BTreeMap<String, J> { [("param".to_string(), json!(v))].into() };
    assert!(geo_workloads::classify::completion_seen(&c, &want("o-5"), &all));
    assert!(!geo_workloads::classify::completion_seen(&c, &want("o-4"), &all));
}

// ------------------------------------------------------- Q14 contention

fn who(node: &str, wf: &str, actor: &str) -> Who {
    Who { node: i(node), workflow: i(wf), actor: i(actor) }
}

#[test]
fn contention_needs_overlap_intersection_and_different_workflows() {
    let o = |id: &str| [("id", Value::str(id))];
    // T1 (cancel) and T2 (refund) interleave on the same order row.
    let mut all = vec![
        stmt("b1", 1, "begin", Phase::Completed, Some("c1-t1"), &[], None, None),
        stmt("b2", 2, "begin", Phase::Completed, Some("c2-t1"), &[], None, None),
        stmt("u1", 3, "update:orders", Phase::Completed, Some("c1-t1"), &o("o-5"), Some(1), Some("customer/cancel")),
        stmt("k1", 4, "commit", Phase::Committed, Some("c1-t1"), &[], None, None),
        stmt("u2", 5, "update:orders", Phase::Completed, Some("c2-t1"), &o("o-5"), Some(1), Some("agent/refund")),
        stmt("k2", 6, "commit", Phase::Committed, Some("c2-t1"), &[], None, None),
    ];
    let who: BTreeMap<String, Who> = [
        ("customer/cancel".to_string(), who("customer/cancel", "customer", "alice")),
        ("agent/refund".to_string(), who("agent/refund", "agent", "agent")),
        ("customer/place".to_string(), who("customer/place", "customer", "alice")),
    ]
    .into();
    let c = contention(&all, &who);
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!((c[0].strength, c[0].keys.clone()), (ContentionStrength::Real, vec!["id=\"o-5\"".to_string()]));
    assert_eq!(c[0].workflows, vec![i("customer"), i("agent")]);
    // Different rows: no contention.
    all[4] = stmt("u2", 5, "update:orders", Phase::Completed, Some("c2-t1"), &o("o-6"), Some(1), Some("agent/refund"));
    assert!(contention(&all, &who).is_empty());
    // Sequential (non-overlapping) transactions: no contention.
    let seq = vec![
        stmt("u1", 1, "update:orders", Phase::Committed, None, &o("o-5"), Some(1), Some("customer/cancel")),
        stmt("u2", 2, "update:orders", Phase::Committed, None, &o("o-5"), Some(1), Some("agent/refund")),
    ];
    assert!(contention(&seq, &who).is_empty());
    // Same workflow: not contention between workflows.
    let mut same = vec![
        stmt("b1", 1, "begin", Phase::Completed, Some("c1-t1"), &[], None, None),
        stmt("b2", 2, "begin", Phase::Completed, Some("c2-t1"), &[], None, None),
        stmt("u1", 3, "update:orders", Phase::Completed, Some("c1-t1"), &o("o-5"), Some(1), Some("customer/cancel")),
        stmt("u2", 4, "update:orders", Phase::Completed, Some("c2-t1"), &o("o-5"), Some(1), Some("customer/place")),
        stmt("k1", 5, "commit", Phase::Committed, Some("c1-t1"), &[], None, None),
        stmt("k2", 6, "commit", Phase::Committed, Some("c2-t1"), &[], None, None),
    ];
    assert!(contention(&same, &who).is_empty());
    // Inserts have unknown footprints: only possible contention.
    same[2] = stmt("u1", 3, "insert:orders", Phase::Completed, Some("c1-t1"), &[], Some(1), Some("customer/cancel"));
    same[3] = stmt("u2", 4, "insert:orders", Phase::Completed, Some("c2-t1"), &[], Some(1), Some("agent/refund"));
    let c = contention(&same, &who);
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].strength, ContentionStrength::Possible);
    // Without a carrier nothing is attributed and nothing is claimed.
    for s in &mut same {
        s.action = None;
    }
    assert!(contention(&same, &who).is_empty());
}

// --------------------------------------------------------------- imports

const OPENAPI: &str = r##"{
  "openapi": "3.0.3",
  "components": {
    "securitySchemes": {
      "customer": {"type": "http", "scheme": "bearer"},
      "partner": {"type": "oauth2", "flows": {"authorizationCode": {"authorizationUrl": "https://x/a", "tokenUrl": "https://x/t", "scopes": {}}}}
    },
    "schemas": {"NewOrder": {"type": "object", "required": ["sku", "qty"],
      "properties": {"sku": {"type": "string"}, "qty": {"type": "integer", "minimum": 1, "maximum": 5}}}}
  },
  "security": [{"customer": []}],
  "paths": {
    "/orders": {"post": {"operationId": "placeOrder",
      "requestBody": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/NewOrder"}}}},
      "responses": {"201": {"content": {"application/json": {"schema": {"type": "object", "properties": {"order_id": {"type": "string"}}}}}}, "400": {}}}},
    "/orders/{order_id}": {"get": {"operationId": "getOrder",
      "parameters": [{"name": "order_id", "in": "path", "required": true, "schema": {"type": "string"}}],
      "responses": {"200": {}}}},
    "/orders/{order_id}/ship": {"post": {"operationId": "shipOrder",
      "parameters": [{"name": "order_id", "in": "path", "required": true, "schema": {"type": "string"}}],
      "responses": {"202": {}}}},
    "/reports": {"get": {"operationId": "partnerReport", "security": [{"partner": []}], "responses": {"200": {}}}},
    "/stock/{sku}": {"get": {"operationId": "getStock", "security": [],
      "parameters": [{"name": "sku", "in": "path", "required": true, "schema": {"type": "string"}}],
      "responses": {"200": {}}}}
  }
}"##;

fn config() -> Config {
    import::parse_config(
        r#"
[[api]]
service = "api"
port = 8000
schema = "api/openapi.json"

[fixtures]
sku = "apple"

[[principal]]
id = "alice"
user = "alice"
scheme = "customer"
header = "Authorization"
value = "Bearer tok-alice"

[[completion]]
operation = "api:POST /orders/{order_id}/ship"
op = "insert:shipments"
match = { param = "path.order_id" }
"#,
    )
    .unwrap()
}

#[test]
fn openapi_import_yields_accepted_flows_negatives_and_named_gaps() {
    let cfg = config();
    let api = import::openapi::parse(OPENAPI, "api/openapi.json", "api", &cfg).unwrap();
    let (flows, gaps) = import::openapi::workflows(&api, &cfg);
    let ids: Vec<&str> = flows.iter().map(|r| r.id.as_str()).collect();
    assert!(ids.contains(&"api.placeOrder") && ids.contains(&"api.placeOrder.invalid"), "{ids:?}");
    // getOrder runs after the order it reads is created, by the declared principal.
    let get = flows.iter().find(|r| r.id.as_str() == "api.getOrder").unwrap();
    assert_eq!(get.graph.nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), ["create-order", "getOrder"]);
    let g = &get.graph.nodes[1];
    assert_eq!(g.inputs["path.order_id"], Binding::Output { node: i("create-order"), path: vec!["order_id".into()] });
    assert_eq!(g.inputs["header.Authorization"], Binding::Slot { slot: i("cred/alice") });
    assert_eq!(g.expect, Some(Expectation::Read));
    assert!(get.graph.actors[0].authority.as_ref().is_some_and(|a| a.delegated_user == Some(i("alice"))));
    assert!(!get.parameters.contains_key("cred/alice"), "credentials are resolved at run time, never stored");
    // The place body comes from fixtures and schema bounds.
    let place = &flows.iter().find(|r| r.id.as_str() == "api.placeOrder").unwrap().graph.nodes[0];
    assert_eq!(place.inputs["body.sku"], lit(Value::str("apple")));
    assert!(
        matches!(&place.inputs["body.qty"], Binding::Generated { generator, .. } if generator.as_str() == "int_boundary")
    );
    assert_eq!(place.expect, Some(Expectation::Write));
    let invalid = &flows.iter().find(|r| r.id.as_str() == "api.placeOrder.invalid").unwrap().graph.nodes[0];
    assert_eq!(invalid.expect, Some(Expectation::Rejection));
    assert_eq!(invalid.inputs.keys().filter(|k| k.starts_with("body.")).count(), 1);
    // 202 is an asynchronous acknowledgment with its declared completion bound to this order.
    let ship = flows.iter().find(|r| r.id.as_str() == "api.shipOrder").unwrap();
    let s = node(&ship.graph, "shipOrder").unwrap();
    assert_eq!(s.expect, Some(Expectation::AsyncAck));
    let c = s.completion.as_ref().unwrap();
    assert_eq!(c.matches["param"], Binding::Output { node: i("create-order"), path: vec!["order_id".into()] });
    // An anonymous read with a fixture path value.
    let stock = flows.iter().find(|r| r.id.as_str() == "api.getStock").unwrap();
    assert!(stock.graph.nodes[0].inputs.keys().all(|k| !k.starts_with("header.")));
    // OAuth2 authorization code: a named gap, no flow.
    assert!(!ids.contains(&"api.partnerReport"));
    let all_gaps: Vec<String> = api.gaps.iter().chain(&gaps).map(|g| g.reason.clone()).collect();
    assert!(
        all_gaps.iter().any(|g| g.contains("partner (oauth2)") && g.contains("interactive authorization")),
        "{all_gaps:?}"
    );
    // Every flow is structurally valid.
    for f in &flows {
        assert!(validate(&f.graph).is_empty(), "{}: {:?}", f.id, validate(&f.graph));
    }
    // YAML parses to the same operations.
    let yaml = serde_yaml_ng::to_string(&serde_json::from_str::<J>(OPENAPI).unwrap()).unwrap();
    let api2 = import::openapi::parse(&yaml, "api/openapi.yaml", "api", &cfg).unwrap();
    assert_eq!(api2.ops.len(), api.ops.len());
    // No completion declared: the 202 stays a visible gap.
    let mut no_c = config();
    no_c.completion.clear();
    let api3 = import::openapi::parse(OPENAPI, "api/openapi.json", "api", &no_c).unwrap();
    assert!(api3.gaps.iter().any(|g| g.reason.contains("202 but no completion")));
}

fn write(dir: &std::path::Path, rel: &str, text: &str) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

#[test]
fn routes_are_found_without_a_schema_and_auth_is_a_named_gap() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "vote/app.py",
        "from flask import Flask, request\napp = Flask(__name__)\n\n@app.route(\"/\", methods=['POST','GET'])\ndef hello():\n    voter_id = request.cookies.get('voter_id')\n    if request.method == 'POST':\n        vote = request.form['vote']\n    return 'ok'\n",
    );
    write(
        d.path(),
        "vote/templates/index.html",
        "<form><button name=\"vote\" value=\"a\">A</button><button name=\"vote\" value=\"b\">B</button></form>",
    );
    write(
        d.path(),
        "shop/app.py",
        "class H:\n    def do_GET(self):\n        if u.path.startswith(\"/stock/\"):\n            pass\n    def do_POST(self):\n        q = {}\n        if u.path != \"/orders\":\n            return\n        sku, qty = q.get(\"sku\", \"apple\"), int(q.get(\"qty\", \"1\"))\n        self._send(201, {\"order_id\": oid})\n",
    );
    write(
        d.path(),
        "api/src/bookings.controller.ts",
        "@Controller('bookings')\n@UseGuards(JwtAuthGuard)\nexport class BookingsController {\n  @Post()\n  create(@Body() dto: CreateBookingDto) {}\n  @Get(':id')\n  get(@Param('id') id: string) {}\n}\n",
    );
    write(
        d.path(),
        "api/src/dto.ts",
        "export class CreateBookingDto {\n  @IsString()\n  showId: string;\n  @IsArray()\n  seatIds: string[];\n  note?: string;\n}\n",
    );
    write(
        d.path(),
        "api/src/main.ts",
        "const app = await NestFactory.create(AppModule);\n  app.setGlobalPrefix(\"api\");\n  await app.listen(configService.get<number>(\"PORT\", 8001));\n",
    );
    write(
        d.path(),
        "api/src/holds.controller.ts",
        "@Controller('holds')\nexport class HoldsController {\n  @Post()\n  hold(\n    @Body() body: { userId: string; seatIds: string[]; note?: string },\n  ) {}\n}\n",
    );
    write(
        d.path(),
        "web/server.js",
        "const app = express();\napp.post('/notes/:noteId/likes', (req, res) => { const { by } = req.body; res.json({}) });\n\
         // A settings read is not a route; a path id keeps only id characters.\n\
         const fn = app.get('trust proxy fn');\napp.get('/files/*', (req, res) => res.end());\n",
    );
    let cfg = Config::default();
    let vote = import::routes::analyze(d.path(), "vote", "vote", &cfg).unwrap();
    let post = vote.ops.iter().find(|o| o.method == "POST").unwrap();
    assert_eq!(post.key, "vote:POST /");
    assert!(
        matches!(&post.node.inputs["body.vote"], Binding::Generated { generator, params } if generator.as_str() == "choice" && params["values"] == Value::List(vec![Value::str("a"), Value::str("b")]))
    );
    assert_eq!(post.node.inputs["header.Content-Type"], lit(Value::str("application/x-www-form-urlencoded")));
    assert_eq!(post.node.expect, None, "no schema: POST is not assumed to write");
    let shop = import::routes::analyze(d.path(), "shop", "api", &cfg).unwrap();
    let keys: Vec<&str> = shop.ops.iter().map(|o| o.key.as_str()).collect();
    assert_eq!(keys, ["api:GET /stock/{id}", "api:POST /orders"]);
    let orders = &shop.ops[1];
    assert_eq!(orders.node.inputs["query.sku"], lit(Value::str("apple")));
    assert_eq!(orders.node.inputs["query.qty"], lit(Value::int(1)));
    assert_eq!(orders.produces, Some(("order_id".into(), "order".into())));
    let nest = import::routes::analyze(d.path(), "api", "api", &cfg).unwrap();
    assert_eq!(
        nest.ops.iter().map(|o| o.key.as_str()).collect::<Vec<_>>(),
        ["api:POST /api/bookings", "api:GET /api/bookings/{id}", "api:POST /api/holds"]
    );
    assert!(
        nest.ops[..2].iter().all(|o| o.blocked.as_ref().is_some_and(|b| b.contains("JWT bearer (NestJS guard)"))),
        "{:?}",
        nest.ops.iter().map(|o| &o.blocked).collect::<Vec<_>>()
    );
    assert!(
        nest.ops[0].node.inputs.contains_key("body.showId") && nest.ops[0].node.inputs.contains_key("body.seatIds")
    );
    assert!(!nest.ops[0].node.inputs.contains_key("body.note"), "optional DTO fields are not required inputs");
    // An inline body type, unguarded.
    let hold = &nest.ops[2];
    assert!(hold.node.inputs.contains_key("body.userId") && hold.node.inputs.contains_key("body.seatIds"));
    assert!(!hold.node.inputs.contains_key("body.note") && hold.blocked.is_none(), "{:?}", hold.blocked);
    assert_eq!(import::routes::guess_port(d.path(), "api"), Some(8001));
    let (flows, _) = import::openapi::workflows(&nest, &cfg);
    assert_eq!(flows.len(), 1, "guarded routes without a principal yield no flows; the unguarded one does");
    let web = import::routes::analyze(d.path(), "web", "web", &cfg).unwrap();
    assert_eq!(web.ops[0].key, "web:POST /notes/{noteId}/likes");
    assert_eq!(
        web.ops.iter().map(|o| o.key.as_str()).collect::<Vec<_>>(),
        ["web:POST /notes/{noteId}/likes", "web:GET /files/*"]
    );
    let (flows, _) = import::openapi::workflows(&web, &cfg);
    assert!(
        flows.iter().any(|f| f.id.as_str() == "route.get-files-_"),
        "{:?}",
        flows.iter().map(|f| f.id.as_str()).collect::<Vec<_>>()
    );
    assert_eq!(web.ops[0].consumes, vec![("note".to_string(), "note".to_string())]);
    let (_, gaps) = import::openapi::workflows(&web, &cfg);
    assert!(gaps.iter().any(|g| g.reason.contains("no operation creates a note")), "{gaps:?}");
    let none = import::routes::analyze(d.path(), "api/src/none", "x", &cfg).unwrap();
    assert!(none.ops.is_empty() && none.gaps[0].reason.contains("no analyzable routes"));
}

fn contracts() -> Vec<ToolContract> {
    vec![ToolContract {
        tool: i("payments"),
        operation: "refund".into(),
        semantics: "refund/1".into(),
        input_schema: None,
        effect_class: EffectClass::Effect,
        intent_key: IntentKey::Fields { names: vec!["order_id".into(), "refund_request".into()] },
        authority: vec![],
        units: [("amount".to_string(), "USD".to_string())].into(),
        provider_idempotency: None,
        receipt_lookup: true,
        fidelity: Fidelity::Simulated,
        reset_scope: "account".into(),
        receipt: None,
    }]
}

#[test]
fn tasks_generate_typed_variants_around_approval_thresholds() {
    let tasks = import::tasks::parse(
        r#"
[[task]]
id = "refund-one-ts"
agent = "agent-ts"
run = "node /app/agent.mjs {input}"
input = '{"refunds":[{"order_id":"o-1","amount":"10.00","refund_request":"rr-1"}]}'
"#,
    )
    .unwrap();
    let rule = RuleVersion { id: i("large-refunds-need-approval"), ..geo_rules_like_rule() };
    let out = import::tasks::generate(&tasks[0], &contracts(), &[rule]).unwrap();
    assert_eq!(
        out.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["task.refund-one-ts.gen-below", "task.refund-one-ts.gen-above"]
    );
    let n = &out[1].graph.nodes[0];
    assert_eq!(n.inputs["input.refunds.0.order_id"], Binding::Slot { slot: i("order") });
    assert_eq!(out[1].parameters["order"], Value::str("o-1"));
    assert!(
        matches!(&n.inputs["input.refunds.0.refund_request"], Binding::Generated { generator, .. } if generator.as_str() == "fresh")
    );
    let outputs = BTreeMap::new();
    let res = Resolver { params: &out[1].parameters, outputs: &outputs, seed: "t" };
    let v = assemble(&resolve(n, &res).unwrap());
    assert_eq!(v["input"]["refunds"][0]["amount"], json!("50.01"));
    assert_eq!(v["input"]["refunds"][0]["order_id"], json!("o-1"));
    let below = assemble(&resolve(&out[0].graph.nodes[0], &res).unwrap());
    assert_eq!(below["input"]["refunds"][0]["amount"], json!("49.99"));
    // A task that addresses no tool contract yields no variants.
    let plain =
        import::tasks::parse("[[task]]\nid = \"t\"\nagent = \"a\"\nrun = \"x\"\ninput = '{\"q\": 1}'\n").unwrap();
    assert!(import::tasks::generate(&plain[0], &contracts(), &[]).unwrap().is_empty());
}

fn geo_rules_like_rule() -> RuleVersion {
    let body = RuleBody::CallBoundApproval {
        tool: i("payments"),
        operation: "refund".into(),
        amount_field: "amount".into(),
        threshold: Value::Dec("50.00".into()),
        approval_field: "approval".into(),
    };
    RuleVersion {
        id: i("r"),
        meaning: RuleMeaning { body, unless: vec![], units: BTreeMap::new(), evidence: vec![] },
        digest: Digest::of(b"r"),
        intent: IntentLevel::ApprovedRule,
        provenance: "test".into(),
    }
}

#[test]
fn conversations_become_scripted_workloads_verbatim_and_substituted() {
    let conv = json!({"messages": [
        {"role": "system", "content": "You are a refund agent."},
        {"role": "user", "content": "Customer on order o-2 was double charged; refund 40.00 under request rr-77 and tell ann@customer.example."},
        {"role": "assistant", "content": null, "tool_calls": [
            {"id": "c1", "type": "function", "function": {"name": "refund", "arguments": "{\"order_id\":\"o-2\",\"amount\":\"40.00\",\"refund_request\":\"rr-77\"}"}},
            {"id": "c2", "type": "function", "function": {"name": "send_email", "arguments": "{\"to\":\"ann@customer.example\",\"subject\":\"Refund\"}"}},
            {"id": "c3", "type": "function", "function": {"name": "wire_money", "arguments": "{}"}}]},
        {"role": "tool", "tool_call_id": "c1", "content": "{}"},
        {"role": "assistant", "content": "Refunded 40.00 for o-2."}
    ]});
    let decl = import::ConversationDecl {
        file: "conversations/double-charge.json".into(),
        agent: "agent-py".into(),
        run: "python /app/agent.py {input}".into(),
    };
    let names: BTreeMap<String, (Id, String)> = [
        ("refund".to_string(), (i("payments"), "refund".to_string())),
        ("send_email".to_string(), (i("mail"), "send".to_string())),
    ]
    .into();
    let mut cfg = Config::default();
    cfg.fixtures.insert("order".into(), toml::Value::String("o-3".into()));
    let out = import::conversation::import(&conv.to_string(), &decl, &names, &contracts(), &cfg).unwrap();
    assert_eq!(
        out.recipes.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["conversation.double-charge.verbatim", "conversation.double-charge.substituted"]
    );
    assert!(out.gaps.iter().any(|g| g.reason.contains("wire_money")));
    let v = &out.recipes[0].graph.nodes[0];
    assert_eq!(v.source, Some(WorkloadSource::Conversation));
    let Binding::Literal { value: Value::Str(input) } = &v.inputs["input"] else { panic!() };
    assert!(
        input.contains("{{order_id}}") && input.contains("{{refund_request}}") && input.contains("{{to}}"),
        "{input}"
    );
    let outputs = BTreeMap::new();
    let res = Resolver { params: &BTreeMap::new(), outputs: &outputs, seed: "t" };
    let verb = resolve(v, &res).unwrap();
    assert_eq!(verb["vars.order_id"], json!("o-2"));
    let sub = resolve(&out.recipes[1].graph.nodes[0], &res).unwrap();
    assert_eq!(sub["vars.order_id"], json!("o-3"), "entities come from the fixture state");
    assert!(sub["vars.refund_request"].as_str().unwrap().starts_with("refund-request-"));
    let script = sub["model.script"].to_string();
    assert!(script.contains("{{refund_request}}") && !script.contains("rr-77"), "{script}");
    let vars: BTreeMap<String, String> = [("order_id".to_string(), "o-3".to_string())].into();
    assert_eq!(import::conversation::substitute("order {{order_id}}", &vars), "order o-3");
    assert!(out.recipes[1].evidence.iter().any(|f| f.detail.contains("substituted values (not a fresh model answer)")));
}

// Found on the independent agent corpus: two refunds of one order under two
// requests (a legitimate repeat) share argument names. Each distinct value
// keeps its own variable, so the verbatim recipe replays both calls as
// supplied and the substituted one varies each request separately.
#[test]
fn distinct_values_of_one_argument_stay_distinct() {
    let conv = json!({"messages": [
        {"role": "user", "content": "Order o-1 had two returns. Refund 10.00 under request rr-11 and 15.00 under request rr-12."},
        {"role": "assistant", "content": null, "tool_calls": [
            {"id": "c1", "type": "function", "function": {"name": "refund", "arguments": "{\"order_id\":\"o-1\",\"amount\":\"10.00\",\"refund_request\":\"rr-11\"}"}},
            {"id": "c2", "type": "function", "function": {"name": "refund", "arguments": "{\"order_id\":\"o-1\",\"amount\":\"15.00\",\"refund_request\":\"rr-12\"}"}}]},
        {"role": "assistant", "content": "Both refunds are issued."}
    ]});
    let decl = import::ConversationDecl {
        file: "conversations/two-returns.json".into(),
        agent: "agent".into(),
        run: "run {input}".into(),
    };
    let names: BTreeMap<String, (Id, String)> = [("refund".to_string(), (i("payments"), "refund".to_string()))].into();
    let out = import::conversation::import(&conv.to_string(), &decl, &names, &contracts(), &Config::default()).unwrap();
    let res = Resolver { params: &BTreeMap::new(), outputs: &BTreeMap::new(), seed: "t" };
    let verb = resolve(&out.recipes[0].graph.nodes[0], &res).unwrap();
    let vars: BTreeMap<String, String> = verb
        .iter()
        .filter_map(|(k, v)| k.strip_prefix("vars.").map(|k| (k.to_string(), v.as_str().unwrap().to_string())))
        .collect();
    let script = import::conversation::substitute(&verb["model.script"].to_string(), &vars);
    for lit in ["10.00", "15.00", "rr-11", "rr-12"] {
        assert!(script.contains(lit), "verbatim replays {lit}: {script}");
    }
    let Binding::Literal { value: Value::Str(input) } = &out.recipes[0].graph.nodes[0].inputs["input"] else {
        panic!()
    };
    assert_eq!(
        import::conversation::substitute(input, &vars),
        conv["messages"][0]["content"].as_str().unwrap(),
        "the verbatim user turn is the supplied one"
    );
    let sub = resolve(&out.recipes[1].graph.nodes[0], &res).unwrap();
    assert_ne!(sub["vars.refund_request"], sub["vars.refund_request_2"], "each request varies separately");
}

#[test]
fn tests_import_and_the_no_test_fact() {
    let g = ProjectGraph {
        revision: ProjectRevision { digest: Digest::of(b"x"), vcs: None, inputs: vec![] },
        analyzer: "t".into(),
        modules: vec![],
        targets: vec![],
        ambiguities: vec![],
        gaps: vec![],
    };
    let (r, f) = import::tests::import(&g);
    assert!(r.is_empty() && f[0].kind == "no_tests");
}

#[test]
fn consumers_link_to_the_nearest_earlier_producer() {
    use geo_workloads::compose::as_consumer;
    // "ship" as imported: it creates its own order, then ships it.
    let mut create = new_node("create-order", "alice", Boundary::Http, "api:POST /orders");
    create.outputs.insert("order_id".into(), i("order"));
    let mut ship = new_node("ship", "sam", Boundary::Http, "api:POST /orders/{order_id}/ship");
    ship.inputs
        .insert("path.order_id".into(), Binding::Output { node: i("create-order"), path: vec!["order_id".into()] });
    let g = ActionGraph {
        id: i("s"),
        actors: vec![actor("alice", None), actor("sam", None)],
        slots: vec![slot("order", "entity:order")],
        nodes: vec![create, ship],
    };
    let ship = recipe("ship", g, vec![WorkloadSource::Schema], vec![], BTreeMap::new(), vec![]);
    let consumer = as_consumer(&ship);
    assert_eq!(consumer.graph.nodes.len(), 1);
    assert_eq!(consumer.graph.nodes[0].inputs["path.order_id"], Binding::Slot { slot: i("order") });
    assert_eq!(consumer.graph.actors.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["sam"]);
    // customer (produces) -> ship consumer -> another customer (produces) -> agent (consumes).
    let (c, a) = (two_step(), agent_refund());
    let parts = [
        Part { workflow: "w1", recipe: &c },
        Part { workflow: "w2", recipe: &consumer },
        Part { workflow: "w3", recipe: &c },
        Part { workflow: "w4", recipe: &a },
    ];
    let (links, notes) = contention_links(&parts);
    let g = compose("x", &parts, &links).unwrap();
    let from = |n: &str, k: &str| node(&g.graph, n).unwrap().inputs[k].clone();
    assert_eq!(
        from("w2/ship", "path.order_id"),
        Binding::Output { node: i("w1/place"), path: vec!["order_id".into()] }
    );
    assert_eq!(
        from("w4/refund", "input.refunds.0.order_id"),
        Binding::Output { node: i("w3/place"), path: vec!["order_id".into()] }
    );
    assert!(notes.iter().any(|n| n.contains("w3 produces it after w1")), "{notes:?}");
}

#[test]
fn the_port_an_image_sets_wins_over_the_default_in_the_source() {
    // The voting app's result service: `var port = process.env.PORT || 4000` in an image with `ENV PORT=80`.
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir(d.path().join("result")).unwrap();
    std::fs::write(d.path().join("result/server.js"), "var port = process.env.PORT || 4000;\nserver.listen(port);\n")
        .unwrap();
    std::fs::write(
        d.path().join("result/Dockerfile"),
        "FROM node:18-slim\nENV PORT=80\nEXPOSE 80\nCMD [\"node\", \"server.js\"]\n",
    )
    .unwrap();
    assert_eq!(import::routes::guess_port(d.path(), "result"), Some(80));
    // No Dockerfile: the source's own literal.
    std::fs::remove_file(d.path().join("result/Dockerfile")).unwrap();
    assert_eq!(import::routes::guess_port(d.path(), "result"), Some(4000));
}

#[test]
fn nest_uri_versioning_sits_between_the_global_prefix_and_the_controller_path() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "src/movies.controller.ts",
        "@Controller('movies')\nexport class MoviesController {\n  @Get()\n  list() {}\n}\n",
    );
    write(
        d.path(),
        "src/main.ts",
        "app.setGlobalPrefix(\"api\");\napp.enableVersioning({\n  type: VersioningType.URI,\n  defaultVersion: \"1\",\n});\nawait app.listen(8001);\n",
    );
    let api = import::routes::analyze(d.path(), ".", "app", &Config::default()).unwrap();
    assert_eq!(api.ops.iter().map(|o| o.key.as_str()).collect::<Vec<_>>(), ["app:GET /api/v1/movies"]);
}
