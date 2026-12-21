//! Effect resolution over observations: what actually committed.
//!
//! A statement observation's own phase is only final outside a transaction.
//! Inside one, the transaction's terminal observation decides; statements
//! listed by a `rollback_to_savepoint` observation are aborted regardless of
//! the outer outcome; a committed write that changed zero rows is a no-op.
//! Observer observations never count.

use geo_contracts::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Committed,
    Aborted,
    Unknown,
    NoOp,
    /// A read, or a statement that failed.
    NotAnEffect,
}

#[derive(Debug, Clone)]
pub struct Effect {
    pub obs: Observation,
    pub status: Status,
    /// Operation verb and table, e.g. ("update", "stock").
    pub verb: String,
    pub table: Option<String>,
    /// `<service>.<table>` when known.
    pub ns: Option<String>,
    pub where_: BTreeMap<String, Value>,
    pub set: BTreeMap<String, Value>,
    /// Entity identified from introspected keys (exact), if any.
    pub entity: Option<EntityRef>,
    /// How an unknown outcome was later resolved by independent evidence.
    pub resolved_by: Option<String>,
}

fn map_of(o: &Observation, k: &str) -> BTreeMap<String, Value> {
    match o.values.get(k) {
        Some(Value::Map(m)) => m.clone(),
        _ => BTreeMap::new(),
    }
}

fn str_list(o: &Observation, k: &str) -> Vec<String> {
    match o.values.get(k) {
        Some(Value::List(v)) => {
            v.iter().filter_map(|x| if let Value::Str(s) = x { Some(s.clone()) } else { None }).collect()
        }
        _ => vec![],
    }
}

/// Keys per ns: list of (kind "primary"/"unique", columns).
pub type Keys = BTreeMap<String, Vec<(String, Vec<String>)>>;

/// Resolve every non-observer SQL statement observation to an effect status.
pub fn resolve(obs: &[Observation], keys: &Keys) -> Vec<Effect> {
    let mut txn_end: BTreeMap<String, Phase> = BTreeMap::new();
    let mut undone: BTreeSet<String> = BTreeSet::new();
    for o in obs.iter().filter(|o| !o.observer) {
        match o.op.name.as_str() {
            "commit" | "rollback" => {
                if let Some(t) = &o.txn {
                    txn_end.insert(t.to_string(), o.phase);
                }
            }
            "rollback_to_savepoint" => undone.extend(str_list(o, "statements")),
            _ => {}
        }
    }
    let mut out = vec![];
    for o in obs.iter().filter(|o| !o.observer && o.op.boundary == Boundary::Sql) {
        if matches!(
            o.op.name.as_str(),
            "commit" | "rollback" | "rollback_to_savepoint" | "begin" | "savepoint" | "release"
        ) {
            continue;
        }
        let (verb, table) = match o.op.name.split_once(':') {
            Some((v, t)) => (v.to_string(), Some(t.to_string())),
            None => (o.op.name.clone(), None),
        };
        let write = matches!(verb.as_str(), "insert" | "update" | "delete");
        let failed = o.values.contains_key("error_code");
        let mut status = if !write || failed {
            Status::NotAnEffect
        } else if undone.contains(o.id.as_str()) {
            Status::Aborted
        } else {
            match (&o.txn, o.phase) {
                (_, Phase::Aborted | Phase::Cancelled) => Status::Aborted,
                (_, Phase::UnknownOutcome) => Status::Unknown,
                (Some(t), Phase::Completed | Phase::Committed) => match txn_end.get(t.as_str()) {
                    Some(Phase::Committed) => Status::Committed,
                    Some(Phase::Aborted) => Status::Aborted,
                    // No terminal evidence (or unknown commit outcome).
                    _ => Status::Unknown,
                },
                (None, Phase::Committed) => Status::Committed,
                // Initiated/dispatched without a completion: outcome unseen.
                _ => Status::Unknown,
            }
        };
        if status == Status::Committed && o.values.get("rows_affected").and_then(Value::as_i128) == Some(0) {
            status = Status::NoOp;
        }
        let ns = o.footprints.first().map(|f| f.ns.clone()).or_else(|| table.clone());
        let where_ = map_of(o, "where");
        let set = map_of(o, "set");
        let entity = entity_of(ns.as_deref(), table.as_deref(), &verb, &where_, &set, keys);
        out.push(Effect { obs: o.clone(), status, verb, table, ns, where_, set, entity, resolved_by: None });
    }
    out
}

/// An exact entity when the statement's equality terms (or an insert's
/// values) cover a primary or unique key. Nothing is guessed otherwise.
pub fn entity_of(
    ns: Option<&str>,
    table: Option<&str>,
    verb: &str,
    where_: &BTreeMap<String, Value>,
    set: &BTreeMap<String, Value>,
    keys: &Keys,
) -> Option<EntityRef> {
    let (ns, table) = (ns?, table?);
    let source = if verb == "insert" { set } else { where_ };
    let mut ks = keys.get(ns)?.clone();
    // Prefer the primary key, then unique keys.
    ks.sort_by_key(|(k, _)| k != "primary");
    for (_, cols) in ks {
        let vals: Option<Vec<Value>> =
            cols.iter().map(|c| source.get(c).filter(|v| !matches!(v, Value::Absent)).cloned()).collect();
        if let Some(key) = vals {
            let service = ns.split('.').next().unwrap_or(ns);
            return Some(EntityRef { ns: service.into(), kind: table.into(), key, tenant: None });
        }
    }
    None
}

