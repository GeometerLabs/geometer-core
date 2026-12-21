//! Live minimization, portable replay, fix verification and regressions
//! (plan R9 host half; architecture §11, §18.3; qualification Q28–Q30).
//!
//! The pure core is `geo_replay`; this module runs it over the live world:
//!
//! - [`LiveRunner`] implements `geo_replay::Runner` for a live finding's
//!   scenario: every run is one trial from a verified reset through
//!   [`crate::live::run_forced`] (forced alternative ids permitted in order as
//!   they are offered, the default policy for the rest). A scenario is a
//!   workload recipe with one process node per task (op
//!   `<service>:<run template>`, the task input an identity slot the shrinker
//!   never simplifies), so a recipe alone says how to start every actor.
//!   [`WorkloadRunner`] runs R5 workload recipes in their single-actor order
//!   (no decisions: a forced id is a divergence).
//! - [`shrink`] minimizes a live finding with `geo_replay::shrink` under a
//!   flake policy (every executed candidate and the original run `confirm`
//!   times with agreeing verdicts), then replays the accepted witness again
//!   from fresh resets; a result that does not confirm every time is
//!   reported as flaky and not accepted. The ShrinkReport is stored with the
//!   finding. A one-minimal claim is made only when the core established it
//!   with confirmed runs; otherwise the witness is the smallest known.
//! - [`ensure_portable`] records a `PortableReplay` with pins computed from
//!   the real plan ([`pins_of`]): the project revision, the environment plan,
//!   and a dependency map of everything outside the revision (declarations
//!   kept outside the project, each tool and model binding, pulled and base
//!   image ids, the gateway adapter build, Geometer's lockfiles), the model
//!   pin with the recorded tape, the full decision sequence and the faults.
//! - [`replay_clean_worker`] replays that recipe on a second, clean worker:
//!   a fresh Geometer home and freshly created containers built from a copy
//!   of the project at the pinned revision, with nothing but the exported
//!   bundle. The Docker daemon, its image store and build cache are the same
//!   host's (reported). The result is exact, property reproduced, repeated,
//!   diverged or incompatible when a pin changed (Q29). Replays never reach
//!   production endpoints: the tool world's endpoint policy (internal network,
//!   gateway aliases, NXDOMAIN resolver, recorded model with no upstream) is
//!   the same as for Explore and is reported.
//! - [`verify`] verifies a fix on a changed checkout (Q30): bindings are
//!   validated, the rule is re-derived on the new revision (a removed or
//!   changed rule is incompatible), the witness is replayed, and a bounded
//!   neighbourhood is searched by `geo_search::Explorer::seeded` from the
//!   replayed path, with a trial count the host chooses from the recorded
//!   offers. `geo_replay::verify` decides: reproduced, no longer reproduced
//!   with exercise evidence, inconclusive or incompatible.
//! - [`keep_regression`] stores an immutable `Regression` (rule scope plus
//!   re-execution recipe and tape) in the store and as a reviewable file
//!   under `.geometer/regressions/` (or the external declarations directory's
//!   `regressions/`), which is outside every pin. A regression may declare
//!   allowed outcomes explicitly (a fix that refuses a duplicate with 409).
//!   [`regressions`] lists them; [`run_regressions`] re-executes them.
//!
//! # Host functions for Desktop (JSON shapes)
//!
//! All return `serde_json::Value`; records are their canonical JSON.
//!
//! `shrink(home, finding, log)`:
//! ```text
//! { "finding", "rule", "rule_digest", "scenario",
//!   "accepted": bool,              // shrunk witness confirmed and kept
//!   "flaky": null | string,        // why the result was not accepted
//!   "minimality": "one_minimal" | "smallest_known", "minimality_basis": string,
//!   "original": ShrinkSize, "result": ShrinkSize,
//!   "witness": { "nodes": [id], "forced": [alternative id] },
//!   "runs", "budget", "confirm",
//!   "confirming_replays": [{ "violated", "schedule": [id], "end", "judge" }],
//!   "steps": [ShrinkStep], "report": digest (ShrinkReport artifact),
//!   "portable": digest | null, "cleanup_problems": [string] }
//! ```
//! `verify(home, finding, path, log)`:
//! ```text
//! { "finding", "regression", "regression_kept": bool, "path", "revision",
//!   "verdict": "reproduced" | "no_longer_reproduced" | "inconclusive" | "incompatible",
//!   "fix_verification": FixVerification,
//!   "replay": { "forced": [id], "schedule": [id], "end", "divergence", "rule": verdict },
//!   "neighbourhood": { "selected_by", "required", "trials_budget", "depth",
//!                      "trials": [{ "schedule": [id], "end", "rule": verdict }], "reach": SearchReach },
//!   "binding_problems": [string], "rule_on_new_revision": bool,
//!   "endpoint_policy": EndpointPolicy, "cleanup_problems": [string] }
//! ```
//! `keep_regression(home, finding)`:
//! ```text
//! { "regression", "digest", "finding", "rule", "rule_digest", "scope",
//!   "neighborhood", "requirements": [ExerciseRequirement], "file": path,
//!   "already_kept": bool }
//! ```
//! `regressions(home, root)`:
//! ```text
//! { "root", "regressions": [{ "regression", "digest", "finding", "rule", "rule_digest",
//!   "scope", "neighborhood", "file": path | null, "in_store": bool, "in_repository": bool,
//!   "last_verdict": null | verdict }] }
//! ```

use crate::decl::{Declarations, REGRESSIONS_DIR};
use crate::explore::{self, NS_DECLARATIONS, NS_FINDINGS, NS_SCHEDULES, Scenario};
use crate::home::Home;
use crate::live::{self, Actor, ForcedRun, LiveAdapter, LiveOptions};
use anyhow::{Context, Result, anyhow, bail};
use geo_contracts::*;
use geo_env::runtime::Env;
use geo_env::tools::ModelMode;
use geo_replay::replay::{Recording, ReplayRun};
use geo_replay::shrink::Baseline;
use geo_replay::{Obligation, Observed, Runner, Witness};
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub use crate::adapter_run::{AdapterReplayBundle, AdapterReplayOptions, AdapterReplayReport, replay_adapter};

pub const NS_SHRINKS: &str = "finding-shrinks";
pub const NS_PORTABLE: &str = "finding-portable";
pub const NS_PORTABLE_META: &str = "finding-portable-meta";
pub const NS_REGRESSIONS: &str = "regressions";
pub const NS_REGRESSION_META: &str = "regression-meta";
pub const NS_VERIFICATIONS: &str = "fix-verifications";
pub const NS_WORKER_REPLAYS: &str = "clean-worker-replays";
/// Slot type of a task's input: an identity the shrinker never simplifies.
pub const TASK_INPUT: &str = "entity:task-input";
/// Geometer's own lockfiles, pinned as dependencies of every replay.
const CARGO_LOCK: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock"));
const TOOLCHAINS_LOCK: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../toolchains.lock"));

use crate::canonical_json as cj;

fn id(s: &str) -> Result<Id> {
    Id::new(s).map_err(|e| anyhow!("{s}: {e}"))
}

