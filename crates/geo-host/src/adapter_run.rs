//! Host orchestration for external `geo/2` stdio adapters ([`crate::stdio::StdioAdapter`]).
//!
//! Drives [`geo_search::Explorer`] directly against any external executable speaking
//! framed `geo/2` envelopes over stdio, with:
//! - Automatic conformance verification ([`geo_search::conformance::check`]) before
//!   reduction strategies (`sleep_sets`, `source_dpor`).
//! - Durable search frontier persistence (`--frontier <path>`) via [`geo_contracts::Frontier`].
//! - Order-sensitive monitor declarations (`--order-sensitive <ns|op:name>`).
//! - Violation detection from adapter-emitted `Boundary::Custom` `"violation"` observations
//!   and optional `geo_rules` rule versions.
//! - Automatic schedule minimization via [`geo_replay::shrink::shrink`] over [`StdioReplayRunner`].
//! - Portable replay bundle save/load and deterministic replay ([`replay_adapter`]).

use crate::app::ci::{junit_case, junit_document, junit_suite};
use crate::stdio::StdioAdapter;
use crate::{canonical_json, write_atomic};
use anyhow::{Context, Result, anyhow, bail};
use geo_contracts::session::{Effect, SessionGuard};
use geo_contracts::*;
use geo_replay::{Checked, Obligation, Observed, Runner, Witness};
use geo_search::ledger::Ledger;
use geo_search::{Adapter, Config, Dependence, End, Explorer, Monitor, conformance};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Command as Process;

/// Maximum consecutive empty polls while waiting for an in-flight adapter decision to settle
/// or offer the next decision. Prevents a buggy adapter that emits endless observations without
/// settling from hanging [`run_forced_stdio`] indefinitely.
const MAX_IDLE_POLLS: usize = 1024;

/// Extra permit headroom beyond the original schedule length when running delta-debugging
/// shrink candidates, allowing unforced ordinary steps to finish cleanly.
const SHRINK_PERMIT_HEADROOM: usize = 32;

/// Extra permit headroom beyond the forced schedule length during standalone replay so
/// trailing ordinary alternatives can complete after the forced prefix finishes.
const REPLAY_PERMIT_HEADROOM: usize = 64;

/// Maximum candidate executions allowed during automatic adapter schedule shrinking.
const SHRINK_BUDGET: u32 = 100;

/// Maximum ddmin reduction rounds for automatic adapter schedule shrinking.
const SHRINK_ROUNDS: u32 = 4;

/// Confirming runs per shrink candidate (deterministic stdio adapters need 1).
const SHRINK_CONFIRM: u32 = 1;

/// On-disk schema version written into [`AdapterReplayBundle::format`].
const REPLAY_BUNDLE_FORMAT_VERSION: u32 = 1;

/// Parse a search strategy name (supports both canonical names and short CLI aliases).
pub fn parse_strategy(s: &str) -> Result<SearchStrategy> {
    match s.trim() {
        "dpor" | "source_dpor" => Ok(SearchStrategy::SourceDpor),
        "sleep" | "sleep_sets" => Ok(SearchStrategy::SleepSets),
        "exhaustive" => Ok(SearchStrategy::Exhaustive),
        "random" => Ok(SearchStrategy::Random),
        other => bail!("unknown strategy {other:?} (expected exhaustive, sleep, dpor, or random)"),
    }
}

/// Options for exploring an external `geo/2` stdio adapter.
#[derive(Debug, Clone)]
pub struct AdapterExploreOptions {
    pub command: String,
    pub args: Vec<String>,
    pub strategy: SearchStrategy,
    pub trials: u64,
    pub permits: Option<u64>,
    pub depth: u32,
    pub seed: u64,
    /// Optional path to a persisted canonical `Frontier` file (resumed if it exists, saved after run).
    pub frontier: Option<PathBuf>,
    /// Order-sensitive monitor specs: `<namespace>` (or `ns:<namespace>`) or `op:<op_name>`.
    pub order_sensitive: Vec<String>,
    /// Optional `geo_rules` rule versions to also evaluate over trial observations.
    pub rules: Vec<RuleVersion>,
    /// Minimize the first confirmed violation's failing schedule using `geo_replay::shrink`.
    pub shrink: bool,
    /// Optional path to write a portable JSON replay bundle when a violation is found.
    pub save_replay: Option<PathBuf>,
    /// Explicitly run conformance even for non-reduction strategies (always run for sleep_sets / source_dpor).
    pub check_conformance: bool,
    /// Trial budget for conformance checking (default 64).
    pub conformance_trials: u64,
    /// Stop exploring immediately after the first confirmed violation.
    pub stop_on_violation: bool,
}

impl AdapterExploreOptions {
    pub fn new(command: impl Into<String>, args: Vec<String>) -> Self {
        AdapterExploreOptions {
            command: command.into(),
            args,
            strategy: SearchStrategy::Exhaustive,
            trials: 64,
            permits: None,
            depth: 16,
            seed: 0,
            frontier: None,
            order_sensitive: vec![],
            rules: vec![],
            shrink: false,
            save_replay: None,
            check_conformance: false,
            conformance_trials: 64,
            stop_on_violation: false,
        }
    }
}

/// One violation found during adapter exploration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterFinding {
    pub id: String,
    pub rule: String,
    pub rule_digest: String,
    pub intent: String,
    pub gating: bool,
    pub detail: String,
    pub trial: String,
    pub schedule: Vec<String>,
    pub evidence: BTreeMap<String, J>,
}

/// Summary of schedule minimization via `geo_replay::shrink`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterShrinkSummary {
    pub finding: String,
    pub rule: String,
    pub original_forced: u32,
    pub shrunk_forced: u32,
    pub forced: Vec<String>,
    pub minimality: String,
    pub runs: u32,
    pub accepted: bool,
    pub error: Option<String>,
}

