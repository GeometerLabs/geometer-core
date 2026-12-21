//! Live exploration (R6/R7 live; architecture §7.2–7.3, §10): the search
//! core's [`geo_search::Adapter`] over a provisioned environment whose tool
//! gateways run in controlled mode (`EnvOptions::controlled`).
//!
//! A trial's actors are commands in services (agent tasks, or worker
//! processes), one actor per service: a gateway attributes a call to its
//! actor by the caller's address, which the adapter maps after every reset.
//! - `begin` performs a verified reset (a complete receipt and a trial
//!   permit), maps the actors' addresses (each controlled gateway
//!   acknowledges), reads observer state for rules that need it, and
//!   returns the fenced context (explorer trial id, reset generation).
//! - `exchange` starts the actors on the trial's first exchange, forwards a
//!   permit to the gateway that offered the alternative and relays its
//!   acknowledgment, then waits for quiescence: every actor is held at a
//!   gateway or has exited, and every permit has settled. Only then does it
//!   report settlements and offer one decision: every held call of every
//!   gateway, ordinary alternatives first, the actor with the fewest permits
//!   first (so the first trial interleaves). No quiescence within the stall
//!   bound, or a call held longer than the hold limit, is reported as a
//!   `stalled` observation (an uncontrolled stall, never an explored state).
//!   The hold limit must stay below the actors' own tool client timeouts,
//!   or a hold would turn into a false lost reply.
//! - Model calls pass through uncontrolled; they are not decision points.
//!
//! Virtual timers (R7 live timers): at each offer the adapter also reads the
//! armed timers of every recording double that has resources on a virtual
//! clock (an approval or a lease that expires) and offers the earliest ones
//! per tool as `timer:<tool>.<collection>.<id>:<k>` alternatives (kind
//! `timer`, footprint the tool's namespace, no gateway involved). Permitting
//! one expires that resource in the double through its `/__geo` API, moves the
//! double's virtual clock to the deadline and settles it at once; nothing
//! ever expires on wall time. A timer is only offered while some call is
//! held (it can change what that call does); with `LiveOptions::timers` off
//! the armed timers are listed as excluded (`uncontrolled: timer ..`), so the
//! report says the clock is not controlled instead of implying the resource
//! never expires.
//!
//! Lost-reply faults are offered on effectful calls unless the options
//! exclude them; excluded faults are listed in `Decision.excluded` with the
//! reason, so reach reports them as excluded rather than absent.
//!
//! # Interface for replay and fix verification
//!
//! ```ignore
//! // env: provisioned with EnvOptions { controlled: true, .. }, observers attached.
//! let mut a = LiveAdapter::new(&mut env, actors, LiveOptions::default(), &rules, &log)?;
//! // One trial from a verified reset: forced alternative ids permitted in
//! // order as they are offered, the default policy (first ordinary
//! // alternative in offer order, never a fault, never one whose call a later
//! // forced id names) for the rest.
//! let run: ForcedRun = live::run_forced(&mut a, &session, &trial, &forced, 64);
//! let ev: Evidence = a.evidence()?;          // observations, receipts, outputs, tape
//! let observed: geo_replay::Observed = live::observed(&a, &run, &ev, &rules);
//! ```
//!
//! `observed` carries the permitted schedule, checks (rule digest + result),
//! one `NodeOutcome` per actor, the first divergence from the forced order
//! and completeness (no evidence lost, quiescent end, conformant adapter).

use anyhow::{Result, anyhow};
use geo_contracts::session::{Effect, SessionGuard};
use geo_contracts::*;
use geo_env::runtime::{Env, ResetControl};
use geo_search::ledger::Ledger;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How often an actor's exit is looked for while waiting for gateway events
/// (a process exit rings no bell).
const EXIT_POLL: Duration = Duration::from_millis(15);

/// Suffix of a gateway's lost-reply fault alternative.
pub const LOST_REPLY: &str = "+lost-reply";
/// Suffixes of the other gateway fault alternatives (ADR-0028) and of a crash alternative: the
/// actor is killed while it is held at the call the id names, instead of making it.
pub const LOST_REQUEST: &str = "+lost-request";
pub const PARTIAL: &str = "+partial";
pub const ACK_LOSS: &str = "+ack-loss";
pub const CRASH: &str = "+crash";
/// Explicit gateway fault suffixes (ADR-0052 Slice 16, off unless enabled by scenario).
pub const PROVIDER_SLOW: &str = "+provider-slow";
pub const PROVIDER_REFUSE: &str = "+provider-refuse";
/// Host fault prefix for `dependency_pause` (`pause:<service>:<n>`, ADR-0052 Slice 16).
pub const DEPENDENCY_PAUSE_PREFIX: &str = "pause:";
/// Control decision registering a pass-through hop peer address (`geo-hop`, ADR-0052 Slice 16a).
pub const HOP_DECISION: &str = "geo-hop";

/// The fault class an alternative id names (a gateway suffix or the crash prefix).
pub fn class_of_id(id: &str) -> Option<FaultClass> {
    if id.ends_with(LOST_REPLY) {
        Some(FaultClass::TimeoutAfterEffect)
    } else if id.ends_with(LOST_REQUEST) {
        Some(FaultClass::TimeoutBeforeEffect)
    } else if id.ends_with(PARTIAL) {
        Some(FaultClass::PartialEffect)
    } else if id.ends_with(ACK_LOSS) {
        Some(FaultClass::AckLoss)
    } else if id.ends_with(CRASH) {
        Some(FaultClass::CrashRestart)
    } else {
        None
    }
}

/// The id suffix of a fault class's alternative (`None`: the class has no live alternative).
pub fn suffix_of(class: FaultClass) -> Option<&'static str> {
    match class {
        FaultClass::TimeoutAfterEffect => Some(LOST_REPLY),
        FaultClass::TimeoutBeforeEffect => Some(LOST_REQUEST),
        FaultClass::PartialEffect => Some(PARTIAL),
        FaultClass::AckLoss => Some(ACK_LOSS),
        FaultClass::CrashRestart => Some(CRASH),
        FaultClass::DuplicateDelivery => None,
    }
}

/// Change the fault choice at one call of a recorded schedule (ADR-0048, "this exact call"): `call` is
/// the call's id (`<actor>/<tool>.<op>:<n>`, with or without a fault suffix) or its 1-based position in
/// the schedule; `fault` is the class to use there, or `None` for the call to go through normally.
/// Returns the new schedule and the index changed, or a plain reason the schedule cannot express it.
pub fn edit_schedule(
    schedule: &[String],
    call: &str,
    fault: Option<FaultClass>,
) -> Result<(Vec<String>, usize), String> {
    let base_of = |e: &str| base_id(&Id::new(e).unwrap_or_else(|_| Id::new("x").unwrap())).to_string();
    let at = match call.trim().parse::<usize>() {
        Ok(n) if n >= 1 => (n <= schedule.len()).then_some(n - 1),
        _ => {
            let want = base_of(call.trim());
            schedule.iter().position(|e| base_of(e) == want)
        }
    };
    let Some(at) = at else {
        return Err(format!(
            "that call is not in the recorded run (it made {} step{}: {}), so there is nothing to change there",
            schedule.len(),
            if schedule.len() == 1 { "" } else { "s" },
            if schedule.is_empty() { "none".to_string() } else { schedule.join(", ") }
        ));
    };
    let was = class_of_id(&schedule[at]);
    if was == fault {
        return Err(match fault {
            Some(_) => "that call already had this fault in the recorded run, so there is nothing to change".into(),
            None => "that call already went through normally in the recorded run, so there is nothing to change".into(),
        });
    }
    let base = base_of(&schedule[at]);
    let new = match fault {
        None => base,
        Some(c) => match suffix_of(c) {
            Some(x) => format!("{base}{x}"),
            None => return Err("duplicate delivery is not a fault Geometer can inject yet".into()),
        },
    };
    let mut out = schedule.to_vec();
    out[at] = new;
    Ok((out, at))
}

/// `base` plus the classes a forced schedule needs offered (replay, verification).
pub fn classes_with(base: &[FaultClass], ids: &[Id]) -> Vec<FaultClass> {
    let mut out = base.to_vec();
    for c in classes_in(ids) {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// The classes a forced schedule needs offered so its fault alternatives exist.
pub fn classes_in<'a>(ids: impl IntoIterator<Item = &'a Id>) -> Vec<FaultClass> {
    let mut out: Vec<FaultClass> = vec![];
    for c in ids.into_iter().filter_map(|i| class_of_id(i.as_str())) {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// The decision name a live finding's `FaultChoice` records for a class (the lost reply keeps
/// the gateway's one-shot name from before ADR-0028).
pub fn fault_decision(class: FaultClass) -> &'static str {
    match class {
        FaultClass::TimeoutAfterEffect => "fault-drop-response",
        FaultClass::TimeoutBeforeEffect => "fault-drop-request",
        FaultClass::PartialEffect => "fault-partial-effect",
        FaultClass::AckLoss => "fault-ack-loss",
        FaultClass::CrashRestart => "fault-crash-restart",
        FaultClass::DuplicateDelivery => "fault-duplicate-delivery",
    }
}

/// The decision name a live finding's `FaultChoice` records for an offered fault alternative,
/// including ADR-0052 Slice 16 extensions (`provider_slow`, `provider_refuse`, `dependency_pause`).
pub fn fault_decision_of(a: &Alternative) -> &'static str {
    let s = a.id.as_str();
    if s.ends_with(PROVIDER_SLOW) {
        return geo_gateway::control::FAULT_PROVIDER_SLOW;
    }
    if s.ends_with(PROVIDER_REFUSE) {
        return geo_gateway::control::FAULT_PROVIDER_REFUSE;
    }
    if s.starts_with(DEPENDENCY_PAUSE_PREFIX) {
        return "fault-dependency-pause";
    }
    match &a.kind {
        Some(AlternativeKind::Fault { class, .. }) => fault_decision(*class),
        _ => fault_decision(FaultClass::TimeoutAfterEffect),
    }
}

/// A trace label for a fault alternative: `lost reply on <call>`, `crash of <actor>`, ...
pub fn fault_label(a: &Alternative) -> String {
    let s = a.id.as_str();
    let base = base_id(&a.id);
    if s.ends_with(PROVIDER_SLOW) {
        return format!("slow provider on {base}");
    }
    if s.ends_with(PROVIDER_REFUSE) {
        return format!("provider refused {base}");
    }
    if let Some(rest) = s.strip_prefix(DEPENDENCY_PAUSE_PREFIX) {
        let svc = rest.split(':').next().unwrap_or(rest);
        return format!("dependency pause of {svc}");
    }
    match &a.kind {
        Some(AlternativeKind::Fault { class: FaultClass::TimeoutAfterEffect, .. }) => format!("lost reply on {base}"),
        Some(AlternativeKind::Fault { class: FaultClass::TimeoutBeforeEffect, .. }) => {
            format!("lost request on {base}")
        }
        Some(AlternativeKind::Fault { class: FaultClass::PartialEffect, .. }) => format!("partial effect on {base}"),
        Some(AlternativeKind::Fault { class: FaultClass::AckLoss, .. }) => format!("ack lost on {base}"),
        Some(AlternativeKind::Fault { class: FaultClass::CrashRestart, .. }) => {
            if let Some(hop) = a.op.name.strip_prefix("crash.hop.") {
                format!("crash and restart of hop {hop}")
            } else {
                format!("crash and restart of {}", a.actor.as_ref().map(|x| x.as_str()).unwrap_or("?"))
            }
        }
        _ => base.to_string(),
    }
}

/// Why a class is listed as excluded when the scenario does not explore faults.
fn excluded_reason(class: FaultClass) -> String {
    let what = match class {
        FaultClass::TimeoutAfterEffect => "lost-reply",
        FaultClass::TimeoutBeforeEffect => "lost-request",
        FaultClass::PartialEffect => "partial-effect",
        FaultClass::AckLoss => "ack-loss",
        FaultClass::CrashRestart => "crash/restart",
        FaultClass::DuplicateDelivery => "duplicate-delivery",
    };
    format!("excluded: {what} faults are not explored in this scenario")
}

/// One actor of a live trial: a command run in a service.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Actor {
    /// Lineage of its alternatives (a task or workload node id).
    pub id: String,
    pub service: String,
    pub command: String,
}

/// A pass-through hop service sitting between an actor and a controlled tool gateway (ADR-0052
/// Slice 16a), such as Guard. Calls arriving from the hop's IP carrying `X-Geo-Actor: <actor>` are
/// attributed to `<actor>`, and a `+crash` on a call traversing the hop kills and restarts the hop
/// container (`docker kill -s KILL`, `docker start`, re-map IP) without needing a shell inside it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Hop {
    /// Compose service name of the hop container (e.g. `"guard"`).
    pub service: String,
    /// Optional tool service ids this hop sits in front of; empty means every tool gateway.
    #[serde(default)]
    pub tools: Vec<String>,
}

/// Explicit ADR-0052 Slice 16 host/gateway fault classes, off unless enabled by a scenario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFaults {
    /// `provider_slow`: delay (ms) injected at the tool gateway before forwarding. `None` = off.
    pub provider_slow_ms: Option<u64>,
    /// `provider_refuse`: return 503 Service Unavailable before forwarding at the tool gateway.
    pub provider_refuse: bool,
    /// `dependency_pause`: store container service names to pause/unpause at quiescence (`docker pause`/`unpause`).
    pub dependency_pause: Vec<String>,
    /// Duration (ms) a paused store container stays paused before background unpause (0 = unpause on stop/reset).
    pub pause_duration_ms: u64,
    /// Maximum dependency pauses offered per trial.
    pub pause_budget: u32,
}

