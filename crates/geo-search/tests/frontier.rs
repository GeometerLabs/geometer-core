//! The durable frontier and bounded reach: a search resumes from its encoded
//! frontier after a restart and explores exactly what an uninterrupted one
//! would; budgets are not renewed by resuming; exhaustion, depth cuts,
//! divergence and unverified resets are reported, never hidden; seeded random
//! walks are reproducible; reach is counts, never a share of all behaviour.

mod support;

use geo_contracts::*;
use geo_reference::model::{Expr, Instr, Model, Property, Verdict, check, explore};
use geo_search::{Adapter, Config, Dependence, End, Evidence, Explorer, Monitor, conformance};
use std::collections::BTreeSet;
use support::*;

fn fixture() -> Model {
    let a = vec![
        Instr::Read { var: "x", into: "l" },
        Instr::JumpIfNot { cond: Expr::Eq(Box::new(Expr::l("l")), Box::new(Expr::c(1))), target: 3 },
        Instr::Spawn { program: vec![Instr::Effect { name: "refund", key: Expr::c(1) }] },
        Instr::Write { var: "y", value: Expr::l("l") },
    ];
    let b = vec![Instr::Write { var: "x", value: Expr::c(1) }, Instr::Effect { name: "charge", key: Expr::c(1) }];
    let c = vec![Instr::Write { var: "y", value: Expr::c(7) }];
    Model { initial: [("x", 0), ("y", 0)].into_iter().collect(), actors: vec![a, b, c] }
}

fn evidence() -> Evidence {
    let r = conformance::check("frontier-adapter", &mut ModelAdapter::new(fixture(), Fault::None, None), budget(1_000));
    r.evidence().unwrap()
}

fn dependence(strategy: SearchStrategy, ev: &Evidence) -> Dependence {
    let monitor = Monitor {
        id: "refund-after-charge".into(),
        namespaces: vec!["effect:charge".into(), "effect:refund".into()],
        ops: vec![],
        order_sensitive: true,
    };
    let d = Dependence::new(vec![monitor]);
    if matches!(strategy, SearchStrategy::SleepSets | SearchStrategy::SourceDpor) {
        d.with_evidence(ev.clone())
    } else {
        d
    }
}

/// Complete schedules (as alternative ids) of every trial until the explorer stops.
fn drain(x: &mut Explorer, a: &mut ModelAdapter) -> Vec<Vec<String>> {
    let mut out = vec![];
    while let Some(t) = x.next_trial(a) {
        assert!(matches!(t.end, End::Complete | End::SleepBlocked | End::Budget(_)), "{:?}", t.end);
        if t.end == End::Complete {
            out.push(t.schedule.iter().map(|s| s.id.to_string()).collect());
        }
    }
    out
}

#[test]
fn a_search_resumed_from_its_encoded_frontier_explores_what_an_uninterrupted_one_would() {
    let ev = evidence();
    for strategy in
        [SearchStrategy::Random, SearchStrategy::Exhaustive, SearchStrategy::SleepSets, SearchStrategy::SourceDpor]
    {
        let total = if strategy == SearchStrategy::Random { 40 } else { 1_000 };
        let cfg = |trials| Config {
            campaign: id("resume"),
            strategy,
            seed: 11,
            budget: SearchBudget { trials, permits: 100_000, depth: 32 },
            dependence: dependence(strategy, &ev),
        };
        let mut whole = Explorer::new(cfg(total)).unwrap();
        let all = drain(&mut whole, &mut ModelAdapter::new(fixture(), Fault::None, None));

        // Stop after 5 trials, "restart": encode, decode, resume, extend.
        let mut first = Explorer::new(cfg(5)).unwrap();
        let mut adapter = ModelAdapter::new(fixture(), Fault::None, None);
        let mut got = drain(&mut first, &mut adapter);
        let r = first.reach();
        assert_eq!((r.exhausted.as_deref(), r.finished), (Some("trials"), false), "{}", strategy.as_str());
        assert!(r.unexplored > 0 && r.notes.iter().any(|n| n.contains("budget exhausted")));
        let bytes = first.frontier().encode();
        let frontier = Frontier::decode(&bytes).unwrap();
        assert_eq!(frontier.encode(), bytes, "the frontier is a canonical contract record");

        let mut resumed = Explorer::resume(frontier.clone(), dependence(strategy, &ev)).unwrap();
        assert!(resumed.next_trial(&mut adapter).is_none(), "resuming does not renew the budget");
        resumed.extend_budget(SearchBudget { trials: total, permits: 100_000, depth: 32 }).unwrap();
        got.extend(drain(&mut resumed, &mut adapter));
        assert_eq!(got, all, "{}: same executions in the same order", strategy.as_str());
        let (a, b) = (whole.reach(), resumed.reach());
        assert_eq!(
            (a.trials, a.complete, a.permits, a.decisions, a.pruned),
            (b.trials, b.complete, b.permits, b.decisions, b.pruned)
        );
        assert!(b.notes.iter().any(|n| n.starts_with("budget extended")));
        if strategy != SearchStrategy::Random {
            assert!(b.finished && b.unexplored == 0, "{}: {b:?}", strategy.as_str());
        }

        // Another dependence policy cannot pick up this reduction state.
        let other = Dependence::default();
        assert!(Explorer::resume(frontier, other).is_err());
    }
}

