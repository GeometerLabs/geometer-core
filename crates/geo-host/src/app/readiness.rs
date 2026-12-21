//! What Geometer can do for a project, found without running anything:
//! the first screen's readiness, the automatic plan behind "Check this
//! project", and one grouped request for what is missing.
//!
//! Every stage is read-only: file discovery, the service plan (`docker
//! compose config` normalizes Compose files; nothing starts), static agent
//! discovery, declared tasks and rules, rule proposals and workload import.
//! A stage that fails becomes a plain gap instead of stopping the others.

use super::story::{plain_rule, source_words};
use crate::decl::Declarations;
use crate::home::Home;
use anyhow::Result;
use geo_contracts::*;
use serde_json::{Value as J, json};
use std::path::Path;

use crate::canonical_json as cj;

fn eco(e: Ecosystem) -> &'static str {
    match e {
        Ecosystem::Javascript => "JavaScript/TypeScript",
        Ecosystem::Python => "Python",
        Ecosystem::Jvm => "Java/Kotlin",
        Ecosystem::Go => "Go",
        Ecosystem::Rust => "Rust",
        Ecosystem::CCpp => "C/C++",
        Ecosystem::Dotnet => ".NET",
        Ecosystem::Ruby => "Ruby",
        Ecosystem::Php => "PHP",
        Ecosystem::Generic => "other",
    }
}

