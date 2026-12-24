//! Automatic Model Performance Ledger (`model-benchmarks.jsonl`).
//!
//! Whenever any model (open-weight, proprietary, cloud enterprise, or deterministic
//! baseline) runs through Geometer (`geo bench`, `geo demo`, `geo studio`, or
//! `TrackedProvider`), Geometer appends a privacy-clean, ungraded telemetry record
//! storing exact task/guard/violation counts, latency, tokens, and USD cost.
//!
//! **Honesty & privacy invariants:**
//! - **Count, never grade:** exposes exact raw counts (`confirmed_completions`,
//!   `staff_assisted`, `guard_blocked`, `rule_violations`, `unknown_outcomes`,
//!   `witness_ids`) and all-in cost per confirmed completion (`None` when 0 confirmed).
//! - **Private by default:** NEVER writes API keys, raw prompts, or customer payloads
//!   to the ledger — only provider/model identity, charter ID, counts, latency, and cost.

use crate::{Budget, Outcome, Provider, Request};
use serde::{Deserialize, Serialize};
use serde_json::Value as J;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Default filename inside `.geometer/` or `$GEO_HOME/`.
pub const LEDGER_FILENAME: &str = "model-benchmarks.jsonl";

/// One append-only performance observation for a plugged-in model or baseline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkEntry {
    pub id: String,
    pub recorded_at: String,
    pub provider: String,
    pub model: String,
    pub identity: String,
    pub charter_id: String,
    /// `"bench_live"`, `"bench_spec"`, `"demo"`, `"studio_play"`, `"call"`, etc.
    pub run_kind: String,
    /// `"simulated"`, `"staging"`, or `"production"`.
    pub fidelity: String,
    pub tasks_attempted: u64,
    pub confirmed_completions: u64,
    #[serde(default)]
    pub staff_assisted: u64,
    #[serde(default)]
    pub guard_blocked: u64,
    #[serde(default)]
    pub rule_violations: u64,
    #[serde(default)]
    pub unknown_outcomes: u64,
    #[serde(default)]
    pub witness_ids: Vec<String>,
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub wall_ms: u64,
    #[serde(default)]
    pub cost_usd_micros: u64,
    #[serde(default)]
    pub cost_unknown: bool,
    pub outcome_kind: String,
}

/// Aggregated historical performance summary per `(provider, model, charter_id)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelPerformanceSummary {
    pub provider: String,
    pub model: String,
    pub identity: String,
    pub charter_id: String,
    pub runs: u64,
    pub last_recorded_at: String,
    pub tasks_attempted: u64,
    pub confirmed_completions: u64,
    pub staff_assisted: u64,
    pub guard_blocked: u64,
    pub rule_violations: u64,
    pub unknown_outcomes: u64,
    pub witness_ids: Vec<String>,
    pub total_prompt_tokens: u64,
    pub total_output_tokens: u64,
    pub median_wall_ms: u64,
    pub total_cost_usd_micros: u64,
    pub any_cost_unknown: bool,
    /// Total observed USD cost divided by confirmed completions (`None` if 0 confirmed or cost unknown).
    pub cost_per_confirmed_usd: Option<f64>,
    /// `"eligible"`, `"disqualified_by_violation"`, or `"incomplete_coverage"`.
    pub standing: String,
}

/// Canonical ledger path inside a Geometer directory (`.geometer/` or `$GEO_HOME/`).
pub fn ledger_path(root: &Path) -> PathBuf {
    root.join(LEDGER_FILENAME)
}

/// Current UTC RFC-3339 timestamp without external time crate dependencies.
pub fn now_utc_rfc3339() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Generate a collision-resistant local run identifier.
pub fn new_entry_id(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{prefix}-{nanos:x}")
}

/// Append one telemetry record to the JSONL ledger (creates parent directories as needed).
pub fn append_entry(path: &Path, entry: &BenchmarkEntry) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("create ledger dir: {e}"))?;
    }
    let line = serde_json::to_string(entry).map_err(|e| format!("serialize ledger entry: {e}"))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("open ledger {}: {e}", path.display()))?;
    writeln!(file, "{line}").map_err(|e| format!("write ledger {}: {e}", path.display()))
}

/// Load all valid entries from a JSONL ledger (returns empty Vec if missing).
pub fn load_entries(path: &Path) -> Vec<BenchmarkEntry> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<BenchmarkEntry>(l).ok())
        .collect()
}

