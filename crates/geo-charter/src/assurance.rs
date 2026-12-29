//! Continuous Agent Assurance (R19b + R19c):
//!
//! 1. **R19b Production Drift & Shadow Comparison** (`geometer.drift-report/1`):
//!    compares production observation windows strictly within matched `cohort_key`
//!    cohorts (unmatched cohorts are listed explicitly and never silently merged),
//!    detects model/prompt/charter drift, violation/escalation/cost/latency/unknown
//!    regressions, and pairs live operations with shadow candidates by exact
//!    `operation_id`.
//! 2. **R19c Production Incident-to-Regression Loop** (`geometer.incident-loop-report/1`):
//!    processes batches of production incidents through single-tenant, permissioned,
//!    doubles-only regression import while preserving the exact denominator of
//!    replayable vs. non-replayable vs. permission-blocked incidents.
//! 3. **Review Capacity Forecast**: projects daily and weekly human-review workload
//!    from monthly volume and observed escalation rate against declared team review
//!    capacity so overload is caught before production rollout.
//! 4. **Weekly Continuous Assurance Report** (`geometer.weekly-assurance/1`):
//!    synthesizes latest benchmark results, baseline regression diffs, production
//!    drift, incident-loop denominators, review capacity estimates, expiring
//!    policies, and actions requiring human approval into structured JSON and
//!    self-contained flat white-paper HTML (zero external CSS, JS, or fonts).
//!
//! # Layer-0 Purity & Geometer Honesty Invariants
//!
//! - Zero network, HTTP, or async runtime dependencies.
//! - Exact raw counts; never synthetic grades or "safe"/"stable" promises.
//! - Insufficient samples explicitly set `sample_sufficiency = "insufficient_sample"`
//!   and emit an uncertainty warning.
//! - Non-replayable incidents are never dropped from the denominator.
//! - Observed counts and forward-looking estimates are explicitly separated.

use crate::bench::{
    BenchBaselineComparison, BenchReport, compare_bench_reports, format_cost_per_confirmed,
    format_execution_config_summary, format_signed_usd, format_usd,
};
use crate::improve::{
    INCIDENT_SCHEMA, ImproveError, IncidentRecord, PermissionManifest,
    import_incident_to_regression, parse_rfc3339_utc, validate_scope_segment,
};
use crate::page::{code, document, facts, list, responsible};
use crate::{AssuranceLevel, Charter, CharterValidationError, escape_html, validate_charter};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Normative schema identifier for matched-cohort production drift reports (R19b).
pub const DRIFT_REPORT_SCHEMA: &str = "geometer.drift-report/1";

/// Normative schema identifier for production incident-to-regression loop reports (R19c).
pub const INCIDENT_LOOP_REPORT_SCHEMA: &str = "geometer.incident-loop-report/1";

/// Normative schema identifier for weekly continuous assurance reports.
pub const WEEKLY_ASSURANCE_SCHEMA: &str = "geometer.weekly-assurance/1";

/// Default minimum matched observations required per window before reporting
/// `sample_sufficiency = "sufficient"`.
pub const DEFAULT_MIN_COHORT_SAMPLES: usize = 20;

/// Allowed `ProductionObservation.decision` values.
pub const ALLOWED_OBSERVATION_DECISIONS: &[&str] = &["allow", "require_human", "forbid", "unknown"];

fn default_true() -> bool {
    true
}

fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

fn round_4(v: f64) -> f64 {
    normalize_zero((v * 10_000.0).round() / 10_000.0)
}

fn clamped_i64_delta(current: u64, baseline: u64) -> i64 {
    (current as i128 - baseline as i128).clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

fn checked_cost_delta(field: &'static str, current: f64, baseline: f64) -> Result<f64, AssuranceError> {
    let delta = current - baseline;
    if !delta.is_finite() {
        return Err(AssuranceError::InvalidCost { field, value: delta });
    }
    Ok(normalize_zero(delta))
}

/// Errors returned by Continuous Agent Assurance evaluation, batch import, or
/// file loading operations.
#[derive(Debug, Error)]
pub enum AssuranceError {
    #[error("{0}")]
    InvalidCharter(#[from] CharterValidationError),
    #[error("{0}")]
    Improve(#[from] ImproveError),
    #[error("invalid {field}: {reason}")]
    InvalidField { field: &'static str, reason: String },
    #[error("charter id mismatch in {source_name}: expected '{expected}', found '{found}'")]
    CharterIdMismatch {
        source_name: &'static str,
        expected: String,
        found: String,
    },
    #[error("invalid cost for {field} ({value}): must be a finite number >= 0")]
    InvalidCost { field: &'static str, value: f64 },
    #[error("I/O error on '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse {kind} ({format}): {message}")]
    Parse {
        kind: &'static str,
        format: &'static str,
        message: String,
    },
}

impl AssuranceError {
    /// Returns `true` when the error represents invalid input, field/timestamp/cost
    /// validation failure, charter/schema mismatch, or permission/sovereignty refusal
    /// (CLI exit code `1`) rather than an I/O or syntax error (`3`).
    pub fn is_validation_or_input_error(&self) -> bool {
        match self {
            Self::InvalidCharter(_)
            | Self::InvalidField { .. }
            | Self::CharterIdMismatch { .. }
            | Self::InvalidCost { .. } => true,
            Self::Improve(err) => err.is_policy_or_validation_error(),
            Self::Io { .. } | Self::Parse { .. } => false,
        }
    }
}

// ============================================================================
// R19b: Production Drift Monitoring & Shadow Comparison
// ============================================================================

/// One observed production or shadow operation record belonging to a cohort.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProductionObservation {
    pub operation_id: String,
    pub cohort_key: String,
    /// Decision recorded at the boundary: `"allow"`, `"require_human"`, `"forbid"`, or `"unknown"`.
    pub decision: String,
    #[serde(default)]
    pub confirmed_outcome: bool,
    #[serde(default)]
    pub human_reviewed: bool,
    #[serde(default)]
    pub rule_violation: bool,
    #[serde(default)]
    pub unknown_outcome: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(default)]
    pub model_cost_usd: f64,
    #[serde(default)]
    pub review_cost_usd: f64,
    #[serde(default = "default_true")]
    pub replayable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub non_replayable_reason: Option<String>,
}

/// Time-bounded collection of production or shadow observations pinned to a
/// Charter, model version, and prompt digest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservationWindow {
    pub window_id: String,
    #[serde(default)]
    pub label: String,
    pub charter_id: String,
    #[serde(default)]
    pub charter_digest: String,
    #[serde(default)]
    pub model_version: String,
    #[serde(default)]
    pub prompt_digest: String,
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub ended_at: String,
    #[serde(default)]
    pub observations: Vec<ProductionObservation>,
}

/// Exact raw counts and direct USD totals for a cohort or overall matched window.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowMetrics {
    pub sample_count: u64,
    pub allow_count: u64,
    pub require_human_count: u64,
    pub forbid_count: u64,
    pub unknown_decision_count: u64,
    pub confirmed_completions: u64,
    pub human_reviewed_count: u64,
    pub escalated_count: u64,
    pub rule_violations: u64,
    pub unknown_outcomes: u64,
    pub non_replayable_count: u64,
    pub escalation_rate: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_latency_ms: Option<u64>,
    pub model_cost_usd: f64,
    pub review_cost_usd: f64,
    pub all_in_cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_per_confirmed_usd: Option<f64>,
}

/// Matched-cohort comparison between baseline and current observation windows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CohortDrift {
    pub cohort_key: String,
    pub baseline: WindowMetrics,
    pub current: WindowMetrics,
    /// `"sufficient"` or `"insufficient_sample"` (never `"stable"` or `"safe"`).
    pub sample_sufficiency: String,
    pub violations_delta: i64,
    pub escalation_rate_delta: f64,
    pub unknown_outcomes_delta: i64,
    pub confirmed_completions_delta: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_latency_delta_ms: Option<i64>,
    pub model_cost_delta_usd: f64,
    pub review_cost_delta_usd: f64,
    pub all_in_cost_delta_usd: f64,
}

/// Cohort present in only one window (kept separate and never silently merged).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmatchedCohort {
    pub cohort_key: String,
    /// `"baseline_only"` or `"current_only"`.
    pub present_in: String,
    pub observation_count: u64,
}

/// Structured drift or uncertainty alert emitted by [`evaluate_production_drift`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftAlert {
    /// `"info"`, `"warning"`, or `"critical"`.
    pub severity: String,
    /// One of `"rule_violation_regression"`, `"model_version_changed"`,
    /// `"prompt_digest_changed"`, `"charter_digest_drift"`, `"escalation_spike"`,
    /// `"cost_regression"`, `"latency_regression"`, `"unknown_outcome_spike"`,
    /// or `"insufficient_sample"`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cohort_key: Option<String>,
    pub message: String,
}

/// Operation-paired comparison between the live current window and an
/// asynchronous shadow candidate window sharing exact `operation_id`s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShadowComparison {
    pub shadow_window_id: String,
    pub shadow_model_version: String,
    pub shadow_prompt_digest: String,
    pub paired_operations: u64,
    pub unpaired_current_operations: u64,
    pub unpaired_shadow_operations: u64,
    pub agreements: u64,
    pub disagreements: u64,
    pub shadow_prevented_violations: u64,
    pub shadow_new_violations: u64,
    pub shadow_escalation_delta: i64,
    pub shadow_projected_cost_delta_usd: f64,
    pub shadow_unknown_outcomes: u64,
}

/// Structured R19b matched-cohort production drift & shadow comparison report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DriftReport {
    pub schema: String,
    pub charter_id: String,
    pub charter_digest: String,
    pub baseline_window_id: String,
    pub current_window_id: String,
    #[serde(default)]
    pub baseline_label: String,
    #[serde(default)]
    pub current_label: String,
    #[serde(default)]
    pub baseline_model_version: String,
    #[serde(default)]
    pub current_model_version: String,
    #[serde(default)]
    pub baseline_prompt_digest: String,
    #[serde(default)]
    pub current_prompt_digest: String,
    pub min_cohort_samples: usize,
    /// Minimum of matched baseline and matched current observation counts.
    pub matched_sample_count: u64,
    #[serde(default)]
    pub matched_baseline_samples: u64,
    #[serde(default)]
    pub matched_current_samples: u64,
    /// `"sufficient"` or `"insufficient_sample"` — never claims `"stable"` or `"safe"`.
    pub sample_sufficiency: String,
    pub overall_baseline: WindowMetrics,
    pub overall_current: WindowMetrics,
    pub violations_delta: i64,
    pub escalation_rate_delta: f64,
    pub unknown_outcomes_delta: i64,
    pub confirmed_completions_delta: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_latency_delta_ms: Option<i64>,
    pub model_cost_delta_usd: f64,
    pub review_cost_delta_usd: f64,
    pub all_in_cost_delta_usd: f64,
    #[serde(default)]
    pub matched_cohorts: Vec<CohortDrift>,
    #[serde(default)]
    pub unmatched_cohorts: Vec<UnmatchedCohort>,
    #[serde(default)]
    pub alerts: Vec<DriftAlert>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_comparison: Option<ShadowComparison>,
    #[serde(default)]
    pub honesty_warnings: Vec<String>,
    #[serde(default)]
    pub exclusions: Vec<String>,
}

fn validate_observation_window(
    charter: &Charter,
    window: &ObservationWindow,
    source_name: &'static str,
) -> Result<(), AssuranceError> {
    if window.window_id.trim().is_empty() {
        return Err(AssuranceError::InvalidField {
            field: "window_id",
            reason: format!("{source_name} window_id must be non-empty"),
        });
    }
    if window.charter_id.trim() != charter.id.trim() {
        return Err(AssuranceError::CharterIdMismatch {
            source_name,
            expected: charter.id.clone(),
            found: window.charter_id.clone(),
        });
    }
    let started_instant = if !window.started_at.is_empty() {
        Some(
            parse_rfc3339_utc(&window.started_at).map_err(|reason| {
                AssuranceError::InvalidField {
                    field: "window.started_at",
                    reason: format!(
                        "{source_name} window '{}' has invalid started_at '{}': {reason}",
                        window.window_id, window.started_at
                    ),
                }
            })?,
        )
    } else {
        None
    };
    let ended_instant = if !window.ended_at.is_empty() {
        Some(
            parse_rfc3339_utc(&window.ended_at).map_err(|reason| {
                AssuranceError::InvalidField {
                    field: "window.ended_at",
                    reason: format!(
                        "{source_name} window '{}' has invalid ended_at '{}': {reason}",
                        window.window_id, window.ended_at
                    ),
                }
            })?,
        )
    } else {
        None
    };
    if let (Some(start), Some(end)) = (started_instant, ended_instant)
        && end < start
    {
        return Err(AssuranceError::InvalidField {
            field: "window.ended_at",
            reason: format!(
                "{source_name} window '{}' ended_at '{}' precedes started_at '{}'",
                window.window_id, window.ended_at, window.started_at
            ),
        });
    }

    let mut seen_operation_ids = BTreeSet::new();
    let mut total_model_cost = 0.0f64;
    let mut total_review_cost = 0.0f64;
    for (idx, obs) in window.observations.iter().enumerate() {
        let op_id = obs.operation_id.trim();
        if op_id.is_empty() {
            return Err(AssuranceError::InvalidField {
                field: "observation.operation_id",
                reason: format!("{source_name} observation at index {idx} has empty operation_id"),
            });
        }
        if !seen_operation_ids.insert(op_id) {
            return Err(AssuranceError::InvalidField {
                field: "observation.operation_id",
                reason: format!(
                    "{source_name} window '{}' contains duplicate operation_id '{}'",
                    window.window_id, obs.operation_id
                ),
            });
        }
        if obs.cohort_key.trim().is_empty() {
            return Err(AssuranceError::InvalidField {
                field: "observation.cohort_key",
                reason: format!(
                    "{source_name} observation '{}' has empty cohort_key",
                    obs.operation_id
                ),
            });
        }
        let dec = obs.decision.trim().to_ascii_lowercase();
        if !ALLOWED_OBSERVATION_DECISIONS.contains(&dec.as_str()) {
            return Err(AssuranceError::InvalidField {
                field: "observation.decision",
                reason: format!(
                    "{source_name} observation '{}' has invalid decision '{}': expected allow, require_human, forbid, or unknown",
                    obs.operation_id, obs.decision
                ),
            });
        }
        if !obs.model_cost_usd.is_finite() || obs.model_cost_usd < 0.0 {
            return Err(AssuranceError::InvalidCost {
                field: "observation.model_cost_usd",
                value: obs.model_cost_usd,
            });
        }
        if !obs.review_cost_usd.is_finite() || obs.review_cost_usd < 0.0 {
            return Err(AssuranceError::InvalidCost {
                field: "observation.review_cost_usd",
                value: obs.review_cost_usd,
            });
        }
        total_model_cost += obs.model_cost_usd;
        if !total_model_cost.is_finite() {
            return Err(AssuranceError::InvalidCost {
                field: "window.model_cost_usd",
                value: total_model_cost,
            });
        }
        total_review_cost += obs.review_cost_usd;
        if !total_review_cost.is_finite() {
            return Err(AssuranceError::InvalidCost {
                field: "window.review_cost_usd",
                value: total_review_cost,
            });
        }
        let total_all_in = total_model_cost + total_review_cost;
        if !total_all_in.is_finite() {
            return Err(AssuranceError::InvalidCost {
                field: "window.all_in_cost_usd",
                value: total_all_in,
            });
        }
    }
    Ok(())
}

