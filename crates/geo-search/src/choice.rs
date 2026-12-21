//! Faults, timer expiries and data values as alternatives (R7; architecture
//! §10.2, plan R7).
//!
//! An adapter offers what it can inject or select next to the ordinary
//! scheduling alternatives, each an `Alternative` with a `kind`:
//! - `fault`: an injected fault of one class (a request lost before the
//!   effect, a reply lost after it, a partial multi-part effect, a
//!   duplicate delivery, a lost ack, a crash/restart), attributed to the
//!   actor it hits and naming the ordinary alternative it replaces. Its
//!   footprints must cover what the fault touches: a crash, for example,
//!   writes everything its actor owns (private state, the messages it holds
//!   and would redeliver). Conformance checks reported accesses against
//!   them, and dependence treats them like any other footprints.
//! - `timer`: the expiry of an armed timer at its virtual deadline, offered
//!   by a `timer:<name>` actor. Virtual time advances only by selected
//!   expiries; a timer whose clock the adapter cannot control is excluded
//!   with a reason (`Decision.excluded`), never offered and never claimed.
//! - `data`: one recorded (or sampled) value of a slot: a model response, a
//!   retrieved document, a tool output. Branching over a recorded set is
//!   not enumerating the model's outputs; sampled values are a separate
//!   experiment and may not share a decision with recorded ones.
//!
//! A fault counts as exercised only once acknowledged: permitted, dispatched
//! and settled in a valid trial (the ledger invalidates a trial whose
//! permit was never acknowledged or settled). Being exercised is not a
//! finding: a finding needs a rule violation with effect evidence.

use geo_contracts::{Alternative, AlternativeKind, Boundary, ChoiceSource, Decision, Observation, Value};

/// Operation name of the observation an adapter emits when it stops because
/// everything left is excluded (no decision could carry the exclusion):
/// values `alternative` and `reason`, both text.
pub const EXCLUDED_OP: &str = "excluded";

/// The (alternative, reason) of an `excluded` observation.
pub fn exclusion(o: &Observation) -> Option<(String, String)> {
    if o.op.boundary != Boundary::Custom || o.op.name != EXCLUDED_OP {
        return None;
    }
    let text = |k: &str| match o.values.get(k) {
        Some(Value::Str(s)) => Some(s.clone()),
        _ => None,
    };
    Some((text("alternative")?, text("reason")?))
}

/// The reach class of a non-schedule alternative: `fault:<class>`, `timer`
/// or `data:<source>` (None for an ordinary scheduling alternative).
pub fn class(a: &Alternative) -> Option<String> {
    Some(match a.kind.as_ref()? {
        AlternativeKind::Fault { class, .. } => format!("fault:{}", class.as_str()),
        AlternativeKind::Timer { .. } => "timer".into(),
        AlternativeKind::Data { source, .. } => format!("data:{}", source.as_str()),
    })
}

/// Problems with the kinds of an offer (empty when none).
pub fn problems(d: &Decision) -> Vec<String> {
    let mut out = vec![];
    let sources: Vec<ChoiceSource> = d
        .eligible
        .iter()
        .filter_map(|a| match &a.kind {
            Some(AlternativeKind::Data { source, .. }) => Some(*source),
            _ => None,
        })
        .collect();
    if sources.contains(&ChoiceSource::Recorded) && sources.contains(&ChoiceSource::Sampled) {
        out.push("recorded and sampled data alternatives in one decision: they are separate experiments".into());
    }
    for a in &d.eligible {
        if let Some(AlternativeKind::Fault { of, .. }) = &a.kind
            && of == &a.id
        {
            out.push(format!("fault alternative {} names itself as the operation it perturbs", a.id));
        }
    }
    out
}
