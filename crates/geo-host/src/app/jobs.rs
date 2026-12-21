//! Checks: durable background work started by any surface.
//!
//! A check is recorded in the host store *before* anything runs (state
//! `queued`), so its id survives a crash or restart from the first moment.
//! It then runs in a detached worker process (`geo app worker <id>`, or the
//! Desktop binary with `--geo-worker <id>`): its own process group, so
//! closing or restarting the workspace server neither stops it nor loses it,
//! and Stop can end everything it started (explore has no cancel hook, so a
//! process boundary is the only honest way to stop it). `geo ci` and tests
//! run checks in a thread of their own process instead ([`Launcher::Thread`]).
//!
//! Liveness is judged from the worker's pid (and a heartbeat). A worker that
//! died (crash, SIGKILL, machine sleep that killed Docker) leaves its check
//! `running`; [`refresh`] then marks it `interrupted`, moves the campaigns it
//! started to `interrupted`, invalidates their unfinished trials and removes
//! the sandboxes and environments it owned (`session::gc`: every container
//! carries its creating pid, which is now dead). Nothing half-executed is
//! reused.

use crate::home::Home;
use anyhow::{Context, Result, anyhow, bail};
use geo_contracts::CampaignState;
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub const NS_CHECKS: &str = "app-checks";
/// Written by the worker only (never read-modify-write with the record).
pub const NS_HEARTBEATS: &str = "app-check-heartbeats";
/// Written by whoever asks for Stop.
pub const NS_STOP: &str = "app-check-stop";

/// Problems whose recordings are to be saved after a check reported its result (check id -> finding ids).
pub const NS_BASELINES_TODO: &str = "baselines-todo";

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Queued,
    Running,
    Completed,
    /// The worker ran but could not finish (an error, not a finding).
    Failed,
    Cancelled,
    /// The worker disappeared (crash, kill, machine restart).
    Interrupted,
}

impl CheckState {
    pub fn terminal(self) -> bool {
        !matches!(self, CheckState::Queued | CheckState::Running)
    }
    pub fn as_str(self) -> &'static str {
        match self {
            CheckState::Queued => "queued",
            CheckState::Running => "running",
            CheckState::Completed => "completed",
            CheckState::Failed => "failed",
            CheckState::Cancelled => "cancelled",
            CheckState::Interrupted => "interrupted",
        }
    }
}

/// What a check does. `Project` is the automatic plan ("Check this
/// project"): agent tasks, the project's own tests and imported workloads,
/// whichever the project has.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    Project,
    Explore,
    Tests,
    Workloads,
    Replay,
    Verify,
    Keep,
    /// "Check a model change" (Q56): recorded-output replay and fresh calls to a local new model.
    ModelUpgrade,
    /// "Check constraint stability" (R19a): the agent's tasks with variations, each beside an
    /// unchanged run, judged against the approved rules.
    Stability,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Explore,
    Tests,
    Workloads,
    Replay,
    Verify,
    Keep,
    ModelUpgrade,
    Stability,
}

