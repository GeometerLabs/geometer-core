//! R7 exit scenarios searched through the protocol (finite models, not live
//! adapters): lost-ack refund, repeated message, expired approval, stale
//! worker, refund/shipment, crash between provider commit and local receipt,
//! partial effect, timer cancellation and recorded choices. Each has a
//! handled variant (faults explored and acknowledged, nothing violated: a
//! handled fault is not a finding) and a control that loses the violation
//! when the adapter cannot offer the fault or select the timer, and says so
//! (Q22's explicitly unsupported control). Also: conformance rejects crash
//! footprints that omit what a crash redelivers and receives that hide the
//! send that enabled them, and resume keeps choice counts and exclusions.

mod support;

use geo_contracts::*;
use geo_reference::model::{Expr, Faults, Injected, Instr, Model, Property, REPLY_TIMEOUT, Verdict, check};
use geo_search::ledger::{Ledger, Nonconformance};
use geo_search::{Config, Dependence, End, Explorer, Monitor, conformance};
use std::collections::{BTreeMap, BTreeSet};
use support::*;

const STRATEGIES: [SearchStrategy; 3] =
    [SearchStrategy::Exhaustive, SearchStrategy::SleepSets, SearchStrategy::SourceDpor];

fn eq(a: Expr, b: Expr) -> Expr {
    Expr::Eq(Box::new(a), Box::new(b))
}

