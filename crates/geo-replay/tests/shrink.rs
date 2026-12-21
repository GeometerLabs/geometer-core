//! Minimization over the reference model (Q28): generated witnesses shrink
//! while the same rule meaning stays violated, setup and bindings stay and
//! kept nodes behave as before; each rejection class has a negative
//! control; a violation-only oracle is shown to accept an authentication
//! error that the judge refuses.

mod support;

use geo_contracts::*;
use geo_replay::shrink::{self, Attempt, Baseline, Config, ShrinkError, judge, without_nodes};
use geo_replay::*;
use support::*;

fn cases() -> u64 {
    std::env::var("GEO_REPLAY_SHRINK_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(30)
}

fn cfg(budget: u32) -> Config {
    Config { budget, rounds: 8, ..Default::default() }
}

fn ids(g: &ActionGraph) -> Vec<&str> {
    g.nodes.iter().map(|n| n.id.as_str()).collect()
}

#[test]
fn generated_witnesses_shrink_and_keep_the_same_violation() {
    let (mut tried, mut shrunk, mut minimal, mut smaller_graph) = (0, 0, 0, 0);
    let mut classes = std::collections::BTreeMap::new();
    for seed in 0..cases() {
        let Some(c) = support::generate::case(seed) else { continue };
        tried += 1;
        let mut runner = RefRunner::new(c.app, c.rules.clone());
        let s = shrink::shrink(&c.target, c.witness.clone(), &mut runner, &cfg(800))
            .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        let r = &s.report;
        assert!(r.result.nodes <= r.original.nodes && r.result.forced <= r.original.forced, "seed {seed}");
        assert!(r.result.inputs <= r.original.inputs, "seed {seed}");
        assert!(r.runs <= r.budget, "seed {seed}");
        for st in &r.steps {
            assert_eq!(st.accepted, st.rejection.is_none(), "seed {seed}: {st:?}");
            if let Some(x) = st.rejection {
                *classes.entry(x.as_str()).or_insert(0) += 1;
                if matches!(
                    x,
                    ShrinkRejection::DroppedSetup | ShrinkRejection::BrokenBinding | ShrinkRejection::InvalidWorkload
                ) {
                    assert!(!st.ran, "seed {seed}: structural rejection ran: {st:?}");
                }
            }
        }
        // Declared setup and bindings survive.
        for n in c.witness.recipe.graph.nodes.iter().filter(|n| n.stage == Stage::Setup) {
            assert!(ids(&s.witness.recipe.graph).contains(&n.id.as_str()), "seed {seed}: setup {} dropped", n.id);
        }
        assert!(geo_workloads::validate(&s.witness.recipe.graph).is_empty(), "seed {seed}");
        assert_eq!(r.workload, s.witness.recipe);
        assert_eq!(r.forced, s.witness.forced);
        // An independent re-run from reset shows the same violation, no new
        // one, and every kept node behaving exactly as in the original.
        let mut fresh = RefRunner::new(c.app, c.rules.clone());
        let base = fresh.run(&c.witness).unwrap();
        let again = fresh.run(&s.witness).unwrap();
        assert!(again.violated(&c.target.digest), "seed {seed}: shrunk witness does not reproduce");
        for x in &again.checks {
            if x.result.verdict == CheckVerdict::Violated {
                assert!(base.violated(&x.digest), "seed {seed}: new violation {}", x.result.rule);
            }
        }
        let (b0, b1) = (behaviours(&c.witness.recipe.graph, &base), behaviours(&s.witness.recipe.graph, &again));
        for n in &s.witness.recipe.graph.nodes {
            assert!(b1[&n.id].same(&b0[&n.id]), "seed {seed}: {} {:?} -> {:?}", n.id, b0[&n.id], b1[&n.id]);
        }
        // Deterministic: the same case shrinks to the same report.
        let mut runner2 = RefRunner::new(c.app, c.rules.clone());
        let s2 = shrink::shrink(&c.target, c.witness.clone(), &mut runner2, &cfg(800)).unwrap();
        assert_eq!(s2.report.encode(), r.encode(), "seed {seed}: not deterministic");
        // A one-minimal claim is checked independently: every single node
        // removal and every single released decision is refused.
        if r.minimality == Minimality::OneMinimal {
            minimal += 1;
            let bl = Baseline::of(&c.witness, &base);
            for n in s.witness.recipe.graph.nodes.iter().filter(|n| n.stage != Stage::Setup) {
                if let Ok(w) = without_nodes(&s.witness, std::slice::from_ref(&n.id), &fresh) {
                    let o = fresh.run(&w).unwrap();
                    assert!(judge(&c.target, &bl, &w, &o).is_err(), "seed {seed}: removing {} is still accepted", n.id);
                }
            }
            for f in &s.witness.forced {
                let mut w = s.witness.clone();
                w.forced.retain(|x| x != f);
                let o = fresh.run(&w).unwrap();
                assert!(judge(&c.target, &bl, &w, &o).is_err(), "seed {seed}: releasing {f} is still accepted");
            }
        } else {
            assert!(r.exhausted.is_some(), "seed {seed}: smallest_known must say why");
        }
        shrunk += (r.result.forced < r.original.forced) as u64;
        smaller_graph += (r.result.nodes < r.original.nodes) as u64;
    }
    eprintln!(
        "tried {tried}, fewer decisions {shrunk}, fewer nodes {smaller_graph}, one-minimal {minimal}, rejections {classes:?}"
    );
    assert!(tried * 4 >= cases() * 3, "too few generated cases violate: {tried}");
    assert_eq!(shrunk, tried, "every forced schedule shrinks");
    assert!(smaller_graph * 2 >= tried, "noise nodes are removed in most cases");
    assert!(minimal * 2 >= tried, "most cases end one-minimal within the budget");
}

/// Refunds that pay before checking the session: without a login the
/// double refund still happens, now behind 401 responses.
fn leaky(login_setup: bool) -> (App, Vec<RefRule>, Obligation, Witness) {
    let app = App { refund: Refund::EffectBeforeAuth, ..App::default() };
    let rules = vec![refund_once()];
    let target = Obligation::of(&rules[0].rule);
    let login = node("login-alice", "alice", "login", &[]);
    let mut retry = consumes(node("refund-b", "alice", "refund", &[]), "order-1");
    retry.retry_of = Some(id("refund-a"));
    let nodes = vec![
        if login_setup { setup(login) } else { login },
        node("order-1", "alice", "create_order", &["login-alice"]),
        consumes(node("refund-a", "alice", "refund", &[]), "order-1"),
        retry,
        node("browse-1", "alice", "browse", &["login-alice"]),
    ];
    (app, rules, target, Witness { recipe: recipe(nodes), forced: vec![] })
}

#[test]
fn q28_a_shrink_into_an_authentication_error_is_refused() {
    let (app, rules, target, w) = leaky(false);
    let mut runner = RefRunner::new(app, rules.clone());
    let base = runner.run(&w).unwrap();
    assert!(base.violated(&target.digest));
    let cand = without_nodes(&w, &[id("login-alice")], &runner).unwrap();
    let o = runner.run(&cand).unwrap();
    // A violation-only oracle would take it: the rule is still violated.
    assert!(o.violated(&target.digest), "the negative control needs the rule still violated");
    let err = judge(&target, &Baseline::of(&w, &base), &cand, &o).unwrap_err();
    assert_eq!(err.0, ShrinkRejection::Authentication, "{err:?}");
    assert!(err.1.contains("refund-a") && err.1.contains("401"), "{}", err.1);

    let s = shrink::shrink(&target, w.clone(), &mut runner, &cfg(200)).unwrap();
    assert!(ids(&s.witness.recipe.graph).contains(&"login-alice"));
    assert!(!ids(&s.witness.recipe.graph).contains(&"browse-1"), "noise still removed");
    assert!(
        s.report
            .steps
            .iter()
            .any(|st| st.rejection == Some(ShrinkRejection::Authentication) && st.change.contains("login-alice")),
        "the refused shrink is reported"
    );
    assert!(s.observed.outcomes.iter().all(|x| x.status != Some(401)));

    // The same search with a violation-only oracle ends on a witness whose
    // nodes fail authentication: the failure it shows is a different one.
    let mut cur = w.clone();
    let mut naive = RefRunner::new(app, rules);
    let items: Vec<Id> = cur.recipe.graph.nodes.iter().map(|n| n.id.clone()).collect();
    shrink::ddmin(items, |set| match without_nodes(&cur, set, &naive) {
        Ok(c) if naive.run(&c).unwrap().violated(&target.digest) => {
            cur = c;
            Attempt::Accepted
        }
        _ => Attempt::Rejected,
    });
    let last = naive.run(&cur).unwrap();
    assert!(!ids(&cur.recipe.graph).contains(&"login-alice"));
    assert!(last.outcomes.iter().any(|x| x.status == Some(401)), "{:?}", last.outcomes);
}

#[test]
fn q28_declared_setup_is_kept_and_its_removal_reported() {
    let (app, rules, target, w) = leaky(true);
    let mut runner = RefRunner::new(app, rules);
    let err = without_nodes(&w, &[id("login-alice")], &runner).unwrap_err();
    assert_eq!(err.0, ShrinkRejection::DroppedSetup);
    let s = shrink::shrink(&target, w, &mut runner, &cfg(200)).unwrap();
    assert!(ids(&s.witness.recipe.graph).contains(&"login-alice"));
    let st = &s.report.steps[0];
    assert_eq!((st.pass.as_str(), st.ran, st.rejection), ("setup", false, Some(ShrinkRejection::DroppedSetup)));
    assert_eq!(s.report.minimality, Minimality::OneMinimal);
}

#[test]
fn a_consumer_of_a_removed_output_is_a_broken_binding_decided_without_running() {
    let (app, rules, target, w) = leaky(false);
    let mut runner = RefRunner::new(app, rules);
    let err = without_nodes(&w, &[id("order-1")], &runner).unwrap_err();
    assert_eq!(err.0, ShrinkRejection::BrokenBinding);
    assert!(err.1.contains("consumes the output of order-1"), "{}", err.1);
    let err = without_nodes(&w, &[id("refund-a")], &runner).unwrap_err();
    assert!(err.1.contains("refund-b retries refund-a"), "{}", err.1);
    let s = shrink::shrink(&target, w, &mut runner, &cfg(200)).unwrap();
    let broken: Vec<_> =
        s.report.steps.iter().filter(|x| x.rejection == Some(ShrinkRejection::BrokenBinding)).collect();
    assert!(!broken.is_empty() && broken.iter().all(|x| !x.ran));
    // Structural refusals cost no run.
    assert_eq!(s.report.runs as usize, s.report.steps.iter().filter(|x| x.ran).count());
}

/// Unchecked refunds pay twice on a sequential retry; a deposit and a
/// withdrawal ride along.
fn double_refund_with_balance(withdraw_checked: bool) -> (App, Vec<RefRule>, Obligation, Witness) {
    let app = App { refund: Refund::Unchecked, withdraw_checked };
    let rules = vec![refund_once(), balance_nonnegative()];
    let target = Obligation::of(&rules[0].rule);
    let mut retry = consumes(node("refund-b", "alice", "refund", &[]), "order-1");
    retry.retry_of = Some(id("refund-a"));
    let nodes = vec![
        setup(node("login-alice", "alice", "login", &[])),
        node("order-1", "alice", "create_order", &["login-alice"]),
        consumes(node("refund-a", "alice", "refund", &[]), "order-1"),
        retry,
        input(node("deposit-1", "alice", "deposit", &["login-alice"]), "body.amount", lit(Value::int(100))),
        input(node("withdraw-1", "alice", "withdraw", &["deposit-1"]), "body.amount", lit(Value::int(60))),
    ];
    (app, rules, target, Witness { recipe: recipe(nodes), forced: vec![] })
}

#[test]
fn each_executed_rejection_class_has_a_negative_control() {
    // different_violation: without the deposit, an unchecked withdrawal
    // overdraws while the refund rule is still violated.
    let (app, rules, target, w) = double_refund_with_balance(false);
    let mut r = RefRunner::new(app, rules);
    let base = r.run(&w).unwrap();
    assert!(base.violated(&target.digest));
    let bl = Baseline::of(&w, &base);
    let c = without_nodes(&w, &[id("deposit-1")], &r).unwrap();
    let o = r.run(&c).unwrap();
    assert!(o.violated(&target.digest));
    assert_eq!(judge(&target, &bl, &c, &o).unwrap_err().0, ShrinkRejection::DifferentViolation);

    // outcome_changed: a checked withdrawal is now refused (400), the
    // refund rule still violated.
    let (app, rules, target, w) = double_refund_with_balance(true);
    let mut r = RefRunner::new(app, rules);
    let base = r.run(&w).unwrap();
    let bl = Baseline::of(&w, &base);
    let c = without_nodes(&w, &[id("deposit-1")], &r).unwrap();
    let o = r.run(&c).unwrap();
    let err = judge(&target, &bl, &c, &o).unwrap_err();
    assert_eq!(err.0, ShrinkRejection::OutcomeChanged, "{err:?}");
    assert!(err.1.contains("withdraw-1: write (200) -> rejection (400)"), "{}", err.1);

    // unexercised: without the refunds nothing is refunded.
    let c = without_nodes(&w, &[id("refund-a"), id("refund-b")], &r).unwrap();
    let o = r.run(&c).unwrap();
    assert_eq!(judge(&target, &bl, &c, &o).unwrap_err().0, ShrinkRejection::Unexercised);

    // diverged: a forced alternative that is never offered.
    let mut c = w.clone();
    c.forced = vec![id("refund-a/99")];
    let o = r.run(&c).unwrap();
    assert_eq!(judge(&target, &bl, &c, &o).unwrap_err().0, ShrinkRejection::Diverged);

    // unknown: evidence incomplete.
    r.incomplete = true;
    let o = r.run(&w).unwrap();
    assert_eq!(judge(&target, &bl, &w, &o).unwrap_err().0, ShrinkRejection::Unknown);
    // unknown: the rule was not evaluated at all.
    r.incomplete = false;
    r.rules = vec![balance_nonnegative()];
    let o = r.run(&w).unwrap();
    assert_eq!(judge(&target, &bl, &w, &o).unwrap_err().0, ShrinkRejection::Unknown);

    // not_violated: the racy refund with its race released.
    let rules = vec![refund_once()];
    let target = Obligation::of(&rules[0].rule);
    let w = race(&[]);
    let found = find_violation(App::default(), &rules, &w.recipe, &target, 7, 500).expect("a racing schedule");
    let mut r = RefRunner::new(App::default(), rules);
    let base = r.run(&found).unwrap();
    let bl = Baseline::of(&found, &base);
    let released = Witness { recipe: found.recipe.clone(), forced: vec![] };
    let o = r.run(&released).unwrap();
    assert_eq!(judge(&target, &bl, &released, &o).unwrap_err().0, ShrinkRejection::NotViolated);
}

/// Two racy refunds of one order, with extra nodes placed before the order
/// in graph order.
fn race(extra: &[ActionNode]) -> Witness {
    let mut nodes =
        vec![setup(node("login-alice", "alice", "login", &[])), setup(node("login-bob", "bob", "login", &[]))];
    nodes.extend(extra.iter().cloned());
    nodes.extend([
        node("order-1", "alice", "create_order", &["login-alice"]),
        consumes(node("refund-a", "alice", "refund", &[]), "order-1"),
        consumes(node("refund-b", "alice", "refund", &[]), "order-1"),
    ]);
    Witness { recipe: recipe(nodes), forced: vec![] }
}

#[test]
fn forced_decisions_shrink_to_the_ordering_the_race_needs() {
    let rules = vec![refund_once()];
    let target = Obligation::of(&rules[0].rule);
    let w = race(&[node("browse-1", "bob", "browse", &["login-bob"])]);
    let found = find_violation(App::default(), &rules, &w.recipe, &target, 3, 500).expect("a racing schedule");
    let mut r = RefRunner::new(App::default(), rules.clone());
    let s = shrink::shrink(&target, found.clone(), &mut r, &cfg(500)).unwrap();
    assert_eq!(s.report.minimality, Minimality::OneMinimal);
    assert!((1..=3).contains(&s.witness.forced.len()), "forced {:?} from {}", s.witness.forced, found.forced.len());
    assert!(s.witness.forced.iter().all(|f| f.as_str().starts_with("refund-")), "{:?}", s.witness.forced);
    assert_eq!(ids(&s.witness.recipe.graph), ["login-alice", "login-bob", "order-1", "refund-a", "refund-b"]);
    // The kept ordering constraints are what makes the race happen.
    let o = r.run(&Witness { recipe: s.witness.recipe.clone(), forced: vec![] }).unwrap();
    assert!(!o.violated(&target.digest));
}

#[test]
fn removing_a_node_keeps_forced_decisions_anchored_to_their_nodes() {
    let rules = vec![refund_once()];
    let target = Obligation::of(&rules[0].rule);
    let noise = node("browse-1", "bob", "browse", &["login-bob"]);
    let w = race(&[noise]);
    let mut r = RefRunner::new(App::default(), rules);
    // Force the race; the default policy runs browse-1 before the order.
    let forcing = Witness { recipe: w.recipe.clone(), forced: vec![id("refund-b/2"), id("refund-a/4")] };
    let o = r.run(&forcing).unwrap();
    assert!(o.violated(&target.digest), "{:?}", o.schedule);
    let full = Witness { recipe: w.recipe.clone(), forced: o.schedule.clone() };
    let first_refund = full.forced.iter().position(|f| f.as_str().starts_with("refund-")).unwrap();
    assert!(full.forced[..first_refund].iter().any(|f| f.as_str().starts_with("browse-1/")), "{:?}", full.forced);
    let bl = Baseline::of(&full, &r.run(&full).unwrap());
    let c = without_nodes(&full, &[id("browse-1")], &r).unwrap();
    assert_eq!(c.forced.len(), full.forced.len() - 3, "browse-1's three steps go with it");
    let o = r.run(&c).unwrap();
    assert!(judge(&target, &bl, &c, &o).is_ok(), "{:?}", judge(&target, &bl, &c, &o));
}

#[test]
fn values_simplify_to_the_smallest_violating_input() {
    let rules = vec![balance_nonnegative()];
    let target = Obligation::of(&rules[0].rule);
    let app = App { withdraw_checked: false, ..App::default() };
    let nodes = vec![
        setup(node("login-alice", "alice", "login", &[])),
        input(node("deposit-1", "alice", "deposit", &["login-alice"]), "body.amount", lit(Value::int(100))),
        input(
            node("withdraw-1", "alice", "withdraw", &["deposit-1"]),
            "body.amount",
            generated("int_boundary", &[("min", Value::int(1)), ("max", Value::int(500)), ("pick", Value::str("max"))]),
        ),
        input(node("note-1", "alice", "note", &["login-alice"]), "body.text", lit(Value::str("please refund me soon"))),
    ];
    let w = Witness { recipe: recipe(nodes), forced: vec![] };
    let mut r = RefRunner::new(app, rules);
    let s = shrink::shrink(&target, w, &mut r, &cfg(300)).unwrap();
    assert_eq!(ids(&s.witness.recipe.graph), ["login-alice", "withdraw-1"]);
    let wd = &s.witness.recipe.graph.nodes[1];
    assert!(
        matches!(&wd.inputs["body.amount"], Binding::Generated { params, .. } if params["pick"] == Value::str("min")),
        "{:?}",
        wd.inputs
    );
    assert!(s.report.simplified >= 1);
    // Identity slots are never simplified; the unused greeting may be.
    assert_eq!(s.witness.recipe.parameters["customer"], Value::str("cust-1"));
    assert_eq!(s.report.minimality, Minimality::OneMinimal);
}

#[test]
fn literal_values_shrink_toward_zero_until_the_violation_would_go() {
    let rules = vec![balance_nonnegative()];
    let target = Obligation::of(&rules[0].rule);
    let app = App { withdraw_checked: false, ..App::default() };
    let nodes = vec![
        setup(node("login-alice", "alice", "login", &[])),
        setup(input(node("deposit-1", "alice", "deposit", &["login-alice"]), "body.amount", lit(Value::int(40)))),
        input(node("withdraw-1", "alice", "withdraw", &["deposit-1"]), "body.amount", lit(Value::int(100))),
    ];
    let w = Witness { recipe: recipe(nodes), forced: vec![] };
    let mut r = RefRunner::new(app, rules);
    let s = shrink::shrink(&target, w, &mut r, &cfg(300)).unwrap();
    // Declared setup keeps its deposit input; the withdrawal must exceed it.
    let amount = |n: &str| match &s.witness.recipe.graph.nodes.iter().find(|x| x.id.as_str() == n).unwrap().inputs["body.amount"]
    {
        Binding::Literal { value } => value.as_i128().unwrap(),
        b => panic!("{b:?}"),
    };
    assert_eq!(amount("withdraw-1"), 41);
    assert_eq!(s.report.minimality, Minimality::OneMinimal);
}

#[test]
fn budget_exhaustion_is_reported_and_claims_no_minimality() {
    let Some(c) = (0..20).find_map(support::generate::case) else { panic!("no generated case") };
    let mut r = RefRunner::new(c.app, c.rules.clone());
    let s = shrink::shrink(&c.target, c.witness, &mut r, &cfg(3)).unwrap();
    assert_eq!(s.report.runs, 3);
    assert_eq!(s.report.minimality, Minimality::SmallestKnown);
    assert_eq!(s.report.exhausted.as_deref(), Some("run budget 3 spent"));
}

#[test]
fn inconclusive_evidence_never_supports_a_minimality_claim() {
    struct Flaky(RefRunner, u32);
    impl Runner for Flaky {
        fn run(&mut self, w: &Witness) -> Result<Observed, String> {
            self.1 += 1;
            let mut o = self.0.run(w)?;
            o.complete = self.1 == 1;
            Ok(o)
        }
    }
    let (app, rules, target, w) = leaky(false);
    let mut r = Flaky(RefRunner::new(app, rules), 0);
    let s = shrink::shrink(&target, w.clone(), &mut r, &cfg(100)).unwrap();
    assert_eq!(s.witness, w, "nothing is accepted without complete evidence");
    assert_eq!(s.report.minimality, Minimality::SmallestKnown);
    assert!(s.report.exhausted.as_deref().unwrap().starts_with("no minimality claim"));
    assert!(s.report.steps.iter().filter(|x| x.ran).all(|x| x.rejection == Some(ShrinkRejection::Unknown)));
}

/// Flake policy for live runners: every candidate runs `confirm` times and
/// the verdicts must agree. A runner that loses the violation on every other
/// run makes every accepted-looking candidate flaky: nothing is accepted,
/// each such step says so, and no minimality claim is made. A flaky original
/// is not shrunk at all.
#[test]
fn flaky_candidates_are_reported_not_accepted() {
    struct Alternating(RefRunner, u32);
    impl Runner for Alternating {
        fn run(&mut self, w: &Witness) -> Result<Observed, String> {
            self.1 += 1;
            let mut o = self.0.run(w)?;
            // Runs 1 and 2 (the original, twice) are faithful; later even runs lose the violation.
            if self.1 > 2 && self.1.is_multiple_of(2) {
                for c in &mut o.checks {
                    if c.result.verdict == CheckVerdict::Violated {
                        c.result.verdict = CheckVerdict::SatisfiedOnObservedExecution;
                    }
                }
            }
            Ok(o)
        }
    }
    let (app, rules, w) = double_refund();
    let target = Obligation::of(&rules[0].rule);
    let noisy = {
        let mut w = w.clone();
        w.recipe.graph.nodes.push(input(
            node("note-1", "alice", "note", &["login-alice"]),
            "body.text",
            lit(Value::str("noise")),
        ));
        w
    };
    let confirm = Config { budget: 200, rounds: 4, confirm: 2 };
    // Deterministic runner, confirm 2: the noise goes, every candidate ran twice.
    let mut r = RefRunner::new(app, rules.clone());
    let s = shrink::shrink(&target, noisy.clone(), &mut r, &confirm).unwrap();
    assert!(!ids(&s.witness.recipe.graph).contains(&"note-1"));
    let ran = s.report.steps.iter().filter(|x| x.ran).count() as u32;
    assert_eq!(s.report.runs, 2 * ran, "each executed candidate ran twice");
    assert!(s.report.steps.iter().filter(|x| x.accepted).all(|x| x.detail.ends_with("(in 2 of 2 runs)")));
    // Flaky runner: nothing is accepted, the flake is reported, no minimality claim.
    let mut f = Alternating(RefRunner::new(app, rules.clone()), 0);
    let s = shrink::shrink(&target, noisy.clone(), &mut f, &confirm).unwrap();
    assert_eq!(s.witness, noisy, "a flaky candidate is never accepted");
    assert!(
        s.report.steps.iter().any(|x| x.rejection == Some(ShrinkRejection::Unknown) && x.detail.starts_with("flaky:"))
    );
    assert_eq!(s.report.minimality, Minimality::SmallestKnown);
    // A flaky original is not shrunk.
    struct LosesSecond(RefRunner, u32);
    impl Runner for LosesSecond {
        fn run(&mut self, w: &Witness) -> Result<Observed, String> {
            self.1 += 1;
            let mut o = self.0.run(w)?;
            if self.1 == 2 {
                o.checks.iter_mut().for_each(|c| c.result.verdict = CheckVerdict::SatisfiedOnObservedExecution);
            }
            Ok(o)
        }
    }
    let e = shrink::shrink(&target, w, &mut LosesSecond(RefRunner::new(app, rules), 0), &confirm).unwrap_err();
    assert!(matches!(&e, ShrinkError::NotReproduced(d) if d.starts_with("flaky: run 2")), "{e}");
}

#[test]
fn a_witness_that_does_not_reproduce_is_not_shrunk() {
    let rules = vec![refund_once()];
    let target = Obligation::of(&rules[0].rule);
    let mut r = RefRunner::new(App::default(), rules);
    // The default policy runs the refunds one after the other: no race.
    let e = shrink::shrink(&target, race(&[]), &mut r, &cfg(10)).unwrap_err();
    assert!(matches!(&e, ShrinkError::NotReproduced(d) if d.contains("satisfied")), "{e}");
    let mut w = race(&[]);
    w.recipe.graph.nodes[3].after = vec![id("nowhere")];
    assert!(matches!(shrink::shrink(&target, w, &mut r, &cfg(10)), Err(ShrinkError::Invalid(_))));
}
