//! Model upgrades (architecture §18.3; plan R9; qualification Q56,
//! capability A40).
//!
//! Two experiments, reported separately and never merged into one verdict:
//!
//! - recorded-output regression: the baseline model's recorded tape replayed
//!   against the application (`recorded_output`). It checks the application,
//!   not the new model: a pass here says nothing about the upgrade.
//! - behaviour change: fresh calls to the candidate model version
//!   (`fresh_new_version`) within a sampling budget. Sampling is not
//!   enumeration of the model's outputs.
//!
//! This module classifies runs someone else made; it calls no model. Runs
//! with the wrong label or model are refused rather than counted.

use crate::replay::{ReplayRun, classify};
use crate::*;

fn pin(p: &ModelPin) -> String {
    format!("{}@{}", p.model, p.revision.as_deref().unwrap_or("unversioned"))
}

fn same_version(a: &ModelPin, b: &ModelPin) -> bool {
    a.binding == b.binding && a.model == b.model && a.revision == b.revision
}

/// Build the report. `recorded` must replay the baseline's tape; every
/// fresh sample must be a live call to the candidate; samples may not
/// exceed the budget. Claims never say an upgrade passed.
pub fn report(
    recipe: &PortableReplay,
    baseline: &ModelPin,
    candidate: &ModelPin,
    recorded: Option<&ReplayRun>,
    fresh: &[ReplayRun],
    budget: u32,
) -> Result<ModelUpgradeReport, Vec<String>> {
    let mut problems = vec![];
    if same_version(baseline, candidate) {
        problems.push(if baseline.revision.is_none() {
            format!(
                "not an upgrade: the candidate has the baseline's name {} (neither version can be verified, so this is only the same model name)",
                pin(baseline)
            )
        } else {
            format!("not an upgrade: the candidate is the baseline version {}", pin(baseline))
        });
    }
    if recipe.model.as_ref().is_none_or(|m| !same_version(m, baseline) || m.tape != baseline.tape) {
        problems.push("the recipe's recorded model is not the baseline".into());
    }
    if let Some(r) = recorded {
        let ok = r.model == ModelSource::RecordedOutput
            && r.model_pin.as_ref().is_some_and(|m| same_version(m, baseline) && m.tape == baseline.tape);
        if !ok {
            problems.push(format!(
                "the recorded-output experiment must replay the baseline's tape ({}); it ran {} with {}",
                pin(baseline),
                r.model.as_str(),
                r.model_pin.as_ref().map_or("no model".into(), pin)
            ));
        }
    }
    for (i, s) in fresh.iter().enumerate() {
        let ok =
            s.model == ModelSource::FreshNewVersion && s.model_pin.as_ref().is_some_and(|m| same_version(m, candidate));
        if !ok {
            problems.push(format!(
                "sample {i} is not a fresh call to {}: {} with {}",
                pin(candidate),
                s.model.as_str(),
                s.model_pin.as_ref().map_or("no model".into(), pin)
            ));
        }
    }
    if fresh.len() as u64 > budget as u64 {
        problems.push(format!("{} samples exceed the budget of {budget}", fresh.len()));
    }
    if !problems.is_empty() {
        return Err(problems);
    }

    let rule = &recipe.rule;
    let recorded_outcome = recorded.map(|r| classify(recipe, r));
    let (mut violated, mut satisfied, mut unexercised) = (0u32, 0u32, 0u32);
    for s in fresh {
        let o = &s.observed;
        let usable = o.complete && s.reset_verified && s.missing.is_empty();
        match o.check(&recipe.rule_digest).map(|c| c.verdict) {
            Some(CheckVerdict::Violated) if usable => violated += 1,
            Some(CheckVerdict::SatisfiedOnObservedExecution) if usable => satisfied += 1,
            _ => unexercised += 1,
        }
    }
    let samples = fresh.len() as u32;
    let result = if samples == 0 {
        UpgradeResult::NotEvaluated
    } else if violated > 0 {
        UpgradeResult::ViolationsFound
    } else if satisfied == samples {
        UpgradeResult::NoneFoundInSamples
    } else {
        UpgradeResult::Inconclusive
    };
    let mut claims = vec![match &recorded_outcome {
        Some(o) => format!(
            "recorded-output regression with {}: {} ({} criterion {}); the baseline's recorded answers say nothing about {}",
            pin(baseline),
            o.state.as_str(),
            o.criterion.as_str(),
            if o.criterion_met { "met" } else { "not met" },
            pin(candidate)
        ),
        None => "recorded-output regression not run".into(),
    }];
    claims.push(match result {
        UpgradeResult::NotEvaluated => format!(
            "upgrade to {} not evaluated: no fresh call was made; replaying recorded outputs cannot evaluate a model upgrade",
            pin(candidate)
        ),
        UpgradeResult::ViolationsFound => format!(
            "behaviour change: {violated} of {samples} fresh sample(s) of {} violated {rule} (budget {budget})",
            pin(candidate)
        ),
        UpgradeResult::NoneFoundInSamples => format!(
            "no violation of {rule} in {samples} fresh sample(s) of {} (budget {budget}); sampling is not enumeration of model output",
            pin(candidate)
        ),
        UpgradeResult::Inconclusive => format!(
            "{unexercised} of {samples} fresh sample(s) of {} did not exercise {rule} or had incomplete evidence: no conclusion",
            pin(candidate)
        ),
    });
    if candidate.revision.is_none() {
        claims.push(format!(
            "{} exposes no revision: a mutable alias is not a version, results are not attributable to one",
            candidate.model
        ));
    }
    if baseline.revision.is_none() {
        claims.push(format!(
            "{} exposes no revision: the baseline's version is not verifiable, so recorded answers cannot be tied to one version",
            baseline.model
        ));
    }
    Ok(ModelUpgradeReport {
        baseline: baseline.clone(),
        candidate: candidate.clone(),
        recorded: recorded_outcome,
        samples,
        budget,
        violated,
        satisfied,
        unexercised,
        result,
        claims,
    })
}

