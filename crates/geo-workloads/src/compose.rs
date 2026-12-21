//! Composition (architecture §8): different workflows, or copies of one, in
//! one graph. Every part keeps its own ids under a `<workflow>/` prefix;
//! state is shared only through explicit links:
//!
//! - `Share`: several workflows' input slots become one slot (the same
//!   entity or shared resource). Members must have the same type.
//! - `Produce`: consumer slots take a producer node's typed output, which
//!   preserves producer/consumer dependencies across workflows.
//! - `SameActor`: actors that are one principal across workflows.
//!
//! Nothing is shared by name: two slots both called `id` in different
//! workflows stay distinct unless a link says otherwise, and a workflow with
//! two slots of one entity kind is never collapsed onto a single entity.

use crate::*;

pub struct Part<'a> {
    pub workflow: &'a str,
    pub recipe: &'a WorkloadRecipe,
}

#[derive(Clone, Debug)]
pub enum Link {
    Share { slot: String, members: Vec<(String, String)> },
    Produce { workflow: String, node: String, output: String, to: Vec<(String, String)> },
    SameActor { actor: String, members: Vec<(String, String)> },
}

fn pre(wf: &str, x: &Id) -> Result<Id> {
    id(&format!("{wf}/{x}"))
}

/// Credential slots (`cred/...`) name a declared principal's credential and
/// are the same in every workflow; other slots belong to their workflow.
fn pre_slot(wf: &str, x: &Id) -> Result<Id> {
    if x.as_str().starts_with("cred/") { Ok(x.clone()) } else { pre(wf, x) }
}

fn slot_ty<'a>(parts: &'a [Part], wf: &str, slot: &str) -> Result<&'a str> {
    let p = parts.iter().find(|p| p.workflow == wf).with_context(|| format!("no workflow {wf}"))?;
    p.recipe
        .graph
        .slots
        .iter()
        .find(|s| s.id.as_str() == slot)
        .map(|s| s.ty.as_str())
        .with_context(|| format!("{wf}: no slot {slot}"))
}