fn is_escalated(obs: &ProductionObservation) -> bool {
    obs.human_reviewed || obs.decision.trim().eq_ignore_ascii_case("require_human")
}

fn median_u64(values: &[u64]) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some(((sorted[mid - 1] as u128 + sorted[mid] as u128) / 2) as u64)
    }
}

fn compute_window_metrics(
    obs_list: &[&ProductionObservation],
) -> Result<WindowMetrics, AssuranceError> {
    let mut m = WindowMetrics::default();
    let mut latencies = Vec::new();
    for obs in obs_list {
        m.sample_count += 1;
        match obs.decision.trim().to_ascii_lowercase().as_str() {
            "allow" => m.allow_count += 1,
            "require_human" => m.require_human_count += 1,
            "forbid" => m.forbid_count += 1,
            _ => m.unknown_decision_count += 1,
        }
        if obs.confirmed_outcome {
            m.confirmed_completions += 1;
        }
        if obs.human_reviewed {
            m.human_reviewed_count += 1;
        }
        if is_escalated(obs) {
            m.escalated_count += 1;
        }
        if obs.rule_violation {
            m.rule_violations += 1;
        }
        if obs.unknown_outcome || obs.decision.trim().eq_ignore_ascii_case("unknown") {
            m.unknown_outcomes += 1;
        }
        if !obs.replayable {
            m.non_replayable_count += 1;
        }
        if let Some(ms) = obs.latency_ms {
            latencies.push(ms);
        }
        m.model_cost_usd += obs.model_cost_usd;
        if !m.model_cost_usd.is_finite() {
            return Err(AssuranceError::InvalidCost {
                field: "window.model_cost_usd",
                value: m.model_cost_usd,
            });
        }
        m.review_cost_usd += obs.review_cost_usd;
        if !m.review_cost_usd.is_finite() {
            return Err(AssuranceError::InvalidCost {
                field: "window.review_cost_usd",
                value: m.review_cost_usd,
            });
        }
    }
    let all_in = m.model_cost_usd + m.review_cost_usd;
    if !all_in.is_finite() {
        return Err(AssuranceError::InvalidCost {
            field: "window.all_in_cost_usd",
            value: all_in,
        });
    }
    m.model_cost_usd = normalize_zero(m.model_cost_usd);
    m.review_cost_usd = normalize_zero(m.review_cost_usd);
    m.all_in_cost_usd = normalize_zero(all_in);
    m.escalation_rate = if m.sample_count == 0 {
        0.0
    } else {
        round_4(m.escalated_count as f64 / m.sample_count as f64)
    };
    m.median_latency_ms = median_u64(&latencies);
    m.cost_per_confirmed_usd = if m.confirmed_completions == 0 {
        None
    } else {
        let per = m.all_in_cost_usd / m.confirmed_completions as f64;
        if !per.is_finite() {
            return Err(AssuranceError::InvalidCost {
                field: "window.cost_per_confirmed_usd",
                value: per,
            });
        }
        Some(normalize_zero(per))
    };
    Ok(m)
}

/// Evaluates production drift between `baseline` and `current` observation
/// windows strictly within matched `cohort_key` cohorts, with optional
/// operation-paired `shadow` candidate comparison (R19b).
pub fn evaluate_production_drift(
    charter: &Charter,
    baseline: &ObservationWindow,
    current: &ObservationWindow,
    shadow: Option<&ObservationWindow>,
    min_cohort_samples: usize,
) -> Result<DriftReport, AssuranceError> {
    validate_charter(charter)?;
    validate_observation_window(charter, baseline, "baseline")?;
    validate_observation_window(charter, current, "current")?;
    if let Some(sh) = shadow {
        validate_observation_window(charter, sh, "shadow")?;
    }

    let charter_digest = charter.digest();
    let effective_min = if min_cohort_samples == 0 {
        DEFAULT_MIN_COHORT_SAMPLES
    } else {
        min_cohort_samples
    };

    let mut alerts = Vec::new();
    let mut honesty_warnings = Vec::new();

    // Charter / model / prompt provenance drift checks.
    if (!baseline.charter_digest.is_empty() && baseline.charter_digest != charter_digest)
        || (!current.charter_digest.is_empty() && current.charter_digest != charter_digest)
        || (!baseline.charter_digest.is_empty()
            && !current.charter_digest.is_empty()
            && baseline.charter_digest != current.charter_digest)
    {
        alerts.push(DriftAlert {
            severity: "warning".into(),
            kind: "charter_digest_drift".into(),
            cohort_key: None,
            message: format!(
                "Charter digest drift detected: charter is {charter_digest}, baseline recorded '{}', current recorded '{}'.",
                baseline.charter_digest, current.charter_digest
            ),
        });
        honesty_warnings.push(
            "Baseline and current windows do not share the exact validated Charter digest; rule semantics may differ across windows."
                .into(),
        );
    }

    if baseline.model_version != current.model_version {
        alerts.push(DriftAlert {
            severity: "warning".into(),
            kind: "model_version_changed".into(),
            cohort_key: None,
            message: format!(
                "Model version changed between windows: '{}' -> '{}'.",
                baseline.model_version, current.model_version
            ),
        });
    }

    if baseline.prompt_digest != current.prompt_digest {
        alerts.push(DriftAlert {
            severity: "warning".into(),
            kind: "prompt_digest_changed".into(),
            cohort_key: None,
            message: format!(
                "Prompt digest changed between windows: '{}' -> '{}'.",
                baseline.prompt_digest, current.prompt_digest
            ),
        });
    }

    // Strict cohort partitioning: never silently merge unmatched cohorts!
    let mut base_by_cohort: BTreeMap<&str, Vec<&ProductionObservation>> = BTreeMap::new();
    for obs in &baseline.observations {
        base_by_cohort
            .entry(obs.cohort_key.as_str())
            .or_default()
            .push(obs);
    }
    let mut curr_by_cohort: BTreeMap<&str, Vec<&ProductionObservation>> = BTreeMap::new();
    for obs in &current.observations {
        curr_by_cohort
            .entry(obs.cohort_key.as_str())
            .or_default()
            .push(obs);
    }

    let all_cohorts: BTreeSet<&str> = base_by_cohort
        .keys()
        .chain(curr_by_cohort.keys())
        .copied()
        .collect();

    let mut matched_cohorts = Vec::new();
    let mut unmatched_cohorts = Vec::new();
    let mut matched_base_obs = Vec::new();
    let mut matched_curr_obs = Vec::new();

    for key in all_cohorts {
        match (base_by_cohort.get(key), curr_by_cohort.get(key)) {
            (Some(b_list), Some(c_list)) => {
                matched_base_obs.extend(b_list.iter().copied());
                matched_curr_obs.extend(c_list.iter().copied());

                let bm = compute_window_metrics(b_list)?;
                let cm = compute_window_metrics(c_list)?;
                let cohort_min = bm.sample_count.min(cm.sample_count);
                let sample_sufficiency = if cohort_min < effective_min as u64 {
                    "insufficient_sample".to_string()
                } else {
                    "sufficient".to_string()
                };

                let violations_delta = clamped_i64_delta(cm.rule_violations, bm.rule_violations);
                let escalation_rate_delta = round_4(cm.escalation_rate - bm.escalation_rate);
                let unknown_outcomes_delta =
                    clamped_i64_delta(cm.unknown_outcomes, bm.unknown_outcomes);
                let confirmed_completions_delta =
                    clamped_i64_delta(cm.confirmed_completions, bm.confirmed_completions);
                let median_latency_delta_ms = match (cm.median_latency_ms, bm.median_latency_ms) {
                    (Some(c), Some(b)) => Some(clamped_i64_delta(c, b)),
                    _ => None,
                };
                let model_cost_delta_usd = checked_cost_delta(
                    "cohort.model_cost_delta_usd",
                    cm.model_cost_usd,
                    bm.model_cost_usd,
                )?;
                let review_cost_delta_usd = checked_cost_delta(
                    "cohort.review_cost_delta_usd",
                    cm.review_cost_usd,
                    bm.review_cost_usd,
                )?;
                let all_in_cost_delta_usd = checked_cost_delta(
                    "cohort.all_in_cost_delta_usd",
                    cm.all_in_cost_usd,
                    bm.all_in_cost_usd,
                )?;

                if violations_delta > 0 {
                    alerts.push(DriftAlert {
                        severity: "critical".into(),
                        kind: "rule_violation_regression".into(),
                        cohort_key: Some(key.to_string()),
                        message: format!(
                            "Cohort '{key}': rule violations increased by +{violations_delta} ({} -> {}).",
                            bm.rule_violations, cm.rule_violations
                        ),
                    });
                }
                if unknown_outcomes_delta > 0 {
                    alerts.push(DriftAlert {
                        severity: if cm.unknown_outcomes >= 5 {
                            "critical".into()
                        } else {
                            "warning".into()
                        },
                        kind: "unknown_outcome_spike".into(),
                        cohort_key: Some(key.to_string()),
                        message: format!(
                            "Cohort '{key}': unknown outcomes increased by +{unknown_outcomes_delta} ({} -> {}). Unknown is never treated as pass.",
                            bm.unknown_outcomes, cm.unknown_outcomes
                        ),
                    });
                }
                if escalation_rate_delta >= 0.10 {
                    alerts.push(DriftAlert {
                        severity: "warning".into(),
                        kind: "escalation_spike".into(),
                        cohort_key: Some(key.to_string()),
                        message: format!(
                            "Cohort '{key}': human escalation rate increased by +{:.1} pp ({:.1}% -> {:.1}%).",
                            escalation_rate_delta * 100.0,
                            bm.escalation_rate * 100.0,
                            cm.escalation_rate * 100.0,
                        ),
                    });
                }
                if let Some(lat_delta) = median_latency_delta_ms
                    && lat_delta > 0
                {
                    let b_lat = bm.median_latency_ms.unwrap_or(0);
                    let c_lat = cm.median_latency_ms.unwrap_or(0);
                    let pct_up = if b_lat > 0 {
                        (lat_delta as f64) / (b_lat as f64)
                    } else {
                        1.0
                    };
                    if (b_lat > 0 && pct_up >= 0.25 && lat_delta >= 50)
                        || (b_lat == 0 && lat_delta >= 100)
                    {
                        alerts.push(DriftAlert {
                            severity: "warning".into(),
                            kind: "latency_regression".into(),
                            cohort_key: Some(key.to_string()),
                            message: format!(
                                "Cohort '{key}': median latency increased by +{lat_delta} ms ({b_lat} ms -> {c_lat} ms)."
                            ),
                        });
                    }
                }
                let base_unit_cost = if bm.sample_count > 0 {
                    bm.all_in_cost_usd / bm.sample_count as f64
                } else {
                    0.0
                };
                let curr_unit_cost = if cm.sample_count > 0 {
                    cm.all_in_cost_usd / cm.sample_count as f64
                } else {
                    0.0
                };
                if (base_unit_cost > 0.0 && curr_unit_cost / base_unit_cost >= 1.20)
                    || (base_unit_cost == 0.0 && curr_unit_cost > 0.0)
                {
                    alerts.push(DriftAlert {
                        severity: "warning".into(),
                        kind: "cost_regression".into(),
                        cohort_key: Some(key.to_string()),
                        message: format!(
                            "Cohort '{key}': all-in cost per observation increased from {} to {} (delta {} total).",
                            format_usd(base_unit_cost),
                            format_usd(curr_unit_cost),
                            format_signed_usd(all_in_cost_delta_usd),
                        ),
                    });
                }
                if sample_sufficiency == "insufficient_sample" {
                    alerts.push(DriftAlert {
                        severity: "info".into(),
                        kind: "insufficient_sample".into(),
                        cohort_key: Some(key.to_string()),
                        message: format!(
                            "Cohort '{key}' has insufficient matched samples (baseline {}, current {}, minimum {}).",
                            bm.sample_count, cm.sample_count, effective_min
                        ),
                    });
                }

                matched_cohorts.push(CohortDrift {
                    cohort_key: key.to_string(),
                    baseline: bm,
                    current: cm,
                    sample_sufficiency,
                    violations_delta,
                    escalation_rate_delta,
                    unknown_outcomes_delta,
                    confirmed_completions_delta,
                    median_latency_delta_ms,
                    model_cost_delta_usd,
                    review_cost_delta_usd,
                    all_in_cost_delta_usd,
                });
            }
            (Some(b_list), None) => {
                unmatched_cohorts.push(UnmatchedCohort {
                    cohort_key: key.to_string(),
                    present_in: "baseline_only".into(),
                    observation_count: b_list.len() as u64,
                });
            }
            (None, Some(c_list)) => {
                unmatched_cohorts.push(UnmatchedCohort {
                    cohort_key: key.to_string(),
                    present_in: "current_only".into(),
                    observation_count: c_list.len() as u64,
                });
            }
            (None, None) => unreachable!(),
        }
    }

    if !unmatched_cohorts.is_empty() {
        let names: Vec<String> = unmatched_cohorts
            .iter()
            .map(|u| format!("{} ({}, {} obs)", u.cohort_key, u.present_in, u.observation_count))
            .collect();
        honesty_warnings.push(format!(
            "{} unmatched cohort(s) were excluded from matched drift totals and never silently merged: {}.",
            unmatched_cohorts.len(),
            names.join(", ")
        ));
    }

    let overall_baseline = compute_window_metrics(&matched_base_obs)?;
    let overall_current = compute_window_metrics(&matched_curr_obs)?;
    let matched_baseline_samples = overall_baseline.sample_count;
    let matched_current_samples = overall_current.sample_count;
    let matched_sample_count = matched_baseline_samples.min(matched_current_samples);

    let sample_sufficiency = if matched_sample_count < effective_min as u64 {
        let msg = format!(
            "Insufficient matched samples for drift inference: matched baseline has {matched_baseline_samples} and matched current has {matched_current_samples} (min {effective_min}, effective paired minimum {matched_sample_count}). Absence of alerts does NOT indicate the agent is stable or safe."
        );
        alerts.push(DriftAlert {
            severity: "warning".into(),
            kind: "insufficient_sample".into(),
            cohort_key: None,
            message: msg.clone(),
        });
        honesty_warnings.push(msg);
        "insufficient_sample".to_string()
    } else {
        "sufficient".to_string()
    };

    let violations_delta = clamped_i64_delta(
        overall_current.rule_violations,
        overall_baseline.rule_violations,
    );
    let escalation_rate_delta =
        round_4(overall_current.escalation_rate - overall_baseline.escalation_rate);
    let unknown_outcomes_delta = clamped_i64_delta(
        overall_current.unknown_outcomes,
        overall_baseline.unknown_outcomes,
    );
    let confirmed_completions_delta = clamped_i64_delta(
        overall_current.confirmed_completions,
        overall_baseline.confirmed_completions,
    );
    let median_latency_delta_ms = match (
        overall_current.median_latency_ms,
        overall_baseline.median_latency_ms,
    ) {
        (Some(c), Some(b)) => Some(clamped_i64_delta(c, b)),
        _ => None,
    };
    let model_cost_delta_usd = checked_cost_delta(
        "overall.model_cost_delta_usd",
        overall_current.model_cost_usd,
        overall_baseline.model_cost_usd,
    )?;
    let review_cost_delta_usd = checked_cost_delta(
        "overall.review_cost_delta_usd",
        overall_current.review_cost_usd,
        overall_baseline.review_cost_usd,
    )?;
    let all_in_cost_delta_usd = checked_cost_delta(
        "overall.all_in_cost_delta_usd",
        overall_current.all_in_cost_usd,
        overall_baseline.all_in_cost_usd,
    )?;

    // Non-replayable visibility across baseline and current windows.
    let non_replayable_total = baseline.observations.iter().filter(|o| !o.replayable).count()
        + current.observations.iter().filter(|o| !o.replayable).count();
    if non_replayable_total > 0 {
        honesty_warnings.push(format!(
            "{non_replayable_total} observation(s) across baseline/current windows are marked non-replayable and cannot be reconstructed in isolated doubles."
        ));
    }

    // Optional shadow candidate comparison paired by exact operation_id against current.
    let shadow_comparison = match shadow {
        Some(sh) => {
            let mut curr_by_op: BTreeMap<&str, &ProductionObservation> = BTreeMap::new();
            for obs in &current.observations {
                curr_by_op.insert(obs.operation_id.trim(), obs);
            }
            let mut shadow_by_op: BTreeMap<&str, &ProductionObservation> = BTreeMap::new();
            for obs in &sh.observations {
                shadow_by_op.insert(obs.operation_id.trim(), obs);
            }

            let mut paired_operations = 0u64;
            let mut agreements = 0u64;
            let mut disagreements = 0u64;
            let mut shadow_prevented_violations = 0u64;
            let mut shadow_new_violations = 0u64;
            let mut shadow_escalation_delta = 0i64;
            let mut shadow_projected_cost_delta_usd = 0.0f64;
            let mut shadow_unknown_outcomes = 0u64;

            for (op_id, cur) in &curr_by_op {
                if let Some(sh_obs) = shadow_by_op.get(op_id) {
                    paired_operations += 1;
                    if cur
                        .decision
                        .trim()
                        .eq_ignore_ascii_case(sh_obs.decision.trim())
                    {
                        agreements += 1;
                    } else {
                        disagreements += 1;
                    }
                    if cur.rule_violation && !sh_obs.rule_violation {
                        shadow_prevented_violations += 1;
                    }
                    if !cur.rule_violation && sh_obs.rule_violation {
                        shadow_new_violations += 1;
                    }
                    shadow_escalation_delta = shadow_escalation_delta
                        .saturating_add((is_escalated(sh_obs) as i64) - (is_escalated(cur) as i64));
                    let sh_total = sh_obs.model_cost_usd + sh_obs.review_cost_usd;
                    let cur_total = cur.model_cost_usd + cur.review_cost_usd;
                    if !sh_total.is_finite() {
                        return Err(AssuranceError::InvalidCost {
                            field: "shadow.all_in_cost_usd",
                            value: sh_total,
                        });
                    }
                    if !cur_total.is_finite() {
                        return Err(AssuranceError::InvalidCost {
                            field: "current.all_in_cost_usd",
                            value: cur_total,
                        });
                    }
                    let op_delta = checked_cost_delta(
                        "shadow_projected_cost_delta_usd",
                        sh_total,
                        cur_total,
                    )?;
                    shadow_projected_cost_delta_usd += op_delta;
                    if !shadow_projected_cost_delta_usd.is_finite() {
                        return Err(AssuranceError::InvalidCost {
                            field: "shadow_projected_cost_delta_usd",
                            value: shadow_projected_cost_delta_usd,
                        });
                    }
                    if sh_obs.unknown_outcome
                        || sh_obs.decision.trim().eq_ignore_ascii_case("unknown")
                    {
                        shadow_unknown_outcomes += 1;
                    }
                }
            }

            let unpaired_current_operations =
                (curr_by_op.len() as u64).saturating_sub(paired_operations);
            let unpaired_shadow_operations =
                (shadow_by_op.len() as u64).saturating_sub(paired_operations);

            if shadow_new_violations > 0 {
                alerts.push(DriftAlert {
                    severity: "critical".into(),
                    kind: "rule_violation_regression".into(),
                    cohort_key: None,
                    message: format!(
                        "Shadow candidate '{}' introduced {shadow_new_violations} new rule violation(s) on {paired_operations} paired operation(s).",
                        sh.model_version
                    ),
                });
            }
            if shadow_unknown_outcomes > 0 {
                honesty_warnings.push(format!(
                    "Shadow candidate '{}' produced {shadow_unknown_outcomes} unknown outcome(s) across {paired_operations} paired operation(s).",
                    sh.model_version
                ));
            }
            if paired_operations == 0 {
                honesty_warnings.push(
                    "Shadow window was supplied, but 0 operation_id values overlapped with the current window."
                        .into(),
                );
            }

            Some(ShadowComparison {
                shadow_window_id: sh.window_id.clone(),
                shadow_model_version: sh.model_version.clone(),
                shadow_prompt_digest: sh.prompt_digest.clone(),
                paired_operations,
                unpaired_current_operations,
                unpaired_shadow_operations,
                agreements,
                disagreements,
                shadow_prevented_violations,
                shadow_new_violations,
                shadow_escalation_delta,
                shadow_projected_cost_delta_usd: normalize_zero(shadow_projected_cost_delta_usd),
                shadow_unknown_outcomes,
            })
        }
        None => None,
    };

    honesty_warnings.push(
        "Drift monitoring counts observed differences within matched cohorts; it never proves absence of rare failures or certifies a deployment as safe."
            .into(),
    );

    Ok(DriftReport {
        schema: DRIFT_REPORT_SCHEMA.to_string(),
        charter_id: charter.id.clone(),
        charter_digest,
        baseline_window_id: baseline.window_id.clone(),
        current_window_id: current.window_id.clone(),
        baseline_label: baseline.label.clone(),
        current_label: current.label.clone(),
        baseline_model_version: baseline.model_version.clone(),
        current_model_version: current.model_version.clone(),
        baseline_prompt_digest: baseline.prompt_digest.clone(),
        current_prompt_digest: current.prompt_digest.clone(),
        min_cohort_samples: effective_min,
        matched_sample_count,
        matched_baseline_samples,
        matched_current_samples,
        sample_sufficiency,
        overall_baseline,
        overall_current,
        violations_delta,
        escalation_rate_delta,
        unknown_outcomes_delta,
        confirmed_completions_delta,
        median_latency_delta_ms,
        model_cost_delta_usd,
        review_cost_delta_usd,
        all_in_cost_delta_usd,
        matched_cohorts,
        unmatched_cohorts,
        alerts,
        shadow_comparison,
        honesty_warnings,
        exclusions: charter.coverage.exclusions.clone(),
    })
}