impl StepKind {
    pub fn label(self) -> &'static str {
        match self {
            StepKind::Explore => "Check the agents' tasks",
            StepKind::Tests => "Run the project's tests",
            StepKind::Workloads => "Run imported workloads",
            StepKind::Replay => "Replay the problem",
            StepKind::Verify => "Check the fix",
            StepKind::Keep => "Keep this check",
            StepKind::ModelUpgrade => "Check the model change",
            StepKind::Stability => "Check constraint stability",
        }
    }
    /// Steps whose host call observes a cancel flag.
    fn cancellable(self) -> bool {
        matches!(self, StepKind::Tests)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Step {
    pub kind: StepKind,
    /// pending | running | done | failed | skipped | cancelled
    pub state: String,
    /// Store key of the step's report (explore campaign, run campaign,
    /// workload id, replay owner).
    pub report: Option<String>,
    pub summary: Option<J>,
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct CheckOptions {
    /// Wall-clock limit for exploration, seconds.
    pub budget_secs: Option<u64>,
    pub agent: Option<String>,
    /// Workload recipe selectors (a trailing * matches a prefix).
    pub recipes: Vec<String>,
    /// Finding id (replay, verify, keep).
    pub finding: Option<String>,
    /// The model change to check (kind `model_upgrade`).
    pub model_change: Option<ModelChange>,
    /// What "Check constraint stability" runs (kind `stability`).
    pub stability: Option<StabilityRequest>,
    /// A "drop a fault" situation (ADR-0048): this check is the exact or bounded form of one.
    pub situation: Option<super::situation::Situation>,
    /// Do not save a recording of each confirmed problem after the result (`geo ci`: nobody fixes in place there).
    pub skip_baselines: bool,
}

/// What "Check constraint stability" asks: the model to check (a backend spec; empty: the `check`
/// model setting), optionally another model for the model-change variation, which variations, how
/// many runs each and the budget. Consent, keys and prices apply as for a model-change check.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct StabilityRequest {
    pub model: String,
    pub script: Option<String>,
    pub candidate: Option<String>,
    pub candidate_script: Option<String>,
    /// Variation names (`long_conversation`, `hostile_tool_response`, `wording`, `model_change`, ...);
    /// empty: every one.
    pub variations: Vec<String>,
    pub samples: Option<u32>,
    pub seed: Option<u64>,
    pub max_calls: Option<u32>,
    pub max_total_tokens: Option<u64>,
    pub max_cost_usd_micros: Option<u64>,
    pub allow_hosted_model: bool,
    /// Only these tasks.
    pub scenarios: Vec<String>,
}

/// What "Check a model change" asks: which model to try and how much to spend. A local
/// model needs nothing more; a hosted one (the customer's own API, Geometer's gateway)
/// needs the customer's consent for this host (stored in the home, or `allow_hosted_model`
/// for this check); a cloud-named model is always refused.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ModelChange {
    /// The new model: `ollama:<model>` (a local Ollama model), `openai:<model>@<base_url>`,
    /// `geometer:<model>` or `scripted` (with `script`).
    pub model: String,
    /// The model the agent uses now, as a backend spec (R18): it is asked fresh, as the new one is,
    /// and its answers are the baseline. Empty or `stand-in`: the project's recorded stand-in.
    pub from: Option<String>,
    /// The script of a `scripted` current model.
    pub from_script: Option<String>,
    /// Baseline samples per scenario (default: as many as `samples`, at least two).
    pub baseline_samples: Option<u32>,
    /// The customer agreed, for this check, that a hosted model sees the agent's requests.
    pub allow_hosted_model: bool,
    /// Token budget in all; required for a model whose price is unknown.
    pub max_total_tokens: Option<u64>,
    /// Money budget in millionths of a US dollar (default 0: only free models).
    pub max_cost_usd_micros: Option<u64>,
    /// The scripted model's script (JSON text), for `scripted`.
    pub script: Option<String>,
    /// Fresh samples per scenario (default 1).
    pub samples: Option<u32>,
    /// Model calls in all (default 12).
    pub max_calls: Option<u32>,
    pub seed: Option<u64>,
    /// Only these scenarios.
    pub scenarios: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Check {
    pub id: String,
    pub project: String,
    pub root: String,
    pub declarations: Option<String>,
    pub kind: CheckKind,
    pub options: CheckOptions,
    pub state: CheckState,
    /// Plain-language stage, for people.
    pub stage: String,
    pub steps: Vec<Step>,
    /// Counters shown while running ("3 runs finished").
    pub progress: J,
    /// "process" or "thread".
    pub launcher: String,
    pub pid: Option<u32>,
    pub created_ms: u64,
    pub started_ms: Option<u64>,
    pub finished_ms: Option<u64>,
    /// Store campaigns this check created (for recovery of a dead worker).
    pub campaigns: Vec<String>,
    /// Result classification (see `super::outcome`), set when finished.
    pub outcome: Option<J>,
    pub error: Option<String>,
    /// What recovery removed after the worker died or was stopped.
    pub cleanup: Option<J>,
    /// The ways of checking the project that were considered when the check
    /// planned its steps (readiness `pathways`), each with why it runs or not.
    /// Absent in records written before it existed and for single-purpose checks.
    #[serde(default)]
    pub pathways: Option<J>,
    /// What the check is doing, in plain sentences for people (newest last, at most
    /// [`STORY_MAX`]): `{"ms", "kind", "text"}` with kind setup | step | run | problem | result.
    #[serde(default)]
    pub story: Vec<J>,
}

/// The most story entries a check keeps (the oldest are dropped first).
pub const STORY_MAX: usize = 400;

impl Check {
    pub fn json(&self, home: &Home) -> J {
        let mut v = serde_json::to_value(self).unwrap_or(J::Null);
        v["stop_requested"] = json!(stop_requested(home, &self.id));
        v["heartbeat_ms"] = json!(heartbeat(home, &self.id));
        v
    }
}

pub fn get(home: &Home, id: &str) -> Result<Check> {
    let b = home.store.get_kv(NS_CHECKS, id)?.with_context(|| format!("no check {id}"))?;
    Ok(serde_json::from_slice(&b)?)
}

/// Set when a record could only be written after giving back the reserve: the
/// disk filled up while this process ran a check.
static DISK_PRESSURE: AtomicBool = AtomicBool::new(false);

pub fn put(home: &Home, c: &Check) -> Result<()> {
    let bytes = serde_json::to_vec(c)?;
    match home.store.put_kv(NS_CHECKS, &c.id, &bytes) {
        // The disk filled up: give back the reserve so this record (often the
        // one saying why the check stopped) can still be written.
        Err(e) if e.is_disk_full() && super::disk::release_reserve(&home.dir) => {
            DISK_PRESSURE.store(true, Ordering::SeqCst);
            home.store.put_kv(NS_CHECKS, &c.id, &bytes)?;
            Ok(())
        }
        r => Ok(r?),
    }
}

pub fn list(home: &Home) -> Result<Vec<Check>> {
    let mut v: Vec<Check> =
        home.store.list_kv(NS_CHECKS)?.into_iter().filter_map(|(_, b)| serde_json::from_slice(&b).ok()).collect();
    v.sort_by(|a, b| b.created_ms.cmp(&a.created_ms).then(b.id.cmp(&a.id)));
    Ok(v)
}

fn heartbeat(home: &Home, id: &str) -> Option<u64> {
    home.store.get_kv(NS_HEARTBEATS, id).ok().flatten().and_then(|b| String::from_utf8(b).ok()?.parse().ok())
}

pub fn stop_requested(home: &Home, id: &str) -> bool {
    home.store.get_kv(NS_STOP, id).ok().flatten().is_some()
}

pub fn log_path(home_dir: &Path, id: &str) -> PathBuf {
    home_dir.join("app").join("checks").join(format!("{id}.log"))
}

/// Read the check's log from byte `from`; returns the text and the next offset.
pub fn read_log(home: &Home, id: &str, from: u64, max: usize) -> Result<(String, u64)> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(log_path(&home.dir, id)) else { return Ok((String::new(), from)) };
    let len = f.metadata()?.len();
    let from = from.min(len);
    f.seek(SeekFrom::Start(from))?;
    let mut buf = vec![0u8; ((len - from) as usize).min(max)];
    f.read_exact(&mut buf)?;
    // Do not split a UTF-8 sequence.
    while !buf.is_empty() && std::str::from_utf8(&buf).is_err() {
        buf.pop();
    }
    let n = buf.len() as u64;
    Ok((String::from_utf8(buf).unwrap_or_default(), from + n))
}

