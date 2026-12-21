//! Fix verification (architecture §11; qualification Q30).
//!
//! A [`Regression`] retains a finding: the rule meaning, the exercise
//! requirements, how many neighbourhood trials a verification must add, and
//! the portable replay. [`verify`] classifies a new revision's evidence:
//!
//! - `incompatible`: the workload no longer binds, the rule meaning was
//!   removed or changed, or a dependency other than the project revision
//!   (environment and configuration derive from it) changed;
//! - `reproduced`: the rule is violated with complete evidence in the replay
//!   or any neighbourhood trial;
//! - `no_longer_reproduced`: the replay and at least the required number of
//!   neighbourhood trials ran from verified resets with complete evidence,
//!   exercised the rule (not unexercised or unknown), met every requirement
//!   and did not violate it; a replay that diverged needs at least one;
//! - `inconclusive`: anything less, with the unmet requirements and reasons.
//!
//! A removed endpoint, a rule disabled or a path no longer exercised can
//! therefore never read as fixed. The positive verdict is evidence about
//! these trials, not a correctness proof.

use crate::replay::{ReplayRun, changed_pins, classify, digest, rule_changed};
use crate::*;

/// Outcomes that exercise an obligation: the node ran and was accepted.
pub const ACCEPTED: [Expectation; 4] =
    [Expectation::Write, Expectation::IdempotentNoop, Expectation::Read, Expectation::AsyncAck];

/// Default requirements from a recording: every node that ran must run its
/// operation again and, if it was accepted, still be accepted (its class may
/// change: a fixed duplicate write becomes a no-op); a recorded rejection
/// must stay a rejection.
pub fn requirements(p: &PortableReplay) -> Vec<ExerciseRequirement> {
    p.workload
        .graph
        .nodes
        .iter()
        .filter_map(|n| {
            let o = p.outcomes.iter().find(|o| o.node == n.id)?;
            let allowed = match o.observed {
                Expectation::Rejection => vec![Expectation::Rejection],
                Expectation::Unknown => return None,
                _ => ACCEPTED.to_vec(),
            };
            Some(ExerciseRequirement { node: n.id.clone(), op: n.op.clone(), allowed })
        })
        .collect()
}

/// An explicit, reviewable decision kept in the regression: `node` may also
/// show `outcome` on a new revision. A correct fix can change what a node
/// does (a duplicate retry refused with 409 instead of paid twice); the
/// default requirements keep a recorded acceptance an acceptance, so such a
/// fix stays inconclusive until the regression allows the rejection. The
/// rule is still evaluated and must hold, and the node must still run.
pub fn allow(reg: &mut Regression, node: &Id, outcome: Expectation) -> Result<(), String> {
    if outcome == Expectation::Unknown {
        return Err("an unknown outcome can never count as exercise evidence".into());
    }
    let known: Vec<String> = reg.requirements.iter().map(|r| r.node.to_string()).collect();
    let r =
        reg.requirements.iter_mut().find(|r| &r.node == node).ok_or_else(|| {
            format!("the regression has no requirement for node {node} (nodes: {})", known.join(", "))
        })?;
    if !r.allowed.contains(&outcome) {
        r.allowed.push(outcome);
    }
    Ok(())
}

pub fn regression(id: Id, replay: PortableReplay, neighborhood: u32) -> Regression {
    Regression {
        id,
        finding: replay.finding.clone(),
        rule: replay.rule.clone(),
        rule_digest: replay.rule_digest.clone(),
        requirements: requirements(&replay),
        neighborhood,
        replay,
    }
}

/// The evidence gathered on a new revision.
#[derive(Debug, Clone)]
pub struct NewRevision {
    /// The regression's replay on the new revision.
    pub replay: ReplayRun,
    /// Bounded exploration around the witness on the new revision (other
    /// schedules, seeds or values), each from a verified reset.
    pub neighborhood: Vec<ReplayRun>,
    /// Problems binding the workload on the new revision (re-validation or
    /// re-import); empty when it binds.
    pub binding_problems: Vec<String>,
}

/// Pin changes a fix may bring: the revision and what derives from it.
fn with_revision(c: &str) -> bool {
    c.starts_with("revision ") || c.starts_with("environment ") || c.starts_with("config ")
}

fn unmet(reg: &Regression, o: &Observed) -> Vec<String> {
    reg.requirements
        .iter()
        .filter_map(|r| {
            let allowed: Vec<&str> = r.allowed.iter().map(|x| x.as_str()).collect();
            match o.outcome(&r.node) {
                None => Some(format!("{}: {} did not run", r.node, r.op.name)),
                Some(x) if !r.allowed.contains(&x.observed) => Some(format!(
                    "{}: observed {}{}, allowed {}",
                    r.node,
                    x.observed.as_str(),
                    x.status.map(|s| format!(" ({s})")).unwrap_or_default(),
                    allowed.join(" | ")
                )),
                _ => None,
            }
        })
        .collect()
}

/// What one run on the new revision shows.
enum Shown {
    /// Not usable: the reason.
    Unusable(String),
    Violated,
    /// Complete, exercised, requirements met, not violated.
    Exercised,
    /// Complete but the obligation was not exercised: why.
    NotExercised(Vec<String>),
}

