//! `geo workload` (plan R5): import workloads from a project and run them
//! in a provisioned environment.
//!
//! Import is static: existing tests, OpenAPI documents or analyzable routes,
//! declared agent tasks (and variants typed by tool contracts), supplied
//! conversations. Developer inputs come from `.geometer/workloads.toml` or a
//! config passed explicitly (for projects Geometer must not modify).
//!
//! Running executes an ActionGraph wave by wave: HTTP nodes of a wave are
//! sent together from a driver container (one process, released by a
//! barrier), process nodes (agents, commands) run one at a time beside them
//! so provider receipts can be attributed. Each node is classified from
//! attributed committed effects (Q16); contention between workflows is
//! reported only with the application's carrier (Q14). Tool rules are
//! checked as in `geo explore`, and so are state candidates (plan R8a): the
//! observer reads the stores those rules need before and after each recipe,
//! and their findings stay candidate findings (they never fail the command)
//! until the exact rule meaning is CI-enabled in review. Timing is not
//! controlled: contention is sought with bounded repeats and the attempts are
//! reported (schedule control is R6).

use crate::decl::Declarations;
use crate::home::Home;
use anyhow::{Context, Result, anyhow, bail};
use geo_contracts::*;
use geo_env::runtime::{Env, EnvOptions, ResetControl};
use geo_env::tools::ModelMode;
use geo_workloads::classify::{NodeEvidence, classify, completion_seen, matches};
use geo_workloads::compose::{Part, compose, contention_links};
use geo_workloads::contention::{Who, contention};
use geo_workloads::import::{self, Config};
use geo_workloads::{Resolver, assemble, resolve, resolve_binding};
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const NS: &str = "workloads";

pub struct Imported {
    pub recipes: Vec<WorkloadRecipe>,
    pub facts: Vec<Fact>,
    pub gaps: Vec<Gap>,
    pub notes: Vec<String>,
    pub config: Config,
    pub config_path: Option<PathBuf>,
    pub spec: EnvironmentSpec,
    /// Service -> port of each API imported (declared or found in source).
    pub ports: BTreeMap<String, u16>,
    pub declarations: Declarations,
}

use crate::canonical_json as cj;

/// The workload configuration: the explicit file, else `workloads.toml` of the declarations directory.
pub fn load_config_in(decl: &Declarations, explicit: Option<&Path>) -> Result<(Config, Option<PathBuf>)> {
    let p = match explicit {
        Some(p) => Some(p.to_path_buf()),
        None => Some(decl.file("workloads.toml")).filter(|p| p.exists()),
    };
    match &p {
        Some(p) => Ok((
            import::parse_config(&std::fs::read_to_string(p).with_context(|| format!("{}", p.display()))?)?,
            Some(p.clone()),
        )),
        None => Ok((Config::default(), None)),
    }
}

/// Model-visible function names -> (tool, operation): operation names and
/// MCP tool names.
fn function_names(spec: &EnvironmentSpec) -> BTreeMap<String, (Id, String)> {
    let mut out = BTreeMap::new();
    for t in &spec.tools {
        for c in &t.contracts {
            out.entry(c.operation.clone()).or_insert((t.tool.clone(), c.operation.clone()));
        }
        for (k, op) in &t.routes {
            if let Some(name) = k.strip_prefix("MCP ") {
                out.entry(name.to_string()).or_insert((t.tool.clone(), op.clone()));
            }
        }
    }
    out
}

/// The declarations a workload command uses: the explicit ones, completed by what Geometer infers for the project
/// (ADR-0018; stored in the home, never in the project). Static: nothing runs.
pub fn effective_declarations(home: &Home, root: &Path, explicit: Option<&Path>) -> Result<Option<PathBuf>> {
    Ok(crate::infer::resolve(home, root, explicit, false, &|_| {})?.dir.or_else(|| explicit.map(Path::to_path_buf)))
}

/// Static import: nothing runs (the Compose model is normalized by
/// `docker compose config`, as in `geo env plan`).
pub fn import(root: &Path, config: Option<&Path>) -> Result<Imported> {
    import_with(root, config, None)
}

