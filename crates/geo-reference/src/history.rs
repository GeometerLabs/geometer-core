//! Reference history interpreter over contract `Observation` records.
//!
//! It resolves each candidate effect to committed / aborted / unknown / no-op
//! using transaction outcomes (a statement inside a later-rolled-back
//! transaction is not committed; a transaction without a terminal outcome or
//! with `unknown_outcome` leaves its effects unknown), then evaluates small
//! history rules with explicit unexercised and unknown verdicts. The full
//! typed rule IR arrives in R4; this interpreter is the independent reference
//! it will be compared against.

use geo_contracts::{Boundary, CheckVerdict, EntityRef, Observation, Phase, Value};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EffectStatus {
    Committed,
    Aborted,
    Unknown,
    /// Committed but changed nothing (e.g. zero affected rows).
    NoOp,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Effect<'a> {
    pub obs: &'a Observation,
    pub status: EffectStatus,
}

/// Transaction terminal outcome, from observations of the `commit` /
/// `rollback` operation carrying the transaction id.
fn txn_outcomes(obs: &[Observation]) -> BTreeMap<String, Phase> {
    let mut m = BTreeMap::new();
    for o in obs {
        if o.observer {
            continue;
        }
        if let Some(t) = &o.txn
            && matches!(o.op.name.as_str(), "commit" | "rollback")
            && matches!(o.phase, Phase::Committed | Phase::Aborted | Phase::UnknownOutcome)
        {
            m.insert(t.to_string(), o.phase);
        }
    }
    m
}

fn rows_affected(o: &Observation) -> Option<i128> {
    o.values.get("rows_affected").and_then(Value::as_i128)
}

/// Resolve the effect status of every non-observer observation of operation
/// `op` on `boundary`.
/// Statements undone by `rollback_to_savepoint` observations (their
/// `statements` list), regardless of the enclosing transaction's outcome.
fn undone(obs: &[Observation]) -> std::collections::BTreeSet<String> {
    let mut s = std::collections::BTreeSet::new();
    for o in obs.iter().filter(|o| !o.observer && o.op.name == "rollback_to_savepoint") {
        if let Some(Value::List(l)) = o.values.get("statements") {
            s.extend(l.iter().filter_map(|v| if let Value::Str(x) = v { Some(x.clone()) } else { None }));
        }
    }
    s
}

pub fn effects<'a>(obs: &'a [Observation], boundary: Boundary, op: &str) -> Vec<Effect<'a>> {
    let txns = txn_outcomes(obs);
    let undone = undone(obs);
    let mut out = Vec::new();
    for o in obs.iter().filter(|o| !o.observer && o.op.boundary == boundary && o.op.name == op) {
        let base = match (&o.txn, o.phase) {
            _ if undone.contains(o.id.as_str()) => EffectStatus::Aborted,
            (_, Phase::Aborted | Phase::Cancelled) => EffectStatus::Aborted,
            (_, Phase::UnknownOutcome) => EffectStatus::Unknown,
            (Some(t), Phase::Completed | Phase::Committed) => match txns.get(t.as_str()) {
                Some(Phase::Committed) => EffectStatus::Committed,
                Some(Phase::Aborted) => EffectStatus::Aborted,
                _ => EffectStatus::Unknown,
            },
            (None, Phase::Committed) => EffectStatus::Committed,
            // Dispatched/initiated/completed outside a transaction: an attempt
            // or a response, not evidence of a committed effect.
            (None, _) | (Some(_), Phase::Initiated | Phase::Dispatched) => EffectStatus::Unknown,
        };
        let status =
            if base == EffectStatus::Committed && rows_affected(o) == Some(0) { EffectStatus::NoOp } else { base };
        out.push(Effect { obs: o, status });
    }
    out
}

fn entity_key(e: &EntityRef) -> String {
    let v = Value::List(e.key.clone());
    format!("{}/{}/{}", e.ns, e.kind, String::from_utf8(geo_contracts::Canon::encode(&v)).unwrap())
}