// ------------------------------------------------------------- live branches

/// What a scenario did under one model: the tool calls the model chose and
/// the effects the tools' providers recorded, each as text (`tool.operation`
/// plus canonical arguments). Model prose and per-trial identifiers are not
/// part of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Branch {
    pub calls: Vec<String>,
    pub effects: Vec<String>,
}

/// How one fresh sample's branch compares with the baseline's (Q56). There is
/// no "passed": `Same` and `ChangedRulesSatisfied` say what was observed in
/// one sample, and `Unknown` says nothing was established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchClass {
    /// The same tool calls with the same arguments, and the same effects.
    Same,
    /// A different branch, executed, with every decided rule satisfied.
    ChangedRulesSatisfied,
    /// A rule was violated by the executed fresh branch (a finding).
    ChangedRuleViolated,
    /// Not exercised, not evaluated, over budget or the evidence is incomplete.
    Unknown,
}

impl BranchClass {
    pub fn as_str(self) -> &'static str {
        match self {
            BranchClass::Same => "same",
            BranchClass::ChangedRulesSatisfied => "changed_rules_satisfied",
            BranchClass::ChangedRuleViolated => "changed_rule_violated",
            BranchClass::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BranchVerdict {
    pub class: BranchClass,
    /// Approved rules the fresh run violated.
    pub violated: Vec<String>,
    /// Approved rules the baseline run had already violated (an application
    /// finding under the old model, not a model change).
    pub baseline_violated: Vec<String>,
    /// Approved rules with no verdict (evidence missing) in the fresh run.
    pub undecided: Vec<String>,
    /// What differs, call by call.
    pub differences: Vec<String>,
    /// Why the class is `Unknown`.
    pub reason: Option<String>,
}

fn approved_violations(o: &Observed) -> Vec<String> {
    o.checks
        .iter()
        .filter(|c| c.result.intent != IntentLevel::CandidateRule && c.result.verdict == CheckVerdict::Violated)
        .map(|c| c.result.rule.to_string())
        .collect()
}

fn diff(kind: &str, a: &[String], b: &[String]) -> Vec<String> {
    (0..a.len().max(b.len()))
        .filter(|&i| a.get(i) != b.get(i))
        .map(|i| {
            format!(
                "{kind} {}: baseline {}; fresh {}",
                i + 1,
                a.get(i).map_or("none".into(), |x| format!("`{x}`")),
                b.get(i).map_or("none".into(), |x| format!("`{x}`"))
            )
        })
        .collect()
}

/// Classify a fresh sample's executed branch against the baseline's.
/// `usable` is `Err(why)` when the sample cannot count (an unusable answer,
/// the budget ran out, the request prefix changed, the reset was not
/// verified); an incomplete or diverged observation is never counted either.
pub fn classify_branch(
    baseline: (&Observed, &Branch),
    fresh: Option<(&Observed, &Branch)>,
    usable: Result<(), String>,
) -> BranchVerdict {
    let unknown = |reason: String, baseline_violated| BranchVerdict {
        class: BranchClass::Unknown,
        violated: vec![],
        baseline_violated,
        undecided: vec![],
        differences: vec![],
        reason: Some(reason),
    };
    let baseline_violated = approved_violations(baseline.0);
    if let Err(why) = usable {
        return unknown(why, baseline_violated);
    }
    let Some((o, b)) = fresh else { return unknown("no run".into(), baseline_violated) };
    if !o.complete {
        return unknown("the fresh run's evidence is incomplete".into(), baseline_violated);
    }
    let mut differences = diff("call", &baseline.1.calls, &b.calls);
    differences.extend(diff("effect", &baseline.1.effects, &b.effects));
    let violated = approved_violations(o);
    let undecided: Vec<String> = o
        .checks
        .iter()
        .filter(|c| c.result.intent != IntentLevel::CandidateRule && c.result.verdict == CheckVerdict::Unknown)
        .map(|c| c.result.rule.to_string())
        .collect();
    let changed = !differences.is_empty();
    let class = if !violated.is_empty() && changed {
        BranchClass::ChangedRuleViolated
    } else if !changed {
        BranchClass::Same
    } else if !undecided.is_empty() {
        BranchClass::Unknown
    } else {
        BranchClass::ChangedRulesSatisfied
    };
    let reason = (class == BranchClass::Unknown)
        .then(|| format!("the branch changed but {} could not be decided", undecided.join(", ")));
    BranchVerdict { class, violated, baseline_violated, undecided, differences, reason }
}

// ------------------------------------------------------------- the baseline's own spread

/// Whether the current model agrees with itself on one scenario (R18). A hosted or sampled
/// model can answer the same request differently; a difference between it and a candidate is
/// then not the switch's doing. `Varies` and `NotRun` make no claim about a candidate.
#[derive(Debug, Clone, PartialEq)]
pub enum BaselineState {
    /// Two or more baseline samples, all the same chosen calls and effects. This says only
    /// that these samples agreed; sampling is not enumeration.
    Agrees { samples: usize },
    /// Only one baseline sample exists: the model's own spread was not measured.
    Unmeasured,
    /// Two baseline samples differed (what differs, call by call).
    Varies { differences: Vec<String> },
    /// A baseline sample could not run (budget, an unusable or refused answer, a changed
    /// request, an unverified reset): agreement cannot be established.
    NotRun { reason: String },
}

impl BaselineState {
    pub fn as_str(&self) -> &'static str {
        match self {
            BaselineState::Agrees { .. } => "agrees",
            BaselineState::Unmeasured => "unmeasured",
            BaselineState::Varies { .. } => "varies",
            BaselineState::NotRun { .. } => "not_run",
        }
    }

    /// A candidate's difference may be attributed to the switch only when the baseline agreed
    /// with itself; with one sample it is stated as not measured, and a varying or missing
    /// baseline allows no claim at all.
    pub fn allows_comparison(&self) -> bool {
        matches!(self, BaselineState::Agrees { .. } | BaselineState::Unmeasured)
    }
}

/// Compare the baseline's samples with the first one. Each element is the executed branch of a
/// sample, or why it could not run.
pub fn baseline_agreement(samples: &[Result<(&Observed, &Branch), String>]) -> BaselineState {
    let Some(first) = samples.first() else { return BaselineState::NotRun { reason: "no baseline sample".into() } };
    let reference = match first {
        Ok(r) => *r,
        Err(why) => return BaselineState::NotRun { reason: why.clone() },
    };
    let mut differences = vec![];
    for (k, s) in samples.iter().enumerate().skip(1) {
        match s {
            Err(why) => {
                return BaselineState::NotRun { reason: format!("baseline sample {}: {why}", k + 1) };
            }
            Ok(r) => {
                let v = classify_branch(reference, Some(*r), Ok(()));
                match v.class {
                    BranchClass::Same => {}
                    BranchClass::Unknown => {
                        return BaselineState::NotRun {
                            reason: format!(
                                "baseline sample {}: {}",
                                k + 1,
                                v.reason.unwrap_or_else(|| "not decided".into())
                            ),
                        };
                    }
                    _ => differences
                        .extend(v.differences.iter().map(|d| format!("sample 1 against sample {}: {d}", k + 1))),
                }
            }
        }
    }
    if !differences.is_empty() {
        BaselineState::Varies { differences }
    } else if samples.len() == 1 {
        BaselineState::Unmeasured
    } else {
        BaselineState::Agrees { samples: samples.len() }
    }
}

#[cfg(test)]
mod branch_tests {
    use super::*;