/// [`import`] with declarations kept outside the project (see [`crate::decl`]).
pub fn import_with(root: &Path, config: Option<&Path>, declarations: Option<&Path>) -> Result<Imported> {
    let root = root.canonicalize()?;
    let decl = Declarations::resolve(&root, declarations)?;
    let (cfg, config_path) = load_config_in(&decl, config)?;
    let graph = geo_discover::discover(&root, &Default::default())?;
    let spec = geo_env::plan::plan_with_declarations(&root, &graph, decl.for_plan())?.spec;
    let (mut recipes, mut facts) = import::tests::import(&graph);
    let mut gaps = vec![];
    let mut notes = vec![];
    // APIs: declared, or every application service with analyzable routes.
    let mut apis = cfg.api.clone();
    if apis.is_empty() {
        for s in spec.services.iter().filter(|s| s.kind == ServiceKind::Application) {
            let Some(ctx) = &s.build_context else { continue };
            match import::routes::guess_port(&root, ctx) {
                Some(port) => apis.push(import::ApiDecl {
                    service: s.id.to_string(),
                    port,
                    schema: None,
                    source: Some(ctx.clone()),
                    routes_only: true,
                }),
                None => notes.push(format!("{}: no listening port found in {ctx}; routes not analyzed", s.id)),
            }
        }
    }
    // An application that runs outside the planned environment (no Compose
    // service builds it): its routes are imported as facts and gaps only.
    if apis.is_empty() && !spec.services.iter().any(|s| s.kind == ServiceKind::Application) {
        for m in &graph.modules {
            let api = import::routes::analyze(&root, &m.path, m.id.as_str(), &cfg)?;
            if api.ops.is_empty() {
                continue;
            }
            facts.extend(api.facts.clone());
            gaps.extend(api.gaps.clone());
            gaps.push(geo_workloads::gap(
                0,
                Capability::Workloads,
                format!("module {}", m.id),
                format!(
                    "{} route(s) found, but the application runs outside the planned environment (no Compose service builds it{}): its routes are imported, not run; its existing tests run through geo run",
                    api.ops.len(),
                    import::routes::guess_port(&root, &m.path).map(|p| format!("; it listens on {p}")).unwrap_or_default()
                ),
                true,
            ));
        }
    }
    for a in &apis {
        let api = match (&a.schema, a.routes_only) {
            (Some(schema), false) => {
                let text = std::fs::read_to_string(root.join(schema)).with_context(|| schema.to_string())?;
                import::openapi::parse(&text, schema, &a.service, &cfg)?
            }
            _ => import::routes::analyze(&root, a.source.as_deref().unwrap_or("."), &a.service, &cfg)?,
        };
        let (flows, g) = import::openapi::workflows(&api, &cfg);
        facts.extend(api.facts.clone());
        gaps.extend(api.gaps.clone());
        gaps.extend(g);
        recipes.extend(flows);
    }
    // Agent tasks and their typed variants.
    let contracts: Vec<ToolContract> = spec.tools.iter().flat_map(|t| t.contracts.clone()).collect();
    let rules = crate::explore::load_rules_file(&decl.file("rules.toml"), &contracts)?;
    if let Ok(t) = std::fs::read_to_string(decl.file("tasks.toml")) {
        for task in import::tasks::parse(&t)? {
            recipes.push(import::tasks::recipe_of(&task)?);
            recipes.extend(import::tasks::generate(&task, &contracts, &rules)?);
            match cfg.principal.iter().find(|p| p.scopes.iter().any(|s| s.ends_with(":approve"))) {
                Some(p) => recipes.extend(import::tasks::approved(&task, &contracts, &rules, &cfg.actor(p))?),
                None if rules.iter().any(|r| matches!(r.meaning.body, RuleBody::CallBoundApproval { .. })) => {
                    notes.push(format!("task {}: no approver principal (a [[principal]] with an \"...:approve\" scope); approved variants not generated", task.id));
                }
                None => {}
            }
        }
    }
    // Supplied conversations.
    let names = function_names(&spec);
    for c in &cfg.conversation {
        let text = std::fs::read_to_string(decl.named(&root, &c.file)).with_context(|| c.file.clone())?;
        let imp = import::conversation::import(&text, c, &names, &contracts, &cfg)?;
        facts.extend(imp.facts);
        gaps.extend(imp.gaps);
        recipes.extend(imp.recipes);
    }
    // Renumber gaps so ids stay unique across importers.
    for (i, g) in gaps.iter_mut().enumerate() {
        g.id = Id::new(format!("workload-gap-{}", i + 1)).unwrap();
    }
    let ports = apis.iter().map(|a| (a.service.clone(), a.port)).collect();
    Ok(Imported { recipes, facts, gaps, notes, config: cfg, config_path, spec, ports, declarations: decl })
}

pub fn import_report(root: &Path, imp: &Imported) -> J {
    json!({
        "root": root.to_string_lossy(),
        "config": imp.config_path.as_ref().map(|p| p.to_string_lossy()),
        "declarations": imp.declarations.report(),
        "recipes": imp.recipes.iter().map(|r| json!({
            "id": r.id.as_str(),
            "sources": r.sources.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
            "nodes": r.graph.nodes.iter().map(|n| json!({"id": n.id.as_str(), "op": n.op.name,
                "expect": n.expect.map(|e| e.as_str()), "actor": n.actor.as_str()})).collect::<Vec<_>>(),
            "replayable": r.replayable,
        })).collect::<Vec<_>>(),
        "facts": imp.facts.iter().map(cj).collect::<Vec<_>>(),
        "gaps": imp.gaps.iter().map(cj).collect::<Vec<_>>(),
        "notes": imp.notes,
    })
}

