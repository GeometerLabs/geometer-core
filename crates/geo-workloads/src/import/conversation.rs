//! Supplied agent conversations (OpenAI chat format) -> workloads. The
//! first user turn becomes the agent's task input; the assistant turns
//! become a model script the scripted stand-in answers with, so the tested
//! agent really executes the recorded tool calls against the tool world.
//!
//! Values that occur both in the user turn and in tool-call arguments are
//! parameters. Two recipes result, labelled differently:
//! - `verbatim`: the conversation exactly as supplied;
//! - `substituted`: parameters varied (fresh request identities, fixture
//!   entities) in the user turn and the scripted assistant turns alike. The
//!   model's answers are still the supplied ones with values replaced; a real
//!   model may answer a varied request differently, which only a recorded
//!   run of that model shows.

use super::*;

pub struct Imported {
    pub recipes: Vec<WorkloadRecipe>,
    pub facts: Vec<Fact>,
    pub gaps: Vec<Gap>,
}

/// `names`: model-visible function name -> (tool, operation).
pub fn import(
    text: &str,
    decl: &ConversationDecl,
    names: &BTreeMap<String, (Id, String)>,
    contracts: &[ToolContract],
    cfg: &Config,
) -> Result<Imported> {
    let doc: J = serde_json::from_str(text).with_context(|| format!("{}: not JSON", decl.file))?;
    let msgs = doc
        .get("messages")
        .and_then(|m| m.as_array())
        .cloned()
        .or_else(|| doc.as_array().cloned())
        .context("no messages")?;
    let user = msgs
        .iter()
        .find(|m| m["role"] == "user")
        .and_then(|m| m["content"].as_str())
        .with_context(|| format!("{}: no user turn", decl.file))?
        .to_string();
    let first_user = msgs.iter().position(|m| m["role"] == "user").unwrap();
    let turns: Vec<J> = msgs[first_user + 1..].iter().filter(|m| m["role"] == "assistant").cloned().collect();
    let stem = std::path::Path::new(&decl.file)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "conversation".into());
    let mut facts = vec![];
    let mut gaps = vec![];
    // Tool calls and their parameters.
    let mut vars: BTreeMap<String, (String, Binding)> = BTreeMap::new(); // literal -> (var name, varied binding)
    for t in &turns {
        for c in t["tool_calls"].as_array().into_iter().flatten() {
            let f = c["function"]["name"].as_str().unwrap_or("");
            let args: J =
                c["function"]["arguments"].as_str().and_then(|a| serde_json::from_str(a).ok()).unwrap_or(J::Null);
            let Some((tool, op)) = names.get(f) else {
                gaps.push(gap(
                    gaps.len() + 1,
                    Capability::Workloads,
                    format!("{}: {f}", decl.file),
                    format!("the conversation calls {f}, which no declared tool operation provides"),
                    true,
                ));
                continue;
            };
            facts.push(fact("conversation_call", format!("{f} -> {tool}.{op}"), &decl.file, None, Confidence::Certain));
            let contract = contracts.iter().find(|c| &c.tool == tool && &c.operation == op);
            for (k, v) in args.as_object().into_iter().flatten() {
                let Some(s) = v.as_str() else { continue };
                if s.len() < 2 || !user.contains(s) || vars.contains_key(s) {
                    continue;
                }
                let intent_field =
                    contract.is_some_and(|c| matches!(&c.intent_key, IntentKey::Fields { names } if names.contains(k)));
                let varied = if intent_field && (k.ends_with("request") || k.ends_with("request_id")) {
                    Binding::Generated {
                        generator: id("fresh")?,
                        params: [("prefix".to_string(), Value::str(k.replace('_', "-")))].into(),
                    }
                } else if let Some(kind) = param_entity("", k) {
                    match cfg.fixture(&kind) {
                        Some(v) => Binding::Literal { value: v },
                        None => Binding::Literal { value: Value::str(s) },
                    }
                } else {
                    Binding::Literal { value: Value::str(s) }
                };
                // One variable per distinct value: two calls with different
                // values of one argument (two refunds) must not share a name,
                // or the verbatim recipe would replay the last value twice.
                let taken = |n: &str| vars.values().any(|(v, _)| v == n);
                let name =
                    if taken(k) { (2..).map(|i| format!("{k}_{i}")).find(|n| !taken(n)).unwrap() } else { k.clone() };
                vars.insert(s.to_string(), (name, varied));
            }
        }
    }
    // Templates: literal values -> {{name}}.
    let templ = |s: &str| {
        let mut out = s.to_string();
        let mut lits: Vec<&String> = vars.keys().collect();
        lits.sort_by_key(|l| std::cmp::Reverse(l.len()));
        for l in lits {
            out = out.replace(l.as_str(), &format!("{{{{{}}}}}", vars[l].0));
        }
        out
    };
    let script: Vec<J> = turns
        .iter()
        .map(|t| {
            let mut t = t.clone();
            if let Some(cs) = t.get_mut("tool_calls").and_then(|c| c.as_array_mut()) {
                for c in cs {
                    if let Some(a) = c["function"]["arguments"].as_str().map(str::to_string) {
                        c["function"]["arguments"] = J::String(templ(&a));
                    }
                }
            }
            if let Some(s) = t["content"].as_str().map(str::to_string) {
                t["content"] = J::String(templ(&s));
            }
            t
        })
        .collect();
    let mut recipes = vec![];
    for (label, varied) in [("verbatim", false), ("substituted", true)] {
        if varied && vars.is_empty() {
            continue;
        }
        let rid = format!("conversation.{stem}.{label}");
        let mut n = new_node("run", &decl.agent, Boundary::Process, &format!("{}:{}", decl.agent, decl.run));
        n.source = Some(WorkloadSource::Conversation);
        n.inputs.insert("input".into(), Binding::Literal { value: Value::str(templ(&user)) });
        n.inputs.insert("model.script".into(), Binding::Literal { value: value(&J::Array(script.clone())) });
        for (lit, (name, b)) in &vars {
            let b = if varied { b.clone() } else { Binding::Literal { value: Value::str(lit) } };
            n.inputs.insert(format!("vars.{name}"), b);
        }
        let g = ActionGraph { id: id(&rid)?, actors: vec![actor(&decl.agent, None)], slots: vec![], nodes: vec![n] };
        let mut ev = facts.clone();
        ev.push(fact(
            "model_script",
            if varied {
                "model turns: the supplied assistant turns with substituted values (not a fresh model answer)"
                    .to_string()
            } else {
                "model turns: the supplied assistant turns, verbatim".to_string()
            },
            &decl.file,
            None,
            Confidence::Certain,
        ));
        recipes.push(recipe(&rid, g, vec![WorkloadSource::Conversation], ev, BTreeMap::new(), gaps.clone()));
    }
    Ok(Imported { recipes, facts, gaps })
}

/// Replace `{{name}}` with resolved variables.
pub fn substitute(s: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = s.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("{{{{{k}}}}}"), v);
    }
    out
}
