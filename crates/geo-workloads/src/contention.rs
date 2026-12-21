//! Q14 contention evidence. Strict: two committed transactions of the same
//! store whose windows (first statement or BEGIN .. COMMIT, in the store
//! gateway's order) overlap, whose write footprints intersect on the same
//! namespace, and which belong to different workflows and actors.
//!
//! Footprints intersect when both are equality predicates that agree on a
//! shared column (real); an unknown footprint (e.g. an INSERT) or predicates
//! with no shared column only make contention possible. Nodes are known
//! only where the application carried the node id to the store (carrier);
//! without it transactions are not attributed and no contention is claimed.

use crate::classify::committed;
use crate::*;

#[derive(Clone, Debug)]
pub struct Who {
    pub node: Id,
    pub workflow: Id,
    pub actor: Id,
}

struct Txn<'a> {
    id: Id,
    first: u64,
    end: u64,
    writes: Vec<&'a Observation>,
    actions: BTreeSet<String>,
}

fn where_map(o: &Observation) -> Option<&BTreeMap<String, Value>> {
    match o.values.get("where") {
        Some(Value::Map(m)) if !m.is_empty() => Some(m),
        _ => None,
    }
}

/// Some(keys) when the writes certainly touch the same rows, None when they
/// certainly do not, Some(empty) when they may.
fn intersect(a: &Observation, b: &Observation) -> Option<Vec<String>> {
    let (fa, fb) = (a.footprints.first()?, b.footprints.first()?);
    if fa.ns != fb.ns {
        return None;
    }
    match (where_map(a), where_map(b)) {
        (Some(x), Some(y)) => {
            let shared: Vec<&String> = x.keys().filter(|k| y.contains_key(*k)).collect();
            if shared.is_empty() {
                return Some(vec![]);
            }
            if shared.iter().all(|k| x[*k] == y[*k]) {
                Some(shared.iter().map(|k| format!("{}={}", k, plain(&x[*k]))).collect())
            } else {
                None
            }
        }
        _ => Some(vec![]),
    }
}

/// `action` carriers name nodes; deferred work carries `<node>/deferred`.
pub fn node_of(action: &str) -> &str {
    action.split_once("/deferred").map_or(action, |(n, _)| n)
}

pub fn contention(all: &[Observation], who: &BTreeMap<String, Who>) -> Vec<Contention> {
    let mut txns: BTreeMap<(Id, String), Txn> = BTreeMap::new();
    for o in all.iter().filter(|o| !o.observer && o.op.boundary == Boundary::Sql) {
        let key = (o.source.clone(), o.txn.as_ref().map_or_else(|| format!("auto:{}", o.id), |t| t.to_string()));
        let t = txns.entry(key).or_insert_with(|| Txn {
            id: o.txn.clone().unwrap_or_else(|| o.id.clone()),
            first: o.seq,
            end: u64::MAX,
            writes: vec![],
            actions: BTreeSet::new(),
        });
        t.first = t.first.min(o.seq);
        if o.op.name == "commit" && o.phase == Phase::Committed {
            t.end = o.seq;
        }
        if o.txn.is_none() && o.phase == Phase::Committed {
            t.end = o.seq;
        }
        if ["insert:", "update:", "delete:"].iter().any(|p| o.op.name.starts_with(p))
            && committed(o, all)
            && o.values.get("rows_affected").and_then(|v| v.as_i128()) != Some(0)
        {
            t.writes.push(o);
        }
        if let Some(a) = &o.action {
            t.actions.insert(node_of(a.as_str()).to_string());
        }
    }
    let list: Vec<(&(Id, String), &Txn)> =
        txns.iter().filter(|(_, t)| t.end != u64::MAX && !t.writes.is_empty()).collect();
    let mut out: Vec<Contention> = vec![];
    for (i, (ka, a)) in list.iter().enumerate() {
        for (kb, b) in &list[i + 1..] {
            if ka.0 != kb.0 || !(a.first <= b.end && b.first <= a.end) {
                continue;
            }
            let wa: Vec<&Who> = a.actions.iter().filter_map(|x| who.get(x)).collect();
            let wb: Vec<&Who> = b.actions.iter().filter_map(|x| who.get(x)).collect();
            let (Some(x), Some(y)) = (wa.first(), wb.first()) else { continue };
            if x.workflow == y.workflow || x.actor == y.actor {
                continue;
            }
            for oa in &a.writes {
                for ob in &b.writes {
                    let Some(keys) = intersect(oa, ob) else { continue };
                    let strength =
                        if keys.is_empty() { ContentionStrength::Possible } else { ContentionStrength::Real };
                    let ns = oa.footprints[0].ns.clone();
                    if out.iter().any(|c| c.ns == ns && c.transactions == vec![a.id.clone(), b.id.clone()]) {
                        continue;
                    }
                    out.push(Contention {
                        ns,
                        keys,
                        transactions: vec![a.id.clone(), b.id.clone()],
                        nodes: vec![x.node.clone(), y.node.clone()],
                        workflows: vec![x.workflow.clone(), y.workflow.clone()],
                        actors: vec![x.actor.clone(), y.actor.clone()],
                        strength,
                        attribution: Attribution::Carrier,
                    });
                }
            }
        }
    }
    // Real before possible, then by namespace.
    out.sort_by(|a, b| {
        (a.strength != ContentionStrength::Real, &a.ns).cmp(&(b.strength != ContentionStrength::Real, &b.ns))
    });
    out
}
