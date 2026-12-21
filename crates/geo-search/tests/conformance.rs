//! Adapter conformance (qualification Q19): deliberately broken permit,
//! causality and settlement adapters are rejected, or the behaviour they
//! lose or add is demonstrated against the reference; a conforming adapter
//! earns the evidence reductions need, and is never dispatched twice.

mod support;

use geo_contracts::*;
use geo_reference::model::{Expr, Instr, Model, Property, Verdict, check, explore};
use geo_search::{Adapter, Config, Dependence, End, Explorer, conformance};
use std::collections::{BTreeMap, BTreeSet};
use support::*;

/// Two actors with a write/read race, a transaction, effects and a branch
/// that spawns an actor only when B reads A's write.
fn fixture() -> Model {
    let a = vec![
        Instr::Write { var: "x", value: Expr::c(1) },
        Instr::Begin,
        Instr::Write { var: "y", value: Expr::c(2) },
        Instr::Commit,
        Instr::Effect { name: "charge", key: Expr::c(1) },
    ];
    let b = vec![
        Instr::Read { var: "x", into: "l" },
        Instr::JumpIfNot { cond: Expr::Eq(Box::new(Expr::l("l")), Box::new(Expr::c(1))), target: 3 },
        Instr::Spawn { program: vec![Instr::Effect { name: "refund", key: Expr::c(1) }] },
        Instr::Write { var: "y", value: Expr::c(3) },
    ];
    Model { initial: [("x", 0), ("y", 0)].into_iter().collect(), actors: vec![a, b] }
}

fn run_conformance(m: &Model, fault: Fault, observe: bool) -> conformance::Report {
    let mut a = ModelAdapter::new(m.clone(), fault, None);
    a.report_accesses = observe;
    conformance::check(&format!("{fault:?}"), &mut a, budget(1_000))
}

#[test]
fn a_conforming_adapter_earns_evidence() {
    let r = run_conformance(&fixture(), Fault::None, true);
    assert!(r.passed(), "{r:?}");
    assert!(r.reach.finished && r.reach.complete > 1);
    assert_eq!(
        r.probes,
        [
            "retransmitted-permit",
            "second-permit",
            "unoffered-decision",
            "ineligible-choice",
            "stale-permit",
            "out-of-order-permit"
        ]
    );
    let e = r.evidence().unwrap();
    assert_eq!((e.adapter(), e.trials()), ("None", r.reach.trials));
}

#[test]
fn broken_adapters_are_rejected() {
    let disabling = Model {
        initial: [("x", 0), ("y", 0)].into_iter().collect(),
        actors: vec![
            vec![Instr::Write { var: "x", value: Expr::c(1) }, Instr::Write { var: "x", value: Expr::c(2) }],
            vec![Instr::Read { var: "y", into: "l" }],
        ],
    };
    let cases: [(Fault, bool, &Model, &str); 10] = [
        (Fault::ApplyBeforePermit, true, &fixture(), "settled without a permit"),
        (Fault::WrongChoice, true, &fixture(), "but settled"),
        (Fault::DropAck, true, &fixture(), "before its dispatch was acknowledged"),
        (Fault::DropSettle, true, &fixture(), "dispatched but never settled"),
        (Fault::DoubleDispatch, true, &fixture(), "retransmitted permit"),
        (Fault::AcceptStale, true, &fixture(), "previous trial's context"),
        (Fault::LieFootprints, true, &fixture(), "outside its offered footprints"),
        (Fault::FalseEnabling, true, &fixture(), "eligible before it ran"),
        (Fault::Disable, true, &disabling, "declared independent of it"),
        (Fault::None, false, &fixture(), "footprints are unverified"),
    ];
    for (fault, observe, m, want) in cases {
        let r = run_conformance(m, fault, observe);
        assert!(!r.passed() && r.evidence().is_none(), "{fault:?} passed: {r:?}");
        assert!(
            r.findings.iter().any(|f| f.contains(want)),
            "{fault:?}: no finding containing {want:?}: {:?}",
            r.findings
        );
        if r.reach.halted.is_some() {
            // Rejected evidence is never counted as explored.
            assert!(r.reach.invalid == 1 && !r.reach.finished, "{fault:?}: {:?}", r.reach);
        }
    }
}

#[test]
fn reductions_require_conformance_evidence() {
    for strategy in [SearchStrategy::SleepSets, SearchStrategy::SourceDpor] {
        let cfg =
            Config { campaign: id("c"), strategy, seed: 0, budget: budget(10), dependence: Dependence::default() };
        let e = Explorer::new(cfg).err().unwrap();
        assert!(e.contains("conformance evidence"), "{e}");
    }
}

