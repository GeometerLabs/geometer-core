//! The three R1 semantic fixtures: decode their contract records and check
//! the reference history interpreter reproduces the expected verdicts.

use geo_contracts::json::{Json, parse};
use geo_contracts::*;
use geo_reference::history::{HistoryRule, evaluate};

fn load(name: &str) -> Json {
    let p = format!("{}/../../contracts/fixtures/semantic/{name}.json", env!("CARGO_MANIFEST_DIR"));
    parse(&std::fs::read(p).unwrap()).unwrap()
}

fn field<'a>(j: &'a Json, k: &str) -> &'a Json {
    match j {
        Json::Obj(m) => &m[k],
        _ => panic!("not an object"),
    }
}

fn s(j: &Json, k: &str) -> String {
    match field(j, k) {
        Json::Str(s) => s.clone(),
        _ => panic!("{k} not a string"),
    }
}

fn rule(j: &Json) -> HistoryRule {
    let b = |k: &str| Boundary::parse(&s(j, k)).unwrap();
    match s(j, "kind").as_str() {
        "at_most_once_effect" => {
            HistoryRule::AtMostOnceEffect { boundary: b("boundary"), op: s(j, "op"), kind: s(j, "entity_kind") }
        }
        "at_most_once_success" => HistoryRule::AtMostOnceSuccess { op: s(j, "op"), kind: s(j, "entity_kind") },
        "value_equals" => HistoryRule::ValueEquals {
            boundary: b("boundary"),
            op: s(j, "op"),
            field: s(j, "field"),
            value: Value::from_json(field(j, "value"), "$").unwrap(),
        },
        other => panic!("unknown rule {other}"),
    }
}

fn run(name: &str) -> usize {
    let f = load(name);
    let _graph = ActionGraph::from_json(field(&f, "graph"), "$.graph").unwrap();
    let Json::Arr(obs) = field(&f, "observations") else { panic!() };
    let obs: Vec<Observation> = obs.iter().map(|o| Observation::from_json(o, "$").unwrap()).collect();
    let Json::Arr(ex) = field(&f, "expectations") else { panic!() };
    for e in ex {
        let scope = match field(e, "scope") {
            Json::Null => None,
            j => Some(EntityRef::from_json(j, "$").unwrap()),
        };
        let got = evaluate(&rule(field(e, "rule")), &obs, scope.as_ref());
        assert_eq!(got.as_str(), s(e, "verdict"), "{name}: {:?} scope {:?}", field(e, "rule"), scope);
    }
    ex.len()
}

#[test]
fn http_only_service() {
    assert_eq!(run("http-only-seat-reservation"), 3);
}

#[test]
fn cli_without_database() {
    assert_eq!(run("cli-no-database"), 4);
}

#[test]
fn two_actor_transactional_committed_aborted_unknown_noop() {
    assert_eq!(run("two-actor-transactional"), 5);
}
