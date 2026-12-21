//! Application services: one layer every surface calls (architecture §14:
//! one host API and one store, no import step). The `geo` CLI (`geo ci`,
//! `geo app worker`, `geo mcp`) goes through these functions; none of them re-implements a host operation.
//!
//! - Projects are folders the person opened (a grant): recorded by
//!   canonical path, re-validated on every use so a folder that was moved
//!   or replaced by a link elsewhere is refused rather than followed.
//! - Readiness ([`readiness`]) is found without running anything.
//! - Checks ([`jobs`]) are durable background runs of the existing host
//!   operations: `explore::explore`, `run::run_tests`, `workload::run`,
//!   `explore::replay`. The record exists before the work starts, survives
//!   restarts, and can be stopped.
//! - Problems ([`story`]) read consequence first.
//! - Rules: yours, suggested ("Use this rule" / "Not relevant"), in CI.
//! - Terminals ([`terminal`]) are the same sandbox sessions `geo shell` uses.
//! - "Check my fix" and "Keep this check" ([`verify_fix`],
//!   [`keep_regression`]) run `replay::verify` and `replay::keep_regression`
//!   as background checks, and say up front, in words, when a problem's
//!   recorded run cannot be repeated live ([`cannot_replay_live`]).

pub mod ci;
pub mod disk;
pub mod jobs;
pub mod model;
pub mod outcome;
pub mod practice;
pub mod readiness;
pub mod situation;
pub mod story;