fn violations(
    m: &Model,
    props: &[Property],
    a: &mut ModelAdapter,
    strategy: SearchStrategy,
    dep: Dependence,
) -> BTreeSet<usize> {
    let cfg = Config { campaign: id("q19"), strategy, seed: 0, budget: budget(10_000), dependence: dep };
    let mut x = Explorer::new(cfg).unwrap();
    let mut out = BTreeSet::new();
    while let Some(t) = x.next_trial(a) {
        assert!(matches!(t.end, End::Complete | End::SleepBlocked), "{:?}", t.end);
        if t.end == End::Complete {
            let e = a.execution();
            out.extend(props.iter().enumerate().filter(|(_, p)| check(p, &e) == Verdict::Violated).map(|(i, _)| i));
        }
    }
    assert!(x.reach().finished);
    let reference: BTreeSet<usize> = explore(m, 1000)
        .executions
        .iter()
        .flat_map(|e| props.iter().enumerate().filter(|(_, p)| check(p, e) == Verdict::Violated).map(|(i, _)| i))
        .collect();
    assert!(out.is_subset(&reference), "never a violation the reference cannot reach");
    out
}

#[test]
fn an_undetectable_footprint_lie_passes_conformance_and_loses_a_violation_class() {
    // A writes x; B copies x into y. The adapter declares (and reports) A's
    // write on another key, so protocol checks cannot see the lie. Exhaustive
    // search still reaches y = 0; both reductions trust the lie and lose it.
    let m = Model {
        initial: [("x", 0), ("y", 5)].into_iter().collect(),
        actors: vec![
            vec![Instr::Write { var: "x", value: Expr::c(1) }],
            vec![Instr::Read { var: "x", into: "l" }, Instr::Write { var: "y", value: Expr::l("l") }],
        ],
    };
    let props = [Property::FinalNot { var: "y", bad: 0 }];
    let liar = conformance::check("liar", &mut ModelAdapter::new(m.clone(), Fault::LieConsistently, None), budget(100));
    assert!(liar.passed(), "a consistent lie is invisible to the protocol: {liar:?}");
    let honest = conformance::check("honest", &mut ModelAdapter::new(m.clone(), Fault::None, None), budget(100));
    let mut a = ModelAdapter::new(m.clone(), Fault::LieConsistently, None);
    assert_eq!(violations(&m, &props, &mut a, SearchStrategy::Exhaustive, Dependence::default()), BTreeSet::from([0]));
    for strategy in [SearchStrategy::SleepSets, SearchStrategy::SourceDpor] {
        let dep = Dependence::default().with_evidence(liar.evidence().unwrap());
        let mut a = ModelAdapter::new(m.clone(), Fault::LieConsistently, None);
        assert!(
            violations(&m, &props, &mut a, strategy, dep).is_empty(),
            "{}: the lie hid the race",
            strategy.as_str()
        );
        let dep = Dependence::default().with_evidence(honest.evidence().unwrap());
        let mut a = ModelAdapter::new(m.clone(), Fault::None, None);
        assert_eq!(violations(&m, &props, &mut a, strategy, dep), BTreeSet::from([0]), "{}", strategy.as_str());
    }
}

#[test]
fn missing_causality_or_actors_degrade_source_dpor_and_keep_its_violations() {
    let m = fixture();
    let props = [Property::Precedes { first: "charge", then: "refund" }, Property::FinalNot { var: "y", bad: 2 }];
    let mut a = ModelAdapter::new(m.clone(), Fault::None, None);
    let want = violations(&m, &props, &mut a, SearchStrategy::Exhaustive, Dependence::default());
    assert_eq!(want, BTreeSet::from([0, 1]));
    for fault in [Fault::OmitCausality, Fault::OmitActors] {
        let r = run_conformance(&m, fault, true);
        assert!(r.passed(), "{fault:?} is a capability gap, not a lie: {r:?}");
        let monitor = geo_search::Monitor {
            id: "refund-after-charge".into(),
            namespaces: vec!["effect:charge".into(), "effect:refund".into()],
            ops: vec![],
            order_sensitive: true,
        };
        let dep = Dependence::new(vec![monitor]).with_evidence(r.evidence().unwrap());
        let cfg = Config {
            campaign: id("q19"),
            strategy: SearchStrategy::SourceDpor,
            seed: 0,
            budget: budget(10_000),
            dependence: dep.clone(),
        };
        let mut x = Explorer::new(cfg).unwrap();
        let mut a = ModelAdapter::new(m.clone(), fault, None);
        x.run(&mut a);
        assert!(x.reach().notes.iter().any(|n| n.contains("degraded")), "{fault:?}: {:?}", x.reach().notes);
        let mut a = ModelAdapter::new(m.clone(), fault, None);
        assert_eq!(violations(&m, &props, &mut a, SearchStrategy::SourceDpor, dep), want, "{fault:?}");
    }
}

