//! Workloads (architecture §8, plan R5). One typed ActionGraph for every
//! source: existing tests, API schemas, analyzable routes, supplied agent
//! conversations, declared agent tasks and promoted terminal sessions.
//! Inputs are typed slots bound to fixture values, generator values or prior
//! outputs; actors carry authenticated principals; nodes say what they are
//! expected to do (Q16) and, for asynchronous acknowledgments, which later
//! observation settles them.
//!
//! This crate is pure: importers read text, composition rewrites graphs,
//! the classifier and contention detector read observations. Execution
//! lives in the host.
//!
//! Operation naming for executable nodes:
//!   http    `<service>:<METHOD> <path template>`; inputs `path.<p>`,
//!           `query.<q>`, `header.<h>`, `body` / `body.<field>`
//!   process `<service>:<command template>`; `{input}` in the template is
//!           replaced by the shell-quoted JSON of input `input`
//!   custom  `approve:<tool>.<operation>`; input `call` (the exact call an
//!           approval authority approves), output `approval`

pub mod classify;
pub mod compose;
pub mod contention;
pub mod generate;
pub mod import;

use anyhow::{Context, Result, anyhow, bail};
use geo_contracts::*;
use serde_json::Value as J;
use std::collections::{BTreeMap, BTreeSet};

pub fn id(s: &str) -> Result<Id> {
    Id::new(s).map_err(|e| anyhow!("{s}: {e}"))
}

/// Canonical value to the plain JSON an application receives. Decimals stay
/// text (exact); maps and lists recurse.
pub fn plain(v: &Value) -> J {
    match v {
        Value::Null | Value::Absent => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Int(n) => n.parse::<i64>().map(J::from).unwrap_or_else(|_| J::String(n.clone())),
        Value::Dec(d) => J::String(d.clone()),
        Value::F64(bits) => serde_json::Number::from_f64(f64::from_bits(*bits)).map(J::Number).unwrap_or(J::Null),
        Value::Str(s) => J::String(s.clone()),
        Value::Bytes(b) => J::String(hex::encode(b)),
        Value::List(xs) => J::Array(xs.iter().map(plain).collect()),
        Value::Map(m) => J::Object(m.iter().map(|(k, v)| (k.clone(), plain(v))).collect()),
        Value::Ref { .. } => J::String(String::from_utf8_lossy(&v.encode()).into_owned()),
    }
}

/// Plain JSON to a canonical value (integers Int, decimals Dec, never float).
pub fn value(j: &J) -> Value {
    geo_contracts::json::parse(j.to_string().as_bytes()).map(|x| Value::from_plain_json(&x)).unwrap_or(Value::Null)
}

/// The nodes a node waits for: explicit ordering plus the producers of the
/// outputs it consumes.
pub fn deps(n: &ActionNode) -> BTreeSet<Id> {
    let mut d: BTreeSet<Id> = n.after.iter().cloned().collect();
    for b in n.inputs.values() {
        if let Binding::Output { node, .. } = b {
            d.insert(node.clone());
        }
    }
    if let Some(c) = &n.completion {
        for b in c.matches.values() {
            if let Binding::Output { node, .. } = b {
                d.insert(node.clone());
            }
        }
    }
    d
}