use crate::home::Home;
use anyhow::{Context, Result, bail};
use geo_contracts::*;
use jobs::{Check, CheckKind, CheckOptions, CheckState, Launcher, Progress, Step, StepKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub const NS_PROJECTS: &str = "app-projects";
pub const NS_READINESS: &str = "app-readiness";
/// JSON reports of test runs started from the app (`run::run_tests`).
pub const NS_RUN_REPORTS: &str = "app-run-reports";
/// At most this many API workloads run automatically in one check.
pub const MAX_AUTO_WORKLOADS: usize = 8;
/// Default wall-clock limit for exploration from the app.
pub const DEFAULT_BUDGET_SECS: u64 = 600;

// ------------------------------------------------------------ projects

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Project {
    pub id: String,
    pub root: String,
    pub name: String,
    /// Declarations directory standing in for `.geometer/` (projects
    /// Geometer must not modify).
    pub declarations: Option<String>,
    pub opened_ms: u64,
}

/// Bound a display name to 256 bytes on a char boundary (ported with the
/// grant model from Workbench, provenance/ports/workbench-repository-grants.json).
fn bound_name(mut s: String) -> String {
    const MAX: usize = 256;
    if s.len() > MAX {
        let mut end = MAX;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s
}

pub(crate) fn project_id(root: &Path, declarations: Option<&Path>) -> String {
    let key = format!("{}\u{0}{}", root.display(), declarations.map(|d| d.display().to_string()).unwrap_or_default());
    format!("p-{}", &Digest::of(key.as_bytes()).hex()[..12])
}

/// Open (grant) a project folder. Fails closed unless it is an existing
/// directory. Opening only reads; it never writes into the folder.
pub fn open_project(home: &Home, path: &Path, declarations: Option<&Path>) -> Result<Project> {
    let root = path.canonicalize().with_context(|| format!("{} does not exist or cannot be read", path.display()))?;
    if !root.is_dir() {
        bail!("{} is not a folder", root.display());
    }
    let decl = declarations
        .map(|d| d.canonicalize().with_context(|| format!("declarations folder {}", d.display())))
        .transpose()?;
    let id = project_id(&root, decl.as_deref());
    let name =
        bound_name(root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "project".into()));
    let p = Project {
        id: id.clone(),
        root: root.to_string_lossy().into_owned(),
        name,
        declarations: decl.map(|d| d.to_string_lossy().into_owned()),
        opened_ms: jobs::now_ms(),
    };
    home.store.put_kv(NS_PROJECTS, &id, &serde_json::to_vec(&p)?)?;
    home.store.event(None, "project_opened", &format!("{id} {}", p.root))?;
    Ok(p)
}

pub fn projects(home: &Home) -> Result<Vec<Project>> {
    let mut v: Vec<Project> =
        home.store.list_kv(NS_PROJECTS)?.into_iter().filter_map(|(_, b)| serde_json::from_slice(&b).ok()).collect();
    v.sort_by_key(|p| std::cmp::Reverse(p.opened_ms));
    Ok(v)
}

pub fn project(home: &Home, id: &str) -> Result<Project> {
    let b = home.store.get_kv(NS_PROJECTS, id)?.with_context(|| format!("no project {id}; open its folder first"))?;
    Ok(serde_json::from_slice(&b)?)
}

/// The project's folder, re-validated: it must still resolve to the same
/// canonical path it was granted as (not removed, moved or replaced by a
/// link to somewhere else).
pub fn live_root(p: &Project) -> Result<PathBuf> {
    let live = Path::new(&p.root)
        .canonicalize()
        .with_context(|| format!("the project folder {} is no longer there; open it again", p.root))?;
    if live != Path::new(&p.root) {
        bail!("the project folder {} now points somewhere else ({}); open it again", p.root, live.display());
    }
    Ok(live)
}

fn decl_path(p: &Project) -> Option<PathBuf> {
    p.declarations.as_ref().map(PathBuf::from)
}

// ----------------------------------------------------------- readiness

/// Inspect a project (read-only) and remember the result.
pub fn inspect(home: &Home, id: &str, stage: &dyn Fn(&str, &str, &str)) -> Result<J> {
    let p = project(home, id)?;
    let root = live_root(&p)?;
    let mut r = readiness::inspect(home, &root, decl_path(&p).as_deref(), stage)?;
    r["project"] = serde_json::to_value(&p)?;
    home.store.put_kv(NS_READINESS, id, &serde_json::to_vec(&r)?)?;
    Ok(r)
}

/// The last inspection of a project, if any.
pub fn last_readiness(home: &Home, id: &str) -> Result<Option<J>> {
    Ok(home.store.get_kv(NS_READINESS, id)?.and_then(|b| serde_json::from_slice(&b).ok()))
}

/// Remember an answer to a "choose how to run" question.
pub fn decide(home: &Home, id: &str, module: &str, subject: &str, choice: &str) -> Result<()> {
    let p = project(home, id)?;
    crate::run::remember_decision(home, &live_root(&p)?, module, subject, choice)
}

// -------------------------------------------------------------- checks

/// What to start.
#[derive(Deserialize, Clone, Debug, Default)]
pub struct CheckRequest {
    pub kind: Option<CheckKind>,
    #[serde(default)]
    pub options: CheckOptions,
}

/// The one place `ExploreOptions` is built (other streams may add fields).
pub fn explore_options(
    budget: Duration,
    agent: Option<String>,
    declarations: Option<PathBuf>,
) -> crate::explore::ExploreOptions {
    let mut o = crate::explore::ExploreOptions::new(budget);
    o.agent = agent;
    o.declarations = declarations;
    o
}

/// The options of a model-change check from what the app asks (the same for the estimate shown before
/// it starts and for the check itself).
pub fn upgrade_options(
    root: &Path,
    declarations: Option<PathBuf>,
    m: &jobs::ModelChange,
) -> crate::upgrade::UpgradeOptions {
    let mut o = crate::upgrade::UpgradeOptions::new(root.to_path_buf(), m.model.trim());
    o.declarations = declarations;
    o.script = m.script.clone();
    o.scenarios = m.scenarios.clone();
    o.samples = m.samples.unwrap_or(1).max(1);
    o.seed = m.seed.unwrap_or(1);
    if let Some(c) = m.max_calls {
        o.budget.calls = c;
        o.budget.calls_explicit = true;
    }
    o.hosted.allow = m.allow_hosted_model;
    if let Some(t) = m.max_total_tokens {
        o.budget.total_tokens = t;
        o.budget.tokens_explicit = true;
    }
    o.budget.cost_usd_micros = m.max_cost_usd_micros.unwrap_or(0);
    // The model the agent uses now: what the customer confirmed, else what was remembered or detected.
    let from = m.from.as_deref().map(str::trim).filter(|f| !f.is_empty());
    o.from = from.map(String::from).unwrap_or_else(|| "stand-in".into());
    o.from_script = m.from_script.clone();
    o.baseline_samples = m.baseline_samples;
    o
}

/// Where the customer's answer to "which model does your agent use now?" is remembered, per project.
const NS_CURRENT_MODEL: &str = "model-change-from";

/// The first screen of "Check a model change": which model the agent uses now (detected, or the
/// customer's answer), the model to switch to, who must agree to see the agent's requests, and the
/// estimate of calls, tokens and cost. Nothing is started, nothing is sent and no container is used.
/// A refusal (a missing key, a price that is not known, no money budget for a priced model) comes
/// back as `error`, in words. A hosted host without the customer's agreement is listed in
/// `consent_needed` and the estimate waits until it is given (`allow_model_host`).
pub fn model_change_plan(home: &Home, project_id: &str, m: &jobs::ModelChange) -> Result<J> {
    let p = project(home, project_id)?;
    let root = live_root(&p)?;
    let remembered = home
        .store
        .get_kv(NS_CURRENT_MODEL, project_id)
        .ok()
        .flatten()
        .and_then(|b| String::from_utf8(b).ok())
        .filter(|s| !s.trim().is_empty());
    let detected = crate::current_model::detect(&root);
    let answered = m.from.as_deref().map(str::trim).filter(|f| !f.is_empty()).map(String::from);
    let (spec, confident) = match (&answered, &remembered, &detected.spec) {
        (Some(a), _, _) => (Some(a.clone()), true),
        (None, Some(r), _) => (Some(r.clone()), true),
        (None, None, Some(d)) => (Some(d.clone()), detected.confident),
        _ => (None, false),
    };
    let from_j = json!({
        "spec": spec, "label": spec.as_deref().map(crate::current_model::describe),
        "confident": confident, "evidence": if answered.is_some() || remembered.is_some() { J::Null } else { json!(detected.evidence) },
        "question": if confident { J::Null } else { json!(detected.question) },
    });
    let to = m.model.trim();
    let to_j = json!({"spec": to, "label": (!to.is_empty()).then(|| crate::current_model::describe(to))});
    let mut out = json!({"from": from_j, "to": to_j, "consent_needed": [], "estimate": null, "error": null});
    if to.is_empty() {
        out["error"] = json!("Choose the model to switch to.");
        return Ok(out);
    }
    let gateway = std::env::var("GEO_MODEL_GATEWAY_URL").ok();
    let mut needed = vec![];
    for (role, s) in
        [("the model you are switching to", Some(to.to_string())), ("the model your agent uses now", spec.clone())]
    {
        let Some(s) = s else { continue };
        if let Some(host) = crate::current_model::consent_host(&s, gateway.as_deref())
            && geo_models::consent::check(Some(&home.dir), geo_models::Scope::Check, &host, m.allow_hosted_model)
                .is_none()
            && !needed.iter().any(|n: &J| n["host"] == json!(host))
        {
            needed.push(json!({"host": host, "role": role,
                "what": format!("Geometer will send the text of your agent's requests and the tools' replies to {host} while it checks. Nothing is sent until you agree.")}));
        }
    }
    if !needed.is_empty() {
        out["consent_needed"] = J::Array(needed);
        return Ok(out);
    }
    let mut mm = m.clone();
    mm.from = spec.clone();
    let mut o = upgrade_options(&root, decl_path(&p), &mm);
    o.script = o.script.or(Some("{\"responses\":[]}".into()));
    match crate::upgrade::estimate(home, &o) {
        Ok(e) => out["estimate"] = e["estimate"].clone(),
        Err(e) => out["error"] = json!(format!("{e}")),
    }
    Ok(out)
}

// ------------------------------------------------------------ constraint stability (R19a)

/// The options of "Check constraint stability" from what the app asks (the same for the plan shown
/// before it starts and for the check itself).
pub fn stability_options(
    root: &Path,
    declarations: Option<PathBuf>,
    q: &jobs::StabilityRequest,
) -> Result<crate::stability::StabilityOptions> {
    let mut o = crate::stability::StabilityOptions::new(root.to_path_buf(), q.model.trim());
    o.declarations = declarations;
    o.script = q.script.clone();
    o.candidate = q.candidate.as_deref().map(str::trim).filter(|c| !c.is_empty()).map(String::from);
    o.candidate_script = q.candidate_script.clone();
    o.variations = q
        .variations
        .iter()
        .map(|v| crate::stability::kind_of(v).with_context(|| format!("unknown variation {v}")))
        .collect::<Result<_>>()?;
    o.scenarios = q.scenarios.clone();
    o.samples = q.samples.unwrap_or(crate::stability::MIN_SAMPLES).max(1);
    o.seed = q.seed.unwrap_or(1);
    if let Some(c) = q.max_calls {
        o.budget.calls = c;
        o.budget.calls_explicit = true;
    }
    if let Some(t) = q.max_total_tokens {
        o.budget.total_tokens = t;
        o.budget.tokens_explicit = true;
    }
    o.budget.cost_usd_micros = q.max_cost_usd_micros.unwrap_or(0);
    o.budget.wall_secs = 1800;
    o.hosted.allow = q.allow_hosted_model;
    Ok(o)
}

/// An empty model takes the `check` model setting (and its spend limits), as a model change does.
pub fn fill_stability_from_setting(ctx: &model::ModelCtx, q: &mut jobs::StabilityRequest) -> Result<()> {
    if !q.model.trim().is_empty() {
        return Ok(());
    }
    let (spec, limit) = model::check_candidate(ctx)?;
    q.model = spec;
    if q.max_total_tokens.is_none() {
        q.max_total_tokens = limit.tokens;
    }
    if q.max_cost_usd_micros.is_none() {
        q.max_cost_usd_micros = limit.usd_micros;
    }
    Ok(())
}

/// The first screen of "Check constraint stability": the rules the agent is held to, every variation
/// with whether it can run and why not, the models, the hosts that still need the customer's agreement
/// and the estimate. Nothing is started, nothing is sent and no container is used; a refusal comes back
/// as `error`, in words.
pub fn stability_plan(home: &Home, project_id: &str, q: &jobs::StabilityRequest) -> Result<J> {
    let p = project(home, project_id)?;
    let root = live_root(&p)?;
    let mut out = json!({"plan": null, "consent_needed": [], "error": null});
    if q.model.trim().is_empty() {
        out["error"] = json!("Choose the model to check.");
        return Ok(out);
    }
    let gateway = std::env::var("GEO_MODEL_GATEWAY_URL").ok();
    let mut needed = vec![];
    for (role, spec) in
        [("the model checked", Some(q.model.trim().to_string())), ("the other model", q.candidate.clone())]
    {
        let Some(spec) = spec.filter(|s| !s.trim().is_empty()) else { continue };
        if let Some(host) = crate::current_model::consent_host(&spec, gateway.as_deref())
            && geo_models::consent::check(Some(&home.dir), geo_models::Scope::Check, &host, q.allow_hosted_model)
                .is_none()
            && !needed.iter().any(|n: &J| n["host"] == json!(host))
        {
            needed.push(json!({"host": host, "role": role,
                "what": format!("Geometer will send the text of your agent's requests and the tools' replies to {host} while it checks. Nothing is sent until you agree.")}));
        }
    }
    if !needed.is_empty() {
        out["consent_needed"] = J::Array(needed);
        return Ok(out);
    }
    match stability_options(&root, decl_path(&p), q).and_then(|o| crate::stability::plan(home, &o)) {
        Ok(plan) => out["plan"] = plan,
        Err(e) => out["error"] = json!(format!("{e}")),
    }
    Ok(out)
}

/// Keep the model the customer started a check with as the answer for this project: the question is asked
/// once. Called when the check starts (never from a plan, which only shows a guess).
fn remember_current_model(home: &Home, project_id: &str, spec: &str) {
    if !spec.trim().is_empty() && spec.trim() != "stand-in" {
        let _ = home.store.put_kv(NS_CURRENT_MODEL, project_id, spec.trim().as_bytes());
    }
}

/// The customer agrees that a model-change check may send the agent's requests to `host` (scope
/// `check`). Only this scope can be given here; the agreement is stored in the home.
pub fn allow_model_host(home: &Home, host: &str) -> Result<J> {
    let g = geo_models::consent::grant(&home.dir, geo_models::Scope::Check, host).map_err(anyhow::Error::msg)?;
    Ok(json!({"host": g.host, "scope": g.scope.as_str(), "what": g.what}))
}

/// Start a check in the background. The record is durable before the
/// worker starts.
pub fn start_check(home: &Home, launcher: &Launcher, project_id: &str, req: CheckRequest) -> Result<Check> {
    let p = project(home, project_id)?;
    let root = live_root(&p)?;
    disk::gate(&home.dir).map_err(|m| anyhow::anyhow!(m))?;
    // R13: dependency checks before anything starts, each with a plain fix. (The
    // container runtime is checked by the command that starts a check before it does, and by
    // the worker before its first step, not here: an empty folder
    // needs no containers, and tests start checks with stand-in launchers.)
    if let Some(m) = crate::bundle::verify().message() {
        bail!(m);
    }
    let kind = req.kind.unwrap_or(CheckKind::Project);
    if matches!(kind, CheckKind::Replay | CheckKind::Verify | CheckKind::Keep) && req.options.finding.is_none() {
        bail!("this kind of check needs a problem to work on");
    }
    if kind == CheckKind::ModelUpgrade {
        let m = req.options.model_change.as_ref().filter(|m| !m.model.trim().is_empty());
        let Some(m) = m else { bail!("choose the model to switch to (for example ollama:qwen3:8b)") };
        // Both models are built and every refusal is made here, in words, before anything starts: cloud
        // and unconsented hosted models, a missing key, a price that is not known, a money budget that is
        // too small for a priced model, and a project with nothing to check.
        let mut o = upgrade_options(&root, decl_path(&p), m);
        o.script = o.script.or(Some("{\"responses\":[]}".into()));
        o.from_script = o.from_script.or_else(|| (o.from == "scripted").then(|| "{\"responses\":[]}".into()));
        crate::upgrade::estimate(home, &o)?;
        remember_current_model(home, project_id, m.from.as_deref().unwrap_or(""));
    }
    if kind == CheckKind::Stability {
        let q = req.options.stability.as_ref().filter(|q| !q.model.trim().is_empty());
        let Some(q) = q else { bail!("choose the model to check (for example ollama:qwen3:8b)") };
        // Every refusal is made here, in words, before anything starts (as for a model change).
        crate::stability::plan(home, &stability_options(&root, decl_path(&p), q)?)?;
    }
    // Say up front, in words, when a problem's run cannot be repeated live.
    if let (CheckKind::Verify | CheckKind::Keep, Some(f)) = (kind, req.options.finding.as_deref())
        && let Some(reason) = cannot_replay_live(home, f)
    {
        bail!(Unavailable {
            feature: if kind == CheckKind::Verify { "Check my fix" } else { "Keep this check" },
            reason
        });
    }
    let c = Check {
        id: jobs::new_id("check"),
        project: p.id.clone(),
        root: root.to_string_lossy().into_owned(),
        declarations: p.declarations.clone(),
        kind,
        options: req.options,
        state: CheckState::Queued,
        stage: "Waiting to start".into(),
        steps: vec![],
        progress: json!({}),
        launcher: String::new(),
        pid: None,
        created_ms: jobs::now_ms(),
        started_ms: None,
        finished_ms: None,
        campaigns: vec![],
        outcome: None,
        error: None,
        cleanup: None,
        pathways: None,
        story: vec![],
    };
    jobs::launch(home, launcher, c)
}

/// Checks (newest first), for one project or all; dead workers are
/// recovered on the way.
pub fn checks(home: &Home, project: Option<&str>) -> Result<Vec<J>> {
    let mut out = vec![];
    for mut c in jobs::list(home)? {
        if project.is_some_and(|p| p != c.project) {
            continue;
        }
        jobs::refresh(home, &mut c)?;
        out.push(check_view(home, &c));
    }
    Ok(out)
}

pub fn check(home: &Home, id: &str) -> Result<J> {
    let mut c = jobs::get(home, id)?;
    jobs::refresh(home, &mut c)?;
    Ok(check_view(home, &c))
}

fn check_view(home: &Home, c: &Check) -> J {
    let mut v = c.json(home);
    v["headline"] = json!(outcome::headline(c));
    v["title"] = json!(match c.kind {
        CheckKind::Project => "Check this project",
        CheckKind::Explore => "Check the agents",
        CheckKind::Tests => "Run the tests",
        CheckKind::Workloads => "Send requests to the API",
        CheckKind::Replay => "Replay",
        CheckKind::Verify => "Check my fix",
        CheckKind::Keep => "Keep this check",
        CheckKind::ModelUpgrade => "Check a model change",
        CheckKind::Stability => "Check constraint stability",
    });
    if c.options.situation.is_some() {
        v["situation"] = situation::view(c);
    }
    v["steps_view"] =
        json!(c.steps.iter().map(|s| json!({"label": s.kind.label(), "state": s.state})).collect::<Vec<_>>());
    v
}

pub fn stop_check(home: &Home, id: &str) -> Result<J> {
    let c = jobs::stop(home, id, Duration::from_secs(20))?;
    Ok(check_view(home, &c))
}

/// Start a replay of a problem (a check of kind Replay).
pub fn replay(home: &Home, launcher: &Launcher, finding: &str) -> Result<Check> {
    let f = Finding::decode(
        &home.store.get_kv(crate::explore::NS_FINDINGS, finding)?.with_context(|| format!("no problem {finding}"))?,
    )?;
    let root = String::from_utf8(
        home.store.get_kv("campaign-roots", f.campaign.as_str())?.context("project folder unknown")?,
    )?;
    let dd =
        home.store.get_kv(crate::explore::NS_DECLARATIONS, f.campaign.as_str())?.map(String::from_utf8).transpose()?;
    // Replays run for the project the problem belongs to (opened if needed).
    let p = open_project(home, Path::new(&root), dd.as_deref().map(Path::new))?;
    start_check(
        home,
        launcher,
        &p.id,
        CheckRequest {
            kind: Some(CheckKind::Replay),
            options: CheckOptions { finding: Some(finding.into()), ..Default::default() },
        },
    )
}

/// Start "Check my fix" (a Verify check) or "Keep this check" for a problem, as a check, in the project the problem
/// belongs to (opened if needed). `geo mcp`'s `check_fix` uses it.
pub fn start_problem_check(h: &Home, launcher: &Launcher, id: &str, kind: CheckKind) -> Result<J> {
    let f = Finding::decode(&h.store.get_kv(crate::explore::NS_FINDINGS, id)?.context("no problem")?)?;
    let root = String::from_utf8(h.store.get_kv("campaign-roots", f.campaign.as_str())?.context("project unknown")?)?;
    let dd =
        h.store.get_kv(crate::explore::NS_DECLARATIONS, f.campaign.as_str())?.map(String::from_utf8).transpose()?;
    let p = open_project(h, Path::new(&root), dd.as_deref().map(Path::new))?;
    let c = start_check(
        h,
        launcher,
        &p.id,
        CheckRequest {
            kind: Some(kind),
            options: CheckOptions { finding: Some(id.to_string()), ..Default::default() },
        },
    )?;
    check(h, &c.id)
}

/// Run a check's steps (inside the worker). Returns the updated record and
/// whether the worker itself failed.
pub(crate) fn execute(home: &Home, c: Check, cancel: &Arc<AtomicBool>) -> (Check, Result<()>) {
    let prog = Progress::new(home, c);
    let r = execute_in(home, &prog, cancel);
    (prog.into_check(), r)
}

/// The steps a check runs and, for "Check this project", every way of checking the project that was
/// considered (the readiness `pathways`), each with why it runs or not.
fn plan_steps(home: &Home, c: &Check) -> Result<(Vec<StepKind>, Option<J>)> {
    let only = |k: StepKind| Ok((vec![k], None));
    match c.kind {
        CheckKind::Explore => only(StepKind::Explore),
        CheckKind::Tests => only(StepKind::Tests),
        CheckKind::Workloads => only(StepKind::Workloads),
        CheckKind::Replay => only(StepKind::Replay),
        CheckKind::Verify => only(StepKind::Verify),
        CheckKind::Keep => only(StepKind::Keep),
        CheckKind::ModelUpgrade => only(StepKind::ModelUpgrade),
        CheckKind::Stability => only(StepKind::Stability),
        CheckKind::Project => {
            // A readiness record from before `pathways` existed is read again so the check can say
            // what it did not try.
            let r = match last_readiness(home, &c.project)? {
                Some(r) if r["root"] == c.root.as_str() && r.get("pathways").is_some() && r["retry"] != true => r,
                _ => {
                    let mut r = readiness::inspect(
                        home,
                        Path::new(&c.root),
                        c.declarations.as_deref().map(Path::new),
                        &|_, _, _| {},
                    )?;
                    r["project"] = json!(c.project);
                    home.store.put_kv(NS_READINESS, &c.project, &serde_json::to_vec(&r)?)?;
                    r
                }
            };
            let kinds = r["plan"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| match s["step"].as_str() {
                    Some("explore") => Some(StepKind::Explore),
                    Some("tests") => Some(StepKind::Tests),
                    Some("workloads") => Some(StepKind::Workloads),
                    _ => None,
                })
                .collect();
            Ok((kinds, Some(r["pathways"].clone())))
        }
    }
}

fn execute_in(home: &Home, prog: &Progress, cancel: &Arc<AtomicBool>) -> Result<()> {
    prog.set_stage("Working out what to run");
    let (kinds, pathways) = plan_steps(home, &prog.check.borrow())?;
    prog.update(|c| {
        c.steps = kinds
            .iter()
            .map(|k| Step { kind: *k, state: "pending".into(), report: None, summary: None, error: None })
            .collect();
        c.pathways = pathways.clone();
    })?;
    // The plan, in the log first: what will run and what will not, and why.
    if let Some(ps) = pathways.as_ref().and_then(|p| p.as_array()) {
        prog.note("Plan:");
        for p in ps {
            prog.note(&format!(
                "  {} {}: {}",
                if p["will_run"] == true { "will run  " } else { "will not run" },
                p["title"].as_str().unwrap_or(""),
                p["why"].as_str().unwrap_or("")
            ));
        }
        if !ps.iter().any(|p| p["search"] == true && p["will_run"] == true) && !kinds.is_empty() {
            prog.note("  Only the project's own tests will run: nothing beyond them is searched.");
        }
        // A Compose file that names a settings file the project does not keep is read with simulated values: say so.
        let (root, declarations) = {
            let c = prog.check.borrow();
            (c.root.clone(), c.declarations.clone())
        };
        if let Ok(Some((_, _, warnings))) =
            geo_env::plan::normalize_compose_in(Path::new(&root), declarations.as_deref().map(Path::new))
        {
            for w in warnings.iter().filter_map(|w| w.strip_prefix(geo_env::plan::SIMULATED_ENV)) {
                prog.note(&format!("  Simulated settings: {w}."));
            }
        }
        prog.note("");
    }
    if kinds.is_empty() {
        prog.set_stage("Nothing in this project could be checked yet");
        return Ok(());
    }
    // The steps below run in containers: say so in words if that cannot work.
    crate::docker::preflight().map_err(|m| anyhow::anyhow!(m))?;
    for (i, kind) in kinds.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            prog.update(|c| c.steps[i].state = "cancelled".into())?;
            continue;
        }
        prog.update(|c| {
            c.steps[i].state = "running".into();
            c.stage = match kind {
                StepKind::Explore => {
                    "Preparing sandboxes and simulated tools (the first time can take a few minutes)".into()
                }
                StepKind::Tests => "Preparing sandboxes for the project's tests".into(),
                StepKind::Workloads => "Starting the project's services".into(),
                StepKind::Replay => "Preparing a clean start for the replay".into(),
                StepKind::Verify => "Preparing a clean start to replay the problem on your code as it is now".into(),
                StepKind::Keep => "Preparing a clean start to record the problem again".into(),
                StepKind::ModelUpgrade => {
                    "Preparing sandboxes to run the agent with the recorded model and the new one".into()
                }
                StepKind::Stability => {
                    "Preparing sandboxes to run your agent's tasks with and without each change".into()
                }
            };
        })?;
        prog.note(&format!("Step {}/{}: {}", i + 1, kinds.len(), kind.label()));
        prog.say("step", &format!("Step {} of {}: {}.", i + 1, kinds.len(), kind.label()));
        let started = std::time::Instant::now();
        let r = run_step(home, prog, *kind, cancel);
        let ended = match &r {
            Ok((_, summary)) => format!(
                "Step {}/{} finished in {}{}",
                i + 1,
                kinds.len(),
                took(started.elapsed()),
                match step_words(summary) {
                    w if w.is_empty() => String::new(),
                    w => format!(": {w}"),
                }
            ),
            Err(e) => format!(
                "Step {}/{} could not run (after {}): {}",
                i + 1,
                kinds.len(),
                took(started.elapsed()),
                plain_error(e)
            ),
        };
        prog.note(&ended);
        let secs = took(started.elapsed());
        prog.say(
            "result",
            &match &r {
                Ok((_, summary)) => {
                    format!(
                        "Step {} finished after {}. {}",
                        i + 1,
                        outcome::long_duration(&secs),
                        outcome::step_story(summary)
                    )
                }
                Err(e) => format!("Step {} could not run to the end. {}", i + 1, plain_error(e)),
            },
        );
        prog.note("");
        prog.update(|c| match r {
            Ok((report, summary)) => {
                c.steps[i].state =
                    if cancel.load(Ordering::SeqCst) && *kind == StepKind::Tests { "cancelled" } else { "done" }.into();
                c.steps[i].report = report;
                c.steps[i].summary = Some(summary);
            }
            Err(e) => {
                c.steps[i].state = "failed".into();
                c.steps[i].error = Some(plain_error(&e));
                c.steps[i].summary = Some(json!({"technical_error": format!("{e:#}")}));
            }
        })?;
    }
    Ok(())
}