fn hex_now() -> String {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    Digest::of(format!("{n}-{}", std::process::id()).as_bytes()).hex().to_string()
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

// ------------------------------------------------------------ scenarios

/// A live scenario as a workload recipe: one process node per task (op
/// `<service>:<run template>`), its input an identity slot whose value is the
/// task's input text verbatim (so a replay sends exactly the recorded bytes).
pub fn scenario_recipe(s: &Scenario) -> Result<WorkloadRecipe> {
    let (mut actors, mut slots, mut nodes, mut params) = (vec![], vec![], vec![], BTreeMap::new());
    for t in &s.tasks {
        actors.push(geo_workloads::actor(&t.id, None));
        let slot = format!("task/{}/input", t.id);
        slots.push(geo_workloads::slot(&slot, TASK_INPUT));
        let mut n = geo_workloads::new_node(&t.id, &t.id, Boundary::Process, &format!("{}:{}", t.agent, t.run));
        n.source = Some(WorkloadSource::Task);
        n.inputs.insert("input".into(), Binding::Slot { slot: id(&slot)? });
        nodes.push(n);
        params.insert(slot, Value::str(&t.input));
    }
    let graph = ActionGraph { id: id(&s.id)?, actors, slots, nodes };
    let problems = geo_workloads::validate(&graph);
    if !problems.is_empty() {
        bail!("scenario {}: {}", s.id, problems.join("; "));
    }
    Ok(geo_workloads::recipe(&format!("scenario.{}", s.id), graph, vec![WorkloadSource::Task], vec![], params, vec![]))
}

/// The actors a (possibly shrunk) scenario recipe starts: every node is a
/// command in its service; the input comes from the node's binding.
pub fn actors_of(r: &WorkloadRecipe) -> Result<Vec<Actor>> {
    let mut out = vec![];
    for n in &r.graph.nodes {
        let (service, run) =
            n.op.name
                .split_once(':')
                .with_context(|| format!("{}: op {} is not <service>:<command>", n.id, n.op.name))?;
        let input = match n.inputs.get("input") {
            Some(Binding::Slot { slot }) => match r.parameters.get(slot.as_str()) {
                Some(Value::Str(s)) => s.clone(),
                Some(v) => String::from_utf8_lossy(&v.encode()).into_owned(),
                None => bail!("{}: input slot {slot} has no value", n.id),
            },
            Some(Binding::Literal { value: Value::Str(s) }) => s.clone(),
            Some(Binding::Literal { value }) => String::from_utf8_lossy(&value.encode()).into_owned(),
            Some(b) => bail!("{}: unsupported input binding {b:?}", n.id),
            None => "{}".into(),
        };
        out.push(Actor {
            id: n.id.to_string(),
            service: service.to_string(),
            command: run.replace("{input}", &shell_quote(&input)),
        });
    }
    Ok(out)
}

/// The hold limit for these actors (as `geo explore`): 20 s, or two thirds
/// of the shortest declared tool client timeout.
fn hold_limit(env: &Env, actors: &[Actor]) -> Duration {
    let mut limit = Duration::from_secs(20);
    for a in actors {
        if let Some(ms) = env
            .service(&a.service)
            .and_then(|s| s.env.get("TOOL_TIMEOUT_MS"))
            .and_then(|v| v.trim().parse::<u64>().ok())
        {
            limit = limit.min(Duration::from_millis(ms * 2 / 3));
        }
    }
    limit
}

/// The live fault choices a schedule contains (one function for recordings
/// and replays, so identical schedules have identical faults).
pub fn faults_of(schedule: &[Id]) -> Vec<FaultChoice> {
    schedule
        .iter()
        .filter_map(|a| {
            let class = live::class_of_id(a.as_str())?;
            // `<actor>/<tool>.<operation>:<k>+<fault>` names the tool of the call it perturbs.
            let tool = a.as_str().split_once('/')?.1.split(['.', ':']).next()?;
            Some(FaultChoice {
                service: Id::new(tool).ok()?,
                decision: Id::new(live::fault_decision(class)).ok()?,
                choice: a.clone(),
            })
        })
        .collect()
}

// ------------------------------------------------------------ findings

/// A live finding and everything needed to run it again.
pub struct FindingCtx {
    pub finding: Finding,
    pub rule: RuleVersion,
    pub root: PathBuf,
    pub decl: Declarations,
    pub scenario: Scenario,
    /// The permitted schedule of the finding's trial.
    pub schedule: Vec<Id>,
}

pub fn load(home: &Home, finding: &str) -> Result<FindingCtx> {
    let store = &home.store;
    let f = Finding::decode(&store.get_kv(NS_FINDINGS, finding)?.with_context(|| format!("no finding {finding}"))?)?;
    let rule = RuleVersion::decode(&store.get_kv("finding-rules", finding)?.context("finding rule missing")?)?;
    let root = PathBuf::from(String::from_utf8(
        store.get_kv("campaign-roots", f.campaign.as_str())?.context("campaign root missing")?,
    )?);
    let decl_dir = store.get_kv(NS_DECLARATIONS, f.campaign.as_str())?.map(String::from_utf8).transpose()?;
    let decl = Declarations::resolve(&root, decl_dir.as_deref().map(Path::new))?;
    let sj: J = match store.get_kv(NS_SCHEDULES, finding)? {
        Some(b) => serde_json::from_slice(&b)?,
        None => bail!(
            "{finding} was recorded before live search (one-shot faults, no schedule): shrinking, portable replay and fix verification need a live finding (geo explore)"
        ),
    };
    let sid = sj["scenario"].as_str().unwrap_or_default().to_string();
    let scenario = explore::load_scenarios_file(&decl.file("tasks.toml"))?
        .into_iter()
        .find(|s| s.id == sid)
        .with_context(|| format!("scenario {sid} is no longer declared"))?;
    let schedule = sj["schedule"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|x| x.as_str().and_then(|x| Id::new(x).ok()))
        .collect();
    Ok(FindingCtx { finding: f, rule, root, decl, scenario, schedule })
}

// ------------------------------------------------------------ pins

/// The project revision a replay pins: the snapshot digest without kept
/// regressions (`.geometer/regressions/`), which never change what runs.
pub fn revision_of(root: &Path) -> Result<Digest> {
    let files: Vec<PathBuf> = geo_discover::snapshot_files(root)?
        .into_iter()
        .filter(|f| !f.starts_with(Path::new(".geometer").join(REGRESSIONS_DIR)))
        .collect();
    Ok(geo_discover::snapshot_revision(root, &files)?.digest)
}

/// Every file under `dir` (relative, sorted as a snapshot sorts): the
/// revision of a clean copy is computed over exactly what was copied.
fn all_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)?.flatten() {
            let p = e.path();
            let ft = e.file_type()?;
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() {
                out.push(p.strip_prefix(dir)?.to_path_buf());
            }
        }
    }
    out.sort();
    Ok(out)
}

fn file_name(p: &str) -> String {
    p.rsplit(['/', ':']).next().unwrap_or(p).to_string()
}

/// The environment plan a replay pins: services as planned (images,
/// builds, commands, environment, copies, health checks, reset methods) and
/// secret references, independent of where the project was checked out.
/// Tool and model bindings are pinned one by one as dependencies.
pub fn environment_pin(spec: &EnvironmentSpec, revision: &Digest) -> Digest {
    Digest::of(environment_projection(spec, revision).to_string().as_bytes())
}

/// What [`environment_pin`] digests.
pub fn environment_projection(spec: &EnvironmentSpec, revision: &Digest) -> J {
    let services: Vec<J> = spec
        .services
        .iter()
        .map(|s| {
            json!({"id": s.id.as_str(), "kind": s.kind.as_str(), "recipe": s.recipe.as_ref().map(|r| r.as_str()),
                "image": s.image, "version": s.version, "build_context": s.build_context,
                "build_dockerfile": s.build_dockerfile.as_deref().map(file_name), "build_target": s.build_target,
                "env": s.env, "command": s.command, "entrypoint": s.entrypoint, "aliases": s.aliases,
                "depends_on": s.depends_on.iter().map(|d| d.as_str()).collect::<Vec<_>>(),
                "copies": s.copies.iter().map(|c| json!([c.source, c.target])).collect::<Vec<_>>(),
                "healthcheck": s.healthcheck, "reset": s.reset.as_str()})
        })
        .collect();
    // Secret references by id, origin and the location inside their file
    // (never the absolute path of a checkout).
    let secrets: Vec<J> = spec
        .secrets
        .iter()
        .map(|x| {
            let mut j = cj(x);
            if let Some(l) = j["location"].as_str() {
                let (file, at) = l.split_once(": ").unwrap_or((l, ""));
                j["location"] = json!(format!("{}: {at}", file_name(file)));
            }
            j
        })
        .collect();
    json!({"revision": revision.as_str(), "source": file_name(&spec.source), "services": services, "secrets": secrets})
}

fn image_id(reference: &str) -> Option<Digest> {
    let out = geo_env::runtime::dk(&["image", "inspect", "-f", "{{.Id}}", reference]).ok()?;
    Digest::parse(out.trim())
}

fn tagged(image: &str) -> String {
    let last = image.rsplit('/').next().unwrap_or(image);
    if last.contains(':') || image.contains('@') { image.to_string() } else { format!("{image}:latest") }
}

/// Pins of a running environment: (revision, environment plan, config) and
/// the dependency map. Built application images are not pinned (they derive
/// from the revision and their base images, which are).
pub fn pins_of(
    env: &Env,
    revision: &Digest,
    decl: &Declarations,
    config: BTreeMap<String, String>,
) -> (WorkloadPins, BTreeMap<String, Digest>) {
    let pins =
        WorkloadPins { revision: revision.clone(), environment: Some(environment_pin(&env.spec, revision)), config };
    let mut deps = BTreeMap::new();
    if decl.external
        && let Some(d) = Digest::parse(&decl.digest())
    {
        deps.insert("declarations".to_string(), d);
    }
    for t in &env.spec.tools {
        deps.insert(format!("tool:{}", t.tool), Digest::of(&t.encode()));
    }
    for m in &env.spec.models {
        deps.insert(format!("model:{}", m.id), Digest::of(&m.encode()));
    }
    deps.insert("adapter:geo-gateway".into(), geo_env::gateway::binary_digest());
    deps.insert("geometer:Cargo.lock".into(), Digest::of(CARGO_LOCK));
    deps.insert("geometer:toolchains.lock".into(), Digest::of(TOOLCHAINS_LOCK));
    // Pulled images: the resolver, backing services and build bases.
    let mut refs: BTreeSet<String> = BTreeSet::new();
    let (repo, tag) = geo_env::runtime::RESOLVER_IMAGE;
    refs.insert(format!("{repo}:{tag}"));
    for s in &env.spec.services {
        if s.kind == ServiceKind::Application {
            let ctx = PathBuf::from(&env.state.snapshot_dir).join(s.build_context.as_deref().unwrap_or("."));
            let df = match s.build_dockerfile.as_deref() {
                Some(d) if Path::new(d).is_absolute() => PathBuf::from(d),
                Some(d) => ctx.join(d),
                None => ctx.join("Dockerfile"),
            };
            refs.extend(geo_env::runtime::dockerfile_bases(&std::fs::read_to_string(df).unwrap_or_default()));
        } else if !s.image.is_empty() {
            refs.insert(tagged(&s.image));
        }
    }
    for r in refs {
        match image_id(&r) {
            Some(d) => deps.insert(format!("image:{r}"), d),
            // Not inspectable: a value unique to this environment, so a pin
            // that could not be read never matches anything.
            None => deps
                .insert(format!("image:{r}"), Digest::of(format!("unresolved:{r}:{}", env.state.instance).as_bytes())),
        };
    }
    (pins, deps)
}

/// The application model a trial used: the stand-in named by the binding,
/// versioned by the gateway build that carries it, and the recorded tape.
pub fn model_pin(env: &Env, tape: Option<&str>) -> Option<ModelPin> {
    let m = env.spec.models.first()?;
    Some(ModelPin {
        binding: m.id.clone(),
        model: format!("stand-in:{}", m.stand_in),
        revision: Some(format!("geo-gateway@{}", &geo_env::gateway::binary_digest().hex()[..16])),
        tape: tape.map(|t| Digest::of(t.as_bytes())),
    })
}

// ------------------------------------------------------------ runners

/// What one live run left beyond `Observed`.
#[derive(Debug, Clone, Default)]
pub struct RunInfo {
    pub forced: Option<ForcedRun>,
    pub tape: Option<String>,
    pub reset_verified: bool,
    pub generation: u64,
    pub tape_unmatched: u32,
    pub tape_unused: u32,
    pub effects: usize,
    /// The provider-recorded effects of the run (model-upgrade branch comparison).
    pub receipts: Vec<EffectReceipt>,
    pub outputs: Vec<J>,
    /// The run's observations in order (tool calls with their arguments and outcomes; the
    /// stability check reads attempts apart from confirmed effects, R19a).
    pub observations: Vec<Observation>,
    /// The approvals the tools' approval authority had issued (`None`: they could not be read).
    pub approvals: Option<Vec<Approval>>,
}

