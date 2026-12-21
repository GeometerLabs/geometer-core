//! Separately recorded lifecycle decisions (M4, ADR-0040; plan sections 2 and 9.3): proposing a
//! rule, accepting its meaning, activating it as a CI check, deploying it as a production Guard
//! binding, and publishing an assessment. Each record names who decided (an automated proposer is
//! named as one), the exact inputs, the rule's exact digest, the evidence relied on and its age
//! (unknown when not known, never zero), and when the decision lapses.
//!
//! These are records, not gates by themselves: the rule activation model (geo-rules) still decides
//! where a rule may run. Publishing an assessment is only recorded here; publishing itself is built
//! elsewhere.

use crate::home::Home;
use anyhow::{Result, bail};
use geo_contracts::*;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;

pub const NS: &str = "lifecycle-decisions";

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn rid() -> String {
    use std::io::Read;
    let mut b = [0u8; 6];
    let _ = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b));
    format!("ld-{}-{}", now_ms(), hex::encode(b))
}

/// The inputs of a decision, as values.
pub fn args(pairs: &[(&str, &str)]) -> BTreeMap<String, Value> {
    pairs.iter().map(|(k, v)| (k.to_string(), Value::Str(v.to_string()))).collect()
}

/// Record one decision. `project` scopes it (recorded in its arguments); a decision about a rule's
/// meaning or CI activation is about the rule's exact digest wherever it is used, so it may have none.
#[allow(clippy::too_many_arguments)]
pub fn record(
    home: &Home,
    project: Option<&str>,
    kind: LifecycleKind,
    actor: &str,
    subject: &str,
    rule_digest: Option<&Digest>,
    mut arguments: BTreeMap<String, Value>,
    evidence: Vec<String>,
    evidence_age_ms: Option<u64>,
    expires_ms: Option<u64>,
    note: &str,
) -> Result<LifecycleDecision> {
    if let Some(p) = project {
        arguments.insert("project".into(), Value::Str(p.to_string()));
    }
    let d = LifecycleDecision {
        id: Id::new(rid())?,
        kind,
        actor: Id::new(actor).unwrap_or_else(|_| Id::new("unknown-actor").expect("id")),
        subject: subject.to_string(),
        rule_digest: rule_digest.cloned(),
        arguments,
        evidence,
        evidence_age_ms,
        expires_ms,
        at_ms: now_ms(),
        note: note.to_string(),
    };
    home.store.put_kv(NS, d.id.as_str(), &d.encode())?;
    home.store.event(
        None,
        "lifecycle_decision",
        &format!("{} {} {} by {}", project.unwrap_or("-"), kind.as_str(), subject, d.actor),
    )?;
    Ok(d)
}

/// Whether a decision of this kind was already recorded for this rule digest.
pub fn recorded(home: &Home, kind: LifecycleKind, digest: &Digest) -> Result<bool> {
    Ok(list_raw(home, None)?.iter().any(|d| d.kind == kind && d.rule_digest.as_ref() == Some(digest)))
}

