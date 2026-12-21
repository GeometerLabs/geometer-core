//! Fix verification on a new revision (Q30): a real fix is no longer
//! reproduced with exercise evidence; a removed endpoint or rule, a no-op, an
//! authorization change, a workload that no longer binds, changed
//! dependencies, incomplete evidence and a diverged replay without
//! neighbourhood evidence are never reported as fixed; an incomplete fix is
//! caught by neighbourhood trials.

mod support;

use geo_contracts::*;
use geo_replay::replay::{Recording, portable};
use geo_replay::shrink::{self, Config};
use geo_replay::verify::{self, NewRevision};
use geo_replay::*;
use support::*;

fn regression_of(app: App, rules: &[RefRule], w: Witness, neighborhood: u32) -> Regression {
    let o = RefRunner::new(app, rules.to_vec()).run(&w).unwrap();
    assert!(o.violated(&rules[0].rule.digest), "the regression's finding reproduces at rev-1");
    let rec: Recording = recording(&rules[0], Witness { recipe: w.recipe, forced: o.schedule.clone() }, o, "trial-1");
    verify::regression(id("reg-1"), portable(rec, ReplayCriterion::Exact).unwrap(), neighborhood)
}

fn evidence(w: &Worker, reg: &Regression, n: u64) -> NewRevision {
    let bytes = reg.replay.encode();
    NewRevision {
        replay: w.replay(&bytes),
        neighborhood: (0..n).map(|s| w.neighbour(&bytes, s)).collect(),
        binding_problems: vec![],
    }
}

fn fixed() -> App {
    App { refund: Refund::CheckThenAct, ..App::default() }
}

#[test]
fn q30_a_real_fix_is_no_longer_reproduced_with_exercise_evidence() {
    let (app, rules, w) = sequential_retry();
    let reg = regression_of(app, &rules, w, 3);
    assert_eq!(reg.requirements.len(), 4);
    assert!(reg.requirements.iter().all(|r| r.allowed.contains(&Expectation::Write)));
    let v = verify::verify(&reg, &evidence(&at_revision_2(fixed(), rules.clone()), &reg, 3));
    assert_eq!(v.verdict, FixVerdict::NoLongerReproduced, "{v:?}");
    assert_eq!((v.runs, v.exercised, v.violated), (4, 4, 0));
    assert!(v.unmet.is_empty());
    assert_eq!(v.revision, digest("rev-2"));
    assert!(v.reasons.iter().any(|r| r.contains("not a correctness proof")));
    assert!(v.reasons.iter().any(|r| r.contains("changed with the revision: revision")));
    // The fixed program takes other steps: the replay diverged, and the
    // neighbourhood carried the claim.
    assert!(v.replay.divergence.is_some(), "{:?}", v.replay);
    assert_eq!(FixVerification::decode(&v.encode()).unwrap(), v);

    // The unfixed revision still fails.
    let v = verify::verify(&reg, &evidence(&at_revision_2(app, rules), &reg, 3));
    assert_eq!(v.verdict, FixVerdict::Reproduced, "{v:?}");
    assert_eq!(v.violated, 4);
}

