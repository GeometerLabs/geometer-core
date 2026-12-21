//! Exhaustive-scheduler verdicts compared with hand-derived results.

use geo_reference::model::*;
use std::collections::BTreeMap;

fn init(pairs: &[(&'static str, i64)]) -> BTreeMap<&'static str, i64> {
    pairs.iter().copied().collect()
}

fn incr() -> Vec<Instr> {
    vec![
        Instr::Read { var: "x", into: "l" },
        Instr::Write { var: "x", value: Expr::Add(Box::new(Expr::l("l")), Box::new(Expr::c(1))) },
    ]
}

#[test]
fn lost_update_counts_match_hand_derivation() {
    // Two actors, two scheduling points each: C(4,2) = 6 interleavings. The
    // update is lost (x == 1) exactly when both reads precede both writes:
    // 2 read orders x 2 write orders = 4.
    let m = Model { initial: init(&[("x", 0)]), actors: vec![incr(), incr()] };
    let x = explore(&m, 1000);
    assert!(!x.truncated);
    assert_eq!(x.executions.len(), 6);
    let ones = x.executions.iter().filter(|e| e.final_state["x"] == 1).count();
    let twos = x.executions.iter().filter(|e| e.final_state["x"] == 2).count();
    assert_eq!((ones, twos), (4, 2));
    let s = summarize(&Property::FinalNot { var: "x", bad: 1 }, &x);
    assert_eq!(s.get("violated"), Some(&4));
}

#[test]
fn rolled_back_write_is_never_committed_or_visible() {
    // A: begin, write stock=-1, abort (3 points); B: read stock (1 point):
    // C(4,1) = 4 executions. B never reads -1 and committed stock stays >= 0,
    // although every execution contains a buffered write of -1.
    let a = vec![Instr::Begin, Instr::Write { var: "stock", value: Expr::c(-1) }, Instr::Abort];
    let b = vec![Instr::Read { var: "stock", into: "s" }];
    let m = Model { initial: init(&[("stock", 5)]), actors: vec![a, b] };
    let x = explore(&m, 1000);
    assert_eq!(x.executions.len(), 4);
    for e in &x.executions {
        assert!(e.history.iter().any(|ev| ev.kind == EventKind::BufferedWrite { var: "stock", value: -1 }));
        assert!(!e.history.iter().any(|ev| matches!(ev.kind, EventKind::CommittedWrite { .. })));
        assert!(e.history.iter().all(|ev| ev.kind != EventKind::Read { var: "stock", value: -1 }));
        assert_eq!(e.final_state["stock"], 5);
    }
    // No committed write at all: a bound on committed writes is unexercised, not satisfied.
    let s = summarize(&Property::AlwaysInRange { var: "stock", min: 0, max: i64::MAX }, &x);
    assert_eq!(s.get("unexercised"), Some(&4));
}

#[test]
fn committed_write_visibility_matches_hand_derivation() {
    // A: begin, write x=5, commit; B: read x. B sees 5 only when its read is
    // scheduled after A's commit: 1 of the 4 positions.
    let a = vec![Instr::Begin, Instr::Write { var: "x", value: Expr::c(5) }, Instr::Commit];
    let b = vec![Instr::Read { var: "x", into: "v" }];
    let m = Model { initial: init(&[("x", 0)]), actors: vec![a, b] };
    let x = explore(&m, 1000);
    assert_eq!(x.executions.len(), 4);
    let saw5 = x
        .executions
        .iter()
        .filter(|e| e.history.iter().any(|ev| ev.actor == 1 && ev.kind == EventKind::Read { var: "x", value: 5 }))
        .count();
    assert_eq!(saw5, 1);
}

#[test]
fn dynamic_branch_spawns_actor_absent_from_other_traces() {
    // A: read flag; if flag == 1 spawn C { write x = 99 }. B: write flag = 1.
    // Two executions: A-then-B (no spawn, x = 0) and B-then-A (C spawned,
    // x = 99). The violating actor exists only on the second branch.
    let c = vec![Instr::Write { var: "x", value: Expr::c(99) }];
    let a = vec![
        Instr::Read { var: "flag", into: "f" },
        Instr::JumpIfNot { cond: Expr::Eq(Box::new(Expr::l("f")), Box::new(Expr::c(1))), target: 3 },
        Instr::Spawn { program: c },
    ];
    let b = vec![Instr::Write { var: "flag", value: Expr::c(1) }];
    let m = Model { initial: init(&[("flag", 0), ("x", 0)]), actors: vec![a, b] };
    let x = explore(&m, 1000);
    assert_eq!(x.executions.len(), 2);
    let counts: Vec<usize> = x.executions.iter().map(|e| e.actor_count).collect();
    assert!(counts.contains(&2) && counts.contains(&3));
    let s = summarize(&Property::FinalNot { var: "x", bad: 99 }, &x);
    assert_eq!((s.get("violated"), s.get("satisfied")), (Some(&1), Some(&1)));
}

fn purchase(order: i64) -> Vec<Instr> {
    // read stock; if stock > 0 { charge(order); write stock = stock - 1 }
    vec![
        Instr::Read { var: "stock", into: "s" },
        Instr::JumpIfNot { cond: Expr::Gt(Box::new(Expr::l("s")), Box::new(Expr::c(0))), target: 4 },
        Instr::Effect { name: "charge", key: Expr::c(order) },
        Instr::Write { var: "stock", value: Expr::Sub(Box::new(Expr::l("s")), Box::new(Expr::c(1))) },
    ]
}

#[test]
fn inventory_double_charge_matches_hand_derivation() {
    // Two purchases, stock = 1. If one purchase finishes before the other
    // reads, the second sees 0 and stops: 2 executions, both conserving.
    // Otherwise both read 1 and both charge: the remaining interleavings of
    // two 3-step sequences, C(6,3) - 2 = 18, all violating conservation
    // (2 charges + final stock 0 != 1). Total 20, violating 18.
    let m = Model { initial: init(&[("stock", 1)]), actors: vec![purchase(1), purchase(2)] };
    let x = explore(&m, 1000);
    assert_eq!(x.executions.len(), 20);
    let s = summarize(&Property::Conserves { name: "charge", var: "stock", total: 1 }, &x);
    assert_eq!((s.get("violated"), s.get("satisfied")), (Some(&18), Some(&2)));
    // Different orders: at-most-once per order key is never violated, and stock never goes negative.
    let s = summarize(&Property::AtMostOnce { name: "charge" }, &x);
    assert_eq!(s.get("violated"), None);
    let s = summarize(&Property::AlwaysInRange { var: "stock", min: 0, max: 1 }, &x);
    assert_eq!(s.get("violated"), None);
}

#[test]
fn bound_is_reported_not_hidden() {
    let m = Model { initial: init(&[("x", 0)]), actors: vec![incr(), incr(), incr()] };
    let x = explore(&m, 10);
    assert!(x.truncated);
    assert_eq!(x.executions.len(), 10);
    // 3 actors x 2 points: 6!/(2!2!2!) = 90 when unbounded.
    assert_eq!(explore(&m, 1000).executions.len(), 90);
}

#[test]
fn stepping_reproduces_every_enumerated_execution() {
    // Run (the stepping API adapters drive) and explore (the enumeration)
    // share semantics: replaying each schedule gives the same history, final
    // state and actor count, including actors spawned on one branch only.
    let c = vec![Instr::Write { var: "x", value: Expr::c(99) }];
    let a = vec![
        Instr::Read { var: "flag", into: "f" },
        Instr::JumpIfNot { cond: Expr::Eq(Box::new(Expr::l("f")), Box::new(Expr::c(1))), target: 3 },
        Instr::Spawn { program: c },
        Instr::Begin,
        Instr::Write { var: "x", value: Expr::Add(Box::new(Expr::l("f")), Box::new(Expr::c(1))) },
        Instr::Commit,
    ];
    let b = vec![Instr::Write { var: "flag", value: Expr::c(1) }, Instr::Effect { name: "e", key: Expr::c(3) }];
    let m = Model { initial: init(&[("flag", 0), ("x", 0)]), actors: vec![a, b] };
    let x = explore(&m, 1000);
    assert!(!x.truncated && x.executions.len() > 2);
    assert!(x.executions.iter().any(|e| e.actor_count == 3) && x.executions.iter().any(|e| e.actor_count == 2));
    for e in &x.executions {
        let mut r = Run::new(&m);
        for &a in &e.schedule {
            assert!(r.next(a).is_some());
            r.step(a);
        }
        assert!(r.enabled().is_empty());
        let got = r.execution();
        assert_eq!(
            (got.history, got.final_state, got.actor_count),
            (e.history.clone(), e.final_state.clone(), e.actor_count)
        );
    }
}

#[test]
fn precedes_is_order_sensitive_and_unexercised_without_its_effect() {
    // charge(1) and refund(1) by different actors: 2 orders, 1 violating.
    let m = Model {
        initial: init(&[]),
        actors: vec![
            vec![Instr::Effect { name: "charge", key: Expr::c(1) }],
            vec![Instr::Effect { name: "refund", key: Expr::c(1) }],
        ],
    };
    let x = explore(&m, 100);
    let s = summarize(&Property::Precedes { first: "charge", then: "refund" }, &x);
    assert_eq!((s.get("violated"), s.get("satisfied")), (Some(&1), Some(&1)));
    let only_charge =
        Model { initial: init(&[]), actors: vec![vec![Instr::Effect { name: "charge", key: Expr::c(1) }]] };
    let s = summarize(&Property::Precedes { first: "charge", then: "refund" }, &explore(&only_charge, 10));
    assert_eq!(s.get("unexercised"), Some(&1));
}
