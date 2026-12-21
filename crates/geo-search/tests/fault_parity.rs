//! R7 reference parity with injected faults, timers, queues, leases and
//! recorded choices (qualification Q21, Q22 and Q60 in the model; Q20 with
//! faults): generated models are enumerated by the independent reference
//! (`geo_reference::model::explore_with`, every interleaving of steps,
//! picks, faults and expiries) and searched through the offer/permit
//! protocol, where every fault, expiry and recorded value is an offered
//! alternative. Exhaustive search must reproduce the reference exactly
//! (the same move sequences); sleep sets and source-set DPOR (which explores
//! an actor's alternatives together rather than degrading) must keep every
//! verdict class, final state and actual-access trace class. Negative
//! control: with its fault alternatives excluded, the same adapter loses
//! exactly the violation classes that need a fault, and says so.

mod support;

use geo_contracts::*;
use geo_reference::model::{Execution, Faults, Injected, Move, Property, Verdict, check, explore_with};
use geo_search::conformance;
use geo_search::{Config, Dependence, End, Evidence, Explorer};
use std::collections::{BTreeMap, BTreeSet};
use support::generate::{FaultCase, Gen};
use support::*;

const REFERENCE_LIMIT: usize = 1500;

fn cases() -> usize {
    std::env::var("GEO_SEARCH_FAULT_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(40)
}

const EVERY_FAULT: [Injected; 6] = [
    Injected::LostRequest,
    Injected::LostReply,
    Injected::Partial(1),
    Injected::Duplicate,
    Injected::AckLost,
    Injected::Crash,
];

fn adapter(case: &FaultCase, fault: Fault) -> ModelAdapter {
    ModelAdapter::new(case.model.clone(), fault, case.widen).with_faults(case.faults.clone())
}

/// Conformance evidence for the reference-model adapter with injected
/// faults, qualified once on a fixed model with crashes, redelivery and a
/// timer (as a live adapter is qualified per version, not per workload).
pub fn fault_evidence() -> Evidence {
    let mut g = Gen::new(0xfa17);
    loop {
        let case = g.fault_case();
        if !case.faults.crash || explore_with(&case.model, &case.faults, 300).truncated {
            continue;
        }
        let r = conformance::check("reference-model-adapter@r7", &mut adapter(&case, Fault::None), budget(10_000));
        assert!(r.passed(), "{r:?}");
        return r.evidence().unwrap();
    }
}

type Verdicts = BTreeSet<(usize, &'static str)>;

fn verdicts(props: &[Property], e: &Execution) -> Verdicts {
    props
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let v = match check(p, e) {
                Verdict::Violated => "violated",
                Verdict::SatisfiedOnObservedExecution => "satisfied",
                Verdict::Unexercised => "unexercised",
            };
            (i, v)
        })
        .collect()
}

