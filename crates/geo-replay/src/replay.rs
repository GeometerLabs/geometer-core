//! Portable replay (architecture §11, §18.3; qualification Q29, the
//! missing-inputs part of Q63).
//!
//! A [`PortableReplay`] carries everything a clean second worker needs and
//! everything that must match for a claim: rule meaning, revision,
//! environment and configuration pins, every other dependency digest,
//! the workload and generator seed, the full decision sequence, faults, the
//! model pin (tape), the controlled envelope, the recorded node outcomes and
//! the criterion. Credentials stay slot references (`cred/...`) the worker
//! supplies; a recipe with a credential literal is refused.
//!
//! [`classify`] compares a worker's [`ReplayRun`] with the recipe. Any pin
//! that differs, is missing on either side or cannot be reported makes the
//! replay `incompatible`, even when the rule is violated again: that is not
//! a reproduction. Otherwise the state is the strongest shown: exact within
//! the envelope (every decision, fault, tape entry, node outcome and the
//! violation repeat, with every envelope source controlled), property
//! reproduced (same rule meaning violated with complete evidence), workload
//! repeated (the nodes behave as recorded), or diverged. A replay that did
//! not start from a verified reset, or lacks inputs, claims nothing.

use crate::*;
use geo_contracts::redact::{is_secret_key, looks_like_credential};
use std::collections::{BTreeMap, BTreeSet};

/// What a finding's run recorded, to be turned into a portable recipe.
#[derive(Debug, Clone)]
pub struct Recording {
    pub rule: Id,
    pub rule_digest: Digest,
    pub finding: Option<Id>,
    pub pins: WorkloadPins,
    pub dependencies: BTreeMap<String, Digest>,
    pub witness: Witness,
    pub seed: String,
    /// The run that showed the finding (decisions and node outcomes).
    pub observed: Observed,
    pub faults: Vec<FaultChoice>,
    pub model: Option<ModelPin>,
    pub controlled: Vec<ControlSource>,
}

/// Sources an exact claim needs the recording to have controlled.
pub fn envelope_needs(p: &PortableReplay) -> Vec<ControlSource> {
    let mut need = vec![ControlSource::Reset, ControlSource::Inputs];
    if !p.decisions.is_empty() {
        need.push(ControlSource::Schedule);
    }
    if !p.faults.is_empty() {
        need.push(ControlSource::Faults);
    }
    if p.model.is_some() {
        need.push(ControlSource::Model);
    }
    need
}

fn credential_literals(r: &WorkloadRecipe) -> Vec<String> {
    fn scan(v: &Value, at: &str, out: &mut Vec<String>) {
        match v {
            Value::Str(s) if looks_like_credential(s) => out.push(at.to_string()),
            Value::List(xs) => xs.iter().enumerate().for_each(|(i, x)| scan(x, &format!("{at}[{i}]"), out)),
            Value::Map(m) => m.iter().for_each(|(k, x)| {
                if is_secret_key(k) && !matches!(x, Value::Null | Value::Absent) {
                    out.push(format!("{at}.{k}"));
                } else {
                    scan(x, &format!("{at}.{k}"), out)
                }
            }),
            _ => {}
        }
    }
    let mut out = vec![];
    for n in &r.graph.nodes {
        for (k, b) in &n.inputs {
            if let Binding::Literal { value } = b {
                let at = format!("{}.{k}", n.id);
                let last = k.rsplit('.').next().unwrap_or(k);
                if is_secret_key(last) && !matches!(value, Value::Null | Value::Absent) {
                    out.push(at);
                } else {
                    scan(value, &at, &mut out);
                }
            }
        }
    }
    for (k, v) in &r.parameters {
        if k.starts_with("cred/") || is_secret_key(k) {
            out.push(format!("parameter {k}"));
        } else {
            scan(v, &format!("parameter {k}"), &mut out);
        }
    }
    out
}

/// Build the portable recipe of a recording. Refused (with every reason)
/// when it would carry a credential value, when the recording does not
/// show the rule violated, or when an exact criterion is asked of a
/// recording that did not control what exactness needs.
pub fn portable(r: Recording, criterion: ReplayCriterion) -> Result<PortableReplay, Vec<String>> {
    let mut problems = vec![];
    for at in credential_literals(&r.witness.recipe) {
        problems.push(format!("credential value in {at}: use a cred/ slot the replaying worker supplies"));
    }
    if criterion != ReplayCriterion::Workload && !r.observed.violated(&r.rule_digest) {
        problems.push(format!("the recorded run does not show rule {} violated", r.rule));
    }
    if r.observed.divergence.is_some() || !r.observed.complete {
        problems.push("the recorded run diverged or has incomplete evidence".into());
    }
    let p = PortableReplay {
        rule: r.rule,
        rule_digest: r.rule_digest,
        finding: r.finding,
        pins: r.pins,
        dependencies: r.dependencies,
        workload: r.witness.recipe,
        seed: r.seed,
        decisions: r.observed.schedule,
        faults: r.faults,
        model: r.model,
        controlled: r.controlled,
        outcomes: r.observed.outcomes,
        criterion,
    };
    if criterion == ReplayCriterion::Exact {
        let missing: Vec<&str> =
            envelope_needs(&p).into_iter().filter(|s| !p.controlled.contains(s)).map(|s| s.as_str()).collect();
        if !missing.is_empty() {
            problems.push(format!("an exact criterion needs the recording to control {}", missing.join(", ")));
        }
    }
    if problems.is_empty() { Ok(p) } else { Err(problems) }
}

