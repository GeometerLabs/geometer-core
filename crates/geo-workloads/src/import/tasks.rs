//! Declared agent tasks (`.geometer/tasks.toml`) -> process nodes, and
//! generated variants typed by the tool contracts the task's input
//! addresses. An object in the input whose keys include a tool operation's
//! intent-key fields is a tool call request: fields naming an existing
//! entity keep their fixture value (a valid fixture state), request-like
//! identity fields get fresh values (a new logical intent per trial), and an
//! amount governed by an approval threshold is generated just below and just
//! above it. Approval fields are never generated: an approval is issued by
//! an approval authority (see composition).

use super::*;

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: String,
    /// The agent's service.
    pub agent: String,
    /// Command template run in the agent's container; `{input}` becomes the
    /// shell-quoted input JSON.
    pub run: String,
    pub input: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskFile {
    #[serde(default)]
    task: Vec<Task>,
    /// `[[scenario]]` tables belong to `geo explore` (tasks run together under
    /// a controlled schedule); a workload recipe is built from tasks alone, so
    /// they are accepted and ignored here.
    #[serde(default)]
    #[allow(dead_code)]
    scenario: Vec<toml::Value>,
}

pub const TASKS: &str = ".geometer/tasks.toml";

pub fn parse(text: &str) -> Result<Vec<Task>> {
    let f: TaskFile = toml::from_str(text).context("parsing .geometer/tasks.toml")?;
    for t in &f.task {
        serde_json::from_str::<J>(&t.input).with_context(|| format!("task {}: input is not JSON", t.id))?;
    }
    Ok(f.task)
}

/// The process node that runs a task with a literal input.
pub fn node(t: &Task, node_id: &str) -> Result<ActionNode> {
    let input: J = serde_json::from_str(&t.input)?;
    let mut n = new_node(node_id, &t.agent, Boundary::Process, &format!("{}:{}", t.agent, t.run));
    n.source = Some(WorkloadSource::Task);
    n.inputs.insert("input".into(), Binding::Literal { value: value(&input) });
    Ok(n)
}

pub fn recipe_of(t: &Task) -> Result<WorkloadRecipe> {
    let n = node(t, "run")?;
    let g = ActionGraph {
        id: id(&format!("task.{}", t.id))?,
        actors: vec![actor(&t.agent, None)],
        slots: vec![],
        nodes: vec![n],
    };
    Ok(recipe(&format!("task.{}", t.id), g, vec![WorkloadSource::Task], vec![], BTreeMap::new(), vec![]))
}

/// Tool call requests in a task input: (JSON path, contract).
fn calls<'a>(
    input: &J,
    contracts: &'a [ToolContract],
    path: &mut Vec<String>,
    out: &mut Vec<(Vec<String>, &'a ToolContract)>,
) {
    match input {
        J::Object(m) => {
            if let Some(c) = contracts.iter().find(|c| {
                c.effect_class == EffectClass::Effect
                    && matches!(&c.intent_key, IntentKey::Fields { names } if !names.is_empty() && names.iter().all(|n| m.contains_key(n)))
            }) {
                out.push((path.clone(), c));
            }
            for (k, v) in m {
                path.push(k.clone());
                calls(v, contracts, path, out);
                path.pop();
            }
        }
        J::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                path.push(i.to_string());
                calls(v, contracts, path, out);
                path.pop();
            }
        }
        _ => {}
    }
}