// ------------------------------------------------------------------ run

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn text_of(v: &J) -> String {
    match v {
        J::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The request a resolved HTTP node sends.
fn http_request(n: &ActionNode, inputs: &J, cfg: &Config, ports: &BTreeMap<String, u16>) -> Result<(String, J)> {
    let (service, rest) = geo_workloads::split_op(&n.op).context("http op without service")?;
    let (method, template) = rest.split_once(' ').context("http op without method")?;
    let port = ports.get(service).copied().unwrap_or(80);
    let mut path = template.to_string();
    for (k, v) in inputs["path"].as_object().into_iter().flatten() {
        path = path.replace(&format!("{{{k}}}"), &enc(&text_of(v)));
    }
    if path.contains('{') {
        bail!("{}: unbound path parameter in {path}", n.id);
    }
    let q: Vec<String> = inputs["query"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| format!("{}={}", enc(k), enc(&text_of(v))))
        .collect();
    if !q.is_empty() {
        path = format!("{path}?{}", q.join("&"));
    }
    let mut headers = serde_json::Map::new();
    for (k, v) in inputs["header"].as_object().into_iter().flatten() {
        headers.insert(k.clone(), J::String(text_of(v)));
    }
    let cookies: Vec<String> =
        inputs["cookie"].as_object().into_iter().flatten().map(|(k, v)| format!("{k}={}", text_of(v))).collect();
    if !cookies.is_empty() {
        headers.insert("Cookie".into(), J::String(cookies.join("; ")));
    }
    if let Some(c) = &cfg.carrier {
        headers.insert(c.header.clone(), J::String(n.id.to_string()));
    }
    let form = headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v.as_str().is_some_and(|v| v.contains("urlencoded")));
    let body = match &inputs["body"] {
        J::Null => J::Null,
        J::Object(m) if form => {
            J::String(m.iter().map(|(k, v)| format!("{}={}", enc(k), enc(&text_of(v)))).collect::<Vec<_>>().join("&"))
        }
        b => {
            headers.entry("Content-Type").or_insert(J::String("application/json".into()));
            J::String(b.to_string())
        }
    };
    Ok((
        service.to_string(),
        json!({"method": method, "url": format!("http://{service}:{port}{path}"), "headers": headers, "body": body}),
    ))
}

#[derive(Default, Clone)]
struct NodeRun {
    status: Option<i64>,
    output: Option<J>,
    error: Option<String>,
    skipped: Option<String>,
    receipts: Vec<String>,
    inputs: BTreeMap<String, J>,
    ms: u64,
}

fn last_json_line(s: &str) -> Option<J> {
    s.lines().rev().find_map(|l| serde_json::from_str::<J>(l.trim()).ok().filter(|j| j.is_object() || j.is_array()))
}

/// Inputs as shown in reports: credentials never appear.
fn shown_inputs(n: &ActionNode, inputs: &BTreeMap<String, J>) -> J {
    J::Object(
        inputs
            .iter()
            .filter(|(k, _)| !k.starts_with("model."))
            .map(|(k, v)| {
                let secret =
                    matches!(n.inputs.get(k), Some(Binding::Slot { slot }) if slot.as_str().starts_with("cred/"));
                (k.clone(), if secret { J::String(format!("${{geo-secret:{}}}", k)) } else { v.clone() })
            })
            .collect(),
    )
}

pub struct RunContext<'a> {
    pub cfg: &'a Config,
    pub ports: &'a BTreeMap<String, u16>,
    pub rules: &'a [RuleVersion],
    pub log: &'a dyn Fn(&str),
}