/// Structural problems: unknown actors, slots or nodes, duplicate ids,
/// cycles. An empty list means the graph can be scheduled.
pub fn validate(g: &ActionGraph) -> Vec<String> {
    let mut out = vec![];
    let actors: BTreeSet<&Id> = g.actors.iter().map(|a| &a.id).collect();
    let slots: BTreeSet<&Id> = g.slots.iter().map(|s| &s.id).collect();
    let mut nodes = BTreeSet::new();
    for n in &g.nodes {
        if !nodes.insert(&n.id) {
            out.push(format!("duplicate node {}", n.id));
        }
    }
    for n in &g.nodes {
        if !actors.contains(&n.actor) {
            out.push(format!("{}: unknown actor {}", n.id, n.actor));
        }
        for d in deps(n) {
            if !nodes.contains(&d) {
                out.push(format!("{}: depends on unknown node {d}", n.id));
            }
        }
        for (k, b) in &n.inputs {
            if let Binding::Slot { slot } = b
                && !slots.contains(slot)
            {
                out.push(format!("{}: input {k} names unknown slot {slot}", n.id));
            }
        }
        if let Some(r) = &n.retry_of
            && !nodes.contains(r)
        {
            out.push(format!("{}: retries unknown node {r}", n.id));
        }
    }
    if out.is_empty()
        && let Err(e) = waves(g)
    {
        out.push(e.to_string());
    }
    out
}

/// Dependency levels: every node of a wave may run concurrently once the
/// previous waves finished. Fails on a cycle.
pub fn waves(g: &ActionGraph) -> Result<Vec<Vec<Id>>> {
    let mut done: BTreeSet<Id> = BTreeSet::new();
    let mut out = vec![];
    while done.len() < g.nodes.len() {
        let wave: Vec<Id> = g
            .nodes
            .iter()
            .filter(|n| !done.contains(&n.id) && deps(n).iter().all(|d| done.contains(d)))
            .map(|n| n.id.clone())
            .collect();
        if wave.is_empty() {
            let rest: Vec<&str> = g.nodes.iter().filter(|n| !done.contains(&n.id)).map(|n| n.id.as_str()).collect();
            bail!("dependency cycle among {}", rest.join(", "));
        }
        done.extend(wave.iter().cloned());
        out.push(wave);
    }
    Ok(out)
}

pub fn node<'a>(g: &'a ActionGraph, id: &str) -> Option<&'a ActionNode> {
    g.nodes.iter().find(|n| n.id.as_str() == id)
}

/// A path into plain JSON (`["order_id"]`, `["refunds", "0", "amount"]`).
pub fn lookup<'a>(j: &'a J, path: &[String]) -> Option<&'a J> {
    path.iter().try_fold(j, |cur, k| match cur {
        J::Object(m) => m.get(k),
        J::Array(a) => k.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => None,
    })
}

/// What a binding needs at run time.
pub struct Resolver<'a> {
    /// Slot values (recipe parameters, possibly overridden).
    pub params: &'a BTreeMap<String, Value>,
    /// Outputs of finished nodes (their response bodies / results).
    pub outputs: &'a BTreeMap<Id, J>,
    /// Seed material for generators (e.g. the trial id), so generated values
    /// differ between trials but repeat for the same seed.
    pub seed: &'a str,
}

pub fn resolve_binding(b: &Binding, r: &Resolver, key: &str) -> Result<J> {
    Ok(match b {
        Binding::Literal { value } => plain(value),
        Binding::Slot { slot } => {
            plain(r.params.get(slot.as_str()).with_context(|| format!("slot {slot} has no value"))?)
        }
        Binding::Output { node, path } => {
            let out = r.outputs.get(node).with_context(|| format!("{node} produced no output"))?;
            lookup(out, path).cloned().with_context(|| format!("{node} produced no {}", path.join(".")))?
        }
        Binding::Generated { generator, params } => {
            plain(&generate::generate(generator.as_str(), params, &format!("{}/{key}", r.seed))?)
        }
    })
}

/// A node's concrete inputs, by input path. A retry generates the same
/// values as the node it retries (the same logical intent).
pub fn resolve(n: &ActionNode, r: &Resolver) -> Result<BTreeMap<String, J>> {
    let key = n.retry_of.as_ref().unwrap_or(&n.id);
    n.inputs.iter().map(|(k, b)| Ok((k.clone(), resolve_binding(b, r, &format!("{key}.{k}"))?))).collect()
}

