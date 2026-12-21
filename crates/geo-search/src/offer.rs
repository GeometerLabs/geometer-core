//! Eligibility of an offered decision (architecture §7.2, §10.1).
//!
//! An adapter offers a decision before the controlled operation takes
//! effect: the alternatives it can apply now, and the ones it excluded with
//! a reason. An offer the explorer cannot permit safely is rejected whole;
//! it is never repaired by guessing.

use crate::dependence::cmp_key;
use geo_contracts::{Alternative, Decision, ExecutionContext, FootprintScope, Id};
use std::cmp::Ordering;
use std::collections::BTreeSet;

/// Problems that make an offer ineligible in `ctx`; empty when it can be
/// permitted.
pub fn problems(d: &Decision, ctx: &ExecutionContext) -> Vec<String> {
    let mut out = vec![];
    if &d.context != ctx {
        out.push("offered for another execution context".into());
    }
    if d.eligible.is_empty() {
        out.push("no eligible alternative (an adapter with nothing to offer is quiescent, not offering)".into());
    }
    if d.chosen.is_some() {
        out.push("an offer cannot carry a choice".into());
    }
    let mut ids = BTreeSet::new();
    for a in &d.eligible {
        if !ids.insert(&a.id) {
            out.push(format!("alternative {} offered twice", a.id));
        }
        if a.enabled_by.as_ref().is_some_and(|e| e.contains(&a.id)) {
            out.push(format!("{} claims to enable itself", a.id));
        }
        for f in &a.footprints {
            if let FootprintScope::Range { low: Some(l), high: Some(h) } = &f.scope
                && cmp_key(l, h) == Some(Ordering::Greater)
            {
                out.push(format!("{}: empty range on {} (low above high)", a.id, f.ns));
            }
        }
    }
    for x in d.excluded.keys() {
        if d.eligible.iter().any(|a| a.id.as_str() == x) {
            out.push(format!("{x} is both eligible and excluded"));
        }
    }
    out.extend(crate::choice::problems(d));
    out
}

/// The sequential process a reduction attributes an alternative to: its
/// actor, or (without one) the alternative itself.
pub fn label(a: &Alternative) -> Id {
    a.actor.clone().unwrap_or_else(|| a.id.clone())
}

/// Why a reduction cannot rely on this offer's causality (None: it can).
/// Source-set DPOR needs actor labels and `enabled_by` on every alternative.
pub fn causality_gap(d: &Decision) -> Option<String> {
    d.eligible.iter().find_map(|a| match (&a.actor, &a.enabled_by) {
        (None, _) => Some(format!("alternative {} has no actor", a.id)),
        (_, None) => Some(format!("alternative {} does not say what enabled it", a.id)),
        _ => None,
    })
}
