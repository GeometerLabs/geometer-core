//! Rule activation (architecture §18.2, Q67): candidate -> intent reviewed ->
//! CI enabled -> Guard shadow -> production policy. A candidate may be
//! evaluated in Explore but cannot authorize, block or gate CI by itself;
//! every step needs an accepted review of the exact rule digest, and a
//! changed meaning starts again as a candidate.

use geo_contracts::*;

pub fn candidate(r: &RuleVersion) -> Activation {
    Activation { rule: r.id.clone(), rule_digest: r.digest.clone(), state: ActivationState::Candidate, reviews: vec![] }
}

pub fn rank(s: ActivationState) -> u8 {
    match s {
        ActivationState::Candidate => 0,
        ActivationState::IntentReviewed => 1,
        ActivationState::CiEnabled => 2,
        ActivationState::GuardShadow => 3,
        ActivationState::Production => 4,
    }
}

/// Move one step forward with an accepted review of this exact meaning.
pub fn advance(a: &Activation, r: &RuleVersion, to: ActivationState, review: Review) -> Result<Activation, String> {
    if a.rule != r.id || a.rule_digest != r.digest {
        return Err(format!(
            "activation is for {} {}, not {} {}: a changed meaning is a new candidate",
            a.rule, a.rule_digest, r.id, r.digest
        ));
    }
    if crate::binding::verify(r).is_err() {
        return Err("rule digest does not match its meaning".into());
    }
    if rank(to) != rank(a.state) + 1 {
        return Err(format!("{} cannot move to {} (one step at a time)", a.state.as_str(), to.as_str()));
    }
    if review.rule_digest != r.digest {
        return Err("the review is for a different meaning".into());
    }
    if !review.accepted {
        return Err(format!("review by {} rejected the rule: {}", review.reviewer, review.note));
    }
    let mut next = a.clone();
    next.state = to;
    next.reviews.push(review);
    Ok(next)
}

/// Record a rejected review of this exact meaning. A rejection withdraws
/// every activation: the rule returns to candidate, and the review is kept.
pub fn reject(a: &Activation, r: &RuleVersion, review: Review) -> Result<Activation, String> {
    if a.rule != r.id || a.rule_digest != r.digest {
        return Err(format!("activation is for {} {}, not {} {}", a.rule, a.rule_digest, r.id, r.digest));
    }
    if review.rule_digest != r.digest {
        return Err("the review is for a different meaning".into());
    }
    if review.accepted {
        return Err("an accepted review is not a rejection".into());
    }
    let mut next = a.clone();
    next.state = ActivationState::Candidate;
    next.reviews.push(review);
    Ok(next)
}

/// The latest review of this meaning rejected it.
pub fn rejected(a: &Activation) -> bool {
    a.reviews.last().is_some_and(|r| !r.accepted)
}

/// Whether a result of this rule may count in a given place.
pub fn may_run(a: &Activation, r: &RuleVersion, mode: RuleMode, gating_ci: bool) -> bool {
    if a.rule_digest != r.digest {
        return false;
    }
    match (mode, gating_ci) {
        // Any candidate can be explored; its findings stay candidate findings.
        (RuleMode::Explore, false) => true,
        (RuleMode::Explore, true) => rank(a.state) >= rank(ActivationState::CiEnabled),
        (RuleMode::Guard, _) => rank(a.state) >= rank(ActivationState::GuardShadow),
        (RuleMode::Prove, _) => rank(a.state) >= rank(ActivationState::IntentReviewed),
    }
}
