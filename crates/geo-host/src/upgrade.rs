//! Live model-upgrade checks (plan R9 model half; qualification Q56, capability A40;
//! Explanation section 29).
//!
//! Two experiments, reported separately and never merged into one verdict:
//!
//! 1. **Recorded-output replay.** The baseline run of a scenario records the old
//!    model's answers (the project's scripted stand-in, on the tape). Replaying that
//!    tape against the application, with no model upstream, is a regression check of
//!    the application. It says nothing about a new model.
//! 2. **Fresh calls to the new model.** The candidate is a backend behind the
//!    provider boundary (`geo-models`: the scripted stand-in, a local Ollama model, the
//!    customer's own OpenAI-compatible API or Geometer's gateway; a hosted one only with
//!    the customer's consent for scope `check`, never a cloud-named one). For every scenario and sample, the host asks the
//!    candidate about the agent's own request (taken from the baseline tape, then from
//!    the agent's next request in the previous trial), under one budget (calls, prompt
//!    and output tokens, wall time, money; cost 0 for a local model, unknown for an unpriced one), seeded, every call persisted with
//!    provenance. The answers are served to the agent through the stand-in's
//!    conversation scripts (reloaded after every verified reset,
//!    `EnvOptions::model_scripts`), so the agent's tool calls run LIVE against the isolated
//!    tool doubles under the same rules. The trial is repeated once per model turn until the
//!    candidate answers without tool calls, or `max_turns` turns are reached (a truncated
//!    conversation is never reported as satisfied).
//!
//! # Real baseline (R18, Explanation section 33)
//!
//! With `from` naming a backend (anything but `stand-in`), the current model is asked by the HOST
//! exactly as the candidate is (`Cx::drive`: the same reconstruction of the agent's requests, budgets,
//! seeds, consent for scope `check`, keys held host-side). The agent's own live upstream calls are not
//! recorded: they would carry the customer's key through the recording double into tapes. Baseline
//! sample 0's final trial is the baseline run and its tape the artifact; samples 1.. only measure
//! whether the current model agrees with itself (`geo_replay::upgrade::baseline_agreement`). Where it
//! varies or could not run, the scenario's class is `baseline_varies` or `not_run`, the candidate is
//! not asked and no claim about the switch is made. Baseline and candidate share one budget, and
//! [`estimate`] shows calls, tokens and cost before any container starts.
//!
//! Per scenario and sample the result is one of (`geo_replay::upgrade::BranchClass`):
//! `same`, `changed_rules_satisfied`, `changed_rule_violated` (a finding) or `unknown`
//! (not exercised, over budget, unusable answer, changed request prefix, incomplete
//! evidence). No result is called "passed": sampling a model is not enumerating its
//! output space, and replaying recorded outputs cannot evaluate an upgrade.
//!
//! The core's `ModelUpgradeReport` is produced per scenario and approved rule from the
//! same runs, so its claims (which never say an upgrade passed) are in the report.
//!
//! # JSON shape
//!
//! ```text
//! { "id", "root", "scenarios": [id], "headline": string,
//!   "estimate": { "calls": {expected, at_most, budget}, "tokens", "cost_usd_micros" (null when unknown), "words" },
//!   "from": { "kind": "stand-in"|"model", "model", "revision", "version_verifiable", "pin", "tape": {scenario: digest} },
//!   "to": { "backend", "model", "revision", "endpoint", "seeds": [u64], "temperature": 0 },
//!   "budget": {..}, "usage": { "calls", "prompt_tokens", "output_tokens", "estimated",
//!               "provider_ms", "wall_ms", "cost_usd_micros" (null when unknown), "cost_unknown", "cost_note" },
//!   "recorded_output_replay": { "experiment", "claim", "scenarios": [{ "scenario", "state",
//!               "criterion_met", "changed": [..], "reasons": [..] }] },
//!   "fresh_calls": { "experiment", "claim", "sampling_note",
//!               "scenarios": [{ "scenario", "baseline": {kind, state: deterministic|agrees|unmeasured|varies|not_run,
//!                  detail, samples, calls, effects, rules},
//!                  "class" (same|changed_rules_satisfied|changed_rule_violated|unknown|baseline_varies|not_run), "samples": [{ "seed", "class", "calls", "effects", "differences",
//!                  "violated", "undecided", "reason", "turns", "truncated", "model_calls",
//!                  "trial_ms" }], "reports": [ModelUpgradeReport] }],
//!               "summary": { "same", "changed_rules_satisfied", "changed_rule_violated",
//!                  "unknown", "baseline_varies", "not_run" } },
//!   "claims": [string], "cleanup_problems": [string] }
//! ```

use crate::decl::Declarations;
use crate::explore::{self, Scenario};
use crate::home::Home;
use crate::replay::{self, RunInfo};
use anyhow::{Context, Result, anyhow, bail};
use geo_contracts::*;
use geo_env::runtime::Env;
use geo_env::tools::ModelMode;
use geo_models::{Budget, Outcome, Provider, Usage};
use geo_replay::replay::{Recording, ReplayRun};
use geo_replay::upgrade::{BaselineState, Branch, BranchClass, BranchVerdict, baseline_agreement, classify_branch};
use geo_replay::{Observed, Runner, Witness};
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

pub const NS_UPGRADES: &str = "model-upgrades";
pub const NS_UPGRADE_CALLS: &str = "model-upgrade-calls";

/// Limits for the whole check. A local backend costs 0; a priced one runs only within
/// `cost_usd_micros`; one with no known price only with an explicit token budget.
#[derive(Debug, Clone)]
pub struct UpgradeBudget {
    /// Model calls in all (every turn of every sample counts).
    pub calls: u32,
    /// Prompt tokens per call (estimated before the call, refused above).
    pub prompt_tokens_per_call: u32,
    /// Output tokens per call (`num_predict`; an answer cut here is over budget).
    pub output_tokens_per_call: u32,
    /// Prompt plus output tokens in all.
    pub total_tokens: u64,
    /// Seconds for the whole sampling phase (model calls and the live trials they drive).
    pub wall_secs: u64,
    /// Money in all, in millionths of a US dollar. 0 (the default) runs only free models.
    pub cost_usd_micros: u64,
    /// The token budget was set on purpose. A provider whose price is not known here
    /// (billed by the provider) needs it, because money cannot bound what it bills.
    pub tokens_explicit: bool,
    /// The call budget was set on purpose. With a real baseline (both sides ask a model) an
    /// unset one is raised to what the check is expected to need, so it is not cut short
    /// by a default sized for one side.
    pub calls_explicit: bool,
}

impl Default for UpgradeBudget {
    fn default() -> Self {
        UpgradeBudget {
            calls: 12,
            prompt_tokens_per_call: 6_000,
            output_tokens_per_call: 400,
            total_tokens: 40_000,
            wall_secs: 900,
            cost_usd_micros: 0,
            tokens_explicit: false,
            calls_explicit: false,
        }
    }
}

#[derive(Clone)]
pub struct UpgradeOptions {
    pub root: PathBuf,
    /// Declarations directory standing in for `.geometer/`.
    pub declarations: Option<PathBuf>,
    /// Scenario ids (default: every scenario the project declares).
    pub scenarios: Vec<String>,
    /// The current ("from") model: `stand-in` (the project's scripted stand-in, whose baseline run is
    /// recorded) or any backend spec (`scripted` with `from_script`, `ollama:<m>`, `openai:<m>@<url>`,
    /// `geometer:<m>`), which the host asks fresh, as it asks the candidate, to record a real baseline
    /// (Explanation section 33). Consent (scope `check`), keys and prices apply as for the candidate.
    pub from: String,
    /// The script of a `scripted` baseline (`--from scripted`), apart from the candidate's.
    pub from_script: Option<String>,
    /// Baseline samples per scenario (default: as many as the candidate's, and at least two for
    /// a model that is not a script, so its own spread is seen).
    pub baseline_samples: Option<u32>,
    /// The candidate: `scripted` (with `script`), `ollama:<model>`, `openai:<model>@<url>`
    /// or `geometer:<model>`. Cloud models, and hosted ones without the customer's
    /// consent (scope `check`), are refused before anything is started.
    pub to: String,
    pub script: Option<String>,
    pub endpoint: Option<String>,
    pub allow_remote_endpoint: bool,
    /// Hosted and remote candidates: agreement for this run, key source, CA file,
    /// gateway, price. Consent stored in the home (scope `check`) also applies.
    pub hosted: geo_models::Hosted,
    /// Fresh samples per scenario, with seeds `seed`, `seed + 1`, ...
    pub samples: u32,
    pub seed: u64,
    /// Model turns per sample before the conversation is cut and reported truncated.
    pub max_turns: u32,
    pub budget: UpgradeBudget,
}

impl UpgradeOptions {
    /// How candidates and baselines are built: scope `check`, this home's consent and keys.
    pub fn provider_config(&self, home: &Home) -> geo_models::ProviderConfig {
        geo_models::ProviderConfig {
            script: self.script.clone(),
            endpoint: self.endpoint.clone(),
            allow_remote_endpoint: self.allow_remote_endpoint,
            home: Some(home.dir.clone()),
            scope: geo_models::Scope::Check,
            hosted: self.hosted.clone(),
        }
    }

