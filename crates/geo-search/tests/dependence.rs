//! Conservative dependence (qualification Q18): unknown footprints conflict
//! with everything in their namespace, predicate reads conflict with writes
//! that may match, order-sensitive monitors force dependence, and in each
//! case a reduced search still reaches the violation exhaustive search finds.

mod support;

use geo_contracts::*;
use geo_reference::model::{Expr, Instr, Model, Property, Verdict, check};
use geo_search::dependence::{Why, conflict, covers};
use geo_search::{Config, Dependence, End, Explorer, Monitor, conformance};
use std::collections::BTreeSet;
use support::*;

fn alt(name: &str, actor: &str, fps: Vec<Footprint>) -> Alternative {
    Alternative {
        id: id(name),
        op: OperationRef { boundary: Boundary::Custom, name: name.into() },
        actor: Some(id(actor)),
        footprints: fps,
        enabled_by: Some(vec![]),
        kind: None,
    }
}

fn f(ns: &str, access: Access, scope: FootprintScope) -> Footprint {
    Footprint { ns: ns.into(), access, scope }
}

fn exact(keys: &[&str]) -> FootprintScope {
    FootprintScope::Exact { keys: keys.iter().map(|k| vec![Value::str(*k)]).collect() }
}

fn int_range(low: Option<i128>, high: Option<i128>) -> FootprintScope {
    FootprintScope::Range { low: low.map(|l| vec![Value::int(l)]), high: high.map(|h| vec![Value::int(h)]) }
}

#[test]
fn unknown_scope_conflicts_with_everything_in_its_namespace_and_nothing_outside() {
    let unknown_read = f("db.orders", Access::Read, FootprintScope::Unknown);
    assert!(conflict(&unknown_read, &f("db.orders", Access::Read, exact(&["o1"]))), "reads included");
    assert!(conflict(&unknown_read, &f("db.orders", Access::Write, int_range(Some(1), Some(2)))));
    assert!(!conflict(&unknown_read, &f("db.payments", Access::Write, FootprintScope::Unknown)));
    // An alternative without footprints is unknown in every namespace.
    let d = Dependence::default();
    let blind = alt("a", "p", vec![]);
    let other = alt("b", "q", vec![f("mail.outbox", Access::Read, exact(&["m1"]))]);
    assert_eq!(d.dependent(&blind, &other), Some(Why::Unknown));
    let local = alt("c", "r", vec![f("local:r", Access::Write, exact(&[]))]);
    assert_eq!(d.dependent(&other, &local), None);
}

#[test]
fn predicate_reads_conflict_with_writes_that_may_match() {
    let scan = f("db.orders", Access::Read, FootprintScope::Predicate { expr: "status = 'open'".into() });
    assert!(conflict(&scan, &f("db.orders", Access::Write, exact(&["o9"]))), "any write in the namespace may match");
    assert!(conflict(&scan, &f("db.orders", Access::ReadWrite, int_range(None, None))));
    assert!(!conflict(&scan, &f("db.orders", Access::Read, exact(&["o9"]))), "read/read commutes");
    assert!(!conflict(&scan, &f("db.orders", Access::Read, FootprintScope::Predicate { expr: "true".into() })));
    assert!(conflict(&scan, &f("db.orders", Access::Write, FootprintScope::Predicate { expr: "false".into() })));
}

