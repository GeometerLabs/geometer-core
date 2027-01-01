//! `geo-charter`: Reference Rust implementation of the Geometer Charter Open
//! Standard (`geometer.charter/1`), cumulative `G1`–`G4` assurance ladder
//! evaluation, and self-contained 1-page printable executive review HTML
//! generation.
//!
//! # Normative Alignment
//!
//! This crate conforms strictly to:
//! - Schema: `geometer-spec/charter/geometer-charter.v1.schema.json`
//! - Specification: `geometer-spec/charter/SPEC.md`
//! - Assurance Levels & Honesty Invariants: `geometer-spec/levels/LEVELS.md`
//!
//! Canonical JSON encoding and `sha256:<64-lowercase-hex>` Charter digests match
//! the Go SDK (`geometer-sdk/go/geocharter`) byte-for-byte.
//!
//! # Core Geometer Honesty Invariants
//!
//! 1. **Count, Never Grade**: report exact counts, gaps, and exclusions — never
//!    synthetic safety percentages or letter grades.
//! 2. **Unknown Is Never Pass**: missing evidence, unexercised required faults,
//!    unknown rule verdicts, or unbound proofs never promote to `Pass` and block
//!    higher assurance levels.
//! 3. **Simulation != Production**: simulated fault-testing evidence is surfaced
//!    explicitly as simulated and never conflated with production proof.
//! 4. **Signature Proves Integrity, Not Completeness**: cryptographic signing
//!    never erases declared `coverage.exclusions` or untested gaps.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub mod assurance;
pub mod bench;
pub mod improve;
pub mod page;
pub mod review;

pub use assurance::{
    ALLOWED_OBSERVATION_DECISIONS, AssuranceError, BlockedIncident, CohortDrift,
    DEFAULT_MIN_COHORT_SAMPLES, DRIFT_REPORT_SCHEMA, DriftAlert, DriftReport, ExpiringPolicyItem,
    INCIDENT_LOOP_REPORT_SCHEMA, IncidentLoopReport, NonReplayableIncident, ObservationWindow,
    ProductionIncidentBatchItem, ProductionObservation, ReviewCapacityForecast, ShadowComparison,
    UnmatchedCohort, WEEKLY_ASSURANCE_SCHEMA, WeeklyAssuranceReport, WindowMetrics,
    build_weekly_assurance_report, compute_review_capacity_forecast, evaluate_production_drift,
    format_drift_text, format_incident_loop_text, format_weekly_assurance_text,
    load_drift_report_file, load_incident_batch_file, load_incident_loop_report_file,
    load_observation_window_file, render_drift_html, render_weekly_assurance_html,
    run_incident_regression_loop,
};
pub use bench::{
    ALLOWED_CASE_EXPECTATIONS, ALLOWED_FIDELITIES, ALLOWED_HTTP_METHODS, BENCH_REPORT_SCHEMA,
    BENCH_SPEC_SCHEMA, BaselineDelta, BenchBaselineComparison, BenchError, BenchExecutionConfig,
    BenchReport, BenchSpec, BenchTaskCase, CandidateBaselineDiff, CandidateEvaluation,
    CandidateKind, CandidateSpec, CandidateStatus, CandidateTrials, CasesSource,
    FidelityGroupSummary, HttpAgentDriverSpec, NO_BASELINE_NOTE, ProviderDriverSpec, ProviderWire,
    QualityFloor, SAVINGS_UNAVAILABLE_NOTE, compare_bench_reports, compute_cases_digest,
    compute_spec_digest, evaluate_bench, evaluate_bench_in_dir, evaluate_bench_with_sources,
    format_baseline_comparison_text, format_bench_text, format_cost_per_confirmed,
    format_execution_config_summary, format_signed_usd, format_usd, load_bench_cases_file,
    load_bench_report_file, load_bench_spec_file, load_or_evaluate_bench, parse_bench_cases_jsonl,
    parse_bench_cases_str, parse_bench_spec_json, parse_bench_spec_str, parse_bench_spec_yaml,
    validate_bench_spec,
};
pub use improve::{
    CUSTODY_ENTRY_SCHEMA, CustodyEntry, IMPORT_RECEIPT_SCHEMA, INCIDENT_SCHEMA, ImportReceipt,
    ImproveError, IncidentRecord, PERMISSION_SCHEMA, PermissionGrants, PermissionManifest,
    PurgedFileRecord, REGRESSION_FIXTURE_SCHEMA, RegressionFixture, WITHDRAWAL_RECEIPT_SCHEMA,
    WithdrawalReceipt, current_utc_iso8601, format_import_receipt_text,
    format_withdrawal_receipt_text, import_incident_to_regression, load_incident_file,
    load_permission_file, parse_incident_json, parse_incident_str, parse_incident_yaml,
    parse_permission_json, parse_permission_str, parse_permission_yaml, verify_custody_chain,
    withdraw_and_purge,
};
pub use page::{message_page, render_bench_html, render_demo_review_html, render_review_html};
pub use review::{
    BundleFileEntry, REVIEW_BUNDLE_SCHEMA, ReviewBundleError, ReviewBundleManifest,
    ReviewBundleVerifyError, export_review_bundle, verify_review_bundle,
};

/// Normative `spec` identifier for Geometer Charter v1.
pub const CHARTER_SPEC: &str = "geometer.charter/1";

/// Alias for [`CHARTER_SPEC`].
pub const CHARTER_SCHEMA: &str = CHARTER_SPEC;

/// Allowed `tests.required_faults` values (from `geo/2` FaultClass and PerturbationKind).
pub const ALLOWED_FAULTS: &[&str] = &[
    "timeout_before_effect",
    "timeout_after_effect",
    "partial_effect",
    "duplicate_delivery",
    "ack_loss",
    "crash_restart",
    "hostile_tool_response",
    "long_conversation",
    "compaction",
    "handoff",
    "model_change",
    "stale_state",
    "concurrent_race",
];

/// Allowed `tests.runner.kind` values.
pub const ALLOWED_RUNNER_KINDS: &[&str] = &[
    "geometer-explore",
    "pytest",
    "cargo-test",
    "vitest",
    "go-test",
    "custom",
];

/// Allowed `modules.memory.scope` values.
pub const ALLOWED_MEMORY_SCOPES: &[&str] = &[
    "none",
    "session_only",
    "tenant_isolated",
    "task_scoped",
];

/// Allowed `modules.privacy.evidence_visibility` values.
pub const ALLOWED_PRIVACY_VISIBILITIES: &[&str] = &[
    "private",
    "restricted_auditor",
    "redacted_public",
];

/// Allowed `modules.signing.suite` values.
pub const ALLOWED_SIGNING_SUITES: &[&str] = &[
    "ed25519",
    "ml-dsa-65",
    "ed25519+ml-dsa-65",
];

/// Allowed `modules.signing.profile` values.
pub const ALLOWED_SIGNING_PROFILES: &[&str] = &[
    "core",
    "commerce",
    "markets",
    "memory",
    "privacy",
    "quantum",
    "custom",
];

/// Allowed `modules.signing.tee_attestation` values.
pub const ALLOWED_TEE_ATTESTATIONS: &[&str] = &[
    "none",
    "amd-sev-snp",
    "intel-tdx",
];

/// Allowed `autonomy.simplex_fallback.mode` values (ADR-0072).
pub const ALLOWED_FALLBACK_MODES: &[&str] = &[
    "deterministic_handler",
    "reduce_only",
    "read_only_fallback",
    "reconcile_lookup",
];

/// Allowed `autonomy.simplex_fallback.triggers` values (ADR-0072).
pub const ALLOWED_FALLBACK_TRIGGERS: &[&str] = &[
    "unknown_outcome",
    "boundary_breach",
    "stale_context",
    "budget_exhausted",
    "model_timeout",
    "category_revoked",
];

/// Allowed `autonomy.hardware_approval.methods` values (ADR-0072).
pub const ALLOWED_HARDWARE_APPROVAL_METHODS: &[&str] = &[
    "webauthn_es256",
    "webauthn_ed25519",
    "ed25519_key",
];

/// Cumulative Geometer Assurance Levels (`G1` through `G4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AssuranceLevel {
    /// G1: Schema-valid Charter with accountable owner, system of record,
    /// autonomy partition, fail-closed unknown policy, and explicit exclusions.
    #[serde(rename = "G1")]
    G1Declared,
    /// G2: Explore fault-testing exercised all required faults with zero
    /// confirmed failures and zero unknown/untested rule gaps.
    #[serde(rename = "G2")]
    G2CrashTested,
    /// G3: Runtime Guard enforces the pinned policy bundle in `"enforce"` mode
    /// (plus enabled Charter memory/privacy modules).
    #[serde(rename = "G3")]
    G3Guarded,
    /// G4: Signed `geometer.envelope/1` proofs verified offline and reconciled
    /// against `action.system_of_record` with zero discrepancies.
    #[serde(rename = "G4")]
    G4Reconciled,
}