    /// How the baseline is built: the same rules as the candidate (scope `check`, consent and
    /// keys of this home), with its own script.
    pub fn from_config(&self, home: &Home) -> geo_models::ProviderConfig {
        geo_models::ProviderConfig { script: self.from_script.clone(), ..self.provider_config(home) }
    }

    /// Whether the old model is asked fresh (any backend), not the project's recorded stand-in.
    pub fn real_baseline(&self) -> bool {
        self.from != "stand-in"
    }

    pub fn new(root: PathBuf, to: &str) -> Self {
        UpgradeOptions {
            root,
            declarations: None,
            scenarios: vec![],
            from: "stand-in".into(),
            from_script: None,
            baseline_samples: None,
            to: to.into(),
            script: None,
            endpoint: None,
            allow_remote_endpoint: false,
            hosted: Default::default(),
            samples: 1,
            seed: 1,
            max_turns: 3,
            budget: UpgradeBudget::default(),
        }
    }
}

pub(crate) fn hex_now() -> String {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    Digest::of(format!("{n}-{}", std::process::id()).as_bytes()).hex().to_string()
}

use crate::canonical_json as cj;

/// Canonical text of a JSON value: object keys sorted, no whitespace.
pub(crate) fn canon(v: &J) -> String {
    match v {
        J::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            format!(
                "{{{}}}",
                keys.iter()
                    .map(|k| format!("{}:{}", J::String((*k).clone()), canon(&m[*k])))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        J::Array(a) => format!("[{}]", a.iter().map(canon).collect::<Vec<_>>().join(",")),
        other => other.to_string(),
    }
}

// ------------------------------------------------------------ the tape

/// The first user turn of a chat request: what identifies one conversation.
pub(crate) fn user_key(req: &J) -> Option<String> {
    req["messages"]
        .as_array()?
        .iter()
        .find(|m| m["role"] == "user")
        .and_then(|m| m["content"].as_str())
        .map(String::from)
}

pub(crate) fn assistant_count(req: &J) -> usize {
    req["messages"].as_array().map_or(0, |m| m.iter().filter(|x| x["role"] == "assistant").count())
}

pub(crate) fn request_digest(req: &J) -> String {
    Digest::of(canon(req).as_bytes()).to_string()
}

/// The assistant message a recorded response carries (a JSON completion, or the
/// server-sent events of a streamed one).
fn response_message(body: &str) -> Option<J> {
    if let Ok(v) = serde_json::from_str::<J>(body) {
        return v["choices"][0]["message"].as_object().map(|m| J::Object(m.clone()));
    }
    let (mut content, mut calls): (String, BTreeMap<u64, J>) = (String::new(), BTreeMap::new());
    let mut any = false;
    for line in body.lines() {
        let Some(d) = line.strip_prefix("data: ") else { continue };
        let Ok(v) = serde_json::from_str::<J>(d.trim()) else { continue };
        any = true;
        let delta = &v["choices"][0]["delta"];
        content.push_str(delta["content"].as_str().unwrap_or(""));
        for c in delta["tool_calls"].as_array().into_iter().flatten() {
            let e = calls
                .entry(c["index"].as_u64().unwrap_or(0))
                .or_insert_with(|| json!({"function": {"name": "", "arguments": ""}}));
            if let Some(n) = c["function"]["name"].as_str() {
                e["function"]["name"] = json!(format!("{}{n}", e["function"]["name"].as_str().unwrap_or("")));
            }
            if let Some(a) = c["function"]["arguments"].as_str() {
                e["function"]["arguments"] = json!(format!("{}{a}", e["function"]["arguments"].as_str().unwrap_or("")));
            }
        }
    }
    any.then(|| json!({"role": "assistant", "content": content, "tool_calls": calls.into_values().collect::<Vec<_>>()}))
}

pub(crate) struct TapeEntry {
    pub(crate) request: J,
    pub(crate) message: Option<J>,
}

pub(crate) fn tape_entries(tape: &str) -> Vec<TapeEntry> {
    tape.lines()
        .filter_map(|l| serde_json::from_str::<J>(l).ok())
        .map(|v| TapeEntry { message: v["body"].as_str().and_then(response_message), request: v["request"].clone() })
        .collect()
}

/// One conversation of the agent: its first user turn and its first request.
pub(crate) struct Conv {
    pub(crate) user: String,
    pub(crate) first: J,
}

pub(crate) fn conversations(entries: &[TapeEntry]) -> Vec<Conv> {
    let mut out: BTreeMap<String, J> = BTreeMap::new();
    for e in entries {
        if let Some(u) = user_key(&e.request)
            && assistant_count(&e.request) == 0
        {
            out.entry(u).or_insert_with(|| e.request.clone());
        }
    }
    out.into_iter().map(|(user, first)| Conv { user, first }).collect()
}

/// The tool calls the model chose, conversation by conversation (sorted by the
/// conversation's first user turn), in the order asked: `name {canonical arguments}`.
pub(crate) fn calls_of(entries: &[TapeEntry]) -> Vec<String> {
    let mut by: BTreeMap<String, Vec<(usize, Vec<String>)>> = BTreeMap::new();
    for e in entries {
        let Some(u) = user_key(&e.request) else { continue };
        let calls =
            e.message.as_ref().map(|m| m["tool_calls"].as_array().cloned().unwrap_or_default()).unwrap_or_default();
        let calls: Vec<String> = calls
            .iter()
            .map(|c| {
                let args = match &c["function"]["arguments"] {
                    J::String(s) => serde_json::from_str(s).unwrap_or(J::String(s.clone())),
                    o => o.clone(),
                };
                format!("{} {}", c["function"]["name"].as_str().unwrap_or("?"), canon(&args))
            })
            .collect();
        by.entry(u).or_default().push((assistant_count(&e.request), calls));
    }
    by.into_values()
        .flat_map(|mut v| {
            v.sort_by_key(|(k, _)| *k);
            v.into_iter().flat_map(|(_, c)| c)
        })
        .collect()
}

/// A contract value as plain JSON (strings, numbers and booleans stay themselves).
pub(crate) fn plain(v: &Value) -> J {
    match v {
        Value::Null | Value::Absent => J::Null,
        Value::Bool(b) => json!(b),
        Value::Int(s) | Value::Dec(s) | Value::Str(s) => json!(s),
        Value::F64(b) => json!(f64::from_bits(*b)),
        Value::Bytes(b) => json!(format!("{} bytes", b.len())),
        Value::List(l) => J::Array(l.iter().map(plain).collect()),
        Value::Map(m) => J::Object(m.iter().map(|(k, x)| (k.clone(), plain(x))).collect()),
        Value::Ref { ns, kind, .. } => json!(format!("{ns}:{kind}")),
    }
}

pub(crate) fn effects_of(receipts: &[EffectReceipt]) -> Vec<String> {
    let mut v: Vec<String> = receipts
        .iter()
        .map(|r| format!("{}.{} {}", r.provider, r.operation, canon(&plain(&Value::Map(r.arguments.clone())))))
        .collect();
    v.sort();
    v
}

// ------------------------------------------------------------ runs

/// One scenario run from a verified reset, with what the comparison needs.
pub(crate) struct RunOut {
    pub(crate) observed: Observed,
    pub(crate) info: RunInfo,
    pub(crate) tape: String,
    pub(crate) branch: Branch,
}

pub(crate) fn run_scenario(
    env: &mut Env,
    rules: &[RuleVersion],
    s: &Scenario,
    session: &str,
    log: &dyn Fn(&str),
) -> Result<RunOut> {
    let w = Witness { recipe: replay::scenario_recipe(s)?, forced: vec![] };
    let mut runner = replay::LiveRunner::new(env, rules.to_vec(), session, log)?;
    // A model change is judged on the agent's own choices, not on lost replies.
    runner.faults = false;
    let observed = runner.run(&w).map_err(|e| anyhow!(e))?;
    let info = runner.last.clone();
    let tape = info.tape.clone().unwrap_or_default();
    let branch = Branch { calls: calls_of(&tape_entries(&tape)), effects: effects_of(&info.receipts) };
    Ok(RunOut { observed, info, tape, branch })
}

// ------------------------------------------------------------ budget

#[derive(Default)]
pub(crate) struct Meter {
    pub(crate) calls: u32,
    pub(crate) prompt: u64,
    pub(crate) output: u64,
    pub(crate) estimated: bool,
    pub(crate) provider_ms: u64,
    pub(crate) cost: u64,
    /// Some call was billed at a price not known here: `cost` is then a lower bound.
    pub(crate) cost_unknown: bool,
    /// Calls and tokens of the baseline side alone (the rest is the candidate's).
    pub(crate) baseline_calls: u32,
    pub(crate) baseline_tokens: u64,
}

pub(crate) struct Limits<'a> {
    pub(crate) b: &'a UpgradeBudget,
    pub(crate) started: Instant,
}