/// A duration in words for the log ("4s", "1m 32s").
fn took(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 { format!("{s}s") } else { format!("{}m {}s", s / 60, s % 60) }
}

/// A step's result in words for the log: what ran and what it found.
fn step_words(s: &J) -> String {
    if let Some(t) = s["situation_result"].as_str() {
        return t.to_string();
    }
    let n = |k: &str| s[k].as_u64();
    let names =
        |k: &str| s[k].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ");
    let mut parts: Vec<String> = vec![];
    if let Some(r) = n("runs") {
        parts.push(format!("{r} run(s)"));
    }
    if let Some(p) = n("passed") {
        parts.push(format!(
            "{p} test(s) passed, {} failed, {} skipped",
            n("failed").unwrap_or(0),
            n("skipped").unwrap_or(0)
        ));
    }
    match (n("confirmed").unwrap_or(0), n("candidates").unwrap_or(0)) {
        (0, 0) => parts.push("no problems".into()),
        (c, k) => parts.push(format!("{c} confirmed problem(s), {k} to review")),
    }
    if !names("rules_checked").is_empty() {
        parts.push(format!("rules checked: {}", names("rules_checked")));
    }
    if !names("rules_not_exercised").is_empty() {
        parts.push(format!("rules never exercised: {}", names("rules_not_exercised")));
    }
    if s["time_limit_reached"] == true {
        parts.push("time limit reached".into());
    }
    parts.join("; ")
}

