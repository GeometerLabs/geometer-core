//! Zero-configuration onboarding, host side (ADR-0018).
//!
//! A project with no `.geometer/` declarations is explored the same way as
//! one with them: [`resolve`] runs the static inference of `geo-infer` (files
//! only), optionally refines it with traffic observed in one baseline trial
//! ([`observe`]), and writes the result as a *generated declarations
//! directory* in the Geometer home, keyed by the project revision (and the
//! declarations and answers it was built from). That directory is handed on
//! exactly like `--declarations`, so plan, Explore, replay, workloads and digest
//! pinning are unchanged, and the project is never written. Explicit
//! declarations win: the generated tools/tasks files are the declared text with
//! inferred blocks appended for what it does not cover, and a merge report lists
//! what was declared, inferred, in conflict, and skipped.
//!
//! Setup interventions are recorded in the home (questions shown, answers
//! given): R12 measures them.

use crate::decl::Declarations;
use crate::home::Home;
use anyhow::{Context, Result};
use geo_infer::{Answers, Declared, Observed, Project, Svc};
use serde_json::{Value as J, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const NS_ANSWERS: &str = "onboarding-answers";
pub const NS_OBSERVED: &str = "onboarding-observed";
pub const NS_INTERVENTIONS: &str = "onboarding-interventions";
/// Ask once (ADR-0025): the digest of each question as it was shown and as it was answered, so an answer
/// keeps settling its question for later revisions until the facts the question rests on change.
pub const NS_DIGESTS: &str = "onboarding-answer-facts";
/// Environment fallbacks: a project revision whose own Dockerfile was built and failed (the tail of the
/// build output), so the Action image it also offers is used instead (see [`note_dockerfile_failure`]).
pub const NS_ENV_FALLBACK: &str = "onboarding-env-fallback";

/// The outcome of onboarding one project.
pub struct Resolved {
    /// The declarations directory to use instead of the project's own (None: use it as it is).
    pub dir: Option<PathBuf>,
    /// The report (facts, question, merge report, interventions); see [`report_schema`].
    pub report: J,
}

fn hex12(parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p);
    }
    hex::encode(&h.finalize()[..8])
}

fn root_key(root: &Path) -> String {
    root.to_string_lossy().into_owned()
}

/// Answers the user gave for a project (`question item id -> answer`).
pub fn answers(home: &Home, root: &Path) -> Answers {
    home.store
        .get_kv(NS_ANSWERS, &root_key(root))
        .ok()
        .flatten()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// What a question rests on: its id, wording and reason (they name the host, the tool or the module).
fn item_digest(i: &geo_infer::QuestionItem) -> String {
    hex12(&[i.id.as_bytes(), i.ask.as_bytes(), i.why.as_bytes()])
}

fn digests(home: &Home, root: &Path) -> J {
    home.store
        .get_kv(NS_DIGESTS, &root_key(root))
        .ok()
        .flatten()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| json!({"shown": {}, "answered": {}}))
}

fn put_digests(home: &Home, root: &Path, d: &J) {
    let _ = home.store.put_kv(NS_DIGESTS, &root_key(root), &serde_json::to_vec(d).unwrap_or_default());
}

/// The answers that still settle their question: an answer given for facts that have since changed (the
/// question is worded for another host, module or tool) is set aside and the question is asked again; an
/// answer whose question has not changed is never asked again, for any later revision. Returns the live
/// answers and the ids set aside.
fn live_answers(home: &Home, root: &Path, project: &Project, declared: &Declared) -> (Answers, Vec<String>) {
    let all = answers(home, root);
    if all.is_empty() {
        return (all, vec![]);
    }
    let current: BTreeMap<String, String> = geo_infer::infer(project, declared, &Answers::new(), &[], true)
        .question
        .map(|q| q.items.iter().map(|i| (i.id.clone(), item_digest(i))).collect())
        .unwrap_or_default();
    let mut d = digests(home, root);
    let (mut live, mut stale, mut changed) = (Answers::new(), vec![], false);
    for (id, text) in all {
        match (d["answered"].get(&id).and_then(|v| v.as_str()).map(String::from), current.get(&id)) {
            // Answered for exactly this question.
            (Some(then), Some(now)) if &then == now => {}
            // Answered for a question that no longer reads the same.
            (Some(_), Some(_)) => {
                stale.push(id);
                continue;
            }
            // Its question is not raised without the answer (it settled something else): kept as it is.
            (_, None) => {}
            // An answer given before digests existed, or by `--answer`: it settles the question as it reads now.
            (None, Some(now)) => {
                d["answered"][&id] = json!(now);
                changed = true;
            }
        }
        live.insert(id, text);
    }
    if changed {
        put_digests(home, root, &d);
    }
    (live, stale)
}