/// The recipe's identity.
pub fn digest(p: &PortableReplay) -> Digest {
    Digest::of(&p.encode())
}

/// Slots the workload reads that neither the recipe's parameters nor the
/// worker (`supplied`, e.g. credentials) provide.
pub fn missing_inputs(p: &PortableReplay, supplied: &BTreeSet<String>) -> Vec<String> {
    let mut out = BTreeSet::new();
    for n in &p.workload.graph.nodes {
        for (k, b) in &n.inputs {
            if let Binding::Slot { slot } = b
                && !p.workload.parameters.contains_key(slot.as_str())
                && !supplied.contains(slot.as_str())
            {
                out.insert(format!("{} (input {}.{k})", slot, n.id));
            }
        }
    }
    out.into_iter().collect()
}

/// What the replaying worker had and saw.
#[derive(Debug, Clone)]
pub struct ReplayRun {
    pub pins: WorkloadPins,
    pub dependencies: BTreeMap<String, Digest>,
    pub observed: Observed,
    /// Faults the worker applied.
    pub faults: Vec<FaultChoice>,
    /// Who answered model requests.
    pub model: ModelSource,
    /// The model the worker used (tape digest when replaying a recording).
    pub model_pin: Option<ModelPin>,
    /// Model requests the tape had no answer for.
    pub tape_unmatched: u32,
    /// Recorded answers never requested.
    pub tape_unused: u32,
    /// Sources this worker did not control (e.g. time).
    pub uncontrolled: Vec<ControlSource>,
    /// The run started from a verified reset.
    pub reset_verified: bool,
    /// Inputs the worker could not supply ([`missing_inputs`]).
    pub missing: Vec<String>,
}

fn show_opt(d: &Option<Digest>) -> String {
    d.as_ref().map_or("not pinned".into(), |d| d.to_string())
}

fn show_pin(p: &ModelPin) -> String {
    format!(
        "{}@{} (tape {})",
        p.model,
        p.revision.as_deref().unwrap_or("unversioned"),
        p.tape.as_ref().map_or("none".to_string(), |d| d.to_string())
    )
}

/// The recipe's rule meaning was not evaluated by the run: the rule was
/// removed or its meaning changed (a different digest under the same id).
pub fn rule_changed(p: &PortableReplay, o: &Observed) -> Option<String> {
    if o.check(&p.rule_digest).is_some() {
        return None;
    }
    Some(match o.checks.iter().find(|c| c.result.rule == p.rule) {
        Some(c) => format!("rule {} meaning {} -> {}", p.rule, p.rule_digest, c.digest),
        None => format!("rule {} ({}) not evaluated", p.rule, p.rule_digest),
    })
}