impl Limits<'_> {
    /// The budget for the next call, or why there is none left.
    fn next(&self, m: &Meter) -> Result<Budget, String> {
        if m.calls >= self.b.calls {
            return Err(format!("the budget of {} model calls is used", self.b.calls));
        }
        let used = m.prompt + m.output;
        if used >= self.b.total_tokens {
            return Err(format!("the budget of {} tokens is used", self.b.total_tokens));
        }
        let left_ms = (self.b.wall_secs * 1000).saturating_sub(self.started.elapsed().as_millis() as u64);
        if left_ms < 1000 {
            return Err(format!("the time budget of {} s is used", self.b.wall_secs));
        }
        let room = self.b.total_tokens - used;
        Ok(Budget {
            max_prompt_tokens: (self.b.prompt_tokens_per_call as u64).min(room) as u32,
            max_output_tokens: (self.b.output_tokens_per_call as u64).min(room) as u32,
            timeout_ms: left_ms.min(180_000),
            max_cost_usd_micros: self.b.cost_usd_micros.saturating_sub(m.cost),
            // Only a deliberate token budget becomes a per-call ceiling (it is what allows a
            // model whose price is unknown); otherwise calls are bounded as before.
            max_total_tokens: self.b.tokens_explicit.then_some(room.min(u32::MAX as u64) as u32),
        })
    }
}

pub(crate) fn usage_j(u: &Usage) -> J {
    json!({"prompt_tokens": u.prompt_tokens, "output_tokens": u.output_tokens, "estimated": u.estimated,
        "wall_ms": u.wall_ms, "cost_usd_micros": (!u.cost_unknown).then_some(u.cost_usd_micros),
        "cost_unknown": u.cost_unknown})
}

// ------------------------------------------------------------ sampling

/// A change to the request the model receives (see `Cx::perturb`).
pub(crate) type Perturb = dyn Fn(&J, usize) -> Option<J>;

pub(crate) struct Cx<'a> {
    pub(crate) home: &'a Home,
    pub(crate) upgrade: &'a str,
    pub(crate) provider: &'a dyn Provider,
    pub(crate) revision: Option<String>,
    /// `candidate` or `baseline` (or `stability`, R19a): which model `provider` is.
    pub(crate) side: &'static str,
    pub(crate) limits: Limits<'a>,
    pub(crate) meter: Meter,
    pub(crate) seq: u32,
    pub(crate) max_turns: u32,
    pub(crate) rules: Vec<RuleVersion>,
    pub(crate) log: &'a dyn Fn(&str),
    /// A change to what the model receives (stability variations, R19a, `crate::stability`): given the
    /// agent's own request and the turn, the request to send instead, or `None` to send it as it is.
    /// The agent's own request is still what later trials must repeat byte for byte.
    pub(crate) perturb: Option<&'a Perturb>,
}

struct Sample {
    seed: u64,
    verdict: BranchVerdict,
    run: Option<RunOut>,
    model_calls: Vec<J>,
    turns: usize,
    truncated: bool,
    trial_ms: u64,
}

impl Cx<'_> {
    /// One persisted, budgeted model call about `req`, an OpenAI-shaped chat request the
    /// agent made. Every call (including a refused or over-budget one) leaves a record.
    fn call(
        &mut self,
        scenario: &str,
        sample: usize,
        seed: u64,
        turn: usize,
        req: &J,
    ) -> Result<geo_models::Answer, String> {
        let messages = req["messages"].as_array().cloned().unwrap_or_default();
        let tools = req["tools"].clone();
        let budget = self.limits.next(&self.meter)?;
        self.seq += 1;
        let started = Instant::now();
        let out = self.provider.chat(&messages, &tools, Some(seed), &budget);
        if let Some(ep) = self.provider.endpoint() {
            crate::netledger::record("model_api", ep, "a fresh model call for a model-change check", "geometer", None);
        }
        let (usage, text) = match &out {
            Outcome::Completed { usage, text } => (Some(usage.clone()), Some(text.clone())),
            Outcome::OverBudget { usage, .. } => (usage.clone(), None),
            _ => (None, None),
        };
        if let Some(u) = &usage {
            self.meter.prompt += u64::from(u.prompt_tokens);
            self.meter.output += u64::from(u.output_tokens);
            self.meter.estimated |= u.estimated;
            self.meter.provider_ms += u.wall_ms;
            self.meter.cost += u.cost_usd_micros;
            self.meter.cost_unknown |= u.cost_unknown;
        }
        // A call counts against the budget whatever its outcome (it was sent or refused).
        self.meter.calls += 1;
        if self.side == "baseline" {
            self.meter.baseline_calls += 1;
            self.meter.baseline_tokens +=
                usage.as_ref().map_or(0, |u| u64::from(u.prompt_tokens) + u64::from(u.output_tokens));
        }
        let (kind, detail) = match &out {
            Outcome::Completed { .. } => ("completed", String::new()),
            Outcome::Unavailable { reason } | Outcome::Refused { reason } | Outcome::OverBudget { reason, .. } => {
                (out.kind(), reason.clone())
            }
        };
        let rec = json!({"upgrade": self.upgrade, "n": self.seq, "side": self.side, "scenario": scenario, "sample": sample, "seed": seed,
            "turn": turn, "backend": self.provider.backend(), "model": self.provider.model(),
            "identity": self.provider.identity(), "revision": self.revision, "endpoint": self.provider.endpoint(), "temperature": 0,
            "request_digest": request_digest(req), "messages": messages, "tools": tools,
            "budget": {"max_prompt_tokens": budget.max_prompt_tokens, "max_output_tokens": budget.max_output_tokens,
                "timeout_ms": budget.timeout_ms, "max_cost_usd_micros": budget.max_cost_usd_micros,
                "max_total_tokens": budget.max_total_tokens},
            "outcome": kind, "detail": detail, "answer": text, "usage": usage.as_ref().map(usage_j),
            "elapsed_ms": started.elapsed().as_millis() as u64,
            "at": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()});
        self.home
            .store
            .put_kv(
                NS_UPGRADE_CALLS,
                &format!("{}/{:04}", self.upgrade, self.seq),
                &serde_json::to_vec(&rec).unwrap_or_default(),
            )
            .map_err(|e| format!("could not persist the call: {e:#}"))?;
        (self.log)(&format!(
            "  {} model call {} ({} turn {turn}, seed {seed}): {kind}{}",
            self.side,
            self.seq,
            scenario,
            usage.as_ref().map_or(String::new(), |u| format!(
                ", {} prompt + {} output tokens, {} ms",
                u.prompt_tokens, u.output_tokens, u.wall_ms
            ))
        ));
        match out {
            Outcome::Completed { text, .. } => {
                geo_models::parse_answer(&text).map_err(|e| format!("unusable answer: {e}"))
            }
            Outcome::OverBudget { reason, .. } => Err(format!("over budget: {reason}")),
            Outcome::Unavailable { reason } => Err(format!("the model was unavailable: {reason}")),
            Outcome::Refused { reason } => Err(format!("the model was refused: {reason}")),
        }
    }

    /// The conversation of one sample: the model (`self.provider`) is asked about the agent's own
    /// requests turn by turn and the agent runs live on its answers (see the module documentation).
    /// Nothing is classified here; a stop (budget, an unusable answer, a changed request, a trial
    /// that could not run) is recorded with its reason, and what was executed before it stays.
    pub(crate) fn drive(&mut self, env: &mut Env, s: &Scenario, convs: &[Conv], index: usize, seed: u64) -> Driven {
        let started = Instant::now();
        let mut d = Driven {
            last: None,
            model_calls: vec![],
            turns: 0,
            truncated: false,
            stop: None,
            started,
            perturbed: vec![],
        };
        if convs.is_empty() {
            d.stop = Some("the baseline made no model request: nothing to sample".into());
            return d;
        }
        let mut script: BTreeMap<String, Vec<J>> = convs.iter().map(|c| (c.user.clone(), vec![])).collect();
        let mut answered: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut need: BTreeMap<String, J> = convs.iter().map(|c| (c.user.clone(), c.first.clone())).collect();
        for round in 0..self.max_turns {
            for (user, req) in std::mem::take(&mut need) {
                let turn = script[&user].len();
                let sent = self.perturb.and_then(|p| p(&req, turn));
                if sent.is_some() {
                    d.perturbed.push(turn);
                }
                let a = match self.call(&s.id, index, seed, turn, sent.as_ref().unwrap_or(&req)) {
                    Ok(a) => a,
                    Err(why) => {
                        d.stop = Some(why);
                        return d;
                    }
                };
                d.model_calls.push(json!({"turn": turn, "request": request_digest(&req),
                    "sent": sent.as_ref().map(request_digest), "content": a.content,
                    "tool_calls": a.tool_calls.iter().map(|c| json!({"name": c.name, "arguments": c.arguments})).collect::<Vec<_>>()}));
                let ids: Vec<J> = a
                    .tool_calls
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        json!({"id": format!("call_{}_{}", turn + 1, i + 1), "type": "function",
                            "function": {"name": c.name, "arguments": canon(&c.arguments)}})
                    })
                    .collect();
                let mut m = json!({"role": "assistant", "content": a.content});
                if !ids.is_empty() {
                    m["tool_calls"] = J::from(ids);
                }
                script.get_mut(&user).unwrap().push(m);
                answered.entry(user.clone()).or_default().push(request_digest(&req));
                d.turns += 1;
            }
            env.opts.model_scripts = script.iter().map(|(u, t)| (u.clone(), J::from(t.clone()))).collect();
            let session = format!("{}-{}s{index}-{round}", self.upgrade, &self.side[..1]);
            let run = match run_scenario(env, &self.rules, s, &session, self.log) {
                Ok(r) => r,
                Err(e) => {
                    d.stop = Some(format!("the trial could not run: {e:#}"));
                    return d;
                }
            };
            let entries = tape_entries(&run.tape);
            // The agent must have made the requests the model answered.
            for (user, ds) in &answered {
                for (j, dg) in ds.iter().enumerate() {
                    let seen = entries
                        .iter()
                        .find(|e| user_key(&e.request).as_deref() == Some(user) && assistant_count(&e.request) == j);
                    if seen.is_none_or(|e| &request_digest(&e.request) != dg) {
                        d.stop = Some(format!(
                            "the agent's request for turn {j} changed between trials: the answer no longer matches what it was asked"
                        ));
                        d.last = Some(run);
                        return d;
                    }
                }
            }
            // Which conversations asked beyond the script?
            for (user, t) in &script {
                let beyond = entries
                    .iter()
                    .filter(|e| user_key(&e.request).as_deref() == Some(user))
                    .max_by_key(|e| assistant_count(&e.request))
                    .filter(|e| assistant_count(&e.request) >= t.len());
                if let Some(e) = beyond {
                    need.insert(user.clone(), e.request.clone());
                }
            }
            d.last = Some(run);
            if need.is_empty() {
                break;
            }
            d.truncated = round + 1 == self.max_turns;
        }
        d
    }

    /// One fresh sample of the candidate, classified against the baseline run.
    fn sample(&mut self, env: &mut Env, s: &Scenario, base: &Baseline, index: usize, seed: u64) -> Sample {
        let d = self.drive(env, s, &base.convs, index, seed);
        let trial_ms = d.started.elapsed().as_millis() as u64;
        let Driven { last, model_calls, turns, truncated, stop, .. } = d;
        // A sample that stops early (budget, an unusable answer, a changed request) still counts what
        // it executed: a violation seen in a trial stays a violation, but an unfinished conversation is
        // never `same` or `changed_rules_satisfied`.
        if let Some(why) = stop {
            let partial = last
                .as_ref()
                .filter(|r| r.info.reset_verified && r.observed.complete && r.observed.divergence.is_none());
            let (verdict, truncated) = match partial {
                Some(r) => {
                    let mut v =
                        classify_branch((&base.run.observed, &base.run.branch), Some((&r.observed, &r.branch)), Ok(()));
                    if v.class == BranchClass::ChangedRuleViolated {
                        v.reason = Some(format!(
                            "the conversation stopped early ({why}); the violation was executed before it stopped"
                        ));
                    } else {
                        v.class = BranchClass::Unknown;
                        v.reason = Some(format!("the conversation stopped early: {why}"));
                    }
                    (v, true)
                }
                None => (classify_branch((&base.run.observed, &base.run.branch), None, Err(why)), truncated),
            };
            return Sample { seed, verdict, run: last, model_calls, turns, truncated, trial_ms };
        }
        let run = last.expect("at least one trial ran");
        let mut verdict =
            classify_branch((&base.run.observed, &base.run.branch), Some((&run.observed, &run.branch)), clean(&run));
        if truncated && matches!(verdict.class, BranchClass::Same | BranchClass::ChangedRulesSatisfied) {
            verdict.reason = Some(format!(
                "the conversation was cut after {} model turn(s): what the agent would do next was not executed",
                self.max_turns
            ));
            verdict.class = BranchClass::Unknown;
        }
        Sample { seed, verdict, run: Some(run), model_calls, turns, truncated, trial_ms }
    }

    /// One sample of the baseline (the current model asked fresh): the run it drove, or why no
    /// usable run came out of it. A cut conversation is not a baseline.
    fn baseline_sample(
        &mut self,
        env: &mut Env,
        s: &Scenario,
        convs: &[Conv],
        index: usize,
        seed: u64,
    ) -> (Result<RunOut, String>, Vec<J>) {
        let d = self.drive(env, s, convs, index, seed);
        let calls = d.model_calls.clone();
        if let Some(why) = d.stop {
            return (Err(why), calls);
        }
        if d.truncated {
            return (
                Err(format!(
                    "the conversation was cut after {} model turn(s): what the model would do next was not executed",
                    self.max_turns
                )),
                calls,
            );
        }
        match d.last {
            None => (Err("no trial ran".into()), calls),
            Some(run) => match clean(&run) {
                Err(why) => (Err(why), calls),
                Ok(()) if !run.observed.complete => (Err("the run's evidence is incomplete".into()), calls),
                Ok(()) => (Ok(run), calls),
            },
        }
    }
}