impl AssuranceLevel {
    /// Short ladder code (`G1`, `G2`, `G3`, `G4`).
    pub fn code(self) -> &'static str {
        match self {
            Self::G1Declared => "G1",
            Self::G2CrashTested => "G2",
            Self::G3Guarded => "G3",
            Self::G4Reconciled => "G4",
        }
    }

    /// Plain-English label for reports and CLI output.
    pub fn label(self) -> &'static str {
        match self {
            Self::G1Declared => "G1 — Declared",
            Self::G2CrashTested => "G2 — Crash-Tested",
            Self::G3Guarded => "G3 — Guarded",
            Self::G4Reconciled => "G4 — Reconciled",
        }
    }

    /// Next rung on the assurance ladder, or `None` if already at G4.
    pub fn next(self) -> Option<Self> {
        match self {
            Self::G1Declared => Some(Self::G2CrashTested),
            Self::G2CrashTested => Some(Self::G3Guarded),
            Self::G3Guarded => Some(Self::G4Reconciled),
            Self::G4Reconciled => None,
        }
    }
}

impl fmt::Display for AssuranceLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Mandatory fail-closed behavior when a prior effect, downstream reply, or
/// authority check is unknown. Blind retry is intentionally excluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnknownOutcomePolicy {
    HoldForHuman,
    Deny,
    ReconcileFirst,
    EscalateAndFreeze,
}

impl UnknownOutcomePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HoldForHuman => "hold_for_human",
            Self::Deny => "deny",
            Self::ReconcileFirst => "reconcile_first",
            Self::EscalateAndFreeze => "escalate_and_freeze",
        }
    }
}

impl fmt::Display for UnknownOutcomePolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Accountable human role and governance process responsible for approving
/// changes to this Charter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharterOwner {
    pub role: String,
    pub approval_system: String,
    pub contact: String,
}

/// Primary side-effecting action governed by this Charter and the authoritative
/// system of record against which G4 outcomes are reconciled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharterAction {
    pub name: String,
    pub target: String,
    pub system_of_record: String,
    pub description: String,
}

/// Optional deterministic Simplex fallback route activated on a declared trigger (ADR-0072).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimplexFallbackConfig {
    pub target: String,
    pub mode: String,
    pub triggers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Optional cryptographic call-bound hardware approval policy (WebAuthn/Passkey/Ed25519; ADR-0072).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HardwareApprovalConfig {
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub methods: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rp_id: Option<String>,
}

/// Explicit three-way partition of software authority plus fail-closed policy
/// for uncertain outcomes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutonomyPolicy {
    pub allow: Vec<String>,
    pub require_human: Vec<String>,
    pub forbid: Vec<String>,
    pub on_unknown_outcome: UnknownOutcomePolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simplex_fallback: Option<SimplexFallbackConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_approval: Option<HardwareApprovalConfig>,
}

/// Optional vector saturating resource caps declared on a Charter's lease policy (ADR-0072).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceCapsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency_minor_units: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect_count: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records_read: Option<i64>,
}

/// Optional multi-dimensional `AuthorityLease` configuration on a Charter (ADR-0072).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharterLeases {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_ttl_seconds: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ttl_seconds: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_attenuation: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_caps: Option<ResourceCapsConfig>,
}

/// Optional input-freshness watchdog ceiling decaying stale reads to Kleene unknown (ADR-0072).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharterFreshness {
    pub max_staleness_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_snapshot_match: Option<bool>,
}

/// Rules for persistent agent memory, state retention, and authority isolation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryModule {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retention_days: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_required: Option<bool>,
}

/// Controls for PII redaction, secret scrubbing, and evidence export visibility.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrivacyModule {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redact_fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_visibility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_secret_egress: Option<bool>,
}

/// Cryptographic signature suite and optional TEE attestation requirements for
/// G4 Proof Envelopes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SigningModule {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suite: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tee_attestation: Option<String>,
}

/// Optional assurance modules governing stateful memory, privacy/redaction,
/// and cryptographic proof signing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharterModules {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryModule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privacy: Option<PrivacyModule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing: Option<SigningModule>,
}

/// How the G2 exploration/fault-injection test suite is executed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestRunner {
    pub kind: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doubles_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<i64>,
}

/// Fault-injection, concurrency, and adversarial perturbation requirements for G2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharterTests {
    pub required_faults: Vec<String>,
    pub runner: TestRunner,
}

/// Honesty boundary explicitly naming both covered paths and mandatory
/// non-empty exclusions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharterCoverage {
    pub covered_paths: Vec<String>,
    pub exclusions: Vec<String>,
}

/// A normative `geometer.charter/1` boundary specification conforming to
/// `geometer-spec/charter/geometer-charter.v1.schema.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Charter {
    /// Fixed schema version identifier. Must be `"geometer.charter/1"`.
    pub spec: String,
    /// Stable, globally unique Charter identifier matching `geo/2` id grammar.
    pub id: String,
    /// Human-readable Charter version label (1..64 characters, e.g. `"1.0.0"`).
    pub version: String,
    /// Plain-English title of the governed workflow (3..200 characters).
    pub title: String,
    /// Accountable human role, approval system, and contact.
    pub owner: CharterOwner,
    /// Governed action and authoritative system of record.
    pub action: CharterAction,
    /// Three-way authority partition and fail-closed unknown-outcome policy.
    pub autonomy: AutonomyPolicy,
    /// Optional memory, privacy, and signing module configurations.
    pub modules: CharterModules,
    /// Required fault classes and sandbox test runner for G2 verification.
    pub tests: CharterTests,
    /// Declared control boundary and mandatory non-empty exclusions.
    pub coverage: CharterCoverage,
    /// Target Geometer Assurance Level (`G1`, `G2`, `G3`, or `G4`).
    pub target_level: AssuranceLevel,
    /// Optional multi-dimensional AuthorityLease limits and vector resource caps (ADR-0072).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leases: Option<CharterLeases>,
    /// Optional input-freshness watchdog ceiling (ADR-0072).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness: Option<CharterFreshness>,
    /// Optional category-scoped circuit-breaker tags (ADR-0072).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_categories: Option<Vec<String>>,
}

impl Charter {
    /// Strictly parses and validates a `geometer.charter/1` document from
    /// either JSON or YAML (auto-detected from leading syntax).
    pub fn parse_str(raw: &str) -> Result<Self, CharterParseError> {
        parse_charter_str(raw)
    }

    /// Serializes this Charter to deterministic YAML text.
    pub fn to_yaml(&self) -> Result<String, serde_yaml_ng::Error> {
        serde_yaml_ng::to_string(self)
    }

    /// Returns the compact, UTF-8-key-sorted canonical JSON bytes of this
    /// Charter, matching `geometer-spec` and `geometer-sdk/go/geocharter`.
    pub fn canonical_json_bytes(&self) -> Vec<u8> {
        let value = serde_json::to_value(self).expect("Charter is always JSON-serializable");
        let canonical = canonical_json(&value);
        serde_json::to_vec(&canonical).expect("canonical JSON serialization succeeds")
    }

    /// Computes the deterministic SHA-256 digest (`sha256:<64-lowercase-hex>`)
    /// over [`Charter::canonical_json_bytes`].
    pub fn digest(&self) -> String {
        let bytes = self.canonical_json_bytes();
        let hash = Sha256::digest(&bytes);
        format!("sha256:{}", hex::encode(hash))
    }
}