fn project_of(d: &LifecycleDecision) -> Option<String> {
    match d.arguments.get("project") {
        Some(Value::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

/// Decisions for a project and the rule decisions that are not tied to one (all, with `None`).
fn list_raw(home: &Home, project: Option<&str>) -> Result<Vec<LifecycleDecision>> {
    let mut out: Vec<LifecycleDecision> = home
        .store
        .list_kv(NS)?
        .into_iter()
        .filter_map(|(_, v)| LifecycleDecision::decode(&v).ok())
        .filter(|d| match (project, project_of(d)) {
            (None, _) => true,
            (Some(p), Some(q)) => p == q,
            (Some(_), None) => true,
        })
        .collect();
    out.sort_by_key(|d| std::cmp::Reverse(d.at_ms));
    Ok(out)
}

fn words(k: LifecycleKind) -> &'static str {
    match k {
        LifecycleKind::ProposeRule => "proposed a rule",
        LifecycleKind::AcceptMeaning => "accepted what a rule means",
        LifecycleKind::ActivateCi => "turned a rule on as a check in CI",
        LifecycleKind::DeployProduction => "set Guard to stop calls in production",
        LifecycleKind::PublishAssessment => "decided to publish an assessment",
    }
}

/// The project's decisions, newest first, with plain words for people.
pub fn list(home: &Home, project: Option<&str>) -> Result<J> {
    let now = now_ms();
    let items: Vec<J> = list_raw(home, project)?
        .iter()
        .map(|d| {
            let mut o: J = serde_json::from_slice(&d.encode()).unwrap_or(J::Null);
            o["plain"] = json!(format!("{} {} ({})", d.actor, words(d.kind), d.subject));
            o["evidence_age"] = json!(match d.evidence_age_ms {
                Some(ms) => format!("{} min old when decided", ms / 60_000),
                None => "unknown".to_string(),
            });
            o["lapsed"] = json!(d.expires_ms.is_some_and(|e| e <= now));
            o
        })
        .collect();
    Ok(json!({"decisions": items}))
}

/// `geo decisions record publish-assessment <subject> --confirm`: the decision to publish an
/// assessment, recorded and nothing else (publishing is built elsewhere).
pub fn record_publish(
    home: &Home,
    project: &str,
    subject: &str,
    actor: &str,
    confirm: bool,
    expires_ms: Option<u64>,
) -> Result<J> {
    if !confirm {
        bail!(
            "publishing an assessment is your decision: confirm it explicitly (--confirm). Only the decision is recorded; nothing is published by this command"
        );
    }
    if subject.trim().is_empty() {
        bail!("name the assessment the decision is about");
    }
    let d = record(
        home,
        Some(project),
        LifecycleKind::PublishAssessment,
        actor,
        subject,
        None,
        args(&[("assessment", subject)]),
        vec![subject.to_string()],
        None,
        expires_ms,
        "decision only: publishing is not performed here",
    )?;
    Ok(json!({"recorded": serde_json::from_slice::<J>(&d.encode())?,
        "headline": "The decision to publish is recorded. Nothing was published by this step."}))
}

/// The decisions a rule review makes (called by `rules::review`): the proposal is recorded once,
/// with its automated source as the actor, then the person's acceptance or CI activation.
pub fn record_review(
    home: &Home,
    r: &RuleVersion,
    source: Option<&RuleSource>,
    decision: crate::rules::Decision,
    from: ActivationState,
    to: ActivationState,
    note: &str,
) -> Result<()> {
    if decision == crate::rules::Decision::Reject {
        return Ok(());
    }
    record_rule_steps(home, None, r, &source_actor(source), &actor_of_last_review(home, r), from, to, note)
}

/// An automated proposer is named as one: which analyzer proposed the rule.
pub fn source_actor(s: Option<&RuleSource>) -> String {
    let a: String = s
        .map(|s| s.analyzer.as_str())
        .unwrap_or("unknown")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    format!("geometer-proposer-{}", a.trim_matches('-'))
}

fn actor_of_last_review(home: &Home, r: &RuleVersion) -> String {
    crate::rules::activation_of(home, &r.digest)
        .ok()
        .flatten()
        .and_then(|a| a.reviews.last().map(|x| x.reviewer.to_string()))
        .unwrap_or_else(crate::rules::default_reviewer)
}

/// Record the steps a rule moved through between two activation states as separate decisions:
/// the proposal (once per digest, by `proposer`), accepting its meaning, and activating its CI check.
#[allow(clippy::too_many_arguments)]
pub fn record_rule_steps(
    home: &Home,
    project: Option<&str>,
    r: &RuleVersion,
    proposer: &str,
    actor: &str,
    from: ActivationState,
    to: ActivationState,
    note: &str,
) -> Result<()> {
    let rank = geo_rules::activation::rank;
    let meaning = geo_rules::propose::describe(&r.meaning.body);
    if !recorded(home, LifecycleKind::ProposeRule, &r.digest)? {
        record(
            home,
            project,
            LifecycleKind::ProposeRule,
            proposer,
            r.id.as_str(),
            Some(&r.digest),
            args(&[("rule", r.id.as_str()), ("meaning", &meaning)]),
            vec![format!("rule meaning: {meaning}")],
            None,
            None,
            "the proposal, as recorded when it was first reviewed",
        )?;
    }
    for (step, kind) in [
        (ActivationState::IntentReviewed, LifecycleKind::AcceptMeaning),
        (ActivationState::CiEnabled, LifecycleKind::ActivateCi),
    ] {
        if rank(from) < rank(step) && rank(to) >= rank(step) {
            record(
                home,
                project,
                kind,
                actor,
                r.id.as_str(),
                Some(&r.digest),
                args(&[("rule", r.id.as_str()), ("from", from.as_str()), ("to", step.as_str()), ("meaning", &meaning)]),
                vec![format!("rule meaning: {meaning}")],
                None,
                None,
                note,
            )?;
        }
    }
    Ok(())
}
