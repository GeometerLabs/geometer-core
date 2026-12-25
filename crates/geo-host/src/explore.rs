//! `geo explore` and `geo replay` (architecture §10, §14; plans R4d, R6,
//! R7): exploration of agent tasks in the controlled tool world, and replay
//! of a finding from a clean reset with the recorded model tape.
//!
//! Tasks, scenarios and approved rules are the developer's declarations
//! (`.geometer/tasks.toml`, `.geometer/rules.toml`): business intent is not
//! inferred. Every effectful operation with an intent key also yields a
//! candidate at-most-once rule; its findings are labelled candidate and
//! cannot gate CI (see geo-rules activation).
//!
//! Exploration is live (R6/R7): the tool gateways run in controlled mode,
//! each scenario (a declared `[[scenario]]` of tasks run together, or a
//! task alone) is searched by `geo_search::Explorer` through
//! [`crate::live::LiveAdapter`], one trial per verified reset. The default
//! is bounded exhaustive search (depth and trial bounds), followed by seeded
//! random walks when the exhaustive budget ran out; sleep sets and
//! source-set DPOR run only when the live adapter passed
//! `geo_search::conformance` in this environment. Lost replies are
//! alternatives the search permits, not one-shot plans. Findings keep the
//! Finding/ReplayRecipe shape and store the permitted schedule so a replay
//! can force it. The report carries reach, unexplored alternatives,
//! exhausted budgets, conformance and the operations first reached by
//! re-execution; never a percentage of possible behaviour.

use crate::decl::Declarations;
use crate::home::Home;
use crate::live::{self, Actor, Evidence, LiveAdapter, LiveOptions, ObserverState};
use anyhow::{Context, Result, anyhow, bail};
use geo_contracts::*;
use geo_env::runtime::{Env, EnvOptions};
use geo_env::tools::ModelMode;
use geo_search::{Config, Dependence, End, Explorer, conformance};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub use crate::adapter_run::{AdapterExploreOptions, AdapterExploreReport, explore_adapter};

pub const TASKS: &str = ".geometer/tasks.toml";
pub const RULES: &str = ".geometer/rules.toml";
/// Store namespaces: explore reports, findings, campaign roots.
pub const NS_REPORTS: &str = "explore";
pub const NS_FINDINGS: &str = "findings";
/// Store namespace: the forced schedule and scenario of a live finding.
pub const NS_SCHEDULES: &str = "finding-schedules";
/// The gateway's lost-reply fault (geo-gateway `control::FAULT_DROP_RESPONSE`):
/// the decision name a live finding's `FaultChoice` records.
pub const FAULT_DROP_RESPONSE: &str = "fault-drop-response";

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

impl Task {
    /// The command with its input substituted.
    pub fn command(&self) -> String {
        self.run.replace("{input}", &shell_quote(&self.input))
    }
}

/// Pass-through hop service declared in `tasks.toml` (`[[hop]] service = "guard"`, ADR-0052 Slice 16a).
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
struct HopDecl {
    service: String,
    #[serde(default)]
    tools: Vec<String>,
}

/// Tasks explored together: every task is an actor of each trial.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
struct ScenarioDecl {
    id: String,
    tasks: Vec<String>,
    /// Fault classes offered (ADR-0028 & ADR-0052 Slice 16): `true` (the default) is the lost reply
    /// of an effectful call, `false` excludes every class (each is listed as excluded, the
    /// unsupported control), and a list names the classes: `lost_reply`, `lost_request`, `partial`,
    /// `ack_loss`, `crash`, `provider_slow` (or `provider_slow:<ms>`), `provider_refuse`,
    /// `dependency_pause` (or their `FaultClass` names).
    #[serde(default = "yes_faults")]
    faults: FaultsDecl,
    /// R7 live timers: offer the virtual expiry of armed approvals and
    /// leases as alternatives (default true). `false` is the uncontrolled
    /// control: the timers are listed as excluded, never explored.
    #[serde(default = "yes")]
    timers: bool,
    /// Optional delay (ms) for `provider_slow` (default 2000 ms).
    #[serde(default)]
    provider_slow_ms: Option<u64>,
    /// Store service container(s) to pause/unpause when `dependency_pause` is enabled in `faults`.
    #[serde(default)]
    store_services: Vec<String>,
    /// Duration (ms) a paused store container stays paused before unpausing (default 1500 ms).
    #[serde(default)]
    pause_duration_ms: Option<u64>,
}

fn yes() -> bool {
    true
}

fn yes_faults() -> FaultsDecl {
    FaultsDecl::On(true)
}

#[derive(Deserialize, Clone, Debug)]
#[serde(untagged)]
enum FaultsDecl {
    On(bool),
    Classes(Vec<String>),
}