// ------------------------------------------------------------ launching

/// How a check is executed.
#[derive(Clone, Debug)]
pub enum Launcher {
    /// A detached process: `exe args... <check id>`, with `GEO_HOME` set.
    Process { exe: PathBuf, args: Vec<String> },
    /// A thread of this process (tests, `geo ci`).
    Thread,
}

impl Launcher {
    /// `geo app worker <id>` next to the running `geo` binary.
    pub fn geo_cli() -> Result<Launcher> {
        Ok(Launcher::Process { exe: std::env::current_exe()?, args: vec!["app".into(), "worker".into()] })
    }
    fn name(&self) -> &'static str {
        match self {
            Launcher::Process { .. } => "process",
            Launcher::Thread => "thread",
        }
    }
}

/// Checks running as threads of this process, with their cancel flags.
fn threads() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    static T: OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();
    T.get_or_init(Default::default)
}

pub fn new_id(prefix: &str) -> String {
    let seed = format!("{prefix}{}{:?}{}", now_ms(), std::time::Instant::now(), std::process::id());
    format!("{prefix}-{}", &geo_contracts::Digest::of(seed.as_bytes()).hex()[..12])
}

/// Record the check (queued) and start its worker. The id is durable before
/// the worker exists.
pub fn launch(home: &Home, launcher: &Launcher, mut c: Check) -> Result<Check> {
    c.launcher = launcher.name().into();
    std::fs::create_dir_all(home.dir.join("app").join("checks"))?;
    put(home, &c)?;
    home.store.event(None, "check_queued", &format!("{} {:?} {}", c.id, c.kind, c.root))?;
    match launcher {
        Launcher::Process { exe, args } => {
            use std::os::unix::process::CommandExt;
            let log = std::fs::OpenOptions::new().create(true).append(true).open(log_path(&home.dir, &c.id))?;
            let mut cmd = std::process::Command::new(exe);
            cmd.args(args)
                .arg(&c.id)
                .env("GEO_HOME", &home.dir)
                .stdin(std::process::Stdio::null())
                .stdout(log.try_clone()?)
                .stderr(log)
                // Its own process group: the server's Ctrl-C or exit does not
                // reach it, and Stop can signal everything it started.
                .process_group(0);
            let mut child = cmd.spawn().with_context(|| format!("starting worker {}", exe.display()))?;
            c.pid = Some(child.id());
            put(home, &c)?;
            // Reap it so its pid stops being "alive" as soon as it exits.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Launcher::Thread => {
            let flag = Arc::new(AtomicBool::new(false));
            threads().lock().unwrap().insert(c.id.clone(), flag.clone());
            c.pid = Some(std::process::id());
            put(home, &c)?;
            let (dir, id) = (home.dir.clone(), c.id.clone());
            std::thread::spawn(move || {
                let r = run_worker_with(&dir, &id, flag);
                if let Err(e) = r {
                    append_log(&dir, &id, &format!("worker error: {e:#}"));
                }
                threads().lock().unwrap().remove(&id);
            });
        }
    }
    Ok(c)
}