/// Key of an entity for grouping.
pub fn entity_key(e: &EntityRef) -> String {
    format!("{}/{}/{}", e.ns, e.kind, String::from_utf8_lossy(&Canon::encode(&Value::List(e.key.clone()))))
}

fn row_matches(row: &BTreeMap<String, Value>, vals: &BTreeMap<String, Value>) -> bool {
    vals.iter().filter(|(_, v)| !matches!(v, Value::Absent)).all(|(k, v)| row.get(k) == Some(v))
}

/// Resolve unknown outcomes (Q10) from observer state taken at quiescence:
/// an inserted row that appears in the final state (and not in the
/// baseline) beyond what known inserts explain means the insert committed;
/// none at all means it did not; an update whose entity was written by
/// nothing else and whose final values are its SET values committed, and
/// one whose entity still has its baseline values did not. A transaction is
/// atomic: one resolved statement resolves all statements of its
/// transaction. Anything else stays unknown.
pub fn reconcile(effects: &mut [Effect], snaps: &[StateSnapshot]) -> Vec<String> {
    let state = |ns: &str, m: &str| snaps.iter().find(|s| s.ns == ns && s.moment == m).map(|s| &s.rows);
    let mut resolved: BTreeMap<usize, (Status, String)> = BTreeMap::new();
    for (i, e) in effects.iter().enumerate().filter(|(_, e)| e.status == Status::Unknown) {
        let Some(ns) = e.ns.as_deref() else { continue };
        let (Some(base), Some(fin)) = (state(ns, "baseline"), state(ns, "final")) else { continue };
        let others: Vec<&Effect> = effects
            .iter()
            .filter(|x| {
                x.obs.id != e.obs.id
                    && x.ns.as_deref() == Some(ns)
                    && x.status != Status::NotAnEffect
                    && x.status != Status::Aborted
            })
            .collect();
        match e.verb.as_str() {
            "insert" if !e.set.is_empty() => {
                if others.iter().any(|x| x.verb != "insert") {
                    continue;
                }
                let new_rows = fin.iter().filter(|r| !base.contains(r) && row_matches(r, &e.set)).count();
                let explained =
                    others.iter().filter(|x| x.status == Status::Committed && row_matches(&x.set, &e.set)).count();
                let maybe =
                    others.iter().filter(|x| x.status == Status::Unknown && row_matches(&x.set, &e.set)).count();
                if new_rows > explained + maybe + 1 {
                    continue; // more rows than any account explains: not ours to decide
                }
                if new_rows == explained {
                    resolved.insert(
                        i,
                        (Status::Aborted, format!("no unexplained {ns} row with its values in the final state")),
                    );
                } else if maybe == 0 {
                    resolved.insert(i, (Status::Committed, format!("its row is present in the final state of {ns}")));
                }
            }
            "update" => {
                let Some(ent) = &e.entity else { continue };
                if e.set.is_empty() || e.set.values().any(|v| matches!(v, Value::Absent)) {
                    continue;
                }
                if others.iter().any(|x| x.entity.as_ref() == Some(ent) || x.entity.is_none()) {
                    continue;
                }
                let key_of = |r: &BTreeMap<String, Value>| e.where_.iter().all(|(k, v)| r.get(k) == Some(v));
                let (Some(b), Some(f)) = (base.iter().find(|r| key_of(r)), fin.iter().find(|r| key_of(r))) else {
                    continue;
                };
                if row_matches(f, &e.set) && !row_matches(b, &e.set) {
                    resolved.insert(i, (Status::Committed, format!("final state of {ns} carries its SET values")));
                } else if b == f {
                    resolved.insert(i, (Status::Aborted, format!("{ns} row unchanged from baseline")));
                }
            }
            _ => {}
        }
    }
    // Atomicity: propagate a resolution to the rest of the transaction,
    // unless its statements disagree.
    let mut by_txn: BTreeMap<String, BTreeSet<Status>> = BTreeMap::new();
    for (i, (st, _)) in &resolved {
        if let Some(t) = &effects[*i].obs.txn {
            by_txn.entry(t.to_string()).or_default().insert(*st);
        }
    }
    let mut notes = vec![];
    for (i, e) in effects.iter_mut().enumerate() {
        if e.status != Status::Unknown {
            continue;
        }
        let txn = e.obs.txn.as_ref().map(|t| t.to_string());
        let conflict = txn.as_ref().and_then(|t| by_txn.get(t)).is_some_and(|s| s.len() > 1);
        if conflict {
            notes.push(format!("{}: transaction evidence conflicts; left unknown", e.obs.id));
            continue;
        }
        if let Some((st, why)) = resolved.get(&i) {
            e.status = *st;
            e.resolved_by = Some(why.clone());
        } else if let Some(st) = txn.as_ref().and_then(|t| by_txn.get(t)).and_then(|s| s.iter().next()) {
            e.status = *st;
            e.resolved_by = Some("same transaction as a statement resolved by final state".into());
        } else {
            continue;
        }
        notes.push(format!("{}: unknown -> {:?} ({})", e.obs.id, e.status, e.resolved_by.as_deref().unwrap_or("")));
    }
    notes
}