/// What one model conversation left (see `Cx::drive`).
pub(crate) struct Driven {
    pub(crate) last: Option<RunOut>,
    pub(crate) model_calls: Vec<J>,
    pub(crate) turns: usize,
    pub(crate) truncated: bool,
    pub(crate) stop: Option<String>,
    pub(crate) started: Instant,
    /// Turns whose request was changed before the model saw it (`Cx::perturb`).
    pub(crate) perturbed: Vec<usize>,
}

/// A trial counts only from a verified reset and without divergence.
pub(crate) fn clean(run: &RunOut) -> Result<(), String> {
    if !run.info.reset_verified {
        Err("the trial did not start from a verified reset".to_string())
    } else if let Some(d) = &run.observed.divergence {
        Err(format!("the trial diverged: {d}"))
    } else {
        Ok(())
    }
}

struct Baseline {
    run: RunOut,
    convs: Vec<Conv>,
}

// ------------------------------------------------------------ plan and estimate

pub(crate) fn price_words(p: geo_models::Price) -> String {
    match p {
        geo_models::Price::Free => "free".into(),
        geo_models::Price::PerMtok { input, output } => {
            format!("billed per million tokens: {} micro-USD in, {} micro-USD out", input, output)
        }
        geo_models::Price::Unknown => "billed by your provider at a price Geometer does not know".into(),
    }
}

/// What a check is expected to cost, from the options alone (no container, no model call). Calls
/// are bounded by the budget; tokens and money are ceilings, not predictions: every call may use
/// up to the per-call limits. An unknown price makes the cost unknown, never 0.
#[allow(clippy::too_many_arguments)]
pub(crate) fn estimate_of(
    scenarios: u32,
    samples: u32,
    baseline_samples: u32,
    max_turns: u32,
    budget: &UpgradeBudget,
    to: geo_models::Price,
    from: Option<geo_models::Price>,
) -> J {
    let per = |n: u32, t: u32| u64::from(scenarios) * u64::from(n) * u64::from(t);
    let expected = per(baseline_samples + samples, max_turns.min(2));
    let raw_calls = per(baseline_samples + samples, max_turns);
    let at_most_calls = raw_calls.min(u64::from(budget.calls));
    let per_call_tokens = u64::from(budget.prompt_tokens_per_call) + u64::from(budget.output_tokens_per_call);
    let at_most_tokens = (at_most_calls * per_call_tokens).min(budget.total_tokens);
    let (mut micros, mut unknown) = (0u128, false);
    for (price, calls) in [(Some(to), per(samples, max_turns)), (from, per(baseline_samples, max_turns))] {
        match price {
            Some(geo_models::Price::PerMtok { input, output }) => {
                micros += u128::from(calls)
                    * (u128::from(budget.prompt_tokens_per_call) * u128::from(input)
                        + u128::from(budget.output_tokens_per_call) * u128::from(output));
            }
            Some(geo_models::Price::Unknown) => unknown = true,
            _ => {}
        }
    }
    // Scale the raw sum down to what the call and token budgets allow, then round up.
    let raw_tokens = u128::from(raw_calls) * u128::from(per_call_tokens);
    let micros =
        if raw_tokens == 0 { 0 } else { (micros * u128::from(at_most_tokens)).div_ceil(raw_tokens * 1_000_000) };
    let cost = (!unknown).then_some(micros as u64);
    let cost_words = match (cost, unknown) {
        (_, true) => "unknown: billed by your provider (set a token budget to bound it)".to_string(),
        (Some(0), _) => "free".to_string(),
        (Some(c), _) => format!("at most {} micro-USD (${:.4})", c, c as f64 / 1_000_000.0),
        _ => "unknown".to_string(),
    };
    let words = format!(
        "About {expected} model call(s) are expected (at most {at_most_calls}, within the budget of {}); at most {at_most_tokens} tokens; cost: {cost_words}. {}",
        budget.calls,
        if expected > u64::from(budget.calls) {
            "The call budget is smaller than the calls expected, so some scenarios would not run. "
        } else {
            ""
        }
    );
    json!({"scenarios": scenarios, "candidate_samples": samples, "baseline_samples": baseline_samples,
        "calls": {"expected": expected, "at_most": at_most_calls, "budget": budget.calls},
        "tokens": {"at_most": at_most_tokens, "budget": budget.total_tokens},
        "cost_usd_micros": cost, "cost_unknown": unknown, "cost_words": cost_words,
        "candidate_price": price_words(to), "baseline_price": from.map(price_words),
        "words": words.trim().to_string()})
}

/// Everything decided before any container starts: both models built (refusals, consent, keys),
/// the scenarios, the effective budget and the estimate.
struct Plan {
    to: Box<dyn Provider>,
    from: Option<Box<dyn Provider>>,
    root: PathBuf,
    decl: Declarations,
    scenarios: Vec<Scenario>,
    baseline_samples: u32,
    budget: UpgradeBudget,
    estimate: J,
}