/// Record an answer (a counted setup intervention). An empty answer takes the suggested default.
pub fn answer(home: &Home, root: &Path, id: &str, text: &str) -> Result<()> {
    let root = root.canonicalize()?;
    // The answer settles the question as it was shown.
    let mut dg = digests(home, &root);
    if let Some(shown) = dg["shown"].get(id).cloned() {
        dg["answered"][id] = shown;
        put_digests(home, &root, &dg);
    }
    let mut a = answers(home, &root);
    a.insert(id.to_string(), text.trim().to_string());
    home.store.put_kv(NS_ANSWERS, &root_key(&root), &serde_json::to_vec(&a)?)?;
    let mut iv = interventions(home, &root);
    iv["answers"][id] = json!({"answer": text.trim(), "at_ms": crate::app::jobs::now_ms()});
    home.store.put_kv(NS_INTERVENTIONS, &root_key(&root), &serde_json::to_vec(&iv)?)?;
    Ok(())
}

/// Forget an answer (the user changed their mind); not a new intervention.
pub fn forget(home: &Home, root: &Path, id: &str) -> Result<()> {
    let root = root.canonicalize()?;
    let mut a = answers(home, &root);
    a.remove(id);
    home.store.put_kv(NS_ANSWERS, &root_key(&root), &serde_json::to_vec(&a)?)?;
    Ok(())
}

/// The recorded setup interventions of a project: questions shown and answers given.
pub fn interventions(home: &Home, root: &Path) -> J {
    home.store
        .get_kv(NS_INTERVENTIONS, &root_key(root))
        .ok()
        .flatten()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| json!({"questions_shown": {}, "answers": {}}))
}

fn note_questions_shown(home: &Home, root: &Path, ids: &[String], items: &[geo_infer::QuestionItem]) {
    let mut dg = digests(home, root);
    for i in items {
        dg["shown"][&i.id] = json!(item_digest(i));
    }
    put_digests(home, root, &dg);
    let mut iv = interventions(home, root);
    let mut changed = false;
    for id in ids {
        if iv["questions_shown"].get(id).is_none() {
            iv["questions_shown"][id] = json!(crate::app::jobs::now_ms());
            changed = true;
        }
    }
    if changed {
        let _ = home.store.put_kv(NS_INTERVENTIONS, &root_key(root), &serde_json::to_vec(&iv).unwrap_or_default());
    }
}

fn read_opt(p: &Path) -> Option<String> {
    std::fs::read_to_string(p).ok()
}

/// The planned services as inference sees them.
fn project_of(
    home: &Home,
    rev: &str,
    root: &Path,
    spec: &geo_contracts::EnvironmentSpec,
    graph: &geo_contracts::ProjectGraph,
) -> Project {
    use geo_contracts::ServiceKind;
    Project {
        dockerfile_failed: home
            .store
            .get_kv(NS_ENV_FALLBACK, &format!("{}\u{1f}{rev}", root_key(root)))
            .ok()
            .flatten()
            .map(|b| String::from_utf8_lossy(&b).into_owned()),
        root: root.to_path_buf(),
        has_compose: spec.source.starts_with("compose:"),
        web_apps: web_apps(root, spec, graph),
        services: spec
            .services
            .iter()
            .map(|s| Svc {
                id: s.id.to_string(),
                application: s.kind == ServiceKind::Application,
                context: s.build_context.clone(),
                dockerfile: s.build_dockerfile.clone(),
                env: s.env.clone(),
                command: s.command.clone(),
                aliases: s.aliases.clone(),
            })
            .collect(),
    }
}

/// Modules that can be run as a web application when the project has no Compose file or Dockerfile: a `launch`
/// target, a port the source says it listens on and routes the importer can read. The commands are the targets
/// discovery already found for the module's tests; the backing services and the variables that reach them are
/// the plan's (the same ones `geo run` binds for the tests).
fn web_apps(
    root: &Path,
    spec: &geo_contracts::EnvironmentSpec,
    graph: &geo_contracts::ProjectGraph,
) -> Vec<geo_infer::WebApp> {
    use geo_contracts::{ServiceKind, TargetKind};
    if spec.source.starts_with("compose:")
        || ["Dockerfile", "docker/Dockerfile", "Dockerfile.agent"].iter().any(|f| root.join(f).is_file())
    {
        return vec![];
    }
    let backing: Vec<geo_infer::Backing> = spec
        .services
        .iter()
        .filter(|s| s.kind == ServiceKind::Recipe)
        .map(|s| geo_infer::Backing {
            id: s.id.to_string(),
            image: s.image.clone(),
            env: s.env.clone(),
            why: s.facts.first().map(|f| f.detail.clone()).unwrap_or_default(),
            at: s.facts.first().map(|f| f.span.path.clone()).unwrap_or_default(),
        })
        .collect();
    let mut bindings: BTreeMap<String, String> = BTreeMap::new();
    for b in &spec.bindings {
        bindings.entry(b.variable.clone()).or_insert_with(|| b.value.clone());
    }
    let mut out = vec![];
    for m in &graph.modules {
        let of = |k: TargetKind| -> Vec<&geo_contracts::Target> {
            let mut v: Vec<_> = graph.targets.iter().filter(|t| t.module == m.id && t.kind == k).collect();
            v.sort_by_key(|t| t.cwd.matches('/').count());
            v
        };
        let cmds = |k: TargetKind| of(k).into_iter().map(|t| (t.cwd.clone(), t.command.clone())).collect::<Vec<_>>();
        let Some(launch) = of(TargetKind::Launch).into_iter().next() else { continue };
        let Some(port) = geo_workloads::import::routes::guess_port(root, &m.path) else { continue };
        let routes = geo_workloads::import::routes::analyze(root, &m.path, m.id.as_str(), &Default::default());
        if routes.map(|r| r.ops.is_empty()).unwrap_or(true) {
            continue;
        }
        out.push(geo_infer::WebApp {
            module: m.id.to_string(),
            path: m.path.clone(),
            ecosystem: format!("{:?}", m.ecosystem).to_ascii_lowercase(),
            image: m.toolchain.image.clone(),
            install: cmds(TargetKind::Install),
            generate: cmds(TargetKind::Generate),
            migrate: cmds(TargetKind::Migrate),
            seed: cmds(TargetKind::Seed),
            launch: launch.command.clone(),
            launch_cwd: launch.cwd.clone(),
            port,
            port_at: m.path.clone(),
            at: m.manifests.first().cloned().unwrap_or_default(),
            bindings: bindings.clone(),
            build_env: bindings.clone(),
            backing: backing.clone(),
        });
    }
    out
}