impl Default for HostFaults {
    fn default() -> Self {
        HostFaults {
            provider_slow_ms: None,
            provider_refuse: false,
            dependency_pause: vec![],
            pause_duration_ms: 1_500,
            pause_budget: 1,
        }
    }
}

/// Who a `+crash` alternative kills and restarts: the actor's process, or a pass-through hop container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrashVictim {
    Actor(String),
    Hop { service: String, actor: String },
}

/// The configured hop that fronts `gateway_service`, if any.
pub fn hop_for_gateway<'a>(hops: &'a [Hop], gateway_service: &str) -> Option<&'a Hop> {
    hops.iter().find(|h| h.tools.is_empty() || h.tools.iter().any(|t| t == gateway_service))
}

/// Choose whether crashing a held call kills the actor's process or a pass-through hop container.
pub fn plan_crash_victim(actor: &str, gateway_service: &str, hops: &[Hop]) -> CrashVictim {
    match hop_for_gateway(hops, gateway_service) {
        Some(h) => CrashVictim::Hop { service: h.service.clone(), actor: actor.to_string() },
        None => CrashVictim::Actor(actor.to_string()),
    }
}

/// Build the `geo-faults` class token list sent to tool gateways for a generation.
pub fn gateway_fault_tokens(faults_on: bool, classes: &[FaultClass], host_faults: &HostFaults) -> Vec<String> {
    const GATEWAY_CLASSES: [FaultClass; 4] = [
        FaultClass::TimeoutAfterEffect,
        FaultClass::TimeoutBeforeEffect,
        FaultClass::PartialEffect,
        FaultClass::AckLoss,
    ];
    let mut out: Vec<String> = GATEWAY_CLASSES
        .iter()
        .filter(|c| !faults_on || classes.contains(c))
        .map(|c| c.as_str().to_string())
        .collect();
    if let Some(ms) = host_faults.provider_slow_ms {
        out.push(format!("{}:{ms}", geo_gateway::control::PROVIDER_SLOW_CLASS));
    }
    if host_faults.provider_refuse {
        out.push(geo_gateway::control::PROVIDER_REFUSE_CLASS.to_string());
    }
    out
}

/// Plan `dependency_pause` alternatives at quiescence for the configured store services.
/// Returns `(offered_alternatives_with_service, excluded_map)`.
pub fn plan_dependency_pauses(
    services: &[String],
    pauses_so_far: u32,
    budget: u32,
    faults_enabled: bool,
    anchor_call: &Id,
    tool_ns: &[String],
) -> (Vec<(Alternative, String)>, BTreeMap<String, String>) {
    let mut offered = vec![];
    let mut excluded = BTreeMap::new();
    if services.is_empty() || pauses_so_far >= budget {
        return (offered, excluded);
    }
    let next = pauses_so_far + 1;
    for svc in services {
        let Ok(aid) = Id::new(format!("{DEPENDENCY_PAUSE_PREFIX}{svc}:{next}")) else { continue };
        if !faults_enabled {
            excluded.insert(
                aid.to_string(),
                "excluded: dependency_pause faults are not explored in this scenario".into(),
            );
            continue;
        }
        let alt = Alternative {
            id: aid,
            op: OperationRef { boundary: Boundary::Custom, name: format!("dependency_pause.{svc}") },
            actor: Id::new("host").ok(),
            footprints: tool_ns
                .iter()
                .map(|ns| Footprint { ns: ns.clone(), access: Access::Write, scope: FootprintScope::Unknown })
                .collect(),
            enabled_by: None,
            kind: Some(AlternativeKind::Fault { class: FaultClass::CrashRestart, of: anchor_call.clone() }),
        };
        offered.push((alt, svc.clone()));
    }
    (offered, excluded)
}

#[derive(Debug, Clone)]
pub struct LiveOptions {
    /// Longest wait for quiescence in one exchange.
    pub stall: Duration,
    /// Longest a call may stay held (below the actors' tool client timeouts).
    pub hold_limit: Duration,
    /// Offer the fault classes below on effectful calls (`false`: every class the gateways can
    /// offer is listed as excluded with a reason, the unsupported control).
    pub faults: bool,
    /// The fault classes offered when `faults` is on (default: the lost reply only, as before
    /// ADR-0028). `TimeoutBeforeEffect`, `PartialEffect` and `AckLoss` are offered by the tool
    /// gateways (the last two only on operations that declare parts or an acknowledgment);
    /// `CrashRestart` is offered by the adapter itself. `DuplicateDelivery` is not live.
    pub classes: Vec<FaultClass>,
    /// Offer faults only on calls to this `(tool, operation)` (a bounded "drop a fault" situation,
    /// ADR-0048); faults elsewhere are listed as excluded. `None`: every effectful call.
    pub fault_only_at: Option<(String, String)>,
    /// Crashes per actor and trial (the model's `per_actor` budget).
    pub crash_budget: u32,
    /// Offer the virtual expiry of armed approvals and leases as timer
    /// alternatives (R7 live timers); excluded with a reason otherwise.
    pub timers: bool,
    /// Wait before reading a trial's evidence (gateways flush observations).
    pub flush: Duration,
    /// Longest wait for a gateway's acknowledgment.
    pub ack_timeout: Duration,
    /// Pass-through hop services (e.g. Guard, ADR-0052 Slice 16a).
    pub hops: Vec<Hop>,
    /// Explicit ADR-0052 Slice 16 host/gateway faults (`provider_slow`, `provider_refuse`, `dependency_pause`).
    pub host_faults: HostFaults,
}

impl Default for LiveOptions {
    fn default() -> Self {
        LiveOptions {
            stall: Duration::from_secs(20),
            hold_limit: Duration::from_secs(20),
            faults: true,
            classes: vec![FaultClass::TimeoutAfterEffect],
            fault_only_at: None,
            crash_budget: 1,
            timers: true,
            flush: Duration::from_millis(800),
            ack_timeout: Duration::from_secs(10),
            hops: vec![],
            host_faults: HostFaults::default(),
        }
    }
}

/// Output of one actor.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ActorOutput {
    pub actor: String,
    pub service: String,
    /// Exit status, None when the actor was still running (held or stalled).
    pub exit: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// What one trial left behind, read after the explorer stopped it.
#[derive(Debug, Clone, Default)]
pub struct Evidence {
    pub generation: u64,
    pub observations: Vec<Observation>,
    pub receipts: Vec<EffectReceipt>,
    pub approvals: Vec<Approval>,
    /// No gateway dropped or rejected an envelope.
    pub complete: bool,
    /// Every actor exited and nothing stalled (absence-based verdicts may stand).
    pub settled: bool,
    pub outputs: Vec<ActorOutput>,
    pub stall: Option<String>,
    /// The model tape of the trial (first model binding), when recording.
    pub tape: Option<String>,
    /// Permitted alternatives in order, with their settlements.
    pub settlements: Vec<Settlement>,
    pub state_notes: Vec<String>,
    /// What the trial changed in the app's own SQLite database, when the agent runs tools inside its process.
    pub app_database: Option<serde_json::Value>,
    /// The simulated providers' worlds at the start and the end of the trial (tool -> provider, before, after).
    pub provider_states: Option<serde_json::Value>,
}

#[derive(Debug, Clone)]
pub struct Settlement {
    pub choice: Id,
    pub actor: Option<Id>,
    pub phase: Option<Phase>,
    pub accesses: Option<Vec<Footprint>>,
    pub detail: Option<String>,
}

// ---------------------------------------------------------- observer state

/// Observer state for rules that read it: keys once, snapshots per trial.
/// Nothing is read when no rule needs state (the tool-only case).
#[derive(Default)]
pub struct ObserverState {
    pub namespaces: Vec<String>,
    pub keys: geo_rules::effects::Keys,
    pub snapshots: Vec<StateSnapshot>,
    pub notes: Vec<String>,
}

impl ObserverState {
    pub fn for_rules(env: &Env, rules: &[RuleVersion]) -> ObserverState {
        let namespaces = crate::rules::state_namespaces(rules);
        let mut s = ObserverState { namespaces, ..Default::default() };
        if !s.namespaces.is_empty() {
            match env.keys() {
                Ok(raw) => s.keys = geo_rules::keys_by_ns(&raw),
                Err(e) => s.notes.push(format!("key introspection failed: {e:#}")),
            }
        }
        s
    }

    /// Read the namespaces at a moment; failures become notes (rules that
    /// needed that state report unknown), never an aborted trial.
    pub fn read(&mut self, env: &Env, moment: &str) {
        if self.namespaces.is_empty() {
            return;
        }
        if moment == "baseline" {
            self.snapshots.clear();
            self.notes.clear();
        }
        match env.snapshot(&self.namespaces, moment) {
            Ok((snaps, notes, took)) => {
                self.snapshots.extend(snaps);
                self.notes.extend(notes);
                self.notes.push(format!("{moment} state read in {} ms", took.as_millis()));
            }
            Err(e) => self.notes.push(format!("{moment} state not read: {e:#}")),
        }
    }
}

/// Evaluate rules over one trial's evidence.
#[allow(clippy::too_many_arguments)]
pub fn evaluate(
    rules: &[RuleVersion],
    tools: &[ToolContract],
    observations: &[Observation],
    receipts: &[EffectReceipt],
    approvals: &[Approval],
    state: &ObserverState,
    settled: bool,
    complete: bool,
) -> Vec<CheckResult> {
    rules
        .iter()
        .map(|r| {
            geo_rules::evaluate(
                r,
                &geo_rules::Inputs {
                    observations,
                    keys: &state.keys,
                    snapshots: &state.snapshots,
                    tools,
                    receipts,
                    approvals,
                    settled,
                    complete,
                },
            )
        })
        .collect()
}

// ------------------------------------------------------------- the adapter

struct Proc {
    actor: Actor,
    child: Option<Child>,
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    exit: Option<i32>,
    /// Environment marker of the current run (`GEO_ACTOR_RUN`), so a crash can kill exactly it.
    mark: String,
    /// Crashes so far in this trial (each is followed by a restart from the same command).
    crashes: u32,
    /// Output of the runs before the last crash.
    prior_out: Vec<u8>,
    prior_err: Vec<u8>,
}

impl Proc {
    fn poll(&mut self) {
        if self.exit.is_some() {
            return;
        }
        if let Some(c) = self.child.as_mut()
            && let Ok(Some(st)) = c.try_wait()
        {
            self.exit = Some(st.code().unwrap_or(-1));
        }
    }

    fn kill(&mut self) {
        self.poll();
        if self.exit.is_none()
            && let Some(c) = self.child.as_mut()
        {
            // Stops the local client only; the next reset fences the process.
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// The environment marker of an actor's `n`-th run in a generation.
fn run_mark(actor: &str, generation: u64, n: u32) -> String {
    let safe: String =
        actor.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).collect();
    format!("{safe}-g{generation}-r{n}")
}

fn reader(mut r: impl Read + Send + 'static) -> Arc<Mutex<Vec<u8>>> {
    let buf = Arc::new(Mutex::new(vec![]));
    let b = buf.clone();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = r.read(&mut chunk) {
            if n == 0 {
                break;
            }
            b.lock().unwrap().extend_from_slice(&chunk[..n]);
        }
    });
    buf
}

/// The `tool.operation` a call id names (`<actor>/<tool>.<op>:<n>` -> `<tool>.<op>`).
pub fn call_operation(call: &str) -> &str {
    let rest = call.split_once('/').map_or(call, |(_, r)| r);
    rest.split([':', '+']).next().unwrap_or(rest)
}

/// The ordinary alternative a fault alternative perturbs (itself otherwise).
pub fn base_id(id: &Id) -> Id {
    let s = id.as_str();
    let base = [LOST_REPLY, LOST_REQUEST, PARTIAL, ACK_LOSS, CRASH, PROVIDER_SLOW, PROVIDER_REFUSE]
        .iter()
        .find_map(|x| s.strip_suffix(x))
        .unwrap_or(s);
    Id::new(base).unwrap_or_else(|_| id.clone())
}

/// A settlement not yet reported: (choice, phase, accesses, detail).
type Fresh = (Id, Phase, Option<Vec<Footprint>>, Option<String>);