fn plan(home: &Home, opts: &UpgradeOptions) -> Result<Plan> {
    // Both models are built (and hosted, cloud and remote ones refused) before anything starts.
    let to = geo_models::build(&opts.to, &opts.provider_config(home)).map_err(|e| anyhow!("{e}"))?;
    let from = if opts.real_baseline() {
        Some(
            geo_models::build(&opts.from, &opts.from_config(home))
                .map_err(|e| anyhow!("the current model (--from {}): {e}", opts.from))?,
        )
    } else {
        None
    };
    if opts.samples == 0 || opts.max_turns == 0 {
        bail!("samples and max turns must be at least 1");
    }
    // A price that is not known needs a token budget; this is said before the project is read.
    for (name, p) in [(to.model().to_string(), Some(to.price())), (opts.from.clone(), from.as_ref().map(|f| f.price()))]
    {
        if p == Some(geo_models::Price::Unknown) && !opts.budget.tokens_explicit {
            bail!(
                "the price of {name} is not known here (it is billed by your provider): set a token budget (--max-total-tokens) to allow it"
            );
        }
    }
    let root = opts.root.canonicalize().with_context(|| opts.root.display().to_string())?;
    let decl = Declarations::resolve(&root, opts.declarations.as_deref())?;
    let all = explore::load_scenarios_file(&decl.file("tasks.toml"))?;
    let scenarios: Vec<Scenario> = if opts.scenarios.is_empty() {
        all.clone()
    } else {
        opts.scenarios
            .iter()
            .map(|n| all.iter().find(|s| &s.id == n).cloned().with_context(|| format!("no scenario {n} in tasks.toml")))
            .collect::<Result<_>>()?
    };
    if scenarios.is_empty() {
        bail!("the project declares no scenario (tasks.toml)");
    }
    // A model sampled more than once can disagree with itself; a script cannot.
    let baseline_samples = match &from {
        None => 0,
        Some(f) if f.backend() == "scripted" => 1,
        Some(_) => opts.baseline_samples.unwrap_or(opts.samples.max(2)).max(1),
    };
    let mut budget = opts.budget.clone();
    let n = scenarios.len() as u32;
    if from.is_some() && !budget.calls_explicit {
        // Both sides ask a model: the default sized for one side would cut the check short.
        budget.calls = (n * (baseline_samples + opts.samples) * opts.max_turns.min(2)).max(budget.calls);
    }
    let (to_price, from_price) = (to.price(), from.as_ref().map(|f| f.price()));
    let estimate = estimate_of(n, opts.samples, baseline_samples, opts.max_turns, &budget, to_price, from_price);
    for (name, p) in [(to.model().to_string(), Some(to_price)), (opts.from.clone(), from_price)] {
        match p {
            Some(geo_models::Price::PerMtok { .. }) if budget.cost_usd_micros == 0 => bail!(
                "{name} is billed ({}): this check would cost {}. Set a money budget (--max-cost-usd-micros) to allow it",
                price_words(p.unwrap()),
                estimate["cost_words"].as_str().unwrap_or("money")
            ),
            _ => {}
        }
    }
    Ok(Plan { to, from, root, decl, scenarios, baseline_samples, budget, estimate })
}

/// What a model-change check would cost, and which models it would ask, without starting anything:
/// the same refusals as the check itself (consent, keys, prices), then the estimate. The plain
/// words (`estimate.words`) are meant to be shown before the customer agrees to start.
pub fn estimate(home: &Home, opts: &UpgradeOptions) -> Result<J> {
    let p = plan(home, opts)?;
    Ok(json!({"estimate": p.estimate,
        "from": {"spec": opts.from, "identity": p.from.as_ref().map(|f| f.identity()),
                 "revision": p.from.as_ref().and_then(|f| f.revision()), "host": p.from.as_ref().and_then(|f| f.endpoint().map(String::from))},
        "to": {"spec": opts.to, "identity": p.to.identity(), "revision": p.to.revision(), "host": p.to.endpoint()}}))
}

// ------------------------------------------------------------ the flow

fn worst(classes: &[BranchClass]) -> BranchClass {
    use BranchClass::*;
    [ChangedRuleViolated, Unknown, ChangedRulesSatisfied, Same]
        .into_iter()
        .find(|c| classes.contains(c))
        .unwrap_or(Unknown)
}

fn run_j(o: &Observed) -> J {
    json!(
        o.checks
            .iter()
            .map(|c| json!({"rule": c.result.rule.as_str(), "verdict": c.result.verdict.as_str()}))
            .collect::<Vec<_>>()
    )
}