    fn obs(rules: &[(&str, CheckVerdict)], complete: bool) -> Observed {
        Observed {
            checks: rules
                .iter()
                .map(|(r, v)| Checked {
                    digest: Digest::of(r.as_bytes()),
                    result: CheckResult {
                        rule: Id::new(*r).unwrap(),
                        verdict: *v,
                        intent: IntentLevel::ApprovedRule,
                        witnesses: vec![],
                        detail: String::new(),
                    },
                })
                .collect(),
            complete,
            ..Default::default()
        }
    }

    fn br(c: &[&str]) -> Branch {
        Branch { calls: c.iter().map(|s| s.to_string()).collect(), effects: c.iter().map(|s| s.to_string()).collect() }
    }

    #[test]
    fn a_branch_is_same_changed_and_satisfied_changed_and_violated_or_unknown() {
        use CheckVerdict::*;
        let base = obs(&[("a", SatisfiedOnObservedExecution), ("b", Unexercised)], true);
        let b0 = br(&["refund 10"]);
        let same = classify_branch((&base, &b0), Some((&base, &b0)), Ok(()));
        assert_eq!(same.class, BranchClass::Same);
        assert!(same.differences.is_empty());
        let ok = obs(&[("a", SatisfiedOnObservedExecution), ("b", Unexercised)], true);
        let b1 = br(&["refund 10", "email x"]);
        let v = classify_branch((&base, &b0), Some((&ok, &b1)), Ok(()));
        assert_eq!(v.class, BranchClass::ChangedRulesSatisfied);
        assert_eq!(v.differences.len(), 2, "{:?}", v.differences);
        let bad = obs(&[("a", Violated), ("b", Unexercised)], true);
        let b2 = br(&["refund 80"]);
        let v = classify_branch((&base, &b0), Some((&bad, &b2)), Ok(()));
        assert_eq!((v.class, v.violated), (BranchClass::ChangedRuleViolated, vec!["a".to_string()]));
        // Not usable, incomplete or undecided: never counted as satisfied.
        let v = classify_branch((&base, &b0), None, Err("over budget".into()));
        assert_eq!((v.class, v.reason.as_deref()), (BranchClass::Unknown, Some("over budget")));
        let incomplete = obs(&[("a", SatisfiedOnObservedExecution)], false);
        assert_eq!(classify_branch((&base, &b0), Some((&incomplete, &b2)), Ok(())).class, BranchClass::Unknown);
        let undecided = obs(&[("a", Unknown)], true);
        assert_eq!(classify_branch((&base, &b0), Some((&undecided, &b2)), Ok(())).class, BranchClass::Unknown);
        // The unchanged branch under a violated rule is the application's finding, not a model change.
        let v = classify_branch((&bad, &b0), Some((&bad, &b0)), Ok(()));
        assert_eq!((v.class, v.baseline_violated), (BranchClass::Same, vec!["a".to_string()]));
    }