/// Run one recipe in the environment's current trial.
pub fn run_recipe(env: &mut Env, r: &WorkloadRecipe, cx: &RunContext, trial: &str) -> Result<J> {
    let problems = geo_workloads::validate(&r.graph);
    if !problems.is_empty() {
        bail!("{}: {}", r.id, problems.join("; "));
    }
    let cfg = cx.cfg;
    let mut params = r.parameters.clone();
    params.extend(import::credentials(cfg));
    let mut outputs: BTreeMap<Id, J> = BTreeMap::new();
    let mut runs: BTreeMap<Id, NodeRun> = BTreeMap::new();
    let mut all: Vec<Observation> = env.take_observations();
    // Observer state for rules that read it (nothing is read otherwise).
    let mut state = crate::live::ObserverState::for_rules(env, cx.rules);
    state.read(env, "baseline");
    let started = Instant::now();
    for wave in geo_workloads::waves(&r.graph)? {
        let mut http: Vec<(Id, String, J)> = vec![];
        let mut procs: Vec<(Id, BTreeMap<String, J>)> = vec![];
        for nid in &wave {
            let n = geo_workloads::node(&r.graph, nid.as_str()).unwrap();
            let failed_dep = geo_workloads::deps(n).into_iter().find(|d| {
                !outputs.contains_key(d) && runs.get(d).is_some_and(|x| x.skipped.is_some() || x.error.is_some())
            });
            if let Some(d) = failed_dep {
                runs.insert(
                    nid.clone(),
                    NodeRun { skipped: Some(format!("{d} did not complete")), ..Default::default() },
                );
                continue;
            }
            let inputs = match resolve(n, &Resolver { params: &params, outputs: &outputs, seed: trial }) {
                Ok(i) => i,
                Err(e) => {
                    runs.insert(nid.clone(), NodeRun { skipped: Some(format!("{e:#}")), ..Default::default() });
                    continue;
                }
            };
            match n.op.boundary {
                Boundary::Http => match http_request(n, &assemble(&inputs), cfg, cx.ports) {
                    Ok((svc, req)) => {
                        runs.insert(nid.clone(), NodeRun { inputs: inputs.clone(), ..Default::default() });
                        http.push((nid.clone(), svc, req));
                    }
                    Err(e) => {
                        runs.insert(nid.clone(), NodeRun { skipped: Some(format!("{e:#}")), ..Default::default() });
                    }
                },
                _ => procs.push((nid.clone(), inputs)),
            }
        }
        let driver = match http.first() {
            Some((_, svc, _)) => Some(env.driver(svc)?),
            None => None,
        };
        let reqs: Vec<J> = http.iter().map(|(_, _, q)| q.clone()).collect();
        let http_results = std::thread::scope(|s| -> Result<Vec<J>> {
            let h = driver.as_ref().map(|d| s.spawn(move || geo_env::workload::batch(d, &reqs)));
            for (nid, inputs) in &procs {
                let n = geo_workloads::node(&r.graph, nid.as_str()).unwrap();
                let run = run_process(env, n, inputs, trial, cx);
                if let Some(o) = &run.output {
                    outputs.insert(nid.clone(), o.clone());
                }
                runs.insert(nid.clone(), run);
            }
            match h {
                Some(h) => h.join().map_err(|_| anyhow!("driver thread panicked"))?,
                None => Ok(vec![]),
            }
        })?;
        for ((nid, _, _), res) in http.iter().zip(http_results) {
            let run = runs.get_mut(nid).unwrap();
            if let Some(e) = res["error"].as_str() {
                run.error = Some(e.to_string());
                continue;
            }
            run.status = res["status"].as_i64();
            run.ms =
                res["ended_us"].as_u64().unwrap_or(0).saturating_sub(res["started_us"].as_u64().unwrap_or(0)) / 1000;
            let body = res["body"].as_str().unwrap_or("");
            let out = serde_json::from_str::<J>(body).unwrap_or_else(|_| json!({"text": body}));
            run.output = Some(out.clone());
            if run.status.is_some_and(|s| s < 400) {
                outputs.insert(nid.clone(), out);
            }
        }
        all.extend(env.take_observations());
    }
    // Completions: wait (bounded) for each acknowledged node's settling observation.
    let mut completion: BTreeMap<Id, (Completion, BTreeMap<String, J>, bool)> = BTreeMap::new();
    for n in &r.graph.nodes {
        let (Some(c), Some(run)) = (&n.completion, runs.get(&n.id)) else { continue };
        if run.status.is_none_or(|s| s >= 300) {
            continue;
        }
        let want: Option<BTreeMap<String, J>> = c
            .matches
            .iter()
            .map(|(k, b)| {
                resolve_binding(b, &Resolver { params: &params, outputs: &outputs, seed: trial }, "")
                    .ok()
                    .map(|v| (k.clone(), v))
            })
            .collect();
        if let Some(w) = want {
            completion.insert(n.id.clone(), (c.clone(), w, false));
        }
    }
    let bound = completion.values().map(|(c, _, _)| c.within_ms).max().unwrap_or(0);
    let deadline = Instant::now() + Duration::from_millis(bound);
    loop {
        for (c, w, seen) in completion.values_mut() {
            *seen = *seen || completion_seen(c, w, &all);
        }
        if completion.values().all(|x| x.2) || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(400));
        all.extend(env.take_observations());
    }
    std::thread::sleep(Duration::from_millis(800));
    all.extend(env.take_observations());
    let receipts = env.receipts()?;
    let approvals = env.approvals()?;
    let complete = env.observation_health().iter().all(|(_, h)| h.dropped == 0 && h.rejected.is_empty())
        && !all.iter().any(|o| o.op.name == "gateway.loss");
    let unobserved = env.unobserved_stores();
    // Attribution and classification.
    let carrier = cfg.carrier.is_some();
    let mut outcomes = vec![];
    let mut nodes_json = vec![];
    for n in &r.graph.nodes {
        let run = runs.get(&n.id).cloned().unwrap_or_default();
        let settles =
            |o: &Observation| completion.get(&n.id).is_some_and(|(c, w, _)| o.op.name == c.op.name && matches(o, w));
        let (stmts, attribution): (Vec<&Observation>, Attribution) = if carrier {
            (all.iter().filter(|o| o.action.as_ref().is_some_and(|a| a == &n.id)).collect(), Attribution::Carrier)
        } else {
            // Window attribution: statements carrying one of this node's
            // distinctive input values, except the completion itself.
            let vals: Vec<String> = run
                .inputs
                .iter()
                .filter(|(k, _)| !k.starts_with("header.") && !k.starts_with("model."))
                .map(|(_, v)| text_of(v))
                .filter(|v| v.len() >= 4)
                .collect();
            let hit = |o: &Observation| {
                let text = String::from_utf8_lossy(&Value::Map(o.values.clone()).encode()).into_owned();
                o.op.boundary == Boundary::Sql && vals.iter().any(|v| text.contains(&format!("\"{v}\"")))
            };
            (all.iter().filter(|o| hit(o) && !settles(o)).collect(), Attribution::Window)
        };
        let outcome = if run.skipped.is_some() || run.error.is_some() {
            None
        } else {
            Some(classify(&NodeEvidence {
                node: n,
                status: run.status,
                statements: stmts,
                all: &all,
                new_receipts: run.receipts.len() as u64,
                completion: completion.get(&n.id).map(|x| x.2),
                attribution,
                complete,
                unobserved: &unobserved,
            }))
        };
        if let Some(o) = &outcome {
            outcomes.push(o.clone());
        }
        let mut out = run.output.clone().unwrap_or(J::Null);
        if out.to_string().len() > 4000 {
            out = json!({"truncated": out.to_string()[..4000]});
        }
        nodes_json.push(json!({
            "id": n.id.as_str(), "workflow": n.workflow.as_ref().map(|w| w.as_str()), "actor": n.actor.as_str(),
            "op": n.op.name, "source": n.source.map(|s| s.as_str()), "inputs": shown_inputs(n, &run.inputs),
            "status": run.status, "ms": run.ms, "output": out, "error": run.error, "skipped": run.skipped,
            "receipts": run.receipts, "outcome": outcome.as_ref().map(cj),
        }));
    }
    let who: BTreeMap<String, Who> = r
        .graph
        .nodes
        .iter()
        .map(|n| {
            (
                n.id.to_string(),
                Who {
                    node: n.id.clone(),
                    workflow: n.workflow.clone().unwrap_or_else(|| r.id.clone()),
                    actor: n.actor.clone(),
                },
            )
        })
        .collect();
    let contended = if carrier { contention(&all, &who) } else { vec![] };
    state.read(env, "final");
    let tools = env.tool_contracts();
    let checks: Vec<CheckResult> = cx
        .rules
        .iter()
        .map(|rule| {
            geo_rules::evaluate(
                rule,
                &geo_rules::Inputs {
                    observations: &all,
                    keys: &state.keys,
                    snapshots: &state.snapshots,
                    tools: &tools,
                    receipts: &receipts,
                    approvals: &approvals,
                    settled: true,
                    complete,
                },
            )
        })
        .collect();
    let findings: Vec<J> = cx
        .rules
        .iter()
        .zip(&checks)
        .filter(|(_, c)| c.verdict == CheckVerdict::Violated)
        .map(|(rule, c)| json!({"rule": rule.id.as_str(), "intent": rule.intent.as_str(), "detail": c.detail}))
        .collect();
    Ok(json!({
        "recipe": r.id.as_str(),
        "trial": trial,
        "sources": r.sources.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        "nodes": nodes_json,
        "outcomes": outcomes.iter().map(cj).collect::<Vec<_>>(),
        "contention": contended.iter().map(cj).collect::<Vec<_>>(),
        "contention_note": if carrier { J::Null } else { J::String("the application does not carry node ids to its stores: effects are attributed by entity values only and contention between workflows is not claimed".into()) },
        "checks": checks.iter().map(cj).collect::<Vec<_>>(),
        "findings": findings,
        "effects": receipts.len(),
        "complete_evidence": complete,
        "unobserved": unobserved,
        "elapsed_ms": started.elapsed().as_millis() as u64,
        "gaps": r.gaps.iter().map(cj).collect::<Vec<_>>(),
        "evidence": r.evidence.iter().map(cj).collect::<Vec<_>>(),
        "observer_state": if state.namespaces.is_empty() { J::Null } else { json!({"namespaces": state.namespaces, "notes": state.notes, "snapshots": state.snapshots.len()}) },
    }))
}