/// What a baseline trial of this revision saw, and whether one has been run (a trial that saw
/// nothing is still a trial: what it did not reveal is then asked).
fn observed_of(home: &Home, root: &Path, key: &str) -> (Vec<Observed>, bool) {
    let v: Option<J> = home
        .store
        .get_kv(NS_OBSERVED, &format!("{}\u{1f}{key}", root_key(root)))
        .ok()
        .flatten()
        .and_then(|b| serde_json::from_slice(&b).ok());
    match v {
        Some(v) => (serde_json::from_value(v["calls"].clone()).unwrap_or_default(), v["probed"] == true),
        None => (vec![], false),
    }
}

/// Servers that listed their tools to `geo mcp proxy` while the person used them, and that the sandbox did not list
/// (a package that needs the network, a credential): their catalogue is the listing (ADR-0053). Read every time, so a
/// new catalogue changes the inferred declarations and, with them, the suggested rules.
fn add_catalogues(home: &Home, root: &Path, observed: &mut Vec<Observed>) {
    for c in crate::mcp_state::load_catalogues(&home.dir, root) {
        let name = c["server"].as_str().unwrap_or_default().to_string();
        if !name.is_empty() && !observed.iter().any(|o| o.mcp_server.as_deref() == Some(name.as_str())) {
            observed.push(Observed {
                mcp_server: Some(name),
                mcp_listed: crate::mcp_state::listing_of(&c),
                matched: true,
                ..Default::default()
            });
        }
    }
}

/// Where generated declarations live for a project.
pub fn generated_root(home: &Home, root: &Path) -> PathBuf {
    home.dir.join("onboarding").join(hex12(&[root_key(root).as_bytes()])).join("declarations")
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)?.flatten() {
        let p = e.path();
        let name = e.file_name();
        let dest = to.join(&name);
        if p.is_dir() {
            if name == crate::decl::REGRESSIONS_DIR {
                continue;
            }
            copy_dir(&p, &dest)?;
        } else if name != "inference.json" {
            std::fs::copy(&p, &dest)?;
        }
    }
    Ok(())
}

fn append_blocks(declared: Option<&str>, inferred: &str) -> String {
    match declared {
        Some(d) if !d.trim().is_empty() => {
            format!(
                "{}\n\n# ---- inferred by Geometer: candidates, not reviewed; declared entries above win ----\n{inferred}",
                d.trim_end()
            )
        }
        _ => format!(
            "# Inferred by Geometer from this project's code, descriptions and observed traffic.\n# Candidates: nothing here has been reviewed. Delete or edit freely; declared entries win.\n\n{inferred}"
        ),
    }
}

/// Run inference for a project and materialize the generated declarations (see the module docs).
///
/// `observe`: when inference has tools it has not seen traffic for and a runnable task, run one
/// baseline trial through the gateways and refine (needs Docker).
pub fn resolve(
    home: &Home,
    root: &Path,
    explicit: Option<&Path>,
    observe: bool,
    log: &dyn Fn(&str),
) -> Result<Resolved> {
    let root = root.canonicalize()?;
    let decl = Declarations::resolve(&root, explicit)?;
    let decisions = crate::run::load_decisions(home, &root)?;
    let graph = geo_discover::discover(&root, &decisions)?;
    // Plan without inferred tools: services and their environments are the evidence.
    let planned = crate::envs::plan_for_runs(&root, &graph, decl.for_plan()).context("planning for onboarding")?;
    resolve_planned(home, &root, &decl, &graph, &planned.spec, observe, log)
}

