//! Portable replay on a clean second worker (Q29): exact within the
//! envelope when everything pinned matches; explicit incompatibility for
//! every changed, missing or unreported pin (never a reproduction, even when
//! the rule is violated again); property or workload labels under partial
//! control; explicit divergence; missing inputs block the replay (Q63).

mod support;

use geo_contracts::*;
use geo_replay::replay::{self, Recording, ReplayRun, classify, portable};
use geo_replay::shrink::{self, Config};
use geo_replay::*;
use support::*;

fn cases() -> u64 {
    std::env::var("GEO_REPLAY_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(20)
}

/// A generated finding, shrunk, recorded and made portable.
fn finding(seed: u64, criterion: ReplayCriterion) -> Option<(App, Vec<RefRule>, PortableReplay)> {
    let c = support::generate::case(seed)?;
    let mut r = RefRunner::new(c.app, c.rules.clone());
    let s = shrink::shrink(&c.target, c.witness, &mut r, &Config::default()).ok()?;
    let rec = recording(&c.rules[0], s.witness, s.observed, "trial-1");
    Some((c.app, c.rules, portable(rec, criterion).unwrap()))
}

fn deterministic(criterion: ReplayCriterion) -> (App, Vec<RefRule>, PortableReplay) {
    let (app, rules, w) = double_refund();
    let o = RefRunner::new(app, rules.clone()).run(&w).unwrap();
    assert!(o.violated(&rules[0].rule.digest));
    let rec = recording(&rules[0], Witness { recipe: w.recipe, forced: o.schedule.clone() }, o, "trial-1");
    (app, rules, portable(rec, criterion).unwrap())
}

#[test]
fn q29_a_portable_recipe_replays_exactly_on_a_second_clean_worker() {
    let mut n = 0;
    for seed in 0..cases() {
        let Some((app, rules, p)) = finding(seed, ReplayCriterion::Exact) else { continue };
        n += 1;
        let bytes = p.encode();
        let worker = matching_worker(app, rules);
        let run = worker.replay(&bytes);
        let out = classify(&PortableReplay::decode(&bytes).unwrap(), &run);
        assert_eq!(out.state, ReproductionState::ExactWithinEnvelope, "seed {seed}: {out:?}");
        assert!(out.criterion_met && out.changed.is_empty() && out.divergence.is_none(), "seed {seed}: {out:?}");
        assert_eq!(out.recipe, replay::digest(&p));
        assert_eq!(out.model, ModelSource::RecordedOutput);
        // The outcome is itself portable.
        assert_eq!(ReplayOutcome::decode(&out.encode()).unwrap(), out);
    }
    assert!(n * 4 >= cases() * 3, "{n} findings");
}

type Mutation = Box<dyn Fn(&mut Worker)>;

/// Worker mutations, each a changed, missing or unreported pin.
fn mutations() -> Vec<(&'static str, Mutation)> {
    let refund = || refund_once();
    vec![
        (
            "revision",
            Box::new(|w: &mut Worker| {
                // The same application behaviour at another revision: the rule
                // is violated again, still not a reproduction.
                let app = w.apps[&digest("rev-1")];
                w.pins.revision = digest("rev-2");
                w.apps.insert(digest("rev-2"), app);
            }),
        ),
        ("environment", Box::new(|w: &mut Worker| w.pins.environment = Some(digest("env-2")))),
        ("environment", Box::new(|w: &mut Worker| w.pins.environment = None)),
        (
            "config API_PORT",
            Box::new(|w: &mut Worker| {
                w.pins.config.insert("API_PORT".into(), "9090".into());
            }),
        ),
        (
            "config DEBUG",
            Box::new(|w: &mut Worker| {
                w.pins.config.insert("DEBUG".into(), "1".into());
            }),
        ),
        (
            "dependency image:store-db",
            Box::new(|w: &mut Worker| {
                w.dependencies.insert("image:store-db".into(), digest("postgres-17"));
            }),
        ),
        (
            "dependency tool:payments",
            Box::new(|w: &mut Worker| {
                w.dependencies.remove("tool:payments");
            }),
        ),
        (
            "dependency adapter:extra",
            Box::new(|w: &mut Worker| {
                w.dependencies.insert("adapter:extra".into(), digest("x"));
            }),
        ),
        (
            "rule refund-once meaning",
            Box::new(move |w: &mut Worker| {
                let mut r = refund();
                r.rule = rule_version(
                    "refund-once",
                    RuleBody::AtMostOnceEffect { tool: id("payments"), operation: "refund".into() },
                    vec![EvidenceNeed::EffectReceipts],
                );
                w.rules[0] = r;
            }),
        ),
        (
            "not evaluated",
            Box::new(|w: &mut Worker| {
                w.rules.remove(0);
            }),
        ),
        (
            "behaviour experiment",
            Box::new(|w: &mut Worker| {
                w.model = ModelSource::FreshNewVersion;
                w.model_pin = Some(model_pin("2", None));
            }),
        ),
        ("model", Box::new(|w: &mut Worker| w.model_pin = Some(model_pin("1", Some("tape-other"))))),
        ("model", Box::new(|w: &mut Worker| w.model_pin = None)),
        (
            "model",
            Box::new(|w: &mut Worker| {
                w.model = ModelSource::FreshSameVersion;
                w.model_pin = Some(model_pin("1-alias", None));
            }),
        ),
    ]
}

#[test]
fn q29_changed_dependencies_are_incompatible_and_never_a_reproduction() {
    let (app, rules, p) = deterministic(ReplayCriterion::Property);
    let bytes = p.encode();
    for (what, m) in mutations() {
        let mut w = matching_worker(app, rules.clone());
        m(&mut w);
        let run = w.replay(&bytes);
        let out = classify(&p, &run);
        assert_eq!(out.state, ReproductionState::Incompatible, "{what}: {out:?}");
        assert!(!out.criterion_met, "{what}");
        assert!(out.changed.iter().any(|c| c.contains(what)), "{what}: {:?}", out.changed);
        if run.observed.violated(&p.rule_digest) {
            assert!(out.reasons.iter().any(|r| r.contains("not a reproduction")), "{what}: {:?}", out.reasons);
        }
    }
    // The revision change still violates the rule: the negative control that
    // a violation alone is not reproduction.
    let mut w = matching_worker(app, rules.clone());
    (mutations()[0].1)(&mut w);
    assert!(w.replay(&bytes).observed.violated(&p.rule_digest));

    // Any combination of changes stays incompatible.
    let ms = mutations();
    for mask in 1u32..(1 << 6) {
        let mut w = matching_worker(app, rules.clone());
        for (i, (_, m)) in ms.iter().enumerate().take(6) {
            if mask & (1 << i) != 0 {
                m(&mut w);
            }
        }
        let out = classify(&p, &w.replay(&bytes));
        assert_eq!(out.state, ReproductionState::Incompatible, "mask {mask:b}");
        assert!(!out.criterion_met);
    }
}

#[test]
fn partial_control_is_labelled_property_or_workload_never_exact() {
    let (app, rules, p) = deterministic(ReplayCriterion::Exact);
    let bytes = p.encode();
    // No schedule control: the deterministic double refund still happens.
    let mut w = matching_worker(app, rules.clone());
    w.schedule = false;
    let out = classify(&p, &w.replay(&bytes));
    assert_eq!(out.state, ReproductionState::PropertyReproduced, "{out:?}");
    assert!(!out.criterion_met);
    assert!(out.reasons.iter().any(|r| r.contains("did not control schedule")), "{:?}", out.reasons);
    // Fresh calls to the same model version: uncontrolled answers.
    let mut w = matching_worker(app, rules.clone());
    w.model = ModelSource::FreshSameVersion;
    w.model_pin = Some(model_pin("1", None));
    let out = classify(&p, &w.replay(&bytes));
    assert_eq!(out.state, ReproductionState::PropertyReproduced, "{out:?}");
    assert_eq!(out.model, ModelSource::FreshSameVersion);
    // Time outside the recording's envelope does not matter; inside it does.
    let mut w = matching_worker(app, rules.clone());
    w.uncontrolled = vec![ControlSource::Time];
    assert_eq!(classify(&p, &w.replay(&bytes)).state, ReproductionState::ExactWithinEnvelope);
    let mut timed = p.clone();
    timed.controlled.push(ControlSource::Time);
    let out = classify(&timed, &w.replay(&timed.encode()));
    assert_eq!(out.state, ReproductionState::PropertyReproduced);
    assert!(out.reasons.iter().any(|r| r.contains("did not control time")));

    // A racy finding without schedule control neither reproduces nor
    // repeats its recorded outcomes: diverged, said explicitly.
    let (app, rules, p) = (0..40).find_map(|s| finding(s, ReplayCriterion::Exact)).unwrap();
    let mut w = matching_worker(app, rules);
    w.schedule = false;
    let out = classify(&p, &w.replay(&p.encode()));
    assert!(matches!(out.state, ReproductionState::Diverged | ReproductionState::WorkloadRepeated), "{out:?}");
    assert!(out.divergence.as_deref().is_some_and(|d| d.starts_with("decision")), "{out:?}");
}

#[test]
fn the_envelope_bounds_an_exact_claim() {
    let (app, rules, w) = double_refund();
    let o = RefRunner::new(app, rules.clone()).run(&w).unwrap();
    let mut rec = recording(&rules[0], Witness { recipe: w.recipe, forced: o.schedule.clone() }, o, "trial-1");
    rec.controlled = vec![ControlSource::Reset, ControlSource::Inputs];
    let err = portable(rec.clone(), ReplayCriterion::Exact).unwrap_err();
    assert!(err.iter().any(|e| e.contains("schedule, model")), "{err:?}");
    let p = portable(rec, ReplayCriterion::Property).unwrap();
    let out = classify(&p, &matching_worker(app, rules).replay(&p.encode()));
    assert_eq!(out.state, ReproductionState::PropertyReproduced);
    assert!(out.criterion_met);
    assert!(out.reasons.iter().any(|r| r.contains("did not control schedule, model")), "{:?}", out.reasons);
}

#[test]
fn divergences_are_explicit() {
    let (app, rules, p) = deterministic(ReplayCriterion::Exact);
    // An unmatched model request.
    let mut w = matching_worker(app, rules.clone());
    w.tape_unmatched = 1;
    let out = classify(&p, &w.replay(&p.encode()));
    assert_eq!(out.state, ReproductionState::PropertyReproduced);
    assert!(!out.criterion_met);
    assert_eq!(out.divergence.as_deref(), Some("model tape: 1 request(s) unmatched, 0 recorded answer(s) unused"));
    // A recorded decision that is never offered.
    let mut bad = p.clone();
    bad.decisions[3] = id("refund-z/0");
    let out = classify(&bad, &matching_worker(app, rules.clone()).replay(&bad.encode()));
    assert!(out.divergence.as_deref().is_some_and(|d| d.contains("refund-z/0")), "{out:?}");
    assert_ne!(out.state, ReproductionState::ExactWithinEnvelope);
    // Faults that were not applied.
    let mut faulted = p.clone();
    faulted.faults =
        vec![FaultChoice { service: id("payments"), decision: id("fault-drop-response"), choice: id("refund") }];
    let mut run = matching_worker(app, rules.clone()).replay(&faulted.encode());
    run.faults.clear();
    let out = classify(&faulted, &run);
    assert_eq!(out.divergence.as_deref(), Some("faults applied differ from the recording"));
    assert_ne!(out.state, ReproductionState::ExactWithinEnvelope);
    // The workload criterion: node outcomes as recorded.
    let mut wl = p.clone();
    wl.criterion = ReplayCriterion::Workload;
    let fixed = App { refund: Refund::CheckThenAct, ..app };
    let mut w = matching_worker(fixed, rules);
    w.apps.insert(digest("rev-1"), fixed);
    let out = classify(&wl, &w.replay(&wl.encode()));
    assert!(!out.criterion_met, "{out:?}");
    assert!(out.reasons.iter().any(|r| r.contains("refund-b: recorded write (200), observed read (200)")), "{out:?}");
}

#[test]
fn q63_missing_inputs_block_the_replay_and_credentials_never_travel() {
    let (app, rules, w) = double_refund();
    let mut w2 = w.clone();
    w2.recipe.graph.slots.push(geo_workloads::slot("cred/alice", "credential"));
    w2.recipe.graph.nodes[0].inputs.insert("header.authorization".into(), Binding::Slot { slot: id("cred/alice") });
    // The recording worker resolved the credential itself; the recipe keeps the slot only.
    let mut resolved = w2.clone();
    resolved.recipe.parameters.insert("cred/alice".into(), Value::str("Bearer eyJ.a.b"));
    let o = RefRunner::new(app, rules.clone()).run(&resolved).unwrap();
    let rec = recording(&rules[0], Witness { recipe: w2.recipe.clone(), forced: o.schedule.clone() }, o, "trial-1");
    let p = portable(rec.clone(), ReplayCriterion::Exact).unwrap();
    assert!(!String::from_utf8(p.encode()).unwrap().contains("eyJ"));
    let mut worker = matching_worker(app, rules.clone());
    let out = classify(&p, &worker.replay(&p.encode()));
    assert_eq!(out.state, ReproductionState::NotAttempted);
    assert_eq!(out.reasons, ["missing input cred/alice (input login-alice.header.authorization)"]);
    worker.supplied.insert("cred/alice".into(), Value::str("Bearer eyJ.c.d"));
    assert_eq!(classify(&p, &worker.replay(&p.encode())).state, ReproductionState::ExactWithinEnvelope);

    // A credential value never goes into a recipe.
    let mut leaked = rec.clone();
    leaked.witness.recipe.graph.nodes[0]
        .inputs
        .insert("header.authorization".into(), Binding::Literal { value: Value::str("Bearer eyJ.a.b") });
    let err = portable(leaked, ReplayCriterion::Exact).unwrap_err();
    assert!(err[0].starts_with("credential value in login-alice.header.authorization"), "{err:?}");
    let mut leaked = rec;
    leaked.witness.recipe.parameters.insert("cred/alice".into(), Value::str("hunter2"));
    assert!(portable(leaked, ReplayCriterion::Exact).is_err());
}

#[test]
fn no_verified_reset_or_incomplete_evidence_claims_no_reproduction() {
    let (app, rules, p) = deterministic(ReplayCriterion::Property);
    let mut w = matching_worker(app, rules.clone());
    w.reset_verified = false;
    let out = classify(&p, &w.replay(&p.encode()));
    assert_eq!(out.state, ReproductionState::NotAttempted);
    assert!(!out.criterion_met);

    let mut w = matching_worker(app, rules);
    w.incomplete = true;
    let run: ReplayRun = w.replay(&p.encode());
    assert!(run.observed.violated(&p.rule_digest), "the rule check alone still says violated");
    let out = classify(&p, &run);
    assert!(
        !matches!(out.state, ReproductionState::ExactWithinEnvelope | ReproductionState::PropertyReproduced),
        "{out:?}"
    );
    assert!(!out.criterion_met);
    assert!(out.reasons.iter().any(|r| r.contains("evidence incomplete")));
    let mut wl = p.clone();
    wl.criterion = ReplayCriterion::Workload;
    assert!(!classify(&wl, &run).criterion_met, "incomplete evidence cannot establish the workload repeated");
}

#[test]
fn a_recording_that_does_not_show_the_rule_is_not_made_portable() {
    let (app, rules, w) = double_refund();
    let mut o = RefRunner::new(app, rules.clone()).run(&w).unwrap();
    let mut rec: Recording = recording(&rules[1], w.clone(), o.clone(), "trial-1");
    assert!(portable(rec.clone(), ReplayCriterion::Property).unwrap_err()[0].contains("does not show rule"));
    rec.rule = rules[0].rule.id.clone();
    rec.rule_digest = rules[0].rule.digest.clone();
    o.complete = false;
    rec.observed = o;
    assert!(portable(rec, ReplayCriterion::Property).unwrap_err().iter().any(|e| e.contains("incomplete")));
}

#[test]
fn r18_a_fresh_call_to_an_unversioned_hosted_model_is_not_the_same_version() {
    let (app, rules, mut p) = deterministic(ReplayCriterion::Property);
    // A hosted model: named, but its version cannot be verified.
    let mut hosted = p.model.clone().unwrap();
    hosted.revision = None;
    p.model = Some(hosted.clone());
    let bytes = p.encode();
    let mut w = matching_worker(app, rules.clone());
    w.model = ModelSource::FreshSameVersion;
    w.model_pin = Some(hosted.clone());
    let out = classify(&p, &w.replay(&bytes));
    assert_eq!(out.state, ReproductionState::Incompatible, "{out:?}");
    assert!(out.changed.iter().any(|c| c.contains("model version not verifiable (no revision)")), "{:?}", out.changed);
    // The recorded tape of the same hosted model still replays: the tape is the identity.
    let mut w = matching_worker(app, rules);
    w.model_pin = Some(hosted);
    let out = classify(&p, &w.replay(&bytes));
    assert!(out.changed.is_empty(), "{:?}", out.changed);
}