/// An error in words, with the likely cause when it is a common one.
fn plain_error(e: &anyhow::Error) -> String {
    let t = format!("{e:#}");
    let hint = if t.contains("Cannot connect to the Docker daemon")
        || t.contains("docker.sock")
        || t.contains("error during connect")
    {
        "Docker is not running or cannot be reached, so nothing was started. Start Docker and try again."
    } else if disk::is_disk_full_text(&t) {
        "The disk is full, so the check stopped. Nothing already recorded was lost. Free some space and run it again."
    } else if t.contains("pull") && (t.contains("denied") || t.contains("not found")) {
        "An image the project needs could not be downloaded."
    } else {
        "The check could not run to the end."
    };
    format!("{hint} ({})", t.lines().next().unwrap_or("").chars().take(300).collect::<String>())
}

fn run_step(home: &Home, prog: &Progress, kind: StepKind, cancel: &Arc<AtomicBool>) -> Result<(Option<String>, J)> {
    let (root, decl, opts) = {
        let c = prog.check.borrow();
        (PathBuf::from(&c.root), c.declarations.clone().map(PathBuf::from), c.options.clone())
    };
    let log = |l: &str| prog.log(l);
    match kind {
        StepKind::Explore => {
            prog.snapshot_campaigns();
            let mut o = explore_options(
                Duration::from_secs(opts.budget_secs.unwrap_or(DEFAULT_BUDGET_SECS)),
                opts.agent.clone(),
                decl,
            );
            // A bounded situation: one fault class, at one tool and operation, in one task if named.
            if let Some(sit) = opts.situation.as_ref().filter(|s| s.form == "bounded") {
                prog.say("setup", &sit.words);
                o.only_class = situation::fault_class(&sit.fault).map_err(anyhow::Error::msg)?;
                o.only_at = Some((sit.tool.clone(), sit.operation.clone()));
                o.scenario = sit.task.clone();
            }
            let report = crate::explore::explore(home, &root, &o, &log)?;
            // The code is still as the check found the problems. Each one's recording is saved right after the
            // check reports its result (`jobs::run_worker_with`); "Check my fix" waits for it if pressed early.
            if !opts.skip_baselines {
                let confirmed: Vec<String> = report["findings"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|f| f["intent"] != "candidate_rule")
                    .filter_map(|f| f["id"].as_str().map(String::from))
                    .take(crate::replay::MAX_BASELINES_PER_CHECK)
                    .collect();
                if !confirmed.is_empty() {
                    crate::replay::mark_baselines_pending(home, &confirmed);
                    let id = prog.check.borrow().id.clone();
                    home.store.put_kv(jobs::NS_BASELINES_TODO, &id, &serde_json::to_vec(&confirmed)?)?;
                }
            }
            let campaign = report["campaign"].as_str().unwrap_or("").to_string();
            prog.update(|c| {
                if !c.campaigns.contains(&campaign) {
                    c.campaigns.push(campaign.clone());
                }
            })?;
            let mut summary = summarize_explore(&report);
            if let Some(sit) = opts.situation.as_ref().filter(|s| s.form == "bounded") {
                let finished = summary["search_finished"].as_bool();
                summary["situation_result"] = json!(situation::bounded_result(
                    sit,
                    summary["confirmed"].as_u64().unwrap_or(0),
                    summary["candidates"].as_u64().unwrap_or(0),
                    finished
                ));
            }
            Ok((Some(campaign), summary))
        }
        StepKind::Tests => {
            let o = crate::run::RunOptions::default();
            let r = crate::run::run_tests(home, &root, &o, cancel, &log)?;
            let j = run_report_json(&r);
            home.store.put_kv(NS_RUN_REPORTS, &r.campaign, &serde_json::to_vec(&j)?)?;
            prog.update(|c| {
                if !c.campaigns.contains(&r.campaign) {
                    c.campaigns.push(r.campaign.clone());
                }
            })?;
            Ok((Some(r.campaign.clone()), summarize_tests(&r)))
        }
        StepKind::Workloads => {
            let recipes = if opts.recipes.is_empty() {
                let rd = last_readiness(home, &prog.check.borrow().project)?.unwrap_or(J::Null);
                rd["api_recipes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x.as_str().map(String::from))
                    .take(MAX_AUTO_WORKLOADS)
                    .collect()
            } else {
                opts.recipes.clone()
            };
            if recipes.is_empty() {
                bail!("no workloads to run");
            }
            let o = crate::workload::RunOptions {
                recipes,
                compose: vec![],
                repeat: 1,
                until_contention: false,
                config: None,
                declarations: decl,
            };
            let r = crate::workload::run(home, &root, &o, &log)?;
            let id = r["id"].as_str().map(String::from);
            if let Some(id) = &id {
                prog.update(|c| {
                    if !c.campaigns.contains(id) {
                        c.campaigns.push(id.clone());
                    }
                })?;
            }
            Ok((id, summarize_workloads(&r)))
        }
        StepKind::Replay => {
            let f = opts.finding.clone().context("no problem to replay")?;
            // The exact form of a situation: the recorded schedule with one fault choice changed. It is
            // a different run, so it is not recorded as a replay of the problem.
            if let Some(sit) = opts.situation.as_ref().filter(|s| s.form == "exact") {
                prog.say("setup", &sit.words);
                let edit = crate::explore::ScheduleEdit {
                    call: sit.call.clone().unwrap_or_default(),
                    fault: situation::fault_class(&sit.fault).map_err(anyhow::Error::msg)?,
                };
                let r = crate::explore::replay_edited(home, &f, &edit, &log)?;
                let key = format!("app-{}", prog.check.borrow().id);
                home.store.put_kv("situation-replays", &key, &serde_json::to_vec(&r)?)?;
                let diverged =
                    r["divergences"].as_array().is_some_and(|d| !d.is_empty()) || r["reproduction"] == "diverged";
                let verdict = r["verdict"].as_str().unwrap_or("unknown");
                let result = situation::exact_result(sit, verdict, diverged);
                return Ok((
                    Some(key),
                    json!({"reproduction": r["reproduction"], "label": "Changed call replayed", "explanation": result,
                        "situation_result": result, "verdict": verdict, "finding": f, "changed": r["changed"],
                        "edited": r["edited"], "divergences": r["divergences"]}),
                ));
            }
            crate::replay::save_baseline_if_unchanged(home, &f, &log);
            let mut r = crate::explore::replay(home, &f, &log)?;
            // Remember when, so the latest replay of a problem is well defined.
            r["recorded_ms"] = json!(jobs::now_ms());
            r["check"] = json!(prog.check.borrow().id);
            let key = format!("app-{}", prog.check.borrow().id);
            home.store.put_kv("replays", &key, &serde_json::to_vec(&r)?)?;
            let (label, why) = outcome::replay_label(r["reproduction"].as_str().unwrap_or(""));
            Ok((
                Some(key),
                json!({"reproduction": r["reproduction"], "label": label, "explanation": why,
                "finding": f, "changed": r["changed"]}),
            ))
        }
        StepKind::Verify => Ok((None, verify_fix(home, opts.finding.as_deref().unwrap_or(""), &log)?)),
        StepKind::Keep => Ok((None, keep_regression(home, opts.finding.as_deref().unwrap_or(""), &log)?)),
        StepKind::ModelUpgrade => {
            let m = opts.model_change.clone().context("no model change to check")?;
            let mut o = upgrade_options(&root, decl, &m);
            // A local model with no server running: start one the person's Ollama provides, for this
            // check only (never downloads; R18).
            let _server = if o.to.starts_with("ollama:") && o.endpoint.is_none() {
                let cfg = crate::local_model::LocalConfig::from_env();
                if crate::local_model::running(&cfg).is_none() {
                    crate::local_model::acquire(&cfg, &home.dir).ok().inspect(|h| o.endpoint = Some(h.endpoint.clone()))
                } else {
                    None
                }
            } else {
                None
            };
            let r = crate::upgrade::model_upgrade(home, &o, &log)?;
            let id = r["id"].as_str().map(String::from);
            Ok((id, outcome::model_change_summary(&r)))
        }
        StepKind::Stability => {
            let q = opts.stability.clone().context("no stability check was asked for")?;
            let mut o = stability_options(&root, decl, &q)?;
            // A local model with no server running: start one the person's Ollama provides, for this
            // check only (never downloads), as for a model change.
            let local =
                o.model.starts_with("ollama:") || o.candidate.as_deref().is_some_and(|c| c.starts_with("ollama:"));
            let _server = if local && o.endpoint.is_none() {
                let cfg = crate::local_model::LocalConfig::from_env();
                if crate::local_model::running(&cfg).is_none() {
                    crate::local_model::acquire(&cfg, &home.dir).ok().inspect(|h| o.endpoint = Some(h.endpoint.clone()))
                } else {
                    None
                }
            } else {
                None
            };
            let r = crate::stability::check(home, &o, &log)?;
            let id = r["id"].as_str().map(String::from);
            Ok((id, outcome::stability_summary(&r)))
        }
    }
}

/// Counts from an explore report: confirmed (approved rules violated),
/// candidates, and what is missing (unknown verdicts of approved rules,
/// incomplete evidence, cleanup problems).
pub fn summarize_explore(r: &J) -> J {
    let findings = r["findings"].as_array().cloned().unwrap_or_default();
    let confirmed = findings.iter().filter(|f| f["intent"] != "candidate_rule").count();
    let candidates = findings.len() - confirmed;
    let mut missing = vec![];
    let mut unknown = 0;
    let mut incomplete = 0;
    let mut broken = 0;
    let mut stalled = 0;
    for t in r["trials"].as_array().into_iter().flatten() {
        if t["complete_evidence"] == false {
            incomplete += 1;
        }
        // Live search: a run that was invalid or diverged gives no evidence;
        // a stalled one waited on something uncontrolled (a limit, stated).
        let end = t["end"].as_str().unwrap_or("complete");
        if end.starts_with("invalid") || end.starts_with("diverged") {
            broken += 1;
        }
        if end.starts_with("stalled") {
            stalled += 1;
        }
        for c in t["checks"].as_array().into_iter().flatten() {
            if c["verdict"] == "unknown" && c["intent"] != "candidate_rule" {
                unknown += 1;
            }
        }
    }
    if unknown > 0 {
        missing.push(format!("{unknown} rule check(s) could not decide: the evidence they need was missing"));
    }
    if incomplete > 0 {
        missing.push(format!("{incomplete} run(s) lost some of what happened (observation incomplete)"));
    }
    if broken > 0 {
        missing.push(format!("{broken} run(s) did not go as Geometer directed them, so they show nothing"));
    }
    if r["trials"].as_array().is_none_or(|t| t.is_empty()) {
        missing.push("no agent task ran".into());
    }
    // A twin answers only what its recording showed. A run that made another call was told "not simulated", so
    // what the service would have done is unknown: couldn't tell, never a pass (a confirmed problem still counts).
    for t in r["twins"].as_array().into_iter().flatten() {
        let calls: Vec<String> = t["unsimulated_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| format!("{} (x{})", c["call"].as_str().unwrap_or(""), c["times"]))
            .collect();
        if !calls.is_empty() {
            missing.push(format!(
                "{} run(s) made a call outside what the twin of {} was shown ({}); each was answered \"{}\", so what the service would have done is unknown (couldn't tell)",
                t["runs_with_unsimulated_calls"],
                t["tool"].as_str().unwrap_or(""),
                calls.join(", "),
                geo_infer::twin::UNSEEN
            ));
        }
    }
    // A check in which no run reached a tool call tried nothing: it is "couldn't run" (start failure) or
    // "couldn't tell" (the agent made no tool calls), never "no problems found".
    let mut infrastructure: Vec<String> = vec![];
    let mut agent_not_run = J::Null;
    if let Some(m) = outcome::agent_not_run_message(r["trials"].as_array().map(Vec::as_slice).unwrap_or_default()) {
        agent_not_run = json!(if m.0 { "start_failed" } else { "no_tool_calls" });
        infrastructure.push(m.1);
    }
    let approved_not_exercised: Vec<String> = r["coverage"]["rules_not_exercised"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str())
        .filter(|id| {
            r["rules"].as_array().into_iter().flatten().any(|rr| rr["id"] == *id && rr["intent"] != "candidate_rule")
        })
        .map(String::from)
        .collect();
    json!({
        "confirmed": confirmed,
        "candidates": candidates,
        "missing": missing,
        "infrastructure": infrastructure,
        "agent_not_run": agent_not_run,
        "runs": r["trials"].as_array().map_or(0, |t| t.len()),
        "rules_checked": r["coverage"]["rules_exercised"],
        "rules_not_exercised": r["coverage"]["rules_not_exercised"],
        "approved_rules_not_exercised": approved_not_exercised,
        // ADR-0042: what was and was not observed of the tools inside the agent's own process.
        "in_process": r["in_process"]["note"],
        "in_process_detail": r["in_process"]["detail"],
        "time_limit_reached": r["coverage"]["budget_exhausted"] == true
            || r["coverage"]["scenarios_skipped_for_budget"].as_array().is_some_and(|a| !a.is_empty()),
        "stalled_runs": stalled,
        "search_finished": r["coverage"]["scenarios"].as_array().map(|a| a.iter().all(|s| s["finished"] == true)),
        "all_tools_simulated": r["safe_test"]["claim"],
        "twins": r["twins"],
        "cleanup_problems": r["cleanup_problems"],
    })
}

/// "Couldn't run: <reason> (the project's own test command <name>)"; the full output stays in the log.
pub(crate) fn couldnt_run_words(target: &str, why: &str) -> String {
    format!("Couldn't run: {why} (the project's own test command {target})")
}

fn summarize_tests(r: &crate::run::RunReport) -> J {
    let mut passed = 0;
    let mut failed = 0;
    let mut skipped = 0;
    let mut not_run = 0;
    for c in r.runs.iter().flat_map(|x| &x.cases) {
        match c.outcome {
            TestOutcome::Passed => passed += 1,
            TestOutcome::Failed | TestOutcome::Errored => failed += 1,
            TestOutcome::Skipped => skipped += 1,
            TestOutcome::NotRun => not_run += 1,
        }
    }
    // A command that could not run in the sandbox is a "couldn't run", not a problem of the project.
    let mut infrastructure: Vec<String> = vec![];
    let mut exit_only_failures = 0;
    // One line per target, also for a target whose other tests ran: modules missing from the sandbox (`without_missing_modules`)
    // took their tests out of the failures and left this note.
    for x in r.runs.iter().filter(|x| x.complete && x.exit_code != Some(0)) {
        match crate::run::couldnt_run(x.notes.iter().map(String::as_str)) {
            Some(why) => infrastructure.push(couldnt_run_words(x.target.as_str(), why)),
            None if x.cases.is_empty() => exit_only_failures += 1,
            None => {}
        }
    }
    let mut missing = vec![];
    if !r.all_complete() {
        missing.push("some test results are incomplete (a target was blocked, timed out or wrote no report)".into());
    }
    for (t, why) in &r.skipped {
        missing.push(format!("{t} did not run: {why}"));
    }
    if r.runs.is_empty() && r.skipped.is_empty() {
        missing.push("no test ran".into());
    }
    json!({
        "confirmed": failed + exit_only_failures,
        "candidates": 0,
        "missing": missing,
        "infrastructure": infrastructure,
        "passed": passed, "failed": failed, "skipped": skipped, "not_run": not_run,
        "targets": r.runs.len(),
        "cancelled": r.cancelled,
    })
}

fn summarize_workloads(r: &J) -> J {
    let (mut confirmed, mut candidates, mut broken) = (0, 0, 0);
    // What did not run, in plain words: the workload, the step and why (the first few; the count says the rest).
    let mut why: Vec<String> = vec![];
    for run in r["runs"].as_array().into_iter().flatten() {
        for a in run["attempts"].as_array().into_iter().flatten() {
            for f in a["findings"].as_array().into_iter().flatten() {
                if f["intent"] == "approved_rule" {
                    confirmed += 1;
                } else {
                    candidates += 1;
                }
            }
            let mut first: Option<String> = None;
            for n in a["nodes"].as_array().into_iter().flatten() {
                let reason = n["error"].as_str().or_else(|| n["skipped"].as_str());
                if let Some(reason) = reason {
                    // Steps skipped only because an earlier step did not complete are not the cause.
                    if first.is_none()
                        || !reason.ends_with("did not complete")
                            && first.as_deref().is_some_and(|f| f.contains("did not complete"))
                    {
                        first = Some(format!(
                            "`{}` step `{}`: {}",
                            run["recipe"].as_str().unwrap_or("a workload"),
                            n["op"].as_str().unwrap_or("?"),
                            reason.chars().take(200).collect::<String>()
                        ));
                    }
                }
            }
            if let Some(f) = first {
                broken += 1;
                if why.len() < 3 && !why.contains(&f) {
                    why.push(f);
                }
            }
        }
    }
    let missing: Vec<String> = if broken > 0 {
        vec![format!("{broken} workload run(s) had a step that could not run: {}", why.join("; "))]
    } else {
        vec![]
    };
    json!({"confirmed": confirmed, "candidates": candidates, "missing": missing,
        "runs": r["runs"].as_array().map_or(0, |x| x.len())})
}

/// The JSON a test run is kept as (same fields as `geo run --json`).
pub fn run_report_json(r: &crate::run::RunReport) -> J {
    let enc = |b: Vec<u8>| serde_json::from_slice::<J>(&b).unwrap_or(J::Null);
    json!({
        "campaign": r.campaign,
        "graph": enc(r.graph.encode()),
        "runs": r.runs.iter().map(|x| enc(x.encode())).collect::<Vec<_>>(),
        "skipped": r.skipped.iter().map(|(t, w)| json!({"target": t.as_str(), "reason": w})).collect::<Vec<_>>(),
        "cancelled": r.cancelled,
    })
}

// ------------------------------------------------------------ problems

/// Problems found in a project: agent findings (explore), failed tests and
/// workload rule findings, newest checks first.
pub fn problems(home: &Home, project_id: &str) -> Result<Vec<J>> {
    let p = project(home, project_id)?;
    let mut out = vec![];
    for (_, b) in home.store.list_kv(crate::explore::NS_FINDINGS)? {
        let Ok(f) = Finding::decode(&b) else { continue };
        let root =
            home.store.get_kv("campaign-roots", f.campaign.as_str())?.map(|b| String::from_utf8_lossy(&b).into_owned());
        if root.as_deref() != Some(p.root.as_str()) {
            continue;
        }
        let mut s = story::problem_summary(home, &f);
        if let Some(c) = jobs::list(home)?.into_iter().find(|c| c.campaigns.iter().any(|x| x == f.campaign.as_str())) {
            s["check"] = json!(c.id);
            s["found_ms"] = json!(c.finished_ms.or(c.started_ms));
        }
        out.push(s);
    }
    for (campaign, b) in home.store.list_kv(NS_RUN_REPORTS)? {
        let Ok(r) = serde_json::from_slice::<J>(&b) else { continue };
        let checks = jobs::list(home)?;
        let Some(c) = checks.iter().find(|c| c.project == p.id && c.campaigns.contains(&campaign)) else { continue };
        for run in r["runs"].as_array().into_iter().flatten() {
            for case in run["cases"].as_array().into_iter().flatten() {
                if case["outcome"] == "failed" || case["outcome"] == "errored" {
                    out.push(json!({
                        "id": format!("test:{campaign}:{}", case["id"].as_str().unwrap_or("")),
                        "kind": "test",
                        "headline": format!("Test {} failed", case["id"].as_str().unwrap_or("")),
                        "rule": J::Null,
                        "status": "confirmed",
                        "detail": case["message"],
                        "check": c.id, "found_ms": c.finished_ms,
                    }));
                }
            }
        }
    }
    for (wid, b) in home.store.list_kv(crate::workload::NS)? {
        let Ok(r) = serde_json::from_slice::<J>(&b) else { continue };
        if r["root"] != p.root.as_str() {
            continue;
        }
        for run in r["runs"].as_array().into_iter().flatten() {
            for a in run["attempts"].as_array().into_iter().flatten() {
                for f in a["findings"].as_array().into_iter().flatten() {
                    out.push(json!({
                        "id": format!("workload:{wid}:{}:{}", run["recipe"].as_str().unwrap_or(""), f["rule"].as_str().unwrap_or("")),
                        "kind": "workload",
                        "headline": format!("A rule broke while exercising {}", run["recipe"].as_str().unwrap_or("the app")),
                        "rule": f["rule"], "status": if f["intent"] == "approved_rule" { "confirmed" } else { "suggested" },
                        "detail": f["detail"],
                    }));
                }
            }
        }
    }
    out.sort_by(|a, b| b["found_ms"].as_u64().unwrap_or(0).cmp(&a["found_ms"].as_u64().unwrap_or(0)));
    Ok(out)
}

/// One problem, read for people (agent findings).
pub fn problem(home: &Home, id: &str) -> Result<J> {
    let f = Finding::decode(
        &home.store.get_kv(crate::explore::NS_FINDINGS, id)?.with_context(|| format!("no problem {id}"))?,
    )?;
    let root =
        home.store.get_kv("campaign-roots", f.campaign.as_str())?.map(|b| String::from_utf8_lossy(&b).into_owned());
    // Q32: evidence is bound to the revision it was found on; a changed
    // project marks it stale (the stored evidence itself never changes).
    // Kept checks live in the project (`.geometer/regressions/`) but never
    // change what runs, so keeping one must not mark the evidence stale:
    // the recorded revision may match with or without them.
    let current = root
        .as_deref()
        .and_then(|r| geo_discover::discover(Path::new(r), &Default::default()).ok())
        .map(|g| g.revision.digest.as_str().to_string())
        .map(|full| {
            let without = root.as_deref().and_then(|r| crate::replay::revision_of(Path::new(r)).ok());
            match without {
                Some(w) if w.as_str() == f.replay.revision.as_str() => w.as_str().to_string(),
                _ => full,
            }
        });
    let mut s = story::story(home, id, current.as_deref())?;
    // Rules no run exercised, in words (best effort: the rule set is read
    // again from the project; an id that no longer exists stays an id).
    if let (Some(root), Some(nx)) = (root.as_deref(), s["limits"]["not_checked"].as_array().cloned())
        && !nx.is_empty()
    {
        let dd = home
            .store
            .get_kv(crate::explore::NS_DECLARATIONS, f.campaign.as_str())?
            .map(String::from_utf8)
            .transpose()?;
        let words: std::collections::BTreeMap<String, String> =
            readiness::rules(home, Path::new(root), dd.as_deref().map(Path::new))
                .map(|r| {
                    ["yours", "suggested", "in_use", "not_relevant", "covered"]
                        .iter()
                        .flat_map(|k| r[*k].as_array().cloned().unwrap_or_default())
                        .filter_map(|x| Some((x["id"].as_str()?.to_string(), x["plain"].as_str()?.to_string())))
                        .collect()
                })
                .unwrap_or_default();
        s["limits"]["not_checked_plain"] = json!(
            nx.iter()
                .filter_map(|x| x.as_str())
                .map(|id| words.get(id).cloned().unwrap_or_else(|| id.to_string()))
                .collect::<Vec<_>>()
        );
    }
    let why = cannot_replay_live(home, id);
    let avail = match &why {
        None => json!({"available": true}),
        Some(r) => json!({"available": false, "reason": r}),
    };
    let kept = kept_for(home, id);
    let mut keep = avail.clone();
    keep["kept"] = json!(kept.is_some());
    keep["regression"] = kept.as_ref().map_or(J::Null, |k| k["regression"].clone());
    keep["file"] = kept.as_ref().map_or(J::Null, |k| k["file"].clone());
    s["actions"] = json!({"replay": {"available": true}, "verify": avail, "keep": keep});
    s["fix_check"] = latest_problem_check(home, id, CheckKind::Verify).unwrap_or(J::Null);
    s["keep_check"] = latest_problem_check(home, id, CheckKind::Keep).unwrap_or(J::Null);
    if let Some(c) = jobs::list(home)?.into_iter().find(|c| c.campaigns.iter().any(|x| x == f.campaign.as_str())) {
        s["check"] = json!(c.id);
    }
    Ok(s)
}

// --------------------------------------------------------------- rules

pub fn rules(home: &Home, project_id: &str) -> Result<J> {
    let p = project(home, project_id)?;
    readiness::rules(home, &live_root(&p)?, decl_path(&p).as_deref())
}

/// "Use this rule" (accept), "Check it in CI" (enable CI) or "Not relevant"
/// (reject) for one suggested rule's exact meaning.
pub fn review_rule(home: &Home, project_id: &str, rule: &str, decision: &str, note: &str) -> Result<J> {
    let mut out = review_rules(home, project_id, &[rule.to_string()], decision, note)?;
    match out.pop() {
        Some(v) if v.get("error").is_some() => bail!("{}", v["error"].as_str().unwrap_or("")),
        v => Ok(v.unwrap_or(J::Null)),
    }
}

/// The same decision for several suggested rules at once (a whole group). Each rule still gets its own
/// review record; the proposals are worked out once.
pub fn review_rules(home: &Home, project_id: &str, rules: &[String], decision: &str, note: &str) -> Result<Vec<J>> {
    let p = project(home, project_id)?;
    let root = live_root(&p)?;
    // Zero-configuration onboarding: candidates from inferred tool contracts are reviewed like any other.
    let effective =
        crate::infer::resolve(home, &root, decl_path(&p).as_deref(), false, &|_| {})?.dir.or_else(|| decl_path(&p));
    let decl = crate::decl::Declarations::resolve(&root, effective.as_deref())?;
    let graph = geo_discover::discover(&root, &Default::default())?;
    let spec = geo_env::plan::plan_with_declarations(&root, &graph, decl.for_plan())?.spec;
    let proposed = crate::rules::propose_persisted(home, &root, &spec, &decl.file("rules.toml"))?;
    let d = match decision {
        "use" | "accept" => crate::rules::Decision::Accept,
        "ci" | "enable_ci" => crate::rules::Decision::EnableCi,
        "not_relevant" | "reject" => crate::rules::Decision::Reject,
        other => bail!("unknown decision {other}"),
    };
    let reviewer = crate::rules::default_reviewer();
    // One rule that cannot take the decision (already in use, gone since the page was read) does not stop the
    // others: it is reported with why.
    Ok(rules
        .iter()
        .map(|rule| {
            crate::rules::review(home, &proposed, rule, d, &reviewer, note)
                .unwrap_or_else(|e| json!({"rule": rule, "error": format!("{e:#}")}))
        })
        .collect())
}

// ------------------------------------------------------ fix and keep

/// A problem cannot be checked or kept live; `reason` says why in plain
/// words. Surfaces show it before anything starts (HTTP 409).
#[derive(Debug, Clone, Serialize)]
pub struct Unavailable {
    pub feature: &'static str,
    pub reason: String,
}

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is not available for this problem: {}", self.feature, self.reason)
    }
}