fn shown(reg: &Regression, run: &ReplayRun) -> Shown {
    let p = &reg.replay;
    let changed: Vec<String> = changed_pins(p, run).into_iter().filter(|c| !with_revision(c)).collect();
    if !changed.is_empty() {
        return Shown::Unusable(format!("dependencies changed: {}", changed.join("; ")));
    }
    if !run.missing.is_empty() {
        return Shown::Unusable(format!("missing inputs: {}", run.missing.join(", ")));
    }
    if !run.reset_verified {
        return Shown::Unusable("not started from a verified reset".into());
    }
    if let Some(c) = rule_changed(p, &run.observed) {
        return Shown::Unusable(c);
    }
    let o = &run.observed;
    if !o.complete {
        return Shown::Unusable("evidence incomplete".into());
    }
    let verdict = o.check(&p.rule_digest).map(|c| c.verdict);
    if verdict == Some(CheckVerdict::Violated) {
        return Shown::Violated;
    }
    let mut why = unmet(reg, o);
    match verdict {
        Some(CheckVerdict::SatisfiedOnObservedExecution) => {}
        Some(v) => why.insert(0, format!("rule {} {}", p.rule, v.as_str())),
        None => why.insert(0, format!("rule {} not evaluated", p.rule)),
    }
    if why.is_empty() { Shown::Exercised } else { Shown::NotExercised(why) }
}

pub fn verify(reg: &Regression, new: &NewRevision) -> FixVerification {
    let p = &reg.replay;
    let run = &new.replay;
    // The replay outcome against the recipe rebased on the new revision's
    // own pins, so it reports decisions and outcomes, not the revision.
    let mut rebased = p.clone();
    rebased.pins = run.pins.clone();
    let mut replay = classify(&rebased, run);
    replay.recipe = digest(p);
    let moved: Vec<String> = changed_pins(p, run).into_iter().filter(|c| with_revision(c)).collect();
    let mut reasons: Vec<String> = moved.iter().map(|c| format!("changed with the revision: {c}")).collect();
    let mut unmet_all: Vec<String> = vec![];
    let finish =
        |verdict, runs, exercised, violated, unmet: Vec<String>, reasons: Vec<String>, replay| FixVerification {
            regression: reg.id.clone(),
            revision: run.pins.revision.clone(),
            verdict,
            replay,
            runs,
            exercised,
            violated,
            unmet,
            reasons,
        };
    if reg.rule_digest != p.rule_digest || reg.rule != p.rule {
        reasons.push("the regression's rule and its replay's rule differ".into());
        return finish(FixVerdict::Incompatible, 0, 0, 0, vec![], reasons, replay);
    }
    if !new.binding_problems.is_empty() {
        reasons.push(format!("the workload no longer binds on the new revision: {}", new.binding_problems.join("; ")));
        return finish(FixVerdict::Incompatible, 0, 0, 0, vec![], reasons, replay);
    }
    let first = shown(reg, run);
    if let Shown::Unusable(why) = &first
        && (why.starts_with("dependencies changed") || why.starts_with("rule "))
    {
        reasons.push(format!("replay: {why}; a changed rule or dependency cannot verify a fix"));
        return finish(FixVerdict::Incompatible, 1, 0, 0, vec![], reasons, replay);
    }
    let (mut runs, mut exercised, mut violated) = (1u32, 0u32, 0u32);
    let mut replay_exercised = false;
    match first {
        Shown::Violated => violated += 1,
        Shown::Exercised => {
            exercised += 1;
            replay_exercised = true;
        }
        Shown::NotExercised(why) => {
            reasons.push("replay: the obligation was not exercised".into());
            unmet_all.extend(why.into_iter().map(|w| format!("replay: {w}")));
        }
        Shown::Unusable(why) => reasons.push(format!("replay: {why}")),
    }
    let mut near_exercised = 0u32;
    for (i, n) in new.neighborhood.iter().enumerate() {
        runs += 1;
        match shown(reg, n) {
            Shown::Violated => violated += 1,
            Shown::Exercised => {
                exercised += 1;
                near_exercised += 1;
            }
            Shown::NotExercised(why) => unmet_all.extend(why.into_iter().map(|w| format!("neighbourhood {i}: {w}"))),
            Shown::Unusable(why) => reasons.push(format!("neighbourhood {i} not counted: {why}")),
        }
    }
    if violated > 0 {
        reasons.push(format!("rule {} violated in {violated} of {runs} run(s) on the new revision", p.rule));
        return finish(FixVerdict::Reproduced, runs, exercised, violated, unmet_all, reasons, replay);
    }
    let diverged = replay.divergence.is_some();
    let needed = if diverged { reg.neighborhood.max(1) } else { reg.neighborhood };
    if diverged {
        reasons.push(format!(
            "the replay diverged ({}): the recorded path needs neighbourhood evidence",
            replay.divergence.as_deref().unwrap_or("")
        ));
    }
    let verdict = if !replay_exercised {
        FixVerdict::Inconclusive
    } else if near_exercised < needed {
        reasons.push(format!(
            "neighbourhood exercised the obligation in {near_exercised} of the {needed} trial(s) required"
        ));
        FixVerdict::Inconclusive
    } else {
        reasons.push(format!(
            "no violation in {exercised} exercising run(s) (replay and {near_exercised} neighbourhood trial(s)); not a correctness proof"
        ));
        FixVerdict::NoLongerReproduced
    };
    finish(verdict, runs, exercised, violated, unmet_all, reasons, replay)
}