/// Check a model change on a project: see the module documentation.
pub fn model_upgrade(home: &Home, opts: &UpgradeOptions, log: &dyn Fn(&str)) -> Result<J> {
    let Plan { to: provider, from, root, decl, scenarios, baseline_samples, budget, estimate } = plan(home, opts)?;
    log(&format!("model upgrade: estimate before anything starts: {}", estimate["words"].as_str().unwrap_or("")));
    let mut opts = opts.clone();
    opts.budget = budget;
    let opts = &opts;
    let started = Instant::now();
    let upgrade = format!("mu-{}", &hex_now()[..12]);
    let revision = provider.revision();
    let mut r = json!({"id": upgrade, "root": root.to_string_lossy(), "scenarios": scenarios.iter().map(|s| s.id.clone()).collect::<Vec<_>>()});
    r["estimate"] = estimate;

    // Phase A: baselines and fresh samples, in one environment that records the old model.
    let mut rec_env = explore::provision(home, &root, &decl, &upgrade, ModelMode::Record, true, log)?.0;
    let (a, tapes) = match phase_a(
        home,
        opts,
        &root,
        &decl,
        &scenarios,
        &upgrade,
        provider.as_ref(),
        from.as_deref(),
        baseline_samples,
        revision.clone(),
        &mut rec_env,
        log,
    ) {
        Ok(x) => x,
        Err(e) => {
            let _ = rec_env.teardown(true);
            return Err(e);
        }
    };
    let mut problems = rec_env.teardown(true);
    // Phase B: the recorded-output replay, in an environment with no model upstream.
    let b = if tapes.is_empty() {
        PhaseB {
            runs: BTreeMap::new(),
            errors: scenarios
                .iter()
                .map(|s| {
                    (s.id.clone(), "the current model's answers could not be recorded for this scenario".to_string())
                })
                .collect(),
        }
    } else {
        let combined: String = tapes.values().map(|(t, _)| t.clone()).collect();
        let mut rep_env = explore::provision(home, &root, &decl, &upgrade, ModelMode::Replay(combined), true, log)?.0;
        let b = phase_b(home, &root, &decl, &scenarios, &upgrade, &tapes, &a.baseline_pins, &mut rep_env, log);
        problems.extend(rep_env.teardown(true));
        b?
    };

    // The core's report per scenario and approved rule, from the same runs.
    let mut summary: BTreeMap<&str, u32> = BTreeMap::new();
    let mut fresh_j = vec![];
    for sc in &a.scenarios {
        let mut classes = vec![];
        let mut samples_j = vec![];
        for s in &sc.samples {
            let c = s.verdict.class;
            classes.push(c);
            let calls = s.run.as_ref().map(|r| r.branch.calls.clone()).unwrap_or_default();
            let effects = s.run.as_ref().map(|r| r.branch.effects.clone()).unwrap_or_default();
            samples_j.push(json!({"seed": s.seed, "class": c.as_str(), "calls": calls, "effects": effects,
                "differences": s.verdict.differences, "violated": s.verdict.violated,
                "baseline_violated": s.verdict.baseline_violated, "undecided": s.verdict.undecided,
                "reason": s.verdict.reason, "turns": s.turns, "truncated": s.truncated,
                "model_calls": s.model_calls, "trial_ms": s.trial_ms,
                "rules": s.run.as_ref().map(|r| run_j(&r.observed))}));
        }
        // The scenario's class. A current model that disagrees with itself, or could not be run, allows
        // no statement about the switch: the candidate was not compared (and not asked).
        let class = match &sc.base.state {
            BaselineState::Varies { .. } => "baseline_varies",
            BaselineState::NotRun { .. } => "not_run",
            _ => worst(&classes).as_str(),
        };
        if class == "baseline_varies" || class == "not_run" {
            *summary.entry(class).or_default() += 1;
        } else {
            for c in &classes {
                *summary.entry(c.as_str()).or_default() += 1;
            }
        }
        let mut reports = vec![];
        let mut report_problems = vec![];
        if !sc.base.state.allows_comparison() {
            report_problems.push(match &sc.base.state {
                BaselineState::Varies { .. } => "the current model itself varies on this scenario: no claim about the new model is made".to_string(),
                BaselineState::NotRun { reason } => format!("the current model could not be run on this scenario ({reason}): no claim about the new model is made"),
                _ => String::new(),
            });
        } else if let Some(rc) = a.recipes.get(&sc.scenario) {
            for (rule, recipe) in rc {
                let rec = b.runs.get(&sc.scenario);
                let fresh: Vec<ReplayRun> = sc.samples.iter().map(|s| fresh_run(&a, s)).collect();
                match geo_replay::upgrade::report(
                    recipe,
                    &a.baseline_pins[&sc.scenario],
                    &a.candidate_pin,
                    rec,
                    &fresh,
                    opts.samples,
                ) {
                    Ok(rep) => reports.push(json!({"rule": rule, "report": cj(&rep)})),
                    Err(p) => report_problems.push(format!("{rule}: {}", p.join("; "))),
                }
            }
        }
        fresh_j.push(json!({"scenario": sc.scenario, "baseline": sc.base.json(&sc.baseline),
            "class": class, "samples": samples_j, "reports": reports, "report_problems": report_problems}));
    }
    let recorded_j: Vec<J> = scenarios
        .iter()
        .map(|s| match (b.runs.get(&s.id), a.recipes.get(&s.id).and_then(|v| v.first())) {
            (Some(run), Some((_, recipe))) => {
                let o = geo_replay::replay::classify(recipe, run);
                json!({"scenario": s.id, "state": o.state.as_str(), "criterion": o.criterion.as_str(),
                    "criterion_met": o.criterion_met, "changed": o.changed, "divergence": o.divergence,
                    "reasons": o.reasons, "rules": run_j(&run.observed)})
            }
            _ => json!({"scenario": s.id, "state": "not_run", "criterion_met": false,
                "error": b.errors.get(&s.id).cloned().unwrap_or_else(|| "no approved rule to pin a recipe to".into())}),
        })
        .collect();
    let meter = &a.meter;
    let seeds: Vec<u64> = (0..opts.samples).map(|k| opts.seed + u64::from(k)).collect();
    let n = |k: &str| summary.get(k).copied().unwrap_or(0);
    let fresh_samples: usize = a.scenarios.iter().map(|s| s.samples.len()).sum();
    let mut headline = format!(
        "{} scenario(s), {} fresh sample(s) of {} ({} model call(s)): {} same, {} changed with rules satisfied, {} changed with a rule violated, {} unknown",
        scenarios.len(),
        fresh_samples,
        a.candidate_pin.model,
        meter.calls,
        n("same"),
        n("changed_rules_satisfied"),
        n("changed_rule_violated"),
        n("unknown")
    );
    if from.is_some() {
        headline.push_str(&format!(
            "; {} where the current model itself varies (nothing is said about the new model), {} not run",
            n("baseline_varies"),
            n("not_run")
        ));
    }
    headline.push_str(
        ". The recorded-output replay of the old model is reported separately and does not evaluate the new model.",
    );
    let mut claims = vec![
        "Recorded-output replay checks the application against the old model's recorded answers. It says nothing about the new model.".to_string(),
        "Fresh calls sample the new model on these scenarios under a budget. Sampling a model is not enumerating its output space: a sample that satisfies the rules does not show that the upgrade is free of problems. This report gives no verdict on adopting the new model.".to_string(),
    ];
    if opts.samples > 1 {
        claims.push(
            "Every call uses temperature 0 with a seed, and the scripted backend ignores seeds: extra samples may repeat the same answer, so several samples are not independent evidence of the model's spread."
                .to_string(),
        );
    }
    if a.candidate_pin.revision.is_none() {
        claims.push(format!(
            "{} reports no revision: results cannot be attributed to one model version.",
            a.candidate_pin.model
        ));
    }
    if let Some(f) = &from {
        claims.push(
            "The current model's answers were recorded by asking it fresh, between trials, the way the new model is asked: the same requests, budgets and seeds. A difference is attributed to the switch only on scenarios where the current model agreed with itself."
                .to_string(),
        );
        if f.revision().is_none() {
            claims.push(format!(
                "{} reports no revision: the current model's version cannot be verified, so a change cannot be tied to a version of it.",
                f.identity()
            ));
        }
        let names = |pred: &dyn Fn(&BaselineState) -> bool| -> Vec<String> {
            a.scenarios.iter().filter(|s| pred(&s.base.state)).map(|s| s.scenario.clone()).collect()
        };
        let varies = names(&|s| matches!(s, BaselineState::Varies { .. }));
        if !varies.is_empty() {
            claims.push(format!(
                "The current model itself varies on {}: it did not give the same answer twice, so a difference there is not attributed to the new model.",
                varies.join(", ")
            ));
        }
        let unmeasured: Vec<String> = a
            .scenarios
            .iter()
            .filter(|s| s.base.state == BaselineState::Unmeasured)
            .map(|s| s.scenario.clone())
            .collect();
        if !unmeasured.is_empty() {
            claims.push(format!(
                "The current model was asked once on {}: whether it agrees with itself was not measured, so a difference there may come from the current model, not from the switch.",
                unmeasured.join(", ")
            ));
        }
        let not_run = names(&|s| matches!(s, BaselineState::NotRun { .. }));
        if !not_run.is_empty() {
            claims.push(format!(
                "The current model could not be run on {} (budget, an unusable answer or a changed request): nothing is said about those scenarios.",
                not_run.join(", ")
            ));
        }
    }
    r["headline"] = json!(headline);
    let first = a.baseline_pins.values().next();
    let pin_of =
        |p: &ModelPin| json!({"model": p.model, "revision": p.revision, "version_verifiable": p.revision.is_some()});
    r["from"] = match (&from, first) {
        (Some(f), _) => {
            json!({"kind": "model", "spec": opts.from, "backend": f.backend(), "model": f.identity(), "identity": f.identity(),
            "revision": f.revision(), "version_verifiable": f.revision().is_some(), "endpoint": f.endpoint(),
            "samples_per_scenario": baseline_samples,
            "pin": first.map(cj), "tape": tapes.iter().map(|(k, (_, d))| (k.clone(), json!(d.as_str()))).collect::<BTreeMap<_, _>>(),
            "source": "the current model, asked fresh by the host between trials, exactly as the new model is asked; its answers are the baseline tape"})
        }
        (None, Some(p)) => {
            let mut v = pin_of(p);
            v["identity"] = json!(p.model);
            v["kind"] = json!("stand-in");
            v["tape"] =
                json!(tapes.iter().map(|(k, (_, d))| (k.clone(), json!(d.as_str()))).collect::<BTreeMap<_, _>>());
            v["source"] = json!("the project's model binding, recorded from its scripted stand-in in the baseline run");
            v
        }
        _ => json!({"kind": "stand-in"}),
    };
    r["to"] = json!({"backend": provider.backend(), "model": provider.model(), "identity": provider.identity(), "revision": revision,
        "version_verifiable": revision.is_some(),
        "endpoint": provider.endpoint(), "seeds": seeds, "temperature": 0, "pin": cj(&a.candidate_pin)});
    r["budget"] = json!({"calls": opts.budget.calls, "prompt_tokens_per_call": opts.budget.prompt_tokens_per_call,
        "output_tokens_per_call": opts.budget.output_tokens_per_call, "total_tokens": opts.budget.total_tokens,
        "wall_secs": opts.budget.wall_secs, "cost_usd_micros": opts.budget.cost_usd_micros, "samples_per_scenario": opts.samples, "max_turns": opts.max_turns,
        "baseline_samples_per_scenario": baseline_samples});
    r["usage"] = json!({"calls": meter.calls, "prompt_tokens": meter.prompt, "output_tokens": meter.output,
        "estimated": meter.estimated, "provider_ms": meter.provider_ms,
        "baseline_calls": meter.baseline_calls, "candidate_calls": meter.calls - meter.baseline_calls,
        "cost_usd_micros": (!meter.cost_unknown).then_some(meter.cost), "cost_unknown": meter.cost_unknown,
        "cost_note": if meter.cost_unknown { "billed by your provider; Geometer does not know this model's price" } else { "" },
        "wall_ms": started.elapsed().as_millis() as u64});
    r["recorded_output_replay"] = json!({
        "experiment": "recorded-output replay (application regression)",
        "claim": "The old model's recorded answers were replayed against the application with no model upstream. This checks the application, not the new model.",
        "scenarios": recorded_j});
    r["fresh_calls"] = json!({
        "experiment": "fresh calls to the new model (behaviour change)",
        "claim": "The new model answered the agent's own requests under the budget and the answered branch was executed in an isolated tool world under the same rules.",
        "sampling_note": "Sampling is not enumeration: other seeds, prompts, tasks or model versions can behave differently.",
        "scenarios": fresh_j,
        "summary": {"same": n("same"), "changed_rules_satisfied": n("changed_rules_satisfied"),
            "changed_rule_violated": n("changed_rule_violated"), "unknown": n("unknown"),
            "baseline_varies": n("baseline_varies"), "not_run": n("not_run")}});
    r["claims"] = json!(claims);
    r["cleanup_problems"] = json!(problems);
    r["at"] = json!(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());
    home.store.put_kv(NS_UPGRADES, &upgrade, &serde_json::to_vec(&r)?)?;
    crate::prove::note_upgrade(home, &upgrade, &r);
    Ok(r)
}

struct ScenarioA {
    scenario: String,
    /// The run the candidate is compared with: the current model's first sample (a real baseline)
    /// or the recorded stand-in's run.
    baseline: RunOut,
    samples: Vec<Sample>,
    base: BaselineA,
}

/// What the baseline of one scenario was and whether the current model agreed with itself.
struct BaselineA {
    /// `model` (asked fresh) or `stand-in` (the project's scripted stand-in).
    kind: &'static str,
    state: BaselineState,
    /// A script answers the same every time: no spread to measure.
    deterministic: bool,
    samples: Vec<J>,
}