/// Portable JSON replay bundle for an external stdio adapter violation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterReplayBundle {
    pub format: u32,
    pub adapter: String,
    pub adapter_args: Vec<String>,
    pub rule: String,
    pub rule_digest: String,
    pub intent: String,
    pub detail: String,
    pub original_schedule: Vec<String>,
    pub forced: Vec<String>,
    pub shrunk: bool,
    pub minimality: Option<String>,
    pub seed: u64,
    pub strategy: String,
}

/// Full structured report from [`explore_adapter`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterExploreReport {
    pub adapter: String,
    pub adapter_args: Vec<String>,
    pub strategy: String,
    pub seed: u64,
    pub resumed_from_frontier: bool,
    pub frontier_saved: Option<String>,
    pub conformance: Option<J>,
    pub reach: J,
    pub findings: Vec<AdapterFinding>,
    pub shrunk: Option<AdapterShrinkSummary>,
    pub replay_saved: Option<String>,
    pub undecodable: Vec<String>,
    pub trials_run: u64,
    /// `clean` | `violated` | `incomplete`
    pub outcome: String,
    /// 0 clean, 1 confirmed violation, 2 incomplete/exhausted/halted/invalid/conformance_failed.
    pub exit_code: i32,
}

/// Options for [`replay_adapter`].
#[derive(Debug, Clone)]
pub struct AdapterReplayOptions {
    pub command: String,
    pub args: Vec<String>,
    pub bundle: PathBuf,
    pub rules: Vec<RuleVersion>,
}

/// Result from [`replay_adapter`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterReplayReport {
    pub adapter: String,
    pub adapter_args: Vec<String>,
    pub bundle: String,
    pub rule: String,
    pub rule_digest: String,
    pub reproduced: bool,
    pub exact_schedule: bool,
    pub divergence: Option<String>,
    pub end: String,
    pub forced: Vec<String>,
    pub schedule: Vec<String>,
    pub detail: String,
    pub violations: Vec<AdapterFinding>,
    pub nonconformance: Vec<String>,
    /// 0 reproduced cleanly, 1 not reproduced (clean run), 2 diverged/invalid/incomplete.
    pub exit_code: i32,
}

/// Result from [`ci_adapter`].
#[derive(Debug, Clone)]
pub struct AdapterCiReport {
    pub report: AdapterExploreReport,
    pub json: J,
    pub junit: String,
    pub exit_code: i32,
}

fn sanitize_id(raw: &str) -> Id {
    let mut s: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "._:/@+-".contains(c) { c } else { '_' })
        .collect();
    if s.is_empty() || !s.as_bytes()[0].is_ascii_alphanumeric() {
        s.insert_str(0, "r_");
    }
    s.truncate(200);
    Id::new(s).unwrap_or_else(|_| Id::new("adapter.violation").unwrap())
}

fn rule_digest_of(rule: &Id) -> Digest {
    Digest::of(format!("adapter-rule/{rule}").as_bytes())
}

fn value_to_json(v: &Value) -> J {
    match v {
        Value::Null | Value::Absent => J::Null,
        Value::Bool(b) => json!(b),
        Value::Int(s) => s.parse::<i64>().map(|n| json!(n)).unwrap_or_else(|_| json!(s)),
        Value::Dec(s) => json!(s),
        Value::F64(bits) => json!(f64::from_bits(*bits)),
        Value::Str(s) => json!(s),
        Value::Bytes(b) => json!(String::from_utf8_lossy(b)),
        Value::List(xs) => J::Array(xs.iter().map(value_to_json).collect()),
        Value::Map(m) => J::Object(m.iter().map(|(k, x)| (k.clone(), value_to_json(x))).collect()),
        Value::Ref { ns, kind, key } => {
            json!({"ns": ns, "kind": kind, "key": key.iter().map(value_to_json).collect::<Vec<_>>()})
        }
    }
}

fn monitors_from_specs(specs: &[String]) -> Vec<Monitor> {
    specs
        .iter()
        .map(|raw| {
            let trimmed = raw.trim();
            if let Some(op) = trimmed.strip_prefix("op:") {
                Monitor {
                    id: format!("order-sensitive:op:{op}"),
                    namespaces: vec![],
                    ops: vec![op.to_string()],
                    order_sensitive: true,
                }
            } else {
                let ns = trimmed.strip_prefix("ns:").unwrap_or(trimmed);
                Monitor {
                    id: format!("order-sensitive:ns:{ns}"),
                    namespaces: vec![ns.to_string()],
                    ops: vec![],
                    order_sensitive: true,
                }
            }
        })
        .collect()
}

struct EvaluatedViolation {
    rule: Id,
    digest: Digest,
    intent: IntentLevel,
    detail: String,
    witnesses: Vec<Id>,
    evidence: BTreeMap<String, J>,
}

/// Extract violations from a trial's observations and optional `geo_rules`.
fn evaluate_trial(
    observations: &[Observation],
    rules: &[RuleVersion],
    settled: bool,
    complete: bool,
) -> Vec<EvaluatedViolation> {
    let mut out = vec![];
    for o in observations {
        if o.op.boundary == Boundary::Custom
            && (o.op.name == "violation"
                || o.op.name == "invariant_violation"
                || o.op.name.starts_with("violation:"))
        {
            let raw_rule = match o.values.get("rule") {
                Some(Value::Str(s)) if !s.is_empty() => s.as_str(),
                _ => o.op.name.strip_prefix("violation:").unwrap_or("adapter.violation"),
            };
            let rule = sanitize_id(raw_rule);
            let digest = rule_digest_of(&rule);
            let detail = match o.values.get("detail").or_else(|| o.values.get("reason")) {
                Some(Value::Str(s)) => s.clone(),
                _ => format!("violation of {rule}"),
            };
            let intent = match o.values.get("intent") {
                Some(Value::Str(s)) => IntentLevel::parse(s).unwrap_or(IntentLevel::ApprovedRule),
                _ => IntentLevel::ApprovedRule,
            };
            let evidence: BTreeMap<String, J> = o.values.iter().map(|(k, v)| (k.clone(), value_to_json(v))).collect();
            out.push(EvaluatedViolation { rule, digest, intent, detail, witnesses: vec![o.id.clone()], evidence });
        }
    }
    let keys = geo_rules::effects::Keys::default();
    for r in rules {
        let res = geo_rules::evaluate(
            r,
            &geo_rules::Inputs {
                observations,
                keys: &keys,
                snapshots: &[],
                tools: &[],
                receipts: &[],
                approvals: &[],
                settled,
                complete,
            },
        );
        if res.verdict == CheckVerdict::Violated {
            let mut evidence = BTreeMap::new();
            evidence.insert("detail".into(), json!(res.detail));
            out.push(EvaluatedViolation {
                rule: r.id.clone(),
                digest: r.digest.clone(),
                intent: r.intent,
                detail: res.detail,
                witnesses: res.witnesses,
                evidence,
            });
        }
    }
    out
}