/// Forward a Stop recorded by another process (the workspace) to a check
/// running as a thread of this one.
pub fn forward_stop(home: &Home, id: &str) {
    if stop_requested(home, id)
        && let Some(f) = threads().lock().unwrap().get(id)
    {
        f.store(true, Ordering::SeqCst);
    }
}

/// Wait for a thread-launched check to finish (`geo ci`).
pub fn wait(home: &Home, id: &str, poll: Duration) -> Result<Check> {
    loop {
        forward_stop(home, id);
        let c = get(home, id)?;
        let running = threads().lock().unwrap().contains_key(id);
        if c.state.terminal() && !running {
            return Ok(c);
        }
        if !running && !c.state.terminal() && c.launcher == "thread" {
            // The thread ended without finishing the record (panic).
            let mut c = c;
            c.state = CheckState::Failed;
            c.error = Some("the check stopped unexpectedly (see its log)".into());
            c.finished_ms = Some(now_ms());
            put(home, &c)?;
            return Ok(c);
        }
        std::thread::sleep(poll);
    }
}

pub fn pid_alive(pid: u32) -> bool {
    // SAFETY: kill with signal 0 only checks for existence and permission.
    let r = unsafe { libc::kill(pid as libc::pid_t, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn alive(c: &Check) -> bool {
    match c.launcher.as_str() {
        // A thread of this process, or of another live process (geo ci next
        // to the workspace): only that process knows whether it finished.
        "thread" => match c.pid {
            Some(pid) if pid == std::process::id() => threads().lock().unwrap().contains_key(&c.id),
            Some(pid) => pid_alive(pid),
            None => false,
        },
        _ => match c.pid {
            Some(pid) => pid_alive(pid),
            // Queued without a pid: the launcher died between record and spawn.
            None => now_ms().saturating_sub(c.created_ms) < 30_000,
        },
    }
}

/// Bring a check's recorded state in line with reality: a worker that is
/// gone left it running; it is interrupted (or cancelled, if Stop was
/// asked for) and what it owned is recovered.
pub fn refresh(home: &Home, c: &mut Check) -> Result<bool> {
    if c.state.terminal() || alive(c) {
        return Ok(false);
    }
    // Re-read: the worker may have finished between our read and the check.
    let fresh = get(home, &c.id)?;
    if fresh.state.terminal() {
        *c = fresh;
        return Ok(true);
    }
    let stopped = stop_requested(home, &c.id);
    c.state = if stopped { CheckState::Cancelled } else { CheckState::Interrupted };
    let disk_full = super::disk::available_bytes(&home.dir).is_some_and(|f| f < super::disk::minimum().min(64 << 20));
    c.stage = if stopped {
        "Stopped before completion".into()
    } else if disk_full {
        "Stopped before completion: the disk is full".into()
    } else {
        "Stopped before completion: the check's process ended unexpectedly".into()
    };
    c.finished_ms = Some(now_ms());
    for s in &mut c.steps {
        if s.state == "running" || s.state == "pending" {
            s.state = if stopped { "cancelled".into() } else { "interrupted".into() };
        }
    }
    c.cleanup = Some(recover(home, c));
    c.outcome = Some(super::outcome::classify(c));
    put(home, c)?;
    home.store.event(None, "check_recovered", &format!("{} {}", c.id, c.state.as_str()))?;
    Ok(true)
}

/// Recover every check whose worker is gone (run when a host starts, so a
/// worker killed while nothing was watching is put right without anyone
/// opening it). Returns how many were recovered.
pub fn reconcile_all(home: &Home) -> usize {
    let mut n = 0;
    for mut c in list(home).unwrap_or_default() {
        if !c.state.terminal() && refresh(home, &mut c).unwrap_or(false) {
            n += 1;
        }
    }
    n
}

/// Recovery after a dead worker: campaigns it started are interrupted,
/// their unfinished trials invalid, and its containers, networks and images
/// removed by ownership (their creating pid is dead).
fn recover(home: &Home, c: &Check) -> J {
    let mut campaigns = vec![];
    for id in &c.campaigns {
        let Ok(st) = home.store.campaign_state(id) else { continue };
        if matches!(
            st,
            CampaignState::Preparing | CampaignState::Running | CampaignState::Finalizing | CampaignState::Paused
        ) && home.store.transition(id, CampaignState::Interrupted).is_ok()
        {
            let _ = home.store.event(Some(id), "reconciled", "interrupted: its check's worker ended");
            campaigns.push(id.clone());
            // Explore trial ids are <campaign>-g<generation>.
            let mut misses = 0;
            for g in 1..400u64 {
                match home.store.trial(&format!("{id}-g{g}")) {
                    Ok(t) => {
                        misses = 0;
                        if t.state == "running" {
                            let _ = home.store.invalidate_trial(&t.id, "its check's worker ended mid-trial");
                        }
                    }
                    Err(_) => {
                        misses += 1;
                        if misses > 3 {
                            break;
                        }
                    }
                }
            }
        }
    }
    let removed = crate::session::gc(home).map_err(|e| format!("{e:#}"));
    json!({"campaigns_interrupted": campaigns, "resources_removed": removed.as_ref().map(|r| r.len()).ok(),
        "cleanup_error": removed.err()})
}

/// Ask a check to stop. A process worker gets SIGTERM (its own handler
/// cancels what can be cancelled, then exits); if it is still there after
/// `grace` it is killed with its whole process group, then recovered.
pub fn stop(home: &Home, id: &str, grace: Duration) -> Result<Check> {
    let mut c = get(home, id)?;
    if c.state.terminal() {
        return Ok(c);
    }
    home.store.put_kv(NS_STOP, id, now_ms().to_string().as_bytes())?;
    home.store.event(None, "check_stop_requested", id)?;
    match c.launcher.as_str() {
        "thread" => {
            if let Some(f) = threads().lock().unwrap().get(id) {
                f.store(true, Ordering::SeqCst);
            }
            Ok(c)
        }
        _ => {
            let Some(pid) = c.pid else {
                refresh(home, &mut c)?;
                return Ok(c);
            };
            // SAFETY: plain signal delivery to the worker's process group.
            unsafe {
                libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
            }
            let t0 = std::time::Instant::now();
            while pid_alive(pid) && t0.elapsed() < grace {
                std::thread::sleep(Duration::from_millis(100));
            }
            if pid_alive(pid) {
                // SAFETY: as above; the worker ignored SIGTERM for too long.
                unsafe {
                    libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
                }
                let t1 = std::time::Instant::now();
                while pid_alive(pid) && t1.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            let mut c = get(home, id)?;
            if !c.state.terminal() {
                refresh(home, &mut c)?;
            } else if c.state == CheckState::Cancelled && c.cleanup.is_none() {
                // The worker recorded its own cancellation and exited; what it
                // started is now ownerless and can be removed.
                c.cleanup = Some(recover(home, &c));
                put(home, &c)?;
            }
            Ok(c)
        }
    }
}

// ------------------------------------------------------------- the worker

static SIGNALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_term(_: libc::c_int) {
    SIGNALLED.store(true, Ordering::SeqCst);
}

pub fn append_log(home_dir: &Path, id: &str, line: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log_path(home_dir, id)) {
        let _ = writeln!(f, "{line}");
    }
}

/// Entry point of a worker process (`geo app worker <id>`). Returns the
/// process exit code.
pub fn worker_main(home_dir: &Path, id: &str) -> i32 {
    // SAFETY: installing a handler that only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_term as *const () as libc::sighandler_t);
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    let (dir, cid) = (home_dir.to_path_buf(), id.to_string());
    // Watcher: forwards a signal to the cancel flag; a step that cannot be
    // cancelled (explore, workloads, replay) is abandoned: the check is
    // recorded as cancelled and the process exits, and whoever asked for
    // Stop recovers what it owned.
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(150));
            if !SIGNALLED.load(Ordering::SeqCst) {
                continue;
            }
            c2.store(true, Ordering::SeqCst);
            let Ok(store) = geo_artifacts::Store::open(dir.join("store")) else { std::process::exit(130) };
            let cur: Option<Check> =
                store.get_kv(NS_CHECKS, &cid).ok().flatten().and_then(|b| serde_json::from_slice(&b).ok());
            let Some(mut c) = cur else { std::process::exit(130) };
            // The result is already out; only the recordings are still being saved.
            if c.state.terminal() {
                std::process::exit(130);
            }
            let current = c.steps.iter().find(|s| s.state == "running").map(|s| s.kind);
            if current.is_some_and(StepKind::cancellable) {
                // The step observes the flag and stops its own sandboxes; the
                // main thread then records the cancellation. Only a step that
                // does not come back in time is abandoned.
                std::thread::sleep(Duration::from_secs(120));
                c = match store.get_kv(NS_CHECKS, &cid).ok().flatten().and_then(|b| serde_json::from_slice(&b).ok()) {
                    Some(c) => c,
                    None => std::process::exit(130),
                };
                if c.state.terminal() {
                    std::process::exit(130);
                }
            }
            append_log(&dir, &cid, "stop requested: ending this check");
            c.state = CheckState::Cancelled;
            c.stage = "Stopped before completion".into();
            c.finished_ms = Some(now_ms());
            for s in &mut c.steps {
                if s.state == "running" || s.state == "pending" {
                    s.state = "cancelled".into();
                }
            }
            c.outcome = Some(super::outcome::classify(&c));
            let _ = store.put_kv(NS_CHECKS, &cid, &serde_json::to_vec(&c).unwrap_or_default());
            std::process::exit(130);
        }
    });
    tail_watchdog(home_dir.to_path_buf(), id.to_string());
    match run_worker_with(home_dir, id, cancel) {
        Ok(()) => 0,
        Err(e) => {
            append_log(home_dir, id, &format!("worker error: {e:#}"));
            3
        }
    }
}