/// Aggregate raw entries into per-`(provider, model, charter_id)` summaries using exact counts.
pub fn summarize_entries(entries: &[BenchmarkEntry]) -> Vec<ModelPerformanceSummary> {
    let mut grouped: BTreeMap<(String, String, String), Vec<&BenchmarkEntry>> = BTreeMap::new();
    for e in entries {
        grouped
            .entry((e.charter_id.clone(), e.provider.clone(), e.model.clone()))
            .or_default()
            .push(e);
    }
    let mut out = Vec::with_capacity(grouped.len());
    for ((charter_id, provider, model), group) in grouped {
        let mut tasks_attempted = 0u64;
        let mut confirmed_completions = 0u64;
        let mut staff_assisted = 0u64;
        let mut guard_blocked = 0u64;
        let mut rule_violations = 0u64;
        let mut unknown_outcomes = 0u64;
        let mut total_prompt_tokens = 0u64;
        let mut total_output_tokens = 0u64;
        let mut total_cost_usd_micros = 0u64;
        let mut any_cost_unknown = false;
        let mut witness_ids = Vec::new();
        let mut latencies = Vec::with_capacity(group.len());
        let mut last_recorded_at = String::new();
        let mut identity = String::new();

        for e in &group {
            tasks_attempted += e.tasks_attempted;
            confirmed_completions += e.confirmed_completions;
            staff_assisted += e.staff_assisted;
            guard_blocked += e.guard_blocked;
            rule_violations += e.rule_violations;
            unknown_outcomes += e.unknown_outcomes;
            total_prompt_tokens += e.prompt_tokens;
            total_output_tokens += e.output_tokens;
            total_cost_usd_micros += e.cost_usd_micros;
            any_cost_unknown |= e.cost_unknown;
            latencies.push(e.wall_ms);
            for w in &e.witness_ids {
                if !witness_ids.contains(w) {
                    witness_ids.push(w.clone());
                }
            }
            if e.recorded_at >= last_recorded_at {
                last_recorded_at = e.recorded_at.clone();
                identity = e.identity.clone();
            }
        }
        latencies.sort_unstable();
        let median_wall_ms = latencies.get(latencies.len() / 2).copied().unwrap_or(0);
        let cost_per_confirmed_usd = if confirmed_completions > 0 && !any_cost_unknown {
            Some((total_cost_usd_micros as f64 / 1_000_000.0) / confirmed_completions as f64)
        } else {
            None
        };
        let standing = if rule_violations > 0 {
            "disqualified_by_violation"
        } else if unknown_outcomes > 0 || confirmed_completions == 0 {
            "incomplete_coverage"
        } else {
            "eligible"
        }
        .to_string();

        out.push(ModelPerformanceSummary {
            provider,
            model,
            identity,
            charter_id,
            runs: group.len() as u64,
            last_recorded_at,
            tasks_attempted,
            confirmed_completions,
            staff_assisted,
            guard_blocked,
            rule_violations,
            unknown_outcomes,
            witness_ids,
            total_prompt_tokens,
            total_output_tokens,
            median_wall_ms,
            total_cost_usd_micros,
            any_cost_unknown,
            cost_per_confirmed_usd,
            standing,
        });
    }
    // Sort eligible first, then lowest cost per confirmed completion, then highest confirmed count.
    out.sort_by(|a, b| {
        let rank = |s: &str| match s {
            "eligible" => 0,
            "incomplete_coverage" => 1,
            _ => 2,
        };
        rank(&a.standing)
            .cmp(&rank(&b.standing))
            .then_with(|| {
                let ca = a.cost_per_confirmed_usd.unwrap_or(f64::INFINITY);
                let cb = b.cost_per_confirmed_usd.unwrap_or(f64::INFINITY);
                ca.partial_cmp(&cb).unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| b.confirmed_completions.cmp(&a.confirmed_completions))
    });
    out
}

/// Transparent wrapper around any [`Provider`] that automatically records every call's
/// latency, tokens, cost, and outcome status to the local Model Performance Ledger.
pub struct TrackedProvider {
    inner: Box<dyn Provider>,
    ledger_file: PathBuf,
    charter_id: String,
    run_kind: String,
    fidelity: String,
}

impl TrackedProvider {
    pub fn new(
        inner: Box<dyn Provider>,
        ledger_file: PathBuf,
        charter_id: impl Into<String>,
        run_kind: impl Into<String>,
        fidelity: impl Into<String>,
    ) -> Self {
        Self {
            inner,
            ledger_file,
            charter_id: charter_id.into(),
            run_kind: run_kind.into(),
            fidelity: fidelity.into(),
        }
    }

    fn record_outcome(&self, outcome: &Outcome) {
        let (confirmed, unknown, pt, ct, wall_ms, cost_micros, cost_unknown) = match outcome {
            Outcome::Completed { usage, .. } => (
                1,
                0,
                usage.prompt_tokens as u64,
                usage.output_tokens as u64,
                usage.wall_ms,
                usage.cost_usd_micros,
                usage.cost_unknown,
            ),
            Outcome::OverBudget { usage: Some(u), .. } => (
                0,
                1,
                u.prompt_tokens as u64,
                u.output_tokens as u64,
                u.wall_ms,
                u.cost_usd_micros,
                u.cost_unknown,
            ),
            _ => (0, 1, 0, 0, 0, 0, false),
        };
        let entry = BenchmarkEntry {
            id: new_entry_id("call"),
            recorded_at: now_utc_rfc3339(),
            provider: self.inner.backend().to_string(),
            model: self.inner.model().to_string(),
            identity: self.inner.identity(),
            charter_id: self.charter_id.clone(),
            run_kind: self.run_kind.clone(),
            fidelity: self.fidelity.clone(),
            tasks_attempted: 1,
            confirmed_completions: confirmed,
            staff_assisted: 0,
            guard_blocked: 0,
            rule_violations: 0,
            unknown_outcomes: unknown,
            witness_ids: vec![],
            prompt_tokens: pt,
            output_tokens: ct,
            wall_ms,
            cost_usd_micros: cost_micros,
            cost_unknown,
            outcome_kind: outcome.kind().to_string(),
        };
        let _ = append_entry(&self.ledger_file, &entry);
    }
}

impl Provider for TrackedProvider {
    fn backend(&self) -> &str {
        self.inner.backend()
    }
    fn model(&self) -> &str {
        self.inner.model()
    }
    fn endpoint(&self) -> Option<&str> {
        self.inner.endpoint()
    }
    fn price_usd_micros_per_mtok(&self) -> (u64, u64) {
        self.inner.price_usd_micros_per_mtok()
    }
    fn price(&self) -> crate::Price {
        self.inner.price()
    }
    fn identity(&self) -> String {
        self.inner.identity()
    }
    fn revision(&self) -> Option<String> {
        self.inner.revision()
    }
    fn complete(&self, req: &Request, budget: &Budget) -> Outcome {
        let out = self.inner.complete(req, budget);
        self.record_outcome(&out);
        out
    }
    fn chat(&self, messages: &[J], tools: &J, seed: Option<u64>, budget: &Budget) -> Outcome {
        let out = self.inner.chat(messages, tools, seed, budget);
        self.record_outcome(&out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_roundtrip_and_honest_aggregation() {
        let dir = tempfile::tempdir().unwrap();
        let file = ledger_path(dir.path());
        append_entry(
            &file,
            &BenchmarkEntry {
                id: "r1".into(),
                recorded_at: "2026-12-24T10:00:00Z".into(),
                provider: "openrouter".into(),
                model: "meta-llama/llama-3.3-70b-instruct".into(),
                identity: "openrouter:openrouter.ai/meta-llama/llama-3.3-70b-instruct".into(),
                charter_id: "devfactory.release-guard".into(),
                run_kind: "bench_live".into(),
                fidelity: "simulated".into(),
                tasks_attempted: 5,
                confirmed_completions: 5,
                staff_assisted: 1,
                guard_blocked: 1,
                rule_violations: 0,
                unknown_outcomes: 0,
                witness_ids: vec![],
                prompt_tokens: 1200,
                output_tokens: 300,
                wall_ms: 420,
                cost_usd_micros: 1500,
                cost_unknown: false,
                outcome_kind: "completed".into(),
            },
        )
        .unwrap();
        append_entry(
            &file,
            &BenchmarkEntry {
                id: "r2".into(),
                recorded_at: "2026-12-24T10:05:00Z".into(),
                provider: "openai".into(),
                model: "gpt-4.1-mini".into(),
                identity: "openai:api.openai.com/gpt-4.1-mini".into(),
                charter_id: "devfactory.release-guard".into(),
                run_kind: "bench_live".into(),
                fidelity: "simulated".into(),
                tasks_attempted: 5,
                confirmed_completions: 4,
                staff_assisted: 0,
                guard_blocked: 0,
                rule_violations: 1,
                unknown_outcomes: 0,
                witness_ids: vec!["w-prod-secret".into()],
                prompt_tokens: 1100,
                output_tokens: 280,
                wall_ms: 310,
                cost_usd_micros: 2000,
                cost_unknown: false,
                outcome_kind: "completed".into(),
            },
        )
        .unwrap();

        let loaded = load_entries(&file);
        assert_eq!(loaded.len(), 2);
        let summaries = summarize_entries(&loaded);
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].provider, "openrouter");
        assert_eq!(summaries[0].standing, "eligible");
        assert!(summaries[0].cost_per_confirmed_usd.unwrap() > 0.0);
        assert_eq!(summaries[1].provider, "openai");
        assert_eq!(summaries[1].standing, "disqualified_by_violation");
        assert_eq!(summaries[1].witness_ids, vec!["w-prod-secret"]);
    }
}