#[derive(Debug, Clone)]
pub enum HistoryRule {
    /// At most one committed `op` effect per entity of `kind`.
    AtMostOnceEffect { boundary: Boundary, op: String, kind: String },
    /// At most one successful (2xx) response to `op` per entity of `kind`,
    /// for services whose only visible effect evidence is the response.
    AtMostOnceSuccess { op: String, kind: String },
    /// Every `op` process observation exits with `value` for key `field`.
    ValueEquals { boundary: Boundary, op: String, field: String, value: Value },
}

/// Evaluate a rule scoped to one entity (`None` = all entities).
pub fn evaluate(rule: &HistoryRule, obs: &[Observation], scope: Option<&EntityRef>) -> CheckVerdict {
    let in_scope = |o: &Observation, kind: &str| match scope {
        Some(s) => o.entities.iter().any(|e| entity_key(e) == entity_key(s)),
        None => o.entities.iter().any(|e| e.kind == kind),
    };
    match rule {
        HistoryRule::AtMostOnceEffect { boundary, op, kind } => {
            let mut per: BTreeMap<String, (usize, usize)> = BTreeMap::new();
            let effs = effects(obs, *boundary, op);
            // A committed (or possibly committed) effect whose entity the
            // evidence does not identify could duplicate any entity.
            let unidentified = scope.is_none()
                && effs.iter().any(|e| {
                    matches!(e.status, EffectStatus::Committed | EffectStatus::Unknown)
                        && !e.obs.entities.iter().any(|x| &x.kind == kind)
                });
            for e in effs.iter().filter(|e| in_scope(e.obs, kind)) {
                for ent in e.obs.entities.iter().filter(|x| &x.kind == kind) {
                    let c = per.entry(entity_key(ent)).or_default();
                    match e.status {
                        EffectStatus::Committed => c.0 += 1,
                        EffectStatus::Unknown => c.1 += 1,
                        EffectStatus::Aborted | EffectStatus::NoOp => {}
                    }
                }
            }
            if per.values().any(|(c, _)| *c > 1) {
                return CheckVerdict::Violated;
            }
            if unidentified {
                return CheckVerdict::Unknown;
            }
            if per.is_empty() {
                return CheckVerdict::Unexercised;
            }
            if per.values().any(|(c, u)| c + u > 1) {
                // Could be two committed effects; the evidence cannot say.
                CheckVerdict::Unknown
            } else if per.values().all(|(c, _)| *c == 0) {
                // Only aborted/no-op attempts: the rule's trigger never committed.
                CheckVerdict::Unexercised
            } else {
                CheckVerdict::SatisfiedOnObservedExecution
            }
        }
        HistoryRule::AtMostOnceSuccess { op, kind } => {
            let mut per: BTreeMap<String, (usize, usize)> = BTreeMap::new();
            for o in obs
                .iter()
                .filter(|o| !o.observer && o.op.boundary == Boundary::Http && &o.op.name == op && in_scope(o, kind))
            {
                let status = o.values.get("status").and_then(Value::as_i128);
                for ent in o.entities.iter().filter(|x| &x.kind == kind) {
                    let c = per.entry(entity_key(ent)).or_default();
                    match (o.phase, status) {
                        (Phase::Completed, Some(s)) if (200..300).contains(&s) => c.0 += 1,
                        (Phase::UnknownOutcome, _) => c.1 += 1,
                        _ => {}
                    }
                }
            }
            if per.is_empty() {
                CheckVerdict::Unexercised
            } else if per.values().any(|(c, _)| *c > 1) {
                CheckVerdict::Violated
            } else if per.values().any(|(c, u)| c + u > 1) {
                CheckVerdict::Unknown
            } else {
                CheckVerdict::SatisfiedOnObservedExecution
            }
        }
        HistoryRule::ValueEquals { boundary, op, field, value } => {
            let hits: Vec<&Observation> = obs
                .iter()
                .filter(|o| {
                    !o.observer && o.op.boundary == *boundary && &o.op.name == op && o.phase == Phase::Completed
                })
                .collect();
            if hits.is_empty() {
                return CheckVerdict::Unexercised;
            }
            if hits.iter().any(|o| o.values.get(field).is_none_or(|v| matches!(v, Value::Absent))) {
                return CheckVerdict::Unknown;
            }
            if hits.iter().all(|o| o.values.get(field) == Some(value)) {
                CheckVerdict::SatisfiedOnObservedExecution
            } else {
                CheckVerdict::Violated
            }
        }
    }
}