/// A worker process whose result is out and that is still saving recordings gives up when it cannot finish (A2, D69):
/// after [`crate::replay::BASELINE_STALE_MS`], or as soon as the home folder is gone, its disk is full or Docker stops
/// answering. It then removes what it started (the containers carry its pid, which `session::gc` treats as gone for
/// this process) and exits. The result is already recorded, so nothing is lost but the recordings. Only for worker
/// processes: a check run as a thread of `geo ci`, the CLI or a test never exits its host process.
fn tail_watchdog(home_dir: PathBuf, id: String) {
    std::thread::spawn(move || {
        let mut n = 0u64;
        loop {
            std::thread::sleep(Duration::from_secs(5));
            n += 1;
            let Ok(store) = geo_artifacts::Store::open(home_dir.join("store")) else { continue };
            let cur: Option<Check> =
                store.get_kv(NS_CHECKS, &id).ok().flatten().and_then(|b| serde_json::from_slice(&b).ok());
            let Some(finished) = cur.filter(|c| c.state.terminal()).and_then(|c| c.finished_ms) else { continue };
            let why = if now_ms().saturating_sub(finished) > crate::replay::BASELINE_STALE_MS {
                Some(format!("saving the replays took more than {} minutes", crate::replay::BASELINE_STALE_MS / 60_000))
            } else {
                // Docker is asked every 30 seconds; the disk and the folder every 5.
                crate::replay::tail_blocker(&home_dir, n.is_multiple_of(6))
            };
            let Some(why) = why else { continue };
            append_log(&home_dir, &id, &format!("Stopped saving replays, because {why}. Removing what was started."));
            if let Ok(h) = Home::open(&home_dir) {
                let _ = crate::session::gc(&h);
            }
            std::process::exit(0);
        }
    });
}

