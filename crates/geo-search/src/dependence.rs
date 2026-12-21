//! Dependence between alternatives (architecture §7.3, qualification Q18).
//!
//! Two alternatives are independent only when the declared evidence shows
//! they commute and no checked property can tell their two orders apart.
//! Everything uncertain is dependent:
//! - same actor (program order), or one enabled the other (`enabled_by`);
//! - an empty footprint list is unknown scope in every namespace;
//! - `unknown` scope conflicts with every access in its namespace, reads
//!   included (the contract wording: "conflicts with everything");
//! - a predicate is opaque here, so it may match any key of its namespace:
//!   a predicate read conflicts with every write there;
//! - range bounds are inclusive, and values that cannot be ordered
//!   (mixed kinds, floats, nulls) may lie inside any range;
//! - an order-sensitive monitor watching both alternatives forces dependence
//!   even when their footprints are disjoint.
//!
//! Read/read on known scopes and disjoint keys are the only independence.

use geo_contracts::{Access, Alternative, Canon, Digest, Footprint, FootprintScope, Value};
use std::cmp::Ordering;

/// A property monitor as search sees it: which namespaces and operations it
/// watches, and whether its verdict can change with the order of two watched
/// events (e.g. "refund only after charge" watches two different resources).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    pub id: String,
    pub namespaces: Vec<String>,
    pub ops: Vec<String>,
    pub order_sensitive: bool,
}

impl Monitor {
    fn watches(&self, a: &Alternative) -> bool {
        // An alternative with unknown footprints may touch anything watched.
        a.footprints.is_empty()
            || self.ops.contains(&a.op.name)
            || a.footprints.iter().any(|f| self.namespaces.contains(&f.ns))
    }
}

/// Why two alternatives are dependent (for reports and tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    SameActor,
    Enables,
    /// An empty footprint list: unknown scope everywhere.
    Unknown,
    Footprint(String),
    Monitor(String),
}

/// Conformance evidence for an adapter. Reductions trust declared footprints
/// and causality only with it, and only `conformance::check` creates it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub(crate) adapter: String,
    pub(crate) trials: u64,
    pub(crate) digest: Digest,
}

impl Evidence {
    pub fn adapter(&self) -> &str {
        &self.adapter
    }
    pub fn trials(&self) -> u64 {
        self.trials
    }
    pub fn digest(&self) -> &Digest {
        &self.digest
    }
}

/// The dependence policy a search runs under. Its digest is pinned in the
/// frontier: reduction state computed under one policy is not resumed under
/// another.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Dependence {
    pub monitors: Vec<Monitor>,
    pub evidence: Option<Evidence>,
}

impl Dependence {
    pub fn new(monitors: Vec<Monitor>) -> Self {
        Dependence { monitors, evidence: None }
    }

    pub fn with_evidence(mut self, e: Evidence) -> Self {
        self.evidence = Some(e);
        self
    }

    /// Some(reason) when `a` and `b` may not commute or a monitor can tell
    /// their orders apart.
    pub fn dependent(&self, a: &Alternative, b: &Alternative) -> Option<Why> {
        if a.actor.is_some() && a.actor == b.actor {
            return Some(Why::SameActor);
        }
        let enables = |x: &Alternative, y: &Alternative| y.enabled_by.as_ref().is_some_and(|e| e.contains(&x.id));
        if enables(a, b) || enables(b, a) {
            return Some(Why::Enables);
        }
        if a.footprints.is_empty() || b.footprints.is_empty() {
            return Some(Why::Unknown);
        }
        for f in &a.footprints {
            for g in &b.footprints {
                if conflict(f, g) {
                    return Some(Why::Footprint(f.ns.clone()));
                }
            }
        }
        self.monitors
            .iter()
            .find(|m| m.order_sensitive && m.watches(a) && m.watches(b))
            .map(|m| Why::Monitor(m.id.clone()))
    }

    pub fn digest(&self) -> Digest {
        let mut t = String::from("geo-search/dependence/1\n");
        let mut ms: Vec<&Monitor> = self.monitors.iter().collect();
        ms.sort_by(|a, b| a.id.cmp(&b.id));
        for m in ms {
            t.push_str(&format!("monitor {:?} {:?} {:?} {}\n", m.id, m.namespaces, m.ops, m.order_sensitive));
        }
        if let Some(e) = &self.evidence {
            t.push_str(&format!("evidence {:?} {} {}\n", e.adapter, e.trials, e.digest));
        }
        Digest::of(t.as_bytes())
    }
}

fn writes(a: Access) -> bool {
    matches!(a, Access::Write | Access::ReadWrite)
}

/// Whether two footprints may conflict.
pub fn conflict(f: &Footprint, g: &Footprint) -> bool {
    if f.ns != g.ns {
        return false;
    }
    if matches!(f.scope, FootprintScope::Unknown) || matches!(g.scope, FootprintScope::Unknown) {
        return true;
    }
    (writes(f.access) || writes(g.access)) && may_overlap(&f.scope, &g.scope)
}