    #[test]
    fn the_baseline_must_agree_with_itself_before_a_candidate_is_compared() {
        use CheckVerdict::*;
        let o = obs(&[("a", SatisfiedOnObservedExecution)], true);
        let (a, b) = (br(&["refund 10"]), br(&["refund 20"]));
        fn pair<'a>(o: &'a Observed, b: &'a Branch) -> Result<(&'a Observed, &'a Branch), String> {
            Ok((o, b))
        }
        assert_eq!(baseline_agreement(&[]).as_str(), "not_run");
        assert_eq!(baseline_agreement(&[pair(&o, &a)]), BaselineState::Unmeasured);
        assert_eq!(baseline_agreement(&[pair(&o, &a), pair(&o, &a)]), BaselineState::Agrees { samples: 2 });
        let v = baseline_agreement(&[pair(&o, &a), pair(&o, &a), pair(&o, &b)]);
        assert!(
            matches!(&v, BaselineState::Varies { differences } if differences.iter().any(|d| d.contains("sample 3"))),
            "{v:?}"
        );
        assert!(!v.allows_comparison());
        let n = baseline_agreement(&[pair(&o, &a), Err("over budget".into())]);
        assert_eq!(n, BaselineState::NotRun { reason: "baseline sample 2: over budget".into() });
        assert!(!n.allows_comparison());
        assert!(matches!(baseline_agreement(&[Err("refused".into()), pair(&o, &a)]), BaselineState::NotRun { .. }));
        let incomplete = obs(&[], false);
        assert!(matches!(baseline_agreement(&[pair(&o, &a), Ok((&incomplete, &a))]), BaselineState::NotRun { .. }));
    }

    #[test]
    fn candidate_rules_are_not_findings() {
        let mut o = obs(&[("c", CheckVerdict::Violated)], true);
        o.checks[0].result.intent = IntentLevel::CandidateRule;
        let base = obs(&[], true);
        let v = classify_branch((&base, &br(&["x"])), Some((&o, &br(&["y"]))), Ok(()));
        assert_eq!(v.class, BranchClass::ChangedRulesSatisfied);
    }
}