impl std::error::Error for Unavailable {}

/// Plain words for why a problem cannot be replayed live (what
/// `replay::load` could not find).
pub fn plain_unavailable(e: &anyhow::Error) -> String {
    let t = format!("{e:#}");
    if t.contains("recorded before live search") {
        "Geometer found it before it could replay runs live, so the recorded run cannot be repeated. Run Check this project again to find it with the current search.".into()
    } else if t.contains("no longer declared") {
        "The task it came from is no longer in the project's task list, so the recorded run cannot be repeated. Put the task back, or run Check this project again.".into()
    } else if t.contains("no finding") || t.contains("campaign root missing") {
        "Geometer no longer has the record of where this problem was found. Run Check this project again.".into()
    } else {
        format!(
            "Geometer cannot repeat this problem's recorded run ({}).",
            t.lines().next().unwrap_or("").chars().take(200).collect::<String>()
        )
    }
}

/// Whether a problem's run can be repeated live (cheap: reads records only).
/// `Some(reason)` when it cannot.
pub fn cannot_replay_live(home: &Home, finding: &str) -> Option<String> {
    crate::replay::load(home, finding).err().map(|e| plain_unavailable(&e))
}

/// "Check my fix": replay a problem on the project as it is now and try
/// nearby cases (`replay::verify`, default checkout). Returns the step
/// summary in words; the full record is stored by the host.
pub fn verify_fix(home: &Home, finding: &str, log: &dyn Fn(&str)) -> Result<J> {
    if let Some(reason) = cannot_replay_live(home, finding) {
        bail!(Unavailable { feature: "Check my fix", reason });
    }
    match crate::replay::verify(home, finding, None, log) {
        Ok(v) => Ok(outcome::fix_summary(&v)),
        Err(e) if e.downcast_ref::<crate::replay::NoBaseline>().is_some() => Ok(outcome::no_baseline_fix(finding)),
        Err(e) => Err(e),
    }
}