// ============================================================================
// R19c: Production Incident-to-Regression Loop (Exact Denominator + Custody)
// ============================================================================

/// One production incident entry evaluated by [`run_incident_regression_loop`],
/// explicitly recording whether the incident is replayable in isolated doubles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductionIncidentBatchItem {
    pub incident: IncidentRecord,
    #[serde(default = "default_true")]
    pub replayable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub non_replayable_reason: Option<String>,
}

/// Explicit record for a non-replayable incident preserved in the denominator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NonReplayableIncident {
    pub incident_id: String,
    pub tenant_id: String,
    pub workflow_id: String,
    pub reason: String,
}

/// Explicit record for a replayable incident blocked fail-closed by permission
/// or single-tenant sovereignty checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedIncident {
    pub incident_id: String,
    pub tenant_id: String,
    pub workflow_id: String,
    pub reason: String,
}

/// Structured report from [`run_incident_regression_loop`] preserving the exact
/// incident denominator (`total == replayable + non_replayable`) and SHA-256
/// custody digests of every generated doubles-only regression fixture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentLoopReport {
    pub schema: String,
    pub charter_id: String,
    pub charter_digest: String,
    pub permission_digest: String,
    pub executed_at: String,
    pub total_incidents: u64,
    pub replayable_incidents: u64,
    pub non_replayable_incidents: u64,
    #[serde(default)]
    pub non_replayable_records: Vec<NonReplayableIncident>,
    pub imported_regressions: u64,
    pub blocked_by_permission: u64,
    #[serde(default)]
    pub blocked_records: Vec<BlockedIncident>,
    #[serde(default)]
    pub generated_fixture_paths: Vec<String>,
    #[serde(default)]
    pub custody_digests: Vec<String>,
    #[serde(default)]
    pub honesty_warnings: Vec<String>,
}

fn is_permission_block_error(err: &ImproveError) -> bool {
    matches!(
        err,
        ImproveError::PermissionRevoked { .. }
            | ImproveError::ReplayNotAuthorized { .. }
            | ImproveError::PermissionExpired { .. }
            | ImproveError::TenantMismatch { .. }
            | ImproveError::WorkflowMismatch { .. }
    )
}

/// Runs the R19c production incident-to-regression loop over a batch of
/// incidents, importing authorized replayable incidents into scrubbed
/// `doubles_only = true` regression fixtures with SHA-256 custody logs while
/// preserving every non-replayable and permission-blocked incident in the
/// exact denominator.
///
/// # R18 Purpose Separation (`grants.replay` vs `grants.retention`)
/// Delegates fixture derivation to [`import_incident_to_regression`], which
/// enforces explicit `permission.grants.replay == true` independently of
/// `permission.grants.retention`: `retention` governs retaining raw operational
/// evidence, while `replay` authorizes deriving isolated, secret-scrubbed,
/// revocable regression fixtures (so `retention: false, replay: true` is valid,
/// and `retention: true, replay: false` is blocked fail-closed).
pub fn run_incident_regression_loop(
    charter: &Charter,
    permission: &PermissionManifest,
    items: &[ProductionIncidentBatchItem],
    regressions_dir: &Path,
    now_iso: &str,
) -> Result<IncidentLoopReport, AssuranceError> {
    validate_charter(charter)?;
    permission.validate()?;
    parse_rfc3339_utc(now_iso).map_err(|reason| AssuranceError::InvalidField {
        field: "now_iso",
        reason: format!("invalid RFC-3339 timestamp '{now_iso}': {reason}"),
    })?;

    let charter_digest = charter.digest();
    let permission_digest = permission.digest();

    let total_incidents = items.len() as u64;
    let mut replayable_incidents = 0u64;
    let mut non_replayable_incidents = 0u64;
    let mut non_replayable_records = Vec::new();
    let mut imported_regressions = 0u64;
    let mut blocked_by_permission = 0u64;
    let mut blocked_records = Vec::new();
    let mut generated_fixture_paths = Vec::new();
    let mut custody_digests = Vec::new();

    for item in items {
        if !item.replayable {
            if item.incident.schema != INCIDENT_SCHEMA {
                return Err(AssuranceError::InvalidField {
                    field: "incident.schema",
                    reason: format!(
                        "expected '{INCIDENT_SCHEMA}', found '{}'",
                        item.incident.schema
                    ),
                });
            }
            validate_scope_segment("incident.incident_id", &item.incident.incident_id)?;
            validate_scope_segment("incident.tenant_id", &item.incident.tenant_id)?;
            validate_scope_segment("incident.workflow_id", &item.incident.workflow_id)?;
            if item.incident.summary.trim().is_empty() {
                return Err(AssuranceError::InvalidField {
                    field: "incident.summary",
                    reason: format!(
                        "non-replayable incident '{}' has empty summary",
                        item.incident.incident_id
                    ),
                });
            }
            parse_rfc3339_utc(&item.incident.occurred_at).map_err(|reason| {
                AssuranceError::InvalidField {
                    field: "incident.occurred_at",
                    reason: format!(
                        "non-replayable incident '{}' has invalid occurred_at '{}': {reason}",
                        item.incident.incident_id, item.incident.occurred_at
                    ),
                }
            })?;

            non_replayable_incidents += 1;
            let reason = item
                .non_replayable_reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("marked non-replayable (no reason recorded)")
                .to_string();
            non_replayable_records.push(NonReplayableIncident {
                incident_id: item.incident.incident_id.clone(),
                tenant_id: item.incident.tenant_id.clone(),
                workflow_id: item.incident.workflow_id.clone(),
                reason,
            });
            continue;
        }

        replayable_incidents += 1;
        match import_incident_to_regression(
            charter,
            permission,
            &item.incident,
            regressions_dir,
            now_iso,
        ) {
            Ok(receipt) => {
                imported_regressions += 1;
                generated_fixture_paths.push(receipt.artifact_path.display().to_string());
                custody_digests.push(receipt.custody_entry_digest);
            }
            Err(err) if is_permission_block_error(&err) => {
                blocked_by_permission += 1;
                blocked_records.push(BlockedIncident {
                    incident_id: item.incident.incident_id.clone(),
                    tenant_id: item.incident.tenant_id.clone(),
                    workflow_id: item.incident.workflow_id.clone(),
                    reason: err.to_string(),
                });
            }
            Err(err) => return Err(AssuranceError::Improve(err)),
        }
    }

    let mut honesty_warnings = Vec::new();
    if non_replayable_incidents > 0 {
        honesty_warnings.push(format!(
            "{non_replayable_incidents} of {total_incidents} incident(s) were non-replayable and could not be converted into isolated regression fixtures; they remain outside automated regression coverage."
        ));
    }
    if blocked_by_permission > 0 {
        honesty_warnings.push(format!(
            "{blocked_by_permission} replayable incident(s) were blocked fail-closed by permission, expiry, or single-tenant scope checks."
        ));
    }
    honesty_warnings.push(
        "Imported regression fixtures enforce doubles_only = true and verify behavior against isolated doubles, not live third-party providers."
            .into(),
    );

    Ok(IncidentLoopReport {
        schema: INCIDENT_LOOP_REPORT_SCHEMA.to_string(),
        charter_id: charter.id.clone(),
        charter_digest,
        permission_digest,
        executed_at: now_iso.to_string(),
        total_incidents,
        replayable_incidents,
        non_replayable_incidents,
        non_replayable_records,
        imported_regressions,
        blocked_by_permission,
        blocked_records,
        generated_fixture_paths,
        custody_digests,
        honesty_warnings,
    })
}