/// A search seeded with one executed path (a witness replayed elsewhere)
/// starts at that path's nearest neighbour and, drained, explores every
/// other execution exactly once: the seed plus the seeded search is the
/// uninterrupted exhaustive search, as a set.
#[test]
fn a_search_seeded_with_a_witness_path_explores_its_neighbours_first() {
    let cfg = |trials| Config {
        campaign: id("seeded"),
        strategy: SearchStrategy::Exhaustive,
        seed: 0,
        budget: SearchBudget { trials, permits: 100_000, depth: 32 },
        dependence: Dependence::default(),
    };
    let mut whole = Explorer::new(cfg(1_000)).unwrap();
    let mut a = ModelAdapter::new(fixture(), Fault::None, None);
    let mut all = vec![];
    let mut paths = vec![];
    while let Some(t) = whole.next_trial(&mut a) {
        assert_eq!(t.end, End::Complete);
        all.push(t.schedule.iter().map(|s| s.id.to_string()).collect::<Vec<_>>());
        paths.push(t.decisions.clone());
    }
    assert!(all.len() > 4);
    for k in [0, 2, all.len() - 1] {
        let mut x = Explorer::seeded(cfg(1_000), &paths[k]).unwrap();
        let mut a = ModelAdapter::new(fixture(), Fault::None, None);
        let got = drain(&mut x, &mut a);
        // The first neighbour keeps a prefix of the seed and deviates after it.
        if let Some(first) = got.first() {
            let shared = first.iter().zip(&all[k]).take_while(|(p, q)| p == q).count();
            assert!(shared < all[k].len() && first != &all[k], "seed {k}: {first:?} vs {:?}", all[k]);
        }
        let mut seen: BTreeSet<Vec<String>> = got.iter().cloned().collect();
        assert_eq!(seen.len(), got.len(), "seed {k}: no execution twice");
        assert!(!seen.contains(&all[k]), "seed {k}: the seed is not re-run");
        seen.insert(all[k].clone());
        assert_eq!(seen, all.iter().cloned().collect::<BTreeSet<_>>(), "seed {k}");
        let r = x.reach();
        assert!(r.finished && r.notes.iter().any(|n| n.starts_with("seeded with")), "{r:?}");
    }
    // A bounded budget stays next to the seed; reductions and malformed seeds are refused.
    let mut x = Explorer::seeded(cfg(1), &paths[0]).unwrap();
    let got = drain(&mut x, &mut ModelAdapter::new(fixture(), Fault::None, None));
    // Seeded with the first depth-first path, it continues exactly as the
    // uninterrupted search did after its first trial.
    assert_eq!(got, vec![all[1].clone()]);
    let mut bad = paths[0].clone();
    bad[0].chosen = None;
    assert!(Explorer::seeded(cfg(5), &bad).is_err());
    let sleepy = Config { strategy: SearchStrategy::SleepSets, ..cfg(5) };
    assert!(Explorer::seeded(sleepy, &paths[0]).is_err());
}