/// `geo_replay::Runner` over a live controlled environment (see the module
/// documentation). `Runner::node_of` works unchanged: alternative ids are
/// `<actor>/<tool>.<operation>:<k>`, and actors are the recipe's nodes.
pub struct LiveRunner<'e> {
    env: &'e mut Env,
    rules: Vec<RuleVersion>,
    log: &'e dyn Fn(&str),
    session: Id,
    n: u64,
    /// Recorded tape lines provisioned for replay (to count unused answers).
    tape_lines: Option<u32>,
    /// Offer lost-reply faults (the scenario's `faults`).
    pub faults: bool,
    /// The latest run's details.
    pub last: RunInfo,
    /// Every run: schedule, end and the target rule's verdict.
    pub history: Vec<J>,
    pub target: Option<Digest>,
}

impl<'e> LiveRunner<'e> {
    pub fn new(env: &'e mut Env, rules: Vec<RuleVersion>, session: &str, log: &'e dyn Fn(&str)) -> Result<Self> {
        let tape_lines = match &env.opts.model_mode {
            ModelMode::Replay(t) => Some(t.lines().filter(|l| !l.trim().is_empty()).count() as u32),
            ModelMode::Record => None,
        };
        Ok(LiveRunner {
            env,
            rules,
            log,
            session: id(session)?,
            n: 0,
            tape_lines,
            faults: true,
            last: RunInfo::default(),
            history: vec![],
            target: None,
        })
    }

    pub fn env(&self) -> &Env {
        self.env
    }

    pub fn rules(&self) -> &[RuleVersion] {
        &self.rules
    }
}

/// Count model requests the recorded tape could not answer and recorded
/// answers left unused, from the model gateway's observations.
fn tape_use(env: &Env, obs: &[Observation], recorded: Option<u32>) -> (u32, u32) {
    let Some(m) = env.spec.models.first() else { return (0, 0) };
    let prefix = format!("{}.", m.id);
    let unmatched = obs.iter().filter(|o| o.op.name == format!("{}.divergence", m.id)).count() as u32;
    let answered = obs
        .iter()
        .filter(|o| {
            !o.observer
                && o.op.name.starts_with(&prefix)
                && !o.op.name.ends_with(".divergence")
                && o.phase == Phase::Completed
        })
        .count() as u32;
    (unmatched, recorded.map_or(0, |r| r.saturating_sub(answered)))
}

impl Runner for LiveRunner<'_> {
    fn run(&mut self, w: &Witness) -> Result<Observed, String> {
        let actors = actors_of(&w.recipe).map_err(|e| format!("{e:#}"))?;
        let opts = LiveOptions { hold_limit: hold_limit(self.env, &actors), faults: self.faults, ..Default::default() };
        self.n += 1;
        let trial = Id::new(format!("r{}", self.n)).unwrap();
        let (log, rules, recorded) = (self.log, self.rules.clone(), self.tape_lines);
        let mut a = LiveAdapter::new(self.env, actors, opts, &rules, log).map_err(|e| format!("{e:#}"))?;
        let r = live::run_forced(&mut a, &self.session, &trial, &w.forced, w.forced.len() + 32);
        if r.end.starts_with("reset:") {
            return Err(r.end);
        }
        let ev = a.evidence().map_err(|e| format!("{e:#}"))?;
        let o = live::observed(&a, &r, &ev, &rules);
        let reset_verified = a.receipt.as_ref().is_some_and(|x| x.complete);
        let (tape_unmatched, tape_unused) = tape_use(a.env(), &ev.observations, recorded);
        self.last = RunInfo {
            forced: Some(r.clone()),
            tape: ev.tape.clone(),
            reset_verified,
            generation: ev.generation,
            tape_unmatched,
            tape_unused,
            effects: ev.receipts.len(),
            receipts: ev.receipts.clone(),
            observations: ev.observations.clone(),
            approvals: Some(ev.approvals.clone()),
            outputs: ev
                .outputs
                .iter()
                .map(|o| json!({"actor": o.actor, "exit": o.exit, "stdout": o.stdout.chars().take(600).collect::<String>()}))
                .collect(),
        };
        let verdict = self.target.as_ref().and_then(|d| o.check(d)).map_or("not evaluated", |c| c.verdict.as_str());
        (self.log)(&format!(
            "  run {}: {} forced, schedule [{}], {}; target {verdict}",
            self.n,
            w.forced.len(),
            o.schedule.iter().map(|x| x.as_str()).collect::<Vec<_>>().join(", "),
            r.end
        ));
        self.history.push(json!({"run": self.n, "nodes": w.recipe.graph.nodes.len(), "forced": w.forced.len(),
            "schedule": o.schedule.iter().map(|x| x.as_str()).collect::<Vec<_>>(), "end": r.end,
            "divergence": o.divergence, "complete": o.complete, "target": verdict, "generation": ev.generation}));
        Ok(o)
    }
}

/// `geo_replay::Runner` over R5 workload recipes: each run resets the
/// environment (verified), runs the recipe in its dependency-wave order
/// (`crate::workload::run_recipe`; HTTP nodes of a wave leave the driver
/// together, process nodes one at a time) and evaluates the rules. Workload
/// runs have no schedule control: a forced decision is a divergence.
pub struct WorkloadRunner<'e> {
    pub env: &'e mut Env,
    pub cx: crate::workload::RunContext<'e>,
    pub n: u64,
    pub owner: String,
}

impl Runner for WorkloadRunner<'_> {
    fn run(&mut self, w: &Witness) -> Result<Observed, String> {
        let rc = self.env.reset(&Default::default(), self.cx.log).map_err(|e| format!("{e:#}"))?;
        if !rc.complete {
            return Err(format!("reset generation {} incomplete", rc.generation));
        }
        self.env.permit_trial().map_err(|e| format!("{e:#}"))?;
        self.n += 1;
        let trial = format!("{}-g{}", self.owner, self.env.state.generation);
        let rep = crate::workload::run_recipe(self.env, &w.recipe, &self.cx, &trial).map_err(|e| format!("{e:#}"))?;
        let checks = rep["checks"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .zip(self.cx.rules)
            .filter_map(|(c, r)| {
                CheckResult::decode(c.to_string().as_bytes())
                    .ok()
                    .map(|result| geo_replay::Checked { digest: r.digest.clone(), result })
            })
            .collect();
        let outcomes = rep["outcomes"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|o| NodeOutcome::decode(o.to_string().as_bytes()).ok())
            .collect();
        Ok(Observed {
            checks,
            outcomes,
            schedule: vec![],
            divergence: w.forced.first().map(|f| format!("{f}: workload runs have no schedule control")),
            complete: rep["complete_evidence"] == true,
        })
    }
}

// ------------------------------------------------------------ shrink

pub struct ShrinkOptions {
    /// Candidate runs allowed (each confirmation run counts).
    pub budget: u32,
    pub rounds: u32,
    /// Runs per candidate (and of the original) whose verdicts must agree.
    pub confirm: u32,
    /// Replays of the accepted witness after shrinking, each from a fresh
    /// reset; all must show the obligation.
    pub final_replays: u32,
}

impl Default for ShrinkOptions {
    fn default() -> Self {
        ShrinkOptions { budget: 60, rounds: 3, confirm: 2, final_replays: 2 }
    }
}

fn rules_for(
    home: &Home,
    root: &Path,
    decl: &Declarations,
    env: &Env,
    target: &RuleVersion,
) -> Result<Vec<RuleVersion>> {
    let mut rules = crate::rules::explore_rules_with(home, root, &env.spec, &decl.file("rules.toml"))?;
    if !rules.iter().any(|r| r.digest == target.digest) {
        rules.push(target.clone());
    }
    Ok(rules)
}

fn controlled_sources(p_faults: bool) -> Vec<ControlSource> {
    let mut c = vec![ControlSource::Reset, ControlSource::Inputs, ControlSource::Schedule];
    if p_faults {
        c.push(ControlSource::Faults);
    }
    c.extend([ControlSource::Model, ControlSource::Tools]);
    c
}

/// Replay configuration pinned with a scenario: its id and whether lost
/// replies are offered.
fn scenario_config(scenario: &str, faults: bool) -> BTreeMap<String, String> {
    BTreeMap::from([("scenario".to_string(), scenario.to_string()), ("faults".to_string(), faults.to_string())])
}

fn faults_in(p: &PortableReplay) -> bool {
    p.pins.config.get("faults").is_none_or(|f| f != "false")
}

/// Record a portable replay from a run: pins from the running environment,
/// the run's decisions, faults and outcomes, the tape it recorded.
#[allow(clippy::too_many_arguments)]
fn record_portable(
    home: &Home,
    ctx: &FindingCtx,
    env: &Env,
    witness: &Witness,
    o: &Observed,
    info: &RunInfo,
    source: &str,
) -> Result<(PortableReplay, J)> {
    let revision = revision_of(&ctx.root)?;
    let config = scenario_config(&ctx.scenario.id, ctx.scenario.faults);
    let (pins, dependencies) = pins_of(env, &revision, &ctx.decl, config);
    let faults = faults_of(&o.schedule);
    let tape = info.tape.clone().unwrap_or_default();
    let rec = Recording {
        rule: ctx.rule.id.clone(),
        rule_digest: ctx.rule.digest.clone(),
        finding: Some(ctx.finding.id.clone()),
        pins,
        dependencies,
        witness: witness.clone(),
        seed: ctx.scenario.id.clone(),
        observed: o.clone(),
        faults: faults.clone(),
        model: model_pin(env, info.tape.as_deref()),
        controlled: controlled_sources(!faults.is_empty()),
    };
    let p = geo_replay::replay::portable(rec, ReplayCriterion::Exact)
        .map_err(|e| anyhow!("the recording cannot be made portable: {}", e.join("; ")))?;
    let tape_d = home.store.publish(tape.as_bytes(), "model_tape")?;
    let offers: Vec<J> = info.forced.as_ref().map(|f| f.decisions.iter().map(cj).collect()).unwrap_or_default();
    let meta = json!({"finding": ctx.finding.id.as_str(), "source": source, "scenario": ctx.scenario.id,
        "root": ctx.root.to_string_lossy(), "declarations": ctx.decl.external.then(|| ctx.decl.dir.to_string_lossy()),
        "tape": tape_d.as_str(), "offers": offers, "digest": geo_replay::replay::digest(&p).as_str(),
        "forced": witness.forced.iter().map(|x| x.as_str()).collect::<Vec<_>>()});
    home.store.put_kv(NS_PORTABLE, ctx.finding.id.as_str(), &p.encode())?;
    home.store.put_kv(NS_PORTABLE_META, ctx.finding.id.as_str(), &serde_json::to_vec(&meta)?)?;
    Ok((p, meta))
}