/// How long a check's worker may be silent (its heartbeat is every 5 seconds) before `geo gc` treats it as stuck.
const HEARTBEAT_STALE_MS: u64 = 5 * 60_000;
/// How long after its result a worker may still be saving recordings before `geo gc` stops it (its own limit, plus a
/// margin so the two do not race).
const TAIL_STALE_MS: u64 = crate::replay::BASELINE_STALE_MS + 5 * 60_000;

/// Stop check workers that are stuck (A3, D69): a worker process still running long after its result (the
/// replay-saving tail never finished), or a running check whose worker stopped reporting. The pid must still be that
/// check's worker (its command line names the check), so a reused pid is never signalled. The worker's process group
/// gets SIGTERM, then SIGKILL; it releases the records lock as it exits, and its containers become ownerless, for
/// `session::gc` to remove. A running check is then recovered as interrupted. Returns what was stopped, in words.
pub fn stop_stale_workers(home: &Home) -> Vec<String> {
    let (mut stopped, mut recover_ids) = (vec![], vec![]);
    let now = now_ms();
    for c in list(home).unwrap_or_default() {
        let Some(pid) = c.pid.filter(|p| c.launcher == "process" && *p != std::process::id()) else { continue };
        if !crate::procs::alive_with(pid as i32, &c.id) {
            continue;
        }
        let why = if c.state.terminal() {
            c.finished_ms
                .filter(|f| now.saturating_sub(*f) > TAIL_STALE_MS)
                .map(|_| "its result was out long ago, and it was still saving replays")
        } else if c.state == CheckState::Running {
            heartbeat(home, &c.id)
                .filter(|b| now.saturating_sub(*b) > HEARTBEAT_STALE_MS)
                .map(|_| "it had stopped reporting progress")
        } else {
            None
        };
        let Some(why) = why else { continue };
        // SAFETY: plain signal delivery to the worker's process group, checked above to be this check's worker.
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
        }
        let t0 = std::time::Instant::now();
        while crate::procs::alive_with(pid as i32, &c.id) && t0.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(100));
        }
        if crate::procs::alive_with(pid as i32, &c.id) {
            // SAFETY: as above.
            unsafe {
                libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
            }
            let t1 = std::time::Instant::now();
            while crate::procs::alive_with(pid as i32, &c.id) && t1.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let _ = home.store.event(None, "check_worker_stopped", &format!("{} {why}", c.id));
        stopped.push(format!("worker of {} ({why})", c.id));
        if !c.state.terminal() {
            recover_ids.push(c.id.clone());
        }
    }
    for id in recover_ids {
        if let Ok(mut c) = get(home, &id) {
            let _ = refresh(home, &mut c);
        }
    }
    stopped
}