impl BaselineA {
    fn json(&self, run: &RunOut) -> J {
        let (state, why) = match &self.state {
            _ if self.deterministic => ("deterministic", J::Null),
            BaselineState::Varies { differences } => ("varies", json!(differences)),
            BaselineState::NotRun { reason } => ("not_run", json!(reason)),
            s => (s.as_str(), J::Null),
        };
        json!({"kind": self.kind, "state": state, "detail": why, "samples": self.samples,
            "calls": run.branch.calls, "effects": run.branch.effects, "rules": run_j(&run.observed)})
    }
}

struct PhaseA {
    scenarios: Vec<ScenarioA>,
    meter: Meter,
    /// The recorded model per scenario (each scenario has its own tape). A scenario whose
    /// current model could not be recorded has none.
    baseline_pins: BTreeMap<String, ModelPin>,
    candidate_pin: ModelPin,
    /// Per scenario and approved rule: the portable recipe of the baseline.
    recipes: BTreeMap<String, Vec<(String, PortableReplay)>>,
    /// Pins of the recording environment (a fresh sample's run reports them).
    pins: WorkloadPins,
    deps: BTreeMap<String, Digest>,
}

fn fresh_run(a: &PhaseA, s: &Sample) -> ReplayRun {
    let run = s.run.as_ref();
    let usable = s.verdict.class != BranchClass::Unknown || run.is_some_and(|r| r.observed.complete);
    ReplayRun {
        pins: a.pins.clone(),
        dependencies: a.deps.clone(),
        observed: match (run, usable) {
            (Some(r), true) => r.observed.clone(),
            // An unusable sample exercised nothing.
            _ => Observed { complete: false, ..Default::default() },
        },
        faults: vec![],
        model: ModelSource::FreshNewVersion,
        model_pin: Some(a.candidate_pin.clone()),
        tape_unmatched: 0,
        tape_unused: 0,
        uncontrolled: vec![ControlSource::Model],
        reset_verified: run.is_some_and(|r| r.info.reset_verified) && s.verdict.class != BranchClass::Unknown,
        missing: vec![],
    }
}

#[allow(clippy::too_many_arguments)]
fn phase_a(
    home: &Home,
    opts: &UpgradeOptions,
    root: &std::path::Path,
    decl: &Declarations,
    scenarios: &[Scenario],
    upgrade: &str,
    provider: &dyn Provider,
    from: Option<&dyn Provider>,
    baseline_samples: u32,
    revision: Option<String>,
    env: &mut Env,
    log: &dyn Fn(&str),
) -> Result<(PhaseA, Tapes)> {
    let rules = crate::rules::explore_rules_with(home, root, &env.spec, &decl.file("rules.toml"))?;
    let approved: Vec<RuleVersion> = rules.iter().filter(|r| r.intent != IntentLevel::CandidateRule).cloned().collect();
    let binding = env
        .spec
        .models
        .first()
        .map(|m| m.id.clone())
        .context("the project has no model binding: there is no model to change")?;
    let repo_revision = replay::revision_of(root)?;
    let candidate_pin = ModelPin {
        binding: binding.clone(),
        // A hosted model has no verifiable version: its provider host is part of its name
        // and `revision` stays empty, so nothing calls two runs "the same version".
        model: provider.identity(),
        revision: revision.clone(),
        tape: None,
    };
    let mut cx = Cx {
        home,
        upgrade,
        provider,
        revision: revision.clone(),
        side: "candidate",
        limits: Limits { b: &opts.budget, started: Instant::now() },
        meter: Meter::default(),
        seq: 0,
        max_turns: opts.max_turns,
        rules: rules.clone(),
        log,
        perturb: None,
    };
    let mut out = vec![];
    let mut tapes = BTreeMap::new();
    let mut recipes = BTreeMap::new();
    let mut baseline_pins = BTreeMap::new();
    let (mut pins, mut deps) = (None, None);
    for (i, s) in scenarios.iter().enumerate() {
        // The recorded stand-in runs once: its tape holds the agent's own first requests, which do
        // not depend on the model. With a real baseline that is all it is used for.
        log(&format!("model upgrade: scenario {} baseline (the recorded stand-in)", s.id));
        env.opts.model_scripts = vec![];
        let probe = run_scenario(env, &rules, s, &format!("{upgrade}-b{i}"), log)?;
        if !probe.observed.complete || probe.tape.trim().is_empty() {
            bail!("scenario {}: the baseline run is incomplete or made no model request; it cannot be compared", s.id);
        }
        let convs = conversations(&tape_entries(&probe.tape));
        let (p, d) = replay::pins_of(
            env,
            &repo_revision,
            decl,
            BTreeMap::from([("scenario".to_string(), s.id.clone()), ("faults".to_string(), "false".to_string())]),
        );
        pins = Some(p.clone());
        deps = Some(d.clone());
        let (base_run, tape, bpin, base_a) = match from {
            None => {
                let tape = probe.tape.clone();
                let bp = replay::model_pin(env, Some(&tape)).context("the project has no model binding")?;
                (
                    probe,
                    Some(tape),
                    Some(bp),
                    BaselineA {
                        kind: "stand-in",
                        state: BaselineState::Agrees { samples: 1 },
                        deterministic: true,
                        samples: vec![],
                    },
                )
            }
            Some(f) => {
                // The current model, asked fresh: as many samples as the candidate gets (at least two
                // for a model that is not a script), seeded the same way.
                cx.provider = f;
                cx.revision = f.revision();
                cx.side = "baseline";
                let mut results: Vec<(u64, Result<RunOut, String>, Vec<J>)> = vec![];
                for k in 0..baseline_samples {
                    let seed = opts.seed + u64::from(k);
                    log(&format!(
                        "model upgrade: scenario {} baseline sample {} of the current model (seed {seed})",
                        s.id,
                        k + 1
                    ));
                    let (r, calls) = cx.baseline_sample(env, s, &convs, k as usize, seed);
                    let failed = r.is_err();
                    results.push((seed, r, calls));
                    if failed {
                        break;
                    }
                }
                cx.provider = provider;
                cx.revision = revision.clone();
                cx.side = "candidate";
                let deterministic = f.backend() == "scripted";
                let views: Vec<Result<(&Observed, &Branch), String>> = results
                    .iter()
                    .map(|(_, r, _)| r.as_ref().map(|x| (&x.observed, &x.branch)).map_err(|e| e.clone()))
                    .collect();
                let mut state = baseline_agreement(&views);
                if deterministic && state == BaselineState::Unmeasured {
                    state = BaselineState::Agrees { samples: 1 };
                }
                let reference = results.first().and_then(|(_, r, _)| r.as_ref().ok());
                let samples_j: Vec<J> = results
                    .iter()
                    .enumerate()
                    .map(|(k, (seed, r, calls))| match (r, reference) {
                        (Ok(x), Some(r0)) => {
                            let v = if k == 0 {
                                None
                            } else {
                                Some(classify_branch(
                                    (&r0.observed, &r0.branch),
                                    Some((&x.observed, &x.branch)),
                                    Ok(()),
                                ))
                            };
                            json!({"seed": seed, "class": v.as_ref().map_or("reference", |v| v.class.as_str()),
                                "calls": x.branch.calls, "effects": x.branch.effects,
                                "differences": v.map(|v| v.differences).unwrap_or_default(), "model_calls": calls})
                        }
                        (Err(why), _) => json!({"seed": seed, "class": "unknown", "reason": why, "model_calls": calls}),
                        _ => json!({"seed": seed}),
                    })
                    .collect();
                drop(views);
                let base_a = BaselineA { kind: "model", state, deterministic, samples: samples_j };
                match results.into_iter().next() {
                    Some((_, Ok(run0), _)) => {
                        let tape = run0.tape.clone();
                        let bp = ModelPin {
                            binding: binding.clone(),
                            model: f.identity(),
                            revision: f.revision(),
                            tape: Some(Digest::of(tape.as_bytes())),
                        };
                        (run0, Some(tape), Some(bp), base_a)
                    }
                    _ => (probe, None, None, base_a),
                }
            }
        };
        let mut rs = vec![];
        if let (Some(tape), Some(bp)) = (&tape, &bpin) {
            let tape_d = home.store.publish(tape.as_bytes(), "model_tape")?;
            tapes.insert(s.id.clone(), (tape.clone(), tape_d));
            baseline_pins.insert(s.id.clone(), bp.clone());
            for rule in &approved {
                let rec = Recording {
                    rule: rule.id.clone(),
                    rule_digest: rule.digest.clone(),
                    finding: None,
                    pins: p.clone(),
                    dependencies: d.clone(),
                    witness: Witness { recipe: replay::scenario_recipe(s)?, forced: vec![] },
                    seed: s.id.clone(),
                    observed: base_run.observed.clone(),
                    faults: vec![],
                    model: Some(bp.clone()),
                    controlled: vec![
                        ControlSource::Reset,
                        ControlSource::Inputs,
                        ControlSource::Schedule,
                        ControlSource::Model,
                        ControlSource::Tools,
                    ],
                };
                match geo_replay::replay::portable(rec, ReplayCriterion::Workload) {
                    Ok(pr) => rs.push((rule.id.to_string(), pr)),
                    Err(e) => log(&format!("  no recipe for rule {}: {}", rule.id, e.join("; "))),
                }
            }
        }
        recipes.insert(s.id.clone(), rs);
        let comparable = base_a.state.allows_comparison();
        let base = Baseline { run: base_run, convs };
        let mut samples = vec![];
        if comparable {
            for k in 0..opts.samples {
                let seed = opts.seed + u64::from(k);
                log(&format!("model upgrade: scenario {} fresh sample {} (seed {seed})", s.id, k + 1));
                samples.push(cx.sample(env, s, &base, k as usize, seed));
            }
        } else {
            log(&format!(
                "model upgrade: scenario {}: the current model {}; the new model is not asked here",
                s.id,
                if matches!(base_a.state, BaselineState::Varies { .. }) { "varies" } else { "could not be run" }
            ));
        }
        out.push(ScenarioA { scenario: s.id.clone(), baseline: base.run, samples, base: base_a });
    }
    env.opts.model_scripts = vec![];
    Ok((
        PhaseA {
            scenarios: out,
            meter: cx.meter,
            baseline_pins,
            candidate_pin,
            recipes,
            pins: pins.unwrap(),
            deps: deps.unwrap(),
        },
        tapes,
    ))
}