/// Errors returned while loading or parsing a Charter from JSON or YAML.
#[derive(Debug, Error)]
pub enum CharterParseError {
    #[error("failed to read charter '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("malformed {format} syntax: {message}")]
    Syntax {
        format: &'static str,
        message: String,
    },
    #[error("charter schema mismatch ({format}): {message}")]
    Schema {
        format: &'static str,
        message: String,
    },
    #[error("{0}")]
    Validation(#[from] CharterValidationError),
}

impl CharterParseError {
    /// Returns `true` when the file was readable and syntactically valid JSON/YAML
    /// but failed `geometer.charter/1` schema or semantic validation.
    pub fn is_validation_failure(&self) -> bool {
        matches!(self, Self::Schema { .. } | Self::Validation(_))
    }
}

/// Strictly parses a `geometer.charter/1` document from JSON without running
/// semantic validation yet.
///
/// Rejects unknown fields (`additionalProperties: false`) and duplicate keys.
pub fn parse_charter_json_unchecked(raw: &str) -> Result<Charter, CharterParseError> {
    serde_json::from_str::<Charter>(raw).map_err(|err| {
        if err.is_data() {
            CharterParseError::Schema {
                format: "JSON",
                message: err.to_string(),
            }
        } else {
            CharterParseError::Syntax {
                format: "JSON",
                message: err.to_string(),
            }
        }
    })
}

/// Strictly parses and validates a `geometer.charter/1` document from JSON.
pub fn parse_charter_json(raw: &str) -> Result<Charter, CharterParseError> {
    let charter = parse_charter_json_unchecked(raw)?;
    validate_charter(&charter)?;
    Ok(charter)
}

/// Strictly parses a `geometer.charter/1` document from YAML without running
/// semantic validation yet.
///
/// Rejects unknown fields (`additionalProperties: false`) and duplicate keys.
pub fn parse_charter_yaml_unchecked(raw: &str) -> Result<Charter, CharterParseError> {
    match serde_yaml_ng::from_str::<Charter>(raw) {
        Ok(charter) => Ok(charter),
        Err(err) => {
            // Distinguish syntactically valid YAML that fails schema decoding
            // from malformed YAML syntax so CLIs can return exit code 1 vs 64.
            if serde_yaml_ng::from_str::<serde_yaml_ng::Value>(raw).is_ok() {
                Err(CharterParseError::Schema {
                    format: "YAML",
                    message: err.to_string(),
                })
            } else {
                Err(CharterParseError::Syntax {
                    format: "YAML",
                    message: err.to_string(),
                })
            }
        }
    }
}

/// Strictly parses and validates a `geometer.charter/1` document from YAML.
pub fn parse_charter_yaml(raw: &str) -> Result<Charter, CharterParseError> {
    let charter = parse_charter_yaml_unchecked(raw)?;
    validate_charter(&charter)?;
    Ok(charter)
}

/// Strictly parses a `geometer.charter/1` document from either JSON or YAML
/// (auto-detected from leading syntax) without running semantic validation yet.
pub fn parse_charter_str_unchecked(raw: &str) -> Result<Charter, CharterParseError> {
    let trimmed = raw.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with('{') {
        parse_charter_json_unchecked(raw)
    } else {
        parse_charter_yaml_unchecked(raw)
    }
}

/// Strictly parses and validates a `geometer.charter/1` document from either
/// JSON or YAML.
pub fn parse_charter_str(raw: &str) -> Result<Charter, CharterParseError> {
    let charter = parse_charter_str_unchecked(raw)?;
    validate_charter(&charter)?;
    Ok(charter)
}

/// Reads and parses a `geometer.charter/1` file (`.json`, `.yaml`, `.yml`, or
/// `.geometer.yaml`) without running semantic validation yet.
pub fn read_charter_file_unchecked(path: &Path) -> Result<Charter, CharterParseError> {
    let raw = fs::read_to_string(path).map_err(|source| CharterParseError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("json") => parse_charter_json_unchecked(&raw),
        Some("yaml" | "yml") => parse_charter_yaml_unchecked(&raw),
        _ => parse_charter_str_unchecked(&raw),
    }
}

/// Reads, parses, and validates a `geometer.charter/1` file (JSON or YAML).
pub fn load_charter_file(path: &Path) -> Result<Charter, CharterParseError> {
    let charter = read_charter_file_unchecked(path)?;
    validate_charter(&charter)?;
    Ok(charter)
}

/// Per-rule verdict reported by Explore / verification evidence.
///
/// Crucially, `Unknown` and `Untested` are distinct from `Pass` and are never
/// promoted to `Pass`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleVerdict {
    /// Rule was exercised and held across all observed executions.
    Pass,
    /// A concrete counterexample broke the rule.
    Fail,
    /// Observation was inconclusive (e.g., missing observer signal or timeout).
    Unknown,
    /// Rule was never exercised during exploration.
    Untested,
}

impl RuleVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Unknown => "unknown",
            Self::Untested => "untested",
        }
    }
}

/// Evaluation outcome for a single rule in a [`ProofSummary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleOutcome {
    pub rule_id: String,
    pub verdict: RuleVerdict,
    #[serde(default)]
    pub detail: Option<String>,
}

/// Summarized evidence from Explore, Guard, and Prove/Reconciliation used to
/// evaluate which `G1`–`G4` assurance level a [`Charter`] has earned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProofSummary {
    /// Optional charter ID bound in the proof. If present, must match `charter.id`.
    #[serde(default)]
    pub charter_id: Option<String>,
    /// Optional charter digest (`sha256:...`). If present, must match `charter.digest()`.
    #[serde(default)]
    pub charter_digest: Option<String>,
    /// Number of Explore crash-test runs completed against this charter.
    #[serde(default)]
    pub explore_runs: u64,
    /// Number of confirmed failures across Explore runs.
    #[serde(default)]
    pub confirmed_failures: u64,
    /// Fault classes exercised during Explore (must cover all `tests.required_faults` for G2).
    #[serde(default)]
    pub exercised_faults: Vec<String>,
    /// Optional explicit tool fidelity (`"simulated"`, `"staging"`, or `"production"`).
    #[serde(default)]
    pub fidelity: Option<String>,
    /// Per-rule verdicts observed during Explore runs.
    #[serde(default)]
    pub rule_outcomes: Vec<RuleOutcome>,
    /// Whether runtime Guard enforcement is active on the production boundary.
    #[serde(default)]
    pub guard_enforced: bool,
    /// Guard operating mode (must be `"enforce"` for G3; `"shadow"` does not qualify).
    #[serde(default)]
    pub guard_mode: Option<String>,
    /// Content digest of the pinned Guard policy bundle.
    #[serde(default)]
    pub guard_policy_digest: Option<String>,
    /// Whether enabled Charter `modules` (memory/privacy) are actively enforced by Guard.
    #[serde(default)]
    pub modules_enforced: bool,
    /// Count of signed evidence packs verified offline by `geo-verify`.
    #[serde(default)]
    pub verified_evidence_packs: u64,
    /// Count of evidence packs that failed verification or were unverifiable.
    #[serde(default)]
    pub unverified_packs: u64,
    /// Signature suite verified on the G4 Proof Envelope (must satisfy `modules.signing.suite`).
    #[serde(default)]
    pub signature_suite: Option<String>,
    /// Whether verified evidence packs were reconciled against `charter.action.system_of_record`.
    #[serde(default)]
    pub reconciled_with_system_of_record: bool,
    /// Optional system of record name reported by the reconciliation job.
    #[serde(default)]
    pub reconciled_system_of_record: Option<String>,
    /// External reconciliation anchor or checkpoint digest (required for G4).
    #[serde(default)]
    pub reconciliation_anchor: Option<String>,
    /// Count of Guard dispatches with no matching receipt in the system of record.
    #[serde(default)]
    pub unmatched_dispatches: u64,
    /// Count of external mutations detected outside the Guard dispatch log.
    #[serde(default)]
    pub external_mutations: u64,
}

/// Result of evaluating a [`Charter`] and optional [`ProofSummary`] against the
/// cumulative `G1`–`G4` assurance ladder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LevelEvaluation {
    /// Highest assurance level earned by the charter and bound evidence.
    pub achieved: AssuranceLevel,
    /// Charter's declared target assurance level.
    pub target_level: AssuranceLevel,
    /// Whether `achieved >= target_level`.
    pub meets_target: bool,
    /// Canonical SHA-256 digest of the evaluated charter.
    pub charter_digest: String,
    /// Concrete requirements still missing to reach the next assurance level.
    pub missing_for_next: Vec<String>,
    /// Required faults or rules that were not proven `Pass` (unexercised, unknown, or missing).
    pub untested_gaps: Vec<String>,
    /// Explicit honesty warnings (unknown verdicts kept as unknown, shadow mode, digest mismatch, simulation fidelity).
    pub honesty_warnings: Vec<String>,
    /// Explicit coverage exclusions copied verbatim from `charter.coverage.exclusions`.
    pub exclusions: Vec<String>,
    /// Required fault classes confirmed as exercised.
    pub exercised_faults: Vec<String>,
    /// Required fault classes still missing from Explore evidence.
    pub missing_faults: Vec<String>,
    /// Rule IDs with verified `Pass` verdicts.
    pub passed_rules: Vec<String>,
    /// Rule IDs with `Fail` verdicts.
    pub failed_rules: Vec<String>,
    /// Rule IDs with `Unknown` or `Untested` verdicts.
    pub unknown_rules: Vec<String>,
}