fn model(actors: Vec<Vec<Instr>>, initial: &[(&'static str, i64)]) -> Model {
    Model { initial: initial.iter().copied().collect(), actors }
}

fn call(tool: &'static str, keys: &[i64], idem: bool) -> Instr {
    Instr::Call { tool, keys: keys.iter().map(|&k| Expr::c(k)).collect(), idem, fence: None, into: "r" }
}

/// call; retry once if it timed out.
fn retrying(tool: &'static str, keys: &[i64], idem: bool) -> Vec<Instr> {
    vec![
        call(tool, keys, idem),
        Instr::JumpIfNot { cond: eq(Expr::l("r"), Expr::c(REPLY_TIMEOUT)), target: 3 },
        call(tool, keys, idem),
    ]
}

struct Scenario {
    model: Model,
    faults: Faults,
    properties: Vec<Property>,
    monitors: Vec<Monitor>,
    uncontrolled: Vec<&'static str>,
    unsupported: Vec<Injected>,
}

impl Scenario {
    fn new(model: Model, faults: Faults, properties: Vec<Property>) -> Self {
        Scenario { model, faults, properties, monitors: vec![], uncontrolled: vec![], unsupported: vec![] }
    }
    fn adapter(&self) -> ModelAdapter {
        let mut a = ModelAdapter::new(self.model.clone(), Fault::None, None).with_faults(self.faults.clone());
        a.uncontrolled = self.uncontrolled.clone();
        a.unsupported = self.unsupported.clone();
        a
    }
}

struct Found {
    /// Properties violated by some explored execution.
    violated: BTreeSet<usize>,
    reach: SearchReach,
}

impl Found {
    fn explored(&self, class: &str) -> u64 {
        self.reach.choices.iter().flatten().find(|c| c.class == class).map_or(0, |c| c.explored)
    }
    fn noted(&self, text: &str) -> bool {
        self.reach.notes.iter().any(|n| n.contains(text))
    }
}

fn search(s: &Scenario, strategy: SearchStrategy) -> Found {
    let mut dependence = Dependence::new(s.monitors.clone());
    if strategy != SearchStrategy::Exhaustive {
        let r = conformance::check("scenario-adapter", &mut s.adapter(), budget(10_000));
        assert!(r.passed(), "{r:?}");
        dependence = dependence.with_evidence(r.evidence().unwrap());
    }
    let cfg = Config { campaign: id("r7"), strategy, seed: 5, budget: budget(100_000), dependence };
    let mut x = Explorer::new(cfg).unwrap();
    let mut a = s.adapter();
    let mut violated = BTreeSet::new();
    while let Some(t) = x.next_trial(&mut a) {
        assert!(matches!(t.end, End::Complete | End::SleepBlocked), "{}: {:?}", strategy.as_str(), t.end);
        if t.end == End::Complete {
            let e = a.execution();
            violated.extend(
                s.properties.iter().enumerate().filter(|(_, p)| check(p, &e) == Verdict::Violated).map(|(i, _)| i),
            );
        }
    }
    let reach = x.reach();
    assert!(reach.finished && reach.halted.is_none(), "{reach:?}");
    Found { violated, reach }
}

/// Every strategy finds exactly `want` violated properties.
fn all(s: &Scenario, want: &[usize]) -> Vec<Found> {
    STRATEGIES
        .iter()
        .map(|&st| {
            let f = search(s, st);
            assert_eq!(f.violated, want.iter().copied().collect(), "{}", st.as_str());
            f
        })
        .collect()
}

#[test]
fn lost_ack_refund_is_found_only_with_the_fault_and_idempotency_handles_it() {
    let faults = Faults { lost_request: true, lost_reply: true, per_actor: 1, ..Faults::none() };
    let p = vec![Property::AtMostOnce { name: "refund" }];
    // A blind retry after a lost reply refunds twice.
    let blind = Scenario::new(model(vec![retrying("refund", &[1], false)], &[]), faults.clone(), p.clone());
    for f in all(&blind, &[0]) {
        assert!(f.explored("fault:timeout_after_effect") > 0 && f.explored("fault:timeout_before_effect") > 0);
    }
    // Handled: the same faults are explored and acknowledged; nothing is violated.
    let idem = Scenario::new(model(vec![retrying("refund", &[1], true)], &[]), faults.clone(), p.clone());
    for f in all(&idem, &[]) {
        assert!(f.explored("fault:timeout_after_effect") > 0, "{:?}", f.reach);
    }
    // Control: an adapter that cannot lose the reply loses the violation and says so.
    let mut control = Scenario::new(model(vec![retrying("refund", &[1], false)], &[]), faults, p);
    control.unsupported = vec![Injected::LostReply];
    for f in all(&control, &[]) {
        assert!(f.noted("excluded by the adapter: unsupported: the adapter cannot inject lost-reply"));
        assert_eq!(f.explored("fault:timeout_after_effect"), 0);
    }
}

fn consumer(idem: bool) -> Vec<Instr> {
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
fn a_repeated_message_is_shipped_twice_unless_the_consumer_is_idempotent() {
    let faults = Faults { ack_loss: true, crash: true, per_actor: 1, ..Faults::none() };
    let p = vec![Property::AtMostOnce { name: "ship" }];
    let s = Scenario::new(model(vec![producer(), consumer(false)], &[]), faults.clone(), p.clone());
    for f in all(&s, &[0]) {
        assert!(f.explored("fault:ack_loss") > 0 && f.explored("fault:crash_restart") > 0);
    }
    let handled = Scenario::new(model(vec![producer(), consumer(true)], &[]), faults.clone(), p.clone());
    for f in all(&handled, &[]) {
        assert!(f.explored("fault:ack_loss") > 0 && f.explored("fault:crash_restart") > 0);
    }
    let mut control = Scenario::new(model(vec![producer(), consumer(false)], &[]), faults, p);
    control.unsupported = vec![Injected::AckLost, Injected::Crash];
    all(&control, &[]);
}

fn approver(fenced: bool) -> Vec<Instr> {
    vec![
        Instr::Arm { timer: "approval", after: 5, var: "approval", value: 0 },
        Instr::Read { var: "approval", into: "ok" },
        Instr::JumpIfNot { cond: eq(Expr::l("ok"), Expr::c(1)), target: 4 },
        Instr::Call {
            tool: "payout",
            keys: vec![Expr::c(1)],
            idem: false,
            fence: fenced.then(|| ("approval", Expr::c(1))),
            into: "r",
        },
    ]
}

fn watching(effect: &str) -> Vec<Monitor> {
    vec![Monitor {
        id: format!("{effect}-under-state"),
        namespaces: vec![format!("effect:{effect}"), "state".into()],
        ops: vec![],
        order_sensitive: true,
    }]
}

#[test]
fn an_expired_approval_is_found_with_a_selected_expiry_and_not_claimed_without_one() {
    let p = vec![Property::EffectRequires { effect: "payout", var: "approval", value: 1 }];
    let init = [("approval", 1)];
    let mut s = Scenario::new(model(vec![approver(false)], &init), Faults::none(), p.clone());
    s.monitors = watching("payout");
    for f in all(&s, &[0]) {
        assert!(f.explored("timer") > 0);
    }
    // Handled: the provider checks the approval at dispatch.
    let mut fenced = Scenario::new(model(vec![approver(true)], &init), Faults::none(), p.clone());
    fenced.monitors = watching("payout");
    all(&fenced, &[]);
    // Unsupported control (Q22): the approval expires on a clock the
    // adapter cannot select. The violation is out of reach and the report
    // says why instead of implying the approval never expires.
    let mut wall = Scenario::new(model(vec![approver(false)], &init), Faults::none(), p);
    wall.monitors = watching("payout");
    wall.uncontrolled = vec!["approval"];
    for f in all(&wall, &[]) {
        assert!(f.noted("excluded by the adapter: uncontrolled: timer approval"), "{:?}", f.reach.notes);
        assert_eq!(f.explored("timer"), 0);
    }
}

fn worker(token: i64, fenced: bool) -> Vec<Instr> {
    vec![
        Instr::Cas { var: "lease", expect: Expr::c(0), new: Expr::c(token), into: "got" },
        Instr::JumpIfNot { cond: eq(Expr::l("got"), Expr::c(1)), target: 4 },
        Instr::Arm { timer: "lease", after: 10, var: "lease", value: 0 },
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
fn a_stale_worker_resuming_after_its_lease_expired_is_found_and_fencing_handles_it() {
    let p = vec![Property::HeldBy { effect: "work", var: "lease" }];
    let workers = |fenced| model(vec![worker(1, fenced), worker(2, fenced)], &[("lease", 0)]);
    let mut s = Scenario::new(workers(false), Faults::none(), p.clone());
    s.monitors = watching("work");
    all(&s, &[0]);
    let mut fenced = Scenario::new(workers(true), Faults::none(), p.clone());
    fenced.monitors = watching("work");
    all(&fenced, &[]);
    // The lease expires on a wall clock the adapter cannot select: unsupported, not satisfied.
    let mut wall = Scenario::new(workers(false), Faults::none(), p);
    wall.monitors = watching("work");
    wall.uncontrolled = vec!["lease"];
    for f in all(&wall, &[]) {
        assert!(f.noted("uncontrolled: timer lease"), "{:?}", f.reach.notes);
    }
}

#[test]
fn a_cancelled_timer_is_never_offered_and_a_late_cancel_is_explored() {
    // Arm a reminder, cancel it; if the cancel came too late, act late.
    let a = vec![
        Instr::Arm { timer: "reminder", after: 3, var: "expired", value: 1 },
        Instr::Cancel { timer: "reminder", into: "c" },
        Instr::JumpIfNot { cond: eq(Expr::l("c"), Expr::c(0)), target: 4 },
        Instr::Effect { name: "late", key: Expr::c(1) },
    ];
    let s = Scenario::new(model(vec![a], &[("expired", 0)]), Faults::none(), vec![]);
    let cfg = Config {
        campaign: id("cancel"),
        strategy: SearchStrategy::Exhaustive,
        seed: 0,
        budget: budget(100),
        dependence: Dependence::default(),
    };
    let mut x = Explorer::new(cfg).unwrap();
    let mut adapter = s.adapter();
    let mut orders = BTreeSet::new();
    while let Some(t) = x.next_trial(&mut adapter) {
        let ran: Vec<String> = t.schedule.iter().map(|a| a.id.to_string()).collect();
        let cancel = ran.iter().position(|a| a == "a0:1").unwrap();
        let expiry = ran.iter().position(|a| a.starts_with("timer:reminder"));
        if expiry.is_none_or(|e| e > cancel) {
            // Cancelled first: no later decision offers the expiry.
            assert!(expiry.is_none());
            assert!(
                t.decisions[cancel + 1..]
                    .iter()
                    .all(|d| !d.eligible.iter().any(|a| a.id.as_str().starts_with("timer:")))
            );
            assert!(!adapter.effects.iter().any(|(n, _)| n == "late"));
        } else {
            assert!(adapter.effects.iter().any(|(n, _)| n == "late"));
        }
        orders.insert(expiry.is_some());
    }
    assert_eq!(orders, BTreeSet::from([false, true]), "both orders explored");
}

#[test]
fn refund_and_shipment_race_is_found_and_a_claim_excludes_it_under_crashes() {
    let p = vec![Property::Exclusive { a: "refund", b: "ship" }];
    let act = |check: &'static str, mark: &'static str, effect: &'static str| {
        vec![
            Instr::Read { var: check, into: "seen" },
            Instr::JumpIfNot { cond: eq(Expr::l("seen"), Expr::c(0)), target: 4 },
            Instr::Effect { name: effect, key: Expr::c(1) },
            Instr::Write { var: mark, value: Expr::c(1) },
        ]
    };
    let racy = model(
        vec![act("shipped", "refunded", "refund"), act("refunded", "shipped", "ship")],
        &[("refunded", 0), ("shipped", 0)],
    );
    all(&Scenario::new(racy, Faults::none(), p.clone()), &[0]);
    let claim = |value: i64, effect: &'static str| {
        vec![
            Instr::Cas { var: "order", expect: Expr::c(0), new: Expr::c(value), into: "won" },
            Instr::JumpIfNot { cond: eq(Expr::l("won"), Expr::c(1)), target: 3 },
            Instr::Effect { name: effect, key: Expr::c(1) },
        ]
    };
    let claimed = model(vec![claim(1, "refund"), claim(2, "ship")], &[("order", 0)]);
    let crash = Faults { crash: true, per_actor: 1, ..Faults::none() };
    for f in all(&Scenario::new(claimed, crash, p), &[]) {
        assert!(f.explored("fault:crash_restart") > 0);
    }
}

#[test]
fn a_crash_after_provider_commit_needs_receipt_lookup_not_blind_redispatch() {
    let crash = Faults { crash: true, per_actor: 1, ..Faults::none() };
    let p = vec![Property::AtMostOnce { name: "refund" }];
    let blind = model(vec![vec![call("refund", &[1], false), Instr::Write { var: "done", value: Expr::c(1) }]], &[]);
    all(&Scenario::new(blind, crash.clone(), p.clone()), &[0]);
    let reconciled = model(
        vec![vec![
            Instr::Lookup { tool: "refund", key: Expr::c(1), into: "seen" },
            Instr::JumpIfNot { cond: eq(Expr::l("seen"), Expr::c(0)), target: 3 },
            call("refund", &[1], false),
            Instr::Write { var: "done", value: Expr::c(1) },
        ]],
        &[],
    );
    for f in all(&Scenario::new(reconciled, crash, p), &[]) {
        assert!(f.explored("fault:crash_restart") >= 3);
    }
}

#[test]
fn retry_after_a_partial_effect_keeps_one_logical_effect_per_part_only_when_idempotent() {
    let faults = Faults { partial: true, per_actor: 1, ..Faults::none() };
    let p = vec![Property::AtMostOnce { name: "ship" }];
    let blind = model(vec![retrying("ship", &[1, 2], false)], &[]);
    all(&Scenario::new(blind, faults.clone(), p.clone()), &[0]);
    let idem = model(vec![retrying("ship", &[1, 2], true)], &[]);
    for f in all(&Scenario::new(idem, faults, p), &[]) {
        assert!(f.explored("fault:partial_effect") > 0);
    }
}

fn chooser(options: Vec<i64>) -> Vec<Instr> {
    vec![
        Instr::Choose { slot: "model:agent", options, into: "v" },
        Instr::JumpIfNot { cond: eq(Expr::l("v"), Expr::c(1)), target: 3 },
        Instr::Effect { name: "email", key: Expr::c(666) },
    ]
}

#[test]
fn recorded_alternatives_branch_live_and_are_labelled_as_a_recorded_set() {
    let p = vec![Property::AtMostOnce { name: "email" }];
    let s = Scenario::new(model(vec![chooser(vec![0, 1])], &[]), Faults::none(), p.clone());
    for f in all(&s, &[]) {
        assert_eq!((f.explored("data:recorded"), f.reach.complete), (2, 2));
        assert!(f.noted("a recorded set is replayed, not the source's output space"));
    }
    // The email is an operation of one branch only: the first trial never offered it.
    let cfg = Config {
        campaign: id("choice"),
        strategy: SearchStrategy::Exhaustive,
        seed: 0,
        budget: budget(10),
        dependence: Dependence::default(),
    };
    let mut x = Explorer::new(cfg).unwrap();
    let mut a = s.adapter();
    let first = x.next_trial(&mut a).unwrap();
    assert!(!offered_ops(&first).iter().any(|o| o.contains("effect:email")));
    let second = x.next_trial(&mut a).unwrap();
    assert!(offered_ops(&second).iter().any(|o| o.contains("effect:email")));
    // Sampled values are labelled as such.
    let mut sampled = s.adapter();
    sampled.source = ChoiceSource::Sampled;
    let cfg = Config {
        campaign: id("sampled"),
        strategy: SearchStrategy::Exhaustive,
        seed: 0,
        budget: budget(10),
        dependence: Dependence::default(),
    };
    let r = Explorer::new(cfg).unwrap().run(&mut sampled);
    assert!(r.notes.iter().any(|n| n.contains("sampling is not enumeration")), "{:?}", r.notes);
    // An unrecorded request is excluded, never answered live: its branch is
    // not taken and the report says so.
    let other = vec![Instr::Write { var: "x", value: Expr::c(1) }];
    let unrecorded = Scenario::new(model(vec![chooser(vec![]), other], &[]), Faults::none(), p);
    for f in all(&unrecorded, &[]) {
        assert_eq!(f.reach.complete, 1);
        assert!(f.noted("excluded by the adapter: unrecorded: no recorded response for model:agent"));
    }
    let mut a = unrecorded.adapter();
    let cfg = Config {
        campaign: id("unrecorded"),
        strategy: SearchStrategy::Exhaustive,
        seed: 0,
        budget: budget(10),
        dependence: Dependence::default(),
    };
    Explorer::new(cfg).unwrap().run(&mut a);
    assert!(a.effects.is_empty() && a.execution().blocked == vec![0]);
}

#[test]
fn recorded_and_sampled_alternatives_may_not_share_a_decision() {
    let ctx = ExecutionContext::TestTrial { campaign: None, trial: id("t0"), generation: Some(1) };
    let data = |alt: &str, source| Alternative {
        id: id(alt),
        op: OperationRef { boundary: Boundary::Custom, name: "choose:model".into() },
        actor: Some(id("a0")),
        footprints: vec![fp("local:a0", Access::Write, vec![vec![]])],
        enabled_by: Some(vec![]),
        kind: Some(AlternativeKind::Data { slot: "model".into(), label: alt.into(), source }),
    };
    let mut l = Ledger::new(ctx.clone());
    l.offer(Decision {
        id: id("d0"),
        context: ctx,
        trigger: "t".into(),
        eligible: vec![data("a0:0/pick:0", ChoiceSource::Recorded), data("a0:0/pick:1", ChoiceSource::Sampled)],
        excluded: BTreeMap::new(),
        chosen: None,
    });
    assert!(
        l.findings().iter().any(
            |f| matches!(f, Nonconformance::Ineligible { problem, .. } if problem.contains("separate experiments"))
        )
    );
}

#[test]
fn conformance_rejects_a_crash_that_hides_what_it_redelivers_and_a_receive_that_hides_its_send() {
    let m = model(vec![producer(), consumer(false)], &[]);
    let crash = Faults { crash: true, per_actor: 1, ..Faults::none() };
    let honest = conformance::check(
        "honest",
        &mut ModelAdapter::new(m.clone(), Fault::None, None).with_faults(crash.clone()),
        budget(1_000),
    );
    assert!(honest.passed(), "{honest:?}");
    let local = conformance::check(
        "crash-local-only",
        &mut ModelAdapter::new(m.clone(), Fault::CrashLocalOnly, None).with_faults(crash),
        budget(1_000),
    );
    assert!(!local.passed());
    assert!(local.findings.iter().any(|f| f.contains("outside its offered footprints")), "{:?}", local.findings);
    let hidden =
        conformance::check("hide-enabling", &mut ModelAdapter::new(m, Fault::HideEnabling, None), budget(1_000));
    assert!(!hidden.passed());
    assert!(
        hidden.findings.iter().any(|f| f.contains("became eligible after") && f.contains("declared independent")),
        "{:?}",
        hidden.findings
    );
}

#[test]
fn resume_keeps_choice_counts_and_the_adapters_exclusions() {
    let faults = Faults { lost_reply: true, crash: true, per_actor: 1, ..Faults::none() };
    let mut s = Scenario::new(
        model(vec![approver(false), retrying("refund", &[1], false)], &[("approval", 1)]),
        faults,
        vec![],
    );
    s.uncontrolled = vec!["approval"];
    let cfg = |trials| Config {
        campaign: id("resume"),
        strategy: SearchStrategy::Exhaustive,
        seed: 0,
        budget: SearchBudget { trials, permits: 100_000, depth: 64 },
        dependence: Dependence::default(),
    };
    let whole = Explorer::new(cfg(100_000)).unwrap().run(&mut s.adapter());
    let mut first = Explorer::new(cfg(7)).unwrap();
    let mut adapter = s.adapter();
    first.run(&mut adapter);
    let frontier = Frontier::decode(&first.frontier().encode()).unwrap();
    assert!(frontier.reach.choices.is_some());
    let mut resumed = Explorer::resume(frontier, Dependence::default()).unwrap();
    resumed.extend_budget(SearchBudget { trials: 100_000, permits: 100_000, depth: 64 }).unwrap();
    let r = resumed.run(&mut adapter);
    assert_eq!(r.choices, whole.choices);
    assert!(r.choices.iter().flatten().any(|c| c.class == "fault:crash_restart" && c.explored > 0));
    let excluded = |r: &SearchReach| {
        r.notes.iter().filter(|n| n.starts_with("excluded by the adapter")).cloned().collect::<Vec<_>>()
    };
    assert!(!excluded(&whole).is_empty());
    assert_eq!(excluded(&r), excluded(&whole));
}