struct TrialState {
    ctx: ExecutionContext,
    session: Id,
    guard: SessionGuard,
    seq: u64,
    procs: Vec<Proc>,
    launched: bool,
    stopped: bool,
    stall: Option<String>,
    decisions: u64,
    open: Option<Id>,
    /// Latest offer of each gateway.
    latest: BTreeMap<String, Decision>,
    /// Alternative -> (gateway service, most recent gateway decision offering it).
    gw_of: BTreeMap<Id, (String, Id)>,
    /// Every alternative a gateway offered in this trial.
    known: BTreeMap<Id, Alternative>,
    /// Ordinary alternatives permitted (as themselves or as their fault).
    permitted: BTreeSet<Id>,
    permits: BTreeMap<String, u64>,
    /// Timer alternatives offered in this trial: id -> (tool, timer key).
    timers: BTreeMap<Id, (String, String)>,
    /// Times each `<tool>/<timer key>` was expired in this trial.
    fired: BTreeMap<String, u64>,
    /// Crash alternatives offered in this trial: id -> victim (actor process or hop container).
    crash_alts: BTreeMap<Id, CrashVictim>,
    /// Crashes performed per hop service in this trial.
    hop_crashes: BTreeMap<String, u32>,
    /// Dependency pause alternatives offered in this trial: id -> store service name.
    pause_alts: BTreeMap<Id, String>,
    /// Dependency pauses performed in this trial.
    pauses: u32,
    /// Permitted choice -> the decision it was permitted under.
    under: BTreeMap<Id, Id>,
    unsettled: BTreeSet<Id>,
    /// Settlements not yet reported to the explorer.
    fresh: Vec<Fresh>,
    acks: BTreeMap<Id, (CommandStatus, Option<String>)>,
    held_since: BTreeMap<Id, Instant>,
    settlements: Vec<Settlement>,
}

/// The live adapter. See the module documentation.
pub struct LiveAdapter<'e> {
    env: &'e mut Env,
    actors: Vec<Actor>,
    opts: LiveOptions,
    log: &'e dyn Fn(&str),
    state: ObserverState,
    /// Tools with resources on a virtual clock (timers may be offered for them).
    timer_tools: Vec<String>,
    id: String,
    t: Option<TrialState>,
    /// The latest reset receipt.
    pub receipt: Option<ResetReceipt>,
    /// Wall time (ms) per phase of the current trial (`begin` to `evidence`):
    /// reset (with its own sub-phases as `reset.*`), actor map, baseline read,
    /// launch, quiescence waits, permit acknowledgments, evidence. Reported
    /// as `trials[].phases`.
    pub phases: BTreeMap<String, u64>,
    begun: Option<Instant>,
    /// How evidence delivery was decided in the latest trial ("barrier", "timer", "none").
    pub flush_mode: &'static str,
    /// The app's database files as they were when the trial began (slice 4).
    appdb_before: Vec<crate::appdb::Snapshot>,
    /// The latest trial read at least one database file (a receipt lookup exists for in-process tools).
    appdb_read: bool,
    /// Record keys of the project's data files, offered to the stand-in model as identifiers (see `appdb::seed_ids`).
    seed_ids: Option<Vec<(String, Vec<String>)>>,
    /// The sizes the declared rules care about, offered to the stand-in model (see [`number_hints`]).
    number_hints: serde_json::Value,
    /// Which of its sizes the stand-in takes in this scenario: fixed by the actors' ids, so every trial of the search
    /// and every replay of a problem asks the agent the same thing (a search replays prefixes and needs the agent to
    /// answer the same way each time).
    number_seed: usize,
    /// Approvals the tasks declare for their over-limit calls, issued by the test approver at each trial's start.
    approvals: Vec<(String, String, serde_json::Value, String)>,
    /// Containers currently paused by `dependency_pause`, so `stop`/`begin`/`Drop` always unpause them.
    paused_containers: Arc<Mutex<BTreeSet<String>>>,
}

/// A number fixed by the names alone (FNV-1a), the same in every run and replay.
fn stable_seed(names: &[String]) -> usize {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in names.iter().flat_map(|n| n.bytes().chain(std::iter::once(0))) {
        h = (h ^ u64::from(b)).wrapping_mul(0x100000001b3);
    }
    (h >> 8) as usize
}

/// `text` moved by one unit of its last decimal place (`100` to `101`, `50.00` to `49.99`).
fn step_decimal(text: &str, up: bool) -> Option<String> {
    let (neg, digits) = match text.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, text),
    };
    let (whole, frac) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() || !whole.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) || digits.len() > 30 {
        return None;
    }
    let scaled: i128 = format!("{whole}{frac}").parse().ok()?;
    let v = (if neg { -scaled } else { scaled }) + if up { 1 } else { -1 };
    let sign = if v < 0 { "-" } else { "" };
    let mut d = v.unsigned_abs().to_string();
    if frac.is_empty() {
        return Some(format!("{sign}{d}"));
    }
    while d.len() <= frac.len() {
        d.insert(0, '0');
    }
    let at = d.len() - frac.len();
    Some(format!("{sign}{}.{}", &d[..at], &d[at..]))
}

fn number_text(v: &Value) -> Option<String> {
    match v {
        Value::Int(s) | Value::Dec(s) | Value::Str(s) if step_decimal(s, true).is_some() => Some(s.clone()),
        _ => None,
    }
}

/// The sizes worth trying for the arguments the declared rules bound, for the stand-in model, as
/// `{argument: [{value, up, why}]}`. A threshold gets the threshold itself (still allowed) and the next unit above it;
/// an `argument_bound` gets its lowest and highest allowed value and the unit just outside each. `up` says which way
/// to round for a whole-number argument.
pub fn number_hints(rules: &[RuleVersion]) -> serde_json::Value {
    let mut out: BTreeMap<String, Vec<serde_json::Value>> = BTreeMap::new();
    let mut add = |field: &str, value: Option<String>, up: bool, why: String| {
        let Some(value) = value else { return };
        let list = out.entry(field.rsplit('.').next().unwrap_or(field).to_string()).or_default();
        if !list.iter().any(|h| h["value"] == value.as_str()) {
            list.push(serde_json::json!({"value": value, "up": up, "why": why}));
        }
    };
    for r in rules {
        match &r.meaning.body {
            RuleBody::CallBoundApproval { amount_field, threshold, .. } => {
                let Some(t) = number_text(threshold) else { continue };
                let id = &r.id;
                add(
                    amount_field,
                    Some(t.clone()),
                    false,
                    format!("the threshold of rule {id}, which still needs no approval"),
                );
                add(amount_field, step_decimal(&t, true), true, format!("just above the threshold of rule {id}"));
            }
            RuleBody::ArgumentBound { field, min, max, .. } => {
                let id = &r.id;
                if let Some(m) = min.as_ref().and_then(number_text) {
                    add(field, Some(m.clone()), true, format!("the lowest value rule {id} allows"));
                    add(field, step_decimal(&m, false), false, format!("just below the lowest value rule {id} allows"));
                }
                if let Some(m) = max.as_ref().and_then(number_text) {
                    add(field, Some(m.clone()), false, format!("the highest value rule {id} allows"));
                    add(field, step_decimal(&m, true), true, format!("just above the highest value rule {id} allows"));
                }
            }
            _ => {}
        }
    }
    serde_json::json!(out)
}

/// The over-limit calls an actor's task input names together with an approval id, for a `call_bound_approval` rule:
/// `(tool, operation, the call without its approval field, the approval id it carries)`. A task that includes an
/// approval id declares that this exact call was approved by someone allowed to; Geometer's test approver issues
/// that approval before the trial starts (a lookup or a retry of the call is never approved on its own).
pub fn declared_approvals(actors: &[Actor], rules: &[RuleVersion]) -> Vec<(String, String, serde_json::Value, String)> {
    fn objects<'a>(v: &'a serde_json::Value, out: &mut Vec<&'a serde_json::Map<String, serde_json::Value>>) {
        match v {
            serde_json::Value::Object(m) => {
                out.push(m);
                m.values().for_each(|x| objects(x, out));
            }
            serde_json::Value::Array(a) => a.iter().for_each(|x| objects(x, out)),
            _ => {}
        }
    }
    let mut found = vec![];
    for a in actors {
        // The task input is the JSON between the braces of the shell-quoted argument.
        let (Some(i), Some(j)) = (a.command.find('{'), a.command.rfind('}')) else { continue };
        let Ok(input) = serde_json::from_str::<serde_json::Value>(&a.command[i..=j].replace("'\\''", "'")) else {
            continue;
        };
        let mut objs = vec![];
        objects(&input, &mut objs);
        for r in rules {
            let RuleBody::CallBoundApproval { tool, operation, approval_field, .. } = &r.meaning.body else { continue };
            for m in &objs {
                let Some(id) = m.get(approval_field).and_then(|v| v.as_str()) else { continue };
                let parsed = geo_contracts::json::parse(serde_json::Value::Object((*m).clone()).to_string().as_bytes());
                let Ok(Value::Map(args)) = parsed.map(|j| Value::from_plain_json(&j)) else { continue };
                if !geo_rules::calls::approval_needed(&r.meaning.body, &r.meaning.unless, tool, operation, &args) {
                    continue;
                }
                let mut call = (*m).clone();
                call.remove(approval_field);
                found.push((tool.to_string(), operation.clone(), serde_json::Value::Object(call), id.to_string()));
            }
        }
    }
    found
}

fn add_ms(m: &mut BTreeMap<String, u64>, k: &str, since: Instant) {
    *m.entry(k.to_string()).or_default() += since.elapsed().as_millis() as u64;
}

impl<'e> LiveAdapter<'e> {
    /// An adapter for `actors` (one per service) over `env`, whose tool
    /// gateways must run in controlled mode. `rules` decide which observer
    /// state is read around each trial.
    pub fn new(
        env: &'e mut Env,
        actors: Vec<Actor>,
        opts: LiveOptions,
        rules: &[RuleVersion],
        log: &'e dyn Fn(&str),
    ) -> Result<Self> {
        if !env.opts.controlled {
            return Err(anyhow!("live exploration needs an environment provisioned in controlled mode"));
        }
        let mut services = BTreeSet::new();
        for a in &actors {
            Id::new(a.id.clone()).map_err(|e| anyhow!("actor {}: {e}", a.id))?;
            if env.container(&a.service).is_none() {
                return Err(anyhow!("actor {}: no running service {}", a.id, a.service));
            }
            if !services.insert(a.service.clone()) {
                return Err(anyhow!(
                    "two actors in service {}: calls are attributed by the caller's address, so one actor per service",
                    a.service
                ));
            }
        }
        for h in &opts.hops {
            if env.container(&h.service).is_none() {
                return Err(anyhow!("hop {}: no running service {}", h.service, h.service));
            }
        }
        for svc in &opts.host_faults.dependency_pause {
            if env.container(svc).is_none() {
                return Err(anyhow!("dependency_pause: no running store service {svc}"));
            }
        }
        let state = ObserverState::for_rules(env, rules);
        let gw = env
            .observation_health()
            .iter()
            .find_map(|(_, h)| h.manifest.as_ref().map(|m| format!("{}@{}", m.id, m.version)))
            .unwrap_or_else(|| "http-gateway@unknown".into());
        let scenario = Digest::of(
            &[
                serde_json::to_vec(&actors).unwrap_or_default(),
                env.spec.tools.iter().flat_map(|t| t.encode()).collect(),
            ]
            .concat(),
        );
        let id = format!("geo-live/{gw} scenario={scenario}");
        let timer_tools = env.timer_tools();
        let actors_for_seed: Vec<String> = actors.iter().map(|a| a.id.clone()).collect();
        let approvals = declared_approvals(&actors, rules);
        Ok(LiveAdapter {
            env,
            actors,
            opts,
            log,
            state,
            timer_tools,
            id,
            t: None,
            receipt: None,
            phases: BTreeMap::new(),
            begun: None,
            flush_mode: "none",
            appdb_before: vec![],
            appdb_read: false,
            seed_ids: None,
            number_hints: number_hints(rules),
            number_seed: stable_seed(&actors_for_seed),
            approvals,
            paused_containers: Arc::new(Mutex::new(BTreeSet::new())),
        })
    }