/// Every pin known before running that differs between the recipe and the
/// worker. A pin missing on either side is a difference: nothing defaults to
/// a match. The rule meaning is compared after the run ([`rule_changed`]).
pub fn changed_pins(p: &PortableReplay, run: &ReplayRun) -> Vec<String> {
    let mut out = vec![];
    if p.pins.revision != run.pins.revision {
        out.push(format!("revision {} -> {}", p.pins.revision, run.pins.revision));
    }
    if p.pins.environment != run.pins.environment {
        out.push(format!("environment {} -> {}", show_opt(&p.pins.environment), show_opt(&run.pins.environment)));
    }
    let keys: BTreeSet<&String> = p.pins.config.keys().chain(run.pins.config.keys()).collect();
    for k in keys {
        let (a, b) = (p.pins.config.get(k), run.pins.config.get(k));
        if a != b {
            let s = |x: Option<&String>| x.map_or("not set".to_string(), |v| format!("{v:?}"));
            out.push(format!("config {k}: {} -> {}", s(a), s(b)));
        }
    }
    let keys: BTreeSet<&String> = p.dependencies.keys().chain(run.dependencies.keys()).collect();
    for k in keys {
        match (p.dependencies.get(k), run.dependencies.get(k)) {
            (Some(a), Some(b)) if a == b => {}
            (Some(a), Some(b)) => out.push(format!("dependency {k}: {a} -> {b}")),
            (Some(a), None) => out.push(format!("dependency {k}: {a} -> not reported")),
            (None, Some(b)) => out.push(format!("dependency {k}: not pinned -> {b}")),
            (None, None) => {}
        }
    }
    match (&p.model, run.model) {
        (Some(pin), ModelSource::FreshNewVersion) => out.push(format!(
            "model {} -> {}: a different model version is a behaviour experiment (see the upgrade report), not a replay",
            show_pin(pin),
            run.model_pin.as_ref().map_or("not reported".into(), show_pin)
        )),
        // A fresh call to "the same version" is only a claim when the version can be
        // verified: a hosted model has no revision, so the name alone proves nothing.
        (Some(pin), ModelSource::FreshSameVersion) if pin.revision.is_none() || run.model_pin.as_ref().is_some_and(|q| q.revision.is_none()) => {
            out.push(format!(
                "model {} -> {}: model version not verifiable (no revision), so a fresh call cannot be called the same version",
                show_pin(pin),
                run.model_pin.as_ref().map_or("not reported".into(), show_pin)
            ))
        }
        (Some(pin), ModelSource::RecordedOutput | ModelSource::FreshSameVersion) => {
            let same = run.model_pin.as_ref().is_some_and(|q| {
                q.binding == pin.binding
                    && q.model == pin.model
                    && q.revision == pin.revision
                    && (run.model == ModelSource::FreshSameVersion || q.tape == pin.tape)
            });
            if !same {
                out.push(format!(
                    "model {} -> {}",
                    show_pin(pin),
                    run.model_pin.as_ref().map_or("not reported".into(), show_pin)
                ));
            }
        }
        (None, ModelSource::RecordedOutput) => out.push("model: a tape the recipe does not pin".into()),
        _ => {}
    }
    out
}

/// Classify a replay against its recipe.
pub fn classify(p: &PortableReplay, run: &ReplayRun) -> ReplayOutcome {
    let mut reasons = vec![];
    let outcome = |state: ReproductionState, met: bool, changed: Vec<String>, divergence, reasons| ReplayOutcome {
        recipe: digest(p),
        criterion: p.criterion,
        state,
        criterion_met: met,
        model: run.model,
        changed,
        divergence,
        reasons,
    };
    let violated = run.observed.complete && run.observed.violated(&p.rule_digest);
    let incompatible = |changed: Vec<String>, mut reasons: Vec<String>| {
        reasons.push("dependencies changed: nothing is claimed about reproduction".to_string());
        if violated {
            reasons.push(format!("rule {} was violated again under changed dependencies: not a reproduction", p.rule));
        }
        outcome(ReproductionState::Incompatible, false, changed, None, reasons)
    };
    let changed = changed_pins(p, run);
    if !changed.is_empty() {
        return incompatible(changed, reasons);
    }
    if !run.missing.is_empty() {
        reasons.extend(run.missing.iter().map(|m| format!("missing input {m}")));
        return outcome(ReproductionState::NotAttempted, false, vec![], None, reasons);
    }
    if !run.reset_verified {
        reasons.push("the run did not start from a verified reset: no claim".into());
        return outcome(ReproductionState::NotAttempted, false, vec![], None, reasons);
    }
    if let Some(c) = rule_changed(p, &run.observed) {
        return incompatible(vec![c], reasons);
    }

    // First divergence: the run's own, then the decision sequence, faults, tape.
    let o = &run.observed;
    let divergence = o
        .divergence
        .clone()
        .or_else(|| {
            let i = p.decisions.iter().zip(&o.schedule).position(|(a, b)| a != b);
            match i {
                Some(i) => Some(format!("decision {i}: recorded {}, permitted {}", p.decisions[i], o.schedule[i])),
                None if p.decisions.len() != o.schedule.len() => {
                    Some(format!("decisions: recorded {}, permitted {}", p.decisions.len(), o.schedule.len()))
                }
                None => None,
            }
        })
        .or_else(|| (run.faults != p.faults).then(|| "faults applied differ from the recording".to_string()))
        .or_else(|| {
            (run.tape_unmatched > 0 || run.tape_unused > 0).then(|| {
                format!(
                    "model tape: {} request(s) unmatched, {} recorded answer(s) unused",
                    run.tape_unmatched, run.tape_unused
                )
            })
        })
        .or_else(|| match (&p.model, run.model) {
            (None, ModelSource::FreshSameVersion | ModelSource::FreshNewVersion) => {
                Some("the application made a model request the recording did not".into())
            }
            (Some(_), ModelSource::None) => Some("the recorded model requests were not made".into()),
            _ => None,
        });

    // Node outcomes against the recording.
    let g = &p.workload.graph;
    let recorded = behaviours(g, &Observed { outcomes: p.outcomes.clone(), ..Default::default() });
    let now = behaviours(g, o);
    let mut differ = vec![];
    for (node, b0) in &recorded {
        match now.get(node) {
            Some(b1) if b1.same(b0) => {}
            Some(b1) => differ.push(format!("{node}: recorded {}, observed {}", b0.show(), b1.show())),
            None => differ.push(format!("{node}: recorded {}, did not run", b0.show())),
        }
    }
    let outcomes_match = differ.is_empty();

    let model_exact = match (&p.model, run.model) {
        (None, ModelSource::None) => true,
        (Some(_), ModelSource::RecordedOutput) => true,
        (_, m) => {
            reasons.push(format!("model answered by {}: not controlled by the recording", m.as_str()));
            false
        }
    };
    let missing_env: Vec<&str> =
        envelope_needs(p).into_iter().filter(|s| !p.controlled.contains(s)).map(|s| s.as_str()).collect();
    if !missing_env.is_empty() {
        reasons.push(format!("the recording did not control {}", missing_env.join(", ")));
    }
    let lost: Vec<&str> = p.controlled.iter().filter(|s| run.uncontrolled.contains(s)).map(|s| s.as_str()).collect();
    if !lost.is_empty() {
        reasons.push(format!("this worker did not control {}", lost.join(", ")));
    }
    if !o.complete {
        reasons.push("evidence incomplete: the rule's result is unknown".into());
    }
    reasons.extend(differ.iter().cloned());
    let exact =
        violated && divergence.is_none() && model_exact && missing_env.is_empty() && lost.is_empty() && outcomes_match;
    let workload_met = outcomes_match && o.divergence.is_none() && o.complete;
    let state = if exact {
        ReproductionState::ExactWithinEnvelope
    } else if violated {
        ReproductionState::PropertyReproduced
    } else if divergence.is_none() && outcomes_match {
        if o.complete {
            let v = o.check(&p.rule_digest).map_or("not evaluated", |c| c.verdict.as_str());
            reasons.push(format!("rule {} {v} on this run", p.rule));
        }
        ReproductionState::WorkloadRepeated
    } else {
        ReproductionState::Diverged
    };
    let met = match p.criterion {
        ReplayCriterion::Exact => state == ReproductionState::ExactWithinEnvelope,
        ReplayCriterion::Property => violated,
        ReplayCriterion::Workload => workload_met,
    };
    outcome(state, met, vec![], divergence, reasons)
}