#[test]
fn q30_removed_endpoints_rules_and_paths_are_never_a_fix() {
    let (app, rules, w) = sequential_retry();
    let reg = regression_of(app, &rules, w, 3);
    let check = |what: &str, v: FixVerification, want: FixVerdict, detail: &str| {
        assert_ne!(v.verdict, FixVerdict::NoLongerReproduced, "{what}: {v:?}");
        assert_eq!(v.verdict, want, "{what}: {v:?}");
        let text = format!("{:?} {:?}", v.unmet, v.reasons);
        assert!(text.contains(detail), "{what}: {text}");
    };
    let with = |a: Refund| at_revision_2(App { refund: a, ..app }, rules.clone());
    check(
        "endpoint deleted",
        verify::verify(&reg, &evidence(&with(Refund::Deleted), &reg, 3)),
        FixVerdict::Inconclusive,
        "refund-a: observed rejection (404)",
    );
    check(
        "endpoint now a no-op",
        verify::verify(&reg, &evidence(&with(Refund::Noop), &reg, 3)),
        FixVerdict::Inconclusive,
        "rule refund-once unexercised",
    );
    check(
        "refunds now forbidden",
        verify::verify(&reg, &evidence(&with(Refund::Forbidden), &reg, 3)),
        FixVerdict::Inconclusive,
        "observed rejection (403)",
    );
    let mut w = at_revision_2(fixed(), rules.clone());
    w.rules.remove(0);
    check("rule removed", verify::verify(&reg, &evidence(&w, &reg, 3)), FixVerdict::Incompatible, "not evaluated");
    let mut w = at_revision_2(fixed(), rules.clone());
    w.rules[0].rule = rule_version(
        "refund-once",
        RuleBody::AtMostOnceEffect { tool: id("payments"), operation: "refund".into() },
        vec![EvidenceNeed::EffectReceipts],
    );
    check("rule meaning changed", verify::verify(&reg, &evidence(&w, &reg, 3)), FixVerdict::Incompatible, "meaning");
    let mut e = evidence(&at_revision_2(fixed(), rules.clone()), &reg, 3);
    e.binding_problems = vec!["refund-b: operation api:refund is no longer declared".into()];
    check("workload no longer binds", verify::verify(&reg, &e), FixVerdict::Incompatible, "no longer binds");
    let mut w = at_revision_2(fixed(), rules.clone());
    w.dependencies.insert("tool:payments".into(), digest("payments-contract-2"));
    check(
        "tool contract changed",
        verify::verify(&reg, &evidence(&w, &reg, 3)),
        FixVerdict::Incompatible,
        "tool:payments",
    );
    let mut w = at_revision_2(fixed(), rules.clone());
    w.model = ModelSource::FreshNewVersion;
    w.model_pin = Some(model_pin("2", None));
    check(
        "new model version",
        verify::verify(&reg, &evidence(&w, &reg, 3)),
        FixVerdict::Incompatible,
        "behaviour experiment",
    );
    let mut w = at_revision_2(fixed(), rules.clone());
    w.incomplete = true;
    check(
        "incomplete evidence",
        verify::verify(&reg, &evidence(&w, &reg, 3)),
        FixVerdict::Inconclusive,
        "evidence incomplete",
    );
    let mut w = at_revision_2(fixed(), rules.clone());
    w.reset_verified = false;
    check(
        "no verified reset",
        verify::verify(&reg, &evidence(&w, &reg, 3)),
        FixVerdict::Inconclusive,
        "verified reset",
    );
    // A diverged replay with no neighbourhood evidence proves nothing.
    let reg0 = Regression { neighborhood: 0, ..reg.clone() };
    check(
        "diverged replay without neighbourhood",
        verify::verify(&reg0, &evidence(&at_revision_2(fixed(), rules.clone()), &reg0, 0)),
        FixVerdict::Inconclusive,
        "0 of the 1 trial(s) required",
    );
    // Too few neighbourhood trials for what the regression requires.
    check(
        "short neighbourhood",
        verify::verify(&reg, &evidence(&at_revision_2(fixed(), rules.clone()), &reg, 2)),
        FixVerdict::Inconclusive,
        "2 of the 3 trial(s) required",
    );
}

/// A fix that refuses the duplicate retry with 409 changes the retry's
/// outcome from accepted to rejected: inconclusive under the default
/// requirements, no longer reproduced once the regression explicitly allows
/// that rejection. The allowance never excuses an unexercised rule or a
/// removed endpoint, and an unknown outcome cannot be allowed.
#[test]
fn a_correct_duplicate_rejection_counts_only_when_the_regression_allows_it() {
    let (app, rules, w) = sequential_retry();
    let reg = regression_of(app, &rules, w, 3);
    let reject = at_revision_2(App { refund: Refund::RejectDuplicate, ..app }, rules.clone());
    let v = verify::verify(&reg, &evidence(&reject, &reg, 3));
    assert_eq!(v.verdict, FixVerdict::Inconclusive, "{v:?}");
    assert!(v.unmet.iter().any(|u| u.contains("refund-b: observed rejection (409)")), "{:?}", v.unmet);
    let mut allowed = reg.clone();
    verify::allow(&mut allowed, &id("refund-b"), Expectation::Rejection).unwrap();
    assert_ne!(allowed.encode(), reg.encode(), "the decision is part of the regression");
    let v = verify::verify(&allowed, &evidence(&reject, &allowed, 3));
    assert_eq!(v.verdict, FixVerdict::NoLongerReproduced, "{v:?}");
    assert!(v.unmet.is_empty());
    // The allowance does not make a removed endpoint or a no-op a fix.
    for (what, a) in [("deleted", Refund::Deleted), ("no-op", Refund::Noop)] {
        let v =
            verify::verify(&allowed, &evidence(&at_revision_2(App { refund: a, ..app }, rules.clone()), &allowed, 3));
        assert_eq!(v.verdict, FixVerdict::Inconclusive, "{what}: {v:?}");
    }
    // The unfixed revision is still reproduced.
    let v = verify::verify(&allowed, &evidence(&at_revision_2(app, rules.clone()), &allowed, 3));
    assert_eq!(v.verdict, FixVerdict::Reproduced);
    let mut x = reg.clone();
    assert!(verify::allow(&mut x, &id("refund-b"), Expectation::Unknown).is_err());
    assert!(verify::allow(&mut x, &id("nowhere"), Expectation::Rejection).is_err());
}