#[test]
fn budgets_extend_only_explicitly_and_keep_the_depth_bound() {
    let cfg = Config {
        campaign: id("b"),
        strategy: SearchStrategy::Exhaustive,
        seed: 0,
        budget: SearchBudget { trials: 3, permits: 1000, depth: 8 },
        dependence: Dependence::default(),
    };
    let mut x = Explorer::new(cfg).unwrap();
    assert!(x.extend_budget(SearchBudget { trials: 9, permits: 1000, depth: 9 }).is_err());
    assert!(x.extend_budget(SearchBudget { trials: 2, permits: 1000, depth: 8 }).is_err());
    assert!(x.extend_budget(SearchBudget { trials: 9, permits: 1000, depth: 8 }).is_ok());
}

#[test]
fn reach_is_counts_and_scope_never_a_percentage() {
    let ev = evidence();
    for strategy in
        [SearchStrategy::Random, SearchStrategy::Exhaustive, SearchStrategy::SleepSets, SearchStrategy::SourceDpor]
    {
        let cfg = Config {
            campaign: id("reach"),
            strategy,
            seed: 1,
            budget: budget(if strategy == SearchStrategy::Random { 200 } else { 100_000 }),
            dependence: dependence(strategy, &ev),
        };
        let mut x = Explorer::new(cfg).unwrap();
        let r = x.run(&mut ModelAdapter::new(fixture(), Fault::None, None));
        assert!(r.decisions > 0 && r.complete > 0 && r.halted.is_none());
        assert!(r.notes.iter().all(|n| !n.contains('%')), "{:?}", r.notes);
        match strategy {
            SearchStrategy::Random => {
                // Unexplored = alternatives seen at visited decisions but never taken.
                let f = x.frontier();
                let untaken: u64 = f.visited.iter().map(|n| (n.decision.eligible.len() - n.done.len()) as u64).sum();
                assert_eq!(r.unexplored, untaken);
                assert_eq!(r.decisions, f.visited.len() as u64);
            }
            SearchStrategy::Exhaustive => {
                assert!(r.finished && r.unexplored == 0 && r.pruned == 0);
                assert_eq!(r.complete as usize, explore(&fixture(), 10_000).executions.len());
            }
            _ => assert!(r.finished && r.unexplored == 0 && r.pruned > 0, "{}: {r:?}", strategy.as_str()),
        }
    }
}

#[test]
fn a_depth_cut_is_reported_and_voids_reduction_soundness() {
    let ev = evidence();
    for strategy in [SearchStrategy::Exhaustive, SearchStrategy::SleepSets, SearchStrategy::SourceDpor] {
        let cfg = Config {
            campaign: id("depth"),
            strategy,
            seed: 0,
            budget: SearchBudget { trials: 10_000, permits: 100_000, depth: 3 },
            dependence: dependence(strategy, &ev),
        };
        let mut x = Explorer::new(cfg).unwrap();
        let r = x.run(&mut ModelAdapter::new(fixture(), Fault::None, None));
        assert!(r.depth_cut > 0 && r.finished, "{r:?}");
        let want = if strategy == SearchStrategy::Exhaustive {
            "beyond the bound is unexplored"
        } else {
            "reduction not claimed sound"
        };
        assert!(r.notes.iter().any(|n| n.contains(want)), "{}: {:?}", strategy.as_str(), r.notes);
    }
}

#[test]
fn steps_with_one_way_to_go_do_not_use_up_the_depth_bound() {
    // One actor, nothing to interleave with: every step is the only one eligible, so a depth of 3 must not cut it.
    let read = || Instr::Read { var: "x", into: "l" };
    let m = Model {
        initial: [("x", 0)].into_iter().collect(),
        actors: vec![vec![read(), read(), read(), read(), read(), Instr::Effect { name: "charge", key: Expr::c(1) }]],
    };
    let cfg = Config {
        campaign: id("forced-steps"),
        strategy: SearchStrategy::Exhaustive,
        seed: 0,
        budget: SearchBudget { trials: 100, permits: 100_000, depth: 3 },
        dependence: Dependence::new(vec![]),
    };
    let mut x = Explorer::new(cfg).unwrap();
    let r = x.run(&mut ModelAdapter::new(m, Fault::None, None));
    assert!(r.depth_cut == 0 && r.complete > 0 && r.finished, "{r:?}");
}