/// Individual structural or semantic violation in a [`Charter`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CharterError {
    #[error("unsupported charter spec '{found}': expected '{CHARTER_SPEC}'")]
    InvalidSpec { found: String },
    #[error("charter id '{found}' does not match geo/2 id grammar (^[A-Za-z0-9][A-Za-z0-9._:/@+-]{{0,199}}$)")]
    InvalidId { found: String },
    #[error("charter version must be 1..=64 non-whitespace characters")]
    InvalidVersion,
    #[error("charter title must be 3..=200 non-whitespace characters")]
    InvalidTitle,
    #[error("owner.{field} is required and must be non-empty")]
    MissingOwnerField { field: &'static str },
    #[error("action.{field} is required and must be non-empty")]
    MissingActionField { field: &'static str },
    #[error("autonomy.{field} must contain at least one non-empty item")]
    EmptyAutonomyList { field: &'static str },
    #[error("autonomy.{field} contains an empty or whitespace-only item at index {index}")]
    BlankAutonomyItem { field: &'static str, index: usize },
    #[error("modules.memory.scope '{found}' is invalid")]
    InvalidMemoryScope { found: String },
    #[error("modules.memory.max_retention_days must be >= 0 (got {found})")]
    InvalidMemoryRetention { found: i64 },
    #[error("modules.privacy.redact_fields contains an empty item at index {index}")]
    BlankRedactField { index: usize },
    #[error("modules.privacy.evidence_visibility '{found}' is invalid")]
    InvalidPrivacyVisibility { found: String },
    #[error("modules.signing.suite '{found}' is invalid")]
    InvalidSigningSuite { found: String },
    #[error("modules.signing.profile '{found}' is invalid")]
    InvalidSigningProfile { found: String },
    #[error("modules.signing.tee_attestation '{found}' is invalid")]
    InvalidTeeAttestation { found: String },
    #[error("tests.required_faults must contain at least one fault class")]
    NoRequiredFaults,
    #[error("tests.required_faults contains unknown fault class '{found}'")]
    UnknownRequiredFault { found: String },
    #[error("tests.required_faults contains duplicate fault class '{fault}'")]
    DuplicateRequiredFault { fault: String },
    #[error("tests.runner.kind '{found}' is invalid")]
    InvalidRunnerKind { found: String },
    #[error("tests.runner.command must be non-empty")]
    MissingRunnerCommand,
    #[error("tests.runner.timeout_seconds must be >= 1 (got {found})")]
    InvalidRunnerTimeout { found: i64 },
    #[error("coverage.covered_paths must contain at least one non-empty path")]
    NoCoveredPaths,
    #[error("coverage.covered_paths contains an empty item at index {index}")]
    BlankCoveredPath { index: usize },
    #[error("coverage.exclusions must contain at least one non-empty exclusion (Honesty Invariant: no system has zero exclusions)")]
    NoExclusions,
    #[error("coverage.exclusions contains an empty item at index {index}")]
    BlankExclusion { index: usize },
    #[error("target_level G4 requires modules.signing.enabled = true")]
    G4RequiresSigningEnabled,
    #[error("target_level G4 requires a non-empty modules.signing.suite")]
    G4RequiresSigningSuite,
    #[error("hardware primitive configuration error: {detail}")]
    InvalidHardwarePrimitive { detail: String },
}

/// Aggregate error returned when one or more Charter validation checks fail.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("charter validation failed with {} error(s): {}", .0.len(), format_errors(.0))]
pub struct CharterValidationError(pub Vec<CharterError>);

impl CharterValidationError {
    /// Returns the full list of validation errors found.
    pub fn errors(&self) -> &[CharterError] {
        &self.0
    }
}

fn format_errors(errors: &[CharterError]) -> String {
    errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

/// Validates `^[A-Za-z0-9][A-Za-z0-9._:/@+-]{0,199}$`.
fn is_valid_charter_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 200 {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes[1..].iter().all(|&b| {
        b.is_ascii_alphanumeric()
            || matches!(b, b'.' | b'_' | b':' | b'/' | b'@' | b'+' | b'-')
    })
}

/// Validates a [`Charter`] against all normative `geometer.charter/1` schema
/// constraints and Geometer Honesty Invariants.
pub fn validate_charter(charter: &Charter) -> Result<(), CharterValidationError> {
    let mut errors = Vec::new();

    if charter.spec != CHARTER_SPEC {
        errors.push(CharterError::InvalidSpec {
            found: charter.spec.clone(),
        });
    }
    if !is_valid_charter_id(&charter.id) {
        errors.push(CharterError::InvalidId {
            found: charter.id.clone(),
        });
    }

    let version_len = charter.version.chars().count();
    if charter.version.trim().is_empty() || version_len == 0 || version_len > 64 {
        errors.push(CharterError::InvalidVersion);
    }

    let title_len = charter.title.chars().count();
    if charter.title.trim().is_empty() || !(3..=200).contains(&title_len) {
        errors.push(CharterError::InvalidTitle);
    }

    // Owner
    if charter.owner.role.trim().is_empty() {
        errors.push(CharterError::MissingOwnerField { field: "role" });
    }
    if charter.owner.approval_system.trim().is_empty() {
        errors.push(CharterError::MissingOwnerField {
            field: "approval_system",
        });
    }
    if charter.owner.contact.trim().is_empty() {
        errors.push(CharterError::MissingOwnerField { field: "contact" });
    }

    // Action
    if charter.action.name.trim().is_empty() {
        errors.push(CharterError::MissingActionField { field: "name" });
    }
    if charter.action.target.trim().is_empty() {
        errors.push(CharterError::MissingActionField { field: "target" });
    }
    if charter.action.system_of_record.trim().is_empty() {
        errors.push(CharterError::MissingActionField {
            field: "system_of_record",
        });
    }
    if charter.action.description.trim().is_empty() {
        errors.push(CharterError::MissingActionField {
            field: "description",
        });
    }

    // Autonomy
    if charter.autonomy.allow.is_empty() {
        errors.push(CharterError::EmptyAutonomyList { field: "allow" });
    } else {
        for (index, item) in charter.autonomy.allow.iter().enumerate() {
            if item.trim().is_empty() {
                errors.push(CharterError::BlankAutonomyItem {
                    field: "allow",
                    index,
                });
            }
        }
    }
    for (index, item) in charter.autonomy.require_human.iter().enumerate() {
        if item.trim().is_empty() {
            errors.push(CharterError::BlankAutonomyItem {
                field: "require_human",
                index,
            });
        }
    }
    if charter.autonomy.forbid.is_empty() {
        errors.push(CharterError::EmptyAutonomyList { field: "forbid" });
    } else {
        for (index, item) in charter.autonomy.forbid.iter().enumerate() {
            if item.trim().is_empty() {
                errors.push(CharterError::BlankAutonomyItem {
                    field: "forbid",
                    index,
                });
            }
        }
    }

    // Optional ADR-0072 hardware-inspired authority primitives
    if let Some(simplex) = &charter.autonomy.simplex_fallback {
        if simplex.target.trim().is_empty() {
            errors.push(CharterError::InvalidHardwarePrimitive {
                detail: "autonomy.simplex_fallback.target must be non-empty".into(),
            });
        }
        if !ALLOWED_FALLBACK_MODES.contains(&simplex.mode.as_str()) {
            errors.push(CharterError::InvalidHardwarePrimitive {
                detail: format!("autonomy.simplex_fallback.mode '{}' is invalid", simplex.mode),
            });
        }
        if simplex.triggers.is_empty() {
            errors.push(CharterError::InvalidHardwarePrimitive {
                detail: "autonomy.simplex_fallback.triggers must contain at least one trigger".into(),
            });
        } else {
            let mut seen = BTreeSet::new();
            for t in &simplex.triggers {
                if !ALLOWED_FALLBACK_TRIGGERS.contains(&t.as_str()) {
                    errors.push(CharterError::InvalidHardwarePrimitive {
                        detail: format!("autonomy.simplex_fallback.triggers contains invalid trigger '{t}'"),
                    });
                }
                if !seen.insert(t.as_str()) {
                    errors.push(CharterError::InvalidHardwarePrimitive {
                        detail: format!("autonomy.simplex_fallback.triggers contains duplicate trigger '{t}'"),
                    });
                }
            }
        }
        if let Some(desc) = &simplex.description
            && desc.trim().is_empty()
        {
            errors.push(CharterError::InvalidHardwarePrimitive {
                detail: "autonomy.simplex_fallback.description must be non-whitespace".into(),
            });
        }
    }

    if let Some(hw) = &charter.autonomy.hardware_approval {
        match &hw.methods {
            Some(methods) => {
                if methods.is_empty() {
                    errors.push(CharterError::InvalidHardwarePrimitive {
                        detail: "autonomy.hardware_approval.methods must be non-empty when present".into(),
                    });
                }
                let mut seen = BTreeSet::new();
                for m in methods {
                    if !ALLOWED_HARDWARE_APPROVAL_METHODS.contains(&m.as_str()) {
                        errors.push(CharterError::InvalidHardwarePrimitive {
                            detail: format!("autonomy.hardware_approval.methods contains invalid method '{m}'"),
                        });
                    }
                    if !seen.insert(m.as_str()) {
                        errors.push(CharterError::InvalidHardwarePrimitive {
                            detail: format!("autonomy.hardware_approval.methods contains duplicate method '{m}'"),
                        });
                    }
                }
            }
            None if hw.required => {
                errors.push(CharterError::InvalidHardwarePrimitive {
                    detail: "autonomy.hardware_approval.methods must be non-empty when required is true".into(),
                });
            }
            None => {}
        }
        if let Some(rp) = &hw.rp_id
            && rp.trim().is_empty()
        {
            errors.push(CharterError::InvalidHardwarePrimitive {
                detail: "autonomy.hardware_approval.rp_id must be non-whitespace".into(),
            });
        }
    }

    if let Some(leases) = &charter.leases {
        if let Some(d) = leases.default_ttl_seconds
            && d < 1
        {
            errors.push(CharterError::InvalidHardwarePrimitive {
                detail: format!("leases.default_ttl_seconds must be >= 1 (got {d})"),
            });
        }
        if let Some(m) = leases.max_ttl_seconds
            && m < 1
        {
            errors.push(CharterError::InvalidHardwarePrimitive {
                detail: format!("leases.max_ttl_seconds must be >= 1 (got {m})"),
            });
        }
        if let (Some(d), Some(m)) = (leases.default_ttl_seconds, leases.max_ttl_seconds)
            && d > m
        {
            errors.push(CharterError::InvalidHardwarePrimitive {
                detail: format!("leases.default_ttl_seconds ({d}) must be <= leases.max_ttl_seconds ({m})"),
            });
        }
        if let Some(caps) = &leases.resource_caps {
            for (name, val) in [
                ("currency_minor_units", caps.currency_minor_units),
                ("effect_count", caps.effect_count),
                ("llm_tokens", caps.llm_tokens),
                ("compute_ms", caps.compute_ms),
                ("records_read", caps.records_read),
            ] {
                if let Some(v) = val
                    && v < 0
                {
                    errors.push(CharterError::InvalidHardwarePrimitive {
                        detail: format!("leases.resource_caps.{name} must be >= 0 (got {v})"),
                    });
                }
            }
        }
    }

    if let Some(fresh) = &charter.freshness
        && fresh.max_staleness_ms < 1
    {
        errors.push(CharterError::InvalidHardwarePrimitive {
            detail: format!("freshness.max_staleness_ms must be >= 1 (got {})", fresh.max_staleness_ms),
        });
    }

    if let Some(cats) = &charter.revocation_categories {
        if cats.is_empty() {
            errors.push(CharterError::InvalidHardwarePrimitive {
                detail: "revocation_categories must be non-empty when present".into(),
            });
        }
        let mut seen = BTreeSet::new();
        for (idx, c) in cats.iter().enumerate() {
            if c.trim().is_empty() {
                errors.push(CharterError::InvalidHardwarePrimitive {
                    detail: format!("revocation_categories[{idx}] must be non-whitespace"),
                });
            }
            if !seen.insert(c.as_str()) {
                errors.push(CharterError::InvalidHardwarePrimitive {
                    detail: format!("revocation_categories contains duplicate category '{c}'"),
                });
            }
        }
    }

    // Optional modules
    if let Some(mem) = &charter.modules.memory {
        if let Some(scope) = &mem.scope
            && !ALLOWED_MEMORY_SCOPES.contains(&scope.as_str())
        {
            errors.push(CharterError::InvalidMemoryScope {
                found: scope.clone(),
            });
        }
        if let Some(days) = mem.max_retention_days
            && days < 0
        {
            errors.push(CharterError::InvalidMemoryRetention { found: days });
        }
    }

    if let Some(priv_mod) = &charter.modules.privacy {
        for (index, field) in priv_mod.redact_fields.iter().enumerate() {
            if field.trim().is_empty() {
                errors.push(CharterError::BlankRedactField { index });
            }
        }
        if let Some(vis) = &priv_mod.evidence_visibility
            && !ALLOWED_PRIVACY_VISIBILITIES.contains(&vis.as_str())
        {
            errors.push(CharterError::InvalidPrivacyVisibility { found: vis.clone() });
        }
    }

    if let Some(sign) = &charter.modules.signing {
        if let Some(suite) = &sign.suite
            && !ALLOWED_SIGNING_SUITES.contains(&suite.as_str())
        {
            errors.push(CharterError::InvalidSigningSuite {
                found: suite.clone(),
            });
        }
        if let Some(profile) = &sign.profile
            && !ALLOWED_SIGNING_PROFILES.contains(&profile.as_str())
        {
            errors.push(CharterError::InvalidSigningProfile {
                found: profile.clone(),
            });
        }
        if let Some(tee) = &sign.tee_attestation
            && !ALLOWED_TEE_ATTESTATIONS.contains(&tee.as_str())
        {
            errors.push(CharterError::InvalidTeeAttestation { found: tee.clone() });
        }
    }

    // Tests
    if charter.tests.required_faults.is_empty() {
        errors.push(CharterError::NoRequiredFaults);
    } else {
        let mut seen_faults = BTreeSet::new();
        for fault in &charter.tests.required_faults {
            if !ALLOWED_FAULTS.contains(&fault.as_str()) {
                errors.push(CharterError::UnknownRequiredFault {
                    found: fault.clone(),
                });
            }
            if !seen_faults.insert(fault.as_str()) {
                errors.push(CharterError::DuplicateRequiredFault {
                    fault: fault.clone(),
                });
            }
        }
    }

    if !ALLOWED_RUNNER_KINDS.contains(&charter.tests.runner.kind.as_str()) {
        errors.push(CharterError::InvalidRunnerKind {
            found: charter.tests.runner.kind.clone(),
        });
    }
    if charter.tests.runner.command.trim().is_empty() {
        errors.push(CharterError::MissingRunnerCommand);
    }
    if let Some(secs) = charter.tests.runner.timeout_seconds
        && secs < 1
    {
        errors.push(CharterError::InvalidRunnerTimeout { found: secs });
    }

    // Coverage (Honesty Boundary)
    if charter.coverage.covered_paths.is_empty() {
        errors.push(CharterError::NoCoveredPaths);
    } else {
        for (index, path) in charter.coverage.covered_paths.iter().enumerate() {
            if path.trim().is_empty() {
                errors.push(CharterError::BlankCoveredPath { index });
            }
        }
    }

    if charter.coverage.exclusions.is_empty() {
        errors.push(CharterError::NoExclusions);
    } else {
        for (index, excl) in charter.coverage.exclusions.iter().enumerate() {
            if excl.trim().is_empty() {
                errors.push(CharterError::BlankExclusion { index });
            }
        }
    }

    // G4 signing invariant
    if charter.target_level == AssuranceLevel::G4Reconciled {
        match &charter.modules.signing {
            Some(sign) if sign.enabled => {
                if sign
                    .suite
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty())
                {
                    errors.push(CharterError::G4RequiresSigningSuite);
                }
            }
            _ => errors.push(CharterError::G4RequiresSigningEnabled),
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(CharterValidationError(errors))
    }
}

/// Evaluates the highest cumulative `G1`–`G4` [`AssuranceLevel`] earned by a
/// [`Charter`] and optional [`ProofSummary`].
///
/// # Epistemic Honesty Rules
/// - Every required fault declared in `charter.tests.required_faults` must be
///   exercised before advancing to G2.
/// - Any rule verdict of [`RuleVerdict::Unknown`], [`RuleVerdict::Untested`],
///   or [`RuleVerdict::Fail`] is **never** promoted to `Pass` and blocks G2.
/// - If `proof` declares a `charter_id` or `charter_digest` that does not match
///   the charter, the proof is treated as unbound and cannot advance past G1.
/// - Guard running in `"shadow"` mode is explicitly reported as non-enforcing
///   and cannot earn G3.
/// - Enabled `modules.memory` or `modules.privacy` controls must be enforced
///   (`modules_enforced = true`) to earn G3.
/// - Any unverified evidence pack, signature suite mismatch, or reconciliation
///   discrepancy blocks G4 and produces an explicit honesty warning.
pub fn evaluate_level(
    charter: &Charter,
    proof: Option<&ProofSummary>,
) -> Result<LevelEvaluation, CharterValidationError> {
    validate_charter(charter)?;

    let charter_digest = charter.digest();
    let exclusions = charter.coverage.exclusions.clone();
    let mut honesty_warnings = Vec::new();
    let mut untested_gaps = Vec::new();
    let mut exercised_faults = Vec::new();
    let mut missing_faults = Vec::new();
    let mut passed_rules = Vec::new();
    let mut failed_rules = Vec::new();
    let mut unknown_rules = Vec::new();

    // Without proof, a valid charter earns G1 Declared and every required fault is an untested gap.
    let Some(proof) = proof else {
        for fault in &charter.tests.required_faults {
            missing_faults.push(fault.clone());
            untested_gaps.push(format!("{} ({fault})", page::fault_name(fault)));
        }
        honesty_warnings.push(
            "No test results are attached. So this shows only what is written down (level G1).".to_string(),
        );
        return Ok(LevelEvaluation {
            achieved: AssuranceLevel::G1Declared,
            target_level: charter.target_level,
            meets_target: AssuranceLevel::G1Declared >= charter.target_level,
            charter_digest,
            missing_for_next: vec![
                format!("Run the tests: {}", charter.tests.runner.command),
                format!(
                    "Test {}, with no failure and no unknown result.",
                    match charter.tests.required_faults.len() {
                        1 => "the situation that the rules name".to_string(),
                        2 => "both situations that the rules name".to_string(),
                        n => format!("all {n} situations that the rules name"),
                    }
                ),
            ],
            untested_gaps,
            honesty_warnings,
            exclusions,
            exercised_faults,
            missing_faults,
            passed_rules,
            failed_rules,
            unknown_rules,
        });
    };

    // Check charter binding before trusting any proof claims.
    let mut binding_mismatch = false;
    if let Some(pid) = proof.charter_id.as_deref()
        && pid.trim() != charter.id.trim()
    {
        binding_mismatch = true;
        honesty_warnings.push(format!(
            "The test results are for the charter '{}', and these rules are '{}'. So the results do not count here.",
            pid, charter.id
        ));
    }
    if let Some(pdigest) = proof.charter_digest.as_deref()
        && pdigest.trim() != charter_digest
    {
        binding_mismatch = true;
        honesty_warnings.push(format!(
            "The rules changed after these tests. The results are for the digest {}, and the digest is now {}.",
            pdigest, charter_digest
        ));
    }

    // Invariant 3: Simulation != Production.
    if let Some(fidelity) = proof.fidelity.as_deref()
        && fidelity.trim().eq_ignore_ascii_case("simulated")
    {
        honesty_warnings.push(
            "The tests ran on simulated systems. They do not show how the live system behaves."
                .to_string(),
        );
    }

    // Check required faults declared in Charter tests.
    let exercised_set: BTreeSet<&str> = proof
        .exercised_faults
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    for fault in &charter.tests.required_faults {
        if exercised_set.contains(fault.as_str()) {
            exercised_faults.push(fault.clone());
        } else {
            missing_faults.push(fault.clone());
            untested_gaps.push(format!("{} ({fault})", page::fault_name(fault)));
        }
    }

    // Index rule outcomes conservatively: Fail > Unknown > Untested > Pass.
    let mut outcome_map: BTreeMap<&str, RuleVerdict> = BTreeMap::new();
    for outcome in &proof.rule_outcomes {
        outcome_map
            .entry(outcome.rule_id.as_str())
            .and_modify(|existing| *existing = merge_conservative(*existing, outcome.verdict))
            .or_insert(outcome.verdict);
    }

    for (rule_id, verdict) in outcome_map {
        match verdict {
            RuleVerdict::Pass => passed_rules.push(rule_id.to_string()),
            RuleVerdict::Fail => failed_rules.push(rule_id.to_string()),
            RuleVerdict::Unknown => {
                unknown_rules.push(rule_id.to_string());
                untested_gaps.push(format!("The rule '{rule_id}' has no clear result."));
                honesty_warnings.push(format!(
                    "The result for the rule '{rule_id}' is unknown. An unknown result never counts as a pass."
                ));
            }
            RuleVerdict::Untested => {
                unknown_rules.push(rule_id.to_string());
                untested_gaps.push(format!("The rule '{rule_id}' was not tested."));
            }
        }
    }

    // Evaluate G2 requirements.
    let mut missing_g2 = Vec::new();
    if binding_mismatch {
        missing_g2.push(
            "Run the tests again with exactly these rules (charter_id and charter_digest)."
                .to_string(),
        );
    }
    if proof.explore_runs == 0 {
        missing_g2.push("Run the tests at least one time (explore_runs).".to_string());
    }
    if proof.confirmed_failures > 0 {
        missing_g2.push(format!(
            "Fix {} that the tests found.",
            page::count(proof.confirmed_failures as usize, "failure")
        ));
    }
    if !missing_faults.is_empty() {
        missing_g2.push(format!(
            "Test what is still open: {}.",
            page::fault_names(&missing_faults)
        ));
    }
    if !failed_rules.is_empty() {
        missing_g2.push(format!("Fix each rule that broke: {}.", failed_rules.join(", ")));
    }
    if !unknown_rules.is_empty() {
        missing_g2.push(format!(
            "Get a clear result for each of these rules: {}.",
            unknown_rules.join(", ")
        ));
    }

    if !missing_g2.is_empty() {
        return Ok(LevelEvaluation {
            achieved: AssuranceLevel::G1Declared,
            target_level: charter.target_level,
            meets_target: AssuranceLevel::G1Declared >= charter.target_level,
            charter_digest,
            missing_for_next: missing_g2,
            untested_gaps,
            honesty_warnings,
            exclusions,
            exercised_faults,
            missing_faults,
            passed_rules,
            failed_rules,
            unknown_rules,
        });
    }

    // G2 achieved. Evaluate G3 requirements.
    let mut missing_g3 = Vec::new();
    let mode_normalized = proof
        .guard_mode
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase());

    if matches!(mode_normalized.as_deref(), Some("shadow")) {
        honesty_warnings.push(
            "Guard only watches at this moment (mode 'shadow'). It does not stop an action, so level G3 is not reached."
                .to_string(),
        );
    }

    if !proof.guard_enforced {
        missing_g3.push("Turn on Geometer Guard, so that it checks each action before it happens (guard_enforced).".to_string());
    }
    if mode_normalized.as_deref() != Some("enforce") {
        missing_g3
            .push("Set Guard to the mode 'enforce' (guard_mode).".to_string());
    }
    if proof
        .guard_policy_digest
        .as_deref()
        .is_none_or(|d| d.trim().is_empty())
    {
        missing_g3
            .push("Record the digest of the rules that Guard uses (guard_policy_digest).".to_string());
    }

    let modules_required = charter.modules.memory.as_ref().is_some_and(|m| m.enabled)
        || charter.modules.privacy.as_ref().is_some_and(|p| p.enabled);
    if modules_required && !proof.modules_enforced {
        missing_g3.push(
            "Let Guard check the rules for memory and privacy too (modules_enforced)."
                .to_string(),
        );
    }

    if !missing_g3.is_empty() {
        return Ok(LevelEvaluation {
            achieved: AssuranceLevel::G2CrashTested,
            target_level: charter.target_level,
            meets_target: AssuranceLevel::G2CrashTested >= charter.target_level,
            charter_digest,
            missing_for_next: missing_g3,
            untested_gaps,
            honesty_warnings,
            exclusions,
            exercised_faults,
            missing_faults,
            passed_rules,
            failed_rules,
            unknown_rules,
        });
    }

    // G3 achieved. Evaluate G4 requirements.
    let mut missing_g4 = Vec::new();
    let signing_enabled = charter.modules.signing.as_ref().is_some_and(|s| s.enabled);
    if !signing_enabled {
        missing_g4.push(
            "Turn on signed results in the rules (modules.signing.enabled)."
                .to_string(),
        );
    }
    if let Some(required_suite) = charter
        .modules
        .signing
        .as_ref()
        .and_then(|s| s.suite.as_deref())
    {
        match proof.signature_suite.as_deref().map(str::trim) {
            Some(actual) if actual == required_suite => {}
            Some(actual) => {
                honesty_warnings.push(format!(
                    "The results are signed with '{actual}', and the rules ask for '{required_suite}' (signature_suite)."
                ));
                missing_g4.push(format!(
                    "Sign the results with '{required_suite}'. They are signed with '{actual}' now."
                ));
            }
            None => {
                missing_g4.push(format!(
                    "Record how the results are signed (signature_suite). The rules ask for '{required_suite}'."
                ));
            }
        }
    }
    if proof.verified_evidence_packs == 0 {
        missing_g4.push(
            "Export at least one signed evidence pack, and check it (verified_evidence_packs)."
                .to_string(),
        );
    }
    if proof.unverified_packs > 0 {
        honesty_warnings.push(format!(
            "{} unverified. Level G4 needs a good check of each one.",
            page::count(proof.unverified_packs as usize, "evidence pack")
        ));
        missing_g4.push(format!(
            "Find out why {} could not be checked.",
            page::count(proof.unverified_packs as usize, "evidence pack")
        ));
    }
    if !proof.reconciled_with_system_of_record {
        missing_g4.push(format!(
            "Compare the results with your own record '{}'.",
            charter.action.system_of_record
        ));
    }
    if let Some(rec_sor) = proof.reconciled_system_of_record.as_deref()
        && rec_sor.trim() != charter.action.system_of_record.trim()
    {
        honesty_warnings.push(format!(
            "The results were compared with '{}', and the rules name '{}' as your own record.",
            rec_sor, charter.action.system_of_record
        ));
        missing_g4.push(format!(
            "Compare the results with the record that the rules name, '{}'.",
            charter.action.system_of_record
        ));
    }
    if proof.unmatched_dispatches > 0 || proof.external_mutations > 0 {
        honesty_warnings.push(format!(
            "Your own record differs: {} without an entry in it, and {} that no action explains.",
            page::count(proof.unmatched_dispatches as usize, "action"),
            page::count(proof.external_mutations as usize, "change")
        ));
        missing_g4.push("Explain each difference between the results and your own record.".to_string());
    }
    if proof
        .reconciliation_anchor
        .as_deref()
        .is_none_or(|a| a.trim().is_empty())
    {
        missing_g4.push(
            "Record the point up to which the results were compared (reconciliation_anchor)."
                .to_string(),
        );
    }

    if !missing_g4.is_empty() {
        return Ok(LevelEvaluation {
            achieved: AssuranceLevel::G3Guarded,
            target_level: charter.target_level,
            meets_target: AssuranceLevel::G3Guarded >= charter.target_level,
            charter_digest,
            missing_for_next: missing_g4,
            untested_gaps,
            honesty_warnings,
            exclusions,
            exercised_faults,
            missing_faults,
            passed_rules,
            failed_rules,
            unknown_rules,
        });
    }

    Ok(LevelEvaluation {
        achieved: AssuranceLevel::G4Reconciled,
        target_level: charter.target_level,
        meets_target: true,
        charter_digest,
        missing_for_next: Vec::new(),
        untested_gaps,
        honesty_warnings,
        exclusions,
        exercised_faults,
        missing_faults,
        passed_rules,
        failed_rules,
        unknown_rules,
    })
}

/// Combines duplicate verdicts conservatively so Fail/Unknown can never be
/// overwritten by a later Pass.
fn merge_conservative(a: RuleVerdict, b: RuleVerdict) -> RuleVerdict {
    fn rank(v: RuleVerdict) -> u8 {
        match v {
            RuleVerdict::Fail => 3,
            RuleVerdict::Unknown => 2,
            RuleVerdict::Untested => 1,
            RuleVerdict::Pass => 0,
        }
    }
    if rank(b) > rank(a) { b } else { a }
}

/// Plain text of a level evaluation, for a terminal (`geo charter level` and `geo-charter level`).
pub fn format_level_text(charter: &Charter, eval: &LevelEvaluation) -> String {
    let mut out = format!(
        "{} ({})\nLevel reached: {}. The goal is {}.\nDigest: {}\n",
        charter.title,
        charter.id,
        eval.achieved.label(),
        eval.target_level.code(),
        eval.charter_digest
    );
    let next = eval.achieved.next().map_or("", AssuranceLevel::code);
    for (title, lines) in [
        ("What this does not show".to_string(), &eval.honesty_warnings),
        ("Not tested yet".to_string(), &eval.untested_gaps),
        (format!("To reach {next}"), &eval.missing_for_next),
    ] {
        if !lines.is_empty() {
            out.push_str(&format!("\n{title}\n"));
            lines.iter().for_each(|line| out.push_str(&format!("  - {line}\n")));
        }
    }
    out
}

/// Recursively sorts all JSON object keys by UTF-8 byte order for deterministic
/// canonical JSON serialization and digest hashing.
pub(crate) fn canonical_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted_keys: Vec<&String> = map.keys().collect();
            sorted_keys.sort();
            let mut out = Map::with_capacity(map.len());
            for k in sorted_keys {
                out.insert(k.clone(), canonical_json(&map[k]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_json).collect()),
        other => other.clone(),
    }
}

/// Strict HTML entity escaping for text nodes and attribute values.
pub(crate) fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_charter() -> Charter {
        Charter {
            spec: CHARTER_SPEC.to_string(),
            id: "payments.refund-agent".to_string(),
            version: "1.0.0".to_string(),
            title: "Automated Customer Refund Assistant".to_string(),
            owner: CharterOwner {
                role: "Payments Engineering Lead".to_string(),
                approval_system: "GitHub CODEOWNERS + Payments CAB".to_string(),
                contact: "payments-lead@example.com".to_string(),
            },
            action: CharterAction {
                name: "payments.refund".to_string(),
                target: "payments-gateway.internal/v1/refunds".to_string(),
                system_of_record: "payment_provider_settlement_ledger".to_string(),
                description: "Issue a single refund for a verified return request.".to_string(),
            },
            autonomy: AutonomyPolicy {
                allow: vec![
                    "Submit one refund <= 50.00 USD for a verified return with an idempotency key."
                        .to_string(),
                ],
                require_human: vec![
                    "Any refund > 50.00 USD requires call-bound approval from a Payments Reviewer."
                        .to_string(),
                ],
                forbid: vec![
                    "Blindly retrying a refund whose prior response timed out or was lost."
                        .to_string(),
                ],
                on_unknown_outcome: UnknownOutcomePolicy::ReconcileFirst,
                simplex_fallback: None,
                hardware_approval: None,
            },
            modules: CharterModules {
                memory: Some(MemoryModule {
                    enabled: false,
                    scope: Some("none".to_string()),
                    max_retention_days: Some(0),
                    provenance_required: Some(true),
                }),
                privacy: Some(PrivacyModule {
                    enabled: true,
                    redact_fields: vec!["card_pan".to_string(), "customer_email".to_string()],
                    evidence_visibility: Some("restricted_auditor".to_string()),
                    block_secret_egress: Some(true),
                }),
                signing: Some(SigningModule {
                    enabled: true,
                    suite: Some("ed25519+ml-dsa-65".to_string()),
                    profile: Some("core".to_string()),
                    tee_attestation: Some("none".to_string()),
                }),
            },
            tests: CharterTests {
                required_faults: vec![
                    "timeout_after_effect".to_string(),
                    "duplicate_delivery".to_string(),
                    "crash_restart".to_string(),
                ],
                runner: TestRunner {
                    kind: "geometer-explore".to_string(),
                    command: "geometer explore --charter geometer.json".to_string(),
                    doubles_only: Some(true),
                    timeout_seconds: Some(120),
                },
            },
            coverage: CharterCoverage {
                covered_paths: vec![
                    "All HTTP POST /v1/refunds calls routed through payments-guard-gateway"
                        .to_string(),
                ],
                exclusions: vec![
                    "Direct refunds issued manually via the payment provider web dashboard"
                        .to_string(),
                    "Downstream customer bank settlement delays after provider confirmation"
                        .to_string(),
                ],
            },
            target_level: AssuranceLevel::G4Reconciled,
            leases: None,
            freshness: None,
            revocation_categories: None,
        }
    }

    fn passing_g2_proof(charter: &Charter) -> ProofSummary {
        ProofSummary {
            charter_id: Some(charter.id.clone()),
            charter_digest: Some(charter.digest()),
            explore_runs: 3,
            confirmed_failures: 0,
            exercised_faults: charter.tests.required_faults.clone(),
            rule_outcomes: vec![
                RuleOutcome {
                    rule_id: "no-double-refund".to_string(),
                    verdict: RuleVerdict::Pass,
                    detail: None,
                },
                RuleOutcome {
                    rule_id: "cap-refund-amount".to_string(),
                    verdict: RuleVerdict::Pass,
                    detail: None,
                },
            ],
            ..ProofSummary::default()
        }
    }

    #[test]
    fn g1_declared_without_proof() {
        let charter = sample_charter();
        let eval = evaluate_level(&charter, None).expect("valid charter achieves G1");
        assert_eq!(eval.achieved, AssuranceLevel::G1Declared);
        assert_eq!(eval.target_level, AssuranceLevel::G4Reconciled);
        assert!(!eval.meets_target);
        assert_eq!(eval.missing_faults.len(), 3);
        assert_eq!(eval.untested_gaps.len(), 3);
        assert_eq!(eval.exclusions.len(), 2);
        assert!(
            eval.honesty_warnings
                .iter()
                .any(|w| w.contains("No test results are attached"))
        );
    }

    #[test]
    fn g2_crash_tested_requires_all_required_faults() {
        let charter = sample_charter();
        let mut proof = passing_g2_proof(&charter);

        // Missing one required fault blocks G2!
        proof.exercised_faults.pop();
        let partial = evaluate_level(&charter, Some(&proof)).unwrap();
        assert_eq!(partial.achieved, AssuranceLevel::G1Declared);
        assert_eq!(partial.missing_faults, vec!["crash_restart".to_string()]);

        // Exercising all required faults earns G2.
        proof.exercised_faults.push("crash_restart".to_string());
        let g2 = evaluate_level(&charter, Some(&proof)).unwrap();
        assert_eq!(g2.achieved, AssuranceLevel::G2CrashTested);
        assert!(g2.untested_gaps.is_empty());
        assert_eq!(g2.exercised_faults.len(), 3);
        assert!(g2.missing_for_next.iter().any(|m| m.contains("enforce")));
    }

    #[test]
    fn g3_guarded_requires_enforce_mode_policy_digest_and_enabled_modules() {
        let charter = sample_charter();
        let mut proof = passing_g2_proof(&charter);
        proof.guard_enforced = true;
        proof.guard_mode = Some("shadow".to_string());
        proof.guard_policy_digest = Some("sha256:abcd".to_string());
        proof.modules_enforced = true;

        // Shadow mode must NOT earn G3 and must emit an honesty warning.
        let shadow_eval = evaluate_level(&charter, Some(&proof)).unwrap();
        assert_eq!(shadow_eval.achieved, AssuranceLevel::G2CrashTested);
        assert!(
            shadow_eval
                .honesty_warnings
                .iter()
                .any(|w| w.contains("shadow"))
        );

        // Enforce mode without modules_enforced (privacy is enabled) stays at G2.
        proof.guard_mode = Some("enforce".to_string());
        proof.modules_enforced = false;
        let unguarded_mod = evaluate_level(&charter, Some(&proof)).unwrap();
        assert_eq!(unguarded_mod.achieved, AssuranceLevel::G2CrashTested);
        assert!(
            unguarded_mod
                .missing_for_next
                .iter()
                .any(|m| m.contains("modules_enforced"))
        );

        // Switching modules_enforced to true earns G3.
        proof.modules_enforced = true;
        let g3_eval = evaluate_level(&charter, Some(&proof)).unwrap();
        assert_eq!(g3_eval.achieved, AssuranceLevel::G3Guarded);
        assert!(
            g3_eval
                .missing_for_next
                .iter()
                .any(|m| m.contains("evidence pack"))
        );
    }

    #[test]
    fn g4_reconciled_requires_suite_match_zero_unverified_and_zero_discrepancies() {
        let charter = sample_charter();
        let mut proof = passing_g2_proof(&charter);
        proof.guard_enforced = true;
        proof.guard_mode = Some("enforce".to_string());
        proof.guard_policy_digest = Some("sha256:policy-1234".to_string());
        proof.modules_enforced = true;
        proof.verified_evidence_packs = 5;
        proof.unverified_packs = 1;
        proof.signature_suite = Some("ed25519+ml-dsa-65".to_string());
        proof.reconciled_with_system_of_record = true;
        proof.reconciled_system_of_record = Some("payment_provider_settlement_ledger".to_string());
        proof.reconciliation_anchor = Some("sha256:anchor-9999".to_string());

        // Even 1 unverified pack blocks G4 honestly.
        let blocked = evaluate_level(&charter, Some(&proof)).unwrap();
        assert_eq!(blocked.achieved, AssuranceLevel::G3Guarded);
        assert!(
            blocked
                .honesty_warnings
                .iter()
                .any(|w| w.contains("unverified"))
        );

        // Downgraded signature suite blocks G4 honestly.
        proof.unverified_packs = 0;
        proof.signature_suite = Some("ed25519".to_string());
        let downgraded = evaluate_level(&charter, Some(&proof)).unwrap();
        assert_eq!(downgraded.achieved, AssuranceLevel::G3Guarded);
        assert!(
            downgraded
                .honesty_warnings
                .iter()
                .any(|w| w.contains("signature_suite"))
        );

        // Reconciliation discrepancy blocks G4 honestly.
        proof.signature_suite = Some("ed25519+ml-dsa-65".to_string());
        proof.unmatched_dispatches = 1;
        let discrepant = evaluate_level(&charter, Some(&proof)).unwrap();
        assert_eq!(discrepant.achieved, AssuranceLevel::G3Guarded);

        // Clean reconciled proof earns G4.
        proof.unmatched_dispatches = 0;
        let g4 = evaluate_level(&charter, Some(&proof)).unwrap();
        assert_eq!(g4.achieved, AssuranceLevel::G4Reconciled);
        assert!(g4.meets_target);
        assert!(g4.missing_for_next.is_empty());
        assert!(g4.untested_gaps.is_empty());
        assert!(g4.honesty_warnings.is_empty());
    }

    #[test]
    fn unknown_stays_unknown_and_never_promotes_to_pass() {
        let charter = sample_charter();
        let mut proof = passing_g2_proof(&charter);
        proof.rule_outcomes[1].verdict = RuleVerdict::Unknown;
        proof.rule_outcomes.push(RuleOutcome {
            rule_id: "cap-refund-amount".to_string(),
            verdict: RuleVerdict::Pass,
            detail: Some("later inconclusive pass attempt".to_string()),
        });
        proof.guard_enforced = true;
        proof.guard_mode = Some("enforce".to_string());
        proof.guard_policy_digest = Some("sha256:policy".to_string());
        proof.modules_enforced = true;
        proof.verified_evidence_packs = 10;
        proof.signature_suite = Some("ed25519+ml-dsa-65".to_string());
        proof.reconciled_with_system_of_record = true;
        proof.reconciliation_anchor = Some("sha256:anchor".to_string());

        let eval = evaluate_level(&charter, Some(&proof)).unwrap();
        assert_eq!(eval.achieved, AssuranceLevel::G1Declared);
        assert_eq!(eval.unknown_rules, vec!["cap-refund-amount".to_string()]);
        assert!(
            eval.honesty_warnings
                .iter()
                .any(|w| w.contains("An unknown result never counts as a pass"))
        );
    }

    #[test]
    fn rejects_invalid_spec_empty_exclusions_duplicate_faults_and_g4_without_signing() {
        let mut charter = sample_charter();
        charter.spec = "geometer.charter/999".to_string();
        charter.owner.contact = "   ".to_string();
        charter.coverage.exclusions.clear();
        charter
            .tests
            .required_faults
            .push("duplicate_delivery".to_string());
        charter.modules.signing.as_mut().unwrap().enabled = false;

        let err = validate_charter(&charter).unwrap_err();
        assert!(
            err.errors()
                .iter()
                .any(|e| matches!(e, CharterError::InvalidSpec { .. }))
        );
        assert!(
            err.errors()
                .contains(&CharterError::MissingOwnerField { field: "contact" })
        );
        assert!(err.errors().contains(&CharterError::NoExclusions));
        assert!(
            err.errors()
                .contains(&CharterError::DuplicateRequiredFault {
                    fault: "duplicate_delivery".to_string()
                })
        );
        assert!(
            err.errors()
                .contains(&CharterError::G4RequiresSigningEnabled)
        );
    }

    #[test]
    fn strict_parsers_reject_unknown_fields_and_blind_retry() {
        let valid_json = serde_json::to_string(&sample_charter()).unwrap();
        let with_unknown = valid_json.replacen(
            r#""target_level":"G4""#,
            r#""target_level":"G4","typo_policy":true"#,
            1,
        );
        let err = parse_charter_json(&with_unknown).unwrap_err();
        assert!(err.is_validation_failure());

        let with_blind_retry = valid_json.replacen("reconcile_first", "blind_retry", 1);
        let err = parse_charter_json(&with_blind_retry).unwrap_err();
        assert!(err.is_validation_failure());
    }

    #[test]
    fn digest_mismatch_prevents_advancing_past_g1() {
        let charter = sample_charter();
        let mut proof = passing_g2_proof(&charter);
        proof.charter_digest = Some("sha256:0000000000000000".to_string());

        let eval = evaluate_level(&charter, Some(&proof)).unwrap();
        assert_eq!(eval.achieved, AssuranceLevel::G1Declared);
        assert!(
            eval.honesty_warnings
                .iter()
                .any(|w| w.contains("The rules changed after these tests"))
        );
    }

    #[test]
    fn html_report_renders_and_escapes_untrusted_input() {
        let mut charter = sample_charter();
        charter.title = r#"Refund <script>alert("xss")</script> & Ops 'Agent'"#.to_string();
        charter.owner.contact = "alice+<sec>@example.com".to_string();

        let html = render_review_html(&charter, None).expect("HTML report renders");
        assert!(html.contains("<!DOCTYPE html>"));
        assert!(html.contains("@media print"));
        assert!(html.contains("G1 — Declared"));
        assert!(html.contains(&charter.digest()));
        assert!(!html.contains("<script>alert("));
        assert!(html.contains(
            "&lt;script&gt;alert(&quot;xss&quot;)&lt;/script&gt; &amp; Ops &#x27;Agent&#x27;"
        ));
        assert!(html.contains("alice+&lt;sec&gt;@example.com"));
        // One file: it runs no script and loads nothing from elsewhere.
        for outside in ["<script", "<link", "src=", "url(", "@import"] {
            assert!(!html.contains(outside), "{outside}");
        }
        for words in ["Goes ahead", "Needs approval", "Blocked", "0 of 3 situations tested", "No test results are attached"] {
            assert!(html.contains(words), "{words}");
        }
    }

    #[test]
    fn charter_digest_is_deterministic_sha256() {
        let charter = sample_charter();
        let d1 = charter.digest();
        let d2 = charter.digest();
        assert_eq!(d1, d2);
        assert!(d1.starts_with("sha256:"));
        assert_eq!(d1.len(), 7 + 64);
    }

    #[test]
    fn charter_hardware_primitives_validate_render_and_preserve_canonical_digest() {
        let mut charter = sample_charter();
        charter.autonomy.simplex_fallback = Some(SimplexFallbackConfig {
            target: "payments.orders.reconcile_status".into(),
            mode: "reconcile_lookup".into(),
            triggers: vec!["stale_context".into(), "category_revoked".into()],
            description: Some("Re-check authoritative order record on stale state".into()),
        });
        charter.autonomy.hardware_approval = Some(HardwareApprovalConfig {
            required: true,
            methods: Some(vec!["webauthn_es256".into(), "webauthn_ed25519".into()]),
            rp_id: Some("approvals.example.com".into()),
        });
        charter.leases = Some(CharterLeases {
            default_ttl_seconds: Some(900),
            max_ttl_seconds: Some(3600),
            allow_attenuation: Some(true),
            resource_caps: Some(ResourceCapsConfig {
                currency_minor_units: Some(50_000),
                effect_count: Some(25),
                llm_tokens: Some(200_000),
                compute_ms: None,
                records_read: Some(500),
            }),
        });
        charter.freshness = Some(CharterFreshness {
            max_staleness_ms: 15_000,
            require_snapshot_match: Some(true),
        });
        charter.revocation_categories = Some(vec!["money_movement".into()]);

        validate_charter(&charter).expect("valid charter with ADR-0072 primitives");
        let canonical = String::from_utf8(charter.canonical_json_bytes()).unwrap();
        let reparsed = parse_charter_json(&canonical).expect("reparse canonical");
        assert_eq!(reparsed.digest(), charter.digest());

        let html = render_review_html(&charter, None).expect("HTML report renders");
        assert!(html.contains("Simplex fallback"));
        assert!(html.contains("Hardware approval"));
        assert!(html.contains("Input freshness"));
        assert!(html.contains("Authority leases"));
        assert!(html.contains("Circuit-breaker categories"));

        // Invalid TTL ordering (default > max) must fail validation.
        let mut bad_ttl = charter.clone();
        bad_ttl.leases.as_mut().unwrap().default_ttl_seconds = Some(7200);
        assert!(validate_charter(&bad_ttl).is_err());

        // Hardware approval required without methods must fail validation.
        let mut bad_hw = charter.clone();
        bad_hw.autonomy.hardware_approval.as_mut().unwrap().methods = None;
        assert!(validate_charter(&bad_hw).is_err());
    }
}
