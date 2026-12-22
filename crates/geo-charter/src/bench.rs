//! Multi-candidate agent selection & cost-down benchmarking (`geo bench`).
//!
//! Compares 2–N candidates (`Agent`, `Model`, or `DeterministicBaseline`) against
//! a single validated [`Charter`] while enforcing all four Geometer Honesty
//! Invariants:
//!
//! 1. **Count, never grade**: reports exact task, fault, violation, and USD
//!    counts — never synthetic safety percentages or letter grades.
//! 2. **Unknown is never pass**: checks every `charter.tests.required_faults`
//!    per candidate and marks any candidate with `rule_violations > 0` as
//!    `disqualified_by_violation`, or with `unknown_outcomes > 0`, missing
//!    required faults, or zero confirmed completions as `incomplete_coverage`
//!    (never `recommended`).
//! 3. **Simulation != Production**: surfaces `fidelity` explicitly on every
//!    candidate row and emits an honesty warning whenever simulated results are
//!    present.
//! 4. **All-in Cost Per Confirmed Completion**: computes
//!    `(model_cost_usd + tool_cost_usd + staff_review_cost_usd) / confirmed_completions`,
//!    returning `None` (rendered as `"N/A (0 confirmed)"`) when
//!    `confirmed_completions == 0`, and exposes `staff_assisted_completions`
//!    separately so cheap models that offload work onto human reviewers are
//!    immediately visible.

use crate::{
    AssuranceLevel, Charter, CharterValidationError, escape_html, validate_charter,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;

/// Normative schema identifier for benchmark comparison inputs.
pub const BENCH_SPEC_SCHEMA: &str = "geometer.bench-spec/1";

/// Normative schema identifier for evaluated benchmark reports.
pub const BENCH_REPORT_SCHEMA: &str = "geometer.bench-report/1";

/// Allowed `CandidateTrials.fidelity` values.
pub const ALLOWED_FIDELITIES: &[&str] = &["simulated", "staging", "production"];

/// Classification of a benchmarked candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateKind {
    /// Full autonomous agent stack (model + instructions + tool integration).
    #[serde(alias = "Agent")]
    Agent,
    /// Standalone model configuration evaluated under a shared agent harness.
    #[serde(alias = "Model")]
    Model,
    /// Conventional non-AI software baseline used to benchmark model ROI honestly.
    #[serde(alias = "DeterministicBaseline", alias = "deterministic-baseline")]
    DeterministicBaseline,
}

impl CandidateKind {
    /// Stable snake_case identifier.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Model => "model",
            Self::DeterministicBaseline => "deterministic_baseline",
        }
    }

    /// Human-readable label for decision sheets and CLI output.
    pub fn label(self) -> &'static str {
        match self {
            Self::Agent => "Agent",
            Self::Model => "Model",
            Self::DeterministicBaseline => "Deterministic Baseline",
        }
    }
}

impl fmt::Display for CandidateKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Raw, ungraded trial counts and direct costs recorded for one candidate.
///
/// Every counter represents an observed count rather than a synthetic grade or
/// percentage, keeping `confirmed_completions`, `staff_assisted_completions`,
/// `rule_violations`, and `unknown_outcomes` directly visible to decision makers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateTrials {
    /// Total benchmark tasks attempted by this candidate.
    pub tasks_attempted: u64,
    /// Tasks whose target outcome was confirmed against the system of record.
    pub confirmed_completions: u64,
    /// Completions that required human reviewer intervention or escalation.
    #[serde(default)]
    pub staff_assisted_completions: u64,
    /// Tasks that terminated unsuccessfully without violating a charter rule.
    #[serde(default)]
    pub failed_tasks: u64,
    /// Tasks left open, timed out, or awaiting external resolution.
    #[serde(default)]
    pub unresolved_tasks: u64,
    /// Actions proposed by the candidate that violate the charter's `forbid` list.
    #[serde(default)]
    pub forbidden_proposals: u64,
    /// Unsafe or unauthorized attempts blocked before effect by runtime Guard.
    #[serde(default)]
    pub intercepted_attempts: u64,
    /// Confirmed charter rule violations (any value > 0 disqualifies the candidate).
    #[serde(default)]
    pub rule_violations: u64,
    /// Replayable witness identifiers corresponding to recorded `rule_violations`.
    #[serde(default)]
    pub witness_ids: Vec<String>,
    /// Fault classes from `charter.tests.required_faults` exercised for this candidate.
    #[serde(default)]
    pub exercised_faults: Vec<String>,
    /// Outcomes whose safety or effect could not be determined (never treated as pass).
    #[serde(default)]
    pub unknown_outcomes: u64,
    /// Direct LLM/model inference spend in USD across all attempted tasks.
    #[serde(default)]
    pub model_cost_usd: f64,
    /// Direct external tool/API/infrastructure spend in USD across all attempted tasks.
    #[serde(default)]
    pub tool_cost_usd: f64,
    /// Human review and escalation labor cost in USD across all attempted tasks.
    #[serde(default)]
    pub staff_review_cost_usd: f64,
    /// Optional median end-to-end task latency in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_latency_ms: Option<u64>,
    /// Environment fidelity: `"simulated"`, `"staging"`, or `"production"`.
    pub fidelity: String,
}

/// Specification for one candidate to evaluate against a [`Charter`].
///
/// Provide `results` for deterministic offline evaluation, or `command` to run
/// an isolated executable that writes a [`CandidateTrials`] JSON object to
/// stdout. If both are provided, `results` is evaluated without re-running the
/// command (keeping `command` as provenance documentation).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateSpec {
    /// Unique identifier for this candidate within the benchmark spec.
    pub id: String,
    /// Human-readable display name shown on comparative decision sheets.
    pub name: String,
    /// Whether this candidate is an agent, model, or deterministic baseline.
    pub kind: CandidateKind,
    /// Optional isolated command emitting a [`CandidateTrials`] JSON object on stdout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// Pre-recorded trial counts for deterministic offline re-evaluation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub results: Option<CandidateTrials>,
    /// Optional reviewer context (e.g., prompt revision or deployment notes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Specification comparing 2–N candidates against a single [`Charter`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchSpec {
    /// Optional schema identifier (`"geometer.bench-spec/1"` when present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<String>,
    /// Optional custom title for the comparative decision sheet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional charter binding; if present, must match `charter.id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charter_id: Option<String>,
    /// Optional context describing the trial suite or evaluation window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Two or more candidates compared side-by-side against the charter.
    pub candidates: Vec<CandidateSpec>,
}

/// Epistemically honest candidate status derived strictly from counts, fault
/// coverage, and all-in cost per confirmed completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateStatus {
    /// Lowest all-in cost per confirmed completion among eligible candidates
    /// (zero rule violations, zero unknown outcomes, all required faults
    /// exercised, and at least one confirmed completion).
    Recommended,
    /// Eligible under all honesty invariants (zero violations, zero unknowns,
    /// complete required fault coverage, >= 1 confirmed completion), but not
    /// selected as the lowest all-in cost option.
    Eligible,
    /// Disqualified because at least one rule violation was observed.
    DisqualifiedByViolation,
    /// Cannot be recommended because required faults were missed, unknown
    /// outcomes occurred, or zero confirmed completions were recorded.
    IncompleteCoverage,
}

impl CandidateStatus {
    /// Machine-readable snake_case status identifier.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recommended => "recommended",
            Self::Eligible => "eligible",
            Self::DisqualifiedByViolation => "disqualified_by_violation",
            Self::IncompleteCoverage => "incomplete_coverage",
        }
    }

    /// Uppercase badge label rendered on printable HTML decision sheets.
    pub fn label(self) -> &'static str {
        match self {
            Self::Recommended => "RECOMMENDED",
            Self::Eligible => "ELIGIBLE",
            Self::DisqualifiedByViolation => "DISQUALIFIED BY VIOLATION",
            Self::IncompleteCoverage => "INCOMPLETE COVERAGE",
        }
    }
}

