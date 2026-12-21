//! Reference parity (qualification Q20, with Q17 and Q18 in the model):
//! generated finite models are enumerated by the independent reference
//! scheduler (`geo_reference::model::explore`) and searched through the
//! offer/permit protocol exhaustively, with sleep sets and with source-set
//! DPOR, all within the same bounds (every execution fits the depth bound;
//! budgets never bind). Exhaustive search must reproduce the reference
//! exactly; both reductions must reach the same verdict classes (every
//! property's violated/satisfied/unexercised set), the same final states and
//! every trace class of the exhaustive search, where trace classes come from
//! what each step actually touched, not from the engine's dependence.

mod support;

use geo_contracts::*;
use geo_reference::model::{Execution, Property, Verdict, check, explore};
use geo_search::conformance;
use geo_search::{Config, Dependence, End, Evidence, Explorer};
use std::collections::{BTreeMap, BTreeSet};
use support::generate::{Case, Gen};
use support::*;

const REFERENCE_LIMIT: usize = 1500;

fn cases() -> usize {
    std::env::var("GEO_SEARCH_PARITY_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(40)
}

/// Conformance evidence for the reference-model adapter, qualified once on
/// a fixed model (as a live adapter is qualified per version, not per workload).
pub fn model_evidence() -> Evidence {
    let mut g = Gen::new(0xc0f0);
    loop {
        let case = g.case();
        if explore(&case.model, 200).truncated {
            continue;
        }
        let mut a = ModelAdapter::new(case.model, Fault::None, case.widen);
        let r = conformance::check("reference-model-adapter@1", &mut a, budget(10_000));
        assert!(r.passed(), "{:?}", r);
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
    schedules: BTreeSet<Vec<usize>>,
    verdicts: Verdicts,
    finals: BTreeSet<Vec<(String, i64)>>,
    classes: BTreeMap<String, usize>,
    first_trial_alts: BTreeSet<String>,
    all_alts: BTreeSet<String>,
    reach: Option<SearchReach>,
}

fn search(case: &Case, strategy: SearchStrategy, evidence: &Evidence, fault: Fault) -> Result<Outcome, String> {
    let mut adapter = ModelAdapter::new(case.model.clone(), fault, case.widen);
    let mut dependence = Dependence::new(case.monitors.clone());
    if strategy != SearchStrategy::Exhaustive {
        dependence = dependence.with_evidence(evidence.clone());
    }
    let cfg = Config { campaign: id("parity"), strategy, seed: 7, budget: budget(1_000_000), dependence };
    let mut x = Explorer::new(cfg)?;
    let mut o = Outcome::default();
    while let Some(t) = x.next_trial(&mut adapter) {
        let alts = offered_ops(&t);
        if t.number == 0 {
            o.first_trial_alts = alts.clone();
        }
        o.all_alts.extend(alts);
        match &t.end {
            End::Complete => {
                let e = adapter.execution();
                o.complete += 1;
                o.schedules.insert(adapter.steps.iter().map(|s| s.actor).collect());
                o.verdicts.extend(verdicts(&case.properties, &e));
                o.finals.insert(fin(&e));
                *o.classes.entry(trace_class(&adapter.steps, &case.ordered)).or_default() += 1;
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
    with_spawn: usize,
    with_branch: usize,
    dynamic: usize,
    widened: usize,
    order_sensitive: usize,
    pruned_sleep: usize,
    pruned_dpor: usize,
    reference_executions: usize,
    sleep_complete: usize,
    dpor_complete: usize,
    dpor_trials: usize,
    sleep_trials: usize,
    exhaustive_trials: usize,
    redundant_sleep: usize,
    redundant_dpor: usize,
    degraded: usize,
}

fn compare(case: &Case, evidence: &Evidence, stats: &mut Stats) -> Vec<String> {
    let mut bad = vec![];
    let reference = explore(&case.model, REFERENCE_LIMIT);
    let r_schedules: BTreeSet<Vec<usize>> = reference.executions.iter().map(|e| e.schedule.clone()).collect();
    let r_verdicts: Verdicts = reference.executions.iter().flat_map(|e| verdicts(&case.properties, e)).collect();
    let r_finals: BTreeSet<_> = reference.executions.iter().map(fin).collect();
    stats.reference_executions += reference.executions.len();
    let ex = match search(case, SearchStrategy::Exhaustive, evidence, Fault::None) {
        Ok(o) => o,
        Err(e) => return vec![e],
    };
    if ex.complete != reference.executions.len() || ex.schedules != r_schedules {
        bad.push(format!(
            "exhaustive: {} executions ({} distinct), reference {}",
            ex.complete,
            ex.schedules.len(),
            reference.executions.len()
        ));
    }
    if ex.verdicts != r_verdicts {
        bad.push(format!("exhaustive verdict classes {:?} != reference {:?}", ex.verdicts, r_verdicts));
    }
    if ex.finals != r_finals {
        bad.push("exhaustive final states differ from the reference".into());
    }
    if ex.all_alts != ex.first_trial_alts {
        stats.dynamic += 1;
    }
    stats.exhaustive_trials += ex.reach.as_ref().unwrap().trials as usize;
    // Every fourth case also runs source-set DPOR on an adapter that cannot
    // state causality or actors: it must degrade, and still keep parity.
    let mut runs = vec![(SearchStrategy::SleepSets, Fault::None), (SearchStrategy::SourceDpor, Fault::None)];
    match stats.executed % 8 {
        2 => runs.push((SearchStrategy::SourceDpor, Fault::OmitCausality)),
        6 => runs.push((SearchStrategy::SourceDpor, Fault::OmitActors)),
        _ => {}
    }
    for (strategy, fault) in runs {
        let o = match search(case, strategy, evidence, fault) {
            Ok(o) => o,
            Err(e) => {
                bad.push(e);
                continue;
            }
        };
        let name = format!(
            "{}{}",
            strategy.as_str(),
            if fault == Fault::None { String::new() } else { format!(" ({fault:?})") }
        );
        if o.verdicts != r_verdicts {
            let lost: Vec<_> = r_verdicts.difference(&o.verdicts).collect();
            bad.push(format!("{name}: lost verdict classes {lost:?}"));
        }
        if o.finals != r_finals {
            bad.push(format!("{name}: final states differ from the reference"));
        }
        let ex_classes: BTreeSet<&String> = ex.classes.keys().collect();
        let got: BTreeSet<&String> = o.classes.keys().collect();
        if ex_classes != got {
            bad.push(format!(
                "{name}: {} of {} trace classes reached ({} complete executions)",
                got.len(),
                ex_classes.len(),
                o.complete
            ));
        }
        let redundant = if case.widen.is_none() { o.complete - o.classes.len() } else { 0 };
        if redundant > 0 && std::env::var("GEO_SEARCH_DEBUG").is_ok() {
            eprintln!("{name} redundant {redundant}: {:?}\n{:#?}", case.model, o.classes);
        }
        let r = o.reach.as_ref().unwrap();
        if r.notes.iter().any(|n| n.contains("degraded")) {
            stats.degraded += 1;
        }
        if fault != Fault::None {
            if r.decisions > 0 && !r.notes.iter().any(|n| n.contains("degraded")) {
                bad.push(format!("{name}: expected a degraded reduction"));
            }
            continue;
        }
        match strategy {
            SearchStrategy::SleepSets => {
                stats.sleep_complete += o.complete;
                stats.sleep_trials += r.trials as usize;
                stats.redundant_sleep += redundant;
                if o.complete < ex.complete {
                    stats.pruned_sleep += 1;
                }
            }
            _ => {
                stats.dpor_complete += o.complete;
                stats.dpor_trials += r.trials as usize;
                stats.redundant_dpor += redundant;
                if o.complete < ex.complete {
                    stats.pruned_dpor += 1;
                }
            }
        }
    }
    bad
}

#[test]
fn generated_models_keep_every_verdict_class_under_reduction() {
    let evidence = model_evidence();
    let mut stats = Stats::default();
    let mut failures = vec![];
    let mut g = Gen::new(0x5eed_0020);
    let want = cases();
    while stats.executed < want && stats.generated < want * 5 {
        let case = g.case();
        stats.generated += 1;
        if explore(&case.model, REFERENCE_LIMIT).truncated {
            stats.skipped += 1;
            continue;
        }
        stats.executed += 1;
        stats.with_spawn += case.has_spawn() as usize;
        stats.with_branch += case.has_branch() as usize;
        stats.widened += case.widen.is_some() as usize;
        stats.order_sensitive += !case.ordered.is_empty() as usize;
        let bad = compare(&case, &evidence, &mut stats);
        if !bad.is_empty() {
            failures.push(format!("case {} {:?}: {}", stats.generated, case.model, bad.join("; ")));
        }
    }
    eprintln!("{stats:#?}");
    assert!(failures.is_empty(), "{} failing case(s); first: {}", failures.len(), failures[0]);
    // The harness must not pass vacuously.
    let n = stats.executed;
    assert_eq!(n, want, "{stats:?}");
    assert!(stats.with_spawn * 5 >= n, "too few models spawn actors: {stats:?}");
    assert!(stats.with_branch * 4 >= n, "too few models branch: {stats:?}");
    assert!(stats.dynamic * 10 >= n, "too few models reveal operations absent from their first trial: {stats:?}");
    assert!(stats.widened * 3 >= n, "too few models widen footprints: {stats:?}");
    assert!(stats.order_sensitive * 3 >= n, "too few models carry an order-sensitive monitor: {stats:?}");
    assert!(stats.pruned_sleep * 3 >= n && stats.pruned_dpor * 3 >= n, "reductions rarely pruned: {stats:?}");
    assert!(stats.degraded * 8 >= n, "degraded source-set DPOR rarely exercised: {stats:?}");
}

#[test]
fn live_reexecution_discovers_actors_and_operations_absent_from_the_first_trial() {
    // Q17 in the model. A reads flag; only if it sees 1 does it spawn C,
    // which charges. B sets flag. The first trial (A first) offers neither
    // C nor its charge; later trials reach them by re-executing from reset,
    // and every permitted alternative was offered live in its own trial.
    use geo_reference::model::{Expr, Instr, Model};
    let c = vec![Instr::Effect { name: "charge", key: Expr::c(1) }];
    let a = vec![
        Instr::Read { var: "flag", into: "f" },
        Instr::JumpIfNot { cond: Expr::Eq(Box::new(Expr::l("f")), Box::new(Expr::c(1))), target: 3 },
        Instr::Spawn { program: c },
    ];
    let b = vec![Instr::Write { var: "flag", value: Expr::c(1) }];
    let model = Model { initial: [("flag", 0)].into_iter().collect(), actors: vec![a, b] };
    for strategy in [SearchStrategy::Exhaustive, SearchStrategy::SleepSets, SearchStrategy::SourceDpor] {
        let mut adapter = ModelAdapter::new(model.clone(), Fault::None, None);
        let mut dependence = Dependence::default();
        if strategy != SearchStrategy::Exhaustive {
            dependence = dependence.with_evidence(model_evidence());
        }
        let cfg = Config { campaign: id("q17"), strategy, seed: 1, budget: budget(100), dependence };
        let mut x = Explorer::new(cfg).unwrap();
        let mut trials = vec![];
        while let Some(t) = x.next_trial(&mut adapter) {
            for (d, alt) in t.decisions.iter().zip(&t.schedule) {
                assert!(d.eligible.iter().any(|a| a.id == alt.id), "permitted only what was offered in the trial");
            }
            let charged = adapter.steps.iter().any(|s| s.op == "effect:charge");
            trials.push((alt_ids(&t), charged, t.end));
        }
        let (first, charged, _) = &trials[0];
        assert!(
            !charged && !first.contains("a0.0:0"),
            "{}: first trial already had the spawned actor",
            strategy.as_str()
        );
        assert!(
            trials.iter().any(|(alts, charged, end)| *charged && alts.contains("a0.0:0") && *end == End::Complete),
            "{}: never reached the branch-only actor",
            strategy.as_str()
        );
        assert!(x.reach().finished);
    }
}

#[test]
fn an_explorer_permits_only_what_the_adapter_offered() {
    // Any alternative id the adapter never offered in this trial is refused
    // before a permit is sent: a saved trace cannot be permuted into a
    // "discovered" branch.
    use geo_search::ledger::{Ledger, PermitError};
    let ctx = ExecutionContext::TestTrial { campaign: None, trial: id("t0"), generation: Some(1) };
    let mut l = Ledger::new(ctx.clone());
    let alt = |a: &str| Alternative {
        id: id(a),
        op: OperationRef { boundary: Boundary::Custom, name: "write".into() },
        actor: Some(id(a)),
        footprints: vec![],
        enabled_by: Some(vec![]),
        kind: None,
    };
    let d = Decision {
        id: id("d0"),
        context: ctx,
        trigger: "t".into(),
        eligible: vec![alt("a0"), alt("a1")],
        excluded: BTreeMap::new(),
        chosen: None,
    };
    l.offer(d);
    assert_eq!(
        l.permit(&id("d0"), &id("a9"), id("c0")),
        Err(PermitError::NotEligible { decision: id("d0"), choice: id("a9") })
    );
    assert_eq!(l.permit(&id("d7"), &id("a0"), id("c0")), Err(PermitError::NotOpen(id("d7"))));
    assert!(l.permit(&id("d0"), &id("a0"), id("c0")).is_ok());
    assert_eq!(
        l.permit(&id("d0"), &id("a1"), id("c1")),
        Err(PermitError::AlreadyPermitted { decision: id("d0"), choice: id("a0") })
    );
    assert!(l.findings().is_empty());
}