fn provision(
    home: &Home,
    root: &Path,
    decl: &Declarations,
    owner: &str,
    mode: ModelMode,
    log: &dyn Fn(&str),
) -> Result<Env> {
    Ok(explore::provision(home, &root.canonicalize()?, decl, owner, mode, true, log)?.0)
}

/// Minimize a live finding (see the module documentation for the policy and
/// the JSON shape).
pub fn shrink(home: &Home, finding: &str, log: &dyn Fn(&str)) -> Result<J> {
    shrink_with(home, finding, &ShrinkOptions::default(), log)
}

pub fn shrink_with(home: &Home, finding: &str, opts: &ShrinkOptions, log: &dyn Fn(&str)) -> Result<J> {
    let r = shrink_with_inner(home, finding, opts, log)?;
    // R16: the result is recorded in the evidence ledger, automatically and best effort.
    crate::prove::note_result(home, "ShrinkResult", finding, &r);
    Ok(r)
}

fn shrink_with_inner(home: &Home, finding: &str, opts: &ShrinkOptions, log: &dyn Fn(&str)) -> Result<J> {
    let ctx = load(home, finding)?;
    let owner = format!("shrink-{}", &hex_now()[..10]);
    let mut env = provision(home, &ctx.root, &ctx.decl, &owner, ModelMode::Record, log)?;
    let res = shrink_in(home, &ctx, &mut env, opts, &owner, log);
    let problems = env.teardown(true);
    let mut j = res?;
    j["cleanup_problems"] = json!(problems);
    home.store.put_kv(NS_SHRINKS, finding, &serde_json::to_vec(&j)?)?;
    Ok(j)
}

fn size_j(s: &ShrinkSize) -> J {
    cj(s)
}

fn shrink_in(
    home: &Home,
    ctx: &FindingCtx,
    env: &mut Env,
    opts: &ShrinkOptions,
    owner: &str,
    log: &dyn Fn(&str),
) -> Result<J> {
    let rules = rules_for(home, &ctx.root, &ctx.decl, env, &ctx.rule)?;
    let target = Obligation::of(&ctx.rule);
    let original = Witness { recipe: scenario_recipe(&ctx.scenario)?, forced: ctx.schedule.clone() };
    let cfg = geo_replay::shrink::Config { budget: opts.budget, rounds: opts.rounds, confirm: opts.confirm.max(1) };
    let mut runner = LiveRunner::new(env, rules, owner, log)?;
    runner.target = Some(ctx.rule.digest.clone());
    runner.faults = ctx.scenario.faults;
    log(&format!(
        "shrinking {} ({} nodes, {} forced decisions); each candidate runs {} time(s) from reset",
        ctx.finding.id,
        original.recipe.graph.nodes.len(),
        original.forced.len(),
        cfg.confirm
    ));
    let base = json!({"finding": ctx.finding.id.as_str(), "rule": ctx.rule.id.as_str(),
        "rule_digest": ctx.rule.digest.as_str(), "scenario": ctx.scenario.id, "confirm": cfg.confirm,
        "budget": cfg.budget});
    let s = match geo_replay::shrink::shrink(&target, original.clone(), &mut runner, &cfg) {
        Ok(s) => s,
        Err(e) => {
            let mut j = base;
            j["accepted"] = json!(false);
            j["error"] = json!(e.to_string());
            j["flaky"] = json!(
                matches!(&e, geo_replay::shrink::ShrinkError::NotReproduced(d) if d.starts_with("flaky"))
                    .then(|| e.to_string())
            );
            j["history"] = json!(runner.history);
            return Ok(j);
        }
    };
    // Confirming replays of the accepted witness from fresh resets.
    let judge_base = Baseline::of(&s.witness, &s.observed);
    let mut confirming = vec![];
    let mut flaky = None;
    let mut last: Option<(Observed, RunInfo)> = None;
    for i in 0..opts.final_replays.max(1) {
        match runner.run(&s.witness) {
            Ok(o) => {
                let verdict = geo_replay::shrink::judge(&target, &judge_base, &s.witness, &o);
                confirming.push(json!({"violated": o.violated(&target.digest), "schedule": o.schedule.iter().map(|x| x.as_str()).collect::<Vec<_>>(),
                    "end": runner.last.forced.as_ref().map(|f| f.end.clone()), "judge": match &verdict { Ok(d) => d.clone(), Err((r, d)) => format!("{}: {d}", r.as_str()) }}));
                if let Err((r, d)) = verdict {
                    flaky.get_or_insert(format!("confirming replay {} refused as {} ({d})", i + 1, r.as_str()));
                } else {
                    last = Some((o, runner.last.clone()));
                }
            }
            Err(e) => {
                flaky.get_or_insert(format!("confirming replay {} could not run: {e}", i + 1));
            }
        }
    }
    let accepted = flaky.is_none();
    let r = &s.report;
    let basis = match (r.minimality, accepted) {
        (Minimality::OneMinimal, true) => format!(
            "one_minimal within the kinds tried: in the last round every single node removal and forced-decision release ran {} time(s) from reset with agreeing refusals (task inputs are identities and are not shrunk); not a global minimum",
            cfg.confirm
        ),
        _ => format!(
            "smallest known: {}",
            r.exhausted.clone().unwrap_or_else(|| "minimality was not established".into())
        ),
    };
    let report_d = home.store.publish(&r.encode(), "shrink_report")?;
    let mut portable = J::Null;
    if let (true, Some((o, info))) = (accepted, &last) {
        let w = Witness { recipe: s.witness.recipe.clone(), forced: s.witness.forced.clone() };
        let (p, _) = record_portable(home, ctx, runner.env(), &w, o, info, "shrunk")?;
        portable = json!(geo_replay::replay::digest(&p).as_str());
    }
    let mut j = base;
    j["accepted"] = json!(accepted);
    j["flaky"] = json!(flaky);
    j["minimality"] = json!(if accepted { r.minimality.as_str() } else { Minimality::SmallestKnown.as_str() });
    j["minimality_basis"] = json!(basis);
    j["original"] = size_j(&r.original);
    j["result"] = size_j(&r.result);
    j["witness"] = json!({"nodes": s.witness.recipe.graph.nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
        "forced": s.witness.forced.iter().map(|x| x.as_str()).collect::<Vec<_>>()});
    j["runs"] = json!(r.runs + confirming.len() as u32);
    j["confirming_replays"] = json!(confirming);
    j["steps"] = json!(r.steps.iter().map(cj).collect::<Vec<_>>());
    j["report"] = json!(report_d.as_str());
    j["shrink_report"] = cj(r);
    j["portable"] = portable;
    j["history"] = json!(runner.history);
    Ok(j)
}

// ------------------------------------------------------------ portable replay

/// There is no recording of the problem from before the code changed, so a fix cannot be compared
/// against anything. A typed outcome, not a failure: the app shows it in plain words.
#[derive(Debug)]
pub struct NoBaseline;

impl NoBaseline {
    pub const WHAT: &'static str =
        "Your code changed before Geometer saved a recording of this problem, so it can't compare.";
    pub const NEXT: &'static str = "Run the check again to see whether the problem still happens.";
}

impl std::fmt::Display for NoBaseline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", Self::WHAT, Self::NEXT)
    }
}

impl std::error::Error for NoBaseline {}

/// The finding's portable replay: the stored one (from `geo shrink`, of the
/// shrunk witness, or recorded when the check confirmed the finding), or a new
/// recording of the finding's own schedule (run twice from reset; both runs
/// must violate the rule). A recording that fails on code that is no longer
/// the code the finding was found on is [`NoBaseline`]. While the check that
/// found the problem is still saving its recording, this waits for it.
pub fn ensure_portable(home: &Home, finding: &str, log: &dyn Fn(&str)) -> Result<(PortableReplay, J)> {
    let stored = || -> Result<Option<(PortableReplay, J)>> {
        Ok(match (home.store.get_kv(NS_PORTABLE, finding)?, home.store.get_kv(NS_PORTABLE_META, finding)?) {
            (Some(p), Some(m)) => Some((PortableReplay::decode(&p)?, serde_json::from_slice(&m)?)),
            _ => None,
        })
    };
    if let Some(r) = stored()? {
        return Ok(r);
    }
    if baseline_pending(home, finding) {
        log("waiting for the replay of this problem to finish saving");
        let until = Instant::now() + BASELINE_WAIT;
        while baseline_pending(home, finding) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(500));
        }
        if let Some(r) = stored()? {
            return Ok(r);
        }
    }
    let ctx = load(home, finding)?;
    let owner = format!("record-{}", &hex_now()[..10]);
    let mut env = provision(home, &ctx.root, &ctx.decl, &owner, ModelMode::Record, log)?;
    let res = record_original(home, &ctx, &mut env, &owner, log);
    let problems = env.teardown(true);
    if !problems.is_empty() {
        log(&format!("cleanup problems: {problems:?}"));
    }
    res.map_err(|e| no_baseline_if_changed(&ctx, e))
}