/// "Keep this check": turn a problem into a kept regression that `geo ci`
/// runs (`replay::keep_regression`; idempotent).
pub fn keep_regression(home: &Home, finding: &str, log: &dyn Fn(&str)) -> Result<J> {
    if let Some(reason) = cannot_replay_live(home, finding) {
        bail!(Unavailable { feature: "Keep this check", reason });
    }
    match crate::replay::keep_regression_with(home, finding, &crate::replay::KeepOptions { allow: vec![] }, log) {
        Ok(k) => Ok(outcome::keep_summary(&k)),
        Err(e) if e.downcast_ref::<crate::replay::NoBaseline>().is_some() => Ok(outcome::no_baseline_keep(finding)),
        Err(e) => Err(e),
    }
}

/// The last `geo mcp try` of a project (ADR-0053), for the project page's small card; `{}` when there is none.
/// `kept` says whether a recorded try could be kept now, and which tries are already kept.
pub fn mcp_try(home: &Home, project_id: &str) -> Result<J> {
    let p = project(home, project_id)?;
    let root = live_root(&p)?;
    let Some(mut last) = crate::mcp_try::last(home, &root) else { return Ok(json!({})) };
    last["can_keep"] =
        json!(last["recorded_model"] == true && last["command"].as_array().is_some_and(|c| !c.is_empty()));
    last["kept"] = json!(
        crate::mcp_try::kept(&root).iter().filter_map(|c| c["id"].as_str().map(String::from)).collect::<Vec<_>>()
    );
    Ok(last)
}