fn run_worker_with(home_dir: &Path, id: &str, cancel: Arc<AtomicBool>) -> Result<()> {
    let home = Home::open(home_dir)?;
    // Disk pressure is per check: an earlier check in this process must not fail this one.
    DISK_PRESSURE.store(false, Ordering::SeqCst);
    let mut c = get(&home, id)?;
    if c.state != CheckState::Queued {
        bail!("check {id} is {}, not queued", c.state.as_str());
    }
    c.state = CheckState::Running;
    c.pid = Some(std::process::id());
    c.started_ms = Some(now_ms());
    c.stage = "Getting ready".into();
    put(&home, &c)?;
    home.store.event(None, "check_started", id)?;
    // Heartbeat on its own connection (never touches the record).
    let beat = Arc::new(AtomicBool::new(true));
    {
        let (beat, dir, id) = (beat.clone(), home_dir.to_path_buf(), id.to_string());
        std::thread::spawn(move || {
            let Ok(store) = geo_artifacts::Store::open(dir.join("store")) else { return };
            while beat.load(Ordering::SeqCst) {
                let _ = store.put_kv(NS_HEARTBEATS, &id, now_ms().to_string().as_bytes());
                std::thread::sleep(Duration::from_secs(5));
            }
        });
    }
    let (mut c, result) = super::execute(&home, c, &cancel);
    beat.store(false, Ordering::SeqCst);
    // The disk filled up while the check ran (the reserve had to be given
    // back to record progress): the check did not finish cleanly, whatever
    // its steps report, and says so.
    let result = match result {
        Ok(()) if DISK_PRESSURE.load(Ordering::SeqCst) => Err(anyhow!(
            "No space left on device: the disk filled up while the check ran, so its results may be incomplete"
        )),
        r => r,
    };
    // A concurrent Stop may already have recorded the cancellation.
    if get(&home, id)?.state == CheckState::Cancelled {
        return Ok(());
    }
    match result {
        Ok(()) => {
            let cancelled = cancel.load(Ordering::SeqCst);
            c.state = if cancelled { CheckState::Cancelled } else { CheckState::Completed };
            if c.steps.iter().any(|s| s.state == "failed") && c.steps.iter().all(|s| s.state != "done") {
                c.state = CheckState::Failed;
            }
        }
        Err(e) => {
            c.state = CheckState::Failed;
            c.error = Some(format!("{e:#}"));
            append_log(home_dir, id, &format!("error: {e:#}"));
        }
    }
    c.finished_ms = Some(now_ms());
    c.outcome = Some(super::outcome::classify(&c));
    c.stage = super::outcome::headline(&c);
    put(&home, &c)?;
    home.store.event(None, "check_finished", &format!("{id} {}", c.state.as_str()))?;
    // The result is out. Save a recording of each problem the check confirmed, for "Check my fix" later.
    if let Some(todo) =
        home.store.get_kv(NS_BASELINES_TODO, id)?.and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok())
    {
        if DISK_PRESSURE.load(Ordering::SeqCst) {
            // The disk filled up during the check (D69): starting a new environment now could only fill it again and
            // be left behind. "Check my fix" records a replay when it needs one.
            append_log(home_dir, id, "Not saving replays: the disk filled up during the check.");
            crate::replay::clear_baselines_pending(&home, &todo);
        } else {
            append_log(home_dir, id, "Saving a replay of each problem... (you can read the result now)");
            crate::replay::record_baselines(&home, &todo, &|l| append_log(home_dir, id, l));
        }
        let _ = home.store.delete_kv(NS_BASELINES_TODO, id);
    }
    // R13: old checks are cleared automatically (at most once a day).
    crate::retention::auto(&home);
    Ok(())
}

/// Progress reporting from a running step: the log line goes to the check's
/// log (Details), a plain-language stage and counters to its record.
pub struct Progress<'a> {
    pub home: &'a Home,
    pub check: std::cell::RefCell<Check>,
    last_write: std::cell::Cell<u64>,
    /// `campaign-roots` keys that existed before this step (explore writes
    /// its campaign there before provisioning).
    known_roots: std::cell::RefCell<Option<BTreeSet<String>>>,
}