fn run_process(env: &Env, n: &ActionNode, inputs: &BTreeMap<String, J>, _trial: &str, cx: &RunContext) -> NodeRun {
    let mut run = NodeRun { inputs: inputs.clone(), ..Default::default() };
    let t0 = Instant::now();
    let result = (|| -> Result<(i64, J, Vec<String>)> {
        let before: BTreeSet<String> = env.receipts()?.iter().map(|r| r.id.to_string()).collect();
        let (service, rest) = geo_workloads::split_op(&n.op).context("process op without service")?;
        let (code, stdout) = if service == "approve" {
            // `approve:<tool>.<operation>`: the actor is the approval authority's approver.
            let (tool, op) = rest.split_once('.').context("approve op is approve:<tool>.<operation>")?;
            let call = assemble(inputs)["call"].clone();
            if call.is_null() {
                bail!("approve needs input call");
            }
            let approver = n.actor.as_str().rsplit('/').next().unwrap_or(n.actor.as_str()).to_string();
            let id = env.approve(tool, op, &call, &approver)?;
            (0, json!({"approval": id, "call": call, "approver": approver}).to_string())
        } else {
            let vars: BTreeMap<String, String> = inputs
                .iter()
                .filter_map(|(k, v)| k.strip_prefix("vars.").map(|k| (k.to_string(), text_of(v))))
                .collect();
            let input = assemble(inputs)["input"].clone();
            let input = match input {
                J::String(s) => J::String(import::conversation::substitute(&s, &vars)),
                other => other,
            };
            if let Some(script) = inputs.get("model.script") {
                let turns: J = serde_json::from_str(&import::conversation::substitute(&script.to_string(), &vars))?;
                let model = env.spec.models.first().context("a scripted conversation needs a declared model")?;
                env.load_model_script(model.id.as_str(), input.as_str().unwrap_or_default(), &turns)?;
            }
            let cmd = rest.replace("{input}", &shell_quote(&input.to_string()));
            let cmd = format!("GEO_ACTION={} {cmd}", shell_quote(n.id.as_str()));
            (cx.log)(&format!("  {} runs {}", n.id, service));
            let (code, out, err) = env.exec_status(service, &cmd)?;
            if code != 0 {
                (cx.log)(&format!("  {} exited {code}: {}", n.id, err.lines().last().unwrap_or("")));
            }
            (code, out)
        };
        let mut after: Vec<String> =
            env.receipts()?.iter().map(|r| r.id.to_string()).filter(|id| !before.contains(id)).collect();
        if service == "approve" {
            // The approval the authority issued is this node's effect.
            let out: J = serde_json::from_str(&stdout)?;
            after.extend(out["approval"].as_str().map(|a| format!("approval:{a}")));
        }
        let output = if service == "approve" {
            serde_json::from_str(&stdout)?
        } else {
            last_json_line(&stdout).unwrap_or_else(|| json!({"text": stdout.chars().take(2000).collect::<String>()}))
        };
        Ok((code, output, after))
    })();
    run.ms = t0.elapsed().as_millis() as u64;
    match result {
        Ok((code, out, receipts)) => {
            run.status = Some(code);
            run.output = Some(out);
            run.receipts = receipts;
        }
        Err(e) => run.error = Some(format!("{e:#}")),
    }
    // A failed process produces no output for consumers.
    if run.status.is_some_and(|c| c != 0) {
        let o = run.output.take();
        run.output = None;
        run.error = Some(format!(
            "exit {}: {}",
            run.status.unwrap(),
            o.map(|o| o.to_string()).unwrap_or_default().chars().take(300).collect::<String>()
        ));
    }
    run
}