/// Generated variants of a task (possibly none), each a recipe with facts
/// saying which contract typed which field.
pub fn generate(t: &Task, contracts: &[ToolContract], rules: &[RuleVersion]) -> Result<Vec<WorkloadRecipe>> {
    let input: J = serde_json::from_str(&t.input)?;
    let mut found = vec![];
    calls(&input, contracts, &mut vec![], &mut found);
    if found.is_empty() {
        return Ok(vec![]);
    }
    let mut picks: Vec<Option<&str>> = vec![None];
    let mut evidence = vec![];
    let mut base = node(t, "run")?;
    let mut slots = vec![];
    let mut params = BTreeMap::new();
    let mut amount_paths = vec![];
    for (path, c) in &found {
        let at = |f: &str| format!("input.{}{}{f}", path.join("."), if path.is_empty() { "" } else { "." });
        let IntentKey::Fields { names } = &c.intent_key else { continue };
        let obj = crate::lookup(&input, path).and_then(|o| o.as_object()).cloned().unwrap_or_default();
        for f in names {
            if f.ends_with("request") || f.ends_with("request_id") || f.ends_with("key") {
                base.inputs.insert(
                    at(f),
                    Binding::Generated {
                        generator: id("fresh")?,
                        params: [("prefix".to_string(), Value::str(f.replace('_', "-")))].into(),
                    },
                );
                evidence.push(fact(
                    "generated",
                    format!("{}.{} {f}: fresh per trial (new logical intent)", c.tool, c.operation),
                    TASKS,
                    None,
                    Confidence::Certain,
                ));
            } else if let Some(kind) = param_entity("", f) {
                let sid = kind.to_string();
                if !slots.iter().any(|s: &Slot| s.id.as_str() == sid) {
                    slots.push(slot(&sid, &format!("entity:{kind}")));
                }
                if let Some(v) = obj.get(f) {
                    params.insert(sid.clone(), value(v));
                }
                base.inputs.insert(at(f), Binding::Slot { slot: id(&sid)? });
            }
        }
        for r in rules {
            if let RuleBody::CallBoundApproval { tool, operation, amount_field, threshold, approval_field } =
                &r.meaning.body
                && tool == &c.tool
                && operation == &c.operation
                && obj.contains_key(amount_field)
            {
                let (Value::Dec(th) | Value::Int(th) | Value::Str(th)) = threshold else { continue };
                amount_paths.push((at(amount_field), th.clone()));
                base.inputs.remove(&at(approval_field));
                evidence.push(fact(
                    "generated",
                    format!("{}.{} {amount_field}: around {th} (rule {})", c.tool, c.operation, r.id),
                    TASKS,
                    None,
                    Confidence::Certain,
                ));
                if picks.len() == 1 {
                    picks = vec![Some("below"), Some("above")];
                }
            }
        }
    }
    let mut out = vec![];
    for pick in picks {
        let mut n = base.clone();
        for (p, th) in &amount_paths {
            n.inputs.insert(
                p.clone(),
                Binding::Generated {
                    generator: id("decimal_boundary")?,
                    params: [
                        ("threshold".to_string(), Value::Dec(th.clone())),
                        ("pick".to_string(), Value::str(pick.unwrap_or("below"))),
                    ]
                    .into(),
                },
            );
        }
        let rid = match pick {
            Some(p) => format!("task.{}.gen-{p}", t.id),
            None => format!("task.{}.gen", t.id),
        };
        let g =
            ActionGraph { id: id(&rid)?, actors: vec![actor(&t.agent, None)], slots: slots.clone(), nodes: vec![n] };
        out.push(recipe(&rid, g, vec![WorkloadSource::Task], evidence.clone(), params.clone(), vec![]));
    }
    Ok(out)
}

/// Customer/agent approval (R5): for each tool call governed by an approval
/// threshold, a workflow where an approver (a distinct, authenticated
/// principal) approves the exact call first, and the agent then makes that
/// call above the threshold carrying the approval. The approval is bound to
/// the call's arguments by the approval authority, never fabricated here.
pub fn approved(
    t: &Task,
    contracts: &[ToolContract],
    rules: &[RuleVersion],
    approver: &Actor,
) -> Result<Vec<WorkloadRecipe>> {
    let input: J = serde_json::from_str(&t.input)?;
    let mut found = vec![];
    calls(&input, contracts, &mut vec![], &mut found);
    let Some(above) = generate(t, contracts, rules)?.into_iter().find(|r| r.id.as_str().ends_with(".gen-above")) else {
        return Ok(vec![]);
    };
    let mut out = vec![];
    for (path, c) in &found {
        let Some((amount_field, approval_field)) = rules.iter().find_map(|r| match &r.meaning.body {
            RuleBody::CallBoundApproval { tool, operation, amount_field, approval_field, .. }
                if tool == &c.tool && operation == &c.operation =>
            {
                Some((amount_field.clone(), approval_field.clone()))
            }
            _ => None,
        }) else {
            continue;
        };
        let prefix = format!("input.{}", path.join("."));
        let agent = above.graph.nodes[0].clone();
        let obj = crate::lookup(&input, path).cloned().unwrap_or(J::Null);
        let mut call = obj.clone();
        if let Some(m) = call.as_object_mut() {
            m.remove(&approval_field);
        }
        let mut ap =
            new_node("approve", approver.id.as_str(), Boundary::Custom, &format!("approve:{}.{}", c.tool, c.operation));
        ap.source = Some(WorkloadSource::Task);
        ap.expect = Some(Expectation::Write);
        ap.inputs.insert("call".into(), Binding::Literal { value: value(&call) });
        let mut run = agent.clone();
        for (k, b) in &agent.inputs {
            if let Some(f) = k.strip_prefix(&format!("{prefix}.")) {
                ap.inputs.insert(format!("call.{f}"), b.clone());
                run.inputs.remove(k);
            }
        }
        if !ap.inputs.contains_key(&format!("call.{amount_field}")) {
            continue;
        }
        run.inputs.insert(prefix.clone(), Binding::Output { node: ap.id.clone(), path: vec!["call".into()] });
        run.inputs.insert(
            format!("{prefix}.{approval_field}"),
            Binding::Output { node: ap.id.clone(), path: vec!["approval".into()] },
        );
        let rid = format!("task.{}.approved", t.id);
        let mut ev = above.evidence.clone();
        ev.push(fact(
            "approval",
            format!("{} approves the exact {}.{} call before the agent makes it", approver.id, c.tool, c.operation),
            TASKS,
            None,
            Confidence::Certain,
        ));
        let g = ActionGraph {
            id: id(&rid)?,
            actors: vec![approver.clone(), actor(&t.agent, None)],
            slots: above.graph.slots.clone(),
            nodes: vec![ap, run],
        };
        out.push(recipe(&rid, g, vec![WorkloadSource::Task], ev, above.parameters.clone(), vec![]));
        break;
    }
    Ok(out)
}
