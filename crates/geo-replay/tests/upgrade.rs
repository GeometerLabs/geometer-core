//! Model upgrades (Q56, capability A40): the recorded-output regression and
//! fresh samples of the new model are separate experiments with separate
//! claims; replaying the old model's outputs never evaluates an upgrade;
//! mislabelled runs are refused. No model is called: runs are classified.

mod support;

use geo_contracts::*;
use geo_replay::Runner;
use geo_replay::replay::{ReplayRun, portable};
use geo_replay::upgrade;
use support::*;

fn recipe() -> (App, Vec<RefRule>, PortableReplay) {
    let (app, rules, w) = sequential_retry();
    let o = RefRunner::new(app, rules.clone()).run(&w).unwrap();
    let rec = recording(&rules[0], geo_replay::Witness { recipe: w.recipe, forced: o.schedule.clone() }, o, "trial-1");
    (app, rules, portable(rec, ReplayCriterion::Exact).unwrap())
}

fn baseline() -> ModelPin {
    model_pin("1", Some("tape-1"))
}

fn candidate() -> ModelPin {
    model_pin("2", None)
}

/// Samples of the candidate model: the application at `app`, answered by
/// fresh calls (the model's choices are what the runs contain).
fn samples(app: App, rules: &[RefRule], p: &PortableReplay, n: u64) -> Vec<ReplayRun> {
    let mut w = matching_worker(app, rules.to_vec());
    w.model = ModelSource::FreshNewVersion;
    w.model_pin = Some(candidate());
    (0..n).map(|s| w.neighbour(&p.encode(), s)).collect()
}

fn no_positive_claim(r: &ModelUpgradeReport) {
    for c in &r.claims {
        let l = c.to_lowercase();
        assert!(!l.contains("pass") && !l.contains("safe") && !l.contains("verified"), "{c}");
    }
}

#[test]
fn q56_replaying_recorded_outputs_never_evaluates_an_upgrade() {
    let (app, rules, p) = recipe();
    let recorded = matching_worker(app, rules).replay(&p.encode());
    let r = upgrade::report(&p, &baseline(), &candidate(), Some(&recorded), &[], 5).unwrap();
    assert_eq!(r.result, UpgradeResult::NotEvaluated);
    assert_eq!(r.samples, 0);
    let rec = r.recorded.as_ref().unwrap();
    assert_eq!(rec.model, ModelSource::RecordedOutput);
    assert_eq!(rec.state, ReproductionState::ExactWithinEnvelope);
    assert!(r.claims[0].starts_with("recorded-output regression with stand-in-chat@1: exact_within_envelope"));
    assert!(r.claims[0].contains("say nothing about stand-in-chat@2"));
    assert!(r.claims[1].starts_with("upgrade to stand-in-chat@2 not evaluated"), "{:?}", r.claims);
    no_positive_claim(&r);
    assert_eq!(ModelUpgradeReport::decode(&r.encode()).unwrap(), r);
}

#[test]
fn q56_fresh_samples_are_a_separate_experiment_within_a_budget() {
    let (app, rules, p) = recipe();
    let recorded = matching_worker(app, rules.clone()).replay(&p.encode());
    // The new model's behaviour still reaches the unchecked double refund.
    let r = upgrade::report(&p, &baseline(), &candidate(), Some(&recorded), &samples(app, &rules, &p, 3), 5).unwrap();
    assert_eq!((r.result, r.samples, r.violated, r.budget), (UpgradeResult::ViolationsFound, 3, 3, 5));
    assert!(
        r.claims[1].starts_with("behaviour change: 3 of 3 fresh sample(s) of stand-in-chat@2 violated refund-once")
    );
    // Against the fixed application no sample violates: that is a bounded
    // sample, stated as such.
    let fixed = App { refund: Refund::CheckThenAct, ..app };
    let r = upgrade::report(&p, &baseline(), &candidate(), None, &samples(fixed, &rules, &p, 4), 4).unwrap();
    assert_eq!((r.result, r.satisfied), (UpgradeResult::NoneFoundInSamples, 4));
    assert!(r.claims[0] == "recorded-output regression not run");
    assert!(r.claims[1].contains("sampling is not enumeration of model output"));
    no_positive_claim(&r);
    // An incomplete sample makes the experiment inconclusive.
    let mut s = samples(fixed, &rules, &p, 2);
    s[1].observed.complete = false;
    let r = upgrade::report(&p, &baseline(), &candidate(), None, &s, 4).unwrap();
    assert_eq!((r.result, r.unexercised), (UpgradeResult::Inconclusive, 1));
}