// ----------------------------------------------------------- campaign

pub struct RunOptions {
    /// Recipe ids (a trailing `*` matches a prefix).
    pub recipes: Vec<String>,
    /// Groups of recipe ids composed into one graph each.
    pub compose: Vec<Vec<String>>,
    /// Bounded attempts per recipe.
    pub repeat: usize,
    /// Stop repeating once real contention was observed.
    pub until_contention: bool,
    pub config: Option<PathBuf>,
    /// Declarations directory standing in for the project's `.geometer/`.
    pub declarations: Option<PathBuf>,
}

fn select<'a>(all: &'a [WorkloadRecipe], pat: &str) -> Vec<&'a WorkloadRecipe> {
    match pat.strip_suffix('*') {
        Some(p) => all.iter().filter(|r| r.id.as_str().starts_with(p)).collect(),
        None => all.iter().filter(|r| r.id.as_str() == pat).collect(),
    }
}

/// The recipe run by another declared test principal: every
/// authenticated actor becomes that principal, with its credential.
pub fn as_principal(r: &WorkloadRecipe, cfg: &Config, principal: &str) -> Result<WorkloadRecipe> {
    let p =
        cfg.principal.iter().find(|p| p.id == principal).with_context(|| format!("no [[principal]] {principal}"))?;
    let a = cfg.actor(p);
    let mut out = r.clone();
    let old: Vec<Id> = out.graph.actors.iter().filter(|x| x.authority.is_some()).map(|x| x.id.clone()).collect();
    if old.is_empty() {
        bail!("{} has no authenticated actor to replace", r.id);
    }
    out.graph.actors.retain(|x| x.authority.is_none());
    out.graph.actors.push(a.clone());
    // cred/<old> -> cred/<new>; a cookie credential cred/<old>/<name> -> cred/<new>/<name>.
    let remap = |slot: &Id| -> Option<Id> {
        let rest = slot.as_str().strip_prefix("cred/")?;
        Some(match rest.split_once('/') {
            Some((_, name)) => Id::new(format!("cred/{}/{name}", p.id)).ok()?,
            None => Id::new(format!("cred/{}", p.id)).ok()?,
        })
    };
    let mut added = BTreeSet::new();
    for n in &mut out.graph.nodes {
        if old.contains(&n.actor) {
            n.actor = a.id.clone();
            let bindings = n.inputs.values_mut().chain(n.completion.iter_mut().flat_map(|c| c.matches.values_mut()));
            for b in bindings {
                if let Binding::Slot { slot } = b
                    && let Some(new) = remap(slot)
                {
                    added.insert(new.clone());
                    *b = Binding::Slot { slot: new };
                }
            }
        }
    }
    for c in added {
        if !out.graph.slots.iter().any(|s| s.id == c) {
            out.graph.slots.push(geo_workloads::slot(c.as_str(), "secret"));
        }
    }
    let used: BTreeSet<Id> = out
        .graph
        .nodes
        .iter()
        .flat_map(|n| n.inputs.values().chain(n.completion.iter().flat_map(|c| c.matches.values())))
        .filter_map(|b| match b {
            Binding::Slot { slot } => Some(slot.clone()),
            _ => None,
        })
        .collect();
    out.graph.slots.retain(|s| !s.id.as_str().starts_with("cred/") || used.contains(&s.id));
    out.id = Id::new(format!("{}@as-{principal}", r.id))?;
    Ok(out)
}

fn parse_value(v: &str) -> Value {
    serde_json::from_str::<J>(v).map(|j| geo_workloads::value(&j)).unwrap_or_else(|_| Value::str(v))
}

/// A recipe id with modifiers, each `@<name>[=<arg>]`:
///   consume                 take the entities it would create from an earlier workflow
///   as=<principal>          run as another declared test principal
///   retry=<node>[:<expect>] repeat a node with the same inputs (default idempotent_noop)
///   with=<input>:<value>    set an input on every node that has it (value JSON or text)
///   expect=<node>:<outcome> what the node is expected to do (Q16 classes)
/// `from=<input>=<k>:<node>:<path>` (composition only) takes an input from the
/// output of workflow k's node.
/// `@from`: (input, source workflow number, node, output path).
pub type From = (String, usize, String, Vec<String>);