/// [`resolve`] for a caller that has already read the project and planned it with the
/// declarations it has (readiness).
pub fn resolve_planned(
    home: &Home,
    root: &Path,
    decl: &Declarations,
    graph: &geo_contracts::ProjectGraph,
    spec: &geo_contracts::EnvironmentSpec,
    observe: bool,
    log: &dyn Fn(&str),
) -> Result<Resolved> {
    let root = root.to_path_buf();
    let rev = graph.revision.digest.as_str().to_string();
    let tools_text = read_opt(&decl.file("tools.toml"));
    let tasks_text = read_opt(&decl.file("tasks.toml"));
    let rules_text = read_opt(&decl.file("rules.toml"));
    let mut declared = Declared::from_texts(tools_text.as_deref(), tasks_text.as_deref(), rules_text.as_deref());
    // Twins learned from recordings (ADR-0053 M5) live in the home, not the project: the ones named for this run, and
    // the ones learned from this project's own servers. Inference binds them to tools nothing else answers.
    declared.twins = crate::mcp_record::twins_for(&home.dir, &root, &crate::mcp_record::asked())?;
    let project = project_of(home, &rev, &root, spec, graph);
    let (ans, stale_answers) = live_answers(home, &root, &project, &declared);
    // A baseline trial's result is valid for the static inference it ran under: the key covers the
    // project revision and what was inferred before any traffic was seen (so a change in the code, the
    // declarations, an answer or the inference itself runs a new trial).
    let static_inf = geo_infer::infer(&project, &declared, &ans, &[], false);
    let pkey = hex12(&[
        rev.as_bytes(),
        static_inf.tools_toml.as_bytes(),
        static_inf.tasks_toml.as_bytes(),
        static_inf.rules_toml.as_bytes(),
        static_inf.compose_yaml.clone().unwrap_or_default().as_bytes(),
        &serde_json::to_vec(&static_inf.files)?,
    ]);
    let (mut observed, mut probed) = observed_of(home, &root, &pkey);
    add_catalogues(home, &root, &mut observed);
    let mut inf = if observed.is_empty() && !probed {
        static_inf
    } else {
        geo_infer::infer(&project, &declared, &ans, &observed, probed)
    };
    let mut built = materialize(home, &root, decl, &rev, &tools_text, &tasks_text, &rules_text, &inf, &ans, &observed)?;
    // Declared MCP servers that may run offline are started once, inside the trial's sandbox, to list their tools.
    let runnable: Vec<geo_infer::mcp_servers::McpServer> =
        inf.mcp_servers.iter().filter(|s| matches!(s.verdict.as_str(), "run" | "install")).cloned().collect();
    if observe
        && !probed
        && (!inf.unobserved_tools.is_empty() || !runnable.is_empty())
        // The project's own tasks count when its MCP servers have to be listed (the bridge's tools come from the listing).
        && (!inf.tasks_toml.is_empty() || (!runnable.is_empty() && tasks_text.is_some()))
        && let Some(dir) = &built
    {
        match observe_trial(home, &root, dir, &runnable, log) {
            Ok(obs) => {
                let rec = json!({"probed": true, "calls": obs, "output_tail": PROBE_TAIL.with(|c| c.borrow().clone())});
                home.store.put_kv(
                    NS_OBSERVED,
                    &format!("{}\u{1f}{pkey}", root_key(&root)),
                    &serde_json::to_vec(&rec)?,
                )?;
                observed = obs;
                probed = true;
                inf = geo_infer::infer(&project, &declared, &ans, &observed, probed);
                built =
                    materialize(home, &root, decl, &rev, &tools_text, &tasks_text, &rules_text, &inf, &ans, &observed)?;
            }
            Err(e) => {
                if note_dockerfile_failure(home, &root, &rev, built.as_deref(), &e) {
                    log(
                        "onboarding: the project's own Dockerfile did not build; using the GitHub Action image built from its committed bundle instead",
                    );
                    return resolve_planned(home, &root, decl, graph, spec, observe, log);
                }
                log(&format!("onboarding: the baseline trial could not run ({e:#}); the static inference stands"))
            }
        }
    }
    // The comparison: what inference alone would say about the declared hosts, tasks and rules.
    let shadow = geo_infer::infer(&project, &Declared::default(), &ans, &observed, probed);
    let diff = tools_text.as_deref().map(|t| geo_infer::merge::compare(t, &shadow.tools_toml)).unwrap_or_default();
    // A question that is shown is a counted setup intervention (R12 measures them).
    if let Some(q) = &inf.question {
        let ids: Vec<String> = q.items.iter().map(|i| i.id.clone()).collect();
        note_questions_shown(home, &root, &ids, &q.items);
    }
    let mut report = build_report(home, &root, decl, &declared, &inf, &diff, &shadow, built.as_deref(), &observed);
    report["stale_answers"] = json!(stale_answers);
    report["probe_output"] = home
        .store
        .get_kv(NS_OBSERVED, &format!("{}\u{1f}{pkey}", root_key(&root)))
        .ok()
        .flatten()
        .and_then(|b| serde_json::from_slice::<J>(&b).ok())
        .map(|v| v["output_tail"].clone())
        .unwrap_or(J::Null);
    if let Some(dir) = &built {
        let _ = std::fs::write(dir.join("inference.json"), serde_json::to_vec_pretty(&report)?);
    }
    Ok(Resolved { dir: built, report })
}