#[test]
fn a_duplicating_transport_never_double_dispatches_a_conforming_adapter() {
    // Every permit is delivered twice. The conforming adapter answers the
    // copy as a duplicate without effect; the broken one charges twice.
    let m = Model {
        initial: [("x", 0)].into_iter().collect(),
        actors: vec![
            vec![Instr::Effect { name: "charge", key: Expr::c(1) }],
            vec![Instr::Write { var: "x", value: Expr::c(1) }],
        ],
    };
    let once = Property::AtMostOnce { name: "charge" };
    assert!(explore(&m, 10).executions.iter().all(|e| check(&once, e) != Verdict::Violated));
    let cfg = || Config {
        campaign: id("dup"),
        strategy: SearchStrategy::Exhaustive,
        seed: 0,
        budget: budget(100),
        dependence: Dependence::default(),
    };
    let charges = |a: &ModelAdapter| a.effects.iter().filter(|(n, _)| n == "charge").count();

    let mut good = Duplicating(ModelAdapter::new(m.clone(), Fault::None, None));
    let mut x = Explorer::new(cfg()).unwrap();
    while let Some(t) = x.next_trial(&mut good) {
        assert_eq!(t.end, End::Complete);
        assert_eq!(charges(&good.0), 1);
    }
    assert!(x.reach().finished && x.reach().invalid == 0);

    let mut bad = Duplicating(ModelAdapter::new(m.clone(), Fault::DoubleDispatch, None));
    let mut x = Explorer::new(cfg()).unwrap();
    let t = x.next_trial(&mut bad).unwrap();
    let End::Invalid(why) = &t.end else { panic!("{:?}", t.end) };
    assert!(why.iter().any(|w| w.contains("dispatched twice")), "{why:?}");
    assert_eq!(charges(&bad.0), 2, "the extra behaviour: one permitted charge, two effects");
    assert!(x.next_trial(&mut bad).is_none() && x.reach().halted.is_some(), "the search halts on rejected evidence");
}

/// Records every permit the explorer sends.
struct Recording {
    inner: ModelAdapter,
    applies: Vec<(u64, Id)>,
    trial: u64,
}

impl Adapter for Recording {
    fn begin(&mut self, session: &Id, trial: &Id) -> Result<ExecutionContext, String> {
        self.trial += 1;
        self.inner.begin(session, trial)
    }
    fn exchange(&mut self, inbox: &[Envelope]) -> Vec<Envelope> {
        for e in inbox {
            if let Command::Apply { decision, .. } = &e.body {
                self.applies.push((self.trial, decision.clone()));
            }
        }
        self.inner.exchange(inbox)
    }
}

#[test]
fn the_explorer_permits_each_decision_exactly_once() {
    for strategy in
        [SearchStrategy::Random, SearchStrategy::Exhaustive, SearchStrategy::SleepSets, SearchStrategy::SourceDpor]
    {
        let r = run_conformance(&fixture(), Fault::None, true);
        let mut dep = Dependence::default();
        if strategy != SearchStrategy::Random && strategy != SearchStrategy::Exhaustive {
            dep = dep.with_evidence(r.evidence().unwrap());
        }
        let cfg = Config { campaign: id("once"), strategy, seed: 5, budget: budget(60), dependence: dep };
        let mut x = Explorer::new(cfg).unwrap();
        let mut a = Recording { inner: ModelAdapter::new(fixture(), Fault::None, None), applies: vec![], trial: 0 };
        x.run(&mut a);
        let mut per: BTreeMap<(u64, Id), usize> = BTreeMap::new();
        for k in &a.applies {
            *per.entry(k.clone()).or_default() += 1;
        }
        assert!(!per.is_empty() && per.values().all(|&n| n == 1), "{}: {per:?}", strategy.as_str());
    }
}

/// Re-sends, in each trial, the first message it emitted in the previous one.
struct Replaying {
    inner: ModelAdapter,
    previous: Option<Envelope>,
    first: Option<Envelope>,
}

impl Adapter for Replaying {
    fn begin(&mut self, session: &Id, trial: &Id) -> Result<ExecutionContext, String> {
        self.previous = self.first.take();
        self.inner.begin(session, trial)
    }
    fn exchange(&mut self, inbox: &[Envelope]) -> Vec<Envelope> {
        let mut out = self.inner.exchange(inbox);
        if self.first.is_none() {
            self.first = out.first().cloned();
        }
        out.extend(self.previous.take());
        out
    }
}

#[test]
fn stale_adapter_messages_are_rejected_without_effect() {
    let mut a = Replaying { inner: ModelAdapter::new(fixture(), Fault::None, None), previous: None, first: None };
    let cfg = Config {
        campaign: id("stale"),
        strategy: SearchStrategy::Exhaustive,
        seed: 0,
        budget: budget(1_000),
        dependence: Dependence::default(),
    };
    let mut x = Explorer::new(cfg).unwrap();
    let mut stale = 0;
    while let Some(t) = x.next_trial(&mut a) {
        assert!(matches!(t.end, End::Complete), "{:?}", t.end);
        stale += t.stale_rejected;
    }
    assert!(stale > 0 && x.reach().finished, "{stale} {:?}", x.reach());
}