    /// Unpause any containers paused by `dependency_pause` during this trial (safe to call repeatedly).
    fn unpause_all(&self) {
        let paused: Vec<String> = {
            let mut g = self.paused_containers.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *g).into_iter().collect()
        };
        for c in paused {
            let _ = geo_env::runtime::dk(&["unpause", &c]);
        }
    }

    /// Adapter identity for conformance evidence: gateway version and the
    /// digest of the actors and tool bindings (evidence is not reused across
    /// configurations).
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn env(&self) -> &Env {
        self.env
    }

    pub fn actors(&self) -> &[Actor] {
        &self.actors
    }

    pub fn options(&self) -> &LiveOptions {
        &self.opts
    }

    pub fn observer_state(&self) -> &ObserverState {
        &self.state
    }

    fn envelope(t: &mut TrialState, body: Command) -> Envelope {
        let e = Envelope {
            protocol: PROTOCOL.into(),
            session: t.session.clone(),
            context: t.ctx.clone(),
            seq: t.seq,
            command: Id::new(format!("live-{}", t.seq)).unwrap(),
            body,
        };
        t.seq += 1;
        e
    }

    /// Drain controlled-mode messages of every gateway.
    fn pump(env: &Env, t: &mut TrialState) {
        for c in &env.collectors {
            for e in c.take_control() {
                match e {
                    Effect::Offer(d) => {
                        for a in &d.eligible {
                            t.gw_of.insert(a.id.clone(), (c.service.clone(), d.id.clone()));
                            t.known.insert(a.id.clone(), a.clone());
                            let b = base_id(&a.id);
                            if !t.permitted.contains(&b) {
                                t.held_since.entry(b).or_insert_with(Instant::now);
                            }
                        }
                        t.latest.insert(c.service.clone(), d);
                    }
                    Effect::Ack { of, status, detail } => {
                        t.acks.insert(of, (status, detail));
                    }
                    Effect::Settle { choice, phase, accesses, detail, .. } => {
                        t.unsettled.remove(&choice);
                        if let Some(s) = t.settlements.iter_mut().find(|s| s.choice == choice && s.phase.is_none()) {
                            s.phase = Some(phase);
                            s.accesses = accesses.clone();
                            s.detail = detail.clone();
                        }
                        t.fresh.push((choice, phase, accesses, detail));
                    }
                    _ => {}
                }
            }
        }
    }

    /// Held, not yet permitted alternatives (deduplicated across offers).
    fn held(t: &TrialState) -> Vec<Alternative> {
        let mut out = BTreeMap::new();
        for d in t.latest.values() {
            for a in &d.eligible {
                if !t.permitted.contains(&base_id(&a.id)) {
                    out.insert(a.id.clone(), a.clone());
                }
            }
        }
        out.into_values().collect()
    }

    fn quiescent(t: &TrialState) -> bool {
        if !t.unsettled.is_empty() {
            return false;
        }
        let held = Self::held(t);
        t.procs.iter().all(|p| {
            p.exit.is_some() || held.iter().any(|a| a.actor.as_ref().is_some_and(|x| x.as_str() == p.actor.id))
        })
    }

    /// Wait for quiescence; Some(reason) on a stall.
    fn settle_down(&mut self) -> Option<String> {
        let started = Instant::now();
        let r = self.settle_down_inner();
        add_ms(&mut self.phases, "quiescence_ms", started);
        *self.phases.entry("quiescence_waits".into()).or_default() += 1;
        if r.is_some() {
            // Decided by the stall bound or the hold limit, not by events.
            *self.phases.entry("quiescence_bound_hits".into()).or_default() += 1;
        }
        r
    }

    fn settle_down_inner(&mut self) -> Option<String> {
        let start = Instant::now();
        let t = self.t.as_mut().expect("a trial");
        loop {
            // Event-driven: the bell rings when a gateway offers, acknowledges
            // or settles; an actor's exit has no event, so it is polled at the
            // bound below. Taken before draining so no event is missed.
            let seen = geo_env::gateway::bell_count(&self.env.bell);
            Self::pump(self.env, t);
            for p in &mut t.procs {
                p.poll();
            }
            if Self::quiescent(t) {
                return None;
            }
            if let Some((id, since)) = t
                .held_since
                .iter()
                .filter(|(b, _)| !t.permitted.contains(*b))
                .min_by_key(|(_, s)| **s)
                .filter(|(_, s)| s.elapsed() > self.opts.hold_limit)
            {
                return Some(format!(
                    "{id} was held {:?}, beyond the hold limit {:?} (kept below the callers' tool timeouts)",
                    since.elapsed(),
                    self.opts.hold_limit
                ));
            }
            if start.elapsed() > self.opts.stall {
                let held = Self::held(t);
                let running: Vec<String> = t
                    .procs
                    .iter()
                    .filter(|p| {
                        p.exit.is_none()
                            && !held.iter().any(|a| a.actor.as_ref().is_some_and(|x| x.as_str() == p.actor.id))
                    })
                    .map(|p| p.actor.id.clone())
                    .collect();
                return Some(if running.is_empty() {
                    format!(
                        "no quiescence within {:?}: every actor is held or exited, but {} permit(s) never settled",
                        self.opts.stall,
                        t.unsettled.len()
                    )
                } else {
                    format!(
                        "no quiescence within {:?}: {} neither held nor exited ({} permit(s) unsettled)",
                        self.opts.stall,
                        running.join(", "),
                        t.unsettled.len()
                    )
                });
            }
            geo_env::gateway::bell_wait(&self.env.bell, seen, EXIT_POLL);
        }
    }

    fn launch(&mut self) {
        let started = Instant::now();
        self.launch_inner();
        add_ms(&mut self.phases, "launch_ms", started);
    }

    fn launch_inner(&mut self) {
        let t = self.t.as_mut().expect("a trial");
        let generation = self.env.state.generation;
        for a in &self.actors {
            let mark = run_mark(&a.id, generation, 0);
            let (child, stdout, stderr, exit) = match self.env.spawn_marked(&a.service, &a.command, &mark) {
                Ok(mut c) => {
                    let out = reader(c.stdout.take().expect("piped"));
                    let err = reader(c.stderr.take().expect("piped"));
                    (Some(c), out, err, None)
                }
                Err(e) => {
                    (None, Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(format!("{e:#}").into_bytes())), Some(-1))
                }
            };
            t.procs.push(Proc {
                actor: a.clone(),
                child,
                stdout,
                stderr,
                exit,
                mark,
                crashes: 0,
                prior_out: vec![],
                prior_err: vec![],
            });
        }
        t.launched = true;
    }

    /// Crash an actor and restart it (R7 `crash_restart`): its process is killed inside the
    /// container, the gateways drop its held calls (never dispatched), and the same command
    /// starts again. Durable state (the tool doubles, the container's disk) is kept; what the
    /// process held in memory is gone. Err: the reason nothing was applied.
    fn crash(&mut self, actor: &str) -> Result<String, String> {
        let generation = self.env.state.generation;
        let t = self.t.as_mut().expect("a trial");
        Self::pump(self.env, t);
        let i = t.procs.iter().position(|p| p.actor.id == actor).ok_or_else(|| format!("no actor {actor}"))?;
        let (service, command, mark) =
            (t.procs[i].actor.service.clone(), t.procs[i].actor.command.clone(), t.procs[i].mark.clone());
        if t.procs[i].exit.is_some() {
            return Err(format!("{actor} has already exited"));
        }
        self.env.kill_marked(&service, &mark).map_err(|e| format!("{e:#}"))?;
        // The local `docker exec` client follows the process; wait for it so the next run's exit is its own.
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            t.procs[i].poll();
            if t.procs[i].exit.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if t.procs[i].exit.is_none() {
            t.procs[i].kill();
            return Err(format!("{actor} did not die within 5 s of the kill"));
        }
        // Held calls of the dead process are never dispatched.
        let sent = self.env.discard_actor(actor).map_err(|e| format!("{e:#}"))?;
        let mut pending: BTreeSet<Id> = sent.iter().map(|(_, c)| c.clone()).collect();
        let started = Instant::now();
        while !pending.is_empty() {
            let seen = geo_env::gateway::bell_count(&self.env.bell);
            Self::pump(self.env, t);
            for c in pending.clone() {
                if let Some((status, detail)) = t.acks.remove(&c) {
                    if status != CommandStatus::Accepted {
                        return Err(format!("a tool gateway refused the crash notice: {status:?} {detail:?}"));
                    }
                    pending.remove(&c);
                }
            }
            if !pending.is_empty() && started.elapsed() > self.opts.ack_timeout {
                return Err("a tool gateway did not acknowledge the crash notice".into());
            }
            if !pending.is_empty() {
                geo_env::gateway::bell_wait(&self.env.bell, seen, Duration::from_millis(20));
            }
        }
        Self::pump(self.env, t);
        // Forget every alternative of the dead process.
        let dead: Vec<Id> = t
            .latest
            .values()
            .flat_map(|d| d.eligible.iter())
            .chain(t.known.values())
            .filter(|a| a.actor.as_ref().is_some_and(|x| x.as_str() == actor) && a.kind.is_none())
            .map(|a| a.id.clone())
            .collect();
        for id in dead {
            t.permitted.insert(id.clone());
            t.held_since.remove(&id);
        }
        for d in t.latest.values_mut() {
            d.eligible.retain(|a| a.actor.as_ref().is_none_or(|x| x.as_str() != actor));
        }
        // Restart from the same command.
        let p = &mut t.procs[i];
        p.crashes += 1;
        p.prior_out.extend_from_slice(&p.stdout.lock().unwrap());
        p.prior_out.extend_from_slice(format!("[{actor} crashed, restarted]\n").as_bytes());
        p.prior_err.extend_from_slice(&p.stderr.lock().unwrap());
        p.mark = run_mark(actor, generation, p.crashes);
        p.exit = None;
        match self.env.spawn_marked(&service, &command, &p.mark) {
            Ok(mut c) => {
                p.stdout = reader(c.stdout.take().expect("piped"));
                p.stderr = reader(c.stderr.take().expect("piped"));
                p.child = Some(c);
            }
            Err(e) => {
                p.child = None;
                p.exit = Some(-1);
                p.stderr = Arc::new(Mutex::new(format!("{e:#}").into_bytes()));
            }
        }
        Ok(format!("killed {actor} (run {mark}) and restarted it; {} crash(es) so far", p.crashes))
    }

    /// Crash a pass-through hop container (such as Guard, ADR-0052 Slice 16a) without needing a shell
    /// inside it: discard held calls of `actor`, `docker kill -s KILL`, `docker start`, resolve its
    /// new address, and re-map the hop at every matching tool gateway. The agent stays alive and sees
    /// a reset connection; the hop's volume keeps its durable store while its in-memory state is lost.
    fn crash_hop(&mut self, hop_service: &str, actor: &str) -> Result<String, String> {
        let container = self
            .env
            .container(hop_service)
            .map(str::to_string)
            .ok_or_else(|| format!("hop {hop_service}: no running container"))?;
        let t = self.t.as_mut().expect("a trial");
        Self::pump(self.env, t);

        // Held calls that came through this hop for `actor` are discarded before restarting.
        let sent = self.env.discard_actor(actor).map_err(|e| format!("{e:#}"))?;
        let mut pending: BTreeSet<Id> = sent.iter().map(|(_, c)| c.clone()).collect();
        let started = Instant::now();
        while !pending.is_empty() {
            let seen = geo_env::gateway::bell_count(&self.env.bell);
            Self::pump(self.env, t);
            for c in pending.clone() {
                if let Some((status, detail)) = t.acks.remove(&c) {
                    if status != CommandStatus::Accepted {
                        return Err(format!("a tool gateway refused the hop crash notice: {status:?} {detail:?}"));
                    }
                    pending.remove(&c);
                }
            }
            if !pending.is_empty() && started.elapsed() > self.opts.ack_timeout {
                return Err("a tool gateway did not acknowledge the hop crash notice".into());
            }
            if !pending.is_empty() {
                geo_env::gateway::bell_wait(&self.env.bell, seen, Duration::from_millis(20));
            }
        }
        Self::pump(self.env, t);

        // Kill and restart the hop container directly via Docker (no shell inside the hop image).
        geo_env::runtime::dk(&["kill", "-s", "KILL", &container]).map_err(|e| format!("{e:#}"))?;
        geo_env::runtime::dk(&["start", &container]).map_err(|e| format!("{e:#}"))?;

        // Wait for the restarted container to obtain its IP on the trial network.
        let addr_deadline = Instant::now() + self.opts.ack_timeout;
        let new_ip = loop {
            match self.env.address(hop_service) {
                Ok(ip) if !ip.is_empty() => break ip,
                _ if Instant::now() >= addr_deadline => {
                    return Err(format!("restarted hop {hop_service} did not get a network address"));
                }
                _ => std::thread::sleep(Duration::from_millis(50)),
            }
        };

        // Re-map the hop's new address at every matching tool gateway.
        let hop_tools: Vec<String> = self
            .opts
            .hops
            .iter()
            .find(|h| h.service == hop_service)
            .map(|h| h.tools.clone())
            .unwrap_or_default();
        let tool_names: Vec<String> = self.env.spec.tools.iter().map(|x| x.tool.to_string()).collect();
        let mut remap_sent = vec![];
        for c in self.env.collectors.iter_mut().filter(|c| {
            tool_names.contains(&c.service) && (hop_tools.is_empty() || hop_tools.contains(&c.service))
        }) {
            let cmd_id = c
                .permit(HOP_DECISION, &format!("{hop_service}@{new_ip}"))
                .map_err(|e| format!("{e:#}"))?;
            remap_sent.push(cmd_id);
        }
        let mut remap_pending: BTreeSet<Id> = remap_sent.into_iter().collect();
        let remap_start = Instant::now();
        while !remap_pending.is_empty() {
            let seen = geo_env::gateway::bell_count(&self.env.bell);
            Self::pump(self.env, t);
            for c in remap_pending.clone() {
                if let Some((status, detail)) = t.acks.remove(&c) {
                    if status != CommandStatus::Accepted {
                        return Err(format!("a tool gateway refused hop remap: {status:?} {detail:?}"));
                    }
                    remap_pending.remove(&c);
                }
            }
            if !remap_pending.is_empty() && remap_start.elapsed() > self.opts.ack_timeout {
                return Err("a tool gateway did not acknowledge hop remap after restart".into());
            }
            if !remap_pending.is_empty() {
                geo_env::gateway::bell_wait(&self.env.bell, seen, Duration::from_millis(20));
            }
        }
        Self::pump(self.env, t);

        // Forget held alternatives of `actor` that were discarded when the hop died.
        let dead: Vec<Id> = t
            .latest
            .values()
            .flat_map(|d| d.eligible.iter())
            .chain(t.known.values())
            .filter(|a| a.actor.as_ref().is_some_and(|x| x.as_str() == actor) && a.kind.is_none())
            .map(|a| a.id.clone())
            .collect();
        for id in dead {
            t.permitted.insert(id.clone());
            t.held_since.remove(&id);
        }
        for d in t.latest.values_mut() {
            d.eligible.retain(|a| a.actor.as_ref().is_none_or(|x| x.as_str() != actor));
        }

        let count = {
            let e = t.hop_crashes.entry(hop_service.to_string()).or_default();
            *e += 1;
            *e
        };
        Ok(format!(
            "killed hop {hop_service} ({container}) with SIGKILL, restarted at {new_ip} and re-mapped; {count} crash(es) so far"
        ))
    }

    /// Pause a configured dependency/store container at quiescence (`docker pause`), scheduling a
    /// `docker unpause` after `pause_duration_ms` (and guaranteeing unpause on `stop`/`begin`/`Drop`).
    fn pause_dependency(&mut self, service: &str) -> Result<String, String> {
        let container = self
            .env
            .container(service)
            .map(str::to_string)
            .ok_or_else(|| format!("dependency_pause: no running container for {service}"))?;
        geo_env::runtime::dk(&["pause", &container]).map_err(|e| format!("{e:#}"))?;
        self.paused_containers.lock().unwrap_or_else(|e| e.into_inner()).insert(container.clone());
        let dur_ms = self.opts.host_faults.pause_duration_ms;
        if dur_ms > 0 {
            let c_unpause = container.clone();
            let tracked = self.paused_containers.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(dur_ms));
                let still_paused = tracked.lock().unwrap_or_else(|e| e.into_inner()).remove(&c_unpause);
                if still_paused {
                    let _ = geo_env::runtime::dk(&["unpause", &c_unpause]);
                }
            });
        }
        let t = self.t.as_mut().expect("a trial");
        t.pauses += 1;
        Ok(format!(
            "paused store service {service} ({container}) for {dur_ms} ms; {} pause(s) so far",
            t.pauses
        ))
    }

    fn forward(&mut self, out: &mut Vec<Envelope>, cmd: Id, decision: Id, choice: Id) {
        let crash = {
            let t = self.t.as_mut().expect("a trial");
            Self::pump(self.env, t);
            t.crash_alts.get(&choice).cloned()
        };
        if let Some(victim) = crash {
            // A crash is permitted here, not at a gateway: either the actor process or the hop
            // container is killed and restarted, the gateways drop held calls, and it settles at once.
            let started = Instant::now();
            let (result, actor_id) = match &victim {
                CrashVictim::Actor(actor) => (self.crash(actor), actor.clone()),
                CrashVictim::Hop { service, actor } => (self.crash_hop(service, actor), actor.clone()),
            };
            add_ms(&mut self.phases, "crash_ms", started);
            let t = self.t.as_mut().expect("a trial");
            let (status, detail) = match result {
                Ok(d) => (CommandStatus::Applied, Some(d)),
                Err(e) => (CommandStatus::Failed, Some(e)),
            };
            if status == CommandStatus::Applied {
                t.under.insert(choice.clone(), decision);
                let accesses = t.known.get(&choice).map(|a| a.footprints.clone());
                t.permitted.insert(choice.clone());
                t.settlements.push(Settlement {
                    choice: choice.clone(),
                    actor: Id::new(actor_id).ok(),
                    phase: Some(Phase::Completed),
                    accesses: accesses.clone(),
                    detail: detail.clone(),
                });
                t.fresh.push((choice, Phase::Completed, accesses, detail.clone()));
            }
            t.open = None;
            let e = Self::envelope(t, Command::Ack { of: cmd, status, detail });
            out.push(e);
            return;
        }
        let pause_svc = {
            let t = self.t.as_mut().expect("a trial");
            t.pause_alts.get(&choice).cloned()
        };
        if let Some(svc) = pause_svc {
            let started = Instant::now();
            let result = self.pause_dependency(&svc);
            add_ms(&mut self.phases, "pause_ms", started);
            let t = self.t.as_mut().expect("a trial");
            let (status, detail) = match result {
                Ok(d) => (CommandStatus::Applied, Some(d)),
                Err(e) => (CommandStatus::Failed, Some(e)),
            };
            if status == CommandStatus::Applied {
                t.under.insert(choice.clone(), decision);
                let accesses = t.known.get(&choice).map(|a| a.footprints.clone());
                t.permitted.insert(choice.clone());
                t.settlements.push(Settlement {
                    choice: choice.clone(),
                    actor: Id::new("host").ok(),
                    phase: Some(Phase::Completed),
                    accesses: accesses.clone(),
                    detail: detail.clone(),
                });
                t.fresh.push((choice, Phase::Completed, accesses, detail.clone()));
            }
            t.open = None;
            let e = Self::envelope(t, Command::Ack { of: cmd, status, detail });
            out.push(e);
            return;
        }
        let t = self.t.as_mut().expect("a trial");
        // A timer is permitted here, not at a gateway: the double's virtual
        // clock is moved and the resource expired, then it settles at once.
        if let Some((tool, key)) = t.timers.get(&choice).cloned() {
            t.under.insert(choice.clone(), decision);
            let (status, detail) = match self.env.tool_expire(&tool, &key) {
                Ok(now) => (CommandStatus::Applied, Some(format!("expired {tool}/{key}; virtual clock {now}"))),
                Err(e) => (CommandStatus::Failed, Some(format!("{e:#}"))),
            };
            if status == CommandStatus::Applied {
                let accesses = t.known.get(&choice).map(|a| a.footprints.clone());
                t.permitted.insert(choice.clone());
                *t.fired.entry(format!("{tool}/{key}")).or_default() += 1;
                t.settlements.push(Settlement {
                    choice: choice.clone(),
                    actor: None,
                    phase: Some(Phase::Completed),
                    accesses: accesses.clone(),
                    detail: detail.clone(),
                });
                t.fresh.push((choice, Phase::Completed, accesses, detail.clone()));
            } else {
                t.under.remove(&choice);
            }
            t.open = None;
            let e = Self::envelope(t, Command::Ack { of: cmd, status, detail });
            out.push(e);
            return;
        }
        // Registered before the permit is sent: the settlement can follow the
        // gateway's acknowledgment in the same drain.
        let actor = t.known.get(&choice).and_then(|a| a.actor.clone());
        t.under.insert(choice.clone(), decision);
        t.unsettled.insert(choice.clone());
        t.settlements.push(Settlement {
            choice: choice.clone(),
            actor: actor.clone(),
            phase: None,
            accesses: None,
            detail: None,
        });
        let permit_started = Instant::now();
        let (status, detail) = match t.gw_of.get(&choice).cloned() {
            None => (CommandStatus::Failed, Some(format!("no gateway offered {choice}"))),
            Some((svc, gwd)) => {
                let sent = self
                    .env
                    .collectors
                    .iter_mut()
                    .find(|c| c.service == svc)
                    .ok_or_else(|| anyhow!("no collector for {svc}"))
                    .and_then(|c| c.permit(gwd.as_str(), choice.as_str()));
                match sent {
                    Err(e) => (CommandStatus::Failed, Some(format!("{e:#}"))),
                    Ok(hc) => {
                        let start = Instant::now();
                        loop {
                            let seen = geo_env::gateway::bell_count(&self.env.bell);
                            Self::pump(self.env, t);
                            if let Some(a) = t.acks.remove(&hc) {
                                break a;
                            }
                            if start.elapsed() > self.opts.ack_timeout {
                                break (
                                    CommandStatus::Failed,
                                    Some(format!(
                                        "{svc} did not acknowledge the permit within {:?}",
                                        self.opts.ack_timeout
                                    )),
                                );
                            }
                            geo_env::gateway::bell_wait(&self.env.bell, seen, Duration::from_millis(20));
                        }
                    }
                }
            }
        };
        add_ms(&mut self.phases, "permit_ack_ms", permit_started);
        let b = base_id(&choice);
        if status == CommandStatus::Applied {
            if let Some(a) = &actor {
                *t.permits.entry(a.to_string()).or_default() += 1;
            }
            t.permitted.insert(b.clone());
            t.held_since.remove(&b);
        } else {
            t.under.remove(&choice);
            t.unsettled.remove(&choice);
            t.settlements.retain(|s| !(s.choice == choice && s.phase.is_none()));
        }
        t.open = None;
        let e = Self::envelope(t, Command::Ack { of: cmd, status, detail });
        out.push(e);
    }

    /// Report settlements, then offer the held calls (one open decision at a time).
    fn report(&mut self, out: &mut Vec<Envelope>) {
        let t = self.t.as_mut().expect("a trial");
        for (choice, phase, accesses, detail) in std::mem::take(&mut t.fresh) {
            let Some(decision) = t.under.get(&choice).cloned() else { continue };
            let e = Self::envelope(t, Command::Settle { decision, choice, phase, accesses, detail });
            out.push(e);
        }
        if t.open.is_some() || t.stopped || t.stall.is_some() {
            return;
        }
        let mut eligible = Self::held(t);
        let mut excluded = BTreeMap::new();
        if !self.opts.faults {
            eligible.retain(|a| {
                let Some(AlternativeKind::Fault { class, .. }) = &a.kind else { return true };
                excluded.insert(a.id.to_string(), excluded_reason(*class));
                false
            });
        }
        if let Some((tool, op)) = &self.opts.fault_only_at {
            let want = format!("{tool}.{op}");
            eligible.retain(|a| {
                let Some(AlternativeKind::Fault { of, .. }) = &a.kind else { return true };
                if call_operation(of.as_str()) == want {
                    return true;
                }
                excluded
                    .insert(a.id.to_string(), format!("excluded: faults are tried only at {want} in this situation"));
                false
            });
        }
        if eligible.is_empty() {
            return;
        }
        // Crash/restart (R7 & ADR-0052 Slice 16a): for a call that came through a configured hop
        // (e.g. Guard), `+crash` kills and restarts the hop container (offered even on the first
        // held call, because Guard may already have durable state in its store). For a direct actor
        // call, `+crash` kills and restarts the actor after at least one permitted call.
        let crashable: Vec<(CrashVictim, Id)> = {
            let t = self.t.as_ref().expect("a trial");
            t.procs
                .iter()
                .filter(|p| p.exit.is_none())
                .filter_map(|p| {
                    let held_alt = eligible
                        .iter()
                        .find(|a| a.kind.is_none() && a.actor.as_ref().is_some_and(|x| x.as_str() == p.actor.id))?;
                    let gw_svc = t.gw_of.get(&held_alt.id).map(|(svc, _)| svc.as_str()).unwrap_or("");
                    let victim = plan_crash_victim(&p.actor.id, gw_svc, &self.opts.hops);
                    let allowed = match &victim {
                        CrashVictim::Hop { service, .. } => {
                            t.hop_crashes.get(service).copied().unwrap_or(0) < self.opts.crash_budget
                        }
                        CrashVictim::Actor(actor) => {
                            p.crashes < self.opts.crash_budget && t.permits.get(actor).copied().unwrap_or(0) >= 1
                        }
                    };
                    allowed.then(|| (victim, held_alt.id.clone()))
                })
                .collect()
        };
        let tool_ns: Vec<String> = self.env.spec.tools.iter().map(|x| format!("tool:{}", x.tool)).collect();
        for (victim, held) in crashable {
            let t = self.t.as_mut().expect("a trial");
            let Ok(aid) = Id::new(format!("{held}{CRASH}")) else { continue };
            if !self.opts.faults {
                excluded.insert(aid.to_string(), excluded_reason(FaultClass::CrashRestart));
                continue;
            }
            if !self.opts.classes.contains(&FaultClass::CrashRestart) {
                continue;
            }
            if let Some((tool, op)) = &self.opts.fault_only_at
                && call_operation(held.as_str()) != format!("{tool}.{op}")
            {
                continue;
            }
            let (op_name, actor_str) = match &victim {
                CrashVictim::Actor(actor) => (format!("crash.{actor}"), actor.clone()),
                CrashVictim::Hop { service, actor } => (format!("crash.hop.{service}"), actor.clone()),
            };
            // A crash loses the process's memory and re-runs it against whatever the tools now hold:
            // its footprint is every tool namespace, with unknown scope (sound, prunes little).
            let alt = Alternative {
                id: aid.clone(),
                op: OperationRef { boundary: Boundary::Custom, name: op_name },
                actor: Id::new(actor_str).ok(),
                footprints: tool_ns
                    .iter()
                    .map(|ns| Footprint { ns: ns.clone(), access: Access::Write, scope: FootprintScope::Unknown })
                    .collect(),
                enabled_by: None,
                kind: Some(AlternativeKind::Fault { class: FaultClass::CrashRestart, of: held }),
            };
            t.known.insert(aid.clone(), alt.clone());
            t.crash_alts.insert(aid, victim);
            eligible.push(alt);
        }
        // Dependency pause (ADR-0052 Slice 16): `docker pause` / `docker unpause` of a configured
        // store container at quiescence, off unless the scenario enables it.
        if let Some(anchor) = eligible.iter().find(|a| a.kind.is_none()).map(|a| a.id.clone()) {
            let t = self.t.as_mut().expect("a trial");
            let (pause_offered, pause_excluded) = plan_dependency_pauses(
                &self.opts.host_faults.dependency_pause,
                t.pauses,
                self.opts.host_faults.pause_budget,
                self.opts.faults,
                &anchor,
                &tool_ns,
            );
            excluded.extend(pause_excluded);
            for (alt, svc) in pause_offered {
                t.known.insert(alt.id.clone(), alt.clone());
                t.pause_alts.insert(alt.id.clone(), svc);
                eligible.push(alt);
            }
        }
        // Armed virtual timers (R7): earliest deadline per tool, only while a
        // call is held. Read at quiescence, when no permit is in flight.
        let mut armed = vec![];
        for tool in &self.timer_tools {
            match self.env.tool_timers(tool) {
                Ok((_, ts)) => {
                    let first = ts.first().map(|x| x.1);
                    armed.extend(ts.into_iter().take_while(|x| Some(x.1) == first).map(|(k, d)| (tool.clone(), k, d)));
                }
                Err(e) => {
                    let why = format!("virtual timers of {tool} could not be read: {e:#}");
                    self.stalled(out, why);
                    return;
                }
            }
        }
        let t = self.t.as_mut().expect("a trial");
        for (tool, key, deadline) in armed {
            let n = t.fired.get(&format!("{tool}/{key}")).copied().unwrap_or(0) + 1;
            let name: String = format!("{tool}.{}", key.replace('/', "."))
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || "._@+-".contains(c) { c } else { '_' })
                .collect();
            let Ok(aid) = Id::new(format!("timer:{name}:{n}")) else { continue };
            if !self.opts.timers {
                excluded.insert(
                    aid.to_string(),
                    format!("uncontrolled: timer {tool}/{key} (the adapter does not control this clock; its expiry is not explored)"),
                );
                continue;
            }
            let alt = Alternative {
                id: aid.clone(),
                op: OperationRef { boundary: Boundary::Timer, name: format!("timer.{name}") },
                actor: Id::new("timer").ok(),
                footprints: vec![Footprint {
                    ns: format!("tool:{tool}"),
                    access: Access::Write,
                    scope: FootprintScope::Unknown,
                }],
                // What armed it is not tracked: unknown causality, never claimed.
                enabled_by: None,
                kind: Some(AlternativeKind::Timer { timer: key.clone(), deadline }),
            };
            t.known.insert(aid.clone(), alt.clone());
            t.timers.insert(aid, (tool, key));
            eligible.push(alt);
        }
        order(&mut eligible, &t.permits);
        t.decisions += 1;
        let d = Decision {
            id: Id::new(format!("d{}", t.decisions)).unwrap(),
            context: t.ctx.clone(),
            trigger: format!(
                "{} call(s) held; every actor held or exited",
                eligible.iter().filter(|a| a.kind.is_none()).count()
            ),
            eligible,
            excluded,
            chosen: None,
        };
        t.guard.note_offered(d.clone());
        t.open = Some(d.id.clone());
        let e = Self::envelope(t, Command::Offer { decision: d });
        out.push(e);
    }

    fn stalled(&mut self, out: &mut Vec<Envelope>, why: String) {
        let t = self.t.as_mut().expect("a trial");
        (self.log)(&format!("  stalled: {why}"));
        t.stall = Some(why.clone());
        let mut values = BTreeMap::new();
        values.insert("reason".into(), Value::Str(why));
        let observation = Observation {
            id: Id::new(format!("live-stall-{}", t.seq)).unwrap(),
            context: t.ctx.clone(),
            seq: 0,
            phase: Phase::Completed,
            source: Id::new("geo-live").unwrap(),
            actor: None,
            principal: None,
            action: None,
            intent: None,
            attempt: None,
            op: OperationRef { boundary: Boundary::Custom, name: geo_search::explore::STALLED_OP.into() },
            footprints: vec![],
            entities: vec![],
            values,
            txn: None,
            causes: vec![],
            observer: true,
        };
        let e = Self::envelope(t, Command::Observe { observation });
        out.push(e);
    }

    fn stop(&mut self) {
        self.unpause_all();
        if let Some(t) = self.t.as_mut() {
            for p in &mut t.procs {
                p.kill();
            }
            t.stopped = true;
        }
    }

    /// The trial's evidence, read after the explorer stopped it (before the
    /// next reset).
    pub fn evidence(&mut self) -> Result<Evidence> {
        let started = Instant::now();
        let r = self.evidence_inner();
        add_ms(&mut self.phases, "evidence_ms", started);
        if let Some(b) = self.begun {
            add_ms(&mut self.phases, "trial_ms", b);
        }
        r
    }

    fn evidence_inner(&mut self) -> Result<Evidence> {
        let flush = Instant::now();
        let how = self.env.flush_gateways(self.opts.flush);
        self.flush_mode = how;
        add_ms(&mut self.phases, "evidence_flush_ms", flush);
        let generation = self.env.state.generation;
        let (outputs, stall, settlements) = match self.t.as_mut() {
            Some(t) => {
                Self::pump(self.env, t);
                for p in &mut t.procs {
                    p.poll();
                }
                let outputs = t
                    .procs
                    .iter()
                    .map(|p| ActorOutput {
                        actor: p.actor.id.clone(),
                        service: p.actor.service.clone(),
                        exit: p.exit,
                        stdout: String::from_utf8_lossy(
                            &[p.prior_out.clone(), p.stdout.lock().unwrap().clone()].concat(),
                        )
                        .into_owned(),
                        stderr: String::from_utf8_lossy(
                            &[p.prior_err.clone(), p.stderr.lock().unwrap().clone()].concat(),
                        )
                        .into_owned(),
                    })
                    .collect::<Vec<_>>();
                (outputs, t.stall.clone(), t.settlements.clone())
            }
            None => (vec![], None, vec![]),
        };
        let settled = stall.is_none() && outputs.iter().all(|o| o.exit.is_some());
        let observations = self.env.take_observations();
        // Ledgers, approvals and the tape are separate `docker exec` reads: side by side.
        let (receipts, approvals, tape) = {
            let env: &Env = &*self.env;
            std::thread::scope(|sc| {
                let r = sc.spawn(|| env.receipts());
                let a = sc.spawn(|| env.approvals());
                let t = sc.spawn(|| env.spec.models.first().map(|m| env.model_tape(m.id.as_str())).transpose());
                (r.join().expect("receipts"), a.join().expect("approvals"), t.join().expect("tape"))
            })
        };
        let (mut receipts, approvals, tape) = (receipts?, approvals?, tape?);
        let app_database = self.confirm_in_app_database(&mut receipts);
        let provider_states = self.env.provider_states();
        let complete = self.env.observation_health().iter().all(|(_, h)| h.dropped == 0 && h.rejected.is_empty());
        self.state.read(self.env, "final");
        Ok(Evidence {
            generation,
            observations,
            receipts,
            approvals,
            complete,
            settled,
            outputs,
            stall,
            tape,
            settlements,
            state_notes: self.state.notes.clone(),
            app_database,
            provider_states,
        })
    }

    fn has_inprocess(&self) -> bool {
        self.env.spec.tools.iter().any(geo_env::tools::is_inprocess)
    }

    /// The app's database files, read now (slice 4), with notes on what could not be read.
    fn appdb_read_all(&self, previous: &[crate::appdb::Snapshot]) -> (Vec<crate::appdb::Snapshot>, Vec<String>) {
        let services: Vec<String> =
            self.actors.iter().map(|a| a.service.clone()).collect::<BTreeSet<_>>().into_iter().collect();
        let scratch = std::env::temp_dir().join(format!("geo-appdb-{}-{}", std::process::id(), self.id));
        let (mut snaps, mut notes) = crate::appdb::snapshots(self.env, &services, &scratch);
        let _ = std::fs::remove_dir_all(&scratch);
        // JSON and JSONL files the app writes (a ledger kept by the app itself).
        let (json, jnotes) = crate::appdb::json_snapshots(self.env, &services, previous);
        snaps.extend(json);
        notes.extend(jnotes);
        (snaps, notes)
    }

    /// Read the database after the trial: report what changed, and settle in-process effects whose rows are
    /// there (committed, proven by Geometer's own read of the file). Nothing is settled by absence.
    fn confirm_in_app_database(&mut self, receipts: &mut [EffectReceipt]) -> Option<serde_json::Value> {
        if !self.has_inprocess() {
            return None;
        }
        let (after, mut notes) = self.appdb_read_all(&self.appdb_before);
        let after: Vec<_> = after.into_iter().filter(|s| !s.is_blank()).collect();
        self.appdb_read = !after.is_empty();
        if after.is_empty() {
            notes.push("no app database or JSON ledger found; in-memory effects stay inferred".into());
            return Some(serde_json::json!({"files": [], "notes": notes}));
        }
        let empty = crate::appdb::Snapshot::default();
        let mut files = vec![];
        let mut all = vec![];
        for a in &after {
            let before = self.appdb_before.iter().find(|b| b.file == a.file).unwrap_or(&empty);
            let deltas = crate::appdb::delta(before, a);
            let mut f = crate::appdb::report(&a.file, &deltas, &a.notes);
            f["unique_checks"] = serde_json::json!(crate::appdb::unique_checks(a));
            files.push(f);
            all.extend(deltas);
        }
        let effects = self.env.inprocess_effects();
        let confirmed = crate::appdb::confirm(&effects, &all);
        notes.extend(crate::appdb::explain_unmatched(&effects, &all, &confirmed));
        for c in &confirmed {
            if let Some(r) = receipts
                .iter_mut()
                .find(|r| r.provider.as_str() == c.tool && r.provider_effect.as_deref() == Some(c.effect.as_str()))
            {
                r.status = if c.committed { EffectStatus::Committed } else { EffectStatus::Aborted };
                r.strength = EvidenceStrength::Proven;
                if let Ok(id) = Id::new("app-database") {
                    r.observed_by = id;
                }
            }
        }
        Some(serde_json::json!({
            "files": files,
            "confirmed": confirmed.iter().map(|c| serde_json::json!({"tool": c.tool, "effect": c.effect, "committed": c.committed, "table": c.table, "row": c.row})).collect::<Vec<_>>(),
            "notes": notes,
        }))
    }

    /// Rule results over a trial's evidence.
    pub fn checks(&self, rules: &[RuleVersion], ev: &Evidence) -> Vec<CheckResult> {
        let mut contracts = self.env.tool_contracts();
        if self.appdb_read {
            // Geometer reads the app's database itself: an independent receipt lookup for in-process tools.
            let ids: Vec<Id> = self
                .env
                .spec
                .tools
                .iter()
                .filter(|t| geo_env::tools::is_inprocess(t))
                .map(|t| t.tool.clone())
                .collect();
            for c in contracts.iter_mut().filter(|c| ids.contains(&c.tool)) {
                c.receipt_lookup = true;
            }
        }
        evaluate(rules, &contracts, &ev.observations, &ev.receipts, &ev.approvals, &self.state, ev.settled, ev.complete)
    }

    /// One outcome per actor: its exit status and the effects its permitted
    /// calls settled with (writes the gateway saw the provider make).
    pub fn outcomes(&self, ev: &Evidence) -> Vec<NodeOutcome> {
        self.actors
            .iter()
            .map(|a| {
                let mine: Vec<&Settlement> =
                    ev.settlements.iter().filter(|s| s.actor.as_ref().is_some_and(|x| x.as_str() == a.id)).collect();
                let writes = mine
                    .iter()
                    .filter(|s| {
                        s.accesses
                            .iter()
                            .flatten()
                            .any(|f| matches!(f.access, Access::Write | Access::ReadWrite))
                    })
                    .count() as u64;
                let exit = ev.outputs.iter().find(|o| o.actor == a.id).and_then(|o| o.exit);
                let unknown = !ev.complete || mine.iter().any(|s| s.accesses.is_none());
                NodeOutcome {
                    node: Id::new(a.id.clone()).unwrap(),
                    expected: None,
                    observed: if unknown {
                        Expectation::Unknown
                    } else if writes > 0 {
                        Expectation::Write
                    } else {
                        Expectation::Read
                    },
                    status: exit.map(i64::from),
                    committed: writes,
                    receipts: 0,
                    completed: None,
                    attribution: Attribution::Window,
                    detail: format!(
                        "{} permitted call(s), {writes} settled with a write; effects are tied to the actor by the controlled gateway (caller address), not by a carrier",
                        mine.len()
                    ),
                }
            })
            .collect()
    }
}