/// A recording that failed after the code changed is the typed [`NoBaseline`] outcome.
fn no_baseline_if_changed(ctx: &FindingCtx, e: anyhow::Error) -> anyhow::Error {
    let changed = geo_discover::discover(&ctx.root, &Default::default())
        .is_ok_and(|g| g.revision.digest != ctx.finding.replay.revision);
    if changed { anyhow::Error::new(NoBaseline).context(format!("{e:#}")) } else { e }
}

/// Record the finding's portable replay in an environment already up, while the code is as it was when
/// the check found the problem.
fn record_original(
    home: &Home,
    ctx: &FindingCtx,
    env: &mut Env,
    owner: &str,
    log: &dyn Fn(&str),
) -> Result<(PortableReplay, J)> {
    let rules = rules_for(home, &ctx.root, &ctx.decl, env, &ctx.rule)?;
    let w = Witness { recipe: scenario_recipe(&ctx.scenario)?, forced: ctx.schedule.clone() };
    let mut runner = LiveRunner::new(env, rules, owner, log)?;
    runner.target = Some(ctx.rule.digest.clone());
    runner.faults = ctx.scenario.faults;
    let first = runner.run(&w).map_err(|e| anyhow!(e))?;
    let base = Baseline::of(&w, &first);
    let o = runner.run(&w).map_err(|e| anyhow!(e))?;
    if !first.violated(&ctx.rule.digest) {
        bail!("the finding's schedule did not violate {} when recorded again", ctx.rule.id);
    }
    if let Err((r, d)) = geo_replay::shrink::judge(&Obligation::of(&ctx.rule), &base, &w, &o) {
        bail!("the finding's schedule is flaky: the second recording run was refused as {} ({d})", r.as_str());
    }
    let info = runner.last.clone();
    record_portable(home, ctx, runner.env(), &w, &o, &info, "original")
}

const NS_BASELINE_PENDING: &str = "baseline-pending";
/// How long "Check my fix" waits for a recording that is still being saved.
const BASELINE_WAIT: Duration = Duration::from_secs(8 * 60);
/// A pending marker older than this is stale (its process died). A worker still saving recordings this long after its
/// result gives up and removes what it started (A2), and `geo gc` stops one that did not (A3).
pub const BASELINE_STALE_MS: u64 = 15 * 60_000;

/// The least free space the replay-saving tail goes on with, whatever `GEO_MIN_FREE_BYTES` says.
const TAIL_MIN_FREE: u64 = 64 << 20;