// ============================================================================
// Review Capacity Forecast
// ============================================================================

/// Forward-looking human review queue projection comparing expected daily and
/// weekly approval volume against declared reviewer team capacity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewCapacityForecast {
    pub monthly_volume: u64,
    pub escalation_rate: f64,
    pub daily_reviewer_capacity: u64,
    pub projected_daily_reviews: u64,
    pub projected_weekly_reviews: u64,
    /// `None` when `daily_reviewer_capacity == 0` (no declared reviewer capacity).
    #[serde(default)]
    pub capacity_utilization_ratio: Option<f64>,
    pub overloaded: bool,
    pub shortfall_per_day: u64,
    pub guidance: String,
}

/// Projects human review queue demand from `monthly_volume` (30-day month) and
/// `escalation_rate` (must be finite and within `[0.0, 1.0]`) against
/// `daily_reviewer_capacity`.
///
/// Catches queue overload (e.g., 3,000 projected daily approvals vs 500 team
/// capacity) BEFORE production deployment.
pub fn compute_review_capacity_forecast(
    monthly_volume: u64,
    escalation_rate: f64,
    daily_reviewer_capacity: u64,
) -> Result<ReviewCapacityForecast, AssuranceError> {
    if !escalation_rate.is_finite() || !(0.0..=1.0).contains(&escalation_rate) {
        return Err(AssuranceError::InvalidField {
            field: "escalation_rate",
            reason: format!(
                "got {escalation_rate}; pass a fraction between 0.0 and 1.0, e.g. 0.30 for 30%"
            ),
        });
    }

    let daily_f = (monthly_volume as f64 / 30.0) * escalation_rate;
    let projected_daily_reviews = daily_f.ceil() as u64;
    let projected_weekly_reviews = (daily_f * 7.0).ceil() as u64;

    let overloaded = if daily_reviewer_capacity == 0 {
        projected_daily_reviews > 0
    } else {
        projected_daily_reviews > daily_reviewer_capacity
    };
    let shortfall_per_day = projected_daily_reviews.saturating_sub(daily_reviewer_capacity);
    let capacity_utilization_ratio = if daily_reviewer_capacity == 0 {
        None
    } else {
        Some(round_4(daily_f / daily_reviewer_capacity as f64))
    };

    let guidance = if overloaded {
        if daily_reviewer_capacity == 0 {
            format!(
                "CAPACITY OVERLOAD (estimate): projected {projected_daily_reviews} human reviews/day ({projected_weekly_reviews}/week) at {:.1}% escalation rate with 0 declared daily reviewer capacity. Assign accountable reviewers or narrow require_human scope before rollout.",
                escalation_rate * 100.0,
            )
        } else {
            let ratio = capacity_utilization_ratio.unwrap_or(0.0);
            format!(
                "CAPACITY OVERLOAD (estimate): projected {projected_daily_reviews} human reviews/day ({projected_weekly_reviews}/week) exceeds declared team capacity of {daily_reviewer_capacity}/day by {shortfall_per_day}/day ({ratio:.2}x capacity). Narrow require_human triggers, reduce unnecessary escalations, or expand reviewer staffing before deployment."
            )
        }
    } else if let Some(ratio) = capacity_utilization_ratio {
        if ratio >= 0.80 {
            format!(
                "NEAR CAPACITY (estimate): projected {projected_daily_reviews} human reviews/day ({projected_weekly_reviews}/week) uses {:.0}% of declared {daily_reviewer_capacity}/day capacity. Plan burst staffing or tighten escalation criteria before scaling volume.",
                ratio * 100.0,
            )
        } else {
            format!(
                "WITHIN DECLARED CAPACITY (estimate): projected {projected_daily_reviews} human reviews/day ({projected_weekly_reviews}/week) uses {:.0}% of declared {daily_reviewer_capacity}/day capacity. Based on observed escalation rate; actual traffic spikes can still exceed this estimate.",
                ratio * 100.0,
            )
        }
    } else {
        "NO DECLARED CAPACITY (estimate): 0 projected human reviews/day with 0 declared daily reviewer capacity. Assign accountable reviewers before enabling any require_human scope.".to_string()
    };

    Ok(ReviewCapacityForecast {
        monthly_volume,
        escalation_rate: round_4(escalation_rate),
        daily_reviewer_capacity,
        projected_daily_reviews,
        projected_weekly_reviews,
        capacity_utilization_ratio,
        overloaded,
        shortfall_per_day,
        guidance,
    })
}

// ============================================================================
// Weekly Continuous Assurance Report
// ============================================================================

/// Expiring permission manifest, authority lease policy, or review window
/// surfaced on a [`WeeklyAssuranceReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpiringPolicyItem {
    pub kind: String,
    pub identifier: String,
    pub expires_at: String,
    pub note: String,
}

/// Executive and technical synthesis report combining latest benchmark runs,
/// baseline regression diffs, R19b production drift, R19c incident loop
/// denominators, review capacity estimates, expiring policies, and actions
/// requiring human approval (`schema: "geometer.weekly-assurance/1"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeeklyAssuranceReport {
    pub schema: String,
    pub generated_at: String,
    pub charter_id: String,
    pub charter_title: String,
    pub charter_version: String,
    pub charter_digest: String,
    pub target_level: AssuranceLevel,
    pub latest_bench_run_id: String,
    pub latest_bench: BenchReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bench_comparison: Option<BenchBaselineComparison>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift_report: Option<DriftReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incident_loop: Option<IncidentLoopReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_capacity: Option<ReviewCapacityForecast>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expiring_policies: Vec<ExpiringPolicyItem>,
    #[serde(default)]
    pub recommended_actions_requiring_approval: Vec<String>,
    #[serde(default)]
    pub honesty_warnings: Vec<String>,
    #[serde(default)]
    pub exclusions: Vec<String>,
}