fn list_words(xs: &[String]) -> String {
    match xs {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} and {b}"),
        _ => format!("{} and {}", xs[..xs.len() - 1].join(", "), xs[xs.len() - 1]),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// A discovered part of the project in words: "the Python part at the project root", "the
/// JavaScript/TypeScript part in the folder web". Discovery ids (`javascript:.`) stay in the details.
fn part_words(m: &Module) -> String {
    let lang = match m.ecosystem {
        Ecosystem::Generic => String::new(),
        e => format!("{} ", eco(e)),
    };
    let path = m.path.trim_start_matches("./").trim_end_matches('/');
    if path.is_empty() || path == "." {
        format!("the {lang}part at the project root")
    } else {
        format!("the {lang}part in the folder {path}")
    }
}

/// The subject of a note in plain words. Discovery names a note's subject by the id of the part it
/// is about, as `module <id>` or `<id>: <what>`; both become words naming the part. Other subjects
/// (a service's setting, a file) are already names a person knows and are kept.
fn subject_words(subject: &str, modules: &[Module]) -> String {
    // Longest id first, so that `python:a/b` is not taken for `python:a`.
    let mut ms: Vec<&Module> = modules.iter().collect();
    ms.sort_by_key(|m| std::cmp::Reverse(m.id.as_str().len()));
    for m in ms {
        let id = m.id.as_str();
        if subject == id || subject.strip_prefix("module ") == Some(id) {
            return capitalize(&part_words(m));
        }
        if let Some(what) = subject.strip_prefix(id).and_then(|r| r.strip_prefix(": ")) {
            return format!("{what} in {}", part_words(m));
        }
    }
    subject.to_string()
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// Inspect a project. `stage(id, state, detail)` reports progress
/// (`running`, `done`, `problem`).
pub fn inspect(home: &Home, root: &Path, declarations: Option<&Path>, stage: &dyn Fn(&str, &str, &str)) -> Result<J> {
    let root = root.canonicalize()?;
    let decl = Declarations::resolve(&root, declarations)?;
    let mut details = serde_json::Map::new();
    let mut problems: Vec<String> = vec![];

    // 1. Files.
    stage("files", "running", "");
    let decisions = crate::run::load_decisions(home, &root)?;
    let graph = geo_discover::discover(&root, &decisions)?;
    let tests: Vec<&Target> = graph.targets.iter().filter(|t| t.kind == TargetKind::Test).collect();
    let languages: Vec<String> = {
        let mut v: Vec<String> = graph.modules.iter().map(|m| eco(m.ecosystem).to_string()).collect();
        v.sort();
        v.dedup();
        v
    };
    stage(
        "files",
        "done",
        &format!(
            "{}{}",
            plural(graph.modules.len(), "part", "parts"),
            if languages.is_empty() { String::new() } else { format!(" written in {}", languages.join(", ")) }
        ),
    );
    details.insert("graph".into(), cj(&graph));

    // 2. Services.
    stage("services", "running", "");
    let spec = match crate::envs::plan_for_runs(&root, &graph, decl.for_plan()) {
        Ok(p) => {
            stage("services", "done", &plural(p.spec.services.len(), "service", "services"));
            Some(p.spec)
        }
        Err(e) => {
            problems.push(format!("The project's service setup could not be read: {e:#}"));
            stage("services", "problem", "could not read the service setup");
            None
        }
    };
    if let Some(s) = &spec {
        details.insert("environment".into(), cj(s));
    }

    // 3. Agents, tools and tasks. What the project does not declare is inferred (ADR-0018) into a
    // generated declarations directory in the home; declared entries win. Nothing is written to the
    // project and nothing runs here.
    stage("agents", "running", "");
    let mut onboarding_error: Option<String> = None;
    let onboarding = match &spec {
        Some(s) => match crate::infer::resolve_planned(home, &root, &decl, &graph, s, false, &|_| {}) {
            Ok(o) => Some(o),
            Err(e) => {
                problems.push(format!("Geometer could not work out the missing setup by itself: {e:#}"));
                onboarding_error = Some(format!("{e:#}"));
                None
            }
        },
        None => None,
    };
    // From here on the effective declarations (declared plus inferred) are what the project has.
    let effective: Option<std::path::PathBuf> =
        onboarding.as_ref().and_then(|o| o.dir.clone()).or_else(|| declarations.map(Path::to_path_buf));
    let decl = Declarations::resolve(&root, effective.as_deref())?;
    let spec = if onboarding.as_ref().is_some_and(|o| o.dir.is_some()) {
        crate::envs::plan_for_runs(&root, &graph, decl.for_plan()).ok().map(|p| p.spec).or(spec)
    } else {
        spec
    };
    if let Some(s) = &spec {
        details.insert("environment".into(), cj(s));
    }
    let discovery = spec.as_ref().map(|s| geo_env::agents::discover(&root, s));
    let tasks = crate::explore::load_tasks_file(&decl.file("tasks.toml")).unwrap_or_else(|e| {
        problems.push(format!("tasks.toml could not be read: {e:#}"));
        vec![]
    });
    let agents: Vec<&AgentFinding> = discovery.as_ref().map(|d| d.agents.iter().collect()).unwrap_or_default();
    let tool_ids: Vec<String> =
        spec.as_ref().map(|s| s.tools.iter().map(|t| t.tool.to_string()).collect()).unwrap_or_default();
    let models: Vec<String> =
        spec.as_ref().map(|s| s.models.iter().map(|m| m.id.to_string()).collect()).unwrap_or_default();
    // Tools answered by a twin learned from recorded calls (ADR-0053 M5): the plan and the report say so plainly.
    let twins: Vec<J> = spec
        .as_ref()
        .map(|s| {
            s.tools
                .iter()
                .filter_map(|t| {
                    let sp: J = serde_json::from_str(t.seed.get(geo_env::tools::SPEC_SEED)?).ok()?;
                    Some(json!({"tool": t.tool.as_str(), "label": sp["twin"].as_str()?, "hosts": t.hosts}))
                })
                .collect()
        })
        .unwrap_or_default();
    stage(
        "agents",
        "done",
        &format!("{}, {}", plural(agents.len(), "agent", "agents"), plural(tasks.len(), "task", "tasks")),
    );
    if let Some(d) = &discovery {
        details.insert("agents".into(), cj(d));
    }

    // 4. Rules.
    stage("rules", "running", "");
    let contracts: Vec<ToolContract> =
        spec.as_ref().map(|s| s.tools.iter().flat_map(|t| t.contracts.clone()).collect()).unwrap_or_default();
    let proposed = spec.as_ref().map(|s| crate::rules::propose_with(&root, s, &decl.file("rules.toml")));
    let (declared, suggested) = match &proposed {
        Some(Ok(p)) => {
            let rep = crate::rules::report(Some(home), &root, p)?;
            let open: Vec<J> = rep["candidates"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|c| {
                    c["covered_by_declared"].as_array().is_none_or(|a| a.is_empty())
                        && c["rejected_in_review"] != true
                        && c["activation"] == "candidate"
                })
                .collect();
            // A rule read from the project's evals is a candidate (it breaks as a "possible problem", never fails
            // the check), so it is counted to review, not as a rule the person wrote.
            let written = p.declared.iter().filter(|r| r.intent != IntentLevel::CandidateRule).count();
            (written, open.len() + (p.declared.len() - written))
        }
        Some(Err(e)) => {
            problems.push(format!("Rules could not be read: {e:#}"));
            (0, 0)
        }
        None => (0, 0),
    };
    stage("rules", "done", &format!("{} you wrote, {} to review", plural(declared, "rule", "rules"), suggested));

    // 5. Workloads.
    stage("workloads", "running", "");
    let imported = crate::workload::import_with(&root, None, effective.as_deref());
    let (api_recipes, all_recipes, workload_gaps) = match &imported {
        Ok(i) => {
            let api: Vec<String> = i
                .recipes
                .iter()
                .filter(|r| r.sources.iter().any(|s| matches!(s, WorkloadSource::Schema | WorkloadSource::Route)))
                .map(|r| r.id.to_string())
                .collect();
            (api, i.recipes.len(), i.gaps.clone())
        }
        Err(e) => {
            problems.push(format!("Workloads could not be imported: {e:#}"));
            (vec![], 0, vec![])
        }
    };
    stage("workloads", "done", &plural(all_recipes, "situation", "situations"));

    // The automatic plan.
    let mut plan: Vec<J> = vec![];
    if !tasks.is_empty() {
        let twin_note = if twins.is_empty() {
            String::new()
        } else {
            format!(
                ". {}; a call outside what was recorded is answered \"{}\" and counts as couldn't tell",
                twins
                    .iter()
                    .map(|t| format!(
                        "{} will be answered by a twin {}",
                        t["tool"].as_str().unwrap_or(""),
                        t["label"].as_str().unwrap_or("")
                    ))
                    .collect::<Vec<_>>()
                    .join("; "),
                geo_infer::twin::UNSEEN
            )
        };
        plan.push(json!({"step": "explore", "text": format!(
            "Run {} normally, then again with a lost reply for each action that changes something, and check {} against what happened{twin_note}",
            plural(tasks.len(), "agent task", "agent tasks"),
            if declared + contracts.len() > 0 { "the rules" } else { "suggested rules" })}));
    }
    if !tests.is_empty() {
        plan.push(json!({"step": "tests", "text": format!("Run the project's own tests ({}) in a sandbox", plural(tests.len(), "test command", "test commands"))}));
    }
    if tasks.is_empty() && !api_recipes.is_empty() {
        plan.push(json!({"step": "workloads", "text": format!(
            "Send {} to the app's API, built from its description, each from a clean start",
            plural(api_recipes.len().min(super::MAX_AUTO_WORKLOADS), "request sequence", "request sequences"))}));
    }

    // Every way Geometer can check a project, including the ones it will not take, each with why.
    // "search" marks the ways that look for failures beyond the project's own tests.
    let agent_names: Vec<String> =
        agents.iter().map(|a| a.service.as_ref().map(|s| s.to_string()).unwrap_or_else(|| a.module.clone())).collect();
    // ADR-0042: the agent's own tools run inside its process and are reached through the framework's hooks.
    let framework = onboarding.as_ref().and_then(|o| {
        o.report["facts"].as_array().into_iter().flatten().find_map(|f| {
            let d = f["detail"].as_str().unwrap_or("");
            (f["kind"] == "agent").then(|| {
                if d.starts_with("OpenAI Agents SDK") {
                    Some("OpenAI Agents SDK")
                } else if d.starts_with("Mastra") {
                    Some("Mastra")
                } else {
                    None
                }
            })?
        })
    });
    let in_process = tool_ids.iter().any(|t| t == "in_process");
    let explore_why = if !tasks.is_empty() {
        let mut why = format!(
            "Geometer found {}: {}.",
            plural(tasks.len(), "agent task", "agent tasks"),
            list_words(&tasks.iter().map(|t| t.id.clone()).collect::<Vec<_>>())
        );
        if in_process {
            why.push_str(&format!(
                " The agent's own tools run inside its process. Geometer observes them through {} hooks, so each call can be held, failed before it runs, or have its reply lost on purpose. What those tools change is not confirmed, because only the agent's own process sees it.",
                framework.unwrap_or("the agent framework's")
            ));
        }
        why
    } else if !agent_names.is_empty() || !tool_ids.is_empty() {
        format!(
            "Geometer saw {}, but found no task that says how to run the agent, so it has nothing to test with. \
             A task can come from a usage example in the README, a script in the package file, a command-line entry \
             point or .geometer/tasks.toml.",
            if agent_names.is_empty() {
                format!("outside services the code calls ({})", list_words(&tool_ids))
            } else {
                format!("what looks like an agent ({})", list_words(&agent_names))
            }
        )
    } else if let Some(e) = &onboarding_error {
        onboarding_failed_text(e)
    } else {
        "Geometer found no AI agent to test. It looks for usage examples in the README, scripts in the package file, \
         command-line entry points and .geometer/tasks.toml."
            .into()
    };
    let workload_reasons: Vec<String> =
        workload_gaps.iter().filter(|g| g.needs_human).map(|g| g.reason.clone()).collect();
    let api_why = if !api_recipes.is_empty() && tasks.is_empty() {
        format!(
            "Geometer will start your app and send it {}, built from its routes or API description.",
            plural(api_recipes.len().min(super::MAX_AUTO_WORKLOADS), "sequence of requests", "sequences of requests")
        )
    } else if !api_recipes.is_empty() {
        "The agent's tasks are tested instead, and they use the API.".into()
    } else if !workload_reasons.is_empty() {
        workload_reasons.iter().take(3).cloned().collect::<Vec<_>>().join(" ")
    } else {
        "Geometer found no web API that it can start and call. It looks for an OpenAPI description or web routes in the code.".into()
    };
    let tests_why = if tests.is_empty() {
        "Geometer found no tests in this project.".to_string()
    } else {
        format!(
            "Geometer found {} (commands: {}).",
            plural(tests.len(), "test command", "test commands"),
            list_words(&tests.iter().map(|t| t.command.join(" ")).collect::<Vec<_>>())
        )
    };
    let in_plan = |step: &str| plan.iter().any(|p| p["step"] == step);
    let pathways = json!([
        {"id": "explore", "title": "Test the AI agent with things going wrong", "search": true,
         "will_run": in_plan("explore"), "why": explore_why},
        {"id": "workloads", "title": "Send requests to the app's API", "search": true,
         "will_run": in_plan("workloads"), "why": api_why},
        {"id": "tests", "title": "Run the project's own tests", "search": false,
         "will_run": in_plan("tests"), "why": tests_why},
    ]);

    // At most ONE grouped question: what could not be established, each item with the default
    // Geometer will use. Choices between ways to run a module are items of the same question.
    let mut items: Vec<J> = vec![];
    if let Some(q) = onboarding.as_ref().and_then(|o| o.report["question"].as_object()) {
        for i in q["items"].as_array().into_iter().flatten() {
            items.push(
                json!({"id": i["id"], "ask": i["ask"], "suggested": i["suggested"], "why": i["why"], "kind": "answer"}),
            );
        }
    }
    // A choice in a part of the project that is not the agent's (the web page next to a Python agent) never blocks
    // and never headlines: the agent is checked without it.
    let agent_dir = geo_infer::frameworks::detect(&root).map(|f| f.dir);
    let not_the_agents = |module: &Id| {
        agent_dir.as_ref().is_some_and(|d| {
            !d.is_empty()
                && graph.modules.iter().find(|m| &m.id == module).is_some_and(|m| {
                    m.path != *d && !m.path.starts_with(&format!("{d}/")) && !d.starts_with(&format!("{}/", m.path))
                })
        })
    };
    for a in graph.ambiguities.iter().filter(|a| !not_the_agents(&a.module)) {
        items.push(json!({
            "id": format!("choice:{}:{}", a.module, a.subject),
            "ask": format!(
                "Choose how to run {} in {}",
                a.subject,
                graph.modules.iter().find(|m| m.id == a.module).map(part_words).unwrap_or_else(|| a.module.to_string())
            ),
            "why": a.reason,
            "choices": a.choices,
            "suggested": a.choices.first(),
            "kind": "choice",
            "decision": {"module": a.module.as_str(), "subject": a.subject},
        }));
    }
    let human_gaps: Vec<&Gap> = graph
        .gaps
        .iter()
        .chain(spec.iter().flat_map(|s| s.gaps.iter()))
        .chain(workload_gaps.iter())
        .filter(|g| g.needs_human)
        .collect();
    if plan.is_empty() && items.is_empty() {
        // Nothing runnable: one request, with what discovery could not do folded into it.
        items.push(json!({
            "id": "nothing",
            "ask": "What should Geometer run?",
            "why": if graph.modules.is_empty() {
                "No tests, API description, service setup or agent tasks were found here, and no build file Geometer recognizes."
            } else {
                "No tests, API description, service setup or agent tasks were found here."
            },
            "suggested": "the command you use to start your agent or run your tests",
            "kind": "answer",
            "how": "Any one of these is enough to start: a test command (for example npm test or pytest), an OpenAPI description of your API, or a command that starts your agent. A project without a build file can name its commands in geometer.toml ([[target]] with kind, command and image).",
            "found_gaps": human_gaps.iter().map(|g| g.reason.clone()).collect::<Vec<_>>(),
        }));
    }
    let needs: Vec<J> = if items.is_empty() {
        vec![]
    } else {
        vec![json!({
            "id": "question",
            "title": if items.len() == 1 { "One question" } else { "A few questions" },
            "why": "Everything else was worked out automatically. Each answer below has a suggested default; accept it or change it.",
            "items": items,
        })]
    };
    // Notes: things Geometer could not do, that no answer changes.
    let notes: Vec<J> = human_gaps
        .iter()
        .take(8)
        .map(|g| json!({"subject": subject_words(&g.subject, &graph.modules), "why": g.reason}))
        .collect();

    // Found, in words.
    let mut found: Vec<String> = vec![];
    if !graph.modules.is_empty() {
        found.push(format!("{} written in {}", plural(graph.modules.len(), "part", "parts"), languages.join(", ")));
    } else {
        found.push("No code Geometer recognizes".into());
    }
    if !agents.is_empty() {
        let names: Vec<String> = agents
            .iter()
            .map(|a| a.service.as_ref().map(|s| s.to_string()).unwrap_or_else(|| a.module.clone()))
            .collect();
        found.push(format!("{}: {}", plural(agents.len(), "agent", "agents"), list_words(&names)));
    }
    if !tool_ids.is_empty() {
        found.push(format!(
            "Simulated tools: {}{}",
            list_words(&tool_ids),
            if models.is_empty() {
                String::new()
            } else {
                ", and a stand-in for the model that gives the same answers every time".into()
            }
        ));
    }
    for t in &twins {
        found.push(format!(
            "{} is answered by a twin {} (a call it was not shown is answered \"{}\", and counts as couldn't tell)",
            t["tool"].as_str().unwrap_or(""),
            t["label"].as_str().unwrap_or(""),
            geo_infer::twin::UNSEEN
        ));
    }
    let auto = auto_section(onboarding.as_ref().map(|o| &o.report));
    if let Some(items) = auto["items"].as_array() {
        for i in items.iter().take(3) {
            if let Some(t) = i["text"].as_str() {
                found.push(format!("Worked out automatically: {t}"));
            }
        }
    }
    if !tasks.is_empty() {
        found.push(format!(
            "{}: {}",
            plural(tasks.len(), "agent task", "agent tasks"),
            list_words(&tasks.iter().map(|t| t.id.clone()).collect::<Vec<_>>())
        ));
    }
    found.push(if tests.is_empty() {
        "No test commands".into()
    } else {
        format!(
            "{}: {}",
            plural(tests.len(), "test command", "test commands"),
            list_words(&tests.iter().map(|t| t.command.join(" ")).collect::<Vec<_>>())
        )
    });
    if let Some(s) = &spec {
        let svc: Vec<String> = s.services.iter().map(|x| x.id.to_string()).collect();
        if !svc.is_empty() {
            found.push(format!("Programs it starts: {}", list_words(&svc)));
        }
    }
    found.push(format!(
        "{} you wrote; {} suggested from the code to review",
        plural(declared, "rule", "rules"),
        suggested
    ));
    if all_recipes > 0 {
        found.push(plural(all_recipes, "situation to try", "situations to try"));
    }

    let summary = if plan.is_empty() {
        "Geometer did not find anything it can run in this project yet.".to_string()
    } else if !tasks.is_empty() {
        format!(
            "Geometer can check {} against {} using simulated tools{}.",
            plural(tasks.len(), "agent task", "agent tasks"),
            if declared > 0 {
                plural(declared, "rule you wrote", "rules you wrote")
            } else {
                "rules suggested from the code".into()
            },
            if tests.is_empty() {
                String::new()
            } else {
                format!(", and run {}", plural(tests.len(), "test command", "test commands"))
            }
        )
    } else if let (Some(e), true) = (&onboarding_error, api_recipes.is_empty()) {
        format!(
            "{} Meanwhile it can run this project's {} in a sandbox.",
            onboarding_failed_text(e),
            plural(tests.len(), "test command", "test commands")
        )
    } else if api_recipes.is_empty() {
        format!(
            "Geometer can only run this project's {} in a sandbox. It found no agent task or API it can start, so it \
             cannot search for failures beyond those tests yet.",
            plural(tests.len(), "test command", "test commands")
        )
    } else {
        format!(
            "Geometer can exercise this project's API with {}{}.",
            plural(api_recipes.len().min(super::MAX_AUTO_WORKLOADS), "request sequence", "request sequences"),
            if tests.is_empty() {
                String::new()
            } else {
                format!(", and run {}", plural(tests.len(), "test command", "test commands"))
            }
        )
    };

    if let Some(o) = &onboarding {
        details.insert("onboarding".into(), o.report.clone());
    }
    details.insert("problems".into(), json!(problems));
    details.insert(
        "gaps".into(),
        json!(
            graph
                .gaps
                .iter()
                .chain(spec.iter().flat_map(|s| s.gaps.iter()))
                .chain(workload_gaps.iter())
                .map(cj)
                .collect::<Vec<_>>()
        ),
    );
    Ok(json!({
        "root": root.to_string_lossy(),
        "revision": graph.revision.digest.as_str(),
        "inspected_ms": super::jobs::now_ms(),
        "summary": summary,
        "found": found,
        "twins": twins,
        "plan": plan,
        "pathways": pathways,
        "can_check": !plan.is_empty(),
        "needs": needs,
        "auto": auto,
        "notes": notes,
        "counts": {
            "modules": graph.modules.len(), "tests": tests.len(), "agents": agents.len(), "tasks": tasks.len(),
            "tools": tool_ids.len(), "rules": declared, "suggested_rules": suggested, "workloads": all_recipes,
            "api_workloads": api_recipes.len(),
        },
        "api_recipes": api_recipes,
        "problems": problems,
        // A record made while onboarding failed is not reused by "Check this project": it inspects again.
        "retry": onboarding_error.is_some(),
        "details": details,
    }))
}

/// What the person is told when working out the setup failed (never "no agent": the agent may be there).
fn onboarding_failed_text(reason: &str) -> String {
    format!(
        "Geometer could not finish working out how to run your agent: {reason}. This is not a statement that \
         there is no agent. Checking this project again will try once more."
    )
}

/// What Geometer worked out by itself, in plain words (no Geometer vocabulary): one line per
/// outside service, task and rule, each with where it came from and how sure it is.
fn auto_section(report: Option<&J>) -> J {
    let Some(r) = report else { return json!({"active": false, "items": [], "assumptions": []}) };
    let mut items: Vec<J> = vec![];
    let how_sure = |c: &str| match c {
        "certain" => "sure",
        "likely" => "likely",
        _ => "a guess",
    };
    let fact_of = |kind: &str, subject: &str| {
        r["facts"].as_array().into_iter().flatten().find(|f| f["kind"] == kind && f["subject"] == subject).cloned()
    };
    for t in r["inferred"]["tools"].as_array().into_iter().flatten() {
        let (id, host) = (t["id"].as_str().unwrap_or(""), t["host"].as_str().unwrap_or(""));
        let f = fact_of("tool", id);
        let n = |k: &str| t[k].as_u64().unwrap_or(0);
        let mut text = if n("operations") == 0 {
            format!(
                "Your agent calls {host}. Geometer will answer for it with a simulated service, but nothing in your project says which calls it makes yet; a first run will show them."
            )
        } else {
            format!(
                "Your agent calls {host}. Geometer will answer for it with a simulated service that knows {} of its calls ({} that only read{}{}).",
                n("operations"),
                n("reads"),
                if n("effects") > 0 { format!(", {} that change something", n("effects")) } else { String::new() },
                if n("unknown") > 0 {
                    format!(", {} it could not tell and treats as changing something", n("unknown"))
                } else {
                    String::new()
                },
            )
        };
        if t["observed"] != true && n("operations") > 0 {
            text.push_str(" These come from your files; a first run will confirm them.");
        }
        items.push(json!({"kind": "service", "name": id, "text": text,
            "source": f.as_ref().map(|f| f["source_plain"].clone()), "confidence": f.as_ref().map(|f| how_sure(f["confidence"].as_str().unwrap_or("")))}));
    }
    for m in r["inferred"]["models"].as_array().into_iter().flatten() {
        items.push(json!({"kind": "model", "name": m["id"], "text": format!("Your agent's model at {} is answered by a stand-in that gives the same answers every time, so no real model is called and nothing is paid for.", m["host"].as_str().unwrap_or("")), "source": "a setting in your environment", "confidence": "sure"}));
    }
    for t in r["inferred"]["tasks"].as_array().into_iter().flatten() {
        let id = t["id"].as_str().unwrap_or("");
        let twice = id.ends_with("-twice");
        let f = fact_of("task", id);
        let text = if twice {
            format!(
                "It also runs the same request twice in a row, to see whether anything happens twice ({}).",
                t["agent"].as_str().unwrap_or("")
            )
        } else {
            format!(
                "To run your agent ({}), Geometer will use: {}",
                t["agent"].as_str().unwrap_or(""),
                t["run"].as_str().unwrap_or("")
            )
        };
        items.push(json!({"kind": if twice { "repeat" } else { "run" }, "name": id, "text": text,
            "source": f.as_ref().map(|f| f["source_plain"].clone()), "confidence": f.as_ref().map(|f| how_sure(f["confidence"].as_str().unwrap_or("")))}));
    }
    // MCP servers the project declares: run in the sandbox to list their tools, or refused (and why).
    for m in r["mcp_servers"].as_array().into_iter().flatten() {
        let (name, cmd, why) =
            (m["name"].as_str().unwrap_or(""), m["command"].as_str().unwrap_or(""), m["reason"].as_str().unwrap_or(""));
        let text = match (m["verdict"].as_str(), m["listed"].as_u64()) {
            (Some("run"), Some(n)) => format!(
                "Your project declares an MCP server ({cmd}). Geometer started it once inside the sandbox, never on your computer, and it listed {n} tool(s)."
            ),
            (Some("run"), None) => format!(
                "Your project declares an MCP server ({cmd}). A first run will start it inside the sandbox, never on your computer, to list its tools."
            ),
            (Some("refused"), _) => {
                format!("Your project declares an MCP server ({cmd}). Geometer did not start it: {why}.")
            }
            _ => continue,
        };
        items.push(json!({"kind": "mcp", "name": name, "text": text, "source": "an MCP server setting in your project", "confidence": "sure"}));
    }
    for c in r["inferred"]["candidate_rules"].as_array().into_iter().flatten() {
        items.push(json!({"kind": "rule", "name": c, "text": format!("Suggested rule for you to review: {} should happen at most once for the same request. It is only a suggestion until you accept it.", c.as_str().unwrap_or("")), "source": "the simulated service's description of the call", "confidence": "a guess"}));
    }
    if r["inferred"]["environment"] == true {
        // An agent framework's agent (no Dockerfile at all): the environment is built from its manifest.
        let framework = r["facts"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|f| f["kind"] == "environment" && f["source"] == "framework_agent");
        match framework {
            Some(f) => items.push(json!({"kind": "environment", "name": "environment", "text": "Your project has no Dockerfile or Compose file, but it is built with an agent framework. Geometer will build an image from its dependency file, point the model at a simulated one and run your entry agent once on a prompt (a message quoted in your README when there is one), instead of starting your server.", "source": f["at"], "confidence": f["confidence"]})),
            None => items.push(json!({"kind": "environment", "name": "environment", "text": "Your project has no Compose file, so Geometer will build your Dockerfile as the agent and point its web addresses at the simulated services.", "source": "your Dockerfile", "confidence": "likely"})),
        }
    }
    json!({
        "active": r["active"],
        "items": items,
        "assumptions": r["assumptions"],
        "declared": r["declared"],
        "merge": r["merge"],
        "folder": r["dir"],
        "interventions": r["interventions"],
    })
}

/// The rules view: yours, suggested (to review), not relevant, and what
/// Geometer could not turn into a rule.
/// The group a suggested rule is reviewed in, from what it is about: a database table, a tool, the API.
/// Rules the database already enforces get groups of their own, shown apart: they rarely find anything new.
pub fn rule_group(body: &RuleBody, enforced: bool) -> J {
    // "postgres.products" -> "products".
    let table = |ns: &str| ns.split_once('.').map(|(_, t)| t).unwrap_or(ns).to_string();
    let (key, title, about) = match body {
        RuleBody::NotNull { ns, .. }
        | RuleBody::ValueDomain { ns, .. }
        | RuleBody::UniqueKey { ns, .. }
        | RuleBody::Reference { ns, .. }
        | RuleBody::NumericBound { ns, .. }
        | RuleBody::EnumTransitions { ns, .. }
        | RuleBody::RowInvariant { ns, .. } => (
            format!("table:{ns}"),
            format!("The {} table", table(ns)),
            "Rules about the records your app keeps in this database table.",
        ),
        RuleBody::AtMostOnceEffect { tool, .. }
        | RuleBody::ArgumentAllowlist { tool, .. }
        | RuleBody::ArgumentBound { tool, .. }
        | RuleBody::CallBoundApproval { tool, .. }
        | RuleBody::ExclusiveEffects { tool, .. }
        | RuleBody::ForbiddenCall { tool, .. }
        | RuleBody::EffectRequiresReading { tool, .. } => (
            format!("tool:{tool}"),
            format!("Calls to {tool}"),
            "Rules about what your app or agent asks this outside service to do, such as paying or sending.",
        ),
        RuleBody::AtMostOnce { .. } | RuleBody::BoundedCompletion { .. } => {
            ("api".to_string(), "Your API".to_string(), "Rules about the requests your app accepts.")
        }
        _ => ("other".to_string(), "Other rules".to_string(), "Rules that span several parts of your app."),
    };
    if enforced {
        json!({"key": format!("enforced:{key}"), "title": format!("{title} (already enforced by your database)"),
            "about": "Your database already enforces these. Using them confirms the rule is in place, but they rarely find new problems.",
            "enforced": true})
    } else {
        json!({"key": key, "title": title, "about": about, "enforced": false})
    }
}

pub fn rules(home: &Home, root: &Path, declarations: Option<&Path>) -> Result<J> {
    let root = root.canonicalize()?;
    // The rules of the effective declarations: declared, plus candidates from inferred tool contracts.
    let effective = crate::infer::resolve(home, &root, declarations, false, &|_| {})?
        .dir
        .or_else(|| declarations.map(Path::to_path_buf));
    let decl = Declarations::resolve(&root, effective.as_deref())?;
    let graph = geo_discover::discover(&root, &Default::default())?;
    let spec = geo_env::plan::plan_with_declarations(&root, &graph, decl.for_plan())?.spec;
    // Model suggestions stored by an earlier "Suggest more rules with a model" are replayed here; no model is called.
    let p = crate::rules::propose_persisted(home, &root, &spec, &decl.file("rules.toml"))?;
    let rep = crate::rules::report(Some(home), &root, &p)?;
    let tools: Vec<ToolContract> = spec.tools.iter().flat_map(|t| t.contracts.clone()).collect();
    let yours: Vec<J> = p
        .declared
        .iter()
        .map(|r| {
            let problem = p.declared_problems.get(r.id.as_str());
            json!({"id": r.id.as_str(), "plain": plain_rule(&r.meaning.body, &tools), "valid": problem.is_none(),
                "problem": problem.map(|(_, d)| d.clone()), "technical": geo_rules::propose::describe(&r.meaning.body)})
        })
        .collect();
    let mut suggested = vec![];
    let mut in_use = vec![];
    let mut not_relevant = vec![];
    let mut covered = vec![];
    for (c, cand) in
        rep["candidates"].as_array().cloned().unwrap_or_default().into_iter().zip(p.proposals.candidates.iter())
    {
        let plain = plain_rule(&cand.rule.meaning.body, &tools);
        let enforced = cand.sources.iter().any(|s| s.enforced_by.is_some());
        let sources: Vec<String> = c["sources"].as_array().into_iter().flatten().map(source_words).collect();
        let excerpts: Vec<String> = c["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["excerpt"].as_str().map(String::from))
            .collect();
        let baseline = c["baseline"]["verdict"].as_str().map(|v| match v {
            "violated" => "Your starting data already breaks this rule.",
            "satisfied_on_observed_execution" => "Your starting data follows this rule.",
            _ => "Your starting data does not show either way.",
        });
        let why = if enforced {
            "Your database already enforces this, so it mostly documents intent; checking it confirms the schema is in place."
        } else {
            match cand.rule.meaning.body {
                RuleBody::AtMostOnceEffect { .. } => {
                    "This action changes something outside your app (money, messages). Doing it twice for the same request is usually a bug."
                }
                _ => "Your code or API description states this, but nothing enforces it on every path.",
            }
        };
        let item = json!({
            "id": c["id"], "plain": plain, "why": why, "sources": sources, "excerpts": excerpts,
            "state": c["activation"], "rejected": c["rejected_in_review"], "enforced_by_store": enforced,
            "starting_data": baseline, "covered_by": c["covered_by_declared"],
            "technical": c["rule"], "family": c["family"], "digest": c["digest"],
            "group": rule_group(&cand.rule.meaning.body, enforced),
            "checklist": crate::checklist::suggestion_item(cand.rule.meaning.body.kind()),
        });
        if c["covered_by_declared"].as_array().is_some_and(|a| !a.is_empty()) {
            covered.push(item);
        } else if c["rejected_in_review"] == true {
            not_relevant.push(item);
        } else if c["activation"] != "candidate" {
            in_use.push(item);
        } else {
            suggested.push(item);
        }
    }
    // Rules nothing enforces first; ones the database enforces after.
    suggested.sort_by_key(|x| x["enforced_by_store"] == true);
    Ok(json!({
        "yours": yours,
        "suggested": suggested,
        "in_use": in_use,
        "not_relevant": not_relevant,
        "covered": covered,
        "could_not_use": rep["rejections"].as_array().cloned().unwrap_or_default().iter().map(|x| json!({
            "subject": x["subject"], "why": x["detail"], "class": x["class"]})).collect::<Vec<_>>(),
        "notes": rep["notes"],
    }))
}

#[cfg(test)]
mod onboarding_failure_tests {
    use super::*;

    #[test]
    fn a_failed_onboarding_is_not_reported_as_no_agent() {
        let t = onboarding_failed_text("No such file or directory (os error 2)");
        assert!(t.starts_with("Geometer could not finish working out how to run your agent: No such file"));
        assert!(t.contains("try once more"));
        assert!(!t.contains("found no AI agent"));
    }

    /// A Mastra project reads as one agent service with its tasks and tools, and no problem, on a healthy home.
    #[test]
    fn a_mastra_project_reads_as_an_agent_with_tasks_and_no_problem() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path().join("proj");
        std::fs::create_dir_all(root.join("src/mastra")).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"name":"x","dependencies":{"@mastra/core":"1.0.0"},"scripts":{"dev":"mastra dev"}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("src/mastra/index.ts"),
            "import { Agent } from '@mastra/core/agent';\nexport const a = new Agent({ id: 'a', name: 'a', instructions: 'x', model: 'openai/gpt-5' });\nexport const mastra = new Mastra({ agents: { a } });\n",
        )
        .unwrap();
        let home = Home::open(&td.path().join("home")).unwrap();
        let r = inspect(&home, &root, None, &|_, _, _| {}).unwrap();
        assert_eq!(r["problems"], json!([]), "{}", r["problems"]);
        assert_eq!(r["retry"], false);
        assert_eq!(r["counts"]["agents"], 1, "{}", r["counts"]);
        assert!(r["counts"]["tasks"].as_u64().unwrap() >= 1);
    }

    /// The workspace reads one project on several threads at once (inspect, the trust file, rules and the model
    /// screen all resolve its onboarding). None of them may fail, and the inspection reports no problem.
    #[test]
    fn inspect_and_resolve_on_several_threads_at_once_report_no_problem() {
        fn copy(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for e in std::fs::read_dir(from).unwrap().flatten() {
                let (p, t) = (e.path(), to.join(e.file_name()));
                if p.is_dir() {
                    copy(&p, &t);
                } else {
                    std::fs::copy(&p, &t).unwrap();
                }
            }
        }
        let td = tempfile::tempdir().unwrap();
        let src =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications/inprocess/mastra-refund-desk");
        let root = td.path().join("proj");
        copy(&src, &root);
        let root = root.canonicalize().unwrap();
        let hdir = td.path().join("home");
        Home::open(&hdir).unwrap();
        let results: Vec<Result<J>> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..6)
                .map(|i| {
                    let (hdir, root) = (hdir.clone(), root.clone());
                    s.spawn(move || {
                        let home = Home::open(&hdir)?;
                        if i % 2 == 0 {
                            inspect(&home, &root, None, &|_, _, _| {})
                        } else {
                            crate::infer::resolve(&home, &root, None, false, &|_| {}).map(|r| r.report)
                        }
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for (i, r) in results.into_iter().enumerate() {
            let r = r.unwrap_or_else(|e| panic!("thread {i}: {e:#}"));
            if i % 2 == 0 {
                assert_eq!(r["problems"], json!([]), "thread {i}: {}", r["problems"]);
                assert_eq!(r["retry"], false);
                assert!(r["counts"]["tasks"].as_u64().unwrap() >= 1);
                assert_eq!(r["counts"]["agents"], 1);
            } else {
                assert!(r["active"] == true && r["dir"].is_string(), "thread {i}: {r}");
            }
        }
    }

    /// End to end: a project whose generated-declarations location cannot be written gets the
    /// "could not finish" pathway and a retry mark.
    #[test]
    fn an_onboarding_error_gives_the_could_not_finish_pathway_and_a_retry_mark() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"name":"x","dependencies":{"@mastra/core":"1.0.0"},"scripts":{"dev":"mastra dev"}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join("src/mastra/agents")).unwrap();
        std::fs::write(
            root.join("src/mastra/index.ts"),
            "import { Agent } from '@mastra/core/agent';\nexport const a = new Agent({ id: 'a', name: 'a', instructions: 'x', model: 'openai/gpt-5' });\nexport const mastra = new Mastra({ agents: { a } });\n",
        )
        .unwrap();
        let hdir = td.path().join("home");
        let home = Home::open(&hdir).unwrap();
        // Make the generated-declarations parent a file, so creating the directory fails.
        let gen_root = crate::infer::generated_root(&home, &root);
        std::fs::create_dir_all(gen_root.parent().unwrap().parent().unwrap()).unwrap();
        std::fs::write(gen_root.parent().unwrap(), b"not a directory").unwrap();
        let r = inspect(&home, &root, None, &|_, _, _| {}).unwrap();
        assert_eq!(r["retry"], true, "{r}");
        let text = r.to_string();
        assert!(text.contains("could not finish working out how to run your agent"), "{text}");
        assert!(!text.contains("found no AI agent"), "{text}");
    }
}

#[cfg(test)]
mod group_tests {
    use super::*;

    fn module(id: &str, path: &str, ecosystem: Ecosystem) -> Module {
        Module {
            id: Id::new(id).unwrap(),
            path: path.into(),
            ecosystem,
            manifests: vec![],
            toolchain: Toolchain {
                runtime: String::new(),
                version: String::new(),
                image: String::new(),
                confidence: Confidence::Certain,
                source: None,
            },
            facts: vec![],
        }
    }

    #[test]
    fn note_subjects_name_the_part_in_words_not_by_discovery_id() {
        let ms = vec![
            module("javascript:.", ".", Ecosystem::Javascript),
            module("python:services/api", "services/api", Ecosystem::Python),
            module("python:services", "services", Ecosystem::Python),
            module("generic:tools", "tools", Ecosystem::Generic),
        ];
        assert_eq!(subject_words("module javascript:.", &ms), "The JavaScript/TypeScript part at the project root");
        assert_eq!(subject_words("javascript:.", &ms), "The JavaScript/TypeScript part at the project root");
        assert_eq!(
            subject_words("javascript:.: package.json", &ms),
            "package.json in the JavaScript/TypeScript part at the project root"
        );
        // The longer id wins over its prefix.
        assert_eq!(
            subject_words("python:services/api: database schema", &ms),
            "database schema in the Python part in the folder services/api"
        );
        assert_eq!(subject_words("module python:services", &ms), "The Python part in the folder services");
        assert_eq!(subject_words("module generic:tools", &ms), "The part in the folder tools");
        // Subjects that are not discovery ids are kept as they are.
        assert_eq!(subject_words("compose", &ms), "compose");
        assert_eq!(subject_words("api.DATABASE_URL", &ms), "api.DATABASE_URL");
        assert_eq!(subject_words("module ruby:.", &ms), "module ruby:.");
    }

    #[test]
    fn suggestions_are_grouped_by_what_they_are_about() {
        let nn = RuleBody::NotNull { ns: "postgres.products".into(), column: "name".into() };
        let g = rule_group(&nn, false);
        assert_eq!(
            (g["key"].as_str(), g["title"].as_str()),
            (Some("table:postgres.products"), Some("The products table"))
        );
        let g = rule_group(&nn, true);
        assert_eq!(g["key"], "enforced:table:postgres.products");
        assert_eq!(g["title"], "The products table (already enforced by your database)");
        assert_eq!(g["enforced"], true);
        let once = RuleBody::AtMostOnceEffect { tool: Id::new("payments").unwrap(), operation: "refund".into() };
        assert_eq!(rule_group(&once, false)["title"], "Calls to payments");
    }
}