pub fn compose(id_: &str, parts: &[Part], links: &[Link]) -> Result<WorkloadRecipe> {
    let mut seen = BTreeSet::new();
    for p in parts {
        if !seen.insert(p.workflow) {
            bail!("workflow {} appears twice", p.workflow);
        }
        let problems = validate(&p.recipe.graph);
        if !problems.is_empty() {
            bail!("{}: {}", p.workflow, problems.join("; "));
        }
    }
    // (workflow, slot) -> replacement binding; (workflow, actor) -> actor id.
    let mut slot_to: BTreeMap<(String, String), Binding> = BTreeMap::new();
    let mut actor_to: BTreeMap<(String, String), Id> = BTreeMap::new();
    let mut shared_slots: Vec<Slot> = vec![];
    let mut params: BTreeMap<String, Value> = BTreeMap::new();
    for l in links {
        match l {
            Link::Share { slot, members } => {
                let tys: BTreeSet<&str> = members.iter().map(|(w, s)| slot_ty(parts, w, s)).collect::<Result<_>>()?;
                if tys.len() != 1 {
                    bail!("share {slot}: members have different types {tys:?}");
                }
                let sid = id(slot)?;
                shared_slots.push(Slot { id: sid.clone(), ty: tys.into_iter().next().unwrap().into() });
                // The first member's default becomes the shared default.
                if let Some(v) = members
                    .iter()
                    .find_map(|(w, s)| parts.iter().find(|p| p.workflow == w)?.recipe.parameters.get(s).cloned())
                {
                    params.insert(slot.clone(), v);
                }
                for m in members {
                    if slot_to.insert(m.clone(), Binding::Slot { slot: sid.clone() }).is_some() {
                        bail!("{}/{} is linked twice", m.0, m.1);
                    }
                }
            }
            Link::Produce { workflow, node, output, to } => {
                let p =
                    parts.iter().find(|p| p.workflow == workflow).with_context(|| format!("no workflow {workflow}"))?;
                let n = crate::node(&p.recipe.graph, node).with_context(|| format!("{workflow}: no node {node}"))?;
                let produced =
                    n.outputs.get(output).with_context(|| format!("{workflow}/{node} declares no output {output}"))?;
                let pty = slot_ty(parts, workflow, produced.as_str())?;
                for m in to {
                    let cty = slot_ty(parts, &m.0, &m.1)?;
                    if cty != pty {
                        bail!("{}/{} ({cty}) cannot take {workflow}/{node}.{output} ({pty})", m.0, m.1);
                    }
                    let b = Binding::Output {
                        node: pre(workflow, &n.id)?,
                        path: output.split('.').map(str::to_string).collect(),
                    };
                    if slot_to.insert(m.clone(), b).is_some() {
                        bail!("{}/{} is linked twice", m.0, m.1);
                    }
                }
            }
            Link::SameActor { actor, members } => {
                let aid = id(actor)?;
                for m in members {
                    actor_to.insert(m.clone(), aid.clone());
                }
            }
        }
    }
    let mut g = ActionGraph { id: id(id_)?, actors: vec![], slots: shared_slots, nodes: vec![] };
    let mut sources = BTreeSet::new();
    let (mut evidence, mut gaps) = (vec![], vec![]);
    for p in parts {
        let wf = p.workflow;
        let r = p.recipe;
        sources.extend(r.sources.iter().copied());
        for a in &r.graph.actors {
            match actor_to.get(&(wf.to_string(), a.id.to_string())) {
                Some(shared) => {
                    if !g.actors.iter().any(|x| &x.id == shared) {
                        g.actors.push(Actor { id: shared.clone(), ..a.clone() });
                    }
                }
                None => g.actors.push(Actor { id: pre(wf, &a.id)?, ..a.clone() }),
            }
        }
        for s in &r.graph.slots {
            if !slot_to.contains_key(&(wf.to_string(), s.id.to_string())) {
                let sid = pre_slot(wf, &s.id)?;
                if g.slots.iter().any(|x| x.id == sid) {
                    continue;
                }
                if let Some(v) = r.parameters.get(s.id.as_str()) {
                    params.insert(sid.to_string(), v.clone());
                }
                g.slots.push(Slot { id: sid, ty: s.ty.clone() });
            }
        }
        let map_b = |b: &Binding| -> Result<Binding> {
            Ok(match b {
                Binding::Slot { slot } => match slot_to.get(&(wf.to_string(), slot.to_string())) {
                    Some(x) => x.clone(),
                    None => Binding::Slot { slot: pre_slot(wf, slot)? },
                },
                Binding::Output { node, path } => Binding::Output { node: pre(wf, node)?, path: path.clone() },
                other => other.clone(),
            })
        };
        for n in &r.graph.nodes {
            let mut m = n.clone();
            m.id = pre(wf, &n.id)?;
            m.actor = actor_to.get(&(wf.to_string(), n.actor.to_string())).cloned().unwrap_or(pre(wf, &n.actor)?);
            m.inputs = n.inputs.iter().map(|(k, b)| Ok((k.clone(), map_b(b)?))).collect::<Result<_>>()?;
            m.outputs = n
                .outputs
                .iter()
                .map(|(k, s)| {
                    Ok((
                        k.clone(),
                        slot_to
                            .get(&(wf.to_string(), s.to_string()))
                            .and_then(|b| match b {
                                Binding::Slot { slot } => Some(slot.clone()),
                                _ => None,
                            })
                            .map_or_else(|| pre(wf, s), Ok)?,
                    ))
                })
                .collect::<Result<_>>()?;
            m.after = n.after.iter().map(|a| pre(wf, a)).collect::<Result<_>>()?;
            m.retry_of = n.retry_of.as_ref().map(|a| pre(wf, a)).transpose()?;
            if let Some(c) = &mut m.completion {
                c.matches = c.matches.iter().map(|(k, b)| Ok((k.clone(), map_b(b)?))).collect::<Result<_>>()?;
            }
            m.workflow = Some(id(wf)?);
            g.nodes.push(m);
        }
        evidence.extend(r.evidence.iter().cloned());
        for x in &r.gaps {
            gaps.push(Gap { subject: format!("{wf}: {}", x.subject), ..x.clone() });
        }
    }
    let problems = validate(&g);
    if !problems.is_empty() {
        bail!("composed graph is invalid: {}", problems.join("; "));
    }
    sources.insert(WorkloadSource::Composed);
    let mut out = recipe(id_, g, sources.into_iter().collect(), evidence, params, gaps);
    out.replayable = out.replayable && parts.iter().all(|p| p.recipe.replayable);
    Ok(out)
}

/// Entity slots a recipe consumes (inputs not produced by its own nodes)
/// and produces (typed outputs), by entity kind.
/// Consumed slots by entity kind, and (node, output) productions by kind.
pub type EntitySlots = (BTreeMap<String, Vec<String>>, BTreeMap<String, Vec<(String, String)>>);

pub fn entity_slots(r: &WorkloadRecipe) -> EntitySlots {
    let produced_slots: BTreeSet<&Id> = r.graph.nodes.iter().flat_map(|n| n.outputs.values()).collect();
    let mut consumes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut produces: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for s in &r.graph.slots {
        let Some(k) = entity_kind(&s.ty) else { continue };
        if produced_slots.contains(&s.id) {
            for n in &r.graph.nodes {
                for (out, sid) in &n.outputs {
                    if sid == &s.id {
                        produces.entry(k.into()).or_default().push((n.id.to_string(), out.clone()));
                    }
                }
            }
        } else if r
            .graph
            .nodes
            .iter()
            .any(|n| n.inputs.values().any(|b| matches!(b, Binding::Slot { slot } if slot == &s.id)))
        {
            consumes.entry(k.into()).or_default().push(s.id.to_string());
        }
    }
    (consumes, produces)
}

