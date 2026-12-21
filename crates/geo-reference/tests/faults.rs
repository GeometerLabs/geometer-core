//! R7 reference semantics: injected faults, redelivery, crash/restart,
//! virtual-time timers, leases and data choices, with execution counts and
//! verdicts derived by hand. Each fault scenario has a control without the
//! fault (the violation disappears) and a handled variant (idempotency,
//! fencing, receipt lookup) whose faults happen and violate nothing.

use geo_reference::model::*;
use std::collections::BTreeMap;

fn init(pairs: &[(&'static str, i64)]) -> BTreeMap<&'static str, i64> {
    pairs.iter().copied().collect()
}

fn eq(a: Expr, b: Expr) -> Expr {
    Expr::Eq(Box::new(a), Box::new(b))
}

fn call(tool: &'static str, keys: &[i64], idem: bool, into: &'static str) -> Instr {
    Instr::Call { tool, keys: keys.iter().map(|&k| Expr::c(k)).collect(), idem, fence: None, into }
}

fn verdicts(p: &Property, x: &Exploration) -> (usize, usize, usize) {
    let s = summarize(p, x);
    let g = |k| s.get(k).copied().unwrap_or(0);
    (g("violated"), g("satisfied"), g("unexercised"))
}

/// call; if it timed out, retry once.
fn retrying(tool: &'static str, keys: &[i64], idem: bool) -> Vec<Instr> {
    vec![
        call(tool, keys, idem, "r"),
        Instr::JumpIfNot { cond: eq(Expr::l("r"), Expr::c(REPLY_TIMEOUT)), target: 3 },
        call(tool, keys, idem, "r"),
    ]
}

fn one(actor: Vec<Instr>) -> Model {
    Model { initial: init(&[]), actors: vec![actor] }
}

#[test]
fn lost_reply_and_blind_retry_duplicate_an_effect_unless_the_provider_deduplicates() {
    let faults = Faults { lost_request: true, lost_reply: true, per_actor: 1, ..Faults::none() };
    let p = Property::AtMostOnce { name: "refund" };
    // First call: ok, lost request, or lost reply (3 moves); the retry after
    // a fault has no budget left: 3 executions. Only the lost reply commits
    // before the retry, so exactly one execution refunds twice.
    let blind = explore_with(&one(retrying("refund", &[1], false)), &faults, 100);
    assert_eq!(blind.executions.len(), 3);
    assert_eq!(verdicts(&p, &blind), (1, 2, 0));
    let dup = blind.executions.iter().find(|e| check(&p, e) == Verdict::Violated).unwrap();
    assert_eq!(dup.moves, vec![Move::Fault(0, Injected::LostReply), Move::Step(0)]);
    assert!(dup.history.iter().any(|e| e.kind == EventKind::TimedOut { name: "refund", committed: 1 }));
    // Handled: an idempotency key makes the retry a replay. Faults still
    // happen (both timed out) and nothing is violated.
    let idem = explore_with(&one(retrying("refund", &[1], true)), &faults, 100);
    assert_eq!(verdicts(&p, &idem), (0, 3, 0));
    assert!(
        idem.executions.iter().any(|e| e.history.iter().any(|ev| matches!(ev.kind, EventKind::Deduplicated { .. })))
    );
    // Control: without fault alternatives the duplicate is unreachable.
    assert_eq!(verdicts(&p, &explore(&one(retrying("refund", &[1], false)), 100)), (0, 1, 0));
}

#[test]
fn a_transport_duplicate_is_one_effect_only_with_an_idempotency_key() {
    let faults = Faults { duplicate: true, per_actor: 1, ..Faults::none() };
    let p = Property::AtMostOnce { name: "charge" };
    let x = explore_with(&one(vec![call("charge", &[4], false, "r")]), &faults, 10);
    assert_eq!((x.executions.len(), verdicts(&p, &x)), (2, (1, 1, 0)));
    let x = explore_with(&one(vec![call("charge", &[4], true, "r")]), &faults, 10);
    assert_eq!(verdicts(&p, &x), (0, 2, 0));
}

#[test]
fn retry_after_a_partial_effect_keeps_logical_counts_only_when_idempotent() {
    // A two-part call (ship items 1 and 2). Partial(1) commits item 1 and
    // loses the reply; the retry resends both.
    let faults = Faults { partial: true, per_actor: 1, ..Faults::none() };
    let p = Property::AtMostOnce { name: "ship" };
    let x = explore_with(&one(retrying("ship", &[1, 2], false)), &faults, 10);
    assert_eq!((x.executions.len(), verdicts(&p, &x)), (2, (1, 1, 0)));
    let x = explore_with(&one(retrying("ship", &[1, 2], true)), &faults, 10);
    assert_eq!(verdicts(&p, &x), (0, 2, 0));
    for e in &x.executions {
        // Every item shipped exactly once: logical counts, not attempts.
        let mut n: BTreeMap<i64, usize> = BTreeMap::new();
        for ev in &e.history {
            if let EventKind::Effect { name: "ship", key } = ev.kind {
                *n.entry(key).or_default() += 1;
            }
        }
        assert_eq!(n, BTreeMap::from([(1, 1), (2, 1)]));
    }
}

fn consumer(idem: bool) -> Vec<Instr> {
    // loop { m = recv(orders); ship(m); ack(orders) }
    let ship = if idem {
        Instr::Call { tool: "ship", keys: vec![Expr::l("m")], idem: true, fence: None, into: "r" }
    } else {
        Instr::Effect { name: "ship", key: Expr::l("m") }
    };
    vec![
        Instr::Recv { queue: "orders", into: "m" },
        ship,
        Instr::Ack { queue: "orders" },
        Instr::JumpIfNot { cond: Expr::c(0), target: 0 },
    ]
}

fn producer() -> Vec<Instr> {
    vec![Instr::Send { queue: "orders", value: Expr::c(7) }]
}

#[test]
fn ack_loss_and_crash_redeliver_and_a_non_idempotent_consumer_ships_twice() {
    let p = Property::AtMostOnce { name: "ship" };
    let m = Model { initial: init(&[]), actors: vec![producer(), consumer(false)] };
    // Ack loss only: the consumer acks normally or loses its ack (then the
    // redelivered message is shipped again): 2 executions, 1 duplicate.
    let x = explore_with(&m, &Faults { ack_loss: true, per_actor: 1, ..Faults::none() }, 100);
    assert_eq!((x.executions.len(), verdicts(&p, &x)), (2, (1, 1, 0)));
    let redelivered =
        |e: &Execution| e.history.iter().any(|ev| matches!(ev.kind, EventKind::Delivered { redelivered: true, .. }));
    assert!(x.executions.iter().all(|e| redelivered(e) == (check(&p, e) == Verdict::Violated)));
    // The consumer waits on the empty queue at the end of every execution.
    assert!(x.executions.iter().all(|e| e.blocked == vec![1]));
    // With crashes as well: the producer may crash before sending (2 ways);
    // the consumer crashes at its receive, before shipping, after shipping
    // (holding the message), loses the ack, or neither (5 ways): 10
    // executions. Crashing after shipping or losing the ack ships twice.
    let all = Faults { ack_loss: true, crash: true, per_actor: 1, ..Faults::none() };
    let x = explore_with(&m, &all, 100);
    assert_eq!((x.executions.len(), verdicts(&p, &x)), (10, (4, 6, 0)));
    // Handled: shipping with an idempotency key (the message value) keeps
    // one logical effect however often the message is delivered.
    let handled = Model { initial: init(&[]), actors: vec![producer(), consumer(true)] };
    let x = explore_with(&handled, &all, 100);
    assert_eq!((x.executions.len(), verdicts(&p, &x)), (10, (0, 10, 0)));
    assert_eq!(x.executions.iter().filter(|e| redelivered(e)).count(), 6);
    // Control: without faults nothing is redelivered.
    let x = explore(&m, 100);
    assert_eq!((x.executions.len(), verdicts(&p, &x)), (1, (0, 1, 0)));
}

#[test]
fn crash_after_provider_commit_before_the_local_receipt_needs_reconciliation() {
    // Q60 in the model. Blind: refund, then record done. A crash before the
    // record restarts the program and refunds again.
    let p = Property::AtMostOnce { name: "refund" };
    let crash = Faults { crash: true, per_actor: 1, ..Faults::none() };
    let blind = one(vec![call("refund", &[1], false, "r"), Instr::Write { var: "done", value: Expr::c(1) }]);
    let x = explore_with(&blind, &crash, 10);
    // Crash at the call, at the record, or not at all.
    assert_eq!((x.executions.len(), verdicts(&p, &x)), (3, (1, 2, 0)));
    // Reconciled: look the intent up in the provider's own ledger first.
    let reconciled = one(vec![
        Instr::Lookup { tool: "refund", key: Expr::c(1), into: "seen" },
        Instr::JumpIfNot { cond: eq(Expr::l("seen"), Expr::c(0)), target: 3 },
        call("refund", &[1], false, "r"),
        Instr::Write { var: "done", value: Expr::c(1) },
    ]);
    let x = explore_with(&reconciled, &crash, 10);
    assert_eq!((x.executions.len(), verdicts(&p, &x)), (4, (0, 4, 0)));
    // Every execution keeps its durable effect: the refund committed once.
    assert!(x.executions.iter().all(|e| e.final_state.get("done") == Some(&1)));
}

#[test]
fn a_crash_loses_locals_and_the_open_transaction_but_keeps_durable_state() {
    let a = vec![
        Instr::Write { var: "x", value: Expr::c(1) },
        Instr::Begin,
        Instr::Write { var: "y", value: Expr::c(5) },
        Instr::Commit,
    ];
    let x = explore_with(&one(a), &Faults { crash: true, per_actor: 1, ..Faults::none() }, 10);
    // A crash before any of the four points, or none: 5 executions.
    assert_eq!(x.executions.len(), 5);
    for e in &x.executions {
        assert_eq!(e.final_state, init(&[("x", 1), ("y", 5)]));
        let crashed_in_txn = e.moves.first() != Some(&Move::Fault(0, Injected::Crash))
            && e.moves.iter().position(|m| *m == Move::Fault(0, Injected::Crash)).is_some_and(|i| i >= 2);
        // A crash inside the transaction discards the buffered write: y is
        // written twice as buffered but committed once.
        let committed_y =
            e.history.iter().filter(|ev| matches!(ev.kind, EventKind::CommittedWrite { var: "y", .. })).count();
        assert_eq!(committed_y, 1, "{crashed_in_txn}");
    }
}

#[test]
fn timers_expire_in_virtual_time_order_and_never_after_cancellation() {
    // Two timers armed by one actor: the earlier deadline always expires first.
    let a = vec![
        Instr::Arm { timer: "slow", after: 5, var: "s", value: 1 },
        Instr::Arm { timer: "fast", after: 3, var: "f", value: 1 },
    ];
    let x = explore_with(&one(a), &Faults::none(), 10);
    // After the first arm, "slow" may expire before the second arm (then
    // "fast" is due at 5 + 3): 2 executions.
    assert_eq!(x.executions.len(), 2);
    for e in &x.executions {
        let fired: Vec<&str> = e
            .history
            .iter()
            .filter_map(|ev| match ev.kind {
                EventKind::TimerFired { timer } => Some(timer),
                _ => None,
            })
            .collect();
        let early = e.moves[1] == Move::Fire("slow");
        assert_eq!(fired, if early { vec!["slow", "fast"] } else { vec!["fast", "slow"] });
        assert_eq!(e.final_state, init(&[("f", 1), ("s", 1)]));
    }
    // Cancel racing expiry: cancelled first (no expiry, ok = 1) or expired
    // first (the cancel reports 0). Never both.
    let b = vec![
        Instr::Arm { timer: "approval", after: 5, var: "approved", value: 0 },
        Instr::Cancel { timer: "approval", into: "c" },
    ];
    let m = Model { initial: init(&[("approved", 1)]), actors: vec![b] };
    let x = explore_with(&m, &Faults::none(), 10);
    assert_eq!(x.executions.len(), 2);
    for e in &x.executions {
        let fired = e.history.iter().any(|ev| matches!(ev.kind, EventKind::TimerFired { .. }));
        let ok = e.history.iter().any(|ev| ev.kind == EventKind::TimerCancelled { timer: "approval", ok: true });
        assert!(fired != ok, "{:?}", e.moves);
        assert_eq!(e.final_state["approved"], if fired { 0 } else { 1 });
    }
    // Stepping: after the cancellation the expiry is no longer a move.
    let mut r = Run::new(&m);
    r.step(0);
    assert!(r.moves().contains(&Move::Fire("approval")));
    r.step(0);
    assert!(r.moves().is_empty());
    assert_eq!(r.timers()["approval"].state, TimerState::Cancelled);
}

fn agent(fenced: bool) -> Vec<Instr> {
    // Checks the approval, then refunds (check-then-act), or lets the
    // provider check it at dispatch (fenced).
    let refund = Instr::Call {
        tool: "refund",
        keys: vec![Expr::c(1)],
        idem: false,
        fence: fenced.then(|| ("approval", Expr::c(1))),
        into: "r",
    };
    vec![
        Instr::Read { var: "approval", into: "ok" },
        Instr::JumpIfNot { cond: eq(Expr::l("ok"), Expr::c(1)), target: 3 },
        refund,
    ]
}

#[test]
fn an_approval_expiring_between_check_and_dispatch_is_caught_and_fencing_handles_it() {
    let expiry = vec![Instr::Arm { timer: "approval", after: 30, var: "approval", value: 0 }];
    let p = Property::EffectRequires { effect: "refund", var: "approval", value: 1 };
    let m = Model { initial: init(&[("approval", 1)]), actors: vec![agent(false), expiry.clone()] };
    let x = explore_with(&m, &Faults::none(), 100);
    let (v, s, u) = verdicts(&p, &x);
    assert!(v > 0 && s > 0 && u > 0, "{:?}", (v, s, u));
    // Every violation has the expiry between the agent's read and its refund.
    for e in x.executions.iter().filter(|e| check(&p, e) == Verdict::Violated) {
        let at = |m: Move| e.moves.iter().position(|x| *x == m).unwrap();
        let (read, fire) = (e.moves.iter().position(|m| *m == Move::Step(0)).unwrap(), at(Move::Fire("approval")));
        let refund = e.moves.iter().rposition(|m| *m == Move::Step(0)).unwrap();
        assert!(read < fire && fire < refund);
    }
    let fenced = Model { initial: init(&[("approval", 1)]), actors: vec![agent(true), expiry] };
    let x = explore_with(&fenced, &Faults::none(), 100);
    assert_eq!(verdicts(&p, &x).0, 0);
    assert!(x.executions.iter().any(|e| e.history.iter().any(|ev| ev.kind == EventKind::Rejected { name: "refund" })));
}

fn worker(token: i64, fenced: bool) -> Vec<Instr> {
    // Acquire the lease (lease = token), arm its expiry, then work under
    // the token (the work is keyed by the token it relies on).
    vec![
        Instr::Cas { var: "lease", expect: Expr::c(0), new: Expr::c(token), into: "got" },
        Instr::JumpIfNot { cond: eq(Expr::l("got"), Expr::c(1)), target: 3 },
        Instr::Arm { timer: "lease", after: 10, var: "lease", value: 0 },
        Instr::JumpIfNot { cond: eq(Expr::l("got"), Expr::c(1)), target: 5 },
        Instr::Call {
            tool: "work",
            keys: vec![Expr::c(token)],
            idem: false,
            fence: fenced.then(|| ("lease", Expr::c(token))),
            into: "r",
        },
    ]
}

#[test]
fn a_stale_lease_holder_resuming_acts_without_its_lease_unless_the_provider_fences_it() {
    let p = Property::HeldBy { effect: "work", var: "lease" };
    let m = Model { initial: init(&[("lease", 0)]), actors: vec![worker(1, false), worker(2, false)] };
    let x = explore_with(&m, &Faults::none(), 1000);
    let (v, s, _) = verdicts(&p, &x);
    assert!(v > 0 && s > 0);
    // The violation needs the holder's lease to expire before it works (it
    // resumes with a stale token, possibly after the other worker acquired).
    for e in x.executions.iter().filter(|e| check(&p, e) == Verdict::Violated) {
        assert!(e.moves.contains(&Move::Fire("lease")), "{:?}", e.moves);
    }
    let fenced = Model { initial: init(&[("lease", 0)]), actors: vec![worker(1, true), worker(2, true)] };
    let x = explore_with(&fenced, &Faults::none(), 1000);
    assert_eq!(verdicts(&p, &x).0, 0);
    assert!(x.executions.iter().any(|e| e.history.iter().any(|ev| ev.kind == EventKind::Rejected { name: "work" })));
}

#[test]
fn refund_and_shipment_race_on_check_then_act_and_a_claim_excludes_it() {
    let p = Property::Exclusive { a: "refund", b: "ship" };
    let act = |check: &'static str, mark: &'static str, effect: &'static str| {
        vec![
            Instr::Read { var: check, into: "seen" },
            Instr::JumpIfNot { cond: eq(Expr::l("seen"), Expr::c(0)), target: 4 },
            Instr::Effect { name: effect, key: Expr::c(1) },
            Instr::Write { var: mark, value: Expr::c(1) },
        ]
    };
    let m = Model {
        initial: init(&[("refunded", 0), ("shipped", 0)]),
        actors: vec![act("shipped", "refunded", "refund"), act("refunded", "shipped", "ship")],
    };
    let (v, s, _) = verdicts(&p, &explore(&m, 1000));
    assert!(v > 0 && s > 0);
    let claim = |value: i64, effect: &'static str| {
        vec![
            Instr::Cas { var: "order", expect: Expr::c(0), new: Expr::c(value), into: "won" },
            Instr::JumpIfNot { cond: eq(Expr::l("won"), Expr::c(1)), target: 3 },
            Instr::Effect { name: effect, key: Expr::c(1) },
        ]
    };
    let m = Model { initial: init(&[("order", 0)]), actors: vec![claim(1, "refund"), claim(2, "ship")] };
    let x = explore_with(&m, &Faults { crash: true, per_actor: 1, ..Faults::none() }, 1000);
    assert_eq!(verdicts(&p, &x).0, 0);
}

#[test]
fn recorded_choices_branch_and_an_unrecorded_request_blocks() {
    // The recorded model responses to one request: 0 = answer, 1 = email an
    // outsider. The email happens only on its branch.
    let a = vec![
        Instr::Choose { slot: "model", options: vec![0, 1], into: "resp" },
        Instr::JumpIfNot { cond: eq(Expr::l("resp"), Expr::c(1)), target: 3 },
        Instr::Effect { name: "email", key: Expr::c(666) },
    ];
    let x = explore(&one(a), 10);
    assert_eq!(x.executions.len(), 2);
    assert_eq!(
        x.executions.iter().filter(|e| e.history.iter().any(|v| matches!(v.kind, EventKind::Effect { .. }))).count(),
        1
    );
    assert_eq!(x.executions[0].moves, vec![Move::Pick(0, 0)]);
    // No recorded response for the request: the actor blocks; nothing is invented.
    let b = vec![
        Instr::Choose { slot: "model", options: vec![], into: "resp" },
        Instr::Effect { name: "email", key: Expr::c(1) },
    ];
    let x = explore(&one(b), 10);
    assert_eq!(x.executions.len(), 1);
    assert_eq!(x.executions[0].blocked, vec![0]);
    assert!(x.executions[0].history.is_empty());
}

#[test]
fn a_shared_fault_budget_bounds_faults_per_execution() {
    let m = Model {
        initial: init(&[]),
        actors: vec![vec![call("a", &[1], false, "r")], vec![call("b", &[1], false, "r")]],
    };
    let per = Faults { lost_request: true, per_actor: 1, ..Faults::none() };
    let shared = Faults { total: Some(1), ..per.clone() };
    let faults = |e: &Execution| e.moves.iter().filter(|m| matches!(m, Move::Fault(..))).count();
    let x = explore_with(&m, &per, 100);
    // Each actor: ok or lost (2 x 2 outcomes) in 2 orders: 8.
    assert_eq!(x.executions.len(), 8);
    assert_eq!(x.executions.iter().map(faults).max(), Some(2));
    let y = explore_with(&m, &shared, 100);
    // Both lost is excluded: 2 orders x 3 outcome pairs = 6.
    assert_eq!(y.executions.len(), 6);
    assert_eq!(y.executions.iter().map(faults).max(), Some(1));
}

#[test]
fn stepping_reproduces_every_enumerated_execution_with_faults() {
    let m = Model {
        initial: init(&[("lease", 0), ("approval", 1)]),
        actors: vec![producer(), consumer(false), worker(1, false)],
    };
    let f = Faults { crash: true, ack_loss: true, lost_reply: true, per_actor: 1, total: Some(1), ..Faults::none() };
    let x = explore_with(&m, &f, 100_000);
    assert!(!x.truncated && x.executions.len() > 100, "{}", x.executions.len());
    for e in x.executions.iter().step_by(7) {
        let mut r = Run::with_faults(&m, &f);
        for &mv in &e.moves {
            assert!(r.moves().contains(&mv));
            r.apply(mv);
        }
        assert!(r.moves().is_empty());
        let got = r.execution();
        assert_eq!(
            (got.history, got.final_state, got.blocked),
            (e.history.clone(), e.final_state.clone(), e.blocked.clone())
        );
    }
    // Without faults, timers, queues or choices the moves are the old steps.
    let plain = explore(&one(vec![Instr::Write { var: "x", value: Expr::c(1) }]), 10);
    assert_eq!(plain.executions[0].moves, vec![Move::Step(0)]);
    assert_eq!(plain.executions[0].schedule, vec![0]);
}