#[test]
fn mislabelled_or_unbudgeted_experiments_are_refused() {
    let (app, rules, p) = recipe();
    let good = samples(app, &rules, &p, 2);
    // The recorded experiment must replay the baseline's tape.
    let mut fresh_as_recorded = good[0].clone();
    fresh_as_recorded.model = ModelSource::FreshNewVersion;
    let e = upgrade::report(&p, &baseline(), &candidate(), Some(&fresh_as_recorded), &[], 5).unwrap_err();
    assert!(e[0].starts_with("the recorded-output experiment must replay the baseline's tape"), "{e:?}");
    // A recorded replay does not count as a fresh sample.
    let recorded = matching_worker(app, rules.clone()).replay(&p.encode());
    let e = upgrade::report(&p, &baseline(), &candidate(), None, &[recorded], 5).unwrap_err();
    assert!(e[0].starts_with("sample 0 is not a fresh call to stand-in-chat@2: recorded_output"), "{e:?}");
    // Fresh calls to the baseline version are not samples of the candidate.
    let mut old = good[0].clone();
    old.model_pin = Some(model_pin("1", None));
    assert!(upgrade::report(&p, &baseline(), &candidate(), None, &[old], 5).is_err());
    // The same version is not an upgrade; samples beyond the budget are refused.
    assert!(upgrade::report(&p, &baseline(), &model_pin("1", None), None, &[], 5).is_err());
    let e = upgrade::report(&p, &baseline(), &candidate(), None, &good, 1).unwrap_err();
    assert!(e.iter().any(|x| x == "2 samples exceed the budget of 1"), "{e:?}");
    // The recipe must have recorded the baseline.
    let mut other = p.clone();
    other.model = Some(model_pin("0", Some("tape-0")));
    assert!(upgrade::report(&other, &baseline(), &candidate(), None, &[], 5).is_err());
}

#[test]
fn an_unversioned_candidate_is_said_to_be_one() {
    let (app, rules, p) = recipe();
    let mut alias = candidate();
    alias.revision = None;
    let mut s = samples(app, &rules, &p, 1);
    s[0].model_pin = Some(alias.clone());
    let r = upgrade::report(&p, &baseline(), &alias, None, &s, 1).unwrap();
    assert!(r.claims.iter().any(|c| c.contains("a mutable alias is not a version")), "{:?}", r.claims);
}

#[test]
fn r18_two_unversioned_pins_with_one_name_are_not_an_upgrade_and_say_the_version_is_unverifiable() {
    let (_app, _rules, p) = recipe();
    let mut hosted = baseline();
    hosted.revision = None;
    let mut recipe = p.clone();
    recipe.model = Some(hosted.clone());
    let e = upgrade::report(&recipe, &hosted, &hosted, None, &[], 5).unwrap_err();
    assert!(e.iter().any(|x| x.contains("not an upgrade") && x.contains("neither version can be verified")), "{e:?}");
    // A baseline without a revision is reported as unverifiable.
    let r = upgrade::report(&recipe, &hosted, &candidate(), None, &[], 5).unwrap();
    assert!(r.claims.iter().any(|c| c.contains("baseline's version is not verifiable")), "{:?}", r.claims);
}