fn fin(e: &Execution) -> Vec<(String, i64)> {
    e.final_state.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

#[derive(Default)]
struct Outcome {
    complete: usize,
    moves: BTreeSet<Vec<Move>>,
    verdicts: Verdicts,
    finals: BTreeSet<Vec<(String, i64)>>,
    classes: BTreeMap<String, usize>,
    reach: Option<SearchReach>,
}

fn search(
    case: &FaultCase,
    strategy: SearchStrategy,
    evidence: &Evidence,
    unsupported: &[Injected],
) -> Result<Outcome, String> {
    let mut a = adapter(case, Fault::None);
    a.unsupported = unsupported.to_vec();
    let mut dependence = Dependence::new(case.monitors.clone());
    if strategy != SearchStrategy::Exhaustive {
        dependence = dependence.with_evidence(evidence.clone());
    }
    let cfg = Config { campaign: id("faults"), strategy, seed: 7, budget: budget(1_000_000), dependence };
    let mut x = Explorer::new(cfg)?;
    let mut o = Outcome::default();
    while let Some(t) = x.next_trial(&mut a) {
        match &t.end {
            End::Complete => {
                let e = a.execution();
                o.complete += 1;
                o.moves.insert(a.steps.iter().map(|s| s.mv).collect());
                o.verdicts.extend(verdicts(&case.properties, &e));
                o.finals.insert(fin(&e));
                *o.classes.entry(trace_class_watching(&a.steps, &case.watched)).or_default() += 1;
            }
            End::SleepBlocked => {}
            other => return Err(format!("{}: trial {} ended {other:?}", strategy.as_str(), t.id)),
        }
    }
    let r = x.reach();
    if !r.finished || r.halted.is_some() || r.depth_cut > 0 || r.exhausted.is_some() {
        return Err(format!("{}: search did not finish within bounds: {r:?}", strategy.as_str()));
    }
    o.reach = Some(r);
    Ok(o)
}

#[derive(Default, Debug)]
struct Stats {
    generated: usize,
    skipped: usize,
    executed: usize,
    roles: BTreeMap<&'static str, usize>,
    widened: usize,
    order_sensitive: usize,
    shared_budget: usize,
    reference_executions: usize,
    fault_only_violations: usize,
    faults_explored: BTreeMap<String, u64>,
    pruned_sleep: usize,
    pruned_dpor: usize,
    sleep_complete: usize,
    dpor_complete: usize,
    exhaustive_trials: usize,
    degraded: usize,
    dpor_undegraded_pruned: usize,
}

fn compare(case: &FaultCase, evidence: &Evidence, stats: &mut Stats) -> Vec<String> {
    let mut bad = vec![];
    let reference = explore_with(&case.model, &case.faults, REFERENCE_LIMIT);
    let r_moves: BTreeSet<Vec<Move>> = reference.executions.iter().map(|e| e.moves.clone()).collect();
    let r_verdicts: Verdicts = reference.executions.iter().flat_map(|e| verdicts(&case.properties, e)).collect();
    let r_finals: BTreeSet<_> = reference.executions.iter().map(fin).collect();
    stats.reference_executions += reference.executions.len();
    let ex = match search(case, SearchStrategy::Exhaustive, evidence, &[]) {
        Ok(o) => o,
        Err(e) => return vec![e],
    };
    if ex.complete != reference.executions.len() || ex.moves != r_moves {
        bad.push(format!(
            "exhaustive: {} executions ({} distinct move sequences), reference {}",
            ex.complete,
            ex.moves.len(),
            reference.executions.len()
        ));
    }
    if ex.verdicts != r_verdicts {
        bad.push(format!("exhaustive verdict classes {:?} != reference {:?}", ex.verdicts, r_verdicts));
    }
    if ex.finals != r_finals {
        bad.push("exhaustive final states differ from the reference".into());
    }
    let reach = ex.reach.as_ref().unwrap();
    stats.exhaustive_trials += reach.trials as usize;
    // Exhaustive search explores every offered fault, expiry and value.
    for c in reach.choices.iter().flatten() {
        if c.explored != c.offered {
            bad.push(format!("exhaustive explored {} of {} {} alternatives", c.explored, c.offered, c.class));
        }
        if c.class.starts_with("fault:") {
            *stats.faults_explored.entry(c.class.clone()).or_default() += c.explored;
        }
    }
    let faulted = reference.executions.iter().any(|e| e.moves.iter().any(|m| matches!(m, Move::Fault(..))));
    if faulted && !reach.choices.iter().flatten().any(|c| c.class.starts_with("fault:") && c.explored > 0) {
        bad.push("faults happen in the reference but none was explored".into());
    }
    // Negative control: the same model without fault alternatives.
    let plain = explore_with(&case.model, &Faults::none(), REFERENCE_LIMIT);
    let p_verdicts: Verdicts = plain.executions.iter().flat_map(|e| verdicts(&case.properties, e)).collect();
    let fault_only: Vec<&(usize, &str)> =
        r_verdicts.iter().filter(|v| v.1 == "violated" && !p_verdicts.contains(v)).collect();
    if !fault_only.is_empty() && !plain.truncated {
        stats.fault_only_violations += 1;
        match search(case, SearchStrategy::Exhaustive, evidence, &EVERY_FAULT) {
            Ok(o) => {
                if o.verdicts != p_verdicts {
                    bad.push(format!(
                        "with faults excluded: verdicts {:?}, fault-free reference {:?}",
                        o.verdicts, p_verdicts
                    ));
                }
                let notes = &o.reach.as_ref().unwrap().notes;
                if !notes.iter().any(|n| n.contains("unsupported: the adapter cannot inject")) {
                    bad.push(format!("excluded faults are not reported: {notes:?}"));
                }
            }
            Err(e) => bad.push(format!("with faults excluded: {e}")),
        }
    }
    for strategy in [SearchStrategy::SleepSets, SearchStrategy::SourceDpor] {
        let o = match search(case, strategy, evidence, &[]) {
            Ok(o) => o,
            Err(e) => {
                bad.push(e);
                continue;
            }
        };
        let name = strategy.as_str();
        if o.verdicts != r_verdicts {
            let lost: Vec<_> = r_verdicts.difference(&o.verdicts).collect();
            bad.push(format!("{name}: lost verdict classes {lost:?}"));
        }
        if o.finals != r_finals {
            bad.push(format!("{name}: final states differ from the reference"));
        }
        let want: BTreeSet<&String> = ex.classes.keys().collect();
        let got: BTreeSet<&String> = o.classes.keys().collect();
        if want != got {
            bad.push(format!("{name}: {} of {} trace classes reached", got.len(), want.len()));
        }
        let r = o.reach.as_ref().unwrap();
        let degraded = r.notes.iter().any(|n| n.contains("degraded"));
        for c in r.choices.iter().flatten() {
            if c.explored > c.offered {
                bad.push(format!("{name}: explored {} of {} {}", c.explored, c.offered, c.class));
            }
        }
        match strategy {
            SearchStrategy::SleepSets => {
                stats.sleep_complete += o.complete;
                stats.pruned_sleep += (o.complete < ex.complete) as usize;
            }
            _ => {
                stats.dpor_complete += o.complete;
                stats.pruned_dpor += (o.complete < ex.complete) as usize;
                stats.degraded += degraded as usize;
                stats.dpor_undegraded_pruned += (!degraded && o.complete < ex.complete) as usize;
            }
        }
    }
    bad
}

#[test]
fn generated_fault_models_keep_every_verdict_class_under_reduction() {
    let evidence = fault_evidence();
    let mut stats = Stats::default();
    let mut failures = vec![];
    let mut g = Gen::new(0x5eed_0070);
    let want = cases();
    while stats.executed < want && stats.generated < want * 5 {
        let case = g.fault_case();
        stats.generated += 1;
        if explore_with(&case.model, &case.faults, REFERENCE_LIMIT).truncated {
            stats.skipped += 1;
            continue;
        }
        stats.executed += 1;
        for r in &case.roles {
            *stats.roles.entry(r).or_default() += 1;
        }
        stats.widened += case.widen.is_some() as usize;
        stats.order_sensitive += !case.watched.is_empty() as usize;
        stats.shared_budget += case.faults.total.is_some() as usize;
        let bad = compare(&case, &evidence, &mut stats);
        if !bad.is_empty() {
            failures.push(format!(
                "case {} roles {:?} faults {:?} {:?}: {}",
                stats.generated,
                case.roles,
                case.faults,
                case.model,
                bad.join("; ")
            ));
        }
    }
    eprintln!("{stats:#?}");
    assert!(failures.is_empty(), "{} failing case(s); first: {}", failures.len(), failures[0]);
    // The harness must not pass vacuously.
    let n = stats.executed;
    assert_eq!(n, want, "{stats:?}");
    for role in ["caller", "reconciler", "producer", "consumer", "leaser", "approver", "canceller", "chooser"] {
        assert!(stats.roles.get(role).copied().unwrap_or(0) > 0, "role {role} never generated: {stats:?}");
    }
    assert!(stats.fault_only_violations * 4 >= n, "too few violations need a fault: {stats:?}");
    assert!(stats.faults_explored.len() >= 5, "too few fault classes explored: {stats:?}");
    assert!(stats.widened * 4 >= n && stats.order_sensitive * 4 >= n, "{stats:?}");
    assert!(stats.pruned_sleep * 3 >= n, "sleep sets rarely pruned: {stats:?}");
    // Source-set DPOR explores an actor's alternatives together instead of
    // degrading: it must run undegraded and prune in a good share of cases.
    assert!(stats.dpor_undegraded_pruned * 3 >= n, "source-set DPOR rarely pruned undegraded: {stats:?}");
}