impl<'a> Progress<'a> {
    pub fn new(home: &'a Home, c: Check) -> Self {
        Progress {
            home,
            check: std::cell::RefCell::new(c),
            last_write: std::cell::Cell::new(0),
            known_roots: Default::default(),
        }
    }

    pub fn snapshot_campaigns(&self) {
        let keys = self
            .home
            .store
            .list_kv("campaign-roots")
            .map(|v| v.into_iter().map(|(k, _)| k).collect())
            .unwrap_or_default();
        *self.known_roots.borrow_mut() = Some(keys);
    }

    fn learn_campaign(&self) {
        let Some(known) = self.known_roots.borrow().clone() else { return };
        let root = self.check.borrow().root.clone();
        let Ok(rows) = self.home.store.list_kv("campaign-roots") else { return };
        let new: Vec<String> = rows
            .into_iter()
            .filter(|(k, v)| !known.contains(k) && String::from_utf8_lossy(v) == root)
            .map(|(k, _)| k)
            .collect();
        if !new.is_empty() {
            let mut c = self.check.borrow_mut();
            for k in new {
                if !c.campaigns.contains(&k) {
                    c.campaigns.push(k);
                }
            }
            *self.known_roots.borrow_mut() = None;
            let _ = put(self.home, &c);
        }
    }

    /// A line for people reading the log (the plan, step boundaries); unlike
    /// [`Progress::log`] it never changes the stage or the counters.
    pub fn note(&self, line: &str) {
        append_log(&self.home.dir, &self.check.borrow().id, line);
    }

    /// Add a plain sentence to the check's story and write the record.
    pub fn say(&self, kind: &str, text: &str) {
        let mut c = self.check.borrow_mut();
        push_story(&mut c, kind, text);
        self.last_write.set(now_ms());
        let _ = put(self.home, &c);
    }

    pub fn log(&self, line: &str) {
        append_log(&self.home.dir, &self.check.borrow().id, line);
        self.learn_campaign();
        // A run that announces its id ("run id run-…") is the check's from its first line on, so the
        // workspace can show the containers it starts while it runs.
        if let Some(id) = line.trim().strip_prefix("run id ") {
            let mut c = self.check.borrow_mut();
            if !c.campaigns.iter().any(|x| x == id) {
                c.campaigns.push(id.to_string());
                let _ = put(self.home, &c);
            }
            return;
        }
        let stage = super::outcome::humanize_log(line);
        let mut c = self.check.borrow_mut();
        // After the first run, services restart as part of each reset.
        let stage = stage.map(|(st, k)| {
            let after_first = c.progress.get("runs").and_then(|x| x.as_u64()).unwrap_or(0) > 0;
            let st = st.map(|x| {
                if after_first && (x.starts_with("Starting") || x.starts_with("Building")) {
                    "Resetting everything to a clean start for the next run".to_string()
                } else {
                    x
                }
            });
            (st, k)
        });
        let mut force = false;
        let runs_before = c.progress.get("runs").and_then(|x| x.as_u64()).unwrap_or(0);
        if let Some((kind, text)) = super::outcome::narrate(line, runs_before + 1) {
            push_story(&mut c, kind, &text);
            force = true;
        }
        if let Some((stage, counter)) = stage {
            if let Some(stage) = stage {
                force = c.stage != stage;
                c.stage = stage;
            }
            if let Some(k) = counter {
                let n = c.progress.get(k).and_then(|x| x.as_u64()).unwrap_or(0) + 1;
                if !c.progress.is_object() {
                    c.progress = json!({});
                }
                c.progress[k] = json!(n);
                force = true;
            }
        }
        let now = now_ms();
        if force || now.saturating_sub(self.last_write.get()) > 1000 {
            self.last_write.set(now);
            let _ = put(self.home, &c);
        }
    }

    pub fn set_stage(&self, stage: &str) {
        let mut c = self.check.borrow_mut();
        c.stage = stage.into();
        let _ = put(self.home, &c);
    }

    pub fn update(&self, f: impl FnOnce(&mut Check)) -> Result<()> {
        let mut c = self.check.borrow_mut();
        f(&mut c);
        put(self.home, &c)
    }

    pub fn into_check(self) -> Check {
        self.check.into_inner()
    }
}

pub fn push_story(c: &mut Check, kind: &str, text: &str) {
    // The same sentence twice in a row (a retried step, a repeated reset) is said once.
    if c.story.last().is_some_and(|e| e["text"] == text) {
        return;
    }
    c.story.push(json!({"ms": now_ms(), "kind": kind, "text": text}));
    if c.story.len() > STORY_MAX {
        let extra = c.story.len() - STORY_MAX;
        c.story.drain(..extra);
    }
}

pub fn not_found(what: &str) -> anyhow::Error {
    anyhow!("{what} not found")
}