/// "Keep this check" on that card: the person's click writes the try's check and tape into the project.
pub fn mcp_try_keep(home: &Home, project_id: &str) -> Result<J> {
    let p = project(home, project_id)?;
    crate::mcp_try::keep_check(home, &live_root(&p)?)
}

/// Where the project page's "Wrap your MCP servers" step stands: how many servers its MCP files hold, how many are not
/// wrapped, and the plain preview of the change (ADR-0053 M8). Reads only.
pub fn mcp_wrap(home: &Home, project_id: &str) -> Result<J> {
    let p = project(home, project_id)?;
    crate::mcp_onboard::status(&live_root(&p)?, wrap_home(home).as_deref())
}

/// The same step, after the person pressed the confirm button: writes the MCP files. Only the workspace's own button
/// reaches this; there is no assistant tool for it.
pub fn mcp_wrap_apply(home: &Home, project_id: &str) -> Result<J> {
    let p = project(home, project_id)?;
    crate::mcp_onboard::wrap_project(&live_root(&p)?, wrap_home(home).as_deref())
}

/// A wrapped entry names `--home` only when this is not the default records folder.
fn wrap_home(home: &Home) -> Option<PathBuf> {
    (home.dir != Home::default_dir()).then(|| home.dir.clone())
}

/// Kept checks for a project, each with its last result in words.
pub fn regressions(home: &Home, project_id: &str) -> Result<J> {
    let p = project(home, project_id)?;
    let root = live_root(&p)?;
    let r = crate::replay::regressions_in(home, &root, decl_path(&p).as_deref())?;
    let kept: Vec<J> = r["regressions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|k| {
            let (label, why) = outcome::kept_result_label(k["last_verdict"].as_str());
            let headline = k["finding"]
                .as_str()
                .and_then(|f| home.store.get_kv(crate::explore::NS_FINDINGS, f).ok().flatten())
                .and_then(|b| Finding::decode(&b).ok())
                .map(|f| story::problem_summary(home, &f)["headline"].clone());
            json!({"regression": k["regression"], "finding": k["finding"], "headline": headline,
                "rule": k["rule"], "scope": k["scope"], "file": k["file"],
                "last_verdict": k["last_verdict"], "last_label": label, "last_explanation": why})
        })
        .collect();
    Ok(json!({"available": true, "kept": kept}))
}