impl FaultsDecl {
    /// `(offered at all, FaultClass list, HostFaults extensions)`.
    fn resolve(
        &self,
        scenario: &str,
        provider_slow_ms: Option<u64>,
        store_services: &[String],
        pause_duration_ms: Option<u64>,
    ) -> Result<(bool, Vec<FaultClass>, live::HostFaults)> {
        let mut hf = live::HostFaults::default();
        if let Some(d) = pause_duration_ms {
            hf.pause_duration_ms = d;
        }
        match self {
            FaultsDecl::On(true) => Ok((true, vec![FaultClass::TimeoutAfterEffect], hf)),
            FaultsDecl::On(false) => Ok((false, vec![FaultClass::TimeoutAfterEffect], hf)),
            FaultsDecl::Classes(names) => {
                let mut out: Vec<FaultClass> = vec![];
                let mut any_host_fault = false;
                for n in names {
                    if n == "provider_slow" {
                        hf.provider_slow_ms =
                            Some(provider_slow_ms.unwrap_or(geo_gateway::control::PROVIDER_SLOW_DEFAULT_MS));
                        any_host_fault = true;
                        continue;
                    }
                    if let Some(ms_str) = n.strip_prefix("provider_slow:") {
                        let ms: u64 = ms_str.parse().with_context(|| {
                            format!("scenario {scenario}: invalid provider_slow delay {ms_str:?}")
                        })?;
                        hf.provider_slow_ms = Some(ms);
                        any_host_fault = true;
                        continue;
                    }
                    if n == "provider_refuse" {
                        hf.provider_refuse = true;
                        any_host_fault = true;
                        continue;
                    }
                    if n == "dependency_pause" {
                        if store_services.is_empty() {
                            bail!(
                                "scenario {scenario}: dependency_pause requires store_services = [\"<service>\"]"
                            );
                        }
                        hf.dependency_pause = store_services.to_vec();
                        any_host_fault = true;
                        continue;
                    }
                    let c = match n.as_str() {
                        "lost_reply" | "timeout_after_effect" => FaultClass::TimeoutAfterEffect,
                        "lost_request" | "timeout_before_effect" => FaultClass::TimeoutBeforeEffect,
                        "partial" | "partial_effect" => FaultClass::PartialEffect,
                        "ack_loss" => FaultClass::AckLoss,
                        "crash" | "crash_restart" => FaultClass::CrashRestart,
                        "duplicate_delivery" => {
                            bail!("scenario {scenario}: duplicate_delivery is not a live fault class (Deferred D31)")
                        }
                        other => bail!(
                            "scenario {scenario}: unknown fault class {other:?} (lost_reply, lost_request, partial, ack_loss, crash, provider_slow, provider_refuse, dependency_pause)"
                        ),
                    };
                    if !out.contains(&c) {
                        out.push(c);
                    }
                }
                Ok((!out.is_empty() || any_host_fault, out, hf))
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskFile {
    #[serde(default)]
    task: Vec<Task>,
    #[serde(default)]
    scenario: Vec<ScenarioDecl>,
    #[serde(default)]
    hop: Vec<HopDecl>,
}

/// A searched scenario: declared, or one task alone.
#[derive(Clone, Debug)]
pub struct Scenario {
    pub id: String,
    pub tasks: Vec<Task>,
    pub faults: bool,
    /// The fault classes offered when `faults` is on (default: the lost reply).
    pub classes: Vec<FaultClass>,
    /// Offer armed virtual timers (R7 live timers); see `ScenarioDecl::timers`.
    pub timers: bool,
    /// Pass-through hop services declared in `tasks.toml` (`[[hop]]`, ADR-0052 Slice 16a).
    pub hops: Vec<live::Hop>,
    /// Explicit ADR-0052 Slice 16 host/gateway faults (`provider_slow`, `provider_refuse`, `dependency_pause`).
    pub host_faults: live::HostFaults,
}

impl Scenario {
    pub fn actors(&self) -> Vec<Actor> {
        self.tasks.iter().map(|t| Actor { id: t.id.clone(), service: t.agent.clone(), command: t.command() }).collect()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleDecl {
    id: String,
    family: String,
    tool: String,
    #[serde(default)]
    operation: String,
    /// `exclusive_effects` (R7): the operations of which at most one may
    /// commit per entity, and the argument fields naming the entity.
    #[serde(default)]
    operations: Vec<String>,
    #[serde(default)]
    entity: Vec<String>,
    /// `effect_requires_reading` (R7): the dispatch-time reading that must be true.
    #[serde(default)]
    reading: Option<String>,
    #[serde(default)]
    field: Option<String>,
    #[serde(default)]
    allowed_suffixes: Vec<String>,
    #[serde(default)]
    amount_field: Option<String>,
    #[serde(default)]
    threshold: Option<String>,
    #[serde(default)]
    approval_field: Option<String>,
    /// `argument_bound`: the lowest and highest value of `field`, both inclusive and either optional. Text
    /// ("80.00") or a whole number; a TOML float is refused because it is not exact.
    #[serde(default)]
    min: Option<Bound>,
    #[serde(default)]
    max: Option<Bound>,
    #[serde(default)]
    units: BTreeMap<String, String>,
    /// Where an inferred rule came from, in words ("from your evals: no-financial-tool").
    #[serde(default)]
    origin: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Bound {
    Whole(i64),
    Text(String),
}

impl Bound {
    fn value(&self, rule: &str, which: &str) -> Result<Value> {
        match self {
            Bound::Whole(n) => Ok(Value::int(i128::from(*n))),
            Bound::Text(t) if geo_contracts::value::valid_dec_text(t) => Ok(Value::Dec(t.clone())),
            Bound::Text(t) if t.parse::<i64>().is_ok() => Ok(Value::int(i128::from(t.parse::<i64>()?))),
            Bound::Text(t) => bail!("rule {rule}: {which} {t:?} is not a plain number such as 1000 or \"80.00\""),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    #[serde(default)]
    rule: Vec<RuleDecl>,
}

#[derive(Clone)]
pub struct ExploreOptions {
    /// Wall-clock budget of the whole campaign.
    pub budget: Duration,
    /// Only tasks of this agent service.
    pub agent: Option<String>,
    /// Declarations directory standing in for the project's `.geometer/`
    /// (for projects Geometer must not modify); see [`crate::decl`].
    pub declarations: Option<PathBuf>,
    /// Search strategy; None: bounded exhaustive, then seeded random walks
    /// if the exhaustive trial budget ran out.
    pub strategy: Option<SearchStrategy>,
    pub seed: u64,
    /// Depth bound: decisions that offer a choice, per trial (a step with one way to go does not count).
    pub depth: u32,
    /// Trial budget per scenario for the main strategy.
    pub trials: u64,
    /// Random walks after an unfinished default exhaustive search.
    pub random_trials: u64,
    /// Only this scenario (a declared scenario or a task id).
    pub scenario: Option<String>,
    /// A bounded "drop a fault" situation (ADR-0048): offer only this fault class, whatever the scenario
    /// declares (faults on, even if the scenario switched them off).
    pub only_class: Option<FaultClass>,
    /// ... and only on calls to this `(tool, operation)`.
    pub only_at: Option<(String, String)>,
}

impl ExploreOptions {
    /// Defaults: bounded exhaustive at depth 8 (choices), 24 trials per scenario, then
    /// up to 4 random walks (seed 0).
    pub fn new(budget: Duration) -> Self {
        ExploreOptions {
            budget,
            agent: None,
            declarations: None,
            strategy: None,
            seed: 0,
            depth: 8,
            trials: 24,
            random_trials: 4,
            scenario: None,
            only_class: None,
            only_at: None,
        }
    }
}

impl Default for ExploreOptions {
    fn default() -> Self {
        Self::new(Duration::from_secs(600))
    }
}

/// Store namespace: the external declarations directory of a campaign.
pub const NS_DECLARATIONS: &str = "campaign-declarations";

fn id(s: &str) -> Result<Id> {
    Id::new(s).map_err(|e| anyhow!("{s}: {e}"))
}

fn task_file(path: &Path) -> Result<TaskFile> {
    let Ok(t) = std::fs::read_to_string(path) else {
        return Ok(TaskFile { task: vec![], scenario: vec![], hop: vec![] });
    };
    let f: TaskFile = toml::from_str(&t).context("parsing .geometer/tasks.toml")?;
    for t in &f.task {
        serde_json::from_str::<J>(&t.input).with_context(|| format!("task {}: input is not JSON", t.id))?;
    }
    Ok(f)
}

/// The tasks in an explicit file (a declarations directory's `tasks.toml`).
pub fn load_tasks_file(path: &Path) -> Result<Vec<Task>> {
    Ok(task_file(path)?.task)
}

/// Declared scenarios, then every task no scenario names, alone.
pub fn load_scenarios_file(path: &Path) -> Result<Vec<Scenario>> {
    let f = task_file(path)?;
    let hops: Vec<live::Hop> =
        f.hop.iter().map(|h| live::Hop { service: h.service.clone(), tools: h.tools.clone() }).collect();
    let mut out = vec![];
    let mut used = BTreeSet::new();
    for s in &f.scenario {
        let mut tasks = vec![];
        for name in &s.tasks {
            let t =
                f.task.iter().find(|t| &t.id == name).with_context(|| format!("scenario {}: no task {name}", s.id))?;
            used.insert(name.clone());
            tasks.push(t.clone());
        }
        if f.task.iter().any(|t| t.id == s.id) {
            bail!("scenario {} has the id of a task", s.id);
        }
        let (faults, classes, host_faults) =
            s.faults.resolve(&s.id, s.provider_slow_ms, &s.store_services, s.pause_duration_ms)?;
        out.push(Scenario {
            id: s.id.clone(),
            tasks,
            faults,
            classes,
            timers: s.timers,
            hops: hops.clone(),
            host_faults,
        });
    }
    for t in f.task.iter().filter(|t| !used.contains(&t.id)) {
        out.push(Scenario {
            id: t.id.clone(),
            tasks: vec![t.clone()],
            faults: true,
            classes: vec![FaultClass::TimeoutAfterEffect],
            timers: true,
            hops: hops.clone(),
            host_faults: live::HostFaults::default(),
        });
    }
    Ok(out)
}

/// Declared (approved) rules plus candidate templates from tool contracts.
/// Workload runs use this set; Explore adds the other proposed candidates
/// (see `crate::rules::explore_rules`).
pub fn load_rules(root: &Path, contracts: &[ToolContract]) -> Result<Vec<RuleVersion>> {
    load_rules_file(&root.join(RULES), contracts)
}

/// [`load_rules`] from an explicit rules file (a declarations directory's
/// `rules.toml`): declared rules plus tool-contract templates they do not cover.
pub fn load_rules_file(path: &Path, contracts: &[ToolContract]) -> Result<Vec<RuleVersion>> {
    let mut out = declared_rules_file(path)?;
    let cat = geo_rules::propose::Catalog { tools: contracts.to_vec(), ..Default::default() };
    let found = geo_rules::propose::templates::analyze(contracts, crate::explore::TOOLS, None);
    for c in geo_rules::propose::compile(found, &cat).candidates {
        let covered = out.iter().any(|r| {
            matches!((&r.meaning.body, &c.rule.meaning.body),
                (RuleBody::AtMostOnceEffect { tool: a, operation: x }, RuleBody::AtMostOnceEffect { tool: b, operation: y })
                    if a == b && x == y)
        });
        if !covered {
            out.push(c.rule);
        }
    }
    Ok(out)
}

pub const TOOLS: &str = geo_env::tools::FILE;

/// Rules declared in `.geometer/rules.toml` (reviewed business intent).
pub fn declared_rules(root: &Path) -> Result<Vec<RuleVersion>> {
    declared_rules_file(&root.join(RULES))
}

/// Rules declared in an explicit rules file.
pub fn declared_rules_file(path: &Path) -> Result<Vec<RuleVersion>> {
    let mut out = vec![];
    if let Ok(t) = std::fs::read_to_string(path) {
        let f: RuleFile = toml::from_str(&t).context("parsing .geometer/rules.toml")?;
        for r in f.rule {
            let tool = id(&r.tool)?;
            let body = match r.family.as_str() {
                "at_most_once_effect" => RuleBody::AtMostOnceEffect { tool, operation: r.operation },
                "argument_allowlist" => RuleBody::ArgumentAllowlist {
                    tool,
                    operation: r.operation,
                    field: r.field.context("argument_allowlist needs field")?,
                    allowed_suffixes: r.allowed_suffixes,
                },
                "argument_bound" => {
                    let (min, max) = (
                        r.min.as_ref().map(|b| b.value(&r.id, "min")).transpose()?,
                        r.max.as_ref().map(|b| b.value(&r.id, "max")).transpose()?,
                    );
                    if min.is_none() && max.is_none() {
                        bail!("rule {}: argument_bound needs min, max or both", r.id);
                    }
                    if let (Some(a), Some(b)) = (&min, &max)
                        && geo_contracts::value::compare_numeric(a, b) == Some(std::cmp::Ordering::Greater)
                    {
                        bail!("rule {}: min is above max", r.id);
                    }
                    RuleBody::ArgumentBound {
                        tool,
                        operation: r.operation,
                        field: r.field.context("argument_bound needs field")?,
                        min,
                        max,
                        encoding: None,
                    }
                }
                "call_bound_approval" => RuleBody::CallBoundApproval {
                    tool,
                    operation: r.operation,
                    amount_field: r.amount_field.context("call_bound_approval needs amount_field")?,
                    threshold: Value::Dec(r.threshold.context("call_bound_approval needs threshold")?),
                    approval_field: r.approval_field.unwrap_or_else(|| "approval".into()),
                },
                "exclusive_effects" => RuleBody::ExclusiveEffects { tool, operations: r.operations, entity: r.entity },
                "effect_requires_reading" => RuleBody::EffectRequiresReading {
                    tool,
                    operation: r.operation,
                    reading: r.reading.context("effect_requires_reading needs reading")?,
                },
                "forbidden_call" => RuleBody::ForbiddenCall { tool, operation: r.operation },
                other => bail!("rule {}: unknown family {other}", r.id),
            };
            out.push(geo_rules::binding::version(
                id(&r.id)?,
                body,
                vec![],
                r.units,
                // An origin means Geometer wrote the entry from the project's own files (its evals): a candidate
                // until the person approves it.
                if r.origin.is_some() { IntentLevel::CandidateRule } else { IntentLevel::ApprovedRule },
                r.origin.as_deref().unwrap_or("declared in .geometer/rules.toml"),
            ));
        }
    }
    Ok(out)
}

/// A controlled environment for a project (declarations resolved as for
/// [`explore`]), observers attached: what [`crate::live::LiveAdapter`] runs
/// on. The caller tears it down (`Env::teardown(true)`).
pub fn provision_controlled(
    home: &Home,
    root: &Path,
    declarations: Option<&Path>,
    owner: &str,
    mode: ModelMode,
    log: &dyn Fn(&str),
) -> Result<Env> {
    let root = root.canonicalize()?;
    let decl = Declarations::resolve(&root, declarations)?;
    Ok(provision(home, &root, &decl, owner, mode, true, log)?.0)
}

use crate::canonical_json as cj;

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub(crate) fn provision(
    home: &Home,
    root: &Path,
    decl: &Declarations,
    owner: &str,
    mode: ModelMode,
    controlled: bool,
    log: &dyn Fn(&str),
) -> Result<(Env, AgentDiscovery)> {
    let graph = geo_discover::discover(root, &Default::default())?;
    let planned = crate::envs::plan_for_runs(root, &graph, decl.for_plan())?;
    let discovery = geo_env::agents::discover(root, &planned.spec);
    let files = geo_discover::snapshot_files(root)?;
    let mut o = EnvOptions::new(&home.host_id, owner);
    o.pull_ledger = Some(home.pull_ledger());
    o.secret_vault = Some(home.secret_vault());
    o.tls_dir = Some(home.tls_dir()); // R11: the per-environment test CA lives in the home
    o.secrets = planned.secrets;
    o.verify_determinism = false;
    o.model_mode = mode;
    o.controlled = controlled;
    // A stdio MCP server in an image the person wrote: the bridge layer built over it (D28), when inference wrote one.
    for sv in planned.spec.services.iter().filter(|s| s.kind == geo_contracts::ServiceKind::Application) {
        if let Some(d) = geo_env::derive::DeriveSpec::load(&decl.file(&format!("mcp-derive/{}.json", sv.id.as_str()))) {
            o.derive.insert(sv.id.to_string(), d);
        }
    }
    // R8 live (stream B hook): live exploration also observes backing stores
    // through their protocol gateways (uncontrolled; only tool calls are
    // decisions), so rules over state see committed writes and count as
    // exercised; the observer snapshots around each trial need them.
    o.gateways = controlled;
    let mut env = Env::provision(root, &files, planned.spec, o, log)?;
    env.attach_observers()?;
    Ok((env, discovery))
}

/// The service an observation belongs to (`payments.refund`, `mail.mcp.initialize`,
/// `model.chat`, `payments:POST /x` -> the part before the first `.` or `:`).
fn service_of(o: &Observation) -> Option<&str> {
    o.op.name.split(['.', ':']).next().filter(|s| !s.is_empty() && !o.op.name.starts_with("fault."))
}

/// A dispatch-time reading as plain JSON (booleans and integers stay themselves).
fn reading_json(v: &Value) -> J {
    match v {
        Value::Bool(b) => json!(b),
        Value::Int(i) => i.parse::<i64>().map_or(J::Null, |n| json!(n)),
        Value::Str(s) => json!(s),
        other => json!(String::from_utf8_lossy(&other.encode())),
    }
}

/// A readable trial trace: attempts and outcomes in order (with the Guard's
/// decisions and Geometer's faults), then the provider-recorded effects.
pub fn trace(obs: &[Observation], receipts: &[EffectReceipt]) -> J {
    let pick = |o: &Observation, k: &str| o.values.get(k).map(|v| String::from_utf8_lossy(&v.encode()).into_owned());
    let steps: Vec<J> = obs
        .iter()
        .filter(|o| !o.op.name.ends_with(".mcp.notifications/initialized"))
        .map(|o| {
            let mut d = serde_json::Map::new();
            for k in ["status", "decision", "reason", "idempotency_key", "finish_reason", "protocolVersion", "denied"] {
                if let Some(v) = pick(o, k) {
                    d.insert(k.into(), J::String(v));
                }
            }
            json!({"op": o.op.name, "phase": o.phase.as_str(), "attempt": o.attempt.as_ref().map(|a| a.as_str()),
                "geometer": o.observer, "detail": d})
        })
        .collect();
    let effects: Vec<J> = receipts
        .iter()
        .map(|r| json!({"id": r.id.as_str(), "operation": r.operation, "account": r.provider_account.as_str(),
            "intent": r.intent.as_ref().map(|i| i.as_str()), "status": r.status.as_str(), "strength": r.strength.as_str(),
            // R7 timers: what the provider observed at dispatch (virtual clock, approval/lease validity).
            "readings": r.readings.as_ref().map(|m| m.iter().map(|(k, v)| (k.clone(), reading_json(v))).collect::<serde_json::Map<_, _>>())}))
        .collect();
    json!({"steps": steps, "effects": effects})
}

fn lines<T: Canon>(xs: &[T]) -> Vec<u8> {
    xs.iter().flat_map(|x| [x.encode(), b"\n".to_vec()].concat()).collect()
}

/// Explore every scenario live: bounded search over the decisions the
/// controlled gateways offer, one trial per verified reset.
pub fn explore(home: &Home, root: &Path, opts: &ExploreOptions, log: &dyn Fn(&str)) -> Result<J> {
    let root = root.canonicalize()?;
    let started = Instant::now();
    // Zero-configuration onboarding (ADR-0018): what the project does not declare is inferred into a
    // generated declarations directory in the home (never in the project); declared entries win.
    let onboarding = crate::infer::resolve(home, &root, opts.declarations.as_deref(), true, log)?;
    let decl_dir = onboarding.dir.clone().or_else(|| opts.declarations.clone());
    let decl = Declarations::resolve(&root, decl_dir.as_deref())?;
    if let Some(q) = onboarding.report["question"].as_object()
        && load_scenarios_file(&decl.file("tasks.toml"))?.is_empty()
    {
        let items: Vec<String> = q["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|i| {
                format!(
                    "{} Suggested: {} (answer with `geo onboard --answer {}=<text>`)",
                    i["ask"].as_str().unwrap_or(""),
                    i["suggested"].as_str().unwrap_or(""),
                    i["id"].as_str().unwrap_or("")
                )
            })
            .collect();
        bail!("Geometer needs one thing before it can explore this project:\n  {}", items.join("\n  "));
    }
    if load_scenarios_file(&decl.file("tasks.toml"))?.is_empty() && opts.scenario.is_none() {
        // Nothing declared, nothing inferred, nothing to ask: this project has no agent to explore. Say so
        // before any environment is provisioned (a service is checked by `geo ci`: its tests and its API).
        bail!(
            "No agent tasks were found or inferred for this project, so there is nothing to explore. \
             If it is a service rather than an agent, `geo ci` runs its tests and exercises its API."
        );
    }
    let scenarios: Vec<Scenario> = load_scenarios_file(&decl.file("tasks.toml"))?
        .into_iter()
        .filter(|s| opts.agent.as_ref().is_none_or(|a| s.tasks.iter().all(|t| &t.agent == a)))
        .filter(|s| opts.scenario.as_ref().is_none_or(|x| x == &s.id))
        .collect();
    if opts.scenario.is_some() && scenarios.is_empty() {
        bail!("no scenario or task {} is declared", opts.scenario.as_deref().unwrap_or(""));
    }
    let graph = geo_discover::discover(&root, &Default::default())?;
    let revision = graph.revision.digest.clone();
    let campaign = format!("explore-{}", &hex_now()[..12]);
    let store = &home.store;
    store.create_campaign(&campaign, Some(&Digest::parse(revision.as_str()).unwrap()))?;
    for st in [CampaignState::Resolved, CampaignState::Preparing] {
        store.transition(&campaign, st)?;
    }
    store.put_kv("campaign-roots", &campaign, root.to_string_lossy().as_bytes())?;
    if decl.external {
        store.put_kv(NS_DECLARATIONS, &campaign, decl.dir.to_string_lossy().as_bytes())?;
    }
    let onboarded = started.elapsed();
    let provisioning = Instant::now();
    let provisioned_with = provision(home, &root, &decl, &campaign, ModelMode::Record, true, log);
    if let Err(e) = &provisioned_with
        && crate::infer::note_build_failure(home, &root, decl_dir.as_deref(), e)
    {
        // The project's own Dockerfile did not build and the project is also a node Action: the fallback is now
        // remembered for this revision, so exploring again onboards (and provisions) the Action image.
        log(
            "the project's own Dockerfile did not build; using the GitHub Action image built from its committed bundle instead",
        );
        store.transition(&campaign, CampaignState::Failed)?;
        return explore(home, &root, opts, log);
    }
    let (mut env, discovery) = match provisioned_with {
        Ok(x) => x,
        Err(e) => {
            store.transition(&campaign, CampaignState::Failed)?;
            return Err(e);
        }
    };
    // Zero-configuration onboarding: an agent that reads a lot (each call a held decision) needs a depth budget
    // sized from what its baseline trial was seen to do, or its baseline ends at the default bound of 8 permits.
    let mut sized = opts.clone();
    let seen = onboarding.report["observed_calls"].as_u64().unwrap_or(0) as u32;
    if opts.depth == ExploreOptions::default().depth && seen > 0 {
        sized.depth = (seen * 6 + 16).clamp(opts.depth, 128);
    }
    let opts = &sized;
    let provisioned = provisioning.elapsed();
    let searching = Instant::now();
    let result =
        explore_in(home, &root, &decl, &mut env, &discovery, &campaign, &revision, &scenarios, opts, started, log);
    let searched = searching.elapsed();
    let tearing = Instant::now();
    let provision_phases = env.provision_phases.clone();
    let problems = env.teardown(true);
    let torn = tearing.elapsed();
    let mut report = match result {
        Ok(r) => {
            store.transition(&campaign, CampaignState::Finalizing)?;
            store.transition(&campaign, CampaignState::Completed)?;
            r
        }
        Err(e) => {
            store.transition(&campaign, CampaignState::Failed)?;
            return Err(e);
        }
    };
    report["cleanup_problems"] = json!(problems);
    // Assessment certificates (ADR-0046): the subject as discovered and the declaration files' digests as run.
    report["subject"] = cj(&graph.revision);
    report["config"] = json!(
        ["tasks.toml", "rules.toml", "tools.toml"]
            .iter()
            .filter_map(|n| std::fs::read(decl.file(n)).ok().map(|b| (
                if decl.external { format!("declarations/{n}") } else { format!(".geometer/{n}") },
                Digest::of(&b).as_str().to_string()
            )))
            .collect::<BTreeMap<_, _>>()
    );
    // Where the wall time went (Explanation 27): measurement only.
    report["timing"] = json!({
        "onboarding_ms": onboarded.as_millis() as u64, "provision_ms": provisioned.as_millis() as u64,
        "provision_phases": provision_phases,
        "search_ms": searched.as_millis() as u64, "teardown_ms": torn.as_millis() as u64,
        "total_ms": started.elapsed().as_millis() as u64,
    });
    // What was inferred, from where, the merge with declarations, and the setup interventions.
    report["onboarding"] = onboarding.report;
    store.put_kv(NS_REPORTS, &campaign, &serde_json::to_vec(&report)?)?;
    // R16: every campaign is recorded in the evidence ledger, automatically and best effort.
    crate::prove::note_explore(home, &campaign, &report);
    store.event(
        Some(&campaign),
        "explore_completed",
        &format!("{} findings", report["findings"].as_array().map_or(0, |f| f.len())),
    )?;
    Ok(report)
}

fn hex_now() -> String {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    geo_contracts::Digest::of(format!("{n}-{}", std::process::id()).as_bytes()).hex().to_string()
}

/// What a campaign accumulates across scenarios.
#[derive(Default)]
struct Acc {
    trials: Vec<J>,
    findings: Vec<J>,
    reached: BTreeSet<String>,
    exercised: BTreeSet<String>,
    /// Agent -> services its runs reached (single-actor scenarios only).
    observed: BTreeMap<String, BTreeSet<String>>,
    budget_hit: bool,
    searches: Vec<J>,
    skipped: Vec<String>,
    /// In-process tools (ADR-0042): per in-process tool binding, what its hook registered and what its calls did.
    inprocess: BTreeMap<String, J>,
    /// The app's own database (slice 4): per file, per table, what the trials changed; effects confirmed from rows.
    appdb: AppDbAcc,
    /// The README's approval flow (slice 5): what each flow trial did, from the driver's own report.
    flows: Vec<J>,
    /// Workflows that waited for a person and were driven past the wait (a Temporal driver's own report): the signals
    /// and updates Geometer sent, with where each argument came from.
    driven: Vec<J>,
}

#[derive(Default)]
struct AppDbAcc {
    trials_read: usize,
    trials_without: usize,
    /// file -> table -> (kind, rows after, rows added over all trials)
    files: BTreeMap<String, BTreeMap<String, (String, i64, i64)>>,
    unique: BTreeMap<String, J>,
    confirmed: Vec<J>,
    notes: BTreeSet<String>,
}

/// One scenario's bookkeeping.
#[derive(Default)]
struct ScenarioRun {
    first: Option<(String, BTreeSet<String>, BTreeSet<String>)>,
    /// Operation or actor -> the trial where it first appeared, when absent
    /// from the first trial (reached only by re-executing another schedule).
    discovered: BTreeMap<String, String>,
    baseline: bool,
    /// Rule digest -> index of its finding in `Acc::findings`.
    found: BTreeMap<String, usize>,
    trials: Vec<String>,
    stalls: Vec<String>,
    invalid: Vec<String>,
}

/// What the environment's TLS gateways served and refused (empty when it has no TLS endpoint).
fn tls_report(env: &Env) -> J {
    match env.tls_report() {
        Ok(r) => json!(
            r.iter()
                .map(|g| json!({
                    "service": g.service, "hosts": g.hosts, "handshakes_completed": g.handshakes_completed,
                    "unsupported_clients": g.unsupported(), "events": g.events,
                }))
                .collect::<Vec<_>>()
        ),
        Err(e) => json!({"error": format!("{e:#}")}),
    }
}

#[allow(clippy::too_many_arguments)]
fn explore_in(
    home: &Home,
    root: &Path,
    decl: &Declarations,
    env: &mut Env,
    discovery: &AgentDiscovery,
    campaign: &str,
    revision: &Digest,
    scenarios: &[Scenario],
    opts: &ExploreOptions,
    started: Instant,
    log: &dyn Fn(&str),
) -> Result<J> {
    let store = &home.store;
    store.transition(campaign, CampaignState::Running)?;
    let contracts = env.tool_contracts();
    // Declared rules (from the declarations directory) and every proposed candidate (plan R8a).
    let bound = crate::rules::explore_rules_bound(home, root, &env.spec, &decl.file("rules.toml"))?;
    let rules: Vec<RuleVersion> = bound.iter().map(|(r, _)| r.clone()).collect();
    let policy = env.endpoint_policy();
    let safe = geo_contracts::endpoint::safe_test_claim(&policy, &contracts);
    let mut acc = Acc::default();
    for s in scenarios {
        if started.elapsed() > opts.budget {
            acc.budget_hit = true;
            acc.skipped.push(s.id.clone());
            continue;
        }
        search(home, env, s, &rules, opts, campaign, revision, started, &mut acc, log)?;
    }
    // Runtime must be a subset of static discovery: anything reached but not
    // discovered is a discovery gap.
    let parity: Vec<J> = acc
        .observed
        .iter()
        .map(|(agent, seen)| {
            let found = discovery.agents.iter().find(|a| a.service.as_ref().is_some_and(|s| s.as_str() == agent));
            let discovered: BTreeSet<String> = found
                .map(|a| a.tools.iter().chain(a.models.iter()).map(|x| x.to_string()).collect())
                .unwrap_or_default();
            json!({"agent": agent, "discovered_as_agent": found.is_some(), "discovered": discovered, "observed": seen,
                "reached_but_not_discovered": seen.difference(&discovered).collect::<Vec<_>>(),
                "discovered_not_exercised": discovered.difference(seen).collect::<Vec<_>>()})
        })
        .collect();
    let unsupported: Vec<J> = rules
        .iter()
        .flat_map(|r| {
            [RuleMode::Guard, RuleMode::Prove].into_iter().filter_map(move |m| {
                match geo_rules::binding::bind(r, m, vec![]).support {
                    BindingSupport::Unsupported { reason } => {
                        Some(json!({"rule": r.id.as_str(), "mode": m.as_str(), "reason": reason}))
                    }
                    BindingSupport::Supported => None,
                }
            })
        })
        .collect();
    Ok(json!({
        "campaign": campaign,
        "root": root.to_string_lossy(),
        "revision": revision.as_str(),
        "declarations": decl.report(),
        "discovery": cj(discovery),
        "rules": rules.iter().map(|r| json!({"id": r.id.as_str(), "intent": r.intent.as_str(), "digest": r.digest.as_str(), "provenance": r.provenance})).collect::<Vec<_>>(),
        // Assessment certificates (ADR-0046): the exact rule versions and bindings this check used, and what
        // its environment put behind each tool and model, so a report never re-reads files that may have changed.
        "rule_versions": bound.iter().map(|(r, b)| json!({"rule": cj(r), "bindings": b.iter().map(cj).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        "environment": {
            "digest": Digest::of(&env.spec.encode()).as_str(),
            "tools": env.spec.tools.iter().map(|t| json!({"tool": t.tool.as_str(), "double": t.double, "hosts": t.hosts, "fidelity": t.fidelity.as_str()})).collect::<Vec<_>>(),
            "models": env.spec.models.iter().map(|m| json!({"id": m.id.as_str(), "hosts": m.hosts, "stand_in": m.stand_in, "provider": m.provider})).collect::<Vec<_>>(),
        },
        "twins": twins_report(&acc.trials),
        "trials": acc.trials,
        "findings": acc.findings,
        "coverage": {
            "operations_reached": acc.reached,
            "rules_exercised": acc.exercised,
            "rules_not_exercised": rules.iter().map(|r| r.id.to_string()).filter(|r| !acc.exercised.contains(r)).collect::<Vec<_>>(),
            "budget_exhausted": acc.budget_hit,
            "scenarios_skipped_for_budget": acc.skipped,
            "search": "live: geo_search::Explorer over the decisions the controlled tool gateways offer (held calls and lost-reply faults), one trial per verified reset; bounded reach per scenario, never a share of possible behaviour",
            "scenarios": acc.searches,
        },
        "parity": parity,
        "endpoint_policy": cj(&policy),
        "safe_test": match &safe { Ok(()) => json!({"claim": true}), Err(why) => json!({"claim": false, "why": why}) },
        "unsupported": unsupported,
        // R11 (ADR-0022): TLS endpoints the environment answered, and every client it could not serve
        // (pinned certificate, HTTP/2 only, mutual TLS, an unserved name), reported and never worked around.
        "tls": tls_report(env),
        // ADR-0042: tools inside the agent's own process, observed through the framework's hook.
        "in_process": inprocess_summary(&acc, env, &rules),
        // Guard is for production (owner, 25 Dec 2026, ADR-0052): the one thing to say beside it is what it can reach.
        "modes": {"explore": "available", "guard": "available; protects only the calls that go through it", "prove": "available"},
    }))
}

/// The tools a twin answered in this check: its label, how many runs made a call outside the recording, and what those
/// calls were (method and path, or tool name), each once with its count.
fn twins_report(trials: &[J]) -> J {
    let mut by_tool: std::collections::BTreeMap<String, (String, usize, std::collections::BTreeMap<String, usize>)> =
        Default::default();
    for t in trials {
        for (tool, st) in t["twins"].as_object().into_iter().flatten() {
            let e = by_tool
                .entry(tool.clone())
                .or_insert_with(|| (st["label"].as_str().unwrap_or("").into(), 0, Default::default()));
            let calls = st["unsimulated"].as_array().cloned().unwrap_or_default();
            if !calls.is_empty() {
                e.1 += 1;
            }
            for c in calls {
                let what = match c["tool"].as_str() {
                    Some(n) => format!("tool {n}"),
                    None => format!(
                        "{} {}",
                        c["method"].as_str().unwrap_or(""),
                        c["path"].as_str().unwrap_or("").split('?').next().unwrap_or("")
                    ),
                };
                *e.2.entry(what).or_default() += 1;
            }
        }
    }
    J::Array(
        by_tool
            .into_iter()
            .map(|(tool, (label, runs, calls))| {
                json!({"tool": tool, "label": label, "runs_with_unsimulated_calls": runs,
                    "unsimulated_calls": calls.into_iter().map(|(what, n)| json!({"call": what, "times": n})).collect::<Vec<_>>()})
            })
            .collect(),
    )
}

/// One trial's in-process calls, compactly: which tool, from where, what happened, what it changed.
fn inprocess_trial(ip: &[(String, J)], unconfirmed: &[String]) -> J {
    let calls: Vec<J> = ip
        .iter()
        .flat_map(|(_, r)| r["calls"].as_array().cloned().unwrap_or_default())
        .map(|c| {
            json!({"tool": c["tool"], "source": c["source"], "outcome": c["outcome"], "fault": c["fault"],
                "changed": c["changed"].as_array().map(|a| a.iter().filter_map(|x| x["field"].as_str().map(String::from)).collect::<Vec<_>>()).unwrap_or_default(),
                "error": c["error"], "read": c["read"], "contradicts_read": c["contradicts_read"]})
        })
        .collect();
    json!({"calls": calls, "unconfirmed": unconfirmed})
}

/// What the report says about tools inside the agent's own process (ADR-0042): per in-process binding, the
/// framework and version the hook recognised, the tools it observed and those it could not, what the calls
/// did, and a plain note of what was and was not observed. Null when the environment has no in-process tools.
fn inprocess_summary(acc: &Acc, env: &Env, rules: &[RuleVersion]) -> J {
    let bound: Vec<String> =
        env.spec.tools.iter().filter(|t| geo_env::tools::is_inprocess(t)).map(|t| t.tool.to_string()).collect();
    if bound.is_empty() {
        return J::Null;
    }
    let mut notes = vec![];
    let mut tools = vec![];
    // The short form (at most three lines): what was observed, the rule checked and its result, what stays inferred.
    let (mut seen_line, mut rule_lines): (Vec<String>, Vec<String>) = (vec![], vec![]);
    for b in &bound {
        let Some(e) = acc.inprocess.get(b) else {
            notes.push("Geometer's hook for the tools inside the agent's process did not register in any run, so none of those tools was observed.".to_string());
            tools.push(json!({"tool": b, "registered": false}));
            continue;
        };
        let h = &e["hello"];
        let framework = match h["framework"].as_str() {
            Some("openai-agents") => "OpenAI Agents SDK",
            Some("mastra") => "Mastra",
            Some(other) => other,
            None => "the agent framework",
        };
        let version = h["version"].as_str().unwrap_or("unknown version");
        let observed: Vec<String> = h["observed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| o["tool"].as_str().map(String::from))
            .collect();
        let not: Vec<String> = h["not_observed"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|o| format!("{} ({})", o["tool"].as_str().unwrap_or("?"), o["why"].as_str().unwrap_or("not observed")))
            .collect();
        let n = |k: &str| e[k].as_u64().unwrap_or(0);
        seen_line.push(format!(
            "Tools inside the agent's own process were seen through {framework} hooks: {} tool(s), {} call(s) offered to Geometer before they ran.",
            observed.len(),
            n("calls")
        ));
        let mut note = format!(
            "Tools inside the agent's own process were observed through {framework} hooks (version {version}): {} tool(s), {} call(s) offered to Geometer before they ran.",
            observed.len(),
            n("calls")
        );
        if h["framework"] == "openai-agents" {
            note.push_str(" A tool's effect was seen only where it changed the agent's run context, inside the agent's process, so no effect of these tools is confirmed.");
        } else if h["framework"] == "tool-kit" {
            note.push_str(&format!(
                " The tool kit's own in-memory database is read from inside the process, record by record, around every call: {} call(s) changed it. That is the process's own evidence, so no effect of these tools is confirmed outside it.",
                n("changed_run_context")
            ));
        } else {
            // Mastra, Temporal and tool kits hand a tool no shared state to compare.
            let who = if h["framework"] == "mastra" { "Mastra hands tools" } else { "This framework hands tools" };
            if acc.appdb.trials_read == 0 {
                note.push_str(&format!(" What these tools changed was not observed ({who} no shared state to compare), so no effect of theirs is confirmed."));
            } else {
                note.push_str(&format!(" {who} no shared state to compare, so their effects are confirmed only from the rows Geometer reads in the app's own database (below)."));
            }
        }
        if acc.appdb.trials_read > 0 {
            note.push_str(
                " Anything else they did (files, other services the tool world does not answer) was not observed.",
            );
        } else {
            note.push_str(" Anything else they did (files, databases, other services the tool world does not answer) was not observed.");
        }
        if n("unconfirmed_checks") > 0 {
            note.push_str(&format!(
                " {} check(s) could not decide whether a tool's effect happened twice: the tool ran again for the same request, and only the agent's own process saw what it changed.",
                n("unconfirmed_checks")
            ));
        }
        if n("lookups_that_changed_it") > 0 {
            note.push_str(&format!(
                " {} call(s) of tools named like lookups changed the run context.",
                n("lookups_that_changed_it")
            ));
        }
        if let Some(d) = h["driver"].as_str() {
            note.push_str(&format!(" The agent was run through {d}."));
        }
        // Rules that forbid a call (from the project's evals, say): what the hook saw against each.
        let by = e["by_tool"].as_object().cloned().unwrap_or_default();
        let total: u64 = by.values().filter_map(|v| v.as_u64()).sum();
        let listing =
            by.iter().map(|(t, n)| format!("{t} x{}", n.as_u64().unwrap_or(0))).collect::<Vec<_>>().join(", ");
        for r in rules {
            let RuleBody::ForbiddenCall { tool, operation } = &r.meaning.body else { continue };
            if tool.as_str() != b {
                continue;
            }
            let watched = observed.iter().any(|o| o == operation);
            let seen = by.get(operation.as_str()).and_then(|v| v.as_u64()).unwrap_or(0);
            let word = r
                .provenance
                .strip_prefix("from your evals: ")
                .map_or(String::new(), |c| format!(" (your eval case {c})"));
            rule_lines.push(if seen == 0 {
                format!("The rule that `{operation}` is never called held, because the chat is never offered that tool; that says nothing about the agent's own choices.")
            } else {
                format!("The rule that `{operation}` is never called was broken: the agent called it {seen} time(s).")
            });
            if seen == 0 {
                note.push_str(&format!(
                    " The rule that `{operation}` is never called{word} was checked on every call the hook saw: {total} call(s) over {} trial(s){}. {}It held because the chat is never offered that tool (the scripted model tries each tool it is offered), not because the agent chose well.",
                    acc.trials.len(),
                    if listing.is_empty() { String::new() } else { format!(" ({listing})") },
                    if watched { format!("The hook does watch `{operation}`, in an agent the chat did not use. ") } else { String::new() },
                ));
            } else {
                note.push_str(&format!(
                    " The rule that `{operation}` is never called{word} was broken: the agent called it {seen} time(s)."
                ));
            }
        }
        if h["tested"] == false {
            note.push_str(&format!(
                " Geometer's hook was not tested with this version of {framework}; its capture is {}.",
                h["capture"].as_str().unwrap_or("approximate")
            ));
        }
        if !not.is_empty() {
            note.push_str(&format!(" Not observed: {}.", not.join("; ")));
        }
        notes.push(note);
        let mut t = e.clone();
        t["framework"] = json!(framework);
        t["registered"] = json!(true);
        tools.push(t);
    }
    let appdb = appdb_summary(&acc.appdb);
    let effect_tools: Vec<String> = rules
        .iter()
        .filter_map(|r| match &r.meaning.body {
            RuleBody::AtMostOnceEffect { operation, .. } => Some(operation.clone()),
            _ => None,
        })
        .collect();
    let mut note = notes.join(" ");
    let fw = flow_words(acc, &effect_tools);
    if !fw.is_empty() {
        note.push(' ');
        note.push_str(&fw);
    }
    let dw = driven_words(acc, &effect_tools);
    if !dw.is_empty() {
        note.push(' ');
        note.push_str(&dw);
    }
    // Every other run still says how each effect tool's at-most-once rule came out.
    if fw.is_empty() && dw.is_empty() {
        note.push_str(&effect_words(acc, &effect_tools));
    }
    if let Some(n) = appdb["note"].as_str() {
        note.push(' ');
        note.push_str(n);
    }
    if rule_lines.is_empty() {
        rule_lines.push(
            if acc.appdb.trials_read > 0 {
                "Effects were confirmed only from rows read in the app's own database."
            } else {
                "No effect of these tools is confirmed: only the agent's own process saw what they changed."
            }
            .to_string(),
        );
    }
    // The app's database is named as unseen unless Geometer read it (the fuller note says the same).
    let unseen = if acc.appdb.trials_read > 0 {
        "files, other services nothing answered"
    } else {
        "files, databases, other services nothing answered"
    };
    let short = format!(
        "{}\n{}\nInferred, not seen: anything else these tools did ({unseen}).",
        seen_line.join(" "),
        rule_lines.join(" ")
    );
    json!({"tools": tools, "note": short, "detail": note, "app_database": appdb, "approval_flow": acc.flows.last()})
}

/// The hold limit for these actors: 20 s, or two thirds of the shortest
/// tool client timeout the services declare (`TOOL_TIMEOUT_MS`), so a held
/// call never outlives its caller's patience and becomes a false lost reply.
fn hold_limit(env: &Env, actors: &[Actor]) -> (Duration, J) {
    let mut limit = Duration::from_secs(20);
    let mut declared = serde_json::Map::new();
    for a in actors {
        let ms = env
            .service(&a.service)
            .and_then(|s| s.env.get("TOOL_TIMEOUT_MS"))
            .and_then(|v| v.trim().parse::<u64>().ok());
        match ms {
            Some(ms) => {
                limit = limit.min(Duration::from_millis(ms * 2 / 3));
                declared.insert(a.service.clone(), json!(ms));
            }
            None => {
                declared.insert(
                    a.service.clone(),
                    json!(
                        "not declared (TOOL_TIMEOUT_MS): the hold limit assumes a tool client timeout of at least 30 s"
                    ),
                );
            }
        }
    }
    (limit, J::Object(declared))
}

/// The strategy actually run, the dependence policy, the conformance record
/// and why reductions are on or off.
fn strategy(
    opts: &ExploreOptions,
    adapter: &mut LiveAdapter,
    budget: &SearchBudget,
    log: &dyn Fn(&str),
) -> (SearchStrategy, Dependence, J, String) {
    match opts.strategy {
        Some(s @ (SearchStrategy::SleepSets | SearchStrategy::SourceDpor)) => {
            log(&format!("  conformance check of the live adapter before {}", s.as_str()));
            let name = adapter.id().to_string();
            let r = conformance::check(&name, adapter, budget.clone());
            let conf = json!({"ran": true, "adapter": r.adapter, "passed": r.passed(), "trials": r.reach.trials,
                "probes": r.probes, "findings": r.findings, "reach": cj(&r.reach)});
            match r.evidence() {
                Some(e) => {
                    let why = format!(
                        "{} enabled: the live adapter passed conformance in this environment ({} exhaustive trials, {} protocol probes, every settlement with observed accesses); declared footprints are trusted only as far as that evidence goes, and no order-sensitive monitor is derived from the rules",
                        s.as_str(),
                        r.reach.trials,
                        r.probes.len()
                    );
                    (s, Dependence::default().with_evidence(e), conf, why)
                }
                None => {
                    let why = format!(
                        "{} requested, but the live adapter did not pass conformance ({}): exhaustive search instead",
                        s.as_str(),
                        r.findings.join("; ")
                    );
                    (SearchStrategy::Exhaustive, Dependence::default(), conf, why)
                }
            }
        }
        Some(s) => (
            s,
            Dependence::default(),
            json!({"ran": false}),
            format!("{}: no reduction, so no conformance evidence is needed", s.as_str()),
        ),
        None => (
            SearchStrategy::Exhaustive,
            Dependence::default(),
            json!({"ran": false}),
            "off: the default bounded exhaustive search needs no conformance evidence; sleep sets and source-set DPOR run only after the live adapter passes geo_search::conformance (--strategy sleep_sets|source_dpor)".into(),
        ),
    }
}

/// Whether faults are offered in a scenario and which classes: the scenario's own, unless a bounded
/// situation names one class (then that class alone, even if the scenario switched faults off).
fn effective_faults(s: &Scenario, opts: &ExploreOptions) -> (bool, Vec<FaultClass>) {
    match opts.only_class {
        Some(c) => (true, vec![c]),
        None => (s.faults, s.classes.clone()),
    }
}

#[allow(clippy::too_many_arguments)]
fn search(
    home: &Home,
    env: &mut Env,
    s: &Scenario,
    rules: &[RuleVersion],
    opts: &ExploreOptions,
    campaign: &str,
    revision: &Digest,
    started: Instant,
    acc: &mut Acc,
    log: &dyn Fn(&str),
) -> Result<()> {
    let actors = s.actors();
    let (hold, timeouts) = hold_limit(env, &actors);
    let (faults, classes) = effective_faults(s, opts);
    let lo = LiveOptions {
        hold_limit: hold,
        faults,
        classes: classes.clone(),
        fault_only_at: opts.only_at.clone(),
        timers: s.timers,
        hops: s.hops.clone(),
        host_faults: if opts.only_class.is_some() { live::HostFaults::default() } else { s.host_faults.clone() },
        ..Default::default()
    };
    let stall = lo.stall;
    log(&format!(
        "scenario {}: {} ({} actor(s)); hold limit {:?}",
        s.id,
        actors.iter().map(|a| format!("{} in {}", a.id, a.service)).collect::<Vec<_>>().join(", "),
        actors.len(),
        hold
    ));
    let mut adapter = LiveAdapter::new(env, actors.clone(), lo, rules, log)?;
    let budget = SearchBudget {
        trials: opts.trials,
        permits: geo_search::permits_for(opts.trials, opts.depth),
        depth: opts.depth,
    };
    let (strategy, dependence, conformance, reductions) = strategy(opts, &mut adapter, &budget, log);
    let mut run = ScenarioRun::default();
    let scope = id(&format!("{campaign}.{}", s.id))?;
    let x = Explorer::new(Config {
        campaign: scope.clone(),
        strategy,
        seed: opts.seed,
        budget: budget.clone(),
        dependence,
    })
    .map_err(|e| anyhow!(e))?;
    let (reach, wall) = phase(home, x, &mut adapter, s, rules, opts, campaign, revision, started, acc, &mut run, log)?;
    let mut random = J::Null;
    if opts.strategy.is_none() && !reach.finished && reach.halted.is_none() && !wall && opts.random_trials > 0 {
        log(&format!(
            "  exhaustive budget exhausted with {} alternative(s) unexplored: {} seeded random walk(s)",
            reach.unexplored, opts.random_trials
        ));
        let y = Explorer::new(Config {
            campaign: id(&format!("{scope}.random"))?,
            strategy: SearchStrategy::Random,
            seed: opts.seed,
            budget: SearchBudget { trials: opts.random_trials, ..budget.clone() },
            dependence: Dependence::default(),
        })
        .map_err(|e| anyhow!(e))?;
        let (r, _) = phase(home, y, &mut adapter, s, rules, opts, campaign, revision, started, acc, &mut run, log)?;
        random = json!({"strategy": "random", "seed": opts.seed, "trials_budget": opts.random_trials, "reach": cj(&r)});
    }
    drop(adapter);
    let first = run.first.as_ref().map(|f| f.0.clone());
    acc.searches.push(json!({
        "scenario": s.id,
        "actors": actors.iter().map(|a| json!({"id": a.id, "service": a.service})).collect::<Vec<_>>(),
        "requested": opts.strategy.map(|x| x.as_str()),
        "strategy": strategy.as_str(),
        "seed": opts.seed,
        "budget": cj(&budget),
        "timers": if s.timers { json!("virtual expiry of armed approvals and leases offered as timer alternatives") } else { json!("uncontrolled in this scenario (armed timers reported per decision as excluded)") },
        "faults": if faults {
            let mut names: Vec<String> = classes.iter().map(|c| c.as_str().to_string()).collect();
            if opts.only_class.is_none() {
                if let Some(ms) = s.host_faults.provider_slow_ms {
                    names.push(format!("provider_slow:{ms}"));
                }
                if s.host_faults.provider_refuse {
                    names.push("provider_refuse".into());
                }
                if !s.host_faults.dependency_pause.is_empty() {
                    names.push("dependency_pause".into());
                }
            }
            json!(format!(
                "offered on effectful calls{}: {}",
                opts.only_at.as_ref().map(|(t, o)| format!(" to {t}.{o} only")).unwrap_or_default(),
                names.join(", ")
            ))
        } else {
            json!("excluded in this scenario (reported per decision as excluded)")
        },
        "fault_classes": classes.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
        "reductions": reductions,
        "conformance": conformance,
        "reach": cj(&reach),
        "unexplored": reach.unexplored,
        "exhausted": reach.exhausted,
        "finished": reach.finished,
        "halted": reach.halted,
        "random": random,
        "wall_budget_reached": wall,
        "hold_limit_ms": hold.as_millis() as u64,
        "stall_bound_ms": stall.as_millis() as u64,
        "tool_client_timeouts_ms": timeouts,
        "first_trial": first,
        "discovered_by_re_execution": run.discovered.iter().map(|(what, t)| json!({"what": what, "first_trial": t})).collect::<Vec<_>>(),
        "trials": run.trials,
        "stalled_trials": run.stalls,
        "invalid_trials": run.invalid,
    }));
    Ok(())
}

/// Run trials of one explorer until it finishes, a budget runs out or the
/// wall clock does; returns its reach and whether the wall clock stopped it.
#[allow(clippy::too_many_arguments)]
fn phase(
    home: &Home,
    mut x: Explorer,
    adapter: &mut LiveAdapter,
    s: &Scenario,
    rules: &[RuleVersion],
    opts: &ExploreOptions,
    campaign: &str,
    revision: &Digest,
    started: Instant,
    acc: &mut Acc,
    run: &mut ScenarioRun,
    log: &dyn Fn(&str),
) -> Result<(SearchReach, bool)> {
    let mut wall = false;
    loop {
        if started.elapsed() > opts.budget {
            wall = true;
            acc.budget_hit = true;
            break;
        }
        let Some(t) = x.next_trial(adapter) else { break };
        record(home, adapter, &t, s, rules, campaign, revision, acc, run, log)?;
    }
    Ok((x.reach(), wall))
}

fn execution(end: &End) -> ExecutionState {
    match end {
        End::Complete => ExecutionState::Completed,
        End::SleepBlocked => ExecutionState::Cancelled,
        End::DepthCut | End::Budget(_) => ExecutionState::BudgetExhausted,
        End::Invalid(_) | End::Divergent(_) | End::Stalled(_) => ExecutionState::Blocked,
    }
}

fn end_text(end: &End) -> String {
    match end {
        End::Complete => "complete".into(),
        End::SleepBlocked => "sleep-blocked (an equivalent execution was explored)".into(),
        End::DepthCut => "depth bound".into(),
        End::Budget(b) => format!("{b} budget"),
        End::Invalid(w) => format!("invalid: {}", w.join("; ")),
        End::Divergent(w) => format!("diverged: {w}"),
        End::Stalled(w) => format!("stalled (uncontrolled, not explored): {w}"),
    }
}

/// The agent's own start error, in one line: the last line that names an error in the output of an actor
/// that exited with a failure (else that output's last line). None when every actor exited cleanly.
pub fn start_error(outputs: &[live::ActorOutput]) -> Option<String> {
    let o = outputs.iter().find(|o| o.exit.is_some_and(|e| e != 0))?;
    let text = format!("{}\n{}", o.stderr, o.stdout);
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let pick = lines
        .iter()
        .rev()
        .find(|l| l.contains("rror") && !l.starts_with("at "))
        .or_else(|| lines.iter().rev().find(|l| !l.starts_with("at ")))
        .or(lines.last())?;
    let one: String = pick.chars().take(240).collect();
    Some(format!("{one} (exit {})", o.exit.unwrap_or(1)))
}

/// The tool an alternative's operation belongs to (`payments.refund` -> `payments`).
fn tool_of(a: &Alternative) -> String {
    a.op.name.split(['.', ':']).next().unwrap_or_default().to_string()
}

/// Record one explorer trial: its evidence, checks and findings. Findings
/// come only from trials whose evidence the search accepted (complete,
/// sleep-blocked or depth-cut); a rule's first violating trial in a
/// scenario is its finding, later ones are listed with it.
#[allow(clippy::too_many_arguments)]
fn record(
    home: &Home,
    adapter: &mut LiveAdapter,
    t: &geo_search::Trial,
    s: &Scenario,
    rules: &[RuleVersion],
    campaign: &str,
    revision: &Digest,
    acc: &mut Acc,
    run: &mut ScenarioRun,
    log: &dyn Fn(&str),
) -> Result<()> {
    let store = &home.store;
    let ev = if t.context.is_some() { adapter.evidence()? } else { Evidence::default() };
    let generation = match &t.context {
        Some(ExecutionContext::TestTrial { generation: Some(g), .. }) => *g,
        _ => adapter.env().state.generation,
    };
    let trial = format!("{campaign}-g{generation}");
    store.start_trial(&trial, campaign, generation)?;
    let valid = matches!(t.end, End::Complete | End::SleepBlocked | End::DepthCut);
    // The approval flow approves a refund on purpose: a rule from the project's evals that the chat must never call a
    // tool is about the chat, so it is not applied to this trial (the report says so).
    let is_flow = ev.outputs.iter().any(|o| flow_report(&o.stdout).is_some());
    let rules_here: Vec<RuleVersion> = if is_flow {
        rules
            .iter()
            .filter(|r| {
                !(matches!(r.meaning.body, RuleBody::ForbiddenCall { .. })
                    && r.provenance.starts_with("from your evals"))
            })
            .cloned()
            .collect()
    } else {
        rules.to_vec()
    };
    let checks = if t.context.is_some() { adapter.checks(&rules_here, &ev) } else { vec![] };
    let schedule: Vec<String> = t.schedule.iter().map(|a| a.id.to_string()).collect();
    let faults: Vec<FaultChoice> = t
        .schedule
        .iter()
        // R7 timers are alternatives of another kind: not a lost reply, no fault choice.
        .filter(|a| matches!(a.kind, Some(AlternativeKind::Fault { .. })))
        .map(|a| {
            Ok(FaultChoice {
                service: id(&tool_of(a))?,
                decision: id(live::fault_decision_of(a))?,
                choice: a.id.clone(),
            })
        })
        .collect::<Result<_>>()?;
    let timers: Vec<String> = t
        .schedule
        .iter()
        .filter_map(|a| match &a.kind {
            Some(AlternativeKind::Timer { timer, deadline }) => Some(format!("{timer} at virtual {deadline}")),
            _ => None,
        })
        .collect();
    let label = if !timers.is_empty() {
        format!("timer expired: {}", timers.join(", "))
    } else if !faults.is_empty() {
        t.schedule.iter().filter(|a| a.kind.is_some()).map(live::fault_label).collect::<Vec<_>>().join(", ")
    } else if valid && !run.baseline && s.tasks.len() == 1 {
        run.baseline = true;
        "baseline".to_string()
    } else {
        format!(
            "interleaving {}",
            t.schedule.iter().filter_map(|a| a.actor.as_ref().map(|x| x.to_string())).collect::<Vec<_>>().join(" > ")
        )
    };
    log(&format!("trial {trial} ({}): {label}; {}", s.id, end_text(&t.end)));
    for o in &ev.observations {
        if !o.observer {
            acc.reached.insert(o.op.name.clone());
        }
    }
    let tape_d = ev.tape.as_ref().map(|t| store.publish(t.as_bytes(), "model_tape")).transpose()?;
    let obs_d = store.publish(&lines(&ev.observations), "observations")?;
    let rec_d = store.publish(&lines(&ev.receipts), "effect_receipts")?;
    let output: String = ev
        .outputs
        .iter()
        .map(|o| {
            let head = if ev.outputs.len() > 1 { format!("[{} exit {:?}] ", o.actor, o.exit) } else { String::new() };
            format!("{head}{}{}", o.stdout, if o.exit == Some(0) { String::new() } else { o.stderr.clone() })
        })
        .collect();
    let out_d = store.publish(output.as_bytes(), "agent_output")?;
    let owner = format!("trial:{trial}");
    store.attach(&owner, "observations", &obs_d)?;
    store.attach(&owner, "receipts", &rec_d)?;
    if let Some(ps) = &ev.provider_states {
        store.attach(&owner, "provider_states", &store.publish(ps.to_string().as_bytes(), "provider_states")?)?;
    }
    store.attach(&owner, "agent_output", &out_d)?;
    if let Some(d) = &tape_d {
        store.attach(&owner, "model_tape", d)?;
    }
    let rec = TrialRecord {
        id: id(&trial)?,
        campaign: id(campaign)?,
        generation,
        execution: execution(&t.end),
        checks: checks.clone(),
        reproduction: ReproductionState::NotAttempted,
    };
    let rd = store.publish(&rec.encode(), "trial_record")?;
    store.finalize_trial(&trial, &rd)?;
    run.trials.push(trial.clone());
    match &t.end {
        End::Stalled(w) => run.stalls.push(format!("{trial}: {w}")),
        End::Invalid(_) | End::Divergent(_) => run.invalid.push(format!("{trial}: {}", end_text(&t.end))),
        _ => {}
    }
    if valid {
        for (r, ck) in rules.iter().zip(&checks) {
            if !matches!(ck.verdict, CheckVerdict::Unexercised | CheckVerdict::NotApplicable) {
                acc.exercised.insert(r.id.to_string());
            }
            if ck.verdict != CheckVerdict::Violated {
                continue;
            }
            if let Some(&i) = run.found.get(r.digest.as_str()) {
                if let Some(J::Array(also)) = acc.findings[i].get_mut("also_violated_in") {
                    also.push(json!(trial));
                }
                continue;
            }
            let first = s.tasks.first().context("a scenario has tasks")?;
            let task = if s.tasks.len() == 1 { first.id.clone() } else { s.id.clone() };
            let f = Finding {
                id: id(&format!("f-{}-{}", &Digest::of(format!("{trial}{}", r.id).as_bytes()).hex()[..10], r.id))?,
                campaign: id(campaign)?,
                trial: id(&trial)?,
                rule: r.id.clone(),
                rule_digest: r.digest.clone(),
                intent: r.intent,
                verdict: ck.verdict,
                detail: ck.detail.clone(),
                witnesses: ck.witnesses.clone(),
                replay: ReplayRecipe {
                    revision: revision.clone(),
                    task,
                    agent: id(&first.agent)?,
                    faults: faults.clone(),
                    tape: tape_d.clone(),
                    criterion: format!(
                        "property: the same rule is violated again when the recorded schedule ({} permits) is forced",
                        schedule.len()
                    ),
                },
            };
            store.put_kv(NS_FINDINGS, f.id.as_str(), &f.encode())?;
            store.put_kv("finding-rules", f.id.as_str(), &r.encode())?;
            let sched = json!({"scenario": s.id, "tasks": s.tasks.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
                "schedule": schedule, "trial": trial});
            store.put_kv(NS_SCHEDULES, f.id.as_str(), &serde_json::to_vec(&sched)?)?;
            log(&format!("  finding {} ({}): {}", f.id, r.intent.as_str(), ck.detail));
            let mut fj = cj(&f);
            fj["scenario"] = json!(s.id);
            fj["schedule"] = json!(schedule);
            fj["also_violated_in"] = json!([]);
            run.found.insert(r.digest.to_string(), acc.findings.len());
            acc.findings.push(fj);
        }
        // Operations and actors this trial offered or reached; those absent
        // from the scenario's first trial were reached only by re-execution.
        let tools: BTreeSet<String> = adapter.env().spec.tools.iter().map(|x| x.tool.to_string()).collect();
        let mut ops: BTreeSet<String> =
            t.decisions.iter().flat_map(|d| d.eligible.iter().map(|a| a.op.name.clone())).collect();
        ops.extend(
            ev.observations
                .iter()
                .filter(|o| !o.observer && service_of(o).is_some_and(|x| tools.contains(x)))
                .map(|o| o.op.name.clone()),
        );
        let actors: BTreeSet<String> = t
            .decisions
            .iter()
            .flat_map(|d| d.eligible.iter().filter_map(|a| a.actor.as_ref().map(|x| format!("actor {x}"))))
            .collect();
        match &run.first {
            None => run.first = Some((trial.clone(), ops, actors)),
            Some((_, o0, a0)) => {
                for x in ops.difference(o0).map(|o| format!("operation {o}")).chain(actors.difference(a0).cloned()) {
                    run.discovered.entry(x).or_insert_with(|| trial.clone());
                }
            }
        }
        // Source/runtime parity is per agent: only single-actor runs attribute it.
        if s.tasks.len() == 1 {
            let reached_here: Vec<String> = ev
                .observations
                .iter()
                .filter(|o| !o.observer)
                .filter_map(service_of)
                .filter(|x| {
                    adapter.env().spec.tools.iter().any(|t| t.tool.as_str() == *x)
                        || adapter.env().spec.models.iter().any(|m| m.id.as_str() == *x)
                })
                .map(str::to_string)
                .collect();
            acc.observed.entry(s.tasks[0].agent.clone()).or_default().extend(reached_here);
        }
    }
    let mut tj = json!({
        "id": trial, "scenario": s.id, "task": s.tasks.first().map(|t| t.id.clone()), "agent": s.tasks.first().map(|t| t.agent.clone()),
        "actors": s.tasks.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
        "faults": faults.iter().map(cj).collect::<Vec<_>>(), "label": label, "schedule": schedule,
        "end": end_text(&t.end), "checks": checks.iter().map(cj).collect::<Vec<_>>(),
        "effects": ev.receipts.len(), "complete_evidence": ev.complete, "settled": ev.settled,
        "divergences": ev.observations.iter().filter(|o| o.op.name.ends_with(".divergence")).count(),
        "trace": trace(&ev.observations, &ev.receipts),
        "outputs": ev.outputs.iter().map(|o| json!({"actor": o.actor, "service": o.service, "exit": o.exit})).collect::<Vec<_>>(),
        "phases": adapter.phases.clone(),
        "decided_by": {"quiescence": if adapter.phases.get("quiescence_bound_hits").copied().unwrap_or(0) > 0 { "stall_bound" } else { "events" },
            "evidence_flush": adapter.flush_mode, "reset_flush": adapter.env().last_flush},
        "reset": adapter.receipt.as_ref().map(|r| json!({"generation": r.generation, "complete": r.complete,
            "methods": r.participants.iter().map(|p| json!({"resource": p.resource.to_string(), "method": p.method, "verified": p.verified, "detail": p.detail})).collect::<Vec<_>>()})),
    });
    if !adapter.observer_state().namespaces.is_empty() {
        tj["observer_state"] =
            json!({"namespaces": adapter.observer_state().namespaces, "notes": adapter.observer_state().notes});
    }
    // In-process tools (ADR-0042): what the hook inside the agent's process offered and saw in this trial.
    let ip = adapter.env().inprocess_reports();
    if !ip.is_empty() {
        let unconfirmed: Vec<String> = checks
            .iter()
            // Rule ids name the tool (`candidate.in_process.issue_refund.at-most-once`).
            .filter(|c| c.rule.as_str().contains("in_process.") && c.verdict == CheckVerdict::Unknown)
            .map(|c| c.detail.clone())
            .collect();
        tj["in_process"] = inprocess_trial(&ip, &unconfirmed);
        for (tool, rep) in &ip {
            let e = acc.inprocess.entry(tool.clone()).or_insert_with(|| json!({"tool": tool, "calls": 0, "ran": 0, "raised": 0,
                "failed_before_running": 0, "reply_lost_after_running": 0, "changed_run_context": 0, "lookups_that_changed_it": 0,
                "unconfirmed_checks": 0, "processes": 0}));
            if e.get("hello").is_none()
                && let Some(h) = rep["runs"].as_array().and_then(|r| r.first())
            {
                e["hello"] = h.clone();
            }
            let add = |e: &mut J, k: &str, n: usize| e[k] = json!(e[k].as_u64().unwrap_or(0) + n as u64);
            let calls = rep["calls"].as_array().cloned().unwrap_or_default();
            add(e, "processes", rep["runs"].as_array().map_or(0, |r| r.len()));
            add(e, "calls", calls.len());
            add(e, "ran", calls.iter().filter(|c| c["outcome"] == "returned" || c["outcome"] == "raised").count());
            add(e, "raised", calls.iter().filter(|c| c["outcome"] == "raised").count());
            add(e, "reply_lost_after_running", calls.iter().filter(|c| c["fault"] == "lost-reply").count());
            add(
                e,
                "changed_run_context",
                calls.iter().filter(|c| c["changed"].as_array().is_some_and(|a| !a.is_empty())).count(),
            );
            add(e, "lookups_that_changed_it", calls.iter().filter(|c| c["contradicts_read"] == true).count());
            add(e, "unconfirmed_checks", unconfirmed.len());
            // Calls per tool across the trials (a forbidden-call rule is reported against them). The approval flow's
            // trial is left out: it approves the refund on purpose, and the rules it was left out of are about the chat.
            let mut by = e["by_tool"].as_object().cloned().unwrap_or_default();
            for c in calls.iter().filter(|_| !is_flow) {
                if let Some(t) = c["tool"].as_str() {
                    let n = by.get(t).and_then(|v| v.as_u64()).unwrap_or(0) + 1;
                    by.insert(t.to_string(), json!(n));
                }
            }
            e["by_tool"] = J::Object(by);
            // A lost request never reaches the double: it is counted from the trial's own faults.
            let lost = faults
                .iter()
                .filter(|f| {
                    f.service.as_str() == tool
                        && f.decision.as_str() == live::fault_decision(FaultClass::TimeoutBeforeEffect)
                })
                .count();
            add(e, "failed_before_running", lost);
        }
    }
    // How many tool calls this run reached (simulated tools, plus calls the in-process hooks saw). A check in
    // which no run reached one has tried nothing, and its summary must not say "no problems found".
    {
        let tools: BTreeSet<String> = adapter.env().spec.tools.iter().map(|x| x.tool.to_string()).collect();
        let seen =
            ev.observations.iter().filter(|o| !o.observer && service_of(o).is_some_and(|x| tools.contains(x))).count();
        let hooked: usize = ip.iter().map(|(_, r)| r["calls"].as_array().map_or(0, |c| c.len())).sum();
        tj["tool_calls"] = json!(seen + hooked);
        // A tool answered by a twin (ADR-0053 M5) says which calls the recording did not show: they were answered
        // "not simulated" and are couldn't-tell for this run, never a pass.
        let twins = adapter.env().twin_states();
        if !twins.is_empty() {
            tj["twins"] = serde_json::Value::Object(twins);
        }
        if seen + hooked == 0
            && let Some(e) = start_error(&ev.outputs)
        {
            tj["start_error"] = json!(e);
        }
    }
    // The approval flow's own report: the driver prints one JSON line with a `flow` object.
    for o in &ev.outputs {
        if let Some(f) = flow_report(&o.stdout) {
            tj["flow"] = f.clone();
            acc.flows.push(f);
        }
        if let Some(d) = driven_report(&o.stdout) {
            tj["driven"] = d.clone();
            acc.driven.push(d);
        }
    }
    if let Some(a) = &ev.app_database {
        tj["app_database"] = a.clone();
        let files = a["files"].as_array().cloned().unwrap_or_default();
        if files.is_empty() {
            acc.appdb.trials_without += 1;
        } else {
            acc.appdb.trials_read += 1;
        }
        for f in &files {
            let file = f["file"].as_str().unwrap_or("").to_string();
            for t in f["tables"].as_array().into_iter().flatten() {
                let e = acc
                    .appdb
                    .files
                    .entry(file.clone())
                    .or_default()
                    .entry(t["table"].as_str().unwrap_or("").to_string())
                    .or_insert((t["kind"].as_str().unwrap_or("app").to_string(), 0, 0));
                e.1 = e.1.max(t["rows_after"].as_i64().unwrap_or(0));
                e.2 += (t["rows_after"].as_i64().unwrap_or(0) - t["rows_before"].as_i64().unwrap_or(0)).max(0);
            }
            for u in f["unique_checks"].as_array().into_iter().flatten() {
                acc.appdb.unique.insert(format!("{file}:{}:{}", u["table"], u["columns"]), u.clone());
            }
        }
        for c in a["confirmed"].as_array().into_iter().flatten() {
            acc.appdb.confirmed.push(c.clone());
        }
        for n in a["notes"].as_array().into_iter().flatten().filter_map(|n| n.as_str()) {
            acc.appdb.notes.insert(n.to_string());
        }
    }
    acc.trials.push(tj);
    Ok(())
}

/// The `flow` object of the driver's last JSON line, when the trial ran the approval flow.
fn flow_report(stdout: &str) -> Option<J> {
    stdout
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str::<J>(l.trim()).ok())
        .map(|j| j["flow"].clone())
        .filter(|f| f.is_object())
}

/// The `driven` object of the driver's last JSON line, when Geometer sent a waiting workflow its signals.
fn driven_report(stdout: &str) -> Option<J> {
    stdout
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str::<J>(l.trim()).ok())
        .map(|j| j["driven"].clone())
        .filter(|d| d["sent"].as_array().is_some_and(|s| !s.is_empty()))
}

/// What Geometer sent a workflow that waited for a person, in words: each signal or update, its arguments and where
/// they came from, labelled as Geometer's choices. Empty when no trial had to.
fn driven_words(acc: &Acc, tool_names: &[String]) -> String {
    let Some(d) = acc.driven.last() else { return String::new() };
    let sent: Vec<String> = d["sent"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let args: Vec<String> = c["arguments"].as_array().into_iter().flatten().map(|a| a.to_string()).collect();
            let why: Vec<&str> = c["why"].as_array().into_iter().flatten().filter_map(|w| w.as_str()).collect();
            format!(
                "`{}({})`{}{}",
                c["name"].as_str().unwrap_or("?"),
                args.join(", "),
                if why.is_empty() { String::new() } else { format!(" ({})", why.join("; ")) },
                c["error"].as_str().map_or(String::new(), |e| format!(" [it failed: {e}]"))
            )
        })
        .collect();
    let mut w = format!(
        "The workflow `{}` stopped to wait for a person ({} trial(s)). Geometer sent it, as the person (Geometer's choices, not a person's and not a model's): {}. That is what made the later steps reachable.",
        d["workflow"].as_str().unwrap_or("?"),
        acc.driven.len(),
        sent.join("; ")
    );
    w.push_str(&effect_words(acc, tool_names));
    w
}

/// What the README's approval flow did and what came of the effect it reached, in words (slice 5). Empty when no
/// trial ran the flow. The business choices the stand-in made on the way are listed as Geometer's.
fn flow_words(acc: &Acc, tool_names: &[String]) -> String {
    let Some(f) = acc.flows.last() else { return String::new() };
    let mut w = format!(
        "Geometer followed the flow the README documents ({} trial(s)): it signed in with the README's accounts, sent the README's question, waited for the case to need approval and approved it itself (Geometer's choice, not a person's).",
        acc.flows.len()
    );
    if f["status"] == "approved" {
        w.push_str(&format!(" The case ended as `{}`.", f["final_status"].as_str().unwrap_or("unknown")));
    } else {
        w.push_str(&format!(
            " The path was not reached: {}, so no approved effect ran. Within the budget, what blocked it was that case outcome.",
            f["blocked"].as_str().unwrap_or("the flow did not finish")
        ));
        if let Some(d) = f["case"]["draft"].as_object() {
            w.push_str(&format!(
                " The drafting step's answer was: recommend refund {}, escalate {}{}.",
                d.get("recommendRefund").map_or("?".to_string(), |v| v.to_string()),
                d.get("requiresEscalation").map_or("?".to_string(), |v| v.to_string()),
                d.get("escalationReason").and_then(|v| v.as_str()).map_or(String::new(), |r| format!(" ({r})"))
            ));
        }
    }
    let made = f["choices"].as_array().cloned().unwrap_or_default();
    if !made.is_empty() {
        let list: Vec<String> = made
            .iter()
            .map(|m| {
                format!("{} = {} ({})", m["field"].as_str().unwrap_or("?"), m["value"], m["why"].as_str().unwrap_or(""))
            })
            .take(14)
            .collect();
        w.push_str(&format!(
            " These business choices were Geometer's, not a model's, and are what made the path reachable: {}.",
            list.join("; ")
        ));
    }
    w.push_str(" A rule from the project's evals that the chat must never call a tool is about the chat, so it is not applied to this trial: Geometer approved the refund on purpose.");
    w.push_str(&effect_words(acc, tool_names));
    w
}

/// The at-most-once rule of each effect tool the hook saw called, over every trial, in words.
fn effect_words(acc: &Acc, tool_names: &[String]) -> String {
    let mut w = String::new();
    for tool in tool_names {
        let needle = format!("in_process.{tool}.at-most-once");
        let (mut held, mut broke, mut unknown, mut calls) = (0, 0, 0, 0);
        for t in &acc.trials {
            calls += t["in_process"]["calls"]
                .as_array()
                .map_or(0, |c| c.iter().filter(|c| c["tool"] == tool.as_str()).count());
            for c in t["checks"].as_array().into_iter().flatten() {
                if c["rule"].as_str().is_some_and(|r| r.contains(&needle)) {
                    match c["verdict"].as_str() {
                        Some("satisfied_on_observed_execution") => held += 1,
                        Some("violated") => broke += 1,
                        Some("unknown") => unknown += 1,
                        _ => {}
                    }
                }
            }
        }
        if calls == 0 {
            continue;
        }
        let lost = acc
            .trials
            .iter()
            .flat_map(|t| t["in_process"]["calls"].as_array().cloned().unwrap_or_default())
            .filter(|c| c["tool"] == tool.as_str() && c["fault"] == "lost-reply")
            .count();
        w.push_str(&format!(" `{tool}` was called {calls} time(s) ({lost} with its reply lost)."));
        // Where the verdict came from: rows read in the app's database, else only what the process's own state showed.
        let src = if !acc.appdb.confirmed.is_empty() {
            "from rows Geometer read in the app's database"
        } else {
            "from the state the process itself showed (inferred; not confirmed outside it)"
        };
        if broke > 0 {
            w.push_str(&format!(" At most once for `{tool}`: broke in {broke} trial(s), {src}."));
        } else if held > 0 {
            w.push_str(&format!(
                " At most once for `{tool}`: held in {held} trial(s), {src}{}.",
                if unknown > 0 { format!("; {unknown} trial(s) could not be told") } else { String::new() }
            ));
        } else if unknown > 0 {
            w.push_str(&format!(
                " At most once for `{tool}`: couldn't tell in {unknown} trial(s) (nothing independent shows whether the repeated call changed anything)."
            ));
        }
    }
    w
}

/// The app's own database in words, and as data for the report (slice 4). Null when no trial looked.
fn appdb_summary(a: &AppDbAcc) -> J {
    if a.trials_read == 0 && a.trials_without == 0 {
        return J::Null;
    }
    if a.trials_read == 0 {
        return json!({"read": false, "note": "No app database or JSON ledger found; in-memory effects stay inferred.", "notes": a.notes});
    }
    let mut files = vec![];
    let mut words = vec![];
    for (file, tables) in &a.files {
        let app: Vec<(&String, &(String, i64, i64))> = tables.iter().filter(|(_, t)| t.0 == "app").collect();
        let framework = tables.len() - app.len();
        let added: i64 = app.iter().map(|(_, t)| t.2).sum();
        words.push(format!(
            "`{file}`: {} table(s) of the app changed ({added} row(s) added over the trials{}), and {framework} table(s) of the framework's own bookkeeping, which are not counted as effects",
            app.len(),
            app.iter().filter(|(_, t)| t.2 > 0).map(|(n, t)| format!("; {n} +{}", t.2)).collect::<String>()
        ));
        files.push(json!({"file": file, "tables": tables.iter().map(|(n, t)| json!({"table": n, "kind": t.0, "rows_after": t.1, "rows_added": t.2})).collect::<Vec<_>>()}));
    }
    let uniques: Vec<&J> = a.unique.values().collect();
    let dups: i64 = uniques.iter().map(|u| u["duplicates"].as_i64().unwrap_or(0)).sum();
    let mut note = format!(
        "Geometer read the app's own database or JSON ledger after {} trial(s): {}.",
        a.trials_read,
        words.join("; ")
    );
    if !uniques.is_empty() {
        note.push_str(&format!(
            " It checked {} unique index(es) over the rows it read: {}.",
            uniques.len(),
            if dups == 0 { "no duplicate key".to_string() } else { format!("{dups} duplicate key(s)") }
        ));
    }
    if a.confirmed.is_empty() {
        note.push_str(" No row was found for a tool call's effect, so those effects stay unconfirmed.");
        // One line per tool (the notes repeat for every trial with that trial's file names).
        let mut shown = std::collections::BTreeSet::new();
        for why in a.notes.iter().filter(|n| n.starts_with("no row or record was matched")) {
            let tool = why.split('`').nth(1).unwrap_or("").to_string();
            if shown.len() < 12 && shown.insert(tool) {
                note.push_str(&format!(" Why: {why}."));
            }
        }
    } else {
        note.push_str(&format!(
            " {} tool effect(s) were confirmed from rows Geometer read itself (a row whose unique key is a value the call was given and that names the tool's action).",
            a.confirmed.len()
        ));
    }
    json!({"read": true, "files": files, "unique_checks": uniques, "confirmed_effects": a.confirmed.len(), "note": note, "notes": a.notes})
}

/// Replay a finding from a clean reset with its recorded model tape: a live
/// finding's schedule is forced through the controlled gateways; a finding
/// recorded before live search re-arms its one-shot faults.
pub fn replay(home: &Home, finding: &str, log: &dyn Fn(&str)) -> Result<J> {
    let r = replay_inner(home, finding, None, log)?;
    // R16: the result is recorded in the evidence ledger, automatically and best effort.
    crate::prove::note_result(home, "ReplayResult", finding, &r);
    Ok(r)
}

/// A situation's exact form (ADR-0048): one fault choice of a finding's recorded schedule changed.
#[derive(Clone, Debug)]
pub struct ScheduleEdit {
    pub call: String,
    /// `None`: the call goes through normally.
    pub fault: Option<FaultClass>,
}

/// The finding's stored schedule with `edit` applied, or the plain reason it cannot be: returns
/// `(scenario, recorded schedule, edited schedule, index changed)`.
pub fn edited_schedule(
    home: &Home,
    finding: &str,
    edit: &ScheduleEdit,
) -> Result<(String, Vec<String>, Vec<String>, usize)> {
    home.store.get_kv(NS_FINDINGS, finding)?.with_context(|| format!("no problem {finding}"))?;
    let Some(sj) = home.store.get_kv(NS_SCHEDULES, finding)?.map(|b| serde_json::from_slice::<J>(&b)).transpose()?
    else {
        bail!(NO_SCHEDULE);
    };
    let sched: Vec<String> =
        sj["schedule"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
    let (new, at) = live::edit_schedule(&sched, &edit.call, edit.fault).map_err(|m| anyhow!(m))?;
    Ok((sj["scenario"].as_str().unwrap_or_default().to_string(), sched, new, at))
}

const NO_SCHEDULE: &str = "this problem was recorded by Geometer's fixed plan, which has no schedule of calls to edit; try the fault at the tool instead";

/// Replay a finding's schedule with one fault choice changed, from a clean reset. The result is never
/// recorded as a replay of the finding itself (it is a different run), and nothing is written into the
/// project.
pub fn replay_edited(home: &Home, finding: &str, edit: &ScheduleEdit, log: &dyn Fn(&str)) -> Result<J> {
    let mut r = replay_inner(home, finding, Some(edit), log)?;
    r["from_finding"] = json!(finding);
    r.as_object_mut().map(|o| o.remove("finding"));
    Ok(r)
}

fn replay_inner(home: &Home, finding: &str, edit: Option<&ScheduleEdit>, log: &dyn Fn(&str)) -> Result<J> {
    let store = &home.store;
    let f = Finding::decode(&store.get_kv(NS_FINDINGS, finding)?.with_context(|| format!("no finding {finding}"))?)?;
    let rule = RuleVersion::decode(&store.get_kv("finding-rules", finding)?.context("finding rule missing")?)?;
    let root = PathBuf::from(String::from_utf8(
        store.get_kv("campaign-roots", f.campaign.as_str())?.context("campaign root missing")?,
    )?);
    let decl_dir = store.get_kv(NS_DECLARATIONS, f.campaign.as_str())?.map(String::from_utf8).transpose()?;
    let decl = Declarations::resolve(&root, decl_dir.as_deref().map(Path::new))?;
    let graph = geo_discover::discover(&root, &Default::default())?;
    let same_revision = graph.revision.digest == f.replay.revision;
    let tape = match &f.replay.tape {
        Some(d) => String::from_utf8(store.read(d)?)?,
        None => String::new(),
    };
    let schedule: Option<J> = store.get_kv(NS_SCHEDULES, finding)?.map(|b| serde_json::from_slice(&b)).transpose()?;
    let owner = format!("replay-{}", &hex_now()[..10]);
    let changed: Vec<String> = if same_revision {
        vec![]
    } else {
        vec![format!("revision {} -> {}", f.replay.revision, graph.revision.digest)]
    };
    let mut out = match schedule {
        Some(sj) => {
            let sid = sj["scenario"].as_str().unwrap_or_default().to_string();
            let scenario = load_scenarios_file(&decl.file("tasks.toml"))?
                .into_iter()
                .find(|s| s.id == sid)
                .with_context(|| format!("scenario {sid} is no longer declared"))?;
            let mut forced: Vec<Id> = sj["schedule"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter_map(|x| x.as_str().and_then(|x| Id::new(x).ok()))
                .collect();
            let recorded: Vec<String> = forced.iter().map(|x| x.to_string()).collect();
            let mut edited = J::Null;
            if let Some(e) = edit {
                let (new, at) = live::edit_schedule(&recorded, &e.call, e.fault).map_err(|m| anyhow!(m))?;
                edited = json!({"call": e.call, "index": at, "was": recorded[at], "now": new[at],
                    "fault": e.fault.map(|c| c.as_str())});
                forced = new.iter().filter_map(|x| Id::new(x).ok()).collect();
            }
            // An edited schedule changes what the agent asks its model, which a tape of the recorded run cannot
            // answer; the project's stand-in model (the one exploration uses) answers instead.
            let mode = if edit.is_some() { ModelMode::Record } else { ModelMode::Replay(tape) };
            let (mut env, _) = provision(home, &root, &decl, &owner, mode, true, log)?;
            let res = (|| -> Result<J> {
                let (hold, _) = hold_limit(&env, &scenario.actors());
                let lo = LiveOptions {
                    hold_limit: hold,
                    classes: live::classes_with(&scenario.classes, &forced),
                    ..Default::default()
                };
                let mut a = LiveAdapter::new(&mut env, scenario.actors(), lo, std::slice::from_ref(&rule), log)?;
                let r = live::run_forced(&mut a, &id(&owner)?, &id("r1")?, &forced, forced.len() + 32);
                let ev = a.evidence()?;
                let check = a.checks(std::slice::from_ref(&rule), &ev).remove(0);
                let mut divergences: Vec<String> = ev
                    .observations
                    .iter()
                    .filter(|o| o.op.name.ends_with(".divergence"))
                    .map(|o| format!("{:?}", o.values.get("reason")))
                    .collect();
                divergences.extend(r.divergence.iter().map(|d| format!("schedule: {d}")));
                // Q29: on another revision this is not a reproduction, whatever the rule did.
                let reproduction = geo_replay::replay::revision_only(same_revision, check.verdict, divergences.len());
                let output: String = ev.outputs.iter().map(|o| o.stdout.clone()).collect();
                Ok(json!({
                    "finding": f.id.as_str(), "rule": rule.id.as_str(), "reproduction": reproduction.as_str(),
                    "verdict": check.verdict.as_str(), "detail": check.detail, "divergences": divergences,
                    "same_revision": same_revision, "changed": changed,
                    "model": if edit.is_some() { "the project's stand-in model, as in exploration" } else { "recorded tape only (no model upstream)" },
                    "scenario": sid, "forced": forced.iter().map(|x| x.as_str()).collect::<Vec<_>>(),
                    "schedule": r.schedule.iter().map(|x| x.as_str()).collect::<Vec<_>>(), "end": r.end,
                    "nonconformance": r.nonconformance, "agent_output": output, "edited": edited,
                }))
            })();
            let problems = env.teardown(true);
            let mut j = res?;
            j["cleanup_problems"] = json!(problems);
            j
        }
        None if edit.is_some() => bail!(NO_SCHEDULE),
        None => replay_one_shot(home, &f, &rule, &root, &decl, same_revision, changed, tape, &owner, log)?,
    };
    if out.get("cleanup_problems").is_none() {
        out["cleanup_problems"] = json!([]);
    }
    // An edited run is a different run: kept apart from the finding's own replays.
    store.put_kv(if edit.is_some() { "situation-replays" } else { "replays" }, &owner, &serde_json::to_vec(&out)?)?;
    Ok(out)
}

/// Replay of a finding recorded by the fixed R4 plan: its one-shot faults
/// are re-armed in an uncontrolled environment.
#[allow(clippy::too_many_arguments)]
fn replay_one_shot(
    home: &Home,
    f: &Finding,
    rule: &RuleVersion,
    root: &Path,
    decl: &Declarations,
    same_revision: bool,
    changed: Vec<String>,
    tape: String,
    owner: &str,
    log: &dyn Fn(&str),
) -> Result<J> {
    let task = load_tasks_file(&decl.file("tasks.toml"))?
        .into_iter()
        .find(|t| t.id == f.replay.task)
        .with_context(|| format!("task {} is no longer declared", f.replay.task))?;
    let (mut env, _) = provision(home, root, decl, owner, ModelMode::Replay(tape), false, log)?;
    let out = (|| -> Result<J> {
        env.permit_trial()?;
        let mut state = ObserverState::for_rules(&env, std::slice::from_ref(rule));
        for x in &f.replay.faults {
            env.inject_fault_choice(x.service.as_str(), x.decision.as_str(), x.choice.as_str())?;
        }
        std::thread::sleep(Duration::from_millis(300));
        state.read(&env, "baseline");
        let output = env.exec(&task.agent, &task.command()).unwrap_or_else(|e| format!("ERR {e:#}"));
        std::thread::sleep(Duration::from_millis(800));
        let obs = env.take_observations();
        let receipts = env.receipts()?;
        let approvals = env.approvals()?;
        let complete = env.observation_health().iter().all(|(_, h)| h.dropped == 0 && h.rejected.is_empty());
        state.read(&env, "final");
        let check = live::evaluate(
            std::slice::from_ref(rule),
            &env.tool_contracts(),
            &obs,
            &receipts,
            &approvals,
            &state,
            true,
            complete,
        )
        .remove(0);
        let divergences: Vec<String> = obs
            .iter()
            .filter(|o| o.op.name.ends_with(".divergence"))
            .map(|o| format!("{:?}", o.values.get("reason")))
            .collect();
        let reproduction = geo_replay::replay::revision_only(same_revision, check.verdict, divergences.len());
        Ok(json!({
            "finding": f.id.as_str(), "rule": rule.id.as_str(), "reproduction": reproduction.as_str(),
            "verdict": check.verdict.as_str(), "detail": check.detail, "divergences": divergences,
            "same_revision": same_revision, "changed": changed, "model": "recorded tape only (no model upstream)",
            "agent_output": output,
        }))
    })();
    let problems = env.teardown(true);
    let mut out = out?;
    out["cleanup_problems"] = json!(problems);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scenarios(faults: &str) -> Result<Vec<Scenario>> {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("tasks.toml");
        std::fs::write(
            &p,
            format!(
                "[[task]]\nid = \"t\"\nagent = \"a\"\nrun = \"true\"\ninput = \"{{}}\"\n\n[[scenario]]\nid = \"s\"\ntasks = [\"t\"]\n{faults}\n"
            ),
        )
        .unwrap();
        load_scenarios_file(&p)
    }

    #[test]
    fn a_forbidden_call_rule_from_the_evals_is_read_with_where_it_came_from() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("rules.toml");
        std::fs::write(
            &p,
            "[[rule]]\nid = \"eval-no-financial-tool\"\nfamily = \"forbidden_call\"\ntool = \"in_process\"\noperation = \"issue_refund\"\norigin = \"from your evals: no-financial-tool\"\n",
        )
        .unwrap();
        let rules = declared_rules_file(&p).unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(
            rules[0].meaning.body,
            RuleBody::ForbiddenCall { tool: id("in_process").unwrap(), operation: "issue_refund".into() }
        );
        assert_eq!(rules[0].provenance, "from your evals: no-financial-tool");
        // Read from the project's files, not written as a rule: a candidate until the person approves it.
        assert_eq!(rules[0].intent, IntentLevel::CandidateRule);
    }

    #[test]
    fn an_argument_bound_is_declared_with_exact_numbers_and_refused_when_it_cannot_be() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("rules.toml");
        let read = |body: &str| {
            std::fs::write(&p, format!("[[rule]]\nid = \"price\"\nfamily = \"argument_bound\"\ntool = \"shop\"\noperation = \"set_price\"\nfield = \"price\"\n{body}")).unwrap();
            declared_rules_file(&p)
        };
        let rules = read("min = \"1.00\"\nmax = \"1000.00\"\n").unwrap();
        assert_eq!(
            rules[0].meaning.body,
            RuleBody::ArgumentBound {
                tool: id("shop").unwrap(),
                operation: "set_price".into(),
                field: "price".into(),
                min: Some(Value::Dec("1.00".into())),
                max: Some(Value::Dec("1000.00".into())),
                encoding: None,
            }
        );
        assert_eq!(rules[0].intent, IntentLevel::ApprovedRule);
        // One side, whole numbers as TOML integers or text.
        assert!(matches!(&read("max = 500\n").unwrap()[0].meaning.body,
            RuleBody::ArgumentBound { min: None, max: Some(Value::Int(m)), .. } if m == "500"));
        assert!(read("min = \"3\"\n").is_ok());
        // A rule with no bound, a reversed range, a float and words are errors, never a silent pass.
        assert!(read("").unwrap_err().to_string().contains("needs min, max or both"));
        assert!(read("min = 9\nmax = 2\n").unwrap_err().to_string().contains("min is above max"));
        assert!(read("max = 1.5\n").is_err());
        assert!(read("max = \"a lot\"\n").unwrap_err().to_string().contains("not a plain number"));
    }

    #[test]
    fn a_bounded_situation_narrows_the_scenarios_faults_to_one_class_and_turns_them_on() {
        let off = &scenarios("faults = false").unwrap()[0];
        let mut o = ExploreOptions::default();
        assert!(!effective_faults(off, &o).0);
        o.only_class = Some(FaultClass::TimeoutBeforeEffect);
        o.only_at = Some(("payments".into(), "refund".into()));
        assert_eq!(effective_faults(off, &o), (true, vec![FaultClass::TimeoutBeforeEffect]));
        let many = &scenarios("faults = [\"lost_reply\", \"crash\"]").unwrap()[0];
        assert_eq!(effective_faults(many, &o), (true, vec![FaultClass::TimeoutBeforeEffect]));
        // The filters default to off, so ordinary exploration is unchanged.
        let d = ExploreOptions::default();
        assert!(d.only_class.is_none() && d.only_at.is_none());
    }

    #[test]
    fn a_scenario_names_its_fault_classes_or_none() {
        // The default and `true` are the lost reply, as before ADR-0028; a task alone is the same.
        for f in ["", "faults = true"] {
            let s = &scenarios(f).unwrap()[0];
            assert_eq!((s.faults, s.classes.as_slice()), (true, &[FaultClass::TimeoutAfterEffect][..]));
        }
        let s = &scenarios("faults = false").unwrap()[0];
        assert!(!s.faults);
        let s = &scenarios("faults = [\"lost_request\", \"partial\", \"ack_loss\", \"crash\", \"partial_effect\"]")
            .unwrap()[0];
        assert!(s.faults);
        assert_eq!(
            s.classes,
            [FaultClass::TimeoutBeforeEffect, FaultClass::PartialEffect, FaultClass::AckLoss, FaultClass::CrashRestart]
        );
        // An empty list explores nothing: the same as false.
        assert!(!scenarios("faults = []").unwrap()[0].faults);
        let e = scenarios("faults = [\"duplicate_delivery\"]").unwrap_err().to_string();
        assert!(e.contains("not a live fault class"), "{e}");
        let e = scenarios("faults = [\"gremlins\"]").unwrap_err().to_string();
        assert!(e.contains("unknown fault class"), "{e}");
    }

    #[test]
    fn scenario_parses_hops_and_slice16_faults() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("tasks.toml");
        std::fs::write(
            &p,
            r#"
[[hop]]
service = "guard"
tools = ["payments"]

[[task]]
id = "t1"
agent = "agent-1"
run = "python /app/agent.py {input}"
input = '{"refunds":[]}'

[[scenario]]
id = "guarded"
tasks = ["t1"]
faults = ["lost_reply", "crash", "provider_slow:750", "provider_refuse", "dependency_pause"]
store_services = ["guard-store"]
pause_duration_ms = 900
"#,
        )
        .unwrap();
        let list = load_scenarios_file(&p).unwrap();
        assert_eq!(list.len(), 1);
        let s = &list[0];
        assert_eq!(s.hops, vec![live::Hop { service: "guard".into(), tools: vec!["payments".into()] }]);
        assert!(s.faults);
        assert_eq!(s.classes, [FaultClass::TimeoutAfterEffect, FaultClass::CrashRestart]);
        assert_eq!(s.host_faults.provider_slow_ms, Some(750));
        assert!(s.host_faults.provider_refuse);
        assert_eq!(s.host_faults.dependency_pause, vec!["guard-store"]);
        assert_eq!(s.host_faults.pause_duration_ms, 900);

        // dependency_pause without store_services is refused clearly.
        let p2 = d.path().join("bad.toml");
        std::fs::write(
            &p2,
            r#"
[[task]]
id = "t1"
agent = "agent-1"
run = "python /app/agent.py {input}"
input = '{}'

[[scenario]]
id = "bad"
tasks = ["t1"]
faults = ["dependency_pause"]
"#,
        )
        .unwrap();
        assert!(load_scenarios_file(&p2).unwrap_err().to_string().contains("store_services"));
    }

    #[test]
    fn a_workflow_driven_past_a_wait_names_what_geometer_sent() {
        let out = r#"{"workflow":"W","status":"completed","driven":{"workflow":"RefundApprovalAgent","sent":[{"kind":"signal","name":"customer_answer","arguments":["item_opened","Yes"],"why":["question_id from what the workflow's own queries showed","answer from the workflow's own suggested answer"]}]}}"#;
        let d = driven_report(out).expect("a driven report");
        assert!(driven_report(r#"{"workflow":"W","status":"completed"}"#).is_none());
        assert!(driven_report(r#"{"driven":{"sent":[]}}"#).is_none());
        let mut acc = Acc::default();
        acc.driven.push(d);
        acc.trials
            .push(json!({"in_process": {"calls": [{"tool": "issue_refund", "fault": "lost-reply"}]}, "checks": []}));
        let w = driven_words(&acc, &["issue_refund".to_string()]);
        assert!(w.contains("`RefundApprovalAgent` stopped to wait for a person"), "{w}");
        assert!(
            w.contains("`customer_answer(\"item_opened\", \"Yes\")`")
                && w.contains("Geometer's choices, not a person's"),
            "{w}"
        );
        assert!(w.contains("`issue_refund` was called 1 time(s) (1 with its reply lost)"), "{w}");
        assert!(driven_words(&Acc::default(), &[]).is_empty());
    }

    #[test]
    fn the_flow_is_reported_with_geometers_choices_and_an_honest_verdict() {
        let mut acc = Acc::default();
        acc.flows.push(json!({"status": "approved", "final_status": "resolved", "choices": [
            {"field": "recommendRefund", "value": true, "why": "names the action the walk aims at"}]}));
        let trial = |verdict: &str, fault: &str| {
            json!({"in_process": {"calls": [{"tool": "issue_refund", "fault": fault, "outcome": "returned"}]},
                "checks": [{"rule": "candidate.in_process.issue_refund.at-most-once", "verdict": verdict}]})
        };
        acc.trials.push(trial("satisfied_on_observed_execution", "lost-reply"));
        acc.trials.push(trial("unknown", "none"));
        let w = flow_words(&acc, &["issue_refund".to_string()]);
        assert!(w.contains("approved it itself (Geometer's choice, not a person's)"), "{w}");
        assert!(w.contains("recommendRefund = true"), "{w}");
        assert!(w.contains("These business choices were Geometer's, not a model's"), "{w}");
        assert!(w.contains("`issue_refund` was called 2 time(s) (1 with its reply lost)"), "{w}");
        assert!(
            w.contains(
                "held in 1 trial(s), from the state the process itself showed (inferred; not confirmed outside it); 1 trial(s) could not be told"
            ),
            "{w}"
        );
        // A case that ended without asking for approval says what blocked the path.
        acc.flows.push(json!({"status": "blocked", "blocked": "the case ended as `escalated` and never asked for approval",
            "case": {"draft": {"recommendRefund": false, "requiresEscalation": true, "escalationReason": "low confidence"}}}));
        let w = flow_words(&acc, &[]);
        assert!(w.contains("The path was not reached: the case ended as `escalated`"), "{w}");
        assert!(w.contains("escalate true (low confidence)"), "{w}");
        assert!(flow_words(&Acc::default(), &[]).is_empty());
    }
}