/// Whether two scopes may share a key.
pub fn may_overlap(a: &FootprintScope, b: &FootprintScope) -> bool {
    use FootprintScope::*;
    match (a, b) {
        (Unknown, _) | (_, Unknown) | (Predicate { .. }, _) | (_, Predicate { .. }) => true,
        (Exact { keys: x }, Exact { keys: y }) => x.iter().any(|k| y.iter().any(|j| maybe_equal_key(k, j))),
        (Exact { keys }, Range { low, high }) | (Range { low, high }, Exact { keys }) => {
            keys.iter().any(|k| in_range(k, low.as_deref(), high.as_deref()))
        }
        (Range { low: l1, high: h1 }, Range { low: l2, high: h2 }) => {
            let below = |h: &Option<Vec<Value>>, l: &Option<Vec<Value>>| match (h, l) {
                (Some(h), Some(l)) => cmp_key(h, l) == Some(Ordering::Less),
                _ => false,
            };
            !(below(h1, l2) || below(h2, l1))
        }
    }
}

/// Whether the declared footprints cover an observed access: same namespace,
/// a write declared for an observed write (a declared write also covers a
/// read: it conflicts with at least as much) and a scope that contains it.
/// An empty declaration is unknown scope everywhere; unknown and predicate
/// scopes cover their whole namespace.
pub fn covers(declared: &[Footprint], access: &Footprint) -> bool {
    if declared.is_empty() {
        return true;
    }
    declared.iter().any(|d| {
        d.ns == access.ns && (!writes(access.access) || writes(d.access)) && scope_covers(&d.scope, &access.scope)
    })
}

fn scope_covers(d: &FootprintScope, a: &FootprintScope) -> bool {
    use FootprintScope::*;
    match (d, a) {
        (Unknown, _) | (Predicate { .. }, _) => true,
        (_, Unknown) | (_, Predicate { .. }) => false,
        (Exact { keys: dk }, Exact { keys: ak }) => ak.iter().all(|k| dk.contains(k)),
        (Range { low, high }, Exact { keys }) => {
            keys.iter().all(|k| surely_in_range(k, low.as_deref(), high.as_deref()))
        }
        (Range { low: dl, high: dh }, Range { low: al, high: ah }) => {
            let lo_ok = match (dl, al) {
                (None, _) => true,
                (Some(_), None) => false,
                (Some(d), Some(a)) => matches!(cmp_key(d, a), Some(Ordering::Less | Ordering::Equal)),
            };
            let hi_ok = match (dh, ah) {
                (None, _) => true,
                (Some(_), None) => false,
                (Some(d), Some(a)) => matches!(cmp_key(a, d), Some(Ordering::Less | Ordering::Equal)),
            };
            lo_ok && hi_ok
        }
        (Exact { .. }, Range { .. }) => false,
    }
}

/// Conservative membership: an incomparable key may be inside.
fn in_range(k: &[Value], low: Option<&[Value]>, high: Option<&[Value]>) -> bool {
    low.is_none_or(|l| cmp_key(k, l) != Some(Ordering::Less))
        && high.is_none_or(|h| cmp_key(k, h) != Some(Ordering::Greater))
}

/// Strict membership for coverage checks: must be provably inside.
fn surely_in_range(k: &[Value], low: Option<&[Value]>, high: Option<&[Value]>) -> bool {
    low.is_none_or(|l| matches!(cmp_key(k, l), Some(Ordering::Greater | Ordering::Equal)))
        && high.is_none_or(|h| matches!(cmp_key(k, h), Some(Ordering::Less | Ordering::Equal)))
}

fn maybe_equal_key(a: &[Value], b: &[Value]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| cmp_value(x, y).is_none_or(|o| o == Ordering::Equal))
}

/// Lexicographic order of composite keys; None when a component pair
/// cannot be ordered.
pub fn cmp_key(a: &[Value], b: &[Value]) -> Option<Ordering> {
    for (x, y) in a.iter().zip(b) {
        match cmp_value(x, y)? {
            Ordering::Equal => continue,
            o => return Some(o),
        }
    }
    Some(a.len().cmp(&b.len()))
}

/// Order of two values of one comparable kind: exact int/decimal numbers,
/// strings and bytes by bytes, booleans. Everything else is incomparable.
pub fn cmp_value(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Int(_) | Value::Dec(_), Value::Int(_) | Value::Dec(_)) => geo_contracts::value::compare_numeric(a, b),
        (Value::Str(x), Value::Str(y)) => Some(x.as_bytes().cmp(y.as_bytes())),
        (Value::Bytes(x), Value::Bytes(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

/// Canonical text of an alternative's identity-relevant content, used to
/// check that a re-offered alternative is the same transition.
pub fn same_alternative(a: &Alternative, b: &Alternative) -> bool {
    a.encode() == b.encode()
}