pub fn modified(imp: &Imported, spec: &str) -> Result<(WorkloadRecipe, Vec<From>)> {
    let mut it = spec.split('@');
    let rid = it.next().unwrap_or_default();
    let mut r = imp.recipes.iter().find(|r| r.id.as_str() == rid).with_context(|| format!("no recipe {rid}"))?.clone();
    let mut froms = vec![];
    for m in it {
        match m.split_once('=') {
            None if m == "consume" => r = geo_workloads::compose::as_consumer(&r),
            Some(("as", p)) => r = as_principal(&r, &imp.config, p)?,
            Some(("retry", arg)) => {
                let (node, expect) = arg.split_once(':').unwrap_or((arg, "idempotent_noop"));
                let e = Expectation::parse(expect).with_context(|| format!("unknown expectation {expect}"))?;
                r = geo_workloads::compose::with_retry(&r, node, e)?;
            }
            Some(("with", arg)) => {
                let (input, v) =
                    arg.split_once(':').with_context(|| format!("@with={arg}: expected <input>:<value>"))?;
                let mut hit = false;
                for n in &mut r.graph.nodes {
                    if n.inputs.contains_key(input) || n.inputs.keys().any(|k| input.starts_with(&format!("{k}."))) {
                        n.inputs.insert(input.to_string(), Binding::Literal { value: parse_value(v) });
                        hit = true;
                    }
                }
                if !hit {
                    bail!("{spec}: no node has input {input}");
                }
            }
            Some(("expect", arg)) => {
                let (node, e) =
                    arg.split_once(':').with_context(|| format!("@expect={arg}: expected <node>:<expectation>"))?;
                let e = Expectation::parse(e).with_context(|| format!("unknown expectation {e}"))?;
                let n = r
                    .graph
                    .nodes
                    .iter_mut()
                    .find(|n| n.id.as_str() == node)
                    .with_context(|| format!("{spec}: no node {node}"))?;
                n.expect = Some(e);
            }
            Some(("from", arg)) => {
                let (input, src) = arg.split_once('=').with_context(|| format!("@from={arg}"))?;
                let mut p = src.splitn(3, ':');
                let (k, node, path) = (p.next(), p.next(), p.next());
                let (Some(k), Some(node), Some(path)) = (k, node, path) else {
                    bail!("@from={arg}: expected <input>=<k>:<node>:<path>")
                };
                froms.push((
                    input.to_string(),
                    k.parse::<usize>()?,
                    node.to_string(),
                    path.split('.').map(str::to_string).collect(),
                ));
            }
            _ => bail!("{spec}: unknown modifier @{m}"),
        }
    }
    if !froms.is_empty() || spec.contains('@') {
        r.id = Id::new(
            spec.replace(['@', '=', ':', ','], "-")
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || "._-/".contains(*c))
                .take(180)
                .collect::<String>(),
        )?;
    }
    Ok((r, froms))
}

/// Compose recipes into one graph, linking shared entities automatically
/// (see `modified` for per-item modifiers).
pub fn compose_ids(imp: &Imported, ids: &[String]) -> Result<(WorkloadRecipe, Vec<String>)> {
    let mut rs: Vec<WorkloadRecipe> = vec![];
    let mut froms = vec![];
    for (k, spec) in ids.iter().enumerate() {
        let (r, f) = modified(imp, spec)?;
        froms.extend(f.into_iter().map(|x| (k, x)));
        rs.push(r);
    }
    let names: Vec<String> = ids
        .iter()
        .enumerate()
        .map(|(k, spec)| {
            let base = spec.split('@').next().unwrap_or("w");
            format!("w{}-{}", k + 1, base.rsplit('.').next().unwrap_or("w"))
        })
        .collect();
    let parts: Vec<Part> = rs.iter().zip(&names).map(|(r, n)| Part { workflow: n, recipe: r }).collect();
    let (links, notes) = contention_links(&parts);
    let id = format!("composed.{}", names.join("+"));
    let mut out = compose(&id, &parts, &links)?;
    // Explicit hand-offs between workflows.
    for (k, (input, src, node, path)) in froms {
        let from = Id::new(format!(
            "{}/{node}",
            names.get(src.wrapping_sub(1)).with_context(|| format!("@from: no workflow {src}"))?
        ))?;
        if geo_workloads::node(&out.graph, from.as_str()).is_none() {
            bail!("@from: no node {from}");
        }
        for n in out.graph.nodes.iter_mut().filter(|n| n.workflow.as_ref().is_some_and(|w| w.as_str() == names[k])) {
            n.inputs.insert(input.clone(), Binding::Output { node: from.clone(), path: path.clone() });
        }
    }
    let problems = geo_workloads::validate(&out.graph);
    if !problems.is_empty() {
        bail!("{}", problems.join("; "));
    }
    Ok((out, notes))
}