#[test]
fn ranges_are_inclusive_and_values_that_cannot_be_ordered_may_overlap() {
    let w = |s: FootprintScope| f("t", Access::Write, s);
    let key = |v: Value| FootprintScope::Exact { keys: vec![vec![v]] };
    assert!(conflict(&w(int_range(Some(1), Some(5))), &w(key(Value::int(5)))), "upper bound inclusive");
    assert!(conflict(&w(int_range(Some(1), Some(5))), &w(key(Value::int(1)))), "lower bound inclusive");
    assert!(!conflict(&w(int_range(Some(1), Some(5))), &w(key(Value::int(6)))));
    assert!(
        conflict(&w(int_range(Some(1), Some(5))), &w(key(Value::Dec("5.0".into())))),
        "exact numbers compare across kinds"
    );
    assert!(
        conflict(&w(int_range(Some(1), Some(5))), &w(key(Value::str("7")))),
        "a string cannot be ordered against ints"
    );
    assert!(conflict(&w(key(Value::int(1))), &w(key(Value::Dec("1.00".into())))));
    assert!(!conflict(&w(int_range(Some(1), Some(3))), &w(int_range(Some(4), None))));
    assert!(conflict(&w(int_range(Some(1), Some(4))), &w(int_range(Some(4), None))));
    // Coverage is strict: an access must be provably inside a declaration.
    assert!(covers(&[w(int_range(Some(1), Some(5)))], &w(key(Value::int(3)))));
    assert!(!covers(&[w(int_range(Some(1), Some(5)))], &w(key(Value::str("3")))));
    assert!(
        !covers(&[f("t", Access::Read, FootprintScope::Unknown)], &w(key(Value::int(3)))),
        "a declared read never covers a write"
    );
    assert!(covers(&[w(FootprintScope::Predicate { expr: "x".into() })], &f("t", Access::Read, key(Value::int(3)))));
    assert!(covers(&[], &w(FootprintScope::Unknown)), "no declaration is unknown everywhere");
}

#[test]
fn an_order_sensitive_monitor_forces_dependence_between_disjoint_effects() {
    let charge = alt("charge", "a", vec![f("effect:charge", Access::Write, exact(&["1"]))]);
    let refund = alt("refund", "b", vec![f("effect:refund", Access::Write, exact(&["1"]))]);
    let monitor = |order_sensitive| Monitor {
        id: "refund-after-charge".into(),
        namespaces: vec!["effect:charge".into(), "effect:refund".into()],
        ops: vec![],
        order_sensitive,
    };
    assert_eq!(Dependence::default().dependent(&charge, &refund), None);
    assert_eq!(Dependence::new(vec![monitor(false)]).dependent(&charge, &refund), None);
    assert_eq!(
        Dependence::new(vec![monitor(true)]).dependent(&charge, &refund),
        Some(Why::Monitor("refund-after-charge".into()))
    );
    // Monitors change the dependence digest pinned by a frontier.
    assert_ne!(Dependence::default().digest(), Dependence::new(vec![monitor(true)]).digest());
}