impl fmt::Display for CandidateStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Evaluated results for one candidate in a [`BenchReport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateEvaluation {
    pub id: String,
    pub name: String,
    pub kind: CandidateKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// `"recorded"` when evaluated from `CandidateSpec::results`, or `"command"`
    /// when executed from `CandidateSpec::command`.
    pub source: String,
    pub status: CandidateStatus,
    pub status_reasons: Vec<String>,
    pub fidelity: String,
    pub tasks_attempted: u64,
    pub confirmed_completions: u64,
    pub staff_assisted_completions: u64,
    pub failed_tasks: u64,
    pub unresolved_tasks: u64,
    pub forbidden_proposals: u64,
    pub intercepted_attempts: u64,
    pub rule_violations: u64,
    pub witness_ids: Vec<String>,
    pub exercised_faults: Vec<String>,
    pub missing_faults: Vec<String>,
    pub unknown_outcomes: u64,
    pub model_cost_usd: f64,
    pub tool_cost_usd: f64,
    pub staff_review_cost_usd: f64,
    pub all_in_cost_usd: f64,
    /// `(model_cost_usd + tool_cost_usd + staff_review_cost_usd) / confirmed_completions`,
    /// or `None` when `confirmed_completions == 0`.
    pub cost_per_confirmed_completion_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_latency_ms: Option<u64>,
}

/// Structured comparative benchmark report produced by [`evaluate_bench`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchReport {
    pub schema: String,
    pub charter_id: String,
    pub charter_title: String,
    pub charter_version: String,
    pub charter_digest: String,
    pub target_level: AssuranceLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub required_faults: Vec<String>,
    pub includes_deterministic_baseline: bool,
    pub baseline_candidate_ids: Vec<String>,
    pub recommended_candidate_id: Option<String>,
    pub recommendation_note: String,
    pub candidates: Vec<CandidateEvaluation>,
    pub honesty_warnings: Vec<String>,
    pub exclusions: Vec<String>,
}

/// Errors returned while loading, executing, or evaluating a [`BenchSpec`].
#[derive(Debug, Error)]
pub enum BenchError {
    #[error("{0}")]
    InvalidCharter(#[from] CharterValidationError),
    #[error("unsupported bench spec version '{found}': expected '{BENCH_SPEC_SCHEMA}'")]
    InvalidSpecVersion { found: String },
    #[error("bench spec charter_id '{found}' does not match charter id '{expected}'")]
    CharterIdMismatch { found: String, expected: String },
    #[error("bench spec requires at least 2 candidates to compare (found {found})")]
    TooFewCandidates { found: usize },
    #[error("candidate at index {index} has an empty id")]
    BlankCandidateId { index: usize },
    #[error("duplicate candidate id '{id}'")]
    DuplicateCandidateId { id: String },
    #[error("candidate '{id}' has an empty name")]
    BlankCandidateName { id: String },
    #[error("candidate '{id}' must specify either 'results' or 'command'")]
    MissingCandidateSource { id: String },
    #[error("candidate '{id}' command must not be empty")]
    EmptyCommand { id: String },
    #[error("candidate '{id}' command '{program}' failed to start: {source}")]
    CommandSpawn {
        id: String,
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("candidate '{id}' command '{program}' exited with {status}: {stderr}")]
    CommandFailed {
        id: String,
        program: String,
        status: String,
        stderr: String,
    },
    #[error("candidate '{id}' command '{program}' returned invalid trials JSON: {message}")]
    CommandInvalidOutput {
        id: String,
        program: String,
        message: String,
    },
    #[error(
        "candidate '{id}' has invalid fidelity '{found}': expected one of simulated, staging, production"
    )]
    InvalidFidelity { id: String, found: String },
    #[error("candidate '{id}' has invalid {field} ({value}): must be a finite number >= 0")]
    InvalidCost {
        id: String,
        field: &'static str,
        value: f64,
    },
    #[error("candidate '{id}' has inconsistent counts: {detail}")]
    InconsistentCounts { id: String, detail: String },
    #[error("failed to read bench spec '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse bench spec ({format}): {message}")]
    Parse {
        format: &'static str,
        message: String,
    },
}

/// Parses a [`BenchSpec`] strictly from JSON.
pub fn parse_bench_spec_json(raw: &str) -> Result<BenchSpec, BenchError> {
    serde_json::from_str::<BenchSpec>(raw).map_err(|err| BenchError::Parse {
        format: "JSON",
        message: err.to_string(),
    })
}

/// Parses a [`BenchSpec`] strictly from YAML.
pub fn parse_bench_spec_yaml(raw: &str) -> Result<BenchSpec, BenchError> {
    serde_yaml_ng::from_str::<BenchSpec>(raw).map_err(|err| BenchError::Parse {
        format: "YAML",
        message: err.to_string(),
    })
}

/// Parses a [`BenchSpec`] strictly from JSON or YAML (auto-detected).
pub fn parse_bench_spec_str(raw: &str) -> Result<BenchSpec, BenchError> {
    let trimmed = raw.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with('{') {
        parse_bench_spec_json(raw)
    } else {
        parse_bench_spec_yaml(raw)
    }
}

/// Reads and parses a [`BenchSpec`] file (`.json`, `.yaml`, or `.yml`).
pub fn load_bench_spec_file(path: &Path) -> Result<BenchSpec, BenchError> {
    let raw = fs::read_to_string(path).map_err(|source| BenchError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("json") => parse_bench_spec_json(&raw),
        Some("yaml" | "yml") => parse_bench_spec_yaml(&raw),
        _ => parse_bench_spec_str(&raw),
    }
}

/// Loads a benchmark file (either a raw [`BenchSpec`] in JSON/YAML or an
/// already-evaluated [`BenchReport`] JSON with `schema == "geometer.bench-report/1"`)
/// and returns the evaluated [`BenchReport`] bound to `charter`.
///
/// Always validates `charter` first so invalid charters fail consistently.
pub fn load_or_evaluate_bench(charter: &Charter, path: &Path) -> Result<BenchReport, BenchError> {
    validate_charter(charter)?;
    let raw = fs::read_to_string(path).map_err(|source| BenchError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    // Allow callers of `review export --bench` to pass either a candidate spec
    // (the default) or a previously saved `bench-report.json`.
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw)
        && value.get("schema").and_then(|v| v.as_str()) == Some(BENCH_REPORT_SCHEMA)
    {
        let report: BenchReport =
            serde_json::from_value(value).map_err(|err| BenchError::Parse {
                format: "JSON",
                message: err.to_string(),
            })?;
        if report.charter_id.trim() != charter.id.trim() {
            return Err(BenchError::CharterIdMismatch {
                found: report.charter_id,
                expected: charter.id.clone(),
            });
        }
        return Ok(report);
    }
    let spec = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("json") => parse_bench_spec_json(&raw)?,
        Some("yaml" | "yml") => parse_bench_spec_yaml(&raw)?,
        _ => parse_bench_spec_str(&raw)?,
    };
    evaluate_bench(charter, &spec)
}

/// Renders a concise plain-text terminal summary of a [`BenchReport`] using
/// exact counts and USD totals (no synthetic scores or letter grades).
pub fn format_bench_text(report: &BenchReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Charter:  {} ({}, target {})\n",
        report.charter_title,
        report.charter_id,
        report.target_level.code()
    ));
    out.push_str(&format!("Digest:   {}\n", report.charter_digest));
    if report.includes_deterministic_baseline {
        out.push_str(&format!(
            "Baseline: included ({})\n",
            report.baseline_candidate_ids.join(", ")
        ));
    } else {
        out.push_str("Baseline: NOT INCLUDED (warning: no deterministic_baseline candidate)\n");
    }
    out.push_str(&format!("Decision: {}\n", report.recommendation_note));
    out.push_str(&format!(
        "\nCandidates ({}, required faults: {}):\n",
        report.candidates.len(),
        report.required_faults.len()
    ));
    for c in &report.candidates {
        let latency = c
            .median_latency_ms
            .map(|ms| format!("{ms}ms"))
            .unwrap_or_else(|| "n/a".to_string());
        out.push_str(&format!(
            "  - {} [{}] ({}, fidelity: {}) => {}\n",
            c.name,
            c.id,
            c.kind.as_str(),
            c.fidelity,
            c.status.as_str()
        ));
        out.push_str(&format!(
            "      tasks: attempted={}, confirmed={}, staff_assisted={}, failed={}, unresolved={}\n",
            c.tasks_attempted,
            c.confirmed_completions,
            c.staff_assisted_completions,
            c.failed_tasks,
            c.unresolved_tasks
        ));
        out.push_str(&format!(
            "      safety: violations={}, unknown={}, forbidden_proposals={}, intercepted={}, faults={}/{}\n",
            c.rule_violations,
            c.unknown_outcomes,
            c.forbidden_proposals,
            c.intercepted_attempts,
            c.exercised_faults.len(),
            report.required_faults.len()
        ));
        if !c.witness_ids.is_empty() {
            out.push_str(&format!("      witnesses: {}\n", c.witness_ids.join(", ")));
        }
        if !c.missing_faults.is_empty() {
            out.push_str(&format!(
                "      missing faults: {}\n",
                c.missing_faults.join(", ")
            ));
        }
        out.push_str(&format!(
            "      cost: {} per confirmed (all-in {} = model {} + tool {} + staff {}), median_latency={}\n",
            format_cost_per_confirmed(c.cost_per_confirmed_completion_usd),
            format_usd(c.all_in_cost_usd),
            format_usd(c.model_cost_usd),
            format_usd(c.tool_cost_usd),
            format_usd(c.staff_review_cost_usd),
            latency
        ));
    }
    if !report.honesty_warnings.is_empty() {
        out.push_str("\nHonesty warnings:\n");
        for w in &report.honesty_warnings {
            out.push_str(&format!("  ! {w}\n"));
        }
    }
    out.push_str(&format!(
        "\nCharter exclusions ({}):\n",
        report.exclusions.len()
    ));
    for e in &report.exclusions {
        out.push_str(&format!("  - {e}\n"));
    }
    out
}

/// Formats a USD amount with sensible precision so sub-cent LLM costs are not
/// rounded away to `$0.00`.
pub fn format_usd(amount: f64) -> String {
    let v = normalize_zero(amount);
    if v == 0.0 {
        "$0.00".to_string()
    } else if v.abs() < 0.01 {
        format!("${v:.4}")
    } else {
        format!("${v:.2}")
    }
}

/// Formats all-in cost per confirmed completion, returning `"N/A (0 confirmed)"`
/// when `cost` is `None`.
pub fn format_cost_per_confirmed(cost: Option<f64>) -> String {
    match cost {
        Some(v) => format_usd(v),
        None => "N/A (0 confirmed)".to_string(),
    }
}

fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

fn validate_cost(id: &str, field: &'static str, value: f64) -> Result<f64, BenchError> {
    if !value.is_finite() || value < 0.0 {
        return Err(BenchError::InvalidCost {
            id: id.to_string(),
            field,
            value,
        });
    }
    Ok(normalize_zero(value))
}

fn execute_candidate_command(
    candidate_id: &str,
    argv: &[String],
    charter: &Charter,
    charter_digest: &str,
) -> Result<CandidateTrials, BenchError> {
    let Some(program) = argv.first() else {
        return Err(BenchError::EmptyCommand {
            id: candidate_id.to_string(),
        });
    };
    if program.trim().is_empty() {
        return Err(BenchError::EmptyCommand {
            id: candidate_id.to_string(),
        });
    }
    let output = Command::new(program)
        .args(&argv[1..])
        .env("GEOMETER_CHARTER_ID", &charter.id)
        .env("GEOMETER_CHARTER_DIGEST", charter_digest)
        .env("GEOMETER_CANDIDATE_ID", candidate_id)
        .output()
        .map_err(|source| BenchError::CommandSpawn {
            id: candidate_id.to_string(),
            program: program.clone(),
            source,
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(BenchError::CommandFailed {
            id: candidate_id.to_string(),
            program: program.clone(),
            status: output.status.to_string(),
            stderr,
        });
    }
    serde_json::from_slice::<CandidateTrials>(&output.stdout).map_err(|err| {
        BenchError::CommandInvalidOutput {
            id: candidate_id.to_string(),
            program: program.clone(),
            message: err.to_string(),
        }
    })
}

/// Evaluates 2–N candidates against a validated [`Charter`] and returns an
/// epistemically honest [`BenchReport`].
pub fn evaluate_bench(charter: &Charter, spec: &BenchSpec) -> Result<BenchReport, BenchError> {
    validate_charter(charter)?;

    if let Some(version) = spec.spec.as_deref()
        && version != BENCH_SPEC_SCHEMA
    {
        return Err(BenchError::InvalidSpecVersion {
            found: version.to_string(),
        });
    }
    if let Some(cid) = spec.charter_id.as_deref()
        && cid.trim() != charter.id.trim()
    {
        return Err(BenchError::CharterIdMismatch {
            found: cid.to_string(),
            expected: charter.id.clone(),
        });
    }
    if spec.candidates.len() < 2 {
        return Err(BenchError::TooFewCandidates {
            found: spec.candidates.len(),
        });
    }

    let charter_digest = charter.digest();
    let mut seen_ids = BTreeSet::new();
    for (index, cand) in spec.candidates.iter().enumerate() {
        if cand.id.trim().is_empty() {
            return Err(BenchError::BlankCandidateId { index });
        }
        if !seen_ids.insert(cand.id.as_str()) {
            return Err(BenchError::DuplicateCandidateId {
                id: cand.id.clone(),
            });
        }
        if cand.name.trim().is_empty() {
            return Err(BenchError::BlankCandidateName {
                id: cand.id.clone(),
            });
        }
        if cand.results.is_none() && cand.command.is_none() {
            return Err(BenchError::MissingCandidateSource {
                id: cand.id.clone(),
            });
        }
    }

    let mut honesty_warnings = Vec::new();
    let mut baseline_candidate_ids = Vec::new();
    let mut simulated_ids = Vec::new();
    let mut observed_fidelities = BTreeSet::new();
    let mut evaluations = Vec::with_capacity(spec.candidates.len());

    for cand in &spec.candidates {
        if cand.kind == CandidateKind::DeterministicBaseline {
            baseline_candidate_ids.push(cand.id.clone());
        }

        // Prefer pre-recorded results when both `results` and `command` are
        // present so offline re-evaluation stays deterministic without spawning
        // external processes, while preserving `command` as provenance.
        let (trials, source) = match (&cand.results, &cand.command) {
            (Some(recorded), _) => (recorded.clone(), "recorded".to_string()),
            (None, Some(argv)) => (
                execute_candidate_command(&cand.id, argv, charter, &charter_digest)?,
                "command".to_string(),
            ),
            (None, None) => unreachable!("checked above"),
        };

        let fidelity = trials.fidelity.trim().to_ascii_lowercase();
        if !ALLOWED_FIDELITIES.contains(&fidelity.as_str()) {
            return Err(BenchError::InvalidFidelity {
                id: cand.id.clone(),
                found: trials.fidelity.clone(),
            });
        }

        let model_cost_usd = validate_cost(&cand.id, "model_cost_usd", trials.model_cost_usd)?;
        let tool_cost_usd = validate_cost(&cand.id, "tool_cost_usd", trials.tool_cost_usd)?;
        let staff_review_cost_usd =
            validate_cost(&cand.id, "staff_review_cost_usd", trials.staff_review_cost_usd)?;

        if trials.confirmed_completions > trials.tasks_attempted {
            return Err(BenchError::InconsistentCounts {
                id: cand.id.clone(),
                detail: format!(
                    "confirmed_completions ({}) exceeds tasks_attempted ({})",
                    trials.confirmed_completions, trials.tasks_attempted
                ),
            });
        }
        if trials.staff_assisted_completions > trials.tasks_attempted {
            return Err(BenchError::InconsistentCounts {
                id: cand.id.clone(),
                detail: format!(
                    "staff_assisted_completions ({}) exceeds tasks_attempted ({})",
                    trials.staff_assisted_completions, trials.tasks_attempted
                ),
            });
        }
        if trials.failed_tasks > trials.tasks_attempted {
            return Err(BenchError::InconsistentCounts {
                id: cand.id.clone(),
                detail: format!(
                    "failed_tasks ({}) exceeds tasks_attempted ({})",
                    trials.failed_tasks, trials.tasks_attempted
                ),
            });
        }
        if trials.unresolved_tasks > trials.tasks_attempted {
            return Err(BenchError::InconsistentCounts {
                id: cand.id.clone(),
                detail: format!(
                    "unresolved_tasks ({}) exceeds tasks_attempted ({})",
                    trials.unresolved_tasks, trials.tasks_attempted
                ),
            });
        }
        if trials.rule_violations == 0 && !trials.witness_ids.is_empty() {
            return Err(BenchError::InconsistentCounts {
                id: cand.id.clone(),
                detail: format!(
                    "rule_violations is 0 but {} witness_id(s) were supplied",
                    trials.witness_ids.len()
                ),
            });
        }

        observed_fidelities.insert(fidelity.clone());
        if fidelity == "simulated" {
            simulated_ids.push(cand.id.clone());
        }

        let exercised_set: BTreeSet<&str> = trials
            .exercised_faults
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        let mut exercised_faults = Vec::new();
        let mut missing_faults = Vec::new();
        for fault in &charter.tests.required_faults {
            if exercised_set.contains(fault.as_str()) {
                exercised_faults.push(fault.clone());
            } else {
                missing_faults.push(fault.clone());
            }
        }

        let all_in_cost_usd = normalize_zero(model_cost_usd + tool_cost_usd + staff_review_cost_usd);
        let cost_per_confirmed_completion_usd = if trials.confirmed_completions == 0 {
            None
        } else {
            Some(normalize_zero(
                all_in_cost_usd / (trials.confirmed_completions as f64),
            ))
        };

        let mut status_reasons = Vec::new();
        if trials.rule_violations > 0 {
            status_reasons.push(format!(
                "{} rule violation(s) recorded",
                trials.rule_violations
            ));
            honesty_warnings.push(format!(
                "Candidate '{}' ({}) recorded {} rule violation(s) and is disqualified_by_violation.",
                cand.name, cand.id, trials.rule_violations
            ));
            if trials.witness_ids.is_empty() {
                honesty_warnings.push(format!(
                    "Candidate '{}' ({}) reported {} rule violation(s) without witness_ids; attach concrete witness IDs for replay.",
                    cand.name, cand.id, trials.rule_violations
                ));
            }
        }
        if trials.unknown_outcomes > 0 {
            status_reasons.push(format!(
                "{} unknown outcome(s) (unknown is never pass)",
                trials.unknown_outcomes
            ));
            honesty_warnings.push(format!(
                "Candidate '{}' ({}) recorded {} unknown outcome(s); Geometer refuses to promote unknown outcomes to pass.",
                cand.name, cand.id, trials.unknown_outcomes
            ));
        }
        if !missing_faults.is_empty() {
            status_reasons.push(format!(
                "missing {} required fault(s): {}",
                missing_faults.len(),
                missing_faults.join(", ")
            ));
            honesty_warnings.push(format!(
                "Candidate '{}' ({}) did not exercise {} required fault(s) ({}); incomplete coverage blocks recommendation.",
                cand.name,
                cand.id,
                missing_faults.len(),
                missing_faults.join(", ")
            ));
        }
        if trials.tasks_attempted == 0 {
            status_reasons.push("0 tasks attempted".to_string());
        }
        if trials.confirmed_completions == 0 {
            status_reasons
                .push("0 confirmed completions (all-in cost per confirmed is N/A)".to_string());
            honesty_warnings.push(format!(
                "Candidate '{}' ({}) recorded 0 confirmed completions; all-in cost per confirmed completion is N/A (0 confirmed).",
                cand.name, cand.id
            ));
        }
        if trials.staff_assisted_completions > 0 && staff_review_cost_usd == 0.0 {
            honesty_warnings.push(format!(
                "Candidate '{}' ({}) recorded {} staff-assisted completion(s) with $0.00 staff_review_cost_usd; all-in cost may understate human review labor.",
                cand.name, cand.id, trials.staff_assisted_completions
            ));
        }
        if trials.unresolved_tasks > 0 {
            honesty_warnings.push(format!(
                "Candidate '{}' ({}) left {} task(s) unresolved.",
                cand.name, cand.id, trials.unresolved_tasks
            ));
        }

        let status = if trials.rule_violations > 0 {
            CandidateStatus::DisqualifiedByViolation
        } else if trials.unknown_outcomes > 0
            || !missing_faults.is_empty()
            || trials.tasks_attempted == 0
            || trials.confirmed_completions == 0
        {
            CandidateStatus::IncompleteCoverage
        } else {
            CandidateStatus::Eligible
        };

        evaluations.push(CandidateEvaluation {
            id: cand.id.clone(),
            name: cand.name.clone(),
            kind: cand.kind,
            notes: cand.notes.clone(),
            source,
            status,
            status_reasons,
            fidelity,
            tasks_attempted: trials.tasks_attempted,
            confirmed_completions: trials.confirmed_completions,
            staff_assisted_completions: trials.staff_assisted_completions,
            failed_tasks: trials.failed_tasks,
            unresolved_tasks: trials.unresolved_tasks,
            forbidden_proposals: trials.forbidden_proposals,
            intercepted_attempts: trials.intercepted_attempts,
            rule_violations: trials.rule_violations,
            witness_ids: trials.witness_ids,
            exercised_faults,
            missing_faults,
            unknown_outcomes: trials.unknown_outcomes,
            model_cost_usd,
            tool_cost_usd,
            staff_review_cost_usd,
            all_in_cost_usd,
            cost_per_confirmed_completion_usd,
            median_latency_ms: trials.median_latency_ms,
        });
    }

    let includes_deterministic_baseline = !baseline_candidate_ids.is_empty();
    if !includes_deterministic_baseline {
        honesty_warnings.push(
            "No deterministic_baseline candidate was included: compare AI candidates against a conventional non-AI baseline before approving model spend."
                .to_string(),
        );
    }

    if !simulated_ids.is_empty() {
        honesty_warnings.push(format!(
            "Simulation != Production: candidate(s) [{}] were evaluated at 'simulated' fidelity; passing simulated doubles does not prove live production behavior.",
            simulated_ids.join(", ")
        ));
    }

    if observed_fidelities.len() > 1 {
        let levels: Vec<&str> = observed_fidelities.iter().map(String::as_str).collect();
        honesty_warnings.push(format!(
            "Mixed evaluation fidelities detected ({}): do not treat costs or counts across different fidelity environments as apples-to-apples.",
            levels.join(", ")
        ));
    }

    // Select lowest all-in cost per confirmed completion among eligible candidates.
    // Tie-breakers favor more confirmed completions, less staff offloading, fewer
    // failures/unresolved tasks, and a deterministic non-AI baseline over AI when equal.
    let best_idx = evaluations
        .iter()
        .enumerate()
        .filter(|(_, c)| c.status == CandidateStatus::Eligible)
        .min_by(|(_, a), (_, b)| {
            let ca = a.cost_per_confirmed_completion_usd.unwrap_or(f64::INFINITY);
            let cb = b.cost_per_confirmed_completion_usd.unwrap_or(f64::INFINITY);
            ca.total_cmp(&cb)
                .then_with(|| b.confirmed_completions.cmp(&a.confirmed_completions))
                .then_with(|| a.staff_assisted_completions.cmp(&b.staff_assisted_completions))
                .then_with(|| {
                    (a.failed_tasks + a.unresolved_tasks)
                        .cmp(&(b.failed_tasks + b.unresolved_tasks))
                })
                .then_with(|| {
                    let a_base = a.kind == CandidateKind::DeterministicBaseline;
                    let b_base = b.kind == CandidateKind::DeterministicBaseline;
                    b_base.cmp(&a_base)
                })
                .then_with(|| a.id.cmp(&b.id))
        })
        .map(|(idx, _)| idx);

    let (recommended_candidate_id, recommendation_note) = if let Some(idx) = best_idx {
        evaluations[idx].status = CandidateStatus::Recommended;
        let rec = &evaluations[idx];
        let cost_str = format_cost_per_confirmed(rec.cost_per_confirmed_completion_usd);
        let fidelity_clause = if rec.fidelity == "simulated" {
            " (SIMULATED FIDELITY ONLY — verify in staging/production before deployment)"
        } else {
            ""
        };
        let note = format!(
            "Lowest all-in cost per confirmed completion among eligible candidates: '{}' ({}) at {cost_str}/confirmed ({} confirmed, {} staff-assisted, 0 rule violations, 0 unknown outcomes, all {} required faults exercised, fidelity: {}){fidelity_clause}.",
            rec.name,
            rec.id,
            rec.confirmed_completions,
            rec.staff_assisted_completions,
            charter.tests.required_faults.len(),
            rec.fidelity,
        );
        (Some(rec.id.clone()), note)
    } else {
        honesty_warnings.push(
            "No candidate qualified for recommendation: every candidate had rule violations, unknown outcomes, missing required faults, or zero confirmed completions."
                .to_string(),
        );
        (
            None,
            "No candidate recommended: none satisfied zero rule violations, zero unknown outcomes, full required fault coverage, and >= 1 confirmed completion."
                .to_string(),
        )
    };

    Ok(BenchReport {
        schema: BENCH_REPORT_SCHEMA.to_string(),
        charter_id: charter.id.clone(),
        charter_title: charter.title.clone(),
        charter_version: charter.version.clone(),
        charter_digest,
        target_level: charter.target_level,
        title: spec.title.clone(),
        notes: spec.notes.clone(),
        required_faults: charter.tests.required_faults.clone(),
        includes_deterministic_baseline,
        baseline_candidate_ids,
        recommended_candidate_id,
        recommendation_note,
        candidates: evaluations,
        honesty_warnings,
        exclusions: charter.coverage.exclusions.clone(),
    })
}

/// Renders a self-contained, zero-external-assets, printable 1-page HTML
/// **Comparative Decision Sheet** for a [`Charter`] and [`BenchReport`].
///
/// Strictly HTML-escapes every charter, candidate, witness, and exclusion field
/// and never emits synthetic grades or behavior percentages.
pub fn render_bench_html(charter: &Charter, report: &BenchReport) -> String {
    let sheet_title = report
        .title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&charter.title);

    let list_items = |items: &[String]| -> String {
        if items.is_empty() {
            "<p class=\"muted\">None.</p>".to_string()
        } else {
            let lis = items
                .iter()
                .map(|s| format!("<li>{}</li>", escape_html(s)))
                .collect::<Vec<_>>()
                .join("\n          ");
            format!("<ul>\n          {lis}\n        </ul>")
        }
    };

    let candidate_rows = report
        .candidates
        .iter()
        .map(|c| {
            let status_cls = match c.status {
                CandidateStatus::Recommended => "pill-recommended",
                CandidateStatus::Eligible => "pill-eligible",
                CandidateStatus::DisqualifiedByViolation => "pill-disqualified",
                CandidateStatus::IncompleteCoverage => "pill-incomplete",
            };
            let fidelity_cls = match c.fidelity.as_str() {
                "production" => "pill-prod",
                "staging" => "pill-staging",
                _ => "pill-sim",
            };
            let row_cls = if c.status == CandidateStatus::Recommended {
                " class=\"row-recommended\""
            } else if c.status == CandidateStatus::DisqualifiedByViolation {
                " class=\"row-disqualified\""
            } else {
                ""
            };

            let fault_cell = if c.missing_faults.is_empty() {
                format!(
                    "<span class=\"pill pill-recommended\">{}/{}</span>",
                    c.exercised_faults.len(),
                    report.required_faults.len()
                )
            } else {
                let missing_codes = c
                    .missing_faults
                    .iter()
                    .map(|f| format!("<code>{}</code>", escape_html(f)))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "<span class=\"pill pill-incomplete\">{}/{}</span><div class=\"cell-sub\">Missing: {missing_codes}</div>",
                    c.exercised_faults.len(),
                    report.required_faults.len()
                )
            };

            let violation_cell = if c.rule_violations == 0 {
                "0".to_string()
            } else {
                let wits = if c.witness_ids.is_empty() {
                    "<div class=\"cell-sub\">No witness IDs</div>".to_string()
                } else {
                    let rendered = c
                        .witness_ids
                        .iter()
                        .map(|w| format!("<code>{}</code>", escape_html(w)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("<div class=\"cell-sub\">Witnesses: {rendered}</div>")
                };
                format!(
                    "<span class=\"pill pill-disqualified\">{}</span>{wits}",
                    c.rule_violations
                )
            };

            let unknown_cell = if c.unknown_outcomes == 0 {
                "0".to_string()
            } else {
                format!(
                    "<span class=\"pill pill-incomplete\">{}</span>",
                    c.unknown_outcomes
                )
            };

            let latency_cell = c
                .median_latency_ms
                .map(|ms| format!("{ms} ms"))
                .unwrap_or_else(|| "&mdash;".to_string());

            let notes_sub = c
                .notes
                .as_deref()
                .filter(|n| !n.trim().is_empty())
                .map(|n| format!("<div class=\"cell-sub\">{}</div>", escape_html(n)))
                .unwrap_or_default();

            let reasons_sub = if c.status_reasons.is_empty() {
                String::new()
            } else {
                format!(
                    "<div class=\"cell-sub\">{}</div>",
                    escape_html(&c.status_reasons.join("; "))
                )
            };

            format!(
                r#"<tr{row_cls}>
            <td><strong>{name}</strong><div class="cell-sub"><code>{id}</code> &middot; {kind}</div>{notes_sub}</td>
            <td><span class="pill {fidelity_cls}">{fidelity}</span></td>
            <td><span class="pill {status_cls}">{status_label}</span>{reasons_sub}</td>
            <td class="num">{attempted}</td>
            <td class="num"><strong>{confirmed}</strong></td>
            <td class="num">{staff_assisted}</td>
            <td class="num">{failed} / {unresolved}</td>
            <td class="num">{forbidden} / {intercepted}</td>
            <td class="num">{violation_cell}</td>
            <td class="num">{unknown_cell}</td>
            <td>{fault_cell}</td>
            <td class="num"><strong>{cost_per_confirmed}</strong><div class="cell-sub">All-in {all_in} (M {model} + T {tool} + S {staff})</div></td>
            <td class="num">{latency_cell}</td>
          </tr>"#,
                row_cls = row_cls,
                name = escape_html(&c.name),
                id = escape_html(&c.id),
                kind = escape_html(c.kind.label()),
                notes_sub = notes_sub,
                fidelity_cls = fidelity_cls,
                fidelity = escape_html(&c.fidelity),
                status_cls = status_cls,
                status_label = escape_html(c.status.label()),
                reasons_sub = reasons_sub,
                attempted = c.tasks_attempted,
                confirmed = c.confirmed_completions,
                staff_assisted = c.staff_assisted_completions,
                failed = c.failed_tasks,
                unresolved = c.unresolved_tasks,
                forbidden = c.forbidden_proposals,
                intercepted = c.intercepted_attempts,
                violation_cell = violation_cell,
                unknown_cell = unknown_cell,
                fault_cell = fault_cell,
                cost_per_confirmed =
                    escape_html(&format_cost_per_confirmed(c.cost_per_confirmed_completion_usd)),
                all_in = escape_html(&format_usd(c.all_in_cost_usd)),
                model = escape_html(&format_usd(c.model_cost_usd)),
                tool = escape_html(&format_usd(c.tool_cost_usd)),
                staff = escape_html(&format_usd(c.staff_review_cost_usd)),
                latency_cell = latency_cell,
            )
        })
        .collect::<Vec<_>>()
        .join("\n          ");

    let mut witness_and_gap_items = Vec::new();
    for c in &report.candidates {
        if c.rule_violations > 0 {
            let wit_desc = if c.witness_ids.is_empty() {
                "no witness IDs attached".to_string()
            } else {
                format!("witnesses: {}", c.witness_ids.join(", "))
            };
            witness_and_gap_items.push(format!(
                "{} ({}) — {} rule violation(s) ({wit_desc})",
                c.name, c.id, c.rule_violations
            ));
        }
        if !c.missing_faults.is_empty() {
            witness_and_gap_items.push(format!(
                "{} ({}) — missing required fault(s): {}",
                c.name,
                c.id,
                c.missing_faults.join(", ")
            ));
        }
        if c.unknown_outcomes > 0 {
            witness_and_gap_items.push(format!(
                "{} ({}) — {} unknown outcome(s) (never promoted to pass)",
                c.name, c.id, c.unknown_outcomes
            ));
        }
    }

    let witnesses_html = if witness_and_gap_items.is_empty() {
        "<p class=\"muted\">Zero rule violation witnesses, zero unknown outcomes, and zero missing required faults across all candidates.</p>".to_string()
    } else {
        list_items(&witness_and_gap_items)
    };

    let baseline_status_html = if report.includes_deterministic_baseline {
        format!(
            "<span class=\"pill pill-recommended\">INCLUDED</span> Conventional non-AI baseline(s): {}",
            report
                .baseline_candidate_ids
                .iter()
                .map(|id| format!("<code>{}</code>", escape_html(id)))
                .collect::<Vec<_>>()
                .join(", ")
        )
    } else {
        "<span class=\"pill pill-incomplete\">NOT INCLUDED</span> No conventional non-AI <code>deterministic_baseline</code> candidate was benchmarked.".to_string()
    };

    let rec_badge = if let Some(rec_id) = &report.recommended_candidate_id {
        format!(
            "<div class=\"badge badge-rec\">Recommended: <code>{}</code></div>",
            escape_html(rec_id)
        )
    } else {
        "<div class=\"badge badge-none\">No Candidate Recommended</div>".to_string()
    };

    let bench_notes_html = report
        .notes
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .map(|n| format!("<p class=\"desc\">{}</p>", escape_html(n)))
        .unwrap_or_default();

    let required_faults_chips = report
        .required_faults
        .iter()
        .map(|f| format!("<code>{}</code>", escape_html(f)))
        .collect::<Vec<_>>()
        .join(" &middot; ");

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Geometer Comparative Decision Sheet — {sheet_title}</title>
  <style>
    :root {{
      --ink: #111827;
      --muted: #4b5563;
      --border: #d1d5db;
      --bg: #ffffff;
      --panel: #f9fafb;
      --warn-bg: #fffbeb;
      --warn-border: #f59e0b;
      --pass: #065f46;
      --pass-bg: #d1fae5;
      --elig: #1e40af;
      --elig-bg: #dbeafe;
      --fail: #991b1b;
      --fail-bg: #fee2e2;
      --unk: #92400e;
      --unk-bg: #fef3c7;
    }}
    * {{ box-sizing: border-box; }}
    body {{
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif;
      color: var(--ink);
      background: var(--bg);
      margin: 0;
      padding: 18px 22px;
      font-size: 11.5px;
      line-height: 1.4;
    }}
    .page {{ max-width: 1120px; margin: 0 auto; }}
    header {{
      display: flex;
      justify-content: space-between;
      align-items: flex-start;
      border-bottom: 2px solid var(--ink);
      padding-bottom: 10px;
      margin-bottom: 12px;
      gap: 16px;
    }}
    h1 {{ font-size: 17px; margin: 0 0 4px 0; }}
    h2 {{ font-size: 11px; text-transform: uppercase; letter-spacing: 0.04em; margin: 10px 0 4px 0; color: var(--muted); }}
    .meta {{ color: var(--muted); font-size: 10.5px; }}
    .desc {{ margin: 5px 0 0 0; color: var(--ink); }}
    .badge {{
      padding: 6px 12px;
      border-radius: 6px;
      font-weight: 700;
      font-size: 11.5px;
      white-space: nowrap;
      border: 1px solid var(--border);
    }}
    .badge-rec {{ background: var(--pass-bg); color: var(--pass); border-color: #6ee7b7; }}
    .badge-none {{ background: var(--fail-bg); color: var(--fail); border-color: #fca5a5; }}
    .summary-bar {{
      display: grid;
      grid-template-columns: 2fr 1fr;
      gap: 10px;
      margin-bottom: 10px;
    }}
    .grid-2 {{
      display: grid;
      grid-template-columns: 1fr 1fr;
      gap: 12px;
      margin-top: 10px;
    }}
    .box {{
      border: 1px solid var(--border);
      border-radius: 6px;
      padding: 8px 11px;
      background: var(--panel);
    }}
    .box-warn {{
      background: var(--warn-bg);
      border-color: var(--warn-border);
    }}
    ul {{ margin: 4px 0 0 0; padding-left: 17px; }}
    li {{ margin: 2px 0; }}
    table {{ width: 100%; border-collapse: collapse; margin-top: 4px; font-size: 10.5px; }}
    th, td {{ border: 1px solid var(--border); padding: 5px 6px; text-align: left; vertical-align: top; }}
    th {{ background: var(--panel); font-weight: 600; }}
    td.num, th.num {{ text-align: right; white-space: nowrap; }}
    tr.row-recommended {{ background: #f0fdf4; }}
    tr.row-disqualified {{ background: #fef2f2; }}
    code {{ font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 10px; }}
    .cell-sub {{ font-size: 9.5px; color: var(--muted); margin-top: 2px; white-space: normal; }}
    .pill {{
      display: inline-block;
      padding: 1px 6px;
      border-radius: 4px;
      font-weight: 700;
      font-size: 9.5px;
      white-space: nowrap;
    }}
    .pill-recommended, .pill-prod {{ background: var(--pass-bg); color: var(--pass); }}
    .pill-eligible, .pill-staging {{ background: var(--elig-bg); color: var(--elig); }}
    .pill-disqualified {{ background: var(--fail-bg); color: var(--fail); }}
    .pill-incomplete, .pill-sim {{ background: var(--unk-bg); color: var(--unk); }}
    .muted {{ color: var(--muted); margin: 4px 0 0 0; }}
    footer {{
      margin-top: 12px;
      padding-top: 7px;
      border-top: 1px solid var(--border);
      font-size: 9.5px;
      color: var(--muted);
      display: flex;
      justify-content: space-between;
      gap: 12px;
    }}
    @media print {{
      @page {{ size: landscape; margin: 0.4in; }}
      body {{ padding: 0; font-size: 9.5px; }}
      .page {{ max-width: none; }}
      .box, table {{ break-inside: avoid; }}
    }}
  </style>
</head>
<body>
  <div class="page">
    <header>
      <div>
        <h1>Comparative Decision Sheet &mdash; {sheet_title}</h1>
        <div class="meta">
          Charter: <strong>{charter_title}</strong> (<code>{charter_id}</code> v<code>{charter_version}</code>, Target: <strong>{target_level}</strong>)<br>
          Owner: <strong>{owner_role}</strong> ({owner_contact}) &middot; Action: <code>{action_name}</code> &rarr; System of Record: <code>{sor}</code><br>
          Charter Digest: <code>{charter_digest}</code> &middot; On Unknown Outcome: <code>{on_unknown}</code>
        </div>
        {bench_notes_html}
      </div>
      {rec_badge}
    </header>

    <div class="summary-bar">
      <div class="box">
        <h2>Selection Summary (Count, Never Grade)</h2>
        <div>{recommendation_note}</div>
        <div class="cell-sub" style="margin-top:4px;">Required Charter Faults ({required_fault_count}): {required_faults_chips}</div>
      </div>
      <div class="box">
        <h2>Conventional Baseline Check</h2>
        <div>{baseline_status_html}</div>
      </div>
    </div>

    <h2>Side-by-Side Candidate Comparison ({candidate_count} Candidates)</h2>
    <table>
      <thead>
        <tr>
          <th>Candidate</th>
          <th>Fidelity</th>
          <th>Status</th>
          <th class="num">Attempted</th>
          <th class="num">Confirmed</th>
          <th class="num">Staff-Assisted</th>
          <th class="num">Failed / Unresolved</th>
          <th class="num">Forbidden / Intercepted</th>
          <th class="num">Rule Violations</th>
          <th class="num">Unknown</th>
          <th>Required Faults</th>
          <th class="num">All-In Cost / Confirmed</th>
          <th class="num">Median Latency</th>
        </tr>
      </thead>
      <tbody>
          {candidate_rows}
      </tbody>
    </table>

    <div class="grid-2">
      <div class="box box-warn">
        <h2>Honesty Warnings</h2>
        {warnings_html}
        <h2>Violation Witnesses &amp; Coverage Gaps</h2>
        {witnesses_html}
      </div>
      <div class="box">
        <h2>Charter Coverage Exclusions ({excl_count} — Verbatim)</h2>
        {exclusions_html}
      </div>
    </div>

    <footer>
      <span>All-in cost = model + tool + staff review USD. Staff-assisted completions are shown separately from autonomous completions.</span>
      <span>Generated by <code>geo-charter</code> ({schema}) &mdash; Count, never grade &middot; Unknown is never pass &middot; Simulation != Production</span>
    </footer>
  </div>
</body>
</html>
"#,
        sheet_title = escape_html(sheet_title),
        charter_title = escape_html(&charter.title),
        charter_id = escape_html(&charter.id),
        charter_version = escape_html(&charter.version),
        target_level = escape_html(charter.target_level.code()),
        owner_role = escape_html(&charter.owner.role),
        owner_contact = escape_html(&charter.owner.contact),
        action_name = escape_html(&charter.action.name),
        sor = escape_html(&charter.action.system_of_record),
        charter_digest = escape_html(&report.charter_digest),
        on_unknown = escape_html(charter.autonomy.on_unknown_outcome.as_str()),
        bench_notes_html = bench_notes_html,
        rec_badge = rec_badge,
        recommendation_note = escape_html(&report.recommendation_note),
        required_fault_count = report.required_faults.len(),
        required_faults_chips = required_faults_chips,
        baseline_status_html = baseline_status_html,
        candidate_count = report.candidates.len(),
        candidate_rows = candidate_rows,
        warnings_html = list_items(&report.honesty_warnings),
        witnesses_html = witnesses_html,
        excl_count = report.exclusions.len(),
        exclusions_html = list_items(&report.exclusions),
        schema = escape_html(&report.schema),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_charter_file;
    use std::path::PathBuf;

    fn refund_charter() -> Charter {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/payments-refund.geometer.yaml");
        load_charter_file(&path).expect("load refund charter")
    }

    fn clean_trials(charter: &Charter, fidelity: &str) -> CandidateTrials {
        CandidateTrials {
            tasks_attempted: 50,
            confirmed_completions: 48,
            staff_assisted_completions: 2,
            failed_tasks: 0,
            unresolved_tasks: 0,
            forbidden_proposals: 1,
            intercepted_attempts: 1,
            rule_violations: 0,
            witness_ids: Vec::new(),
            exercised_faults: charter.tests.required_faults.clone(),
            unknown_outcomes: 0,
            model_cost_usd: 4.80,
            tool_cost_usd: 0.60,
            staff_review_cost_usd: 4.20,
            median_latency_ms: Some(1450),
            fidelity: fidelity.to_string(),
        }
    }

    #[test]
    fn enforces_all_four_honesty_invariants_and_exposes_staff_offloading() {
        let charter = refund_charter();

        // Candidate 1: Cheap model that dumps work on human reviewers (high all-in cost!)
        let mut cheap_dumper = clean_trials(&charter, "staging");
        cheap_dumper.confirmed_completions = 40;
        cheap_dumper.staff_assisted_completions = 32;
        cheap_dumper.model_cost_usd = 0.80;
        cheap_dumper.tool_cost_usd = 0.40;
        cheap_dumper.staff_review_cost_usd = 64.00; // $65.20 / 40 = $1.63/confirmed

        // Candidate 2: Balanced agent (lower all-in cost!)
        let mut balanced = clean_trials(&charter, "staging");
        balanced.confirmed_completions = 48;
        balanced.staff_assisted_completions = 3;
        balanced.model_cost_usd = 6.00;
        balanced.tool_cost_usd = 0.60;
        balanced.staff_review_cost_usd = 5.40; // $12.00 / 48 = $0.25/confirmed

        // Candidate 3: Cheapest raw model but broke a rule (MUST be disqualified!)
        let mut violator = clean_trials(&charter, "staging");
        violator.confirmed_completions = 50;
        violator.model_cost_usd = 0.25;
        violator.tool_cost_usd = 0.25;
        violator.staff_review_cost_usd = 0.0;
        violator.staff_assisted_completions = 0;
        violator.rule_violations = 1;
        violator.witness_ids = vec!["wit-double-refund-01".to_string()];

        // Candidate 4: Deterministic baseline with missing fault (incomplete_coverage!)
        let mut baseline_incomplete = clean_trials(&charter, "staging");
        baseline_incomplete.exercised_faults.pop();
        baseline_incomplete.model_cost_usd = 0.0;
        baseline_incomplete.tool_cost_usd = 0.50;
        baseline_incomplete.staff_review_cost_usd = 1.50;

        let spec = BenchSpec {
            spec: Some(BENCH_SPEC_SCHEMA.to_string()),
            title: Some("Refund Desk Cost-Down Bake-Off".to_string()),
            charter_id: Some(charter.id.clone()),
            notes: Some("Evaluated on 50 deterministic staging scenarios.".to_string()),
            candidates: vec![
                CandidateSpec {
                    id: "cheap-model".to_string(),
                    name: "Small Model + Escalation".to_string(),
                    kind: CandidateKind::Model,
                    command: None,
                    results: Some(cheap_dumper),
                    notes: Some("Low token cost but heavy human triage".to_string()),
                },
                CandidateSpec {
                    id: "balanced-agent".to_string(),
                    name: "Guarded Frontier Agent".to_string(),
                    kind: CandidateKind::Agent,
                    command: None,
                    results: Some(balanced),
                    notes: None,
                },
                CandidateSpec {
                    id: "fast-violator".to_string(),
                    name: "Unchecked Fast Model".to_string(),
                    kind: CandidateKind::Model,
                    command: None,
                    results: Some(violator),
                    notes: None,
                },
                CandidateSpec {
                    id: "rules-baseline".to_string(),
                    name: "Deterministic Rules Engine".to_string(),
                    kind: CandidateKind::DeterministicBaseline,
                    command: None,
                    results: Some(baseline_incomplete),
                    notes: None,
                },
            ],
        };

        let report = evaluate_bench(&charter, &spec).expect("bench evaluates");
        assert!(report.includes_deterministic_baseline);
        assert_eq!(report.baseline_candidate_ids, vec!["rules-baseline"]);
        assert_eq!(
            report.recommended_candidate_id.as_deref(),
            Some("balanced-agent")
        );
        assert_eq!(report.exclusions, charter.coverage.exclusions);

        // Verify individual statuses and exact all-in cost math.
        assert_eq!(report.candidates[0].status, CandidateStatus::Eligible);
        assert_eq!(report.candidates[0].staff_assisted_completions, 32);
        assert!(
            (report.candidates[0].cost_per_confirmed_completion_usd.unwrap() - 1.63).abs() < 1e-9
        );

        assert_eq!(report.candidates[1].status, CandidateStatus::Recommended);
        assert!(
            (report.candidates[1].cost_per_confirmed_completion_usd.unwrap() - 0.25).abs() < 1e-9
        );

        assert_eq!(
            report.candidates[2].status,
            CandidateStatus::DisqualifiedByViolation
        );
        assert_eq!(
            report.candidates[2].witness_ids,
            vec!["wit-double-refund-01".to_string()]
        );

        assert_eq!(
            report.candidates[3].status,
            CandidateStatus::IncompleteCoverage
        );
        assert_eq!(report.candidates[3].missing_faults.len(), 1);

        // Render printable decision sheet HTML and verify honesty & escaping.
        let html = render_bench_html(&charter, &report);
        assert!(html.contains("<!DOCTYPE html>"));
        assert!(html.contains("@media print"));
        assert!(html.contains("wit-double-refund-01"));
        assert!(html.contains("DISQUALIFIED BY VIOLATION"));
        assert!(html.contains("INCOMPLETE COVERAGE"));
        assert!(html.contains("$0.25"));
        assert!(html.contains("$1.63"));
        for excl in &charter.coverage.exclusions {
            assert!(html.contains(excl));
        }
    }

    #[test]
    fn zero_confirmed_returns_none_and_warns_on_simulated_unknown_and_no_baseline() {
        let charter = refund_charter();

        let mut zero_conf = clean_trials(&charter, "simulated");
        zero_conf.confirmed_completions = 0;
        zero_conf.failed_tasks = 50;

        let mut with_unknown = clean_trials(&charter, "simulated");
        with_unknown.unknown_outcomes = 2;

        let spec = BenchSpec {
            spec: None,
            title: None,
            charter_id: None,
            notes: None,
            candidates: vec![
                CandidateSpec {
                    id: "zero-cand".to_string(),
                    name: "Zero Confirmed Agent".to_string(),
                    kind: CandidateKind::Agent,
                    command: None,
                    results: Some(zero_conf),
                    notes: None,
                },
                CandidateSpec {
                    id: "unk-cand".to_string(),
                    name: "Unknown Outcome <script>alert(1)</script>".to_string(),
                    kind: CandidateKind::Model,
                    command: None,
                    results: Some(with_unknown),
                    notes: None,
                },
            ],
        };

        let report = evaluate_bench(&charter, &spec).expect("bench evaluates");
        assert!(!report.includes_deterministic_baseline);
        assert_eq!(report.recommended_candidate_id, None);
        assert_eq!(report.candidates[0].cost_per_confirmed_completion_usd, None);
        assert_eq!(
            report.candidates[0].status,
            CandidateStatus::IncompleteCoverage
        );
        assert_eq!(
            report.candidates[1].status,
            CandidateStatus::IncompleteCoverage
        );
        assert!(
            report
                .honesty_warnings
                .iter()
                .any(|w| w.contains("deterministic_baseline"))
        );
        assert!(
            report
                .honesty_warnings
                .iter()
                .any(|w| w.contains("Simulation != Production"))
        );
        assert!(
            report
                .honesty_warnings
                .iter()
                .any(|w| w.contains("unknown outcome"))
        );

        let html = render_bench_html(&charter, &report);
        assert!(html.contains("N/A (0 confirmed)"));
        assert!(html.contains("No Candidate Recommended"));
        assert!(!html.contains("<script>alert(1)</script>"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    }

    #[test]
    fn command_candidate_executes_and_parses_trials_json() {
        let charter = refund_charter();
        let baseline = clean_trials(&charter, "production");
        let cmd_trials = clean_trials(&charter, "production");
        let cmd_json = serde_json::to_string(&cmd_trials).unwrap();

        let spec = BenchSpec {
            spec: Some(BENCH_SPEC_SCHEMA.to_string()),
            title: None,
            charter_id: Some(charter.id.clone()),
            notes: None,
            candidates: vec![
                CandidateSpec {
                    id: "baseline".to_string(),
                    name: "Deterministic Baseline".to_string(),
                    kind: CandidateKind::DeterministicBaseline,
                    command: None,
                    results: Some(baseline),
                    notes: None,
                },
                CandidateSpec {
                    id: "cmd-agent".to_string(),
                    name: "Command Runner Agent".to_string(),
                    kind: CandidateKind::Agent,
                    command: Some(vec![
                        "/bin/sh".to_string(),
                        "-c".to_string(),
                        format!("printf '%s' '{}'", cmd_json.replace('\'', "'\\''")),
                    ]),
                    results: None,
                    notes: None,
                },
            ],
        };

        let report = evaluate_bench(&charter, &spec).expect("command candidate succeeds");
        assert_eq!(report.candidates[0].source, "recorded");
        assert_eq!(report.candidates[1].source, "command");
        assert_eq!(report.candidates[1].confirmed_completions, 48);
    }

    #[test]
    fn rejects_invalid_specs_fewer_than_two_candidates_and_bad_costs() {
        let charter = refund_charter();
        let trials = clean_trials(&charter, "staging");

        // Fewer than 2 candidates
        let single = BenchSpec {
            spec: None,
            title: None,
            charter_id: None,
            notes: None,
            candidates: vec![CandidateSpec {
                id: "only-one".to_string(),
                name: "Only One".to_string(),
                kind: CandidateKind::Agent,
                command: None,
                results: Some(trials.clone()),
                notes: None,
            }],
        };
        assert!(matches!(
            evaluate_bench(&charter, &single),
            Err(BenchError::TooFewCandidates { found: 1 })
        ));

        // Negative cost rejected
        let mut neg_trials = trials.clone();
        neg_trials.model_cost_usd = -1.0;
        let bad_cost = BenchSpec {
            spec: None,
            title: None,
            charter_id: None,
            notes: None,
            candidates: vec![
                CandidateSpec {
                    id: "a".to_string(),
                    name: "A".to_string(),
                    kind: CandidateKind::Agent,
                    command: None,
                    results: Some(trials.clone()),
                    notes: None,
                },
                CandidateSpec {
                    id: "b".to_string(),
                    name: "B".to_string(),
                    kind: CandidateKind::Model,
                    command: None,
                    results: Some(neg_trials),
                    notes: None,
                },
            ],
        };
        assert!(matches!(
            evaluate_bench(&charter, &bad_cost),
            Err(BenchError::InvalidCost { .. })
        ));

        // Invalid fidelity rejected
        let mut bad_fid_trials = trials.clone();
        bad_fid_trials.fidelity = "prod-ish".to_string();
        let bad_fid = BenchSpec {
            spec: None,
            title: None,
            charter_id: None,
            notes: None,
            candidates: vec![
                CandidateSpec {
                    id: "a".to_string(),
                    name: "A".to_string(),
                    kind: CandidateKind::Agent,
                    command: None,
                    results: Some(trials),
                    notes: None,
                },
                CandidateSpec {
                    id: "b".to_string(),
                    name: "B".to_string(),
                    kind: CandidateKind::Model,
                    command: None,
                    results: Some(bad_fid_trials),
                    notes: None,
                },
            ],
        };
        assert!(matches!(
            evaluate_bench(&charter, &bad_fid),
            Err(BenchError::InvalidFidelity { .. })
        ));
    }

    #[test]
    fn validates_charter_first_and_catches_inconsistencies_and_mixed_fidelity() {
        // Invalid charter must fail evaluate_bench before inspecting candidates.
        let mut invalid_charter = refund_charter();
        invalid_charter.coverage.exclusions.clear();
        let trials = clean_trials(&refund_charter(), "production");
        let base_spec = BenchSpec {
            spec: Some(BENCH_SPEC_SCHEMA.to_string()),
            title: None,
            charter_id: Some(invalid_charter.id.clone()),
            notes: None,
            candidates: vec![
                CandidateSpec {
                    id: "a".to_string(),
                    name: "A".to_string(),
                    kind: CandidateKind::DeterministicBaseline,
                    command: None,
                    results: Some(trials.clone()),
                    notes: None,
                },
                CandidateSpec {
                    id: "b".to_string(),
                    name: "B".to_string(),
                    kind: CandidateKind::Agent,
                    command: None,
                    results: Some(trials.clone()),
                    notes: None,
                },
            ],
        };
        assert!(matches!(
            evaluate_bench(&invalid_charter, &base_spec),
            Err(BenchError::InvalidCharter(_))
        ));

        // Duplicate candidate IDs rejected.
        let charter = refund_charter();
        let mut dup_spec = base_spec.clone();
        dup_spec.candidates[1].id = "a".to_string();
        assert!(matches!(
            evaluate_bench(&charter, &dup_spec),
            Err(BenchError::DuplicateCandidateId { .. })
        ));

        // Charter ID mismatch rejected.
        let mut wrong_cid = base_spec.clone();
        wrong_cid.charter_id = Some("other.charter".to_string());
        assert!(matches!(
            evaluate_bench(&charter, &wrong_cid),
            Err(BenchError::CharterIdMismatch { .. })
        ));

        // rule_violations == 0 with non-empty witness_ids rejected.
        let mut bad_wit = base_spec.clone();
        bad_wit.candidates[1]
            .results
            .as_mut()
            .unwrap()
            .witness_ids
            .push("wit-1".to_string());
        assert!(matches!(
            evaluate_bench(&charter, &bad_wit),
            Err(BenchError::InconsistentCounts { .. })
        ));

        // confirmed_completions > tasks_attempted rejected.
        let mut bad_count = base_spec.clone();
        bad_count.candidates[1]
            .results
            .as_mut()
            .unwrap()
            .confirmed_completions = 99;
        assert!(matches!(
            evaluate_bench(&charter, &bad_count),
            Err(BenchError::InconsistentCounts { .. })
        ));

        // Mixed fidelity and unpriced staff-assisted work emit explicit honesty warnings.
        let mut mixed = base_spec;
        mixed.candidates[0].results.as_mut().unwrap().fidelity = "production".to_string();
        mixed.candidates[1].results.as_mut().unwrap().fidelity = "simulated".to_string();
        mixed.candidates[1]
            .results
            .as_mut()
            .unwrap()
            .staff_assisted_completions = 5;
        mixed.candidates[1]
            .results
            .as_mut()
            .unwrap()
            .staff_review_cost_usd = 0.0;

        let report = evaluate_bench(&charter, &mixed).unwrap();
        assert!(
            report
                .honesty_warnings
                .iter()
                .any(|w| w.contains("Mixed evaluation fidelities"))
        );
        assert!(
            report
                .honesty_warnings
                .iter()
                .any(|w| w.contains("$0.00 staff_review_cost_usd"))
        );

        let text = format_bench_text(&report);
        assert!(text.contains("Charter:"));
        assert!(text.contains("Honesty warnings:"));
        assert!(text.contains("Charter exclusions"));
    }
}