/// Why the recordings cannot be saved now (A2, D69): the home folder is gone, its disk is full, or Docker does not
/// answer. `None` when they can.
pub fn tail_blocker(home_dir: &Path, ask_docker: bool) -> Option<String> {
    if !home_dir.exists() {
        return Some("Geometer's records folder is gone".into());
    }
    if crate::app::disk::available_bytes(home_dir).is_some_and(|f| f < TAIL_MIN_FREE) {
        return Some("the disk is full".into());
    }
    if ask_docker && let Err(e) = crate::docker::preflight() {
        return Some(format!("Docker is not available: {e}"));
    }
    None
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Whether a process is still saving this finding's recording.
fn baseline_pending(home: &Home, finding: &str) -> bool {
    let Some(m) = home.store.get_kv(NS_BASELINE_PENDING, finding).ok().flatten() else { return false };
    let m: J = serde_json::from_slice(&m).unwrap_or(J::Null);
    let fresh = now_ms().saturating_sub(m["at_ms"].as_u64().unwrap_or(0)) < BASELINE_STALE_MS;
    let alive = m["pid"].as_u64().is_some_and(|p| crate::app::jobs::pid_alive(p as u32));
    fresh && alive
}

/// The findings of a check whose recordings are still to be saved: a mark is left so "Check my fix"
/// and "Keep this check" wait for them. Call before the check reports its result.
pub fn mark_baselines_pending(home: &Home, findings: &[String]) {
    let m = json!({"pid": std::process::id(), "at_ms": now_ms()});
    for f in findings.iter().take(MAX_BASELINES_PER_CHECK) {
        let _ = home.store.put_kv(NS_BASELINE_PENDING, f, m.to_string().as_bytes());
    }
}

/// Drop the pending marks of findings whose recordings will not be saved now, so nothing waits for them.
pub fn clear_baselines_pending(home: &Home, findings: &[String]) {
    for f in findings {
        let _ = home.store.delete_kv(NS_BASELINE_PENDING, f);
    }
}

/// How many confirmed problems of one check get their baseline recorded straight away (each costs two
/// extra runs); the others are recorded when needed, as before.
pub const MAX_BASELINES_PER_CHECK: usize = 3;

/// After a check confirmed problems: record each one's portable replay while the code is unchanged, so
/// a fix made in place can later be compared with it. One environment serves every problem of the
/// check. Best effort: a failure is logged and never fails the check. Clears the pending marks.
pub fn record_baselines(home: &Home, findings: &[String], log: &dyn Fn(&str)) {
    let todo: Vec<&String> = findings
        .iter()
        .take(MAX_BASELINES_PER_CHECK)
        .filter(|f| home.store.get_kv(NS_PORTABLE, f).ok().flatten().is_none())
        .collect();
    let ctxs: Vec<FindingCtx> = todo
        .iter()
        .filter_map(|f| match load(home, f) {
            Ok(c) => Some(c),
            Err(e) => {
                log(&format!("baseline of {f} not saved (the check is not affected): {e:#}"));
                None
            }
        })
        .collect();
    let blocked = ctxs.first().and_then(|_| tail_blocker(&home.dir, true));
    if let Some(why) = &blocked {
        log(&format!(
            "replays not saved, because {why}; nothing was started (\"Check my fix\" records one when needed)"
        ));
    }
    if let Some(first) = ctxs.first().filter(|_| blocked.is_none()) {
        let owner = format!("record-{}", &hex_now()[..10]);
        match provision(home, &first.root, &first.decl, &owner, ModelMode::Record, log) {
            Ok(mut env) => {
                for ctx in ctxs.iter().filter(|c| c.root == first.root && c.decl.dir == first.decl.dir) {
                    let id = ctx.finding.id.as_str();
                    // Give up rather than hang on a full disk or a Docker that went away; the environment is torn
                    // down below either way.
                    if let Some(why) = tail_blocker(&home.dir, true) {
                        log(&format!("stopped saving replays, because {why}; removing what was started"));
                        break;
                    }
                    match record_original(home, ctx, &mut env, &owner, log) {
                        Ok(_) => log(&format!("baseline of {id} saved")),
                        Err(e) => log(&format!("baseline of {id} not saved (the check is not affected): {e:#}")),
                    }
                }
                let problems = env.teardown(true);
                if !problems.is_empty() {
                    log(&format!("cleanup problems: {problems:?}"));
                }
            }
            Err(e) => log(&format!("baselines not saved (the check is not affected): {e:#}")),
        }
    }
    for f in findings {
        let _ = home.store.delete_kv(NS_BASELINE_PENDING, f);
    }
}

/// Save the finding's recording if it has none, none is being saved and the code is still as the
/// finding was found on (Replay does this, so a replay before the fix also leaves a baseline).
pub fn save_baseline_if_unchanged(home: &Home, finding: &str, log: &dyn Fn(&str)) {
    if home.store.get_kv(NS_PORTABLE, finding).ok().flatten().is_some() || baseline_pending(home, finding) {
        return;
    }
    let unchanged = load(home, finding).ok().is_some_and(|ctx| {
        geo_discover::discover(&ctx.root, &Default::default())
            .is_ok_and(|g| g.revision.digest == ctx.finding.replay.revision)
    });
    if unchanged {
        record_baselines(home, &[finding.to_string()], log);
    }
}

/// Write a self-contained bundle for a second worker: the portable recipe,
/// the recorded tape, a copy of the project's snapshot files (the pinned
/// revision) and of external declarations (without kept regressions).
pub fn export_bundle(home: &Home, finding: &str, dest: &Path, log: &dyn Fn(&str)) -> Result<J> {
    let (p, meta) = ensure_portable(home, finding, log)?;
    let ctx = load(home, finding)?;
    std::fs::create_dir_all(dest)?;
    std::fs::write(dest.join("portable.json"), p.encode())?;
    let tape = match meta["tape"].as_str().and_then(Digest::parse) {
        Some(d) => home.store.read(&d)?,
        None => vec![],
    };
    std::fs::write(dest.join("tape.jsonl"), &tape)?;
    let files: Vec<PathBuf> = geo_discover::snapshot_files(&ctx.root)?
        .into_iter()
        .filter(|f| !f.starts_with(Path::new(".geometer").join(REGRESSIONS_DIR)))
        .collect();
    geo_env::runtime::export_snapshot(&ctx.root, &files, &dest.join("project"))?;
    if ctx.decl.external {
        let files: Vec<PathBuf> =
            all_files(&ctx.decl.dir)?.into_iter().filter(|f| !f.starts_with(REGRESSIONS_DIR)).collect();
        geo_env::runtime::export_snapshot(&ctx.decl.dir, &files, &dest.join("declarations"))?;
    }
    let b = json!({"finding": finding, "recipe": geo_replay::replay::digest(&p).as_str(),
        "external_declarations": ctx.decl.external, "project_files": files_len(&dest.join("project"))?});
    std::fs::write(dest.join("bundle.json"), serde_json::to_vec_pretty(&b)?)?;
    Ok(b)
}

fn files_len(d: &Path) -> Result<usize> {
    Ok(all_files(d)?.len())
}

/// Replay a bundle on a clean worker: a fresh Geometer home (its own store,
/// secret vault and pull ledger) and freshly created containers built from
/// the bundle's project copy. Nothing is read from the original host's store.
pub fn worker_replay(bundle: &Path, log: &dyn Fn(&str)) -> Result<J> {
    let p = PortableReplay::decode(&std::fs::read(bundle.join("portable.json"))?)?;
    let tape = String::from_utf8(std::fs::read(bundle.join("tape.jsonl"))?)?;
    let b: J = serde_json::from_slice(&std::fs::read(bundle.join("bundle.json"))?)?;
    let project = bundle.join("project").canonicalize()?;
    let files = all_files(&project)?;
    let revision = geo_discover::snapshot_revision(&project, &files)?.digest;
    let decl = if b["external_declarations"] == true {
        Declarations::resolve(&project, Some(&bundle.join("declarations")))?
    } else {
        Declarations::resolve(&project, None)?
    };
    let whome_dir = std::env::temp_dir().join(format!("geo-worker-{}", &hex_now()[..12]));
    let whome = Home::open(&whome_dir)?;
    let owner = format!("worker-{}", &hex_now()[..10]);
    log(&format!("clean worker: home {}, project copy {}", whome_dir.display(), project.display()));
    let res = (|| -> Result<J> {
        let mut env = provision(&whome, &project, &decl, &owner, ModelMode::Replay(tape.clone()), log)?;
        let out = (|| -> Result<J> {
            let config = scenario_config(p.pins.config.get("scenario").map_or("", |s| s.as_str()), faults_in(&p));
            let (pins, dependencies) = pins_of(&env, &revision, &decl, config);
            // The rule is re-derived here and found by meaning digest.
            let rules = crate::rules::explore_rules_with(&whome, &project, &env.spec, &decl.file("rules.toml"))?;
            let rule_found = rules.iter().any(|r| r.digest == p.rule_digest);
            let policy = env.endpoint_policy();
            let w = Witness { recipe: p.workload.clone(), forced: p.decisions.clone() };
            let mut runner = LiveRunner::new(&mut env, rules, &owner, log)?;
            runner.target = Some(p.rule_digest.clone());
            runner.faults = faults_in(&p);
            let o = runner.run(&w).map_err(|e| anyhow!(e))?;
            let info = runner.last.clone();
            let mp = model_pin(runner.env(), Some(&tape));
            let run = ReplayRun {
                pins: pins.clone(),
                dependencies: dependencies.clone(),
                faults: faults_of(&o.schedule),
                model: if p.model.is_some() { ModelSource::RecordedOutput } else { ModelSource::None },
                model_pin: mp,
                tape_unmatched: info.tape_unmatched,
                tape_unused: info.tape_unused,
                uncontrolled: vec![],
                reset_verified: info.reset_verified,
                missing: geo_replay::replay::missing_inputs(&p, &BTreeSet::new()),
                observed: o.clone(),
            };
            let outcome = geo_replay::replay::classify(&p, &run);
            Ok(json!({
                "recipe": geo_replay::replay::digest(&p).as_str(), "finding": p.finding.as_ref().map(|f| f.as_str()),
                "rule": p.rule.as_str(), "criterion": outcome.criterion.as_str(), "state": outcome.state.as_str(),
                "criterion_met": outcome.criterion_met, "changed": outcome.changed, "divergence": outcome.divergence,
                "reasons": outcome.reasons, "outcome": cj(&outcome), "rule_rederived": rule_found,
                "forced": p.decisions.iter().map(|x| x.as_str()).collect::<Vec<_>>(),
                "schedule": o.schedule.iter().map(|x| x.as_str()).collect::<Vec<_>>(),
                "end": info.forced.as_ref().map(|f| f.end.clone()),
                "tape": {"unmatched": info.tape_unmatched, "unused": info.tape_unused},
                "pins": {"recorded": cj(&p.pins), "worker": cj(&pins)},
                "dependencies": {"recorded": p.dependencies.iter().map(|(k, v)| (k.clone(), json!(v.as_str()))).collect::<serde_json::Map<_, _>>(),
                                 "worker": dependencies.iter().map(|(k, v)| (k.clone(), json!(v.as_str()))).collect::<serde_json::Map<_, _>>()},
                "endpoint_policy": cj(&policy),
                "worker": {"home": whome_dir.to_string_lossy(), "project": project.to_string_lossy(),
                    "declarations": decl.external.then(|| decl.dir.to_string_lossy().into_owned()),
                    "revision": revision.as_str(), "fresh_home": true, "fresh_containers": true,
                    "shared_with_original": ["the Docker daemon, its image store and build cache (same host)"]},
            }))
        })();
        let problems = env.teardown(true);
        let mut j = out?;
        j["cleanup_problems"] = json!(problems);
        Ok(j)
    })();
    let _ = std::fs::remove_dir_all(&whome_dir);
    res
}

/// `geo replay <finding> --clean-worker`: export the bundle, replay it on a
/// clean worker, remove the bundle; the result is stored with the finding.
pub fn replay_clean_worker(home: &Home, finding: &str, log: &dyn Fn(&str)) -> Result<J> {
    let r = replay_clean_worker_inner(home, finding, log)?;
    // R16: the result is recorded in the evidence ledger, automatically and best effort.
    crate::prove::note_result(home, "CleanWorkerReplayResult", finding, &r);
    Ok(r)
}

fn replay_clean_worker_inner(home: &Home, finding: &str, log: &dyn Fn(&str)) -> Result<J> {
    let dir = std::env::temp_dir().join(format!("geo-bundle-{}", &hex_now()[..12]));
    let res = export_bundle(home, finding, &dir, log).and_then(|_| worker_replay(&dir, log));
    let _ = std::fs::remove_dir_all(&dir);
    let j = res?;
    home.store.put_kv(NS_WORKER_REPLAYS, &format!("{finding}-{}", &hex_now()[..8]), &serde_json::to_vec(&j)?)?;
    Ok(j)
}

// ------------------------------------------------------------ regressions

/// Neighbourhood trials a fix verification must add: the alternatives the
/// recorded witness left untaken along its path (capped), so the count is
/// chosen by the host and satisfiable.
pub fn neighbourhood_of(meta: &J) -> u32 {
    let n: usize = meta["offers"]
        .as_array()
        .map(|os| os.iter().map(|d| d["eligible"].as_array().map_or(0, |e| e.len().saturating_sub(1))).sum())
        .unwrap_or(0);
    n.min(4) as u32
}

pub struct KeepOptions {
    /// Explicit extra allowed outcomes: (node, outcome).
    pub allow: Vec<(String, Expectation)>,
}

fn regression_file(root: &Path, decl: &Declarations, reg: &Id) -> PathBuf {
    let dir = if decl.external { decl.dir.join(REGRESSIONS_DIR) } else { root.join(".geometer").join(REGRESSIONS_DIR) };
    dir.join(format!("{reg}.json"))
}

/// What keeping a problem would save, read from the store without running anything: the problem and the rule it
/// broke in words, where the check would be written, and each outcome the person allows. `geo regression keep` shows it
/// before it asks, because only a person at a terminal may keep a check (D86 item 3).
pub fn keep_preview(home: &Home, finding: &str, opts: &KeepOptions) -> Result<J> {
    let store = &home.store;
    let f = Finding::decode(&store.get_kv(NS_FINDINGS, finding)?.with_context(|| format!("no problem {finding}"))?)?;
    let rule = store.get_kv("finding-rules", finding)?.and_then(|b| RuleVersion::decode(&b).ok());
    let root = store.get_kv("campaign-roots", f.campaign.as_str())?.map(String::from_utf8).transpose()?;
    let external = store.get_kv(NS_DECLARATIONS, f.campaign.as_str())?.map(String::from_utf8).transpose()?;
    let folder = match (&external, &root) {
        (Some(d), _) => Some(Path::new(d).join(REGRESSIONS_DIR)),
        (None, Some(r)) => Some(Path::new(r).join(".geometer").join(REGRESSIONS_DIR)),
        _ => None,
    };
    Ok(json!({
        "finding": finding,
        "headline": crate::app::story::problem_summary(home, &f)["headline"],
        "rule": rule.as_ref().map(|r| r.id.as_str()),
        "scope": rule.as_ref().map(|r| geo_rules::propose::describe(&r.meaning.body)),
        "folder": folder.map(|p| p.to_string_lossy().into_owned()),
        "allow": opts.allow.iter().map(|(n, o)| json!({"node": n, "outcome": o.as_str()})).collect::<Vec<_>>(),
    }))
}

/// Keep a finding as an immutable regression (see the module documentation).
pub fn keep_regression(home: &Home, finding: &str) -> Result<J> {
    keep_regression_with(home, finding, &KeepOptions { allow: vec![] }, &|_| {})
}

pub fn keep_regression_with(home: &Home, finding: &str, opts: &KeepOptions, log: &dyn Fn(&str)) -> Result<J> {
    let (p, meta) = ensure_portable(home, finding, log)?;
    let ctx = load(home, finding)?;
    let mut reg = geo_replay::verify::regression(id("reg-pending")?, p, neighbourhood_of(&meta));
    for (node, outcome) in &opts.allow {
        geo_replay::verify::allow(&mut reg, &id(node)?, *outcome).map_err(|e| anyhow!(e))?;
    }
    let reg_id = id(&format!("reg-{}", &Digest::of(&reg.encode()).hex()[..12]))?;
    reg.id = reg_id.clone();
    let bytes = reg.encode();
    let digest = Digest::of(&bytes);
    let already = home.store.get_kv(NS_REGRESSIONS, reg_id.as_str())?.is_some();
    let tape = match meta["tape"].as_str().and_then(Digest::parse) {
        Some(d) => String::from_utf8(home.store.read(&d)?)?,
        None => String::new(),
    };
    let file = regression_file(&ctx.root, &ctx.decl, &reg_id);
    let scope = geo_rules::propose::describe(&ctx.rule.meaning.body);
    let doc = json!({
        "format": "geometer-regression/1",
        "note": "Kept by geo regression keep. Immutable: a changed rule scope, requirement or recipe is a new regression. Re-run with geo regression run.",
        "regression": reg_id.as_str(), "digest": digest.as_str(), "finding": finding,
        "rule": ctx.rule.id.as_str(), "rule_digest": ctx.rule.digest.as_str(), "scope": scope,
        "neighborhood": reg.neighborhood, "requirements": reg.requirements.iter().map(cj).collect::<Vec<_>>(),
        "allowed_by_decision": opts.allow.iter().map(|(n, o)| json!({"node": n, "outcome": o.as_str()})).collect::<Vec<_>>(),
        "record": String::from_utf8(bytes.clone())?,
        "tape": tape,
    });
    std::fs::create_dir_all(file.parent().unwrap())?;
    if !file.exists() {
        std::fs::write(&file, serde_json::to_vec_pretty(&doc)?)?;
    }
    home.store.put_kv(NS_REGRESSIONS, reg_id.as_str(), &bytes)?;
    let kept_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos() as u64;
    let m = json!({"finding": finding, "root": ctx.root.to_string_lossy(), "kept_at": kept_at,
        "declarations": ctx.decl.external.then(|| ctx.decl.dir.to_string_lossy()),
        "file": file.to_string_lossy(), "tape": meta["tape"], "scope": scope, "scenario": ctx.scenario.id});
    home.store.put_kv(NS_REGRESSION_META, reg_id.as_str(), &serde_json::to_vec(&m)?)?;
    home.store.event(None, "regression_kept", &format!("{reg_id} {digest} for {finding}"))?;
    // R16: a kept regression is recorded in the evidence ledger, automatically and best effort.
    crate::prove::note_regression(home, reg_id.as_str(), finding, ctx.rule.id.as_str(), ctx.rule.digest.as_str());
    Ok(json!({"regression": reg_id.as_str(), "digest": digest.as_str(), "finding": finding,
        "rule": ctx.rule.id.as_str(), "rule_digest": ctx.rule.digest.as_str(), "scope": scope,
        "neighborhood": reg.neighborhood, "requirements": reg.requirements.iter().map(cj).collect::<Vec<_>>(),
        "file": file.to_string_lossy(), "already_kept": already}))
}

/// A kept regression read back (store or repository file).
pub struct Kept {
    pub regression: Regression,
    pub finding: Option<String>,
    pub file: Option<PathBuf>,
    pub tape: String,
    pub root: Option<PathBuf>,
    pub declarations: Option<PathBuf>,
    pub in_store: bool,
}

fn read_file(path: &Path) -> Result<(Regression, String, J)> {
    let doc: J = serde_json::from_slice(&std::fs::read(path)?)?;
    let bytes = doc["record"].as_str().context("no record")?.as_bytes().to_vec();
    let reg = Regression::decode(&bytes)?;
    if doc["digest"].as_str() != Some(Digest::of(&bytes).as_str()) {
        bail!("{}: the record does not match its digest (edited?)", path.display());
    }
    Ok((reg, doc["tape"].as_str().unwrap_or_default().to_string(), doc))
}

fn kept_in(home: &Home, root: &Path, decl: Option<&Path>) -> Result<Vec<Kept>> {
    let root = root.canonicalize()?;
    let decl = decl.map(Path::canonicalize).transpose()?;
    let canon = |p: Option<&str>| p.and_then(|p| PathBuf::from(p).canonicalize().ok());
    let mut out: BTreeMap<String, Kept> = BTreeMap::new();
    for (k, v) in home.store.list_kv(NS_REGRESSIONS)? {
        let m: J = home
            .store
            .get_kv(NS_REGRESSION_META, &k)?
            .map(|b| serde_json::from_slice(&b))
            .transpose()?
            .unwrap_or(J::Null);
        let (r, d) = (canon(m["root"].as_str()), canon(m["declarations"].as_str()));
        let mine = r.as_deref() == Some(root.as_path()) || (decl.is_some() && d == decl);
        if !mine {
            continue;
        }
        let tape = match m["tape"].as_str().and_then(Digest::parse) {
            Some(t) => String::from_utf8(home.store.read(&t)?)?,
            None => String::new(),
        };
        out.insert(
            k.clone(),
            Kept {
                regression: Regression::decode(&v)?,
                finding: m["finding"].as_str().map(str::to_string),
                file: m["file"].as_str().map(PathBuf::from).filter(|f| f.exists()),
                tape,
                root: r,
                declarations: d,
                in_store: true,
            },
        );
    }
    let mut dirs = vec![(root.join(".geometer").join(REGRESSIONS_DIR), None)];
    if let Some(d) = &decl {
        dirs.push((d.join(REGRESSIONS_DIR), Some(d.clone())));
    }
    for (dir, d) in dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let path = e.path();
            if path.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let (reg, tape, doc) = read_file(&path)?;
            let k = out.entry(reg.id.to_string()).or_insert(Kept {
                regression: reg,
                finding: doc["finding"].as_str().map(str::to_string),
                file: None,
                tape,
                root: Some(root.clone()),
                declarations: d.clone(),
                in_store: false,
            });
            k.file = Some(path);
        }
    }
    Ok(out.into_values().collect())
}