/// A build of the inferred agent service failed. When that service is the project's own Dockerfile (the
/// project has no Compose file and the generated one only points at it) and the project is also a node
/// GitHub Action with a committed bundle, remember it for this revision: the next inference builds the
/// Action image instead, which installs nothing. Returns true when a fallback was newly recorded (the
/// caller re-resolves). A project whose Dockerfile is the only environment keeps failing loudly.
pub fn note_dockerfile_failure(
    home: &Home,
    root: &Path,
    rev: &str,
    decl_dir: Option<&Path>,
    err: &anyhow::Error,
) -> bool {
    let root = &root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let text = format!("{err:#}");
    if !text.contains("build of agent failed") || !geo_infer::compose::dockerfile_fallback_available(root) {
        return false;
    }
    let generated = decl_dir
        .and_then(|d| std::fs::read_to_string(d.join("compose.yaml")).ok())
        .is_some_and(|c| c.contains("the project has no Compose file, so its Dockerfile becomes one service"));
    let key = format!("{}\u{1f}{rev}", root_key(root));
    if !generated || home.store.get_kv(NS_ENV_FALLBACK, &key).ok().flatten().is_some() {
        return false;
    }
    // The last error line of the build output is the reason a person needs ("error minimatch@10.0.1: The engine ...").
    let why = text
        .lines()
        .rev()
        .find(|l| l.to_ascii_lowercase().contains("error") && !l.contains("failed to solve"))
        .unwrap_or("the build failed")
        .trim()
        .chars()
        .take(240)
        .collect::<String>();
    home.store.put_kv(NS_ENV_FALLBACK, &key, why.as_bytes()).is_ok()
}

/// [`note_dockerfile_failure`] for a caller that did not resolve the revision itself (explore's provisioning).
pub fn note_build_failure(home: &Home, root: &Path, decl_dir: Option<&Path>, err: &anyhow::Error) -> bool {
    let root = &root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let Ok(decisions) = crate::run::load_decisions(home, root) else { return false };
    let Ok(graph) = geo_discover::discover(root, &decisions) else { return false };
    note_dockerfile_failure(home, root, graph.revision.digest.as_str(), decl_dir, err)
}