#[test]
fn an_incomplete_fix_is_caught_by_the_neighbourhood() {
    // Refund and retry race here; check-then-act only fixes the sequential case.
    let (app, rules, w) = double_refund();
    let reg = regression_of(app, &rules, w, 8);
    let e = evidence(&at_revision_2(fixed(), rules.clone()), &reg, 8);
    assert!(!e.replay.observed.violated(&reg.rule_digest), "the replay alone looks fixed");
    let v = verify::verify(&reg, &e);
    assert_eq!(v.verdict, FixVerdict::Reproduced, "{v:?}");
    assert!(v.violated >= 1 && v.violated < v.runs, "{v:?}");
}

#[test]
fn generated_sabotaged_fixes_are_never_reported_fixed() {
    let n = std::env::var("GEO_REPLAY_VERIFY_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(15u64);
    let mut seen = std::collections::BTreeMap::new();
    let mut tried = 0;
    for seed in 0..n {
        let Some(c) = support::generate::case(seed) else { continue };
        tried += 1;
        let mut r = RefRunner::new(c.app, c.rules.clone());
        let s = shrink::shrink(&c.target, c.witness, &mut r, &Config::default()).unwrap();
        let rec = recording(&c.rules[0], s.witness, s.observed, "trial-1");
        let reg = verify::regression(id("reg"), portable(rec, ReplayCriterion::Exact).unwrap(), 4);
        let mut variants: Vec<(&str, Worker, Vec<String>)> = vec![];
        for (what, refund) in [
            ("unfixed", Refund::CheckThenAct),
            ("deleted", Refund::Deleted),
            ("no-op", Refund::Noop),
            ("forbidden", Refund::Forbidden),
            ("effect before auth", Refund::EffectBeforeAuth),
        ] {
            variants.push((what, at_revision_2(App { refund, ..c.app }, c.rules.clone()), vec![]));
        }
        let mut w = at_revision_2(c.app, c.rules.clone());
        w.rules.remove(0);
        variants.push(("rule removed", w, vec![]));
        let mut w = at_revision_2(c.app, c.rules.clone());
        w.incomplete = true;
        variants.push(("incomplete", w, vec![]));
        let mut w = at_revision_2(c.app, c.rules.clone());
        w.dependencies.insert("image:store-db".into(), digest("postgres-17"));
        variants.push(("dependency", w, vec![]));
        variants.push(("unbound", at_revision_2(c.app, c.rules.clone()), vec!["refund-a: route gone".into()]));
        for (what, w, problems) in variants {
            let mut e = evidence(&w, &reg, 4);
            e.binding_problems = problems;
            let v = verify::verify(&reg, &e);
            assert_ne!(v.verdict, FixVerdict::NoLongerReproduced, "seed {seed} {what}: {v:?}");
            if what == "unfixed" {
                assert_eq!(v.verdict, FixVerdict::Reproduced, "seed {seed}: {v:?}");
            }
            *seen.entry((what, v.verdict.as_str())).or_insert(0) += 1;
        }
    }
    eprintln!("{tried} regressions: {seen:?}");
    assert!(tried * 4 >= n * 3);
}