/// Regressions kept for a project: in the store (kept from this project's
/// findings) and as repository files under `.geometer/regressions/`.
pub fn regressions(home: &Home, root: &Path) -> Result<J> {
    regressions_in(home, root, None)
}

/// [`regressions`] for a project whose declarations are kept outside it.
pub fn regressions_in(home: &Home, root: &Path, declarations: Option<&Path>) -> Result<J> {
    let mut list = vec![];
    for k in kept_in(home, root, declarations)? {
        let r = &k.regression;
        let last = home
            .store
            .list_kv(NS_VERIFICATIONS)?
            .into_iter()
            .filter_map(|(_, v)| serde_json::from_slice::<J>(&v).ok())
            .filter(|v| v["regression"] == r.id.as_str())
            .max_by_key(|v| v["at"].as_u64().unwrap_or(0))
            .map(|v| v["verdict"].clone());
        list.push(json!({"regression": r.id.as_str(), "digest": Digest::of(&r.encode()).as_str(),
            "finding": k.finding, "rule": r.rule.as_str(), "rule_digest": r.rule_digest.as_str(),
            "neighborhood": r.neighborhood, "requirements": r.requirements.iter().map(cj).collect::<Vec<_>>(),
            "file": k.file.as_ref().map(|f| f.to_string_lossy()), "in_store": k.in_store,
            "in_repository": k.file.is_some(), "last_verdict": last}));
    }
    Ok(json!({"root": root.canonicalize()?.to_string_lossy(), "regressions": list}))
}

// ------------------------------------------------------------ verify

/// Verify a fix for a finding on a changed checkout (`path`, default the
/// finding's own checkout); see the module documentation.
pub fn verify(home: &Home, finding: &str, path: Option<&Path>, log: &dyn Fn(&str)) -> Result<J> {
    let r = verify_inner(home, finding, path, log)?;
    // R16: the result is recorded in the evidence ledger, automatically and best effort.
    crate::prove::note_result(home, "FixVerificationResult", finding, &r);
    Ok(r)
}

fn verify_inner(home: &Home, finding: &str, path: Option<&Path>, log: &dyn Fn(&str)) -> Result<J> {
    let ctx = load(home, finding)?;
    // The latest regression kept for this finding, else the default one.
    let kept = home
        .store
        .list_kv(NS_REGRESSION_META)?
        .into_iter()
        .filter_map(|(k, v)| {
            let m: J = serde_json::from_slice(&v).ok()?;
            (m["finding"] == finding).then(|| (m["kept_at"].as_u64().unwrap_or(0), k))
        })
        .max()
        .map(|(_, k)| k);
    let (reg, is_kept) = match kept {
        Some(k) => (Regression::decode(&home.store.get_kv(NS_REGRESSIONS, &k)?.context("regression missing")?)?, true),
        None => {
            let (p, meta) = ensure_portable(home, finding, log)?;
            let n = neighbourhood_of(&meta);
            (geo_replay::verify::regression(id(&format!("reg-{finding}"))?, p, n), false)
        }
    };
    let new_root = match path {
        Some(p) => p.canonicalize().with_context(|| p.display().to_string())?,
        None => ctx.root.clone(),
    };
    let decl = if ctx.decl.external { ctx.decl.clone() } else { Declarations::resolve(&new_root, None)? };
    let mut j = verify_regression(home, &reg, &new_root, &decl, log)?;
    j["finding"] = json!(finding);
    j["regression_kept"] = json!(is_kept);
    Ok(j)
}

/// Verify one regression on a checkout: provision, validate bindings,
/// re-derive rules, replay, search the neighbourhood, classify.
pub fn verify_regression(
    home: &Home,
    reg: &Regression,
    root: &Path,
    decl: &Declarations,
    log: &dyn Fn(&str),
) -> Result<J> {
    let owner = format!("verify-{}", &hex_now()[..10]);
    let started = Instant::now();
    let mut env = provision(home, root, decl, &owner, ModelMode::Record, log)?;
    let res = verify_in(home, reg, root, decl, &mut env, &owner, log);
    let problems = env.teardown(true);
    let mut j = res?;
    j["cleanup_problems"] = json!(problems);
    j["elapsed_ms"] = json!(started.elapsed().as_millis() as u64);
    j["at"] = json!(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());
    home.store.put_kv(NS_VERIFICATIONS, &owner, &serde_json::to_vec(&j)?)?;
    Ok(j)
}

fn verdict_of(o: &Observed, d: &Digest) -> &'static str {
    o.check(d).map_or("not evaluated", |c| c.verdict.as_str())
}