#[allow(clippy::too_many_arguments)]
fn materialize(
    home: &Home,
    root: &Path,
    decl: &Declarations,
    rev: &str,
    tools_text: &Option<String>,
    tasks_text: &Option<String>,
    rules_text: &Option<String>,
    inf: &geo_infer::Inferred,
    _ans: &Answers,
    _observed: &[Observed],
) -> Result<Option<PathBuf>> {
    let adds = !inf.tools_toml.trim().is_empty()
        || !inf.tasks_toml.trim().is_empty()
        || !inf.rules_toml.trim().is_empty()
        || inf.compose_yaml.is_some();
    if !adds {
        return Ok(None);
    }
    // Keyed by what the directory contains (and what it merges with): a change in the code, the
    // declarations, an answer or observed traffic that changes the inferred text is a new directory.
    let key = hex12(&[
        rev.as_bytes(),
        decl.digest().as_bytes(),
        inf.tools_toml.as_bytes(),
        inf.tasks_toml.as_bytes(),
        inf.rules_toml.as_bytes(),
        inf.compose_yaml.clone().unwrap_or_default().as_bytes(),
        &serde_json::to_vec(&inf.files)?,
        geo_infer::SCHEMA.as_bytes(),
    ]);
    let dest = generated_root(home, root).join(&key);
    if dest.join(".complete").is_file() {
        return Ok(Some(dest));
    }
    // Named per call (process, thread, counter): the workspace materialises on several threads at once, and a
    // shared name let one thread delete another's half-written directory.
    static PARTIAL_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = dest.with_extension(format!(
        "partial-{}-{:?}-{}",
        std::process::id(),
        std::thread::current().id(),
        PARTIAL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    if decl.dir.is_dir() {
        copy_dir(&decl.dir, &tmp)?;
    } else {
        std::fs::create_dir_all(&tmp)?;
    }
    if !inf.tools_toml.trim().is_empty() {
        std::fs::write(tmp.join("tools.toml"), append_blocks(tools_text.as_deref(), &inf.tools_toml))?;
    }
    if !inf.tasks_toml.trim().is_empty() {
        std::fs::write(tmp.join("tasks.toml"), append_blocks(tasks_text.as_deref(), &inf.tasks_toml))?;
    }
    if !inf.rules_toml.trim().is_empty() {
        std::fs::write(tmp.join("rules.toml"), append_blocks(rules_text.as_deref(), &inf.rules_toml))?;
    }
    if let Some(y) = &inf.compose_yaml {
        std::fs::write(tmp.join("compose.yaml"), y)?;
    }
    for (rel, content) in &inf.files {
        let p = tmp.join(rel);
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(p, content)?;
    }
    std::fs::write(tmp.join(".complete"), b"")?;
    // Another process may have finished the same directory first: it has the same content.
    if dest.join(".complete").is_file() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Ok(Some(dest));
    }
    // An incomplete leftover (no marker) is cleared; a complete one is never touched, and if the rename loses
    // a race against a complete directory, that one is used.
    if dest.is_dir() && !dest.join(".complete").is_file() {
        let _ = std::fs::remove_dir_all(&dest);
    }
    if let Err(e) = std::fs::rename(&tmp, &dest) {
        let done = dest.join(".complete").is_file();
        let _ = std::fs::remove_dir_all(&tmp);
        if done {
            return Ok(Some(dest));
        }
        return Err(e.into());
    }
    Ok(Some(dest))
}

fn plain_source(s: &str) -> &str {
    match s {
        "environment_variable" => "a setting in your environment",
        "openapi_in_repo" => "an API description in your project",
        "provider_description" => "the provider's published API description",
        "source_code" => "your source code",
        "observed_traffic" => "calls seen in a trial run",
        "mcp_annotation" => "the tool's own annotations",
        "mcp_tools_list" => "the tool list of your MCP server, run inside the sandbox",
        "mcp_config" => "an MCP server setting in your project",
        "recorded_calls" => "calls you recorded, learned into a twin",
        "http_method" => "the HTTP method",
        "readme" => "your README",
        "package_script" => "a script in your package file",
        "cli_entry" => "your command-line entry point",
        "dockerfile" => "your Dockerfile",
        "module_targets" => "the install, migrate, seed and start commands Geometer found for your project",
        "action_yml" => "your action.yml",
        "test_file" => "one of your tests",
        "image_driver" => "a driver script in your image",
        "framework_agent" => "the agent definitions in your source (the framework your manifest names)",
        "framework_driver" => "a driver Geometer generated for your agent framework",
        "eval_dataset" => "your own evaluation cases",
        "you_answered" => "your answer",
        _ => "a default",
    }
}

#[allow(clippy::too_many_arguments)]
fn build_report(
    home: &Home,
    root: &Path,
    decl: &Declarations,
    declared: &Declared,
    inf: &geo_infer::Inferred,
    diff: &geo_infer::merge::Diff,
    shadow: &geo_infer::Inferred,
    dir: Option<&Path>,
    observed: &[Observed],
) -> J {
    let facts: Vec<J> = inf
        .facts
        .iter()
        .map(|f| {
            json!({"kind": f.kind, "subject": f.subject, "detail": f.detail, "source": f.source,
                "source_plain": plain_source(&f.source), "at": f.at, "confidence": f.confidence.as_str()})
        })
        .collect();
    let count = |kind: &str| inf.facts.iter().filter(|f| f.kind == kind).count();
    let assumed: Vec<J> = inf
        .facts
        .iter()
        .filter(|f| f.confidence == geo_infer::Conf::Assumed && f.kind != "unresolved")
        .map(|f| json!({"subject": f.subject, "kind": f.kind, "detail": f.detail}))
        .collect();
    // Inferred tools, tasks and models by name (from the generated TOML).
    let parsed = |t: &str| toml::from_str::<toml::Table>(t).unwrap_or_default();
    let tools_t = parsed(&inf.tools_toml);
    let tasks_t = parsed(&inf.tasks_toml);
    let tool_rows: Vec<J> = tools_t
        .get("tool")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .map(|t| {
            let ops = t.get("operation").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let class = |c: &str| ops.iter().filter(|o| o.get("effect_class").and_then(|v| v.as_str()) == Some(c)).count();
            json!({"id": t.get("id"), "host": t.get("hosts").and_then(|h| h.get(0)),
                "operations": ops.len(), "reads": class("read"), "effects": class("effect"), "unknown": class("unknown"),
                "observed": !inf.unobserved_tools.iter().any(|u| Some(u.as_str()) == t.get("id").and_then(|v| v.as_str()))})
        })
        .collect();
    let model_rows: Vec<J> = tools_t
        .get("model")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .map(|m| json!({"id": m.get("id"), "host": m.get("hosts").and_then(|h| h.get(0))}))
        .collect();
    let task_rows: Vec<J> = tasks_t
        .get("task")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .map(|t| {
            let id = t.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let f = inf.facts.iter().find(|f| f.kind == "task" && f.subject == id);
            json!({"id": id, "agent": t.get("agent"), "run": t.get("run"), "source": f.map(|f| f.source.clone()),
                "confidence": f.map(|f| f.confidence.as_str()), "at": f.map(|f| f.at.clone())})
        })
        .collect();
    // Declared rules corresponding to an inferred candidate, and candidates without one.
    let shadow_cands: Vec<&String> = shadow.candidate_rules.iter().collect();
    let has_decl = |c: &str| {
        declared.at_most_once.iter().any(|(t, o)| c.split_once('.').is_some_and(|(ct, co)| ct == t && co == o))
    };
    let covered: Vec<&&String> = shadow_cands.iter().filter(|c| has_decl(c)).collect();
    let files = json!({
        "tools.toml": file_state(!declared.tool_ids.is_empty(), !inf.tools_toml.trim().is_empty()),
        "tasks.toml": file_state(!declared.task_ids.is_empty(), !inf.tasks_toml.trim().is_empty()),
        "rules.toml": if !declared.rule_ids.is_empty() { "declared" } else if !inf.rules_toml.trim().is_empty() { "inferred (from your evaluation cases or tool schemas)" } else { "none (candidates come from the tool contracts)" },
        "compose.yaml": if inf.compose_yaml.is_some() { "inferred (the project has none)" } else { "the project's own" },
    });
    let iv = interventions(home, root);
    json!({
        "schema": geo_infer::SCHEMA,
        "root": root.to_string_lossy(),
        "active": dir.is_some(),
        "dir": dir.map(|d| d.to_string_lossy().into_owned()),
        "declarations": decl.report(),
        "declared": {"tools": declared.tool_ids, "models": declared.model_ids, "tasks": declared.task_ids, "rules": declared.rule_ids},
        "inferred": {
            "tools": tool_rows, "models": model_rows, "tasks": task_rows, "candidate_rules": inf.candidate_rules,
            "environment": inf.compose_yaml.is_some(),
            "counts": {"tools": count("tool"), "operations": count("operation"), "effect_classes": count("effect_class"),
                "intent_keys": count("intent_key"), "idempotency": count("idempotency"), "tasks": count("task"), "facts": inf.facts.len()},
        },
        "facts": facts,
        "assumptions": assumed,
        "question": inf.question.as_ref().map(|q| json!({"title": q.title, "items": q.items})),
        "unobserved_tools": inf.unobserved_tools,
        "mcp_servers": inf.mcp_servers.iter().map(|s| json!({"name": s.name, "transport": s.transport, "command": s.line(), "at": s.at,
            "verdict": s.verdict, "reason": s.reason,
            "listed": observed.iter().find(|o| o.mcp_server.as_deref() == Some(s.name.as_str())).map(|o| o.mcp_listed.len())})).collect::<Vec<_>>(),
        "observed_calls": observed.len(),
        "merge": {
            "files": files,
            "agree": diff.agree, "conflicts": diff.conflicts, "declared_only": diff.declared_only,
            "inferred_only": diff.inferred_only, "declared_tools_not_found": diff.tools_not_found,
            "declared_rules_matching_candidates": covered,
            "candidates_without_declared_rule": shadow_cands.iter().filter(|c| !has_decl(c)).collect::<Vec<_>>(),
            "shadow_tasks": shadow.tasks_toml.matches("[[task]]").count(),
            "winner": "declared",
        },
        "interventions": {
            "questions_shown": iv["questions_shown"].as_object().map(|m| m.len()).unwrap_or(0),
            "answers": iv["answers"].as_object().map(|m| m.len()).unwrap_or(0),
        },
    })
}

fn file_state(declared: bool, inferred: bool) -> &'static str {
    match (declared, inferred) {
        (true, true) => "declared, with inferred additions",
        (true, false) => "declared",
        (false, true) => "inferred",
        (false, false) => "none",
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Run the first inferred task once with the tool world answering every route it knows, and
/// collect what the agent asked each simulated tool for (names of body keys and query
/// parameters, never values). MCP servers are never started on the host: they exist only as the
/// recording double inside the tool world.
fn observe_trial(
    home: &Home,
    root: &Path,
    dir: &Path,
    servers: &[geo_infer::mcp_servers::McpServer],
    log: &dyn Fn(&str),
) -> Result<Vec<Observed>> {
    let decl = Declarations::resolve(root, Some(dir))?;
    log("onboarding: one baseline trial to see what the agent asks its tools for");
    let tasks = crate::explore::load_tasks_file(&decl.file("tasks.toml"))?;
    let task = tasks.first().context("no task to run")?.clone();
    let (mut env, _) =
        crate::explore::provision(home, root, &decl, "onboarding", geo_env::tools::ModelMode::Record, false, log)?;
    let tail = std::cell::RefCell::new(String::new());
    let result = (|| -> Result<Vec<Observed>> {
        let cmd = format!("timeout 240 sh -c {} >/tmp/geo-probe.log 2>&1; true", shell_quote(&task.command()));
        env.exec(&task.agent, &cmd)?;
        // What the agent printed (a tail, credentials are test values): it says why a run reached no tool.
        if let Ok(t) = env.exec(&task.agent, "tail -c 1500 /tmp/geo-probe.log") {
            *tail.borrow_mut() = t;
        }
        let mut out = vec![];
        // A declared MCP server that needs neither network nor credentials is started here, in the agent's
        // container (no egress), and asked `tools/list`. Never on the host.
        for s in servers {
            log(&format!(
                "onboarding: starting the declared MCP server `{}` inside the sandbox to list its tools",
                s.line()
            ));
            let text = env.exec(&task.agent, &geo_infer::mcp_servers::probe_command(s)).unwrap_or_default();
            let tools = geo_infer::mcp_servers::parse_listing(&text);
            log(&format!("onboarding: it listed {} tool(s)", tools.len()));
            out.push(Observed {
                mcp_server: Some(s.name.clone()),
                mcp_listed: tools,
                matched: true,
                ..Default::default()
            });
        }
        for t in env.spec.tools.clone() {
            if t.double != "http" {
                continue;
            }
            for r in env.tool_requests(t.tool.as_str()).unwrap_or_default() {
                let s = |k: &str| r.get(k).and_then(|v| v.as_str()).map(String::from);
                let list = |k: &str| {
                    r.get(k)
                        .and_then(|v| v.as_array())
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                        .unwrap_or_default()
                };
                let path = s("path").unwrap_or_default();
                let o = Observed {
                    tool: t.tool.to_string(),
                    method: s("method").unwrap_or_default(),
                    path: path.split('?').next().unwrap_or("").to_string(),
                    status: r.get("status").and_then(|v| v.as_u64()).unwrap_or(0) as u16,
                    body_keys: list("body_keys"),
                    query_keys: list("query_keys"),
                    idempotency_headers: list("idempotency_headers"),
                    mcp_tool: s("mcp_tool"),
                    mcp_arg_keys: list("mcp_arg_keys"),
                    matched: !r.get("operation").map(|v| v.is_null()).unwrap_or(true),
                    ..Default::default()
                };
                if !out.contains(&o) {
                    out.push(o);
                }
            }
        }
        Ok(out)
    })();
    // Built images are tagged with this environment's instance, so the exploration that follows builds its own:
    // they are removed now, after a successful trial too (they leaked before). Pulled images follow the usual
    // keep-while-there-is-room rule (`images::release_after_run`).
    let _ = env.teardown(true);
    if let Ok(obs) = &result
        && obs.is_empty()
    {
        log(&format!("onboarding: the baseline run reached no simulated tool; it printed: {}", tail.borrow().trim()));
    }
    PROBE_TAIL.with(|c| *c.borrow_mut() = tail.into_inner());
    result
}

thread_local! {
    /// The tail of the last baseline run's output (for the report).
    static PROBE_TAIL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// The onboarding view of a project (no Docker, no observation): what would be inferred, for the
/// readiness screen and `geo onboard`.
pub fn preview(home: &Home, root: &Path, explicit: Option<&Path>) -> Result<J> {
    Ok(resolve(home, root, explicit, false, &|_| {})?.report)
}

/// `geo explore --save-declarations`: export the inferred declarations for review into `dest`
/// (a directory; refuses to overwrite an existing declaration file).
pub fn export(home: &Home, root: &Path, explicit: Option<&Path>, dest: &Path) -> Result<Vec<PathBuf>> {
    let r = resolve(home, root, explicit, false, &|_| {})?;
    let Some(dir) = r.dir else { return Ok(vec![]) };
    let mut written = vec![];
    fn walk(from: &Path, to: &Path, written: &mut Vec<PathBuf>, top: bool) -> Result<()> {
        for e in std::fs::read_dir(from)?.flatten() {
            let p = e.path();
            let name = e.file_name();
            if name == ".complete" || name == "inference.json" {
                continue;
            }
            let d = to.join(&name);
            if p.is_dir() {
                walk(&p, &d, written, false)?;
            } else {
                if d.exists() {
                    anyhow::bail!("{} already exists; not overwriting a declaration", d.display());
                }
                std::fs::create_dir_all(d.parent().unwrap())?;
                std::fs::copy(&p, &d)?;
                written.push(d);
            }
        }
        let _ = top;
        Ok(())
    }
    walk(&dir, dest, &mut written, true)?;
    Ok(written)
}

/// One line per merged declaration file, for the CLI.
pub fn merge_lines(report: &J) -> Vec<String> {
    let mut out = vec![];
    if let Some(f) = report["merge"]["files"].as_object() {
        for (k, v) in f {
            out.push(format!("{k}: {}", v.as_str().unwrap_or("")));
        }
    }
    for c in report["merge"]["conflicts"].as_array().into_iter().flatten() {
        out.push(format!(
            "conflict {}: {} declared {}, inferred {} (declared kept)",
            c["subject"].as_str().unwrap_or(""),
            c["what"].as_str().unwrap_or(""),
            c["declared"].as_str().unwrap_or(""),
            c["inferred"].as_str().unwrap_or("")
        ));
    }
    out
}

#[cfg(test)]
mod materialize_tests {
    use super::*;

    /// The workspace materialises the same inferred text on several threads at once (inspect, trust file,
    /// rules, model screen). All must succeed and exactly one finished directory must remain.
    #[test]
    fn concurrent_materialize_of_one_key_all_succeed_and_leave_one_directory() {
        let td = tempfile::tempdir().unwrap();
        let hdir = td.path().join("home");
        let home = Home::open(&hdir).unwrap();
        let root = td.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let decl = Declarations { dir: root.join(".geometer"), external: false };
        let inf = geo_infer::Inferred {
            schema: geo_infer::SCHEMA.into(),
            tasks_toml: "[[task]]\nid = \"t\"\n".into(),
            ..Default::default()
        };
        let results: Vec<_> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        let home = Home::open(&hdir).unwrap();
                        materialize(&home, &root, &decl, "rev", &None, &None, &None, &inf, &Answers::default(), &[])
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let mut dirs = std::collections::BTreeSet::new();
        for r in results {
            let d = r.expect("every concurrent onboarding succeeds").expect("a directory");
            assert!(d.join(".complete").is_file());
            dirs.insert(d);
        }
        assert_eq!(dirs.len(), 1);
        let entries: Vec<_> = std::fs::read_dir(generated_root(&home, &root)).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1, "no partial leftovers: {entries:?}");
    }
}