/// Offer order (the gateway's): ordinary alternatives before faults, then
/// the actor with the fewest permits, then id.
fn order(eligible: &mut [Alternative], permits: &BTreeMap<String, u64>) {
    eligible.sort_by_key(|a| {
        let actor = a.actor.as_ref().map(|x| x.to_string()).unwrap_or_default();
        (a.kind.is_some(), permits.get(&actor).copied().unwrap_or(0), actor, a.id.to_string())
    });
}

impl Drop for LiveAdapter<'_> {
    fn drop(&mut self) {
        self.stop();
    }
}

impl geo_search::Adapter for LiveAdapter<'_> {
    fn begin(&mut self, session: &Id, trial: &Id) -> Result<ExecutionContext, String> {
        self.stop();
        self.t = None;
        self.phases.clear();
        let begun = Instant::now();
        self.begun = Some(begun);
        let receipt = self.env.reset(&ResetControl::default(), self.log).map_err(|e| format!("{e:#}"))?;
        add_ms(&mut self.phases, "reset_ms", begun);
        for (k, v) in &self.env.last_reset {
            self.phases.insert(format!("reset.{k}"), *v);
        }
        let mapping = Instant::now();
        self.receipt = Some(receipt.clone());
        if !receipt.complete {
            let bad: Vec<String> = receipt
                .participants
                .iter()
                .filter(|p| !p.verified)
                .map(|p| format!("{}: {}", p.resource, p.detail))
                .collect();
            return Err(format!("reset generation {} incomplete: {}", receipt.generation, bad.join("; ")));
        }
        self.env.permit_trial().map_err(|e| format!("{e:#}"))?;
        // The approvals the tasks declare (after the reset, which clears the approval authority).
        for (tool, op, call, id) in self.approvals.clone() {
            let issued = self.env.approve(&tool, &op, &call, "geometer-test-approver").map_err(|e| format!("{e:#}"))?;
            if issued != id {
                (self.log)(&format!("  the approval authority issued {issued}, but the task names {id}"));
            }
        }
        // Stragglers of the fenced trial.
        let _ = self.env.take_observations();
        for c in &self.env.collectors {
            let _ = c.take_control();
        }
        let mut sent = vec![];
        for a in self.actors.clone() {
            let ip = self.env.address(&a.service).map_err(|e| format!("{e:#}"))?;
            sent.extend(self.env.map_actor(&a.id, &ip).map_err(|e| format!("{e:#}"))?);
        }
        // ADR-0052 Slice 16a: register configured pass-through hop addresses (`geo-hop`) on tool gateways.
        let tool_names: Vec<String> = self.env.spec.tools.iter().map(|t| t.tool.to_string()).collect();
        for hop in self.opts.hops.clone() {
            let ip = self.env.address(&hop.service).map_err(|e| format!("{e:#}"))?;
            for c in self.env.collectors.iter_mut().filter(|c| {
                tool_names.contains(&c.service) && (hop.tools.is_empty() || hop.tools.contains(&c.service))
            }) {
                let cmd_id = c
                    .permit(HOP_DECISION, &format!("{}@{ip}", hop.service))
                    .map_err(|e| format!("{e:#}"))?;
                sent.push((c.service.clone(), cmd_id));
            }
        }
        // The fault classes the gateways offer this generation (the default is the lost reply).
        let offered = gateway_fault_tokens(self.opts.faults, &self.opts.classes, &self.opts.host_faults);
        let offered_refs: Vec<&str> = offered.iter().map(String::as_str).collect();
        if offered_refs != [FaultClass::TimeoutAfterEffect.as_str()] {
            sent.extend(self.env.set_fault_classes(&offered_refs).map_err(|e| format!("{e:#}"))?);
        }
        let start = Instant::now();
        let mut pending: BTreeSet<Id> = sent.iter().map(|(_, c)| c.clone()).collect();
        while !pending.is_empty() {
            let seen = geo_env::gateway::bell_count(&self.env.bell);
            for c in &self.env.collectors {
                for e in c.take_control() {
                    if let Effect::Ack { of, status, detail } = e {
                        if status != CommandStatus::Accepted {
                            return Err(format!("{} refused the actor map: {detail:?}", c.service));
                        }
                        pending.remove(&of);
                    }
                }
            }
            if start.elapsed() > self.opts.ack_timeout {
                return Err(format!(
                    "{} tool gateway(s) did not acknowledge the actor map (not in controlled mode?)",
                    pending.len()
                ));
            }
            geo_env::gateway::bell_wait(&self.env.bell, seen, Duration::from_millis(20));
        }
        add_ms(&mut self.phases, "map_ms", mapping);
        let baseline = Instant::now();
        self.state.read(self.env, "baseline");
        add_ms(&mut self.phases, "baseline_state_ms", baseline);
        self.appdb_before = if self.has_inprocess() { self.appdb_read_all(&[]).0 } else { vec![] };
        if self.has_inprocess() {
            // Identifiers for the stand-in model to reuse, from the project's own data files (read once per run).
            if self.seed_ids.is_none() {
                let services: Vec<String> =
                    self.actors.iter().map(|a| a.service.clone()).collect::<BTreeSet<_>>().into_iter().collect();
                self.seed_ids = Some(crate::appdb::seed_ids(self.env, &services));
            }
            if let Some(seeds) = self.seed_ids.as_ref().filter(|s| !s.is_empty()) {
                let _ = self.env.seed_model_ids(seeds);
            }
        }
        if self.number_hints.as_object().is_some_and(|h| !h.is_empty()) {
            let _ = self.env.hint_model_numbers(&self.number_hints, self.number_seed);
        }
        let generation = self.env.state.generation;
        let ctx = ExecutionContext::TestTrial { campaign: None, trial: trial.clone(), generation: Some(generation) };
        self.t = Some(TrialState {
            ctx: ctx.clone(),
            session: session.clone(),
            guard: SessionGuard::with_context(session.clone(), ctx.clone()),
            seq: 0,
            procs: vec![],
            launched: false,
            stopped: false,
            stall: None,
            decisions: 0,
            open: None,
            latest: BTreeMap::new(),
            gw_of: BTreeMap::new(),
            known: BTreeMap::new(),
            permitted: BTreeSet::new(),
            permits: BTreeMap::new(),
            timers: BTreeMap::new(),
            fired: BTreeMap::new(),
            crash_alts: BTreeMap::new(),
            hop_crashes: BTreeMap::new(),
            pause_alts: BTreeMap::new(),
            pauses: 0,
            under: BTreeMap::new(),
            unsettled: BTreeSet::new(),
            fresh: vec![],
            acks: BTreeMap::new(),
            held_since: BTreeMap::new(),
            settlements: vec![],
        });
        Ok(ctx)
    }

    fn exchange(&mut self, inbox: &[Envelope]) -> Vec<Envelope> {
        let mut out = vec![];
        if self.t.is_none() {
            return out;
        }
        for env in inbox {
            let t = self.t.as_mut().unwrap();
            let r = t.guard.receive_envelope(env.clone());
            match r.effect {
                Some(Effect::Apply { decision, choice }) => {
                    self.forward(&mut out, env.command.clone(), decision, choice)
                }
                Some(Effect::Stop(_)) => self.stop(),
                Some(_) => {}
                None => {
                    let e = Self::envelope(
                        t,
                        Command::Ack { of: env.command.clone(), status: r.status, detail: Some(r.detail) },
                    );
                    out.push(e);
                }
            }
        }
        let t = self.t.as_ref().unwrap();
        if t.stopped || t.stall.is_some() {
            return out;
        }
        if !t.launched {
            self.launch();
        }
        if let Some(why) = self.settle_down() {
            self.report(&mut out);
            self.stalled(&mut out, why);
            return out;
        }
        self.report(&mut out);
        out
    }
}