fn provision(home: &Home, root: &Path, decl: &Declarations, owner: &str, log: &dyn Fn(&str)) -> Result<Env> {
    let graph = geo_discover::discover(root, &Default::default())?;
    let planned = crate::envs::plan_for_runs(root, &graph, decl.for_plan())?;
    let files = geo_discover::snapshot_files(root)?;
    let mut o = EnvOptions::new(&home.host_id, owner);
    o.pull_ledger = Some(home.pull_ledger());
    o.secret_vault = Some(home.secret_vault());
    o.tls_dir = Some(home.tls_dir()); // R11: the per-environment test CA lives in the home
    o.secrets = planned.secrets;
    // An application Geometer runs from the project's own toolchain image applies migrations and a seed when it
    // starts, so the state it leaves in the database (migration timestamps, generated ids) is not necessarily the
    // same twice: provisioning checks that once and resets such a service by recreating it. Other environments
    // keep the cheaper path.
    o.verify_determinism = planned.spec.services.iter().any(|s| {
        s.kind == ServiceKind::Application
            && s.build_dockerfile.as_deref().is_some_and(|d| d.ends_with(geo_infer::webapp::DOCKERFILE_SUFFIX))
    });
    o.gateways = true;
    o.model_mode = ModelMode::Record;
    // Compiling, migrating and seeding the application happens inside its start.
    o.ready_timeout = o.ready_timeout.max(Duration::from_secs(300));
    let mut env = Env::provision(root, &files, planned.spec, o, log)?;
    env.attach_observers()?;
    Ok(env)
}

fn hex_now() -> String {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    Digest::of(format!("{n}-{}", std::process::id()).as_bytes()).hex().to_string()
}

/// Provision once, run each selected recipe (and composition) from a clean
/// reset, up to `repeat` attempts each.
pub fn run(home: &Home, root: &Path, opts: &RunOptions, log: &dyn Fn(&str)) -> Result<J> {
    let root = root.canonicalize()?;
    // The recipes a caller names (a readiness plan, `--recipe`) come from the declarations completed by inference.
    let declarations = effective_declarations(home, &root, opts.declarations.as_deref())?;
    let imp = import_with(&root, opts.config.as_deref(), declarations.as_deref())?;
    let mut selected: Vec<(WorkloadRecipe, Vec<String>)> = vec![];
    for p in &opts.recipes {
        if p.contains('@') {
            selected.push((modified(&imp, p)?.0, vec![]));
            continue;
        }
        let s = select(&imp.recipes, p);
        if s.is_empty() {
            bail!("no recipe matches {p} (see geo workload import)");
        }
        selected.extend(s.into_iter().map(|r| (r.clone(), vec![])));
    }
    for g in &opts.compose {
        selected.push(compose_ids(&imp, g)?);
    }
    if selected.is_empty() {
        bail!("nothing selected: pass --recipe or --compose");
    }
    let contracts: Vec<ToolContract> = imp.spec.tools.iter().flat_map(|t| t.contracts.clone()).collect();
    let mut rules = crate::explore::load_rules_file(&imp.declarations.file("rules.toml"), &contracts)?;
    // State candidates read observer state as in geo explore (plan R8a);
    // they gate only once CI-enabled for their exact meaning.
    let rules_file = imp.declarations.file("rules.toml");
    for r in crate::rules::explore_rules_with(home, &root, &imp.spec, &rules_file)? {
        let reads_state = !crate::rules::state_namespaces(std::slice::from_ref(&r)).is_empty();
        if reads_state && !rules.iter().any(|x| x.digest == r.digest) {
            rules.push(r);
        }
    }
    let id = format!("workload-{}", &hex_now()[..12]);
    // Announced first, so a check can match the containers this run starts while it runs.
    log(&format!("run id {id}"));
    let mut env = provision(home, &root, &imp.declarations, &id, log)?;
    let cx = RunContext { cfg: &imp.config, ports: &imp.ports, rules: &rules, log };
    let result = (|| -> Result<Vec<J>> {
        let mut runs = vec![];
        let mut first = true;
        for (r, notes) in &selected {
            let mut attempts = vec![];
            for attempt in 1..=opts.repeat.max(1) {
                if !first {
                    let rc = env.reset(&ResetControl::default(), log)?;
                    if !rc.complete {
                        bail!(
                            "reset incomplete; no further trials: {:?}",
                            rc.participants.iter().filter(|p| !p.verified).collect::<Vec<_>>()
                        );
                    }
                }
                first = false;
                env.permit_trial()?;
                let trial = format!("{id}-g{}", env.state.generation);
                log(&format!("trial {trial}: {} (attempt {attempt})", r.id));
                let mut rep = run_recipe(&mut env, r, &cx, &trial)?;
                rep["attempt"] = json!(attempt);
                let real = rep["contention"].as_array().is_some_and(|c| c.iter().any(|x| x["strength"] == "real"));
                let broken = rep["nodes"]
                    .as_array()
                    .is_some_and(|ns| ns.iter().any(|n| !n["skipped"].is_null() || !n["error"].is_null()));
                attempts.push(rep);
                if !opts.until_contention || real || broken {
                    break;
                }
            }
            runs.push(json!({"recipe": r.id.as_str(), "composition_notes": notes, "graph": cj(&r.graph), "attempts": attempts}));
        }
        Ok(runs)
    })();
    let problems = env.teardown(true);
    let runs = result?;
    let report = json!({
        "id": id, "root": root.to_string_lossy(), "declarations": imp.declarations.report(), "runs": runs, "cleanup_problems": problems,
        "search": "each selected workload from a clean reset; timing is not controlled (bounded repeats; schedule control is R6)",
    });
    home.store.put_kv(NS, &id, &serde_json::to_vec(&report)?)?;
    Ok(report)
}