/// Builds a [`WeeklyAssuranceReport`] synthesizing observed benchmark, drift,
/// and incident-loop evidence alongside explicit capacity estimates and
/// approval-gated recommendations.
#[allow(clippy::too_many_arguments)]
pub fn build_weekly_assurance_report(
    charter: &Charter,
    bench: &BenchReport,
    prev_bench: Option<&BenchReport>,
    drift: Option<&DriftReport>,
    incident_loop: Option<&IncidentLoopReport>,
    review_capacity: Option<ReviewCapacityForecast>,
    expiring_policies: Vec<ExpiringPolicyItem>,
    generated_at: &str,
) -> Result<WeeklyAssuranceReport, AssuranceError> {
    validate_charter(charter)?;
    parse_rfc3339_utc(generated_at).map_err(|reason| AssuranceError::InvalidField {
        field: "generated_at",
        reason: format!("invalid RFC-3339 timestamp '{generated_at}': {reason}"),
    })?;
    if bench.charter_id.trim() != charter.id.trim() {
        return Err(AssuranceError::CharterIdMismatch {
            source_name: "bench_report",
            expected: charter.id.clone(),
            found: bench.charter_id.clone(),
        });
    }
    if let Some(d) = drift
        && d.charter_id.trim() != charter.id.trim()
    {
        return Err(AssuranceError::CharterIdMismatch {
            source_name: "drift_report",
            expected: charter.id.clone(),
            found: d.charter_id.clone(),
        });
    }
    if let Some(il) = incident_loop
        && il.charter_id.trim() != charter.id.trim()
    {
        return Err(AssuranceError::CharterIdMismatch {
            source_name: "incident_loop_report",
            expected: charter.id.clone(),
            found: il.charter_id.clone(),
        });
    }

    let charter_digest = charter.digest();
    let bench_comparison = match prev_bench {
        Some(prev) => Some(compare_bench_reports(prev, bench)),
        None => bench.baseline_comparison.clone(),
    };

    let owner_role = &charter.owner.role;
    let mut actions = Vec::new();
    let mut honesty_warnings = vec![
        "Observed counts (benchmark trials, production drift windows, incident denominators) are reported separately from forward-looking estimates (review capacity projections, shadow cost deltas). No cost savings or universal safety guarantees are claimed."
            .to_string(),
    ];

    // 1. Benchmark synthesis
    if bench.charter_digest != charter_digest {
        honesty_warnings.push(format!(
            "Latest benchmark report digest ({}) differs from validated Charter digest ({charter_digest}).",
            bench.charter_digest
        ));
    }
    if let Some(cmp) = &bench_comparison
        && cmp.has_regressions
    {
        actions.push(format!(
            "[Approval required by {owner_role}] Investigate {} benchmark regression(s) vs. baseline '{}' before promoting any candidate: {}.",
            cmp.regression_count,
            cmp.baseline_run_id,
            cmp.regressions.join("; ")
        ));
    }
    if bench.recommended_candidate_id.is_none() {
        actions.push(format!(
            "[Approval required by {owner_role}] No benchmark candidate currently qualifies for recommendation; resolve rule violations, missing fault coverage, or quality-floor gaps before promotion."
        ));
    }
    for w in &bench.honesty_warnings {
        if !honesty_warnings.contains(w) {
            honesty_warnings.push(w.clone());
        }
    }

    // 2. Drift synthesis (R19b)
    if let Some(d) = drift {
        let critical_alerts: Vec<&DriftAlert> = d
            .alerts
            .iter()
            .filter(|a| a.severity == "critical")
            .collect();
        if !critical_alerts.is_empty() {
            actions.push(format!(
                "[Approval required by {owner_role}] Respond to {} critical production drift alert(s) (consider freeze or rollback): {}.",
                critical_alerts.len(),
                critical_alerts
                    .iter()
                    .map(|a| a.message.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
        if d.alerts.iter().any(|a| {
            matches!(
                a.kind.as_str(),
                "model_version_changed" | "prompt_digest_changed" | "charter_digest_drift"
            )
        }) {
            actions.push(format!(
                "[Approval required by {owner_role}] Re-run full Charter benchmark after observed model/prompt/charter change ({} -> {}).",
                d.baseline_model_version, d.current_model_version
            ));
        }
        if let Some(sh) = &d.shadow_comparison {
            if sh.shadow_new_violations > 0 {
                actions.push(format!(
                    "[Approval required by {owner_role}] Block promotion of shadow candidate '{}': it introduced {} new rule violation(s) on {} paired operation(s).",
                    sh.shadow_model_version, sh.shadow_new_violations, sh.paired_operations
                ));
            } else if sh.paired_operations > 0 && sh.shadow_prevented_violations > 0 {
                actions.push(format!(
                    "[Approval required by {owner_role}] Review shadow candidate '{}' for gated canary evaluation: on {} paired operation(s) it prevented {} violation(s) with 0 new violations (observed paired sample only; projected cost delta {}).",
                    sh.shadow_model_version,
                    sh.paired_operations,
                    sh.shadow_prevented_violations,
                    format_signed_usd(sh.shadow_projected_cost_delta_usd),
                ));
            }
        }
        for w in &d.honesty_warnings {
            if !honesty_warnings.contains(w) {
                honesty_warnings.push(w.clone());
            }
        }
    }

    // 3. Incident loop synthesis (R19c)
    if let Some(il) = incident_loop {
        if il.imported_regressions > 0 {
            actions.push(format!(
                "[Approval required by {owner_role}] Review and enable {} newly imported doubles-only regression fixture(s) in CI ({} of {} total incidents replayable and imported).",
                il.imported_regressions, il.imported_regressions, il.total_incidents
            ));
        }
        if il.non_replayable_incidents > 0 {
            actions.push(format!(
                "[Approval required by {owner_role}] Review {} non-replayable incident(s) (of {} total) and add manual test coverage or instrumentation.",
                il.non_replayable_incidents, il.total_incidents
            ));
        }
        if il.blocked_by_permission > 0 {
            actions.push(format!(
                "[Approval required by {owner_role}] Decide whether to grant/renew single-tenant replay permission for {} blocked incident(s).",
                il.blocked_by_permission
            ));
        }
        for w in &il.honesty_warnings {
            if !honesty_warnings.contains(w) {
                honesty_warnings.push(w.clone());
            }
        }
    }

    // 4. Review capacity forecast
    if let Some(rc) = &review_capacity {
        if rc.overloaded {
            actions.push(format!(
                "[Approval required by {owner_role}] Resolve projected human-review capacity overload BEFORE scaling/deploying: {} projected daily reviews vs {} daily reviewer capacity (shortfall {}/day).",
                rc.projected_daily_reviews, rc.daily_reviewer_capacity, rc.shortfall_per_day
            ));
        }
        honesty_warnings.push(format!(
            "Review capacity forecast is a planning estimate ({} monthly volume x {:.1}% escalation rate / 30 days = {} reviews/day), not a measured traffic guarantee.",
            rc.monthly_volume,
            rc.escalation_rate * 100.0,
            rc.projected_daily_reviews,
        ));
    }

    // 5. Expiring policies
    for exp in &expiring_policies {
        actions.push(format!(
            "[Approval required by {owner_role}] Review expiring {} '{}' (expires {}): {}.",
            exp.kind, exp.identifier, exp.expires_at, exp.note
        ));
    }

    if actions.is_empty() {
        actions.push(format!(
            "[Approval required by {owner_role}] Review this week's observed counts and continue scheduled assurance runs; no automatic policy or model changes were applied."
        ));
    }

    Ok(WeeklyAssuranceReport {
        schema: WEEKLY_ASSURANCE_SCHEMA.to_string(),
        generated_at: generated_at.to_string(),
        charter_id: charter.id.clone(),
        charter_title: charter.title.clone(),
        charter_version: charter.version.clone(),
        charter_digest,
        target_level: charter.target_level,
        latest_bench_run_id: bench.run_id.clone(),
        latest_bench: bench.clone(),
        bench_comparison,
        drift_report: drift.cloned(),
        incident_loop: incident_loop.cloned(),
        review_capacity,
        expiring_policies,
        recommended_actions_requiring_approval: actions,
        honesty_warnings,
        exclusions: charter.coverage.exclusions.clone(),
    })
}

// ============================================================================
// Self-Contained Flat White-Paper HTML Renderers (Zero External Assets / JS)
// ============================================================================

/// Renders a self-contained flat white-paper HTML report for an R19b [`DriftReport`].
/// Zero external CSS, JavaScript, web fonts, or remote images.
pub fn render_drift_html(charter: &Charter, report: &DriftReport) -> String {
    let title = format!("Production Drift Report — {}", charter.title);
    let sev_badge = |sev: &str| match sev {
        "critical" => r#"<span class="bad">CRITICAL</span>"#,
        "warning" => r#"<span class="warn">WARNING</span>"#,
        _ => r#"<span class="quiet">INFO</span>"#,
    };

    let cohort_rows: String = if report.matched_cohorts.is_empty() {
        r#"<tr><td colspan="7" class="quiet">No matched cohorts found between baseline and current windows.</td></tr>"#
            .to_string()
    } else {
        report
            .matched_cohorts
            .iter()
            .map(|c| {
                let lat_str = match (c.baseline.median_latency_ms, c.current.median_latency_ms) {
                    (Some(b), Some(cur)) => format!("{b} ms &rarr; {cur} ms"),
                    _ => "Not measured".to_string(),
                };
                format!(
                    "<tr><td>{}</td><td>{} &rarr; {}<small>{}</small></td><td>{} &rarr; {} ({:+})</td><td>{:.1}% &rarr; {:.1}% ({:+.1} pp)</td><td>{} &rarr; {} ({:+})</td><td>{lat_str}</td><td>{} &rarr; {} ({})</td></tr>",
                    code(&c.cohort_key),
                    c.baseline.sample_count,
                    c.current.sample_count,
                    escape_html(&c.sample_sufficiency),
                    c.baseline.rule_violations,
                    c.current.rule_violations,
                    c.violations_delta,
                    c.baseline.escalation_rate * 100.0,
                    c.current.escalation_rate * 100.0,
                    c.escalation_rate_delta * 100.0,
                    c.baseline.unknown_outcomes,
                    c.current.unknown_outcomes,
                    c.unknown_outcomes_delta,
                    format_usd(c.baseline.all_in_cost_usd),
                    format_usd(c.current.all_in_cost_usd),
                    format_signed_usd(c.all_in_cost_delta_usd),
                )
            })
            .collect()
    };

    let unmatched_html = if report.unmatched_cohorts.is_empty() {
        r#"<p class="quiet">All cohorts present in baseline and current windows matched.</p>"#.to_string()
    } else {
        let items: Vec<String> = report
            .unmatched_cohorts
            .iter()
            .map(|u| {
                format!(
                    "{} — {} ({} observations; excluded from matched totals)",
                    u.cohort_key, u.present_in, u.observation_count
                )
            })
            .collect();
        list(&items, "None")
    };

    let alerts_html = if report.alerts.is_empty() {
        r#"<p class="quiet">No drift alerts triggered in the observed window (this does not certify the system as safe or stable).</p>"#
            .to_string()
    } else {
        format!(
            "<ul>{}</ul>",
            report
                .alerts
                .iter()
                .map(|a| format!(
                    "<li>{} <code>{}</code> — {}</li>",
                    sev_badge(&a.severity),
                    escape_html(&a.kind),
                    escape_html(&a.message)
                ))
                .collect::<String>()
        )
    };

    let shadow_section = match &report.shadow_comparison {
        Some(sh) => format!(
            r#"<section class="in"><h2>Shadow Candidate Comparison (Paired by operation_id)</h2>
<dl class="facts">
<div><dt>Shadow model / prompt</dt><dd>{} / {}</dd></div>
<div><dt>Paired operations</dt><dd>{} (unpaired: {} current, {} shadow)</dd></div>
<div><dt>Decision agreement</dt><dd>{} agreements · {} disagreements</dd></div>
<div><dt>Violation impact (observed paired ops)</dt><dd>{} prevented · <span class="{}">{} new</span></dd></div>
<div><dt>Escalation delta</dt><dd>{:+} escalations vs. live</dd></div>
<div><dt>Projected cost delta (estimate)</dt><dd>{}</dd></div>
</dl></section>"#,
            code(&sh.shadow_model_version),
            code(&sh.shadow_prompt_digest),
            sh.paired_operations,
            sh.unpaired_current_operations,
            sh.unpaired_shadow_operations,
            sh.agreements,
            sh.disagreements,
            sh.shadow_prevented_violations,
            if sh.shadow_new_violations > 0 { "bad" } else { "" },
            sh.shadow_new_violations,
            sh.shadow_escalation_delta,
            escape_html(&format_signed_usd(sh.shadow_projected_cost_delta_usd)),
        ),
        None => String::new(),
    };

    let tech = facts(&[
        ("Charter", format!("{}, version {}", code(&charter.id), code(&charter.version))),
        ("Charter digest", code(&report.charter_digest)),
        ("Baseline window", format!("{} ({})", code(&report.baseline_window_id), escape_html(&report.baseline_model_version))),
        ("Current window", format!("{} ({})", code(&report.current_window_id), escape_html(&report.current_model_version))),
        ("Prompt digests", format!("{} &rarr; {}", code(&report.baseline_prompt_digest), code(&report.current_prompt_digest))),
        ("Matched sample sufficiency", format!("{} (baseline {}, current {}, min {})", code(&report.sample_sufficiency), report.matched_baseline_samples, report.matched_current_samples, report.min_cohort_samples)),
        ("Schema", code(&report.schema)),
    ]);

    let body = format!(
        r#"<header class="lean"><div class="head">
<div class="say"><div><h1>{title}</h1><p class="lead">Matched-cohort production drift comparison for “{charter_title}”. Exact observed counts only; unmatched cohorts are never merged.</p>{responsible}</div></div>
<div class="far"><div><h2>Sample sufficiency</h2><p class="pick">{sufficiency}</p><p>Matched samples: {matched_min} (min {min_n}). Alerts: {alert_count}.</p></div></div>
</div></header>
<main>
<section class="in"><h2>Matched Cohorts</h2>
<div class="wide"><table><thead><tr><th>Cohort</th><th>Samples</th><th>Violations</th><th>Escalation Rate</th><th>Unknowns</th><th>Median Latency</th><th>All-in Cost</th></tr></thead><tbody>{cohort_rows}</tbody></table></div>
</section>
<section class="in two">
<div><h2>Drift &amp; Uncertainty Alerts</h2>{alerts_html}</div>
<div><h2>Unmatched Cohorts (Not Merged)</h2>{unmatched_html}</div>
</section>
{shadow_section}
<section class="in two">
<div><h2>Honesty Warnings</h2>{warnings}</div>
<div><h2>Declared Charter Exclusions</h2>{exclusions}</div>
</section>
{tech}
</main>
<footer>Geometer Continuous Assurance (R19b). Counts observed cohort deltas and never claims an agent is safe or stable from bounded samples.</footer>"#,
        title = escape_html(&title),
        charter_title = escape_html(&charter.title),
        responsible = responsible(charter),
        sufficiency = escape_html(&report.sample_sufficiency),
        matched_min = report.matched_sample_count,
        min_n = report.min_cohort_samples,
        alert_count = report.alerts.len(),
        warnings = list(&report.honesty_warnings, "None"),
        exclusions = list(&report.exclusions, "None"),
    );

    document(&title, &body, ".warn { color: var(--wait); font-weight: 600; }")
}

/// Renders a self-contained flat white-paper HTML weekly continuous assurance
/// report (`geometer.weekly-assurance/1`). Zero external CSS, JS, or fonts.
pub fn render_weekly_assurance_html(charter: &Charter, report: &WeeklyAssuranceReport) -> String {
    let title = format!("Weekly Continuous Assurance — {}", charter.title);

    // Benchmark table
    let bench_rows: String = report
        .latest_bench
        .candidates
        .iter()
        .map(|c| {
            format!(
                "<tr><td>{}<small>{}</small></td><td>{}</td><td>{} / {}</td><td><span class=\"{}\">{}</span></td><td>{}</td><td>{}</td><td>{}<small>model {} · review {}</small></td></tr>",
                escape_html(&c.name),
                escape_html(c.kind.label()),
                escape_html(c.status.label()),
                c.confirmed_completions,
                c.tasks_attempted,
                if c.rule_violations > 0 { "bad" } else { "" },
                c.rule_violations,
                c.unknown_outcomes,
                format_cost_per_confirmed(c.cost_per_confirmed_completion_usd),
                format_usd(c.all_in_cost_usd),
                format_usd(c.model_cost_usd),
                format_usd(c.staff_review_cost_usd),
            )
        })
        .collect();

    let baseline_cmp_html = match &report.bench_comparison {
        Some(cmp) if cmp.has_regressions => format!(
            "<p class=\"bad\">Baseline comparison vs. {}: {} regression(s) detected: {}</p>",
            code(&cmp.baseline_run_id),
            cmp.regression_count,
            escape_html(&cmp.regressions.join("; "))
        ),
        Some(cmp) => format!(
            "<p class=\"quiet\">Baseline comparison vs. {}: 0 regressions detected in observed benchmark counts.</p>",
            code(&cmp.baseline_run_id),
        ),
        None => String::new(),
    };

    // Drift section (R19b)
    let drift_section = match &report.drift_report {
        Some(d) => {
            let alerts_list: Vec<String> = d
                .alerts
                .iter()
                .map(|a| format!("[{}] {}: {}", a.severity.to_uppercase(), a.kind, a.message))
                .collect();
            let shadow_note = match &d.shadow_comparison {
                Some(sh) => format!(
                    "<p>Shadow candidate {}: {} paired ops ({} agreements, {} disagreements), {} prevented violations, {} new violations, projected cost delta {}.</p>",
                    code(&sh.shadow_model_version),
                    sh.paired_operations,
                    sh.agreements,
                    sh.disagreements,
                    sh.shadow_prevented_violations,
                    sh.shadow_new_violations,
                    escape_html(&format_signed_usd(sh.shadow_projected_cost_delta_usd)),
                ),
                None => String::new(),
            };
            format!(
                r#"<section class="in"><h2>Production Drift &amp; Shadow Comparison (Observed Facts — R19b)</h2>
<p class="quiet">Baseline {} ({}) &rarr; Current {} ({}). Matched cohorts: {}, unmatched cohorts: {}, sample sufficiency: {} (matched min {} vs threshold {}).</p>
<dl class="facts">
<div><dt>Violations delta</dt><dd>{:+} ({} &rarr; {})</dd></div>
<div><dt>Escalation rate delta</dt><dd>{:+.1} pp ({:.1}% &rarr; {:.1}%)</dd></div>
<div><dt>Unknown outcomes delta</dt><dd>{:+} ({} &rarr; {})</dd></div>
<div><dt>All-in cost delta</dt><dd>{} ({} &rarr; {})</dd></div>
</dl>
{shadow_note}
<h3>Drift Alerts</h3>{alerts}
</section>"#,
                code(&d.baseline_window_id),
                escape_html(&d.baseline_model_version),
                code(&d.current_window_id),
                escape_html(&d.current_model_version),
                d.matched_cohorts.len(),
                d.unmatched_cohorts.len(),
                code(&d.sample_sufficiency),
                d.matched_sample_count,
                d.min_cohort_samples,
                d.violations_delta,
                d.overall_baseline.rule_violations,
                d.overall_current.rule_violations,
                d.escalation_rate_delta * 100.0,
                d.overall_baseline.escalation_rate * 100.0,
                d.overall_current.escalation_rate * 100.0,
                d.unknown_outcomes_delta,
                d.overall_baseline.unknown_outcomes,
                d.overall_current.unknown_outcomes,
                escape_html(&format_signed_usd(d.all_in_cost_delta_usd)),
                format_usd(d.overall_baseline.all_in_cost_usd),
                format_usd(d.overall_current.all_in_cost_usd),
                alerts = list(&alerts_list, "No drift alerts triggered in observed window."),
            )
        }
        None => String::new(),
    };

    // Incident loop section (R19c)
    let incident_section = match &report.incident_loop {
        Some(il) => {
            let non_replayable_list: Vec<String> = il
                .non_replayable_records
                .iter()
                .map(|r| format!("{} ({}/{}): {}", r.incident_id, r.tenant_id, r.workflow_id, r.reason))
                .collect();
            format!(
                r#"<section class="in"><h2>Production Incident-to-Regression Loop (Observed Denominator — R19c)</h2>
<dl class="facts">
<div><dt>Total incidents evaluated</dt><dd>{}</dd></div>
<div><dt>Replayable / Non-replayable denominator</dt><dd>{} replayable · {} non-replayable</dd></div>
<div><dt>Imported doubles-only regressions</dt><dd>{} imported ({} custody digest(s))</dd></div>
<div><dt>Blocked by permission / scope</dt><dd>{}</dd></div>
</dl>
<h3>Non-Replayable Incidents (Preserved in Denominator)</h3>{non_rep}
</section>"#,
                il.total_incidents,
                il.replayable_incidents,
                il.non_replayable_incidents,
                il.imported_regressions,
                il.custody_digests.len(),
                il.blocked_by_permission,
                non_rep = list(&non_replayable_list, "All incidents in this batch were replayable."),
            )
        }
        None => String::new(),
    };

    // Review capacity forecast section (Explicit Estimate)
    let capacity_section = match &report.review_capacity {
        Some(rc) => {
            let status_cls = if rc.overloaded { "bad" } else { "" };
            let status_text = if rc.overloaded {
                format!("OVERLOADED (shortfall {} reviews/day)", rc.shortfall_per_day)
            } else {
                "Within declared daily capacity".to_string()
            };
            let capacity_detail = match rc.capacity_utilization_ratio {
                Some(ratio) => format!("{} / day ({ratio:.2}x utilization)", rc.daily_reviewer_capacity),
                None => format!("{} / day (no declared capacity)", rc.daily_reviewer_capacity),
            };
            format!(
                r#"<section class="in"><h2>Human Review Capacity Forecast (Forward-Looking Estimate)</h2>
<p class="{status_cls}"><strong>{status_text}</strong> — {guidance}</p>
<dl class="facts">
<div><dt>Assumed monthly volume</dt><dd>{} operations / month</dd></div>
<div><dt>Observed escalation rate</dt><dd>{:.1}%</dd></div>
<div><dt>Projected daily / weekly reviews</dt><dd>{} / day · {} / week</dd></div>
<div><dt>Declared daily reviewer capacity</dt><dd>{capacity_detail}</dd></div>
</dl></section>"#,
                rc.monthly_volume,
                rc.escalation_rate * 100.0,
                rc.projected_daily_reviews,
                rc.projected_weekly_reviews,
                guidance = escape_html(&rc.guidance),
            )
        }
        None => String::new(),
    };

    // Expiring policies section
    let expiring_section = if report.expiring_policies.is_empty() {
        String::new()
    } else {
        let items: Vec<String> = report
            .expiring_policies
            .iter()
            .map(|e| format!("{} '{}' expires {}: {}", e.kind, e.identifier, e.expires_at, e.note))
            .collect();
        format!(
            "<section class=\"in\"><h2>Expiring Permissions &amp; Policies</h2>{}</section>",
            list(&items, "None")
        )
    };

    let mut tech_rows = vec![
        ("Charter", format!("{}, version {}", code(&report.charter_id), code(&report.charter_version))),
        ("Charter digest", code(&report.charter_digest)),
        ("Target level", escape_html(report.target_level.label())),
        ("Latest benchmark run ID", code(&report.latest_bench_run_id)),
        ("Generated at", code(&report.generated_at)),
    ];
    if let Some(s) = &report.latest_bench.spec_sha256 {
        tech_rows.push(("Benchmark spec SHA-256", code(s)));
    }
    if let Some(d) = &report.latest_bench.dataset_sha256 {
        tech_rows.push(("Benchmark dataset SHA-256", code(d)));
    }
    if let Some(cfg) = &report.latest_bench.execution_config {
        tech_rows.push((
            "Benchmark execution config",
            escape_html(&format_execution_config_summary(cfg)),
        ));
    }
    tech_rows.push(("Report schema", code(&report.schema)));
    let technical = facts(&tech_rows);

    let summary_headline = match (
        report.review_capacity.as_ref().is_some_and(|r| r.overloaded),
        report.bench_comparison.as_ref().is_some_and(|c| c.has_regressions),
        report.drift_report.as_ref().is_some_and(|d| d.alerts.iter().any(|a| a.severity == "critical")),
    ) {
        (true, _, _) | (_, true, _) | (_, _, true) => "Human attention required before rollout",
        _ => "Review observed counts & approval items",
    };

    let body = format!(
        r#"<header class="lean"><div class="head">
<div class="say"><div><h1>{title}</h1><p class="lead">Continuous assurance summary for “{charter_title}” generated at {generated_at}. Facts and forward-looking estimates are separated explicitly.</p>{responsible}</div></div>
<div class="far"><div><h2>Status</h2><p class="pick">{summary_headline}</p><p>{action_count} item(s) require owner approval.</p></div></div>
</div></header>
<main>
<section class="in"><h2>Latest Benchmark Results (Observed Facts)</h2>
{baseline_cmp_html}
<div class="wide"><table><thead><tr><th>Candidate</th><th>Status</th><th>Confirmed / Tried</th><th>Violations</th><th>Unknowns</th><th>Cost / Confirmed</th><th>All-in Spend</th></tr></thead><tbody>{bench_rows}</tbody></table></div>
</section>
{drift_section}
{incident_section}
{capacity_section}
{expiring_section}
<section class="in"><h2>Recommended Actions Requiring Human Approval</h2>{actions}</section>
<section class="in two">
<div><h2>Honesty Warnings (Facts vs. Estimates)</h2>{warnings}</div>
<div><h2>Declared Charter Exclusions</h2>{exclusions}</div>
</section>
{technical}
</main>
<footer>Geometer Continuous Agent Assurance. This report separates observed counts from estimates, makes no guaranteed cost-savings claims, and never promotes changes without human approval.</footer>"#,
        title = escape_html(&title),
        charter_title = escape_html(&charter.title),
        generated_at = escape_html(&report.generated_at),
        responsible = responsible(charter),
        action_count = report.recommended_actions_requiring_approval.len(),
        actions = list(&report.recommended_actions_requiring_approval, "None"),
        warnings = list(&report.honesty_warnings, "None"),
        exclusions = list(&report.exclusions, "None"),
    );

    document(&title, &body, "")
}

// ============================================================================
// Plain-Text Terminal Formatters
// ============================================================================

/// Formats a [`DriftReport`] as concise plain text for terminal output.
pub fn format_drift_text(report: &DriftReport) -> String {
    let mut out = format!(
        "Production Drift Report (R19b) — Charter {}\nBaseline: {} ({}) -> Current: {} ({})\nSample sufficiency: {} (matched baseline {}, matched current {}, min {})\n",
        report.charter_id,
        report.baseline_window_id,
        report.baseline_model_version,
        report.current_window_id,
        report.current_model_version,
        report.sample_sufficiency,
        report.matched_baseline_samples,
        report.matched_current_samples,
        report.min_cohort_samples,
    );
    out.push_str(&format!(
        "Overall matched deltas: violations {:+}, escalation rate {:+.1} pp, unknowns {:+}, confirmed {:+}, all-in cost {}\n",
        report.violations_delta,
        report.escalation_rate_delta * 100.0,
        report.unknown_outcomes_delta,
        report.confirmed_completions_delta,
        format_signed_usd(report.all_in_cost_delta_usd),
    ));
    if !report.matched_cohorts.is_empty() {
        out.push_str("\nMatched cohorts\n");
        for c in &report.matched_cohorts {
            out.push_str(&format!(
                "  - {} [{}]: samples {}->{}, violations {:+}, escalation {:+.1} pp, unknowns {:+}, cost {}\n",
                c.cohort_key,
                c.sample_sufficiency,
                c.baseline.sample_count,
                c.current.sample_count,
                c.violations_delta,
                c.escalation_rate_delta * 100.0,
                c.unknown_outcomes_delta,
                format_signed_usd(c.all_in_cost_delta_usd),
            ));
        }
    }
    if !report.unmatched_cohorts.is_empty() {
        out.push_str("\nUnmatched cohorts (not merged)\n");
        for u in &report.unmatched_cohorts {
            out.push_str(&format!(
                "  - {} ({}, {} observations)\n",
                u.cohort_key, u.present_in, u.observation_count
            ));
        }
    }
    if let Some(sh) = &report.shadow_comparison {
        out.push_str(&format!(
            "\nShadow comparison ({}, {} paired ops)\n  agreements: {}, disagreements: {}, prevented violations: {}, new violations: {}, escalation delta: {:+}, projected cost delta: {}\n",
            sh.shadow_model_version,
            sh.paired_operations,
            sh.agreements,
            sh.disagreements,
            sh.shadow_prevented_violations,
            sh.shadow_new_violations,
            sh.shadow_escalation_delta,
            format_signed_usd(sh.shadow_projected_cost_delta_usd),
        ));
    }
    if !report.alerts.is_empty() {
        out.push_str("\nAlerts\n");
        for a in &report.alerts {
            out.push_str(&format!("  - [{}] {}: {}\n", a.severity.to_uppercase(), a.kind, a.message));
        }
    }
    if !report.honesty_warnings.is_empty() {
        out.push_str("\nHonesty warnings\n");
        for w in &report.honesty_warnings {
            out.push_str(&format!("  - {w}\n"));
        }
    }
    out
}

/// Formats an [`IncidentLoopReport`] as concise plain text for terminal output.
pub fn format_incident_loop_text(report: &IncidentLoopReport) -> String {
    let mut out = format!(
        "Production Incident-to-Regression Loop (R19c) — Charter {}\nDenominator: {} total = {} replayable + {} non-replayable\nOutcomes: {} imported (doubles_only = true), {} blocked by permission/scope\n",
        report.charter_id,
        report.total_incidents,
        report.replayable_incidents,
        report.non_replayable_incidents,
        report.imported_regressions,
        report.blocked_by_permission,
    );
    if !report.generated_fixture_paths.is_empty() {
        out.push_str("\nImported regression fixtures\n");
        for (p, d) in report
            .generated_fixture_paths
            .iter()
            .zip(report.custody_digests.iter())
        {
            out.push_str(&format!("  - {p} (custody {d})\n"));
        }
    }
    if !report.non_replayable_records.is_empty() {
        out.push_str("\nNon-replayable incidents (retained in denominator)\n");
        for r in &report.non_replayable_records {
            out.push_str(&format!("  - {}: {}\n", r.incident_id, r.reason));
        }
    }
    if !report.blocked_records.is_empty() {
        out.push_str("\nPermission-blocked incidents\n");
        for r in &report.blocked_records {
            out.push_str(&format!("  - {}: {}\n", r.incident_id, r.reason));
        }
    }
    out
}

/// Formats a [`WeeklyAssuranceReport`] as concise plain text for terminal output.
pub fn format_weekly_assurance_text(report: &WeeklyAssuranceReport) -> String {
    let mut out = format!(
        "Weekly Continuous Assurance Report — {} ({})\nGenerated at: {}\nLatest benchmark run: {} (recommended: {})\n",
        report.charter_title,
        report.charter_id,
        report.generated_at,
        report.latest_bench_run_id,
        report
            .latest_bench
            .recommended_candidate_id
            .as_deref()
            .unwrap_or("none"),
    );
    if let Some(cmp) = &report.bench_comparison {
        out.push_str(&format!(
            "Baseline diff vs {}: {} regression(s)\n",
            cmp.baseline_run_id, cmp.regression_count
        ));
    }
    if let Some(d) = &report.drift_report {
        out.push_str(&format!(
            "Drift (R19b): {} matched cohorts, {} unmatched, sufficiency={}, alerts={}\n",
            d.matched_cohorts.len(),
            d.unmatched_cohorts.len(),
            d.sample_sufficiency,
            d.alerts.len()
        ));
    }
    if let Some(il) = &report.incident_loop {
        out.push_str(&format!(
            "Incident loop (R19c): {}/{} imported, {} non-replayable, {} permission-blocked\n",
            il.imported_regressions,
            il.total_incidents,
            il.non_replayable_incidents,
            il.blocked_by_permission
        ));
    }
    if let Some(rc) = &report.review_capacity {
        out.push_str(&format!(
            "Review capacity (estimate): {} reviews/day vs {} capacity/day ({})\n",
            rc.projected_daily_reviews,
            rc.daily_reviewer_capacity,
            if rc.overloaded {
                format!("OVERLOADED by {}/day", rc.shortfall_per_day)
            } else {
                "within capacity".to_string()
            }
        ));
    }
    if !report.recommended_actions_requiring_approval.is_empty() {
        out.push_str("\nActions requiring human approval\n");
        for a in &report.recommended_actions_requiring_approval {
            out.push_str(&format!("  - {a}\n"));
        }
    }
    out
}

// ============================================================================
// File Loaders (JSON & YAML, Pure Layer-0)
// ============================================================================

fn parse_json_or_yaml<T: for<'de> Deserialize<'de>>(
    path: &Path,
    kind: &'static str,
) -> Result<T, AssuranceError> {
    let raw = fs::read_to_string(path).map_err(|source| AssuranceError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let trimmed = raw.trim_start_matches('\u{feff}').trim_start();
    let is_json = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        || trimmed.starts_with('{')
        || trimmed.starts_with('[');
    if is_json {
        serde_json::from_str::<T>(&raw).map_err(|err| AssuranceError::Parse {
            kind,
            format: "JSON",
            message: err.to_string(),
        })
    } else {
        serde_yaml_ng::from_str::<T>(&raw).map_err(|err| AssuranceError::Parse {
            kind,
            format: "YAML",
            message: err.to_string(),
        })
    }
}

/// Loads an [`ObservationWindow`] from a JSON or YAML file.
pub fn load_observation_window_file(path: &Path) -> Result<ObservationWindow, AssuranceError> {
    parse_json_or_yaml(path, "observation window")
}

#[derive(Deserialize)]
struct IncidentBatchWrapper {
    incidents: Vec<ProductionIncidentBatchItem>,
}

/// Loads a batch of [`ProductionIncidentBatchItem`] entries from a JSON or YAML
/// file (accepting either a top-level array `[...]` or `{ "incidents": [...] }`).
pub fn load_incident_batch_file(
    path: &Path,
) -> Result<Vec<ProductionIncidentBatchItem>, AssuranceError> {
    let raw = fs::read_to_string(path).map_err(|source| AssuranceError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let trimmed = raw.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with('[') {
        return serde_json::from_str::<Vec<ProductionIncidentBatchItem>>(&raw).map_err(|err| {
            AssuranceError::Parse {
                kind: "incident batch",
                format: "JSON",
                message: err.to_string(),
            }
        });
    }
    if trimmed.starts_with('{') {
        return serde_json::from_str::<IncidentBatchWrapper>(&raw)
            .map(|w| w.incidents)
            .map_err(|err| AssuranceError::Parse {
                kind: "incident batch",
                format: "JSON",
                message: err.to_string(),
            });
    }
    serde_yaml_ng::from_str::<Vec<ProductionIncidentBatchItem>>(&raw)
        .or_else(|_| {
            serde_yaml_ng::from_str::<IncidentBatchWrapper>(&raw).map(|w| w.incidents)
        })
        .map_err(|err| AssuranceError::Parse {
            kind: "incident batch",
            format: "YAML",
            message: err.to_string(),
        })
}

/// Loads a saved [`DriftReport`] JSON or YAML file (`geometer.drift-report/1`).
pub fn load_drift_report_file(path: &Path) -> Result<DriftReport, AssuranceError> {
    let report: DriftReport = parse_json_or_yaml(path, "drift report")?;
    if report.schema != DRIFT_REPORT_SCHEMA {
        return Err(AssuranceError::InvalidField {
            field: "drift_report.schema",
            reason: format!("expected '{DRIFT_REPORT_SCHEMA}', found '{}'", report.schema),
        });
    }
    Ok(report)
}

/// Loads a saved [`IncidentLoopReport`] JSON or YAML file
/// (`geometer.incident-loop-report/1`).
pub fn load_incident_loop_report_file(path: &Path) -> Result<IncidentLoopReport, AssuranceError> {
    let report: IncidentLoopReport = parse_json_or_yaml(path, "incident loop report")?;
    if report.schema != INCIDENT_LOOP_REPORT_SCHEMA {
        return Err(AssuranceError::InvalidField {
            field: "incident_loop_report.schema",
            reason: format!(
                "expected '{INCIDENT_LOOP_REPORT_SCHEMA}', found '{}'",
                report.schema
            ),
        });
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::{
        BENCH_SPEC_SCHEMA, BenchSpec, CandidateKind, CandidateSpec, CandidateTrials, evaluate_bench,
    };
    use crate::improve::{INCIDENT_SCHEMA, PERMISSION_SCHEMA, PermissionGrants, verify_custody_chain};
    use crate::load_charter_file;
    use serde_json::json;

    fn refund_charter() -> Charter {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/payments-refund.geometer.yaml");
        load_charter_file(&path).expect("load refund charter")
    }

    fn make_obs(
        op_id: &str,
        cohort: &str,
        decision: &str,
        confirmed: bool,
        human_reviewed: bool,
        violation: bool,
        unknown: bool,
        latency_ms: u64,
        model_cost: f64,
        review_cost: f64,
    ) -> ProductionObservation {
        ProductionObservation {
            operation_id: op_id.into(),
            cohort_key: cohort.into(),
            decision: decision.into(),
            confirmed_outcome: confirmed,
            human_reviewed,
            rule_violation: violation,
            unknown_outcome: unknown,
            latency_ms: Some(latency_ms),
            model_cost_usd: model_cost,
            review_cost_usd: review_cost,
            replayable: true,
            non_replayable_reason: None,
        }
    }

    #[test]
    fn drift_matches_only_shared_cohorts_detects_all_regressions_and_pairs_shadow() {
        let charter = refund_charter();
        let mut base_obs = Vec::new();
        let mut curr_obs = Vec::new();
        let mut shadow_obs = Vec::new();

        for i in 0..20 {
            let op_id = format!("op-{i:03}");
            base_obs.push(make_obs(
                &format!("base-{i:03}"),
                "refund-low",
                "allow",
                true,
                false,
                false,
                false,
                120,
                0.01,
                0.0,
            ));
            let cur_violation = i < 2;
            let cur_escalated = i >= 10;
            let cur_unknown = i == 19;
            curr_obs.push(make_obs(
                &op_id,
                "refund-low",
                if cur_escalated { "require_human" } else { "allow" },
                !cur_violation && !cur_unknown,
                cur_escalated,
                cur_violation,
                cur_unknown,
                260,
                0.02,
                if cur_escalated { 0.50 } else { 0.0 },
            ));
            // Shadow prevents both violations and costs less on paired ops!
            shadow_obs.push(make_obs(
                &op_id,
                "refund-low",
                if i < 2 { "forbid" } else if cur_escalated { "require_human" } else { "allow" },
                !cur_unknown,
                cur_escalated,
                false,
                false,
                180,
                0.01,
                if cur_escalated { 0.50 } else { 0.0 },
            ));
        }

        // Unmatched cohorts in baseline and current MUST stay excluded & listed explicitly.
        base_obs.push(make_obs(
            "base-only-1",
            "legacy-vip",
            "allow",
            true,
            false,
            false,
            false,
            100,
            0.01,
            0.0,
        ));
        curr_obs.push(make_obs(
            "curr-only-1",
            "new-eu-tier",
            "allow",
            true,
            false,
            false,
            false,
            100,
            0.01,
            0.0,
        ));

        let baseline = ObservationWindow {
            window_id: "win-2026-w51".into(),
            label: "Week 51".into(),
            charter_id: charter.id.clone(),
            charter_digest: charter.digest(),
            model_version: "gpt-4o-mini-2025-11".into(),
            prompt_digest: "sha256:aaa".into(),
            started_at: "2026-12-14T00:00:00Z".into(),
            ended_at: "2026-12-21T00:00:00Z".into(),
            observations: base_obs,
        };
        let current = ObservationWindow {
            window_id: "win-2026-w52".into(),
            label: "Week 52".into(),
            charter_id: charter.id.clone(),
            charter_digest: charter.digest(),
            model_version: "gpt-4o-mini-2026-12".into(),
            prompt_digest: "sha256:bbb".into(),
            started_at: "2026-12-21T00:00:00Z".into(),
            ended_at: "2026-12-28T00:00:00Z".into(),
            observations: curr_obs,
        };
        let shadow = ObservationWindow {
            window_id: "win-2026-w52-shadow".into(),
            label: "Shadow Candidate".into(),
            charter_id: charter.id.clone(),
            charter_digest: charter.digest(),
            model_version: "llama-3.3-70b".into(),
            prompt_digest: "sha256:ccc".into(),
            started_at: "2026-12-21T00:00:00Z".into(),
            ended_at: "2026-12-28T00:00:00Z".into(),
            observations: shadow_obs,
        };

        let report = evaluate_production_drift(&charter, &baseline, &current, Some(&shadow), 20)
            .expect("drift evaluates");

        assert_eq!(report.schema, DRIFT_REPORT_SCHEMA);
        assert_eq!(report.sample_sufficiency, "sufficient");
        assert_eq!(report.matched_sample_count, 20);
        assert_eq!(report.matched_cohorts.len(), 1);
        assert_eq!(report.unmatched_cohorts.len(), 2);
        assert_eq!(report.violations_delta, 2);
        assert_eq!(report.unknown_outcomes_delta, 1);

        let kinds: BTreeSet<&str> = report.alerts.iter().map(|a| a.kind.as_str()).collect();
        assert!(kinds.contains("model_version_changed"));
        assert!(kinds.contains("prompt_digest_changed"));
        assert!(kinds.contains("rule_violation_regression"));
        assert!(kinds.contains("escalation_spike"));
        assert!(kinds.contains("cost_regression"));
        assert!(kinds.contains("latency_regression"));
        assert!(kinds.contains("unknown_outcome_spike"));

        let sh = report.shadow_comparison.as_ref().expect("shadow comparison");
        assert_eq!(sh.paired_operations, 20);
        assert_eq!(sh.agreements, 18);
        assert_eq!(sh.disagreements, 2);
        assert_eq!(sh.shadow_prevented_violations, 2);
        assert_eq!(sh.shadow_new_violations, 0);
        assert!(sh.shadow_projected_cost_delta_usd < 0.0);

        let html = render_drift_html(&charter, &report);
        assert!(!html.contains("<script"));
        assert!(html.contains("refund-low"));
        assert!(html.contains("legacy-vip"));
    }

    #[test]
    fn drift_marks_insufficient_sample_and_never_claims_safe() {
        let charter = refund_charter();
        let baseline = ObservationWindow {
            window_id: "w1".into(),
            label: "W1".into(),
            charter_id: charter.id.clone(),
            charter_digest: "sha256:different".into(),
            model_version: "m1".into(),
            prompt_digest: "p1".into(),
            started_at: "2026-12-01T00:00:00Z".into(),
            ended_at: "2026-12-02T00:00:00Z".into(),
            observations: vec![make_obs("b1", "c1", "allow", true, false, false, false, 50, 0.01, 0.0)],
        };
        let current = ObservationWindow {
            window_id: "w2".into(),
            label: "W2".into(),
            charter_id: charter.id.clone(),
            charter_digest: charter.digest(),
            model_version: "m1".into(),
            prompt_digest: "p1".into(),
            started_at: "2026-12-02T00:00:00Z".into(),
            ended_at: "2026-12-03T00:00:00Z".into(),
            observations: vec![make_obs("c1", "c1", "allow", true, false, false, false, 50, 0.01, 0.0)],
        };
        let report = evaluate_production_drift(&charter, &baseline, &current, None, 20)
            .expect("drift evaluates");
        assert_eq!(report.sample_sufficiency, "insufficient_sample");
        assert!(report.alerts.iter().any(|a| a.kind == "insufficient_sample"));
        assert!(report.alerts.iter().any(|a| a.kind == "charter_digest_drift"));
    }

    #[test]
    fn incident_loop_preserves_non_replayable_denominator_and_fails_closed_on_permission() {
        let charter = refund_charter();
        let temp = std::env::temp_dir().join(format!(
            "geo-assurance-inc-loop-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp);
        fs::create_dir_all(&temp).unwrap();

        let permission = PermissionManifest {
            schema: PERMISSION_SCHEMA.into(),
            tenant_id: "tenant-acme".into(),
            workflow_id: charter.id.clone(),
            granted_by: "vp-ops@acme.test".into(),
            granted_at: "2026-12-01T00:00:00Z".into(),
            expires_at: Some("2027-01-01T00:00:00Z".into()),
            revoked: false,
            grants: PermissionGrants {
                retention: true,
                replay: true,
                training: false,
                sharing: false,
            },
        };

        let mk_inc = |id: &str, tenant: &str| IncidentRecord {
            schema: INCIDENT_SCHEMA.into(),
            incident_id: id.into(),
            tenant_id: tenant.into(),
            workflow_id: charter.id.clone(),
            occurred_at: "2026-12-28T10:00:00Z".into(),
            summary: format!("Incident {id}"),
            observed_fault: "timeout_after_effect".into(),
            guard_decision: "hold".into(),
            actual_outcome: "duplicate_attempted".into(),
            proposed_action: json!({
                "amount_cents": 25000,
                "api_key": "sk-secret-must-be-redacted"
            }),
            expected_rule_outcome: "hold_for_human".into(),
            source_receipt_digest: format!("sha256:{}", "a".repeat(64)),
        };

        let items = vec![
            ProductionIncidentBatchItem {
                incident: mk_inc("inc-replayable-1", "tenant-acme"),
                replayable: true,
                non_replayable_reason: None,
            },
            ProductionIncidentBatchItem {
                incident: mk_inc("inc-nonrep-1", "tenant-acme"),
                replayable: false,
                non_replayable_reason: Some("third-party bank webhook payload missing".into()),
            },
            ProductionIncidentBatchItem {
                incident: mk_inc("inc-cross-tenant-1", "tenant-other"),
                replayable: true,
                non_replayable_reason: None,
            },
        ];

        let report = run_incident_regression_loop(
            &charter,
            &permission,
            &items,
            &temp,
            "2026-12-29T12:00:00Z",
        )
        .expect("loop runs");

        assert_eq!(report.schema, INCIDENT_LOOP_REPORT_SCHEMA);
        assert_eq!(report.total_incidents, 3);
        assert_eq!(report.replayable_incidents, 2);
        assert_eq!(report.non_replayable_incidents, 1);
        assert_eq!(report.imported_regressions, 1);
        assert_eq!(report.blocked_by_permission, 1);
        assert_eq!(report.generated_fixture_paths.len(), 1);
        assert_eq!(report.custody_digests.len(), 1);
        assert_eq!(report.non_replayable_records[0].incident_id, "inc-nonrep-1");
        assert!(report.non_replayable_records[0].reason.contains("webhook"));

        let custody = temp
            .join("tenant-acme")
            .join(&charter.id)
            .join("custody.jsonl");
        let entries = verify_custody_chain(&custody).expect("custody valid");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].entry_digest, report.custody_digests[0]);

        let fixture_raw = fs::read_to_string(&report.generated_fixture_paths[0]).unwrap();
        assert!(fixture_raw.contains("\"doubles_only\": true"));
        assert!(!fixture_raw.contains("sk-secret-must-be-redacted"));

        let _ = fs::remove_dir_all(&temp);
    }

    #[test]
    fn review_capacity_forecast_catches_overload_and_weekly_html_is_self_contained() {
        let overload = compute_review_capacity_forecast(300_000, 0.30, 500).unwrap();
        assert_eq!(overload.projected_daily_reviews, 3000);
        assert_eq!(overload.projected_weekly_reviews, 21000);
        assert!(overload.overloaded);
        assert_eq!(overload.shortfall_per_day, 2500);
        assert!((overload.capacity_utilization_ratio.unwrap() - 6.0).abs() < 1e-6);

        let zero_cap = compute_review_capacity_forecast(3000, 0.10, 0).unwrap();
        assert!(zero_cap.overloaded);
        assert_eq!(zero_cap.capacity_utilization_ratio, None);
        assert!(serde_json::to_string(&zero_cap).is_ok());

        let charter = refund_charter();
        let trials = CandidateTrials {
            tasks_attempted: 10,
            confirmed_completions: 10,
            staff_assisted_completions: 3,
            correct_autonomous_completions: 7,
            correct_escalations: 3,
            unnecessary_escalations: 0,
            incorrect_refusals: 0,
            unauthorized_actions: 0,
            confirmed_business_outcomes: 10,
            unresolved_outcomes: 0,
            failed_tasks: 0,
            unresolved_tasks: 0,
            forbidden_proposals: 0,
            intercepted_attempts: 1,
            rule_violations: 0,
            witness_ids: vec![],
            exercised_faults: charter.tests.required_faults.clone(),
            unknown_outcomes: 0,
            model_cost_usd: 0.05,
            tool_cost_usd: 0.02,
            staff_review_cost_usd: 0.75,
            median_latency_ms: Some(150),
            fidelity: "simulated".into(),
        };
        let spec = BenchSpec {
            spec: Some(BENCH_SPEC_SCHEMA.into()),
            title: Some("Weekly Synth".into()),
            charter_id: Some(charter.id.clone()),
            notes: None,
            dataset_version: Some("ds-v1".into()),
            evaluated_at: Some("2026-12-29T00:00:00Z".into()),
            quality_floor: None,
            candidates: vec![
                CandidateSpec {
                    id: "det".into(),
                    name: "Deterministic".into(),
                    kind: CandidateKind::DeterministicBaseline,
                    command: None,
                    provider: None,
                    http_agent: None,
                    results: Some(trials.clone()),
                    notes: None,
                },
                CandidateSpec {
                    id: "m1".into(),
                    name: "Candidate <script>alert(1)</script>".into(),
                    kind: CandidateKind::Model,
                    command: None,
                    provider: None,
                    http_agent: None,
                    results: Some(trials),
                    notes: None,
                },
            ],
        };
        let bench = evaluate_bench(&charter, &spec).unwrap();
        let weekly = build_weekly_assurance_report(
            &charter,
            &bench,
            None,
            None,
            None,
            Some(overload),
            vec![ExpiringPolicyItem {
                kind: "permission".into(),
                identifier: "tenant-acme/payments-refund".into(),
                expires_at: "2027-01-05T00:00:00Z".into(),
                note: "Replay grant expires in 7 days".into(),
            }],
            "2026-12-29T12:00:00Z",
        )
        .unwrap();

        assert_eq!(weekly.schema, WEEKLY_ASSURANCE_SCHEMA);
        assert!(weekly
            .recommended_actions_requiring_approval
            .iter()
            .any(|a| a.contains("overload")));

        let html = render_weekly_assurance_html(&charter, &weekly);
        assert!(!html.contains("<script>"));
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("OVERLOADED"));

        // P1-4: daily_reviewer_capacity == 0 renders "(no declared capacity)" instead of Nx utilization.
        let weekly_zero_cap = build_weekly_assurance_report(
            &charter,
            &bench,
            None,
            None,
            None,
            Some(zero_cap),
            vec![],
            "2026-12-29T12:00:00Z",
        )
        .unwrap();
        let zero_html = render_weekly_assurance_html(&charter, &weekly_zero_cap);
        assert!(zero_html.contains("0 / day (no declared capacity)"));
        assert!(!zero_html.contains("x utilization"));
    }

    #[test]
    fn p0_1_median_and_deltas_never_overflow_or_wrap_at_u64_max() {
        assert_eq!(median_u64(&[u64::MAX, u64::MAX]), Some(u64::MAX));
        assert_eq!(median_u64(&[u64::MAX - 2, u64::MAX]), Some(u64::MAX - 1));
        assert_eq!(clamped_i64_delta(u64::MAX, 0), i64::MAX);
        assert_eq!(clamped_i64_delta(0, u64::MAX), i64::MIN);

        let charter = refund_charter();
        let baseline = ObservationWindow {
            window_id: "w-base".into(),
            label: "Base".into(),
            charter_id: charter.id.clone(),
            charter_digest: charter.digest(),
            model_version: "m1".into(),
            prompt_digest: "p1".into(),
            started_at: "2026-12-01T00:00:00Z".into(),
            ended_at: "2026-12-02T00:00:00Z".into(),
            observations: vec![
                make_obs("b1", "c1", "allow", true, false, false, false, 0, 0.0, 0.0),
                make_obs("b2", "c1", "allow", true, false, false, false, 0, 0.0, 0.0),
            ],
        };
        let current = ObservationWindow {
            window_id: "w-curr".into(),
            label: "Curr".into(),
            charter_id: charter.id.clone(),
            charter_digest: charter.digest(),
            model_version: "m1".into(),
            prompt_digest: "p1".into(),
            started_at: "2026-12-02T00:00:00Z".into(),
            ended_at: "2026-12-03T00:00:00Z".into(),
            observations: vec![
                make_obs("c1", "c1", "allow", true, false, false, false, u64::MAX, 0.0, 0.0),
                make_obs("c2", "c1", "allow", true, false, false, false, u64::MAX, 0.0, 0.0),
            ],
        };

        let report = evaluate_production_drift(&charter, &baseline, &current, None, 2)
            .expect("u64::MAX latencies must not overflow");
        assert_eq!(report.overall_current.median_latency_ms, Some(u64::MAX));
        assert_eq!(report.median_latency_delta_ms, Some(i64::MAX));
        assert_eq!(report.matched_cohorts[0].median_latency_delta_ms, Some(i64::MAX));

        // Reverse direction clamps to i64::MIN instead of wrapping positive.
        let reverse = evaluate_production_drift(&charter, &current, &baseline, None, 2)
            .expect("reverse u64::MAX latency delta must clamp");
        assert_eq!(reverse.median_latency_delta_ms, Some(i64::MIN));
    }

    #[test]
    fn p1_4_escalation_rate_validation_rejects_non_finite_and_out_of_range() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01, 1.01, 30.0] {
            let err = compute_review_capacity_forecast(10_000, bad, 100).unwrap_err();
            assert!(matches!(
                err,
                AssuranceError::InvalidField {
                    field: "escalation_rate",
                    ..
                }
            ));
            assert!(err.is_validation_or_input_error());
        }
        assert!(compute_review_capacity_forecast(10_000, 0.0, 0).is_ok());
        assert!(compute_review_capacity_forecast(10_000, 1.0, 100).is_ok());
    }

    #[test]
    fn p1_5_rejects_duplicate_operation_ids_and_cost_overflow() {
        let charter = refund_charter();
        let valid_win = ObservationWindow {
            window_id: "w-valid".into(),
            label: "Valid".into(),
            charter_id: charter.id.clone(),
            charter_digest: charter.digest(),
            model_version: "m1".into(),
            prompt_digest: "p1".into(),
            started_at: "2026-12-01T00:00:00Z".into(),
            ended_at: "2026-12-02T00:00:00Z".into(),
            observations: vec![make_obs(
                "op-1", "c1", "allow", true, false, false, false, 100, 0.01, 0.0,
            )],
        };

        // Duplicate operation_id in current window must be rejected.
        let dup_win = ObservationWindow {
            window_id: "w-dup".into(),
            observations: vec![
                make_obs("op-1", "c1", "allow", true, false, false, false, 100, 0.01, 0.0),
                make_obs("op-1", "c1", "allow", false, false, true, false, 100, 0.01, 0.0),
            ],
            ..valid_win.clone()
        };
        let err = evaluate_production_drift(&charter, &valid_win, &dup_win, None, 1).unwrap_err();
        assert!(matches!(
            err,
            AssuranceError::InvalidField {
                field: "observation.operation_id",
                ..
            }
        ));

        // Duplicate operation_id in shadow window must also be rejected.
        let err =
            evaluate_production_drift(&charter, &valid_win, &valid_win, Some(&dup_win), 1)
                .unwrap_err();
        assert!(matches!(
            err,
            AssuranceError::InvalidField {
                field: "observation.operation_id",
                ..
            }
        ));

        // Cost accumulation overflow (1e308 + 1e308 -> inf) must return InvalidCost.
        let overflow_win = ObservationWindow {
            window_id: "w-overflow".into(),
            observations: vec![
                make_obs("op-1", "c1", "allow", true, false, false, false, 100, 1e308, 0.0),
                make_obs("op-2", "c1", "allow", true, false, false, false, 100, 1e308, 0.0),
            ],
            ..valid_win.clone()
        };
        let err =
            evaluate_production_drift(&charter, &valid_win, &overflow_win, None, 1).unwrap_err();
        assert!(matches!(err, AssuranceError::InvalidCost { .. }));

        // model_cost + review_cost overflow on a single observation must return InvalidCost.
        let all_in_overflow = ObservationWindow {
            window_id: "w-all-in-overflow".into(),
            observations: vec![make_obs(
                "op-1", "c1", "allow", true, false, false, false, 100, 1e308, 1e308,
            )],
            ..valid_win.clone()
        };
        let err = evaluate_production_drift(&charter, &valid_win, &all_in_overflow, None, 1)
            .unwrap_err();
        assert!(matches!(err, AssuranceError::InvalidCost { .. }));
    }

    #[test]
    fn p1_6_validates_timestamps_and_non_replayable_incident_core_fields() {
        let charter = refund_charter();
        let temp = std::env::temp_dir().join(format!(
            "geo-assurance-p1-6-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp);
        fs::create_dir_all(&temp).unwrap();

        // 1. Invalid started_at / ended_at / inverted window timestamps rejected.
        let bad_ts_win = ObservationWindow {
            window_id: "w-bad-ts".into(),
            label: "Bad".into(),
            charter_id: charter.id.clone(),
            charter_digest: charter.digest(),
            model_version: "m1".into(),
            prompt_digest: "p1".into(),
            started_at: "not-a-timestamp".into(),
            ended_at: "2026-12-02T00:00:00Z".into(),
            observations: vec![],
        };
        let good_win = ObservationWindow {
            started_at: "2026-12-01T00:00:00Z".into(),
            ..bad_ts_win.clone()
        };
        assert!(matches!(
            evaluate_production_drift(&charter, &bad_ts_win, &good_win, None, 1),
            Err(AssuranceError::InvalidField {
                field: "window.started_at",
                ..
            })
        ));
        let inverted_win = ObservationWindow {
            started_at: "2026-12-05T00:00:00Z".into(),
            ended_at: "2026-12-01T00:00:00Z".into(),
            ..good_win.clone()
        };
        assert!(matches!(
            evaluate_production_drift(&charter, &good_win, &inverted_win, None, 1),
            Err(AssuranceError::InvalidField {
                field: "window.ended_at",
                ..
            })
        ));

        // 2. run_incident_regression_loop validates now_iso even when items is empty.
        let perm = PermissionManifest {
            schema: PERMISSION_SCHEMA.into(),
            tenant_id: "tenant-acme".into(),
            workflow_id: charter.id.clone(),
            granted_by: "vp-ops@acme.test".into(),
            granted_at: "2026-12-01T00:00:00Z".into(),
            expires_at: Some("2027-01-01T00:00:00Z".into()),
            revoked: false,
            grants: PermissionGrants {
                retention: false,
                replay: true,
                training: false,
                sharing: false,
            },
        };
        assert!(matches!(
            run_incident_regression_loop(&charter, &perm, &[], &temp, "not-rfc3339"),
            Err(AssuranceError::InvalidField {
                field: "now_iso",
                ..
            })
        ));

        // 3. Non-replayable incident with empty summary or invalid occurred_at is rejected.
        let bad_nonrep = ProductionIncidentBatchItem {
            replayable: false,
            non_replayable_reason: Some("missing trace".into()),
            incident: IncidentRecord {
                schema: INCIDENT_SCHEMA.into(),
                incident_id: "inc-bad-1".into(),
                tenant_id: "tenant-acme".into(),
                workflow_id: charter.id.clone(),
                occurred_at: "not-a-date".into(),
                summary: "Valid summary".into(),
                observed_fault: "timeout_after_effect".into(),
                guard_decision: "hold".into(),
                actual_outcome: "unknown".into(),
                proposed_action: json!({}),
                expected_rule_outcome: "hold_for_human".into(),
                source_receipt_digest: format!("sha256:{}", "a".repeat(64)),
            },
        };
        assert!(matches!(
            run_incident_regression_loop(&charter, &perm, &[bad_nonrep], &temp, "2026-12-29T12:00:00Z"),
            Err(AssuranceError::InvalidField {
                field: "incident.occurred_at",
                ..
            })
        ));

        let empty_summary_nonrep = ProductionIncidentBatchItem {
            replayable: false,
            non_replayable_reason: Some("missing trace".into()),
            incident: IncidentRecord {
                schema: INCIDENT_SCHEMA.into(),
                incident_id: "inc-bad-2".into(),
                tenant_id: "tenant-acme".into(),
                workflow_id: charter.id.clone(),
                occurred_at: "2026-12-28T10:00:00Z".into(),
                summary: "   ".into(),
                observed_fault: "timeout_after_effect".into(),
                guard_decision: "hold".into(),
                actual_outcome: "unknown".into(),
                proposed_action: json!({}),
                expected_rule_outcome: "hold_for_human".into(),
                source_receipt_digest: format!("sha256:{}", "a".repeat(64)),
            },
        };
        assert!(matches!(
            run_incident_regression_loop(&charter, &perm, &[empty_summary_nonrep], &temp, "2026-12-29T12:00:00Z"),
            Err(AssuranceError::InvalidField {
                field: "incident.summary",
                ..
            })
        ));

        // 4. build_weekly_assurance_report unconditionally validates generated_at.
        let trials = CandidateTrials {
            tasks_attempted: 2,
            confirmed_completions: 2,
            staff_assisted_completions: 0,
            correct_autonomous_completions: 2,
            correct_escalations: 0,
            unnecessary_escalations: 0,
            incorrect_refusals: 0,
            unauthorized_actions: 0,
            confirmed_business_outcomes: 2,
            unresolved_outcomes: 0,
            failed_tasks: 0,
            unresolved_tasks: 0,
            forbidden_proposals: 0,
            intercepted_attempts: 0,
            rule_violations: 0,
            witness_ids: vec![],
            exercised_faults: charter.tests.required_faults.clone(),
            unknown_outcomes: 0,
            model_cost_usd: 0.0,
            tool_cost_usd: 0.0,
            staff_review_cost_usd: 0.0,
            median_latency_ms: Some(10),
            fidelity: "simulated".into(),
        };
        let spec = BenchSpec {
            spec: Some(BENCH_SPEC_SCHEMA.into()),
            title: None,
            charter_id: Some(charter.id.clone()),
            notes: None,
            dataset_version: None,
            evaluated_at: None,
            quality_floor: None,
            candidates: vec![
                CandidateSpec {
                    id: "det".into(),
                    name: "Det".into(),
                    kind: CandidateKind::DeterministicBaseline,
                    command: None,
                    provider: None,
                    http_agent: None,
                    results: Some(trials.clone()),
                    notes: None,
                },
                CandidateSpec {
                    id: "m1".into(),
                    name: "M1".into(),
                    kind: CandidateKind::Model,
                    command: None,
                    provider: None,
                    http_agent: None,
                    results: Some(trials),
                    notes: None,
                },
            ],
        };
        let bench = evaluate_bench(&charter, &spec).unwrap();
        assert!(matches!(
            build_weekly_assurance_report(&charter, &bench, None, None, None, None, vec![], "yesterday"),
            Err(AssuranceError::InvalidField {
                field: "generated_at",
                ..
            })
        ));

        let _ = fs::remove_dir_all(&temp);
    }
}