#[test]
fn seeded_random_walks_are_reproducible_and_never_invent_a_violation() {
    let m = fixture();
    let props = [
        Property::FinalNot { var: "y", bad: 1 },
        Property::FinalNot { var: "y", bad: 7 },
        Property::Precedes { first: "charge", then: "refund" },
    ];
    let walk = |seed| {
        let cfg = Config {
            campaign: id("rnd"),
            strategy: SearchStrategy::Random,
            seed,
            budget: budget(30),
            dependence: Dependence::default(),
        };
        let mut x = Explorer::new(cfg).unwrap();
        let mut a = ModelAdapter::new(m.clone(), Fault::None, None);
        let mut schedules = vec![];
        let mut violated = BTreeSet::new();
        while let Some(t) = x.next_trial(&mut a) {
            assert_eq!(t.end, End::Complete);
            let e = a.execution();
            violated
                .extend(props.iter().enumerate().filter(|(_, p)| check(p, &e) == Verdict::Violated).map(|(i, _)| i));
            schedules.push(t.schedule.iter().map(|s| s.id.to_string()).collect::<Vec<_>>());
        }
        (schedules, violated)
    };
    let (s1, v1) = walk(42);
    let (s2, _) = walk(42);
    let (s3, _) = walk(43);
    assert_eq!(s1, s2, "same seed, same walks");
    assert_ne!(s1, s3, "another seed walks elsewhere");
    let reference: BTreeSet<usize> = explore(&m, 10_000)
        .executions
        .iter()
        .flat_map(|e| props.iter().enumerate().filter(|(_, p)| check(p, e) == Verdict::Violated).map(|(i, _)| i))
        .collect();
    assert!(!v1.is_empty() && v1.is_subset(&reference));
}

/// Returns the same reset generation every time: the reset is not fresh.
struct StuckReset(ModelAdapter);

impl Adapter for StuckReset {
    fn begin(&mut self, session: &Id, trial: &Id) -> Result<ExecutionContext, String> {
        self.0.begin(session, trial)?;
        Ok(ExecutionContext::TestTrial { campaign: None, trial: trial.clone(), generation: Some(1) })
    }
    fn exchange(&mut self, inbox: &[Envelope]) -> Vec<Envelope> {
        self.0.exchange(inbox)
    }
}

#[test]
fn an_unverified_or_repeated_reset_invalidates_the_trial() {
    let cfg = || Config {
        campaign: id("reset"),
        strategy: SearchStrategy::Exhaustive,
        seed: 0,
        budget: budget(100),
        dependence: Dependence::default(),
    };
    let mut x = Explorer::new(cfg()).unwrap();
    let mut a = StuckReset(ModelAdapter::new(fixture(), Fault::None, None));
    assert_eq!(x.next_trial(&mut a).unwrap().end, End::Complete, "generation 1 is fresh once");
    let t = x.next_trial(&mut a).unwrap();
    assert!(matches!(&t.end, End::Invalid(w) if w[0].contains("not a fresh generation")), "{:?}", t.end);
    assert!(x.next_trial(&mut a).is_none());
    let r = x.reach();
    assert!(r.halted.is_some() && r.invalid == 1 && !r.finished);
    // The halted frontier resumes and retries (here with a working reset).
    // A restarted environment continues its reset generations.
    let f = x.frontier();
    let mut y = Explorer::resume(f.clone(), Dependence::default()).unwrap();
    let r = y.run(&mut ModelAdapter::new(fixture(), Fault::None, None).after_generation(f.generation));
    assert!(r.finished && r.halted.is_none() && r.notes.iter().any(|n| n.starts_with("resumed after halt")), "{r:?}");
}

/// Offers change between re-executions of the same prefix.
struct Nondeterministic {
    inner: ModelAdapter,
    trials: u32,
}

impl Adapter for Nondeterministic {
    fn begin(&mut self, session: &Id, trial: &Id) -> Result<ExecutionContext, String> {
        self.trials += 1;
        self.inner.begin(session, trial)
    }
    fn exchange(&mut self, inbox: &[Envelope]) -> Vec<Envelope> {
        let mut out = self.inner.exchange(inbox);
        if self.trials > 1 {
            for e in &mut out {
                if let Command::Offer { decision } = &mut e.body {
                    decision.eligible[0].op.name.push_str("-changed");
                }
            }
        }
        out
    }
}