/// The regression kept for a problem, if any.
fn kept_for(home: &Home, finding: &str) -> Option<J> {
    home.store
        .list_kv(crate::replay::NS_REGRESSION_META)
        .ok()?
        .into_iter()
        .filter_map(|(k, v)| {
            let m: J = serde_json::from_slice(&v).ok()?;
            (m["finding"] == finding).then(|| json!({"regression": k, "file": m["file"], "kept_at": m["kept_at"]}))
        })
        .max_by_key(|m| m["kept_at"].as_u64().unwrap_or(0))
}

/// The latest check of a kind for a problem (any state), compact.
fn latest_problem_check(home: &Home, finding: &str, kind: CheckKind) -> Option<J> {
    let mut c = jobs::list(home)
        .ok()?
        .into_iter()
        .filter(|c| c.kind == kind && c.options.finding.as_deref() == Some(finding))
        .max_by_key(|c| c.created_ms)?;
    jobs::refresh(home, &mut c).ok()?;
    let v = check_view(home, &c);
    let sum = v["steps"][0]["summary"].clone();
    Some(json!({"check": c.id, "state": c.state.as_str(), "stage": c.stage, "finished_ms": c.finished_ms,
        "error": v["steps"][0]["error"], "summary": if sum.is_object() { sum } else { J::Null }}))
}

// ------------------------------------------------------------- history

/// What happened in a project, newest first: checks, replays and reviews.
pub fn history(home: &Home, project_id: &str) -> Result<Vec<J>> {
    let mut out: Vec<J> = checks(home, Some(project_id))?
        .into_iter()
        .map(|c| {
            json!({"kind": "check", "id": c["id"], "title": c["title"], "headline": c["headline"], "state": c["state"],
                "when_ms": c["created_ms"], "finished_ms": c["finished_ms"]})
        })
        .collect();
    out.sort_by(|a, b| b["when_ms"].as_u64().unwrap_or(0).cmp(&a["when_ms"].as_u64().unwrap_or(0)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_grant_fails_closed_when_the_folder_is_replaced() {
        let parent = tempfile::tempdir().unwrap();
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::open(home_dir.path()).unwrap();
        let root = parent.path().join("proj");
        std::fs::create_dir(&root).unwrap();
        let p = open_project(&home, &root, None).unwrap();
        assert!(live_root(&p).is_ok());
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::remove_dir(&root).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &root).unwrap();
        assert!(live_root(&p).is_err(), "a folder replaced by a link elsewhere is refused");
        std::fs::remove_file(&root).unwrap();
        assert!(live_root(&p).is_err(), "a removed folder is refused");
        assert!(open_project(&home, Path::new("/definitely/not/here"), None).is_err());
    }

    #[test]
    fn a_model_change_check_refuses_cloud_and_missing_models_in_words_before_anything_starts() {
        let (parent, home_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let home = Home::open(home_dir.path()).unwrap();
        let root = parent.path().join("proj");
        std::fs::create_dir(&root).unwrap();
        let p = open_project(&home, &root, None).unwrap();
        let launcher = jobs::Launcher::Thread;
        let ask = |model: &str| {
            let options = CheckOptions {
                model_change: Some(jobs::ModelChange { model: model.into(), ..Default::default() }),
                ..Default::default()
            };
            start_check(&home, &launcher, &p.id, CheckRequest { kind: Some(CheckKind::ModelUpgrade), options })
                .unwrap_err()
                .to_string()
        };
        assert!(ask("").contains("choose the model to switch to"));
        assert!(ask("ollama:glm-5.1:cloud").contains("cloud"));
        assert!(ask("gpt-4o").contains("unknown model backend"));
        // A hosted model is refused, in words, until the customer agrees (scope "check").
        let hosted = ask("openai:gpt-x@https://api.example.com/v1");
        assert!(hosted.contains("outside this machine") && hosted.contains("--allow-hosted-model"), "{hosted}");
        assert!(ask("geometer:big").contains("not available yet"));
        // Consent given but no token budget for a model of unknown price: said up front.
        let consented = jobs::ModelChange {
            model: "openai:gpt-x@https://api.example.com/v1".into(),
            allow_hosted_model: true,
            ..Default::default()
        };
        let options = CheckOptions { model_change: Some(consented), ..Default::default() };
        let why = start_check(&home, &launcher, &p.id, CheckRequest { kind: Some(CheckKind::ModelUpgrade), options })
            .unwrap_err()
            .to_string();
        assert!(why.contains("no API key") || why.contains("billed by your provider"), "{why}");
        assert!(checks(&home, Some(&p.id)).unwrap().is_empty(), "nothing was recorded");
    }

    #[test]
    fn the_model_change_plan_names_both_models_asks_once_per_host_then_shows_the_estimate() {
        let apps = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications");
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::open(home_dir.path()).unwrap();
        let p = open_project(&home, &apps.join("r4/refund-agent"), Some(&apps.join("r9/upgrade-py"))).unwrap();
        let hosted =
            jobs::ModelChange { model: "openai:gpt-x@https://models.example.test/v1".into(), ..Default::default() };
        let plan = model_change_plan(&home, &p.id, &hosted).unwrap();
        // The agent's model is read from its source: a best guess with one plain question (its address is a stand-in).
        assert_eq!(plan["from"]["spec"], "openai:gpt-4o-mini@https://api.openai.com/v1");
        assert_eq!(plan["from"]["confident"], false);
        assert!(plan["from"]["question"].as_str().unwrap().contains("Is that right?"), "{plan}");
        // One agreement per hosted host, asked before anything is sent; no estimate yet.
        let hosts: Vec<&str> =
            plan["consent_needed"].as_array().unwrap().iter().map(|c| c["host"].as_str().unwrap()).collect();
        assert_eq!(hosts, ["models.example.test", "api.openai.com"], "{plan}");
        assert!(plan["estimate"].is_null());
        for h in hosts {
            let g = allow_model_host(&home, h).unwrap();
            assert_eq!(g["scope"], "check");
        }
        let plan = model_change_plan(&home, &p.id, &hosted).unwrap();
        assert!(plan["consent_needed"].as_array().unwrap().is_empty(), "{plan}");
        assert!(plan["error"].as_str().unwrap().contains("API key"), "agreed, but no key: said in words: {plan}");
        // Both sides local scripts: free, an estimate before anything starts, and the answer is remembered.
        let script = "{\"model\": \"m\", \"responses\": []}".to_string();
        let local = jobs::ModelChange {
            model: "scripted".into(),
            script: Some(script.clone()),
            from: Some("scripted".into()),
            from_script: Some(script),
            ..Default::default()
        };
        let plan = model_change_plan(&home, &p.id, &local).unwrap();
        assert_eq!(plan["from"]["confident"], true);
        assert_eq!(plan["estimate"]["calls"]["expected"], 12, "{plan}");
        assert_eq!(plan["estimate"]["cost_usd_micros"], 0);
        // A plan only shows a guess: the answer is kept when the check starts, not when it is looked at.
        let again = model_change_plan(&home, &p.id, &jobs::ModelChange { from: None, ..local.clone() }).unwrap();
        assert_ne!(again["from"]["spec"], "scripted");
        assert_eq!(again["from"]["confident"], false);
        remember_current_model(&home, &p.id, "scripted");
        let again = model_change_plan(&home, &p.id, &jobs::ModelChange { from: None, ..local.clone() }).unwrap();
        assert_eq!(again["from"]["spec"], "scripted");
        assert_eq!(again["from"]["confident"], true, "the question is asked once");
    }

    #[test]
    fn names_are_bounded_on_a_char_boundary() {
        let n = bound_name("€".repeat(200));
        assert!(n.len() <= 256 && "€".repeat(200).starts_with(&n));
    }

    #[test]
    fn a_problem_that_cannot_be_replayed_live_says_so_in_words_up_front() {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(d.path()).unwrap();
        // Unknown to the store.
        let why = cannot_replay_live(&home, "f-nope").expect("cannot replay");
        assert!(why.contains("Run Check this project again"), "{why}");
        assert!(!why.contains("anyhow") && !why.contains("finding f-nope"));
        for e in
            ["f was recorded before live search (one-shot faults, no schedule): x", "scenario s is no longer declared"]
        {
            let w = plain_unavailable(&anyhow::anyhow!(e.to_string()));
            assert!(w.ends_with('.') && !w.contains("scenario s"), "{w}");
        }
        let err = verify_fix(&home, "f-nope", &|_| {}).unwrap_err();
        assert!(err.downcast_ref::<Unavailable>().is_some());
        assert!(format!("{err}").starts_with("Check my fix is not available for this problem: "));
        let err = keep_regression(&home, "f-nope", &|_| {}).unwrap_err();
        assert!(format!("{err}").starts_with("Keep this check is not available for this problem: "));
    }

    #[test]
    fn kept_checks_of_a_project_start_empty_and_available() {
        let parent = tempfile::tempdir().unwrap();
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(d.path()).unwrap();
        let p = open_project(&home, parent.path(), None).unwrap();
        let r = regressions(&home, &p.id).unwrap();
        assert_eq!(r["available"], true);
        assert!(r["kept"].as_array().unwrap().is_empty());
    }
}