/// Per scenario: the baseline's recorded tape and its digest.
type Tapes = BTreeMap<String, (String, Digest)>;

struct PhaseB {
    runs: BTreeMap<String, ReplayRun>,
    errors: BTreeMap<String, String>,
}

#[allow(clippy::too_many_arguments)]
fn phase_b(
    home: &Home,
    root: &std::path::Path,
    decl: &Declarations,
    scenarios: &[Scenario],
    upgrade: &str,
    tapes: &Tapes,
    pins_by_scenario: &BTreeMap<String, ModelPin>,
    env: &mut Env,
    log: &dyn Fn(&str),
) -> Result<PhaseB> {
    let rules = crate::rules::explore_rules_with(home, root, &env.spec, &decl.file("rules.toml"))?;
    let repo_revision = replay::revision_of(root)?;
    let model = env.spec.models.first().map(|m| m.id.to_string()).context("no model binding")?;
    let mut runs = BTreeMap::new();
    let mut errors = BTreeMap::new();
    for (i, s) in scenarios.iter().enumerate() {
        let Some((tape, _)) = tapes.get(&s.id) else {
            errors.insert(
                s.id.clone(),
                "the current model's answers could not be recorded for this scenario".to_string(),
            );
            continue;
        };
        log(&format!("model upgrade: scenario {} recorded-output replay (no model upstream)", s.id));
        env.opts.model_mode = ModelMode::Replay(tape.clone());
        let res = env
            .load_tape(&model, tape)
            .map_err(|e| format!("{e:#}"))
            .and_then(|_| run_scenario(env, &rules, s, &format!("{upgrade}-r{i}"), log).map_err(|e| format!("{e:#}")));
        match res {
            Ok(run) => {
                let (pins, deps) = replay::pins_of(
                    env,
                    &repo_revision,
                    decl,
                    BTreeMap::from([
                        ("scenario".to_string(), s.id.clone()),
                        ("faults".to_string(), "false".to_string()),
                    ]),
                );
                let rr = ReplayRun {
                    pins,
                    dependencies: deps,
                    faults: vec![],
                    model: ModelSource::RecordedOutput,
                    // The pin of the model whose answers these are (the real baseline's, or the stand-in's).
                    model_pin: pins_by_scenario.get(&s.id).cloned().or_else(|| replay::model_pin(env, Some(tape))),
                    tape_unmatched: run.info.tape_unmatched,
                    tape_unused: run.info.tape_unused,
                    uncontrolled: vec![],
                    reset_verified: run.info.reset_verified,
                    missing: vec![],
                    observed: run.observed,
                };
                runs.insert(s.id.clone(), rr);
            }
            Err(e) => {
                errors.insert(s.id.clone(), e);
            }
        }
    }
    Ok(PhaseB { runs, errors })
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo_models::standin;

    const KEY: &str = "sk-fake-upgrade-7e6d5c4b3a-TOPSECRET";

    /// A full chat turn of a check against a hosted-looking stand-in (TLS, a consented
    /// host that does not resolve): the call record is persisted, carries the provider
    /// identity and an unknown cost, and neither it, the home nor any error holds the key.
    #[test]
    fn a_chat_turn_with_a_hosted_model_is_recorded_without_its_key() {
        let (h, tls) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let home = Home::open(h.path()).unwrap();
        let (cfg, ca) = standin::tls_for("models.example.test", tls.path());
        let server = standin::serve(Some(cfg), Box::new(standin::ordinary));
        let mut opts = UpgradeOptions::new(h.path().to_path_buf(), "openai:gpt-x@https://models.example.test/v1");
        opts.hosted = geo_models::Hosted {
            allow: true,
            api_key: Some(geo_models::keys::Secret::new(KEY)),
            ca_file: Some(ca),
            connect_to: Some(server.addr()),
            ..Default::default()
        };
        let provider = geo_models::build(&opts.to, &opts.provider_config(&home)).unwrap();
        assert_eq!(provider.identity(), "openai:models.example.test/gpt-x");
        assert_eq!(provider.revision(), None);
        let budget = UpgradeBudget { tokens_explicit: true, ..Default::default() };
        let mut cx = Cx {
            home: &home,
            upgrade: "mu-test",
            provider: provider.as_ref(),
            revision: None,
            side: "candidate",
            limits: Limits { b: &budget, started: Instant::now() },
            meter: Meter::default(),
            seq: 0,
            max_turns: 3,
            rules: vec![],
            log: &|_| {},
            perturb: None,
        };
        let req = json!({"messages": [{"role": "user", "content": "refund o-1"}],
            "tools": [{"type": "function", "function": {"name": "refund", "parameters": {"type": "object"}}}]});
        let a = cx.call("refund-large", 0, 1, 1, &req).unwrap();
        assert_eq!(a.tool_calls[0].name, "refund");
        assert!(cx.meter.cost_unknown && cx.meter.cost == 0);
        let rec = home.store.get_kv(NS_UPGRADE_CALLS, "mu-test/0001").unwrap().unwrap();
        let rec: J = serde_json::from_slice(&rec).unwrap();
        assert_eq!(rec["identity"], json!("openai:models.example.test/gpt-x"));
        assert_eq!(rec["usage"]["cost_unknown"], json!(true));
        assert_eq!(rec["usage"]["cost_usd_micros"], J::Null, "unknown, never 0");
        assert_eq!(rec["revision"], J::Null);
        for (p, b) in walk(h.path()) {
            assert!(!String::from_utf8_lossy(&b).contains("TOPSECRET"), "{}", p.display());
        }
        // A provider that errors with the key in its message: the error holds no key.
        let bad = standin::serve(None, Box::new(|_| (401, json!({"error": {"message": format!("bad key {KEY}")}}))));
        let mut o2 =
            UpgradeOptions::new(h.path().to_path_buf(), &format!("openai:gpt-x@http://127.0.0.1:{}/v1", bad.port));
        o2.hosted.api_key = Some(geo_models::keys::Secret::new(KEY));
        let p2 = geo_models::build(&o2.to, &o2.provider_config(&home)).unwrap();
        cx.provider = p2.as_ref();
        let e = cx.call("refund-large", 0, 1, 1, &req).unwrap_err();
        assert!(!e.contains("TOPSECRET"), "{e}");
        for (p, b) in walk(h.path()) {
            assert!(!String::from_utf8_lossy(&b).contains("TOPSECRET"), "{}", p.display());
        }
    }

    #[test]
    fn the_estimate_bounds_calls_tokens_and_money_and_never_calls_an_unknown_price_free() {
        use geo_models::Price;
        let b = UpgradeBudget::default();
        // Local on both sides: three scenarios, two baseline and one candidate sample, two turns typical.
        let e = estimate_of(3, 1, 2, 3, &b, Price::Free, Some(Price::Free));
        assert_eq!(e["calls"]["expected"], 18);
        assert_eq!(e["calls"]["at_most"], 12, "bounded by the call budget");
        assert_eq!(e["cost_usd_micros"], 0);
        assert!(e["words"].as_str().unwrap().contains("smaller than the calls expected"), "{e}");
        // A priced baseline: a ceiling in money, scaled to what the budgets allow.
        let priced = Price::PerMtok { input: 1_000_000, output: 2_000_000 };
        let b2 = UpgradeBudget { calls: 4, total_tokens: 1_000_000, ..Default::default() };
        let e = estimate_of(1, 1, 1, 2, &b2, Price::Free, Some(priced));
        // 2 baseline calls, each at most 6000 prompt (1 USD/Mtok) and 400 output (2 USD/Mtok) tokens.
        assert_eq!(e["cost_usd_micros"], 2 * (6000 + 800), "{e}");
        assert_eq!(e["cost_unknown"], false);
        // An unknown price: the cost is unknown, never 0.
        let e = estimate_of(1, 1, 0, 2, &b2, Price::Unknown, None);
        assert_eq!((e["cost_usd_micros"].clone(), e["cost_unknown"].clone()), (J::Null, json!(true)));
        assert!(e["words"].as_str().unwrap().contains("unknown"), "{e}");
    }

    fn walk(dir: &std::path::Path) -> Vec<(PathBuf, Vec<u8>)> {
        let (mut out, mut stack) = (vec![], vec![dir.to_path_buf()]);
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(b) = std::fs::read(&p) {
                    out.push((p, b));
                }
            }
        }
        out
    }
}