/// Nested JSON from dotted input paths: `body.sku` + `query.qty` ->
/// `{"body":{"sku":..},"query":{"qty":..}}`; numeric segments index arrays.
pub fn assemble(inputs: &BTreeMap<String, J>) -> J {
    fn set(cur: &mut J, path: &[&str], v: J) {
        let Some((head, rest)) = path.split_first() else {
            *cur = v;
            return;
        };
        if let Ok(i) = head.parse::<usize>() {
            if !cur.is_array() {
                *cur = J::Array(vec![]);
            }
            let a = cur.as_array_mut().unwrap();
            while a.len() <= i {
                a.push(J::Null);
            }
            set(&mut a[i], rest, v);
        } else {
            if !cur.is_object() {
                *cur = J::Object(Default::default());
            }
            let m = cur.as_object_mut().unwrap();
            set(m.entry(head.to_string()).or_insert(J::Null), rest, v);
        }
    }
    let mut root = J::Object(Default::default());
    // Whole values first, so `body` then `body.x` refines instead of replacing.
    let mut keys: Vec<&String> = inputs.keys().collect();
    keys.sort_by_key(|k| k.matches('.').count());
    for k in keys {
        let parts: Vec<&str> = k.split('.').collect();
        set(&mut root, &parts, inputs[k].clone());
    }
    root
}

/// `<service>:<rest>` of an executable operation name.
pub fn split_op(op: &OperationRef) -> Option<(&str, &str)> {
    op.name.split_once(':')
}

/// The entity kind of a slot type (`entity:order` -> `order`).
pub fn entity_kind(ty: &str) -> Option<&str> {
    ty.strip_prefix("entity:")
}

pub fn fact(kind: &str, detail: impl Into<String>, path: &str, line: Option<u32>, confidence: Confidence) -> Fact {
    Fact {
        kind: kind.into(),
        detail: detail.into(),
        span: SourceSpan { path: path.into(), line },
        analyzer: "geo-workloads/1".into(),
        confidence,
    }
}

pub fn gap(
    n: usize,
    capability: Capability,
    subject: impl Into<String>,
    reason: impl Into<String>,
    human: bool,
) -> Gap {
    Gap {
        id: Id::new(format!("workload-gap-{n}")).unwrap(),
        capability,
        subject: subject.into(),
        reason: reason.into(),
        needs_human: human,
    }
}

/// A new node with the R5 fields defaulted.
pub fn new_node(id_: &str, actor: &str, boundary: Boundary, op: &str) -> ActionNode {
    ActionNode {
        id: Id::new(id_).unwrap_or_else(|_| Id::new("node").unwrap()),
        actor: Id::new(actor).unwrap_or_else(|_| Id::new("actor").unwrap()),
        stage: Stage::Action,
        op: OperationRef { boundary, name: op.into() },
        inputs: BTreeMap::new(),
        outputs: BTreeMap::new(),
        after: vec![],
        source: None,
        expect: None,
        completion: None,
        workflow: None,
        retry_of: None,
    }
}

pub fn actor(id_: &str, authority: Option<PrincipalContext>) -> Actor {
    Actor { id: Id::new(id_).unwrap(), principal: None, entities: vec![], authority }
}

pub fn slot(id_: &str, ty: &str) -> Slot {
    Slot { id: Id::new(id_).unwrap(), ty: ty.into() }
}

/// A recipe around a graph, with `replayable` false while any gap blocks it.
pub fn recipe(
    id_: &str,
    graph: ActionGraph,
    sources: Vec<WorkloadSource>,
    evidence: Vec<Fact>,
    parameters: BTreeMap<String, Value>,
    gaps: Vec<Gap>,
) -> WorkloadRecipe {
    let replayable = gaps.iter().all(|g| g.capability != Capability::Reproduce) && validate(&graph).is_empty();
    WorkloadRecipe { id: Id::new(id_).unwrap(), graph, sources, evidence, pins: None, parameters, gaps, replayable }
}