/// The state of a replay whose recipe pins only the revision (the R4
/// `ReplayRecipe`: revision, task, faults, tape). A different revision is
/// incompatible whatever the rule did; otherwise a violation is property
/// reproduction (never exact: nothing else is pinned), a divergence is
/// diverged, and anything else only repeated the workload.
pub fn revision_only(same_revision: bool, verdict: CheckVerdict, divergences: usize) -> ReproductionState {
    if !same_revision {
        ReproductionState::Incompatible
    } else if verdict == CheckVerdict::Violated {
        ReproductionState::PropertyReproduced
    } else if divergences > 0 {
        ReproductionState::Diverged
    } else {
        ReproductionState::WorkloadRepeated
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_revision_only_recipe_on_another_revision_is_incompatible() {
        use CheckVerdict::*;
        use ReproductionState as S;
        assert_eq!(revision_only(false, Violated, 0), S::Incompatible);
        assert_eq!(revision_only(false, SatisfiedOnObservedExecution, 2), S::Incompatible);
        assert_eq!(revision_only(true, Violated, 1), S::PropertyReproduced);
        assert_eq!(revision_only(true, Unknown, 1), S::Diverged);
        assert_eq!(revision_only(true, Unexercised, 0), S::WorkloadRepeated);
    }

    #[test]
    fn credential_literals_are_found_in_inputs_and_parameters() {
        let mut n = geo_workloads::new_node("n", "a", Boundary::Http, "api:POST /x");
        n.inputs.insert("header.authorization".into(), Binding::Literal { value: Value::str("Bearer abc.def") });
        n.inputs.insert(
            "body".into(),
            Binding::Literal { value: Value::Map([("api_key".to_string(), Value::str("k"))].into()) },
        );
        n.inputs.insert("body.note".into(), Binding::Literal { value: Value::str("sk_live_123") });
        n.inputs.insert("body.fine".into(), Binding::Literal { value: Value::str("hello") });
        let g = ActionGraph {
            id: Id::new("g").unwrap(),
            actors: vec![geo_workloads::actor("a", None)],
            slots: vec![],
            nodes: vec![n],
        };
        let r =
            geo_workloads::recipe("r", g, vec![], vec![], [("cred/alice".to_string(), Value::str("x"))].into(), vec![]);
        let found = credential_literals(&r);
        assert_eq!(found, ["n.body.api_key", "n.body.note", "n.header.authorization", "parameter cred/alice"]);
    }
}