/// Links that make the parts contend on shared entities, in part order: a
/// consumer of an entity kind takes the output of the nearest earlier part
/// that produces it (its last production, so a wrong binding to an earlier
/// entity is visible); consumers with no earlier producer share one slot. A
/// part with several slots of a kind is not collapsed onto one entity: the
/// ambiguity is returned as a note and that kind is left unlinked there.
pub fn contention_links(parts: &[Part]) -> (Vec<Link>, Vec<String>) {
    let mut produced: BTreeMap<String, (String, String, String)> = BTreeMap::new();
    let mut unproduced: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut by_producer: BTreeMap<(String, String, String), Vec<(String, String)>> = BTreeMap::new();
    let mut notes = vec![];
    for p in parts {
        let (c, pr) = entity_slots(p.recipe);
        for (k, slots) in c {
            if slots.len() != 1 {
                notes.push(format!(
                    "{}: {} slots of entity {k} ({}); not linked",
                    p.workflow,
                    slots.len(),
                    slots.join(", ")
                ));
                continue;
            }
            let member = (p.workflow.to_string(), slots[0].clone());
            match produced.get(&k) {
                Some(src) => by_producer.entry(src.clone()).or_default().push(member),
                None => unproduced.entry(k).or_default().push(member),
            }
        }
        for (k, outs) in pr {
            let (n, o) = outs.last().unwrap().clone();
            if let Some((w, _, _)) = produced.get(&k) {
                notes.push(format!(
                    "entity {k}: {} produces it after {w}; later consumers take {}'s",
                    p.workflow, p.workflow
                ));
            }
            produced.insert(k, (p.workflow.to_string(), n, o));
        }
    }
    let mut links: Vec<Link> = by_producer
        .into_iter()
        .map(|((workflow, node, output), to)| Link::Produce { workflow, node, output, to })
        .collect();
    for (k, cs) in unproduced {
        if cs.len() > 1 {
            links.push(Link::Share { slot: format!("shared-{k}"), members: cs });
        }
    }
    (links, notes)
}

/// The recipe as a consumer of the entities its own producer nodes create:
/// those producers are removed and what consumed their outputs reads an
/// input slot of the entity instead (to be linked by composition, or given a
/// fixture value).
pub fn as_consumer(r: &WorkloadRecipe) -> WorkloadRecipe {
    let mut out = r.clone();
    let producers: Vec<ActionNode> = r
        .graph
        .nodes
        .iter()
        .filter(|n| {
            !n.outputs.is_empty()
                && n.outputs.values().all(|s| r.graph.slots.iter().any(|x| &x.id == s && entity_kind(&x.ty).is_some()))
                && r.graph.nodes.iter().any(|m| m.id != n.id && deps(m).contains(&n.id))
        })
        .cloned()
        .collect();
    let slot_of = |node: &Id, path: &[String]| -> Option<Id> {
        let p = producers.iter().find(|p| &p.id == node)?;
        p.outputs.get(&path.join(".")).cloned()
    };
    out.graph.nodes.retain(|n| !producers.iter().any(|p| p.id == n.id));
    for n in &mut out.graph.nodes {
        let fix = |b: &mut Binding| {
            if let Binding::Output { node, path } = b
                && let Some(s) = slot_of(node, path)
            {
                *b = Binding::Slot { slot: s };
            }
        };
        n.inputs.values_mut().for_each(fix);
        if let Some(c) = &mut n.completion {
            c.matches.values_mut().for_each(fix);
        }
        n.after.retain(|a| !producers.iter().any(|p| &p.id == a));
    }
    out.graph.actors.retain(|a| out.graph.nodes.iter().any(|n| n.actor == a.id));
    out
}

/// A retry of `node` right after it, with the same inputs (the same
/// logical intent): expected to be an idempotent no-op where the operation
/// carries an idempotency key or natural key, otherwise left unknown.
pub fn with_retry(r: &WorkloadRecipe, node: &str, expect: Expectation) -> Result<WorkloadRecipe> {
    let n = crate::node(&r.graph, node).with_context(|| format!("no node {node}"))?.clone();
    let mut m = n.clone();
    m.id = id(&format!("{node}.retry"))?;
    m.after = vec![n.id.clone()];
    m.retry_of = Some(n.id.clone());
    m.outputs = BTreeMap::new();
    m.expect = Some(expect);
    m.completion = None;
    let mut out = r.clone();
    out.graph.nodes.push(m);
    Ok(out)
}