fn model(actors: Vec<Vec<Instr>>, initial: &[(&'static str, i64)]) -> Model {
    Model { initial: initial.iter().copied().collect(), actors }
}

/// Which properties some explored complete execution violates.
fn violated(
    m: &Model,
    props: &[Property],
    strategy: SearchStrategy,
    dependence: Dependence,
    make: impl Fn(Model) -> ModelAdapter,
) -> (BTreeSet<usize>, SearchReach) {
    let mut a = make(m.clone());
    let cfg = Config { campaign: id("q18"), strategy, seed: 3, budget: budget(10_000), dependence };
    let mut x = Explorer::new(cfg).unwrap();
    let mut out = BTreeSet::new();
    while let Some(t) = x.next_trial(&mut a) {
        assert!(matches!(t.end, End::Complete | End::SleepBlocked), "{:?}", t.end);
        if t.end == End::Complete {
            let e = a.execution();
            out.extend(props.iter().enumerate().filter(|(_, p)| check(p, &e) == Verdict::Violated).map(|(i, _)| i));
        }
    }
    (out, x.reach())
}

fn evidence_for(m: &Model, make: &impl Fn(Model) -> ModelAdapter) -> geo_search::Evidence {
    let r = conformance::check("q18-adapter", &mut make(m.clone()), budget(1_000));
    assert!(r.passed(), "{r:?}");
    r.evidence().unwrap()
}

#[test]
fn reductions_keep_an_order_sensitive_violation_only_with_its_monitor() {
    // A charges order 1, B refunds it. "Refund only after charge" is violated
    // by exactly one of the two orders; the effects touch different resources.
    let m = model(
        vec![
            vec![Instr::Effect { name: "charge", key: Expr::c(1) }, Instr::Write { var: "x", value: Expr::c(1) }],
            vec![Instr::Effect { name: "refund", key: Expr::c(1) }],
        ],
        &[("x", 0)],
    );
    let props = [Property::Precedes { first: "charge", then: "refund" }];
    let make = |m: Model| ModelAdapter::new(m, Fault::None, None);
    let ev = evidence_for(&m, &make);
    let monitor = Monitor {
        id: "refund-after-charge".into(),
        namespaces: vec!["effect:charge".into(), "effect:refund".into()],
        ops: vec![],
        order_sensitive: true,
    };
    let (want, _) = violated(&m, &props, SearchStrategy::Exhaustive, Dependence::default(), make);
    assert_eq!(want, BTreeSet::from([0]));
    for strategy in [SearchStrategy::SleepSets, SearchStrategy::SourceDpor] {
        let with = Dependence::new(vec![monitor.clone()]).with_evidence(ev.clone());
        let (got, reach) = violated(&m, &props, strategy, with, make);
        assert_eq!(got, want, "{}: the declared monitor keeps both orders", strategy.as_str());
        assert!(reach.finished);
        // Negative control: without the monitor the two effects commute for
        // the reduction, and the violating order is never explored.
        let (lost, reach) = violated(&m, &props, strategy, Dependence::default().with_evidence(ev.clone()), make);
        assert!(lost.is_empty(), "{}: expected the undeclared order-sensitive violation to be lost", strategy.as_str());
        assert!(reach.pruned > 0);
    }
}

/// B copies what it reads of x into y; A sets x = 1. FinalNot(y, 0) is
/// violated only when B reads before A writes.
fn read_before_write() -> (Model, [Property; 1]) {
    let a = vec![Instr::Write { var: "x", value: Expr::c(1) }, Instr::Effect { name: "mail", key: Expr::c(1) }];
    let b = vec![Instr::Read { var: "x", into: "l" }, Instr::Write { var: "y", value: Expr::l("l") }];
    (model(vec![a, b], &[("x", 0), ("y", 5)]), [Property::FinalNot { var: "y", bad: 0 }])
}

#[test]
fn unknown_and_predicate_footprints_keep_the_violation_under_reduction() {
    let (m, props) = read_before_write();
    let (want, _) = violated(&m, &props, SearchStrategy::Exhaustive, Dependence::default(), |m| {
        ModelAdapter::new(m, Fault::None, None)
    });
    assert_eq!(want, BTreeSet::from([0]));
    // The writer declares only "somewhere in state"; the reader declares a
    // predicate over state. Both are sound, and both keep the race.
    fn unknown_writes(a: &Alternative) -> Vec<Footprint> {
        a.footprints
            .iter()
            .map(|f| {
                if f.access == Access::Write && f.ns == "state" {
                    Footprint { scope: FootprintScope::Unknown, ..f.clone() }
                } else {
                    f.clone()
                }
            })
            .collect()
    }
    fn predicate_reads(a: &Alternative) -> Vec<Footprint> {
        a.footprints
            .iter()
            .map(|f| {
                if f.access == Access::Read {
                    Footprint { scope: FootprintScope::Predicate { expr: "value >= 0".into() }, ..f.clone() }
                } else {
                    f.clone()
                }
            })
            .collect()
    }
    for rewrite in [unknown_writes as fn(&Alternative) -> Vec<Footprint>, predicate_reads] {
        let make = move |m: Model| {
            let mut a = ModelAdapter::new(m, Fault::None, None);
            a.rewrite = Some(rewrite);
            a
        };
        let ev = evidence_for(&m, &make);
        for strategy in [SearchStrategy::SleepSets, SearchStrategy::SourceDpor] {
            let (got, reach) = violated(&m, &props, strategy, Dependence::default().with_evidence(ev.clone()), make);
            assert_eq!(got, want, "{}", strategy.as_str());
            assert!(reach.finished && reach.halted.is_none());
        }
    }
}