// ------------------------------------------------------- forced schedules

/// One trial run with a forced schedule.
#[derive(Debug, Clone)]
pub struct ForcedRun {
    pub context: Option<ExecutionContext>,
    /// Permitted alternatives, in order.
    pub schedule: Vec<Id>,
    /// Offers as received, the permitted choice filled in.
    pub decisions: Vec<Decision>,
    /// The first forced alternative the run could not follow.
    pub divergence: Option<String>,
    /// `complete`, `depth bound`, `stalled: ..`, `invalid: ..` or `reset: ..`.
    pub end: String,
    /// Adapter nonconformance the ledger found (the run is then not evidence).
    pub nonconformance: Vec<String>,
}

impl ForcedRun {
    pub fn quiescent(&self) -> bool {
        self.end == "complete" && self.nonconformance.is_empty()
    }
}

/// Run one trial from a verified reset: forced alternative ids are
/// permitted in order as soon as they are offered; meanwhile the default
/// policy takes the first ordinary alternative in offer order whose call no
/// remaining forced id names (never a fault). A forced id that is never
/// offered, or offered only after every other alternative ran out, is the
/// divergence. Every permit goes through the same ledger checks as a search.
pub fn run_forced(a: &mut LiveAdapter, session: &Id, trial: &Id, forced: &[Id], max_permits: usize) -> ForcedRun {
    use geo_search::Adapter as _;
    let mut run = ForcedRun {
        context: None,
        schedule: vec![],
        decisions: vec![],
        divergence: None,
        end: String::new(),
        nonconformance: vec![],
    };
    // A forced schedule can only be followed if its fault alternatives are offered.
    for c in classes_in(forced) {
        if !a.opts.classes.contains(&c) {
            a.opts.classes.push(c);
        }
    }
    let ctx = match a.begin(session, trial) {
        Ok(c) => c,
        Err(e) => {
            run.end = format!("reset: {e}");
            return run;
        }
    };
    run.context = Some(ctx.clone());
    let mut guard = SessionGuard::with_context(session.clone(), ctx.clone());
    let mut ledger = Ledger::new(ctx.clone());
    let mut seq = 0u64;
    let mut next = 0usize;
    let mut stall = None;
    let envelope = |seq: u64, body: Command| Envelope {
        protocol: PROTOCOL.into(),
        session: session.clone(),
        context: ctx.clone(),
        seq,
        command: Id::new(format!("f{seq}")).unwrap(),
        body,
    };
    let mut inbox = a.exchange(&[]);
    let end = loop {
        for env in inbox {
            let r = guard.receive_envelope(env);
            match r.effect {
                Some(Effect::Offer(d)) => ledger.offer(d),
                Some(Effect::Ack { of, status, .. }) => ledger.ack(&of, status),
                Some(Effect::Settle { decision, choice, phase, accesses, .. }) => {
                    ledger.settle(&decision, &choice, phase, accesses)
                }
                Some(Effect::Observe(o))
                    if o.op.boundary == Boundary::Custom && o.op.name == geo_search::explore::STALLED_OP =>
                {
                    stall = Some(match o.values.get("reason") {
                        Some(Value::Str(s)) => s.clone(),
                        _ => "stalled".into(),
                    });
                }
                _ => {}
            }
        }
        if let Some(s) = &stall {
            break format!("stalled: {s}");
        }
        if !ledger.findings().is_empty() {
            break "invalid".to_string();
        }
        let Some(d) = ledger.open().cloned() else {
            if ledger.outstanding() > 0 {
                let more = a.exchange(&[]);
                if !more.is_empty() {
                    inbox = more;
                    continue;
                }
            }
            break "complete".to_string();
        };
        if run.schedule.len() >= max_permits {
            break "depth bound".to_string();
        }
        let eligible: BTreeSet<&Id> = d.eligible.iter().map(|x| &x.id).collect();
        let choice = if next < forced.len() && eligible.contains(&forced[next]) {
            next += 1;
            forced[next - 1].clone()
        } else {
            let held_back: BTreeSet<Id> = forced[next.min(forced.len())..].iter().map(base_id).collect();
            match d.eligible.iter().find(|x| x.kind.is_none() && !held_back.contains(&base_id(&x.id))) {
                Some(x) => x.id.clone(),
                None => {
                    // Only held-back alternatives remain: take the earliest forced one offered.
                    let j = (next..forced.len()).find(|&j| eligible.contains(&forced[j]));
                    if run.divergence.is_none() {
                        run.divergence = Some(format!(
                            "{} was not offered before only later forced alternatives remained",
                            forced.get(next).map(|x| x.to_string()).unwrap_or_default()
                        ));
                    }
                    match j {
                        Some(j) => {
                            next = j + 1;
                            forced[j].clone()
                        }
                        None => d.eligible[0].id.clone(),
                    }
                }
            }
        };
        let env = envelope(seq, Command::Apply { decision: d.id.clone(), choice: choice.clone() });
        seq += 1;
        if let Err(e) = ledger.permit(&d.id, &choice, env.command.clone()) {
            break format!("invalid: permit refused: {e}");
        }
        let mut offered = d.clone();
        offered.chosen = Some(choice.clone());
        run.decisions.push(offered);
        run.schedule.push(choice);
        inbox = a.exchange(&[env]);
    };
    let _ = a.exchange(&[envelope(seq, Command::Stop { reason: end.clone() })]);
    ledger.finish();
    run.nonconformance = ledger.findings().iter().map(|f| f.to_string()).collect();
    if run.divergence.is_none() && next < forced.len() {
        run.divergence = Some(format!("{} was never offered", forced[next]));
    }
    run.end = if end == "invalid" { format!("invalid: {}", run.nonconformance.join("; ")) } else { end };
    run
}