fn verify_in(
    home: &Home,
    reg: &Regression,
    root: &Path,
    decl: &Declarations,
    env: &mut Env,
    owner: &str,
    log: &dyn Fn(&str),
) -> Result<J> {
    let p = &reg.replay;
    let revision = revision_of(root)?;
    let config = scenario_config(p.pins.config.get("scenario").map_or("", |s| s.as_str()), faults_in(p));
    let (pins, dependencies) = pins_of(env, &revision, decl, config);
    let policy = env.endpoint_policy();
    // Bindings: the workload still binds to this checkout's environment.
    let mut binding_problems = geo_workloads::validate(&p.workload.graph);
    match actors_of(&p.workload) {
        Ok(actors) => {
            for a in &actors {
                if env.container(&a.service).is_none() {
                    binding_problems.push(format!("{}: service {} is no longer in the environment", a.id, a.service));
                }
            }
        }
        Err(e) => binding_problems.push(format!("{e:#}")),
    }
    // Rules are re-derived on the new revision; the regression's meaning is
    // found by digest or it was removed or changed.
    let rules = crate::rules::explore_rules_with(home, root, &env.spec, &decl.file("rules.toml"))?;
    let rule_present = rules.iter().any(|r| r.digest == reg.rule_digest);
    let mp = model_pin(env, None);
    let run_of = |o: &Observed, info: &RunInfo| ReplayRun {
        pins: pins.clone(),
        dependencies: dependencies.clone(),
        faults: faults_of(&o.schedule),
        model: if mp.is_some() { ModelSource::FreshSameVersion } else { ModelSource::None },
        model_pin: mp.clone(),
        tape_unmatched: 0,
        tape_unused: 0,
        uncontrolled: if mp.is_some() { vec![ControlSource::Model] } else { vec![] },
        reset_verified: info.reset_verified,
        missing: geo_replay::replay::missing_inputs(p, &BTreeSet::new()),
        observed: o.clone(),
    };
    let mut near = vec![];
    let mut near_j = vec![];
    let mut replay_j = J::Null;
    let mut reach = J::Null;
    let replay_run = if binding_problems.is_empty() {
        let w = Witness { recipe: p.workload.clone(), forced: p.decisions.clone() };
        let mut runner = LiveRunner::new(env, rules.clone(), owner, log)?;
        runner.target = Some(reg.rule_digest.clone());
        runner.faults = faults_in(p);
        log(&format!("verify: replaying {} forced decision(s) on {}", w.forced.len(), revision));
        let o = runner.run(&w).map_err(|e| anyhow!(e))?;
        let info = runner.last.clone();
        let forced = info.forced.clone().context("a forced run")?;
        replay_j = json!({"forced": w.forced.iter().map(|x| x.as_str()).collect::<Vec<_>>(),
            "schedule": o.schedule.iter().map(|x| x.as_str()).collect::<Vec<_>>(), "end": forced.end,
            "divergence": o.divergence, "rule": verdict_of(&o, &reg.rule_digest), "complete": o.complete,
            "outcomes": o.outcomes.iter().map(cj).collect::<Vec<_>>()});
        let run = run_of(&o, &info);
        drop(runner);
        // Neighbourhood: an exhaustive search seeded with the replayed path.
        let need = reg.neighborhood;
        let depth = (forced.decisions.len() + 4) as u32;
        let trials = u64::from(need) + 2;
        let actors = actors_of(&p.workload)?;
        let opts = LiveOptions {
            hold_limit: hold_limit(env, &actors),
            faults: faults_in(p),
            classes: live::classes_with(&[FaultClass::TimeoutAfterEffect], &p.decisions),
            ..Default::default()
        };
        let mut a = LiveAdapter::new(env, actors, opts, &rules, log)?;
        let cfg = geo_search::Config {
            campaign: id(&format!("{owner}.near"))?,
            strategy: SearchStrategy::Exhaustive,
            seed: 0,
            budget: SearchBudget { trials, permits: geo_search::permits_for(trials, depth), depth },
            dependence: geo_search::Dependence::default(),
        };
        let mut x = geo_search::Explorer::seeded(cfg, &forced.decisions).map_err(|e| anyhow!(e))?;
        while let Some(t) = x.next_trial(&mut a) {
            let ev = a.evidence()?;
            let schedule: Vec<Id> = t.schedule.iter().map(|s| s.id.clone()).collect();
            let fr = ForcedRun {
                context: t.context.clone(),
                schedule: schedule.clone(),
                decisions: t.decisions.clone(),
                divergence: None,
                end: match &t.end {
                    geo_search::End::Complete => "complete".into(),
                    other => format!("{other:?}"),
                },
                nonconformance: vec![],
            };
            let o = live::observed(&a, &fr, &ev, &rules);
            let info = RunInfo {
                reset_verified: a.receipt.as_ref().is_some_and(|r| r.complete) && t.context.is_some(),
                ..Default::default()
            };
            log(&format!(
                "  neighbour {}: [{}] {}; rule {}",
                near.len() + 1,
                schedule.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "),
                fr.end,
                verdict_of(&o, &reg.rule_digest)
            ));
            near_j.push(json!({"schedule": schedule.iter().map(|s| s.as_str()).collect::<Vec<_>>(), "end": fr.end,
                "rule": verdict_of(&o, &reg.rule_digest), "complete": o.complete}));
            near.push(run_of(&o, &info));
        }
        reach = cj(&x.reach());
        drop(a);
        run
    } else {
        ReplayRun {
            pins: pins.clone(),
            dependencies: dependencies.clone(),
            observed: Observed::default(),
            faults: vec![],
            model: ModelSource::None,
            model_pin: None,
            tape_unmatched: 0,
            tape_unused: 0,
            uncontrolled: vec![],
            reset_verified: false,
            missing: vec![],
        }
    };
    let fv = geo_replay::verify::verify(
        reg,
        &geo_replay::verify::NewRevision {
            replay: replay_run,
            neighborhood: near,
            binding_problems: binding_problems.clone(),
        },
    );
    Ok(json!({
        "regression": reg.id.as_str(), "path": root.to_string_lossy(), "revision": revision.as_str(),
        "verdict": fv.verdict.as_str(), "fix_verification": cj(&fv), "replay": replay_j,
        "neighbourhood": {"selected_by": "host: exhaustive depth-first search seeded with the replayed witness path (geo_search::Explorer::seeded), nearest neighbours first",
            "required": reg.neighborhood, "trials_budget": u64::from(reg.neighborhood) + 2, "trials": near_j, "reach": reach},
        "binding_problems": binding_problems, "rule_on_new_revision": rule_present,
        "endpoint_policy": cj(&policy),
    }))
}

/// Re-execute the regressions kept for a project on its current checkout
/// (`declarations`: a declarations directory kept outside the project).
pub fn run_regressions(home: &Home, root: &Path, declarations: Option<&Path>, log: &dyn Fn(&str)) -> Result<J> {
    let root = root.canonicalize()?;
    let mut results = vec![];
    for k in kept_in(home, &root, declarations)? {
        let decl = match &k.declarations {
            Some(d) => Declarations::resolve(&root, Some(d))?,
            None => Declarations::resolve(&root, None)?,
        };
        log(&format!("regression {}", k.regression.id));
        let j = verify_regression(home, &k.regression, &root, &decl, log)?;
        results.push(json!({"regression": k.regression.id.as_str(), "finding": k.finding, "verdict": j["verdict"],
            "fix_verification": j["fix_verification"], "file": k.file.as_ref().map(|f| f.to_string_lossy())}));
    }
    let reproduced = results.iter().filter(|r| r["verdict"] == "reproduced").count();
    Ok(json!({"root": root.to_string_lossy(), "results": results, "reproduced": reproduced}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apps() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications").canonicalize().unwrap()
    }

    /// A clean copy of a project (its snapshot files) and of external
    /// declarations plans the same environment and has the same revision:
    /// the pins a second worker computes match the recording's. Planning is
    /// static (`docker compose config`); nothing starts.
    #[test]
    fn a_clean_copy_pins_the_same_revision_and_environment() {
        let root = apps().join("r4/refund-agent");
        let decl = Declarations::resolve(&root, Some(&apps().join("r9/refund-py"))).unwrap();
        let t = tempfile::tempdir().unwrap();
        let files: Vec<PathBuf> = geo_discover::snapshot_files(&root).unwrap();
        geo_env::runtime::export_snapshot(&root, &files, &t.path().join("project")).unwrap();
        let dfiles = all_files(&decl.dir).unwrap();
        geo_env::runtime::export_snapshot(&decl.dir, &dfiles, &t.path().join("declarations")).unwrap();
        let copy = t.path().join("project").canonicalize().unwrap();
        let cdecl = Declarations::resolve(&copy, Some(&t.path().join("declarations"))).unwrap();
        let rev = revision_of(&root).unwrap();
        let crev = geo_discover::snapshot_revision(&copy, &all_files(&copy).unwrap()).unwrap().digest;
        assert_eq!(rev, crev, "the copy has the pinned revision");
        assert_eq!(decl.digest(), cdecl.digest());
        let plan = |r: &Path, d: &Declarations| {
            let g = geo_discover::discover(r, &Default::default()).unwrap();
            geo_env::plan::plan_with_declarations(r, &g, d.for_plan()).unwrap().spec
        };
        let (a, b) = (plan(&root, &decl), plan(&copy, &cdecl));
        assert_eq!(environment_projection(&a, &rev), environment_projection(&b, &rev));
        for (x, y) in a.tools.iter().zip(&b.tools) {
            assert_eq!(x.encode(), y.encode());
        }
        assert_eq!(
            a.models.iter().map(|m| m.encode()).collect::<Vec<_>>(),
            b.models.iter().map(|m| m.encode()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_scenario_is_a_recipe_whose_nodes_start_the_same_commands() {
        let s = explore::load_scenarios_file(&apps().join("r6/refund-contention/tasks.toml"))
            .unwrap()
            .into_iter()
            .find(|s| s.id == "contend")
            .unwrap();
        let r = scenario_recipe(&s).unwrap();
        let a = actors_of(&r).unwrap();
        let want = s.actors();
        assert_eq!(a, want, "the recipe alone says how to start every actor, with the input bytes verbatim");
        // Task inputs are identities: the shrinker's value and input passes never touch them.
        assert!(geo_replay::shrink::removable_inputs(&r.graph).is_empty());
        assert!(r.graph.slots.iter().all(|x| x.ty == TASK_INPUT));
        let lost = [
            Id::new("contend-py/payments.refund:2+lost-reply").unwrap(),
            Id::new("contend-ts/payments.list_refunds:1").unwrap(),
        ];
        let f = faults_of(&lost);
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].service.as_str(), f[0].decision.as_str()), ("payments", crate::explore::FAULT_DROP_RESPONSE));
    }
}