#[test]
fn a_prefix_that_replays_differently_halts_the_search() {
    let cfg = Config {
        campaign: id("div"),
        strategy: SearchStrategy::Exhaustive,
        seed: 0,
        budget: budget(100),
        dependence: Dependence::default(),
    };
    let mut x = Explorer::new(cfg).unwrap();
    let mut a = Nondeterministic { inner: ModelAdapter::new(fixture(), Fault::None, None), trials: 0 };
    assert_eq!(x.next_trial(&mut a).unwrap().end, End::Complete);
    let t = x.next_trial(&mut a).unwrap();
    assert!(matches!(&t.end, End::Divergent(w) if w.contains("recorded")), "{:?}", t.end);
    assert!(x.reach().halted.is_some());
}

/// Reports an uncontrolled stall after the first permit of its second trial.
struct Stalling {
    inner: ModelAdapter,
    trials: u32,
    stalled: bool,
}

impl Adapter for Stalling {
    fn begin(&mut self, session: &Id, trial: &Id) -> Result<ExecutionContext, String> {
        self.trials += 1;
        self.stalled = false;
        self.inner.begin(session, trial)
    }
    fn exchange(&mut self, inbox: &[Envelope]) -> Vec<Envelope> {
        let mut out = self.inner.exchange(inbox);
        if self.trials == 2 && !self.stalled && inbox.iter().any(|e| matches!(e.body, Command::Apply { .. })) {
            self.stalled = true;
            let last = out.last().expect("the permit was answered");
            let mut values = std::collections::BTreeMap::new();
            values.insert("reason".into(), Value::str("actor a1 neither held nor exited within 20s"));
            let observation = Observation {
                id: id("stall-1"),
                context: last.context.clone(),
                seq: 0,
                phase: Phase::Completed,
                source: id("stalling-adapter"),
                actor: None,
                principal: None,
                action: None,
                intent: None,
                attempt: None,
                op: OperationRef { boundary: Boundary::Custom, name: geo_search::explore::STALLED_OP.into() },
                footprints: vec![],
                entities: vec![],
                values,
                txn: None,
                causes: vec![],
                observer: false,
            };
            out.push(Envelope {
                seq: last.seq + 1,
                command: id("stall-cmd"),
                body: Command::Observe { observation },
                ..last.clone()
            });
        }
        out
    }
}

#[test]
fn an_uncontrolled_stall_is_never_counted_as_explored_and_halts_the_search() {
    let cfg = Config {
        campaign: id("stall"),
        strategy: SearchStrategy::Exhaustive,
        seed: 0,
        budget: budget(100),
        dependence: Dependence::default(),
    };
    let mut x = Explorer::new(cfg).unwrap();
    let mut a = Stalling { inner: ModelAdapter::new(fixture(), Fault::None, None), trials: 0, stalled: false };
    assert_eq!(x.next_trial(&mut a).unwrap().end, End::Complete);
    let t = x.next_trial(&mut a).unwrap();
    assert!(matches!(&t.end, End::Stalled(w) if w.contains("neither held nor exited")), "{:?}", t.end);
    let r = x.reach();
    assert_eq!((r.complete, r.invalid), (1, 1));
    assert!(r.halted.as_deref().is_some_and(|h| h.contains("stalled")), "{:?}", r.halted);
    assert!(x.next_trial(&mut a).is_none(), "a halted search runs no further trial");
    // Resuming retries the stalled trial: its prefix was not marked explored.
    let f = x.frontier();
    let mut y = Explorer::resume(f, Dependence::default()).unwrap();
    let mut plain = ModelAdapter::new(fixture(), Fault::None, None).after_generation(2);
    let retried = y.next_trial(&mut plain).unwrap();
    assert_eq!(retried.end, End::Complete);
    let full: Vec<Vec<String>> = {
        let cfg = Config {
            campaign: id("stall-ref"),
            strategy: SearchStrategy::Exhaustive,
            seed: 0,
            budget: budget(100),
            dependence: Dependence::default(),
        };
        let mut z = Explorer::new(cfg).unwrap();
        let mut m = ModelAdapter::new(fixture(), Fault::None, None);
        drain(&mut z, &mut m)
    };
    let second: Vec<String> = retried.schedule.iter().map(|a| a.id.to_string()).collect();
    assert_eq!(second, full[1], "the retried trial is the one that stalled");
}