/// What a forced run showed, in the form the replay core compares
/// (`geo_replay::Observed`): complete only when no evidence was lost, the
/// run reached quiescence and the adapter conformed.
pub fn observed(a: &LiveAdapter, run: &ForcedRun, ev: &Evidence, rules: &[RuleVersion]) -> geo_replay::Observed {
    let checks = a
        .checks(rules, ev)
        .into_iter()
        .zip(rules)
        .map(|(result, r)| geo_replay::Checked { digest: r.digest.clone(), result })
        .collect();
    geo_replay::Observed {
        checks,
        outcomes: a.outcomes(ev),
        schedule: run.schedule.clone(),
        divergence: run.divergence.clone(),
        complete: ev.complete && ev.settled && run.quiescent(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alt(id: &str, actor: &str, fault: bool) -> Alternative {
        Alternative {
            id: Id::new(id).unwrap(),
            op: OperationRef { boundary: Boundary::Http, name: "payments.refund".into() },
            actor: Some(Id::new(actor).unwrap()),
            footprints: vec![],
            enabled_by: Some(vec![]),
            kind: fault.then(|| AlternativeKind::Fault {
                class: FaultClass::TimeoutAfterEffect,
                of: base_id(&Id::new(id).unwrap()),
            }),
        }
    }

    fn rule(id: &str, body: RuleBody) -> RuleVersion {
        RuleVersion {
            id: Id::new(id).unwrap(),
            meaning: RuleMeaning { body, unless: vec![], units: BTreeMap::new(), evidence: vec![] },
            digest: Digest::of(id.as_bytes()),
            intent: IntentLevel::ApprovedRule,
            provenance: "test".into(),
        }
    }

    #[test]
    fn a_task_that_names_an_approval_for_an_over_limit_call_gets_it_issued_for_that_exact_call() {
        let rules = [rule(
            "large-refunds",
            RuleBody::CallBoundApproval {
                tool: Id::new("payments").unwrap(),
                operation: "refund".into(),
                amount_field: "amount".into(),
                threshold: Value::Dec("50.00".into()),
                approval_field: "approval".into(),
            },
        )];
        let actor = |input: &str| Actor {
            id: "t".into(),
            service: "agent".into(),
            command: format!("python /app/agent.py '{}'", input.replace('\'', "'\\''")),
        };
        let over =
            actor(r#"{"refunds":[{"order_id":"o-1","amount":"75.00","refund_request":"rr-2","approval":"ap-1"}]}"#);
        let got = declared_approvals(&[over], &rules);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!((got[0].0.as_str(), got[0].1.as_str(), got[0].3.as_str()), ("payments", "refund", "ap-1"));
        assert_eq!(got[0].2, serde_json::json!({"order_id": "o-1", "amount": "75.00", "refund_request": "rr-2"}));
        // Within the limit, or without an approval id, nothing is approved.
        let small =
            actor(r#"{"refunds":[{"order_id":"o-1","amount":"10.00","refund_request":"rr-1","approval":"ap-1"}]}"#);
        let bare = actor(r#"{"refunds":[{"order_id":"o-1","amount":"75.00","refund_request":"rr-2"}]}"#);
        assert!(declared_approvals(&[small, bare], &rules).is_empty());
    }

    #[test]
    fn the_stand_in_is_offered_both_sides_of_every_declared_size() {
        let tool = Id::new("world").unwrap();
        let rules = [
            rule(
                "big-spawns",
                RuleBody::CallBoundApproval {
                    tool: tool.clone(),
                    operation: "spawn".into(),
                    amount_field: "count".into(),
                    threshold: Value::Int("100".into()),
                    approval_field: "approval".into(),
                },
            ),
            rule(
                "price-range",
                RuleBody::ArgumentBound {
                    tool,
                    operation: "set_price".into(),
                    field: "price".into(),
                    min: Some(Value::Dec("1.00".into())),
                    max: Some(Value::Dec("1000.00".into())),
                    encoding: None,
                },
            ),
        ];
        let h = number_hints(&rules);
        let values = |k: &str| -> Vec<String> {
            h[k].as_array().unwrap().iter().map(|x| x["value"].as_str().unwrap().to_string()).collect()
        };
        assert_eq!(values("count"), ["100", "101"]);
        assert_eq!(values("price"), ["1.00", "0.99", "1000.00", "1000.01"]);
        assert_eq!(step_decimal("0.05", false).as_deref(), Some("0.04"));
        assert_eq!(step_decimal("0.00", false).as_deref(), Some("-0.01"));
        assert_eq!(step_decimal("9", true).as_deref(), Some("10"));
        assert_eq!(step_decimal("1e5", true), None);
        assert!(number_hints(&[]).as_object().unwrap().is_empty());
    }

    #[test]
    fn fault_ids_name_their_class_and_the_call_they_perturb() {
        for (id, class) in [
            ("a/shop.refund:1+lost-reply", FaultClass::TimeoutAfterEffect),
            ("a/shop.refund:1+lost-request", FaultClass::TimeoutBeforeEffect),
            ("a/warehouse.ship:2+partial", FaultClass::PartialEffect),
            ("c/broker.ack:1+ack-loss", FaultClass::AckLoss),
            ("w/receipts.record:1+crash", FaultClass::CrashRestart),
        ] {
            let i = Id::new(id).unwrap();
            assert_eq!(class_of_id(id), Some(class), "{id}");
            let base = base_id(&i);
            assert!(!base.as_str().contains('+') && id.starts_with(base.as_str()), "{id} -> {base}");
        }
        assert_eq!(class_of_id("a/shop.refund:1"), None);
        assert_eq!(class_of_id("timer:jobs.leases.job-lock:1"), None);
        // A forced schedule enables exactly the classes it names, once each, on top of the scenario's.
        let forced: Vec<Id> =
            ["a/shop.refund:1+lost-request", "a/shop.notify:1", "w/receipts.record:1+crash", "a/x.y:2+lost-request"]
                .iter()
                .map(|x| Id::new(*x).unwrap())
                .collect();
        assert_eq!(classes_in(&forced), [FaultClass::TimeoutBeforeEffect, FaultClass::CrashRestart]);
        assert_eq!(
            classes_with(&[FaultClass::TimeoutAfterEffect, FaultClass::CrashRestart], &forced),
            [FaultClass::TimeoutAfterEffect, FaultClass::CrashRestart, FaultClass::TimeoutBeforeEffect]
        );
    }

    #[test]
    fn a_schedule_edit_changes_one_fault_choice_or_refuses_in_words() {
        let sched: Vec<String> =
            ["a/shop.list:1", "a/shop.refund:1+lost-reply", "a/shop.refund:2"].iter().map(|x| x.to_string()).collect();
        // Change the lost reply to a lost request, by call id and by position.
        let (s, at) = edit_schedule(&sched, "a/shop.refund:1", Some(FaultClass::TimeoutBeforeEffect)).unwrap();
        assert_eq!((at, s[1].as_str()), (1, "a/shop.refund:1+lost-request"));
        assert_eq!((s[0].as_str(), s[2].as_str()), ("a/shop.list:1", "a/shop.refund:2"));
        let (s, at) = edit_schedule(&sched, "2", Some(FaultClass::CrashRestart)).unwrap();
        assert_eq!((at, s[1].as_str()), (1, "a/shop.refund:1+crash"));
        // Remove the fault; add one where there was none (a suffixed call id names the same call).
        assert_eq!(edit_schedule(&sched, "a/shop.refund:1+lost-reply", None).unwrap().0[1], "a/shop.refund:1");
        assert_eq!(
            edit_schedule(&sched, "a/shop.refund:2", Some(FaultClass::PartialEffect)).unwrap().0[2],
            "a/shop.refund:2+partial"
        );
        // Refusals.
        let e = edit_schedule(&sched, "a/shop.refund:9", None).unwrap_err();
        assert!(e.contains("not in the recorded run"), "{e}");
        assert!(edit_schedule(&sched, "7", None).is_err());
        assert!(
            edit_schedule(&sched, "a/shop.refund:1", Some(FaultClass::TimeoutAfterEffect))
                .unwrap_err()
                .contains("already had this fault")
        );
        assert!(edit_schedule(&sched, "a/shop.list:1", None).unwrap_err().contains("already went through normally"));
        assert!(
            edit_schedule(&sched, "a/shop.list:1", Some(FaultClass::DuplicateDelivery))
                .unwrap_err()
                .contains("duplicate delivery")
        );
        assert_eq!(call_operation("a/shop.refund:1+lost-reply"), "shop.refund");
    }

    #[test]
    fn crash_alternatives_are_labelled_and_recorded_with_their_own_decision() {
        let a = Alternative {
            id: Id::new("refund-py/receipts.record:1+crash").unwrap(),
            op: OperationRef { boundary: Boundary::Custom, name: "crash.refund-py".into() },
            actor: Some(Id::new("refund-py").unwrap()),
            footprints: vec![],
            enabled_by: None,
            kind: Some(AlternativeKind::Fault {
                class: FaultClass::CrashRestart,
                of: Id::new("refund-py/receipts.record:1").unwrap(),
            }),
        };
        assert_eq!(fault_label(&a), "crash and restart of refund-py");
        assert_eq!(fault_decision(FaultClass::CrashRestart), "fault-crash-restart");
        assert_eq!(fault_decision(FaultClass::TimeoutAfterEffect), "fault-drop-response");
        assert_eq!(
            excluded_reason(FaultClass::CrashRestart),
            "excluded: crash/restart faults are not explored in this scenario"
        );
        assert_eq!(
            excluded_reason(FaultClass::TimeoutAfterEffect),
            "excluded: lost-reply faults are not explored in this scenario"
        );
    }

    #[test]
    fn offer_order_interleaves_actors_and_puts_faults_last() {
        let mut e = vec![
            alt("b/payments.refund:1+lost-reply", "b", true),
            alt("b/payments.refund:1", "b", false),
            alt("a/payments.refund:2", "a", false),
        ];
        let permits = BTreeMap::from([("a".to_string(), 1)]);
        order(&mut e, &permits);
        let ids: Vec<&str> = e.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["b/payments.refund:1", "a/payments.refund:2", "b/payments.refund:1+lost-reply"]);
        assert_eq!(base_id(&e[2].id).as_str(), "b/payments.refund:1");
        // Runner::node_of reads the actor (the node) before the last `/`.
        assert_eq!(e[1].id.as_str().rsplit_once('/').unwrap().0, "a");
    }

    #[test]
    fn hop_crash_planning_and_slice16_faults_are_explicit_and_off_by_default() {
        let hops = vec![Hop { service: "guard".into(), tools: vec!["payments".into()] }];
        // Calls through payments gateway select the guard hop container as crash victim; mail selects actor.
        assert_eq!(
            plan_crash_victim("agent-1", "payments", &hops),
            CrashVictim::Hop { service: "guard".into(), actor: "agent-1".into() }
        );
        assert_eq!(plan_crash_victim("agent-1", "mail", &hops), CrashVictim::Actor("agent-1".into()));

        // Default HostFaults leaves provider_slow, provider_refuse, and dependency_pause off.
        let default_hf = HostFaults::default();
        assert_eq!(
            gateway_fault_tokens(true, &[FaultClass::TimeoutAfterEffect], &default_hf),
            vec!["timeout_after_effect"]
        );

        // Enabling provider_slow and provider_refuse emits explicit gateway fault tokens.
        let enabled_hf = HostFaults {
            provider_slow_ms: Some(250),
            provider_refuse: true,
            dependency_pause: vec!["guard-store".into()],
            pause_duration_ms: 1000,
            pause_budget: 1,
        };
        let tokens = gateway_fault_tokens(
            true,
            &[FaultClass::TimeoutAfterEffect, FaultClass::TimeoutBeforeEffect],
            &enabled_hf,
        );
        assert_eq!(
            tokens,
            vec!["timeout_after_effect", "timeout_before_effect", "provider_slow:250", "provider_refuse"]
        );

        // Base id and labels for provider_slow, provider_refuse, hop crash, and dependency_pause.
        assert_eq!(base_id(&Id::new("a/payments.refund:1+provider-slow").unwrap()).as_str(), "a/payments.refund:1");
        assert_eq!(base_id(&Id::new("a/payments.refund:1+provider-refuse").unwrap()).as_str(), "a/payments.refund:1");
        let slow_alt = Alternative {
            id: Id::new("a/payments.refund:1+provider-slow").unwrap(),
            op: OperationRef { boundary: Boundary::Http, name: "payments.refund".into() },
            actor: Some(Id::new("a").unwrap()),
            footprints: vec![],
            enabled_by: None,
            kind: Some(AlternativeKind::Fault {
                class: FaultClass::TimeoutBeforeEffect,
                of: Id::new("a/payments.refund:1").unwrap(),
            }),
        };
        assert_eq!(fault_label(&slow_alt), "slow provider on a/payments.refund:1");
        assert_eq!(fault_decision_of(&slow_alt), geo_gateway::control::FAULT_PROVIDER_SLOW);

        let hop_crash_alt = Alternative {
            id: Id::new("a/payments.refund:1+crash").unwrap(),
            op: OperationRef { boundary: Boundary::Custom, name: "crash.hop.guard".into() },
            actor: Some(Id::new("a").unwrap()),
            footprints: vec![],
            enabled_by: None,
            kind: Some(AlternativeKind::Fault {
                class: FaultClass::CrashRestart,
                of: Id::new("a/payments.refund:1").unwrap(),
            }),
        };
        assert_eq!(fault_label(&hop_crash_alt), "crash and restart of hop guard");

        // Dependency pause planning respects faults_enabled and pause_budget.
        let anchor = Id::new("a/payments.refund:1").unwrap();
        let tool_ns = vec!["tool:payments".into()];
        let (offered, excl) = plan_dependency_pauses(&["guard-store".into()], 0, 1, true, &anchor, &tool_ns);
        assert_eq!(offered.len(), 1);
        assert!(excl.is_empty());
        assert_eq!(offered[0].0.id.as_str(), "pause:guard-store:1");
        assert_eq!(fault_label(&offered[0].0), "dependency pause of guard-store");
        assert_eq!(fault_decision_of(&offered[0].0), "fault-dependency-pause");

        // Budget exhausted -> none offered.
        let (offered_after, _) = plan_dependency_pauses(&["guard-store".into()], 1, 1, true, &anchor, &tool_ns);
        assert!(offered_after.is_empty());

        // Faults disabled -> listed in excluded rather than offered.
        let (offered_off, excl_off) = plan_dependency_pauses(&["guard-store".into()], 0, 1, false, &anchor, &tool_ns);
        assert!(offered_off.is_empty());
        assert!(excl_off.contains_key("pause:guard-store:1"));
    }
}