fn spawn_adapter(command: &str, args: &[String]) -> Result<StdioAdapter> {
    let mut cmd = Process::new(command);
    cmd.args(args);
    StdioAdapter::spawn(&mut cmd).with_context(|| format!("failed to spawn adapter {command:?}"))
}

// --------------------------------------------------------- forced execution

/// Result of driving one forced schedule against any `geo_search::Adapter`.
#[derive(Debug, Clone)]
pub struct StdioForcedRun {
    pub context: Option<ExecutionContext>,
    pub schedule: Vec<Id>,
    pub decisions: Vec<Decision>,
    pub observations: Vec<Observation>,
    pub divergence: Option<String>,
    pub end: String,
    pub nonconformance: Vec<String>,
}

impl StdioForcedRun {
    pub fn complete(&self) -> bool {
        self.end == "complete" && self.nonconformance.is_empty()
    }
}

/// Run one trial from a verified reset with `forced` alternative IDs permitted in order
/// as soon as offered; meanwhile take the first eligible ordinary alternative whose ID is
/// neither pending in `forced[next..]` nor the base ordinary alternative targeted by any
/// pending `AlternativeKind::Fault { of, .. }` in the open decision.
pub fn run_forced_stdio<A: Adapter + ?Sized>(
    adapter: &mut A,
    session: &Id,
    trial: &Id,
    forced: &[Id],
    max_permits: usize,
) -> StdioForcedRun {
    let mut run = StdioForcedRun {
        context: None,
        schedule: vec![],
        decisions: vec![],
        observations: vec![],
        divergence: None,
        end: String::new(),
        nonconformance: vec![],
    };
    let ctx = match adapter.begin(session, trial) {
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
    let mut idle_polls = 0usize;
    let mut stall = None;
    let envelope = |seq: u64, body: Command| Envelope {
        protocol: PROTOCOL.into(),
        session: session.clone(),
        context: ctx.clone(),
        seq,
        command: Id::new(format!("f{seq}")).unwrap(),
        body,
    };
    let mut inbox = adapter.exchange(&[]);
    let end = loop {
        for env in inbox {
            let r = guard.receive_envelope(env);
            match r.effect {
                Some(Effect::Offer(d)) => {
                    idle_polls = 0;
                    ledger.offer(d);
                }
                Some(Effect::Ack { of, status, .. }) => ledger.ack(&of, status),
                Some(Effect::Settle { decision, choice, phase, accesses, .. }) => {
                    idle_polls = 0;
                    ledger.settle(&decision, &choice, phase, accesses);
                }
                Some(Effect::Observe(o)) => {
                    if o.op.boundary == Boundary::Custom && o.op.name == geo_search::explore::STALLED_OP {
                        stall = Some(match o.values.get("reason") {
                            Some(Value::Str(s)) => s.clone(),
                            _ => "stalled".into(),
                        });
                    }
                    run.observations.push(o);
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
                idle_polls += 1;
                if idle_polls > MAX_IDLE_POLLS {
                    break format!("stalled: adapter exceeded {MAX_IDLE_POLLS} idle polls without settling");
                }
                let more = adapter.exchange(&[]);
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
        let choice = if let Some(want) = forced.get(next)
            && d.eligible.iter().any(|a| &a.id == want)
        {
            next += 1;
            want.clone()
        } else {
            let pending: BTreeSet<&Id> = forced[next.min(forced.len())..].iter().collect();
            let mut held_back: BTreeSet<&Id> = pending.clone();
            for alt in &d.eligible {
                if pending.contains(&alt.id)
                    && let Some(AlternativeKind::Fault { of, .. }) = &alt.kind
                {
                    held_back.insert(of);
                }
            }
            // Prefer an ordinary alternative that does not conflict with a later forced alternative or fault.
            if let Some(a) = d.eligible.iter().find(|a| a.kind.is_none() && !held_back.contains(&a.id)) {
                a.id.clone()
            } else if let Some(j) = (next..forced.len()).find(|&j| d.eligible.iter().any(|a| a.id == forced[j])) {
                if run.divergence.is_none() {
                    run.divergence = Some(format!(
                        "{} was not offered before only later forced alternatives remained",
                        forced.get(next).map(|x| x.to_string()).unwrap_or_default()
                    ));
                }
                next = j + 1;
                forced[j].clone()
            } else {
                d.eligible
                    .iter()
                    .find(|a| a.kind.is_none())
                    .or_else(|| d.eligible.first())
                    .map(|a| a.id.clone())
                    .expect("open decision has at least one eligible alternative")
            }
        };
        let env = envelope(seq, Command::Apply { decision: d.id.clone(), choice: choice.clone() });
        seq += 1;
        idle_polls = 0;
        if let Err(e) = ledger.permit(&d.id, &choice, env.command.clone()) {
            break format!("invalid: {e}");
        }
        let mut offered = d.clone();
        offered.chosen = Some(choice.clone());
        run.decisions.push(offered);
        run.schedule.push(choice);
        inbox = adapter.exchange(&[env]);
    };
    let late = adapter.exchange(&[envelope(seq, Command::Stop { reason: end.clone() })]);
    for env in late {
        let r = guard.receive_envelope(env);
        match r.effect {
            Some(Effect::Ack { of, status, .. }) => ledger.ack(&of, status),
            Some(Effect::Settle { decision, choice, phase, accesses, .. }) => {
                ledger.settle(&decision, &choice, phase, accesses)
            }
            Some(Effect::Observe(o)) => run.observations.push(o),
            _ => {}
        }
    }
    ledger.finish();
    run.nonconformance = ledger.findings().iter().map(|f| f.to_string()).collect();
    if run.divergence.is_none() && next < forced.len() {
        run.divergence = Some(format!(
            "forced alternative {} (step {}/{}) was never offered",
            forced[next],
            next + 1,
            forced.len()
        ));
    }
    run.end = if !run.nonconformance.is_empty() && end == "complete" {
        format!("invalid: {}", run.nonconformance.join("; "))
    } else {
        end
    };
    run
}

// --------------------------------------------------- geo_replay::Runner

/// Synthetic single-setup-node recipe so `geo_replay::shrink` keeps the adapter intact
/// and runs full delta-debugging (`ddmin`) over `witness.forced`.
fn adapter_witness_recipe(command: &str) -> WorkloadRecipe {
    let actor = Actor { id: Id::new("adapter").unwrap(), principal: None, entities: vec![], authority: None };
    let node = ActionNode {
        id: Id::new("adapter").unwrap(),
        actor: Id::new("adapter").unwrap(),
        stage: Stage::Setup,
        op: OperationRef { boundary: Boundary::Process, name: command.to_string() },
        inputs: BTreeMap::new(),
        outputs: BTreeMap::new(),
        after: vec![],
        source: Some(WorkloadSource::Task),
        expect: Some(Expectation::Write),
        completion: None,
        workflow: None,
        retry_of: None,
    };
    let graph = ActionGraph { id: Id::new("stdio-adapter").unwrap(), actors: vec![actor], slots: vec![], nodes: vec![node] };
    WorkloadRecipe {
        id: Id::new("stdio-adapter").unwrap(),
        graph,
        sources: vec![WorkloadSource::Task],
        evidence: vec![],
        pins: None,
        parameters: BTreeMap::new(),
        gaps: vec![],
        replayable: true,
    }
}

/// `geo_replay::Runner` implementation driving an external [`StdioAdapter`].
pub struct StdioReplayRunner<'a, A: Adapter + ?Sized> {
    adapter: &'a mut A,
    session: Id,
    target_rule: Id,
    target_digest: Digest,
    rules: Vec<RuleVersion>,
    max_permits: usize,
    run_count: u64,
}

impl<'a, A: Adapter + ?Sized> StdioReplayRunner<'a, A> {
    pub fn new(
        adapter: &'a mut A,
        session: Id,
        target_rule: Id,
        target_digest: Digest,
        rules: Vec<RuleVersion>,
        max_permits: usize,
    ) -> Self {
        StdioReplayRunner { adapter, session, target_rule, target_digest, rules, max_permits, run_count: 0 }
    }
}

impl<A: Adapter + ?Sized> Runner for StdioReplayRunner<'_, A> {
    fn run(&mut self, w: &Witness) -> Result<Observed, String> {
        self.run_count += 1;
        let trial = Id::new(format!("shrink-r{}", self.run_count)).unwrap();
        let run = run_forced_stdio(self.adapter, &self.session, &trial, &w.forced, self.max_permits);
        if run.end.starts_with("reset:") {
            return Err(run.end);
        }
        let complete = run.complete();
        let viols = evaluate_trial(&run.observations, &self.rules, complete, complete);
        let mut checks: Vec<Checked> = vec![];
        let mut saw_target = false;
        for v in viols {
            if v.digest == self.target_digest {
                saw_target = true;
            }
            checks.push(Checked {
                digest: v.digest,
                result: CheckResult {
                    rule: v.rule,
                    verdict: CheckVerdict::Violated,
                    intent: v.intent,
                    witnesses: v.witnesses,
                    detail: v.detail,
                },
            });
        }
        if !saw_target {
            checks.push(Checked {
                digest: self.target_digest.clone(),
                result: CheckResult {
                    rule: self.target_rule.clone(),
                    verdict: CheckVerdict::SatisfiedOnObservedExecution,
                    intent: IntentLevel::ApprovedRule,
                    witnesses: vec![],
                    detail: "no violation observed".into(),
                },
            });
        }
        let outcomes = w
            .recipe
            .graph
            .nodes
            .iter()
            .map(|n| NodeOutcome {
                node: n.id.clone(),
                expected: n.expect,
                observed: Expectation::Write,
                status: Some(0),
                committed: run.schedule.len() as u64,
                receipts: 0,
                completed: Some(complete),
                attribution: Attribution::None,
                detail: run.end.clone(),
            })
            .collect();
        Ok(Observed { checks, outcomes, schedule: run.schedule, divergence: run.divergence, complete })
    }
}

// ------------------------------------------------------------ explore_adapter

/// Explore an external `geo/2` stdio adapter with conformance, optional frontier persistence,
/// order-sensitive monitors, violation detection, shrinking, and replay bundle export.
pub fn explore_adapter(opts: &AdapterExploreOptions, log: &dyn Fn(&str)) -> Result<AdapterExploreReport> {
    let mut adapter = spawn_adapter(&opts.command, &opts.args)?;
    let needs_conformance = matches!(opts.strategy, SearchStrategy::SleepSets | SearchStrategy::SourceDpor);
    let adapter_id = if opts.args.is_empty() {
        format!("stdio:{}", opts.command)
    } else {
        format!("stdio:{} {}", opts.command, opts.args.join(" "))
    };

    let mut dependence = Dependence::new(monitors_from_specs(&opts.order_sensitive));
    let mut conformance_json = None;

    if needs_conformance || opts.check_conformance {
        log(&format!("checking adapter conformance ({adapter_id})..."));
        let conf_budget = SearchBudget {
            trials: opts.conformance_trials.max(1),
            permits: geo_search::permits_for(opts.conformance_trials.max(1), opts.depth),
            depth: opts.depth,
        };
        let rep = conformance::check(&adapter_id, &mut adapter, conf_budget);
        let passed = rep.passed();
        conformance_json = Some(json!({
            "adapter": rep.adapter,
            "passed": passed,
            "probes": rep.probes,
            "findings": rep.findings,
            "reach": canonical_json(&rep.reach),
        }));
        if !passed {
            log(&format!("conformance failed: {}", rep.findings.join("; ")));
            if needs_conformance {
                return Ok(AdapterExploreReport {
                    adapter: opts.command.clone(),
                    adapter_args: opts.args.clone(),
                    strategy: opts.strategy.as_str().into(),
                    seed: opts.seed,
                    resumed_from_frontier: false,
                    frontier_saved: None,
                    conformance: conformance_json,
                    reach: canonical_json(&rep.reach),
                    findings: vec![],
                    shrunk: None,
                    replay_saved: None,
                    undecodable: adapter.undecodable.clone(),
                    trials_run: 0,
                    outcome: "incomplete".into(),
                    exit_code: 2,
                });
            }
        } else if let Some(ev) = rep.evidence() {
            dependence = dependence.with_evidence(ev);
        }
    }

    let permits = opts.permits.unwrap_or_else(|| geo_search::permits_for(opts.trials, opts.depth));
    let desired_budget = SearchBudget { trials: opts.trials, permits, depth: opts.depth };

    let mut resumed_from_frontier = false;
    let mut explorer = if let Some(fpath) = &opts.frontier
        && fpath.exists()
    {
        let raw = std::fs::read(fpath).with_context(|| format!("reading frontier {}", fpath.display()))?;
        let saved = Frontier::decode(&raw).map_err(|e| anyhow!("invalid frontier {}: {e}", fpath.display()))?;
        adapter.set_generation_floor(saved.generation);
        let mut x = Explorer::resume(saved, dependence.clone()).map_err(|e| anyhow!("cannot resume frontier: {e}"))?;
        let cur = x.config().budget.clone();
        if desired_budget.trials > cur.trials || desired_budget.permits > cur.permits {
            let extended = SearchBudget {
                trials: desired_budget.trials.max(cur.trials),
                permits: desired_budget.permits.max(cur.permits),
                depth: cur.depth,
            };
            x.extend_budget(extended).map_err(|e| anyhow!("cannot extend frontier budget: {e}"))?;
        }
        resumed_from_frontier = true;
        log(&format!("resumed frontier from {}", fpath.display()));
        x
    } else {
        let cfg = Config {
            campaign: Id::new("stdio-explore").unwrap(),
            strategy: opts.strategy,
            seed: opts.seed,
            budget: desired_budget,
            dependence: dependence.clone(),
        };
        Explorer::new(cfg).map_err(|e| anyhow!("{e}"))?
    };

    let mut findings: Vec<AdapterFinding> = vec![];
    let mut seen_finding_keys: BTreeSet<(String, Vec<String>)> = BTreeSet::new();
    let mut trials_run = 0u64;
    let mut first_violation_meta: Option<(Id, Digest, Vec<Id>, String)> = None;

    while let Some(trial) = explorer.next_trial(&mut adapter) {
        trials_run += 1;
        let settled = trial.end == End::Complete;
        let complete = settled && trial.unknown_outcomes == 0;
        let schedule_str: Vec<String> = trial.schedule.iter().map(|a| a.id.to_string()).collect();
        let viols = evaluate_trial(&trial.observations, &opts.rules, settled, complete);
        for v in viols {
            let gating = v.intent != IntentLevel::CandidateRule;
            let key = (v.rule.to_string(), schedule_str.clone());
            if seen_finding_keys.insert(key) {
                let fid = format!("af-{}", findings.len() + 1);
                if gating && first_violation_meta.is_none() {
                    let ids: Vec<Id> = trial.schedule.iter().map(|a| a.id.clone()).collect();
                    first_violation_meta = Some((v.rule.clone(), v.digest.clone(), ids, fid.clone()));
                }
                findings.push(AdapterFinding {
                    id: fid,
                    rule: v.rule.to_string(),
                    rule_digest: v.digest.to_string(),
                    intent: v.intent.as_str().to_string(),
                    gating,
                    detail: v.detail,
                    trial: trial.id.to_string(),
                    schedule: schedule_str.clone(),
                    evidence: v.evidence,
                });
            }
        }
        if opts.stop_on_violation && first_violation_meta.is_some() {
            break;
        }
    }

    let reach = explorer.reach();

    // Save durable frontier if requested.
    let mut frontier_saved = None;
    if let Some(fpath) = &opts.frontier {
        if let Some(parent) = fpath.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let encoded = explorer.frontier().encode();
        write_atomic(fpath, &encoded)?;
        frontier_saved = Some(fpath.display().to_string());
    }

    // Optional schedule shrinking on first confirmed violation.
    let mut shrunk: Option<AdapterShrinkSummary> = None;
    if opts.shrink
        && let Some((rule_id, rule_digest, orig_schedule, fid)) = &first_violation_meta
    {
        log(&format!("shrinking {fid} ({} forced steps)...", orig_schedule.len()));
        let recipe = adapter_witness_recipe(&opts.command);
        let original = Witness { recipe, forced: orig_schedule.clone() };
        let obligation = Obligation { rule: rule_id.clone(), digest: rule_digest.clone() };
        let mut runner = StdioReplayRunner::new(
            &mut adapter,
            Id::new("stdio.shrink").unwrap(),
            rule_id.clone(),
            rule_digest.clone(),
            opts.rules.clone(),
            orig_schedule.len() + SHRINK_PERMIT_HEADROOM,
        );
        let cfg = geo_replay::shrink::Config {
            budget: SHRINK_BUDGET,
            rounds: SHRINK_ROUNDS,
            confirm: SHRINK_CONFIRM,
        };
        match geo_replay::shrink::shrink(&obligation, original, &mut runner, &cfg) {
            Ok(s) => {
                shrunk = Some(AdapterShrinkSummary {
                    finding: fid.clone(),
                    rule: rule_id.to_string(),
                    original_forced: s.report.original.forced,
                    shrunk_forced: s.report.result.forced,
                    forced: s.witness.forced.iter().map(|i| i.to_string()).collect(),
                    minimality: s.report.minimality.as_str().to_string(),
                    runs: s.report.runs,
                    accepted: true,
                    error: None,
                });
            }
            Err(e) => {
                shrunk = Some(AdapterShrinkSummary {
                    finding: fid.clone(),
                    rule: rule_id.to_string(),
                    original_forced: orig_schedule.len() as u32,
                    shrunk_forced: orig_schedule.len() as u32,
                    forced: orig_schedule.iter().map(|i| i.to_string()).collect(),
                    minimality: "smallest_known".into(),
                    runs: 0,
                    accepted: false,
                    error: Some(e.to_string()),
                });
            }
        }
    }

    // Optional portable replay bundle export.
    let mut replay_saved = None;
    if let Some(rpath) = &opts.save_replay
        && let Some(lead) = findings.iter().find(|f| f.gating).or_else(|| findings.first())
    {
        let (forced, was_shrunk, minimality) = match &shrunk {
            Some(s) if s.accepted => (s.forced.clone(), true, Some(s.minimality.clone())),
            _ => (lead.schedule.clone(), false, None),
        };
        let bundle = AdapterReplayBundle {
            format: REPLAY_BUNDLE_FORMAT_VERSION,
            adapter: opts.command.clone(),
            adapter_args: opts.args.clone(),
            rule: lead.rule.clone(),
            rule_digest: lead.rule_digest.clone(),
            intent: lead.intent.clone(),
            detail: lead.detail.clone(),
            original_schedule: lead.schedule.clone(),
            forced,
            shrunk: was_shrunk,
            minimality,
            seed: opts.seed,
            strategy: opts.strategy.as_str().to_string(),
        };
        if let Some(parent) = rpath.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        write_atomic(rpath, &serde_json::to_vec_pretty(&bundle)?)?;
        replay_saved = Some(rpath.display().to_string());
    }

    let has_confirmed = findings.iter().any(|f| f.gating);
    let incomplete = reach.halted.is_some()
        || reach.exhausted.is_some()
        || !reach.finished
        || reach.invalid > 0
        || !adapter.undecodable.is_empty();

    let (outcome, exit_code) = if has_confirmed {
        ("violated".to_string(), 1)
    } else if incomplete {
        ("incomplete".to_string(), 2)
    } else {
        ("clean".to_string(), 0)
    };

    Ok(AdapterExploreReport {
        adapter: opts.command.clone(),
        adapter_args: opts.args.clone(),
        strategy: opts.strategy.as_str().to_string(),
        seed: opts.seed,
        resumed_from_frontier,
        frontier_saved,
        conformance: conformance_json,
        reach: canonical_json(&reach),
        findings,
        shrunk,
        replay_saved,
        undecodable: adapter.undecodable.clone(),
        trials_run,
        outcome,
        exit_code,
    })
}

/// Replay a saved [`AdapterReplayBundle`] deterministically against an external stdio adapter.
pub fn replay_adapter(opts: &AdapterReplayOptions) -> Result<AdapterReplayReport> {
    let raw = std::fs::read(&opts.bundle)
        .with_context(|| format!("reading replay bundle {}", opts.bundle.display()))?;
    let bundle: AdapterReplayBundle = serde_json::from_slice(&raw)
        .with_context(|| format!("parsing replay bundle {}", opts.bundle.display()))?;
    let forced_ids: Vec<Id> = bundle
        .forced
        .iter()
        .map(|s| Id::new(s).map_err(|e| anyhow!("invalid forced id {s:?}: {e}")))
        .collect::<Result<_>>()?;
    let target_digest = Digest::parse(&bundle.rule_digest)
        .ok_or_else(|| anyhow!("invalid rule_digest in bundle: {}", bundle.rule_digest))?;

    let mut adapter = spawn_adapter(&opts.command, &opts.args)?;
    let run = run_forced_stdio(
        &mut adapter,
        &Id::new("stdio.replay").unwrap(),
        &Id::new("replay-1").unwrap(),
        &forced_ids,
        forced_ids.len() + REPLAY_PERMIT_HEADROOM,
    );
    if run.end.starts_with("reset:") {
        bail!("adapter reset failed during replay: {}", run.end);
    }

    let schedule: Vec<String> = run.schedule.iter().map(|i| i.to_string()).collect();
    let complete = run.complete();
    let viols = evaluate_trial(&run.observations, &opts.rules, complete, complete);
    let mut violations = vec![];
    let mut reproduced = false;
    let mut detail = String::new();
    for (idx, v) in viols.into_iter().enumerate() {
        if v.digest == target_digest || v.rule.as_str() == bundle.rule {
            reproduced = true;
            detail = v.detail.clone();
        }
        violations.push(AdapterFinding {
            id: format!("replay-v{}", idx + 1),
            rule: v.rule.to_string(),
            rule_digest: v.digest.to_string(),
            intent: v.intent.as_str().to_string(),
            gating: v.intent != IntentLevel::CandidateRule,
            detail: v.detail,
            trial: "replay-1".into(),
            schedule: schedule.clone(),
            evidence: v.evidence,
        });
    }

    let exact_schedule = run.divergence.is_none()
        && (schedule == bundle.original_schedule || (bundle.shrunk && schedule.len() >= bundle.forced.len()));

    let exit_code = if run.divergence.is_some() || !complete || !adapter.undecodable.is_empty() {
        2
    } else if reproduced {
        0
    } else {
        1
    };

    if detail.is_empty() {
        detail = if reproduced {
            bundle.detail.clone()
        } else if let Some(div) = &run.divergence {
            format!("diverged: {div}")
        } else {
            format!("rule {} did not break during replay", bundle.rule)
        };
    }

    Ok(AdapterReplayReport {
        adapter: opts.command.clone(),
        adapter_args: opts.args.clone(),
        bundle: opts.bundle.display().to_string(),
        rule: bundle.rule,
        rule_digest: bundle.rule_digest,
        reproduced: reproduced && run.divergence.is_none() && complete && adapter.undecodable.is_empty(),
        exact_schedule,
        divergence: run.divergence,
        end: run.end,
        forced: bundle.forced,
        schedule,
        detail,
        violations,
        nonconformance: run.nonconformance,
        exit_code,
    })
}

/// Run [`explore_adapter`] and emit CI report JSON + JUnit XML with standard CI exit codes:
/// 0 clean & complete, 1 confirmed violation, 2 incomplete/exhausted/invalid/stalled, 3 infra error.
pub fn ci_adapter(opts: &AdapterExploreOptions, log: &dyn Fn(&str)) -> AdapterCiReport {
    match explore_adapter(opts, log) {
        Ok(rep) => {
            let junit = junit_adapter(&rep);
            let json = serde_json::to_value(&rep).unwrap_or_else(|_| json!({}));
            let exit_code = rep.exit_code;
            AdapterCiReport { report: rep, json, junit, exit_code }
        }
        Err(e) => {
            let msg = format!("{e:#}");
            let rep = AdapterExploreReport {
                adapter: opts.command.clone(),
                adapter_args: opts.args.clone(),
                strategy: opts.strategy.as_str().to_string(),
                seed: opts.seed,
                resumed_from_frontier: false,
                frontier_saved: None,
                conformance: None,
                reach: J::Null,
                findings: vec![],
                shrunk: None,
                replay_saved: None,
                undecodable: vec![],
                trials_run: 0,
                outcome: "infrastructure".into(),
                exit_code: 3,
            };
            let json = json!({
                "adapter": opts.command,
                "adapter_args": opts.args,
                "outcome": "infrastructure",
                "exit_code": 3,
                "error": msg,
            });
            let junit = junit_document(&[junit_suite(
                "geometer.adapter",
                &[junit_case("geometer.adapter", "spawn", Some(("error", "infrastructure", msg)))],
            )]);
            AdapterCiReport { report: rep, json, junit, exit_code: 3 }
        }
    }
}

fn junit_adapter(rep: &AdapterExploreReport) -> String {
    let mut cases = vec![];
    if let Some(conf) = &rep.conformance {
        if conf["passed"] == true {
            cases.push(junit_case("geometer.adapter", "conformance", None));
        } else {
            let msg = conf["findings"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join("; "))
                .unwrap_or_else(|| "conformance failed".into());
            cases.push(junit_case("geometer.adapter", "conformance", Some(("error", "conformance", msg))));
        }
    }
    if rep.findings.is_empty() {
        let name = format!("explore ({})", rep.strategy);
        if rep.exit_code == 0 {
            cases.push(junit_case("geometer.adapter", &name, None));
        } else {
            let why = rep.reach["halted"]
                .as_str()
                .or_else(|| rep.reach["exhausted"].as_str())
                .unwrap_or("exploration did not finish within limits");
            cases.push(junit_case("geometer.adapter", &name, Some(("error", "incomplete", why.into()))));
        }
    } else {
        for f in &rep.findings {
            let name = format!("{} ({})", f.rule, f.trial);
            if f.gating {
                cases.push(junit_case(
                    "geometer.adapter",
                    &name,
                    Some(("failure", "confirmed_failure", format!("{}\nschedule: {}", f.detail, f.schedule.join(" ")))),
                ));
            } else {
                cases.push(junit_case(
                    "geometer.adapter",
                    &name,
                    Some(("skipped", "", format!("candidate violation: {}", f.detail))),
                ));
            }
        }
    }
    junit_document(&[junit_suite("geometer.adapter", &cases)])
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FaultHoldbackAdapter {
        ctx: Option<ExecutionContext>,
        session: Option<Id>,
        seq: u64,
        step: usize,
    }

    impl FaultHoldbackAdapter {
        fn env(&mut self, body: Command) -> Envelope {
            let seq = self.seq;
            self.seq += 1;
            Envelope {
                protocol: PROTOCOL.into(),
                session: self.session.clone().unwrap(),
                context: self.ctx.clone().unwrap(),
                seq,
                command: Id::new(format!("a{seq}")).unwrap(),
                body,
            }
        }
        fn offer(&mut self, id: &str, alts: Vec<Alternative>) -> Envelope {
            let d = Decision {
                id: Id::new(id).unwrap(),
                context: self.ctx.clone().unwrap(),
                trigger: "step".into(),
                eligible: alts,
                excluded: BTreeMap::new(),
                chosen: None,
            };
            self.env(Command::Offer { decision: d })
        }
    }

    fn alt(id: &str, kind: Option<AlternativeKind>) -> Alternative {
        Alternative {
            id: Id::new(id).unwrap(),
            op: OperationRef { boundary: Boundary::Custom, name: id.into() },
            actor: None,
            footprints: vec![],
            enabled_by: Some(vec![]),
            kind,
        }
    }

    impl Adapter for FaultHoldbackAdapter {
        fn begin(&mut self, session: &Id, trial: &Id) -> std::result::Result<ExecutionContext, String> {
            self.session = Some(session.clone());
            self.seq = 0;
            self.step = 0;
            let ctx = ExecutionContext::TestTrial { campaign: None, trial: trial.clone(), generation: Some(1) };
            self.ctx = Some(ctx.clone());
            Ok(ctx)
        }

        fn exchange(&mut self, inbox: &[Envelope]) -> Vec<Envelope> {
            let mut out = vec![];
            if inbox.is_empty() && self.step == 0 {
                // Offer ordinary a0, its fault a0+fault, and ordinary helper b0.
                // Forced schedule wants [b1, a0+fault] where b1 is enabled after b0.
                // Ordinary a0 MUST be held back because a0+fault targets `of: a0`.
                let alts = vec![
                    alt("a0", None),
                    alt(
                        "a0+fault",
                        Some(AlternativeKind::Fault { class: FaultClass::TimeoutAfterEffect, of: Id::new("a0").unwrap() }),
                    ),
                    alt("b0", None),
                ];
                out.push(self.offer("d1", alts));
                return out;
            }
            for e in inbox {
                if let Command::Apply { decision, choice } = &e.body {
                    out.push(self.env(Command::Ack {
                        of: e.command.clone(),
                        status: CommandStatus::Applied,
                        detail: None,
                    }));
                    out.push(self.env(Command::Settle {
                        decision: decision.clone(),
                        choice: choice.clone(),
                        phase: Phase::Committed,
                        accesses: Some(vec![]),
                        detail: None,
                    }));
                    self.step += 1;
                    if choice.as_str() == "b0" {
                        let alts = vec![
                            alt("a0", None),
                            alt(
                                "a0+fault",
                                Some(AlternativeKind::Fault {
                                    class: FaultClass::TimeoutAfterEffect,
                                    of: Id::new("a0").unwrap(),
                                }),
                            ),
                            alt("b1", None),
                        ];
                        out.push(self.offer("d2", alts));
                    } else if choice.as_str() == "b1" {
                        let alts = vec![
                            alt("a0", None),
                            alt(
                                "a0+fault",
                                Some(AlternativeKind::Fault {
                                    class: FaultClass::TimeoutAfterEffect,
                                    of: Id::new("a0").unwrap(),
                                }),
                            ),
                        ];
                        out.push(self.offer("d3", alts));
                    }
                }
            }
            out
        }
    }

    #[test]
    fn forced_fault_holds_back_base_ordinary_alternative() {
        let mut a = FaultHoldbackAdapter { ctx: None, session: None, seq: 0, step: 0 };
        let forced = vec![Id::new("b1").unwrap(), Id::new("a0+fault").unwrap()];
        let run = run_forced_stdio(&mut a, &Id::new("s1").unwrap(), &Id::new("t1").unwrap(), &forced, 16);
        assert!(run.divergence.is_none(), "unexpected divergence: {:?}", run.divergence);
        assert_eq!(run.end, "complete");
        let sched: Vec<&str> = run.schedule.iter().map(|i| i.as_str()).collect();
        assert_eq!(sched, vec!["b0", "b1", "a0+fault"]);
    }

    struct EndlessObserveAdapter {
        ctx: Option<ExecutionContext>,
        session: Option<Id>,
        seq: u64,
    }

    impl EndlessObserveAdapter {
        fn env(&mut self, body: Command) -> Envelope {
            let seq = self.seq;
            self.seq += 1;
            Envelope {
                protocol: PROTOCOL.into(),
                session: self.session.clone().unwrap(),
                context: self.ctx.clone().unwrap(),
                seq,
                command: Id::new(format!("e{seq}")).unwrap(),
                body,
            }
        }
    }

    impl Adapter for EndlessObserveAdapter {
        fn begin(&mut self, session: &Id, trial: &Id) -> std::result::Result<ExecutionContext, String> {
            self.session = Some(session.clone());
            self.seq = 0;
            let ctx = ExecutionContext::TestTrial { campaign: None, trial: trial.clone(), generation: Some(1) };
            self.ctx = Some(ctx.clone());
            Ok(ctx)
        }

        fn exchange(&mut self, inbox: &[Envelope]) -> Vec<Envelope> {
            if inbox.is_empty() && self.seq == 0 {
                let d = Decision {
                    id: Id::new("d1").unwrap(),
                    context: self.ctx.clone().unwrap(),
                    trigger: "step".into(),
                    eligible: vec![alt("a0", None)],
                    excluded: BTreeMap::new(),
                    chosen: None,
                };
                return vec![self.env(Command::Offer { decision: d })];
            }
            if inbox.iter().any(|e| matches!(e.body, Command::Stop { .. })) {
                return vec![];
            }
            // Acknowledge Apply (or respond to polls) with endless Observe frames, never settling.
            let mut out = vec![];
            for e in inbox {
                if matches!(e.body, Command::Apply { .. }) {
                    out.push(self.env(Command::Ack {
                        of: e.command.clone(),
                        status: CommandStatus::Applied,
                        detail: None,
                    }));
                }
            }
            let obs = Observation {
                id: Id::new(format!("o{}", self.seq)).unwrap(),
                context: self.ctx.clone().unwrap(),
                seq: self.seq,
                phase: Phase::Committed,
                source: Id::new("buggy").unwrap(),
                actor: None,
                principal: None,
                action: None,
                intent: None,
                attempt: None,
                op: OperationRef { boundary: Boundary::Custom, name: "tick".into() },
                footprints: vec![],
                entities: vec![],
                values: BTreeMap::new(),
                txn: None,
                causes: vec![],
                observer: true,
            };
            out.push(self.env(Command::Observe { observation: obs }));
            out
        }
    }

    #[test]
    fn forced_run_caps_endless_idle_polls_without_settling() {
        let mut a = EndlessObserveAdapter { ctx: None, session: None, seq: 0 };
        let run = run_forced_stdio(&mut a, &Id::new("s1").unwrap(), &Id::new("t1").unwrap(), &[], 16);
        assert!(run.end.starts_with("stalled:"), "expected stalled end, got {:?}", run.end);
    }
}
