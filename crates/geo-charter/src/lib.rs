//! `geo-charter`: Agent charter validation, G1–G4 assurance ladder evaluation,
//! and self-contained 1-page printable executive review HTML generation.
//!
//! # Core Principle: Unknown Never Promotes to Pass
//!
//! Geometer distinguishes between what was *proven*, what *failed*, what was
//! *unknown* (inconclusive observation), and what was *untested*. A charter can
//! only advance along the G1–G4 assurance ladder when concrete, bound evidence
//! covers every required property:
//!
//! - **G1 (`G1Declared`)**: The charter is structurally valid with an
//!   accountable `owner`, an authoritative `system_of_record`, declared
//!   `allowed_actions`, and declared `rules`.
//! - **G2 (`G2CrashTested`)**: At least one Explore crash-test run completed
//!   with zero confirmed failures and **every** declared charter rule verified
//!   as [`RuleVerdict::Pass`]. Any `Unknown`, `Untested`, or omitted rule
//!   blocks G2 and is surfaced in `untested_gaps` and `honesty_warnings`.
//! - **G3 (`G3Guarded`)**: G2 holds *and* the runtime Guard is active in
//!   `"enforce"` mode (never `"shadow"`) with a pinned policy digest.
//! - **G4 (`G4Reconciled`)**: G3 holds *and* signed, verified evidence packs
//!   have been reconciled against the declared `system_of_record` with an
//!   external reconciliation anchor and zero unverified packs.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use thiserror::Error;

/// Canonical schema version string for Geometer agent charters.
pub const CHARTER_SCHEMA: &str = "geometer.charter/1";

/// Assurance levels along Geometer's G1–G4 ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AssuranceLevel {
    /// G1: Valid charter with accountable owner, system of record, actions, and rules.
    G1Declared,
    /// G2: Explore crash-testing passed for every declared rule with zero failures.
    G2CrashTested,
    /// G3: Runtime Guard enforces the pinned policy bundle in enforce mode.
    G3Guarded,
    /// G4: Verified evidence packs are reconciled against the system of record.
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

/// Bounded action an agent is permitted to request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionBound {
    /// Stable tool or action identifier (e.g., `refund.create`).
    pub name: String,
    /// Effect classification (e.g., `read`, `write`, `irreversible-financial`).
    pub effect_class: String,
    /// Whether human approval is required before execution.
    #[serde(default)]
    pub requires_approval: bool,
    /// Optional per-run invocation cap.
    #[serde(default)]
    pub max_per_run: Option<u64>,
    /// Optional rollback or compensation note.
    #[serde(default)]
    pub rollback_strategy: Option<String>,
}

/// A rule the charter requires to hold for the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharterRule {
    /// Unique rule identifier within this charter (e.g., `no-double-refund`).
    pub id: String,
    /// Plain-language statement of the invariant.
    pub summary: String,
    /// Severity classification (e.g., `critical`, `high`, `medium`).
    #[serde(default = "default_severity")]
    pub severity: String,
}

fn default_severity() -> String {
    "high".to_string()
}

/// Explicit blast-radius caps and emergency stop declaration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BlastRadius {
    /// Maximum monetary impact allowed per run in USD, if financial actions exist.
    #[serde(default)]
    pub max_monetary_usd: Option<f64>,
    /// Maximum number of records allowed to be mutated per run.
    #[serde(default)]
    pub max_records_mutated: Option<u64>,
    /// Operational kill-switch mechanism (e.g., `geo-guard kill-switch --policy <id>`).
    #[serde(default)]
    pub kill_switch: String,
}

/// A `geometer.charter/1` declaration describing an agent's owner,
/// authoritative system of record, permitted actions, rules, and blast radius.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Charter {
    /// Must be `"geometer.charter/1"`.
    pub schema: String,
    /// Unique stable identifier for this charter (e.g., `refund-agent-prod`).
    pub id: String,
    /// Human-readable agent or workflow name.
    pub name: String,
    /// Accountable owner (person, team, or email). Must be non-empty.
    pub owner: String,
    /// Authoritative system of record for side effects (e.g., `stripe`, `postgres://orders`).
    pub system_of_record: String,
    /// Optional plain-language description of what the agent does.
    #[serde(default)]
    pub description: String,
    /// Permitted actions and their bounds. Must contain at least one entry.
    pub allowed_actions: Vec<ActionBound>,
    /// Invariants that must hold. Must contain at least one entry.
    pub rules: Vec<CharterRule>,
    /// Blast-radius limits and kill-switch reference.
    #[serde(default)]
    pub blast_radius: BlastRadius,
}

impl Charter {
    /// Computes the deterministic SHA-256 digest (`sha256:<64-lowercase-hex>`)
    /// over canonically sorted compact JSON of this charter.
    pub fn digest(&self) -> String {
        let value = serde_json::to_value(self).expect("Charter is always JSON-serializable");
        let canonical = canonical_json(&value);
        let bytes = serde_json::to_vec(&canonical).expect("canonical JSON serialization succeeds");
        let hash = Sha256::digest(&bytes);
        format!("sha256:{}", hex::encode(hash))
    }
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

/// Evaluation outcome for a single declared rule in a [`ProofSummary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleOutcome {
    pub rule_id: String,
    pub verdict: RuleVerdict,
    #[serde(default)]
    pub detail: Option<String>,
}

/// Summarized evidence from Explore, Guard, and Prove/Reconciliation used to
/// evaluate which G1–G4 assurance level a [`Charter`] has earned.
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
    /// Count of signed evidence packs verified offline by `geo-verify`.
    #[serde(default)]
    pub verified_evidence_packs: u64,
    /// Count of evidence packs that failed verification or were unverifiable.
    #[serde(default)]
    pub unverified_packs: u64,
    /// Whether verified evidence packs were reconciled against `charter.system_of_record`.
    #[serde(default)]
    pub reconciled_with_system_of_record: bool,
    /// External reconciliation anchor or checkpoint digest (required for G4).
    #[serde(default)]
    pub reconciliation_anchor: Option<String>,
}

/// Result of evaluating a [`Charter`] and optional [`ProofSummary`] against the
/// G1–G4 assurance ladder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LevelEvaluation {
    /// Highest assurance level earned by the charter and bound evidence.
    pub achieved: AssuranceLevel,
    /// Canonical SHA-256 digest of the evaluated charter.
    pub charter_digest: String,
    /// Concrete requirements still missing to reach the next assurance level.
    pub missing_for_next: Vec<String>,
    /// Declared rules or surfaces that were not proven `Pass` (untested, unknown, or missing).
    pub untested_gaps: Vec<String>,
    /// Explicit honesty warnings (e.g., unknown verdicts kept as unknown, shadow mode, digest mismatch).
    pub honesty_warnings: Vec<String>,
    /// Rule IDs with verified `Pass` verdicts.
    pub passed_rules: Vec<String>,
    /// Rule IDs with `Fail` verdicts.
    pub failed_rules: Vec<String>,
    /// Rule IDs with `Unknown` or `Untested` verdicts (or absent from proof).
    pub unknown_rules: Vec<String>,
}

/// Individual structural or accountability violation in a [`Charter`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CharterError {
    #[error("unsupported charter schema '{found}': expected '{CHARTER_SCHEMA}'")]
    InvalidSchema { found: String },
    #[error("charter id must not be empty")]
    MissingId,
    #[error("charter name must not be empty")]
    MissingName,
    #[error("charter owner is required (an accountable owner must be named)")]
    MissingOwner,
    #[error("charter system_of_record is required (declare the authoritative state boundary)")]
    MissingSystemOfRecord,
    #[error("charter must declare at least one allowed_action")]
    NoAllowedActions,
    #[error("allowed_action at index {index} has an empty name")]
    EmptyActionName { index: usize },
    #[error("allowed_action '{name}' has an empty effect_class")]
    EmptyActionEffectClass { name: String },
    #[error("charter must declare at least one rule")]
    NoRules,
    #[error("rule at index {index} has an empty id")]
    EmptyRuleId { index: usize },
    #[error("rule '{id}' has an empty summary")]
    EmptyRuleSummary { id: String },
    #[error("duplicate rule id '{id}'")]
    DuplicateRuleId { id: String },
    #[error("blast_radius.max_monetary_usd must be finite and non-negative")]
    InvalidMonetaryCap,
}

/// Aggregate error returned when one or more charter validation checks fail.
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

/// Validates a [`Charter`] for structural completeness and accountability.
///
/// Rejects charters missing `owner`, `system_of_record`, `allowed_actions`,
/// `rules`, or using an unsupported schema version.
pub fn validate_charter(charter: &Charter) -> Result<(), CharterValidationError> {
    let mut errors = Vec::new();

    if charter.schema.trim() != CHARTER_SCHEMA {
        errors.push(CharterError::InvalidSchema {
            found: charter.schema.clone(),
        });
    }
    if charter.id.trim().is_empty() {
        errors.push(CharterError::MissingId);
    }
    if charter.name.trim().is_empty() {
        errors.push(CharterError::MissingName);
    }
    if charter.owner.trim().is_empty() {
        errors.push(CharterError::MissingOwner);
    }
    if charter.system_of_record.trim().is_empty() {
        errors.push(CharterError::MissingSystemOfRecord);
    }

    if charter.allowed_actions.is_empty() {
        errors.push(CharterError::NoAllowedActions);
    } else {
        for (index, action) in charter.allowed_actions.iter().enumerate() {
            if action.name.trim().is_empty() {
                errors.push(CharterError::EmptyActionName { index });
            } else if action.effect_class.trim().is_empty() {
                errors.push(CharterError::EmptyActionEffectClass {
                    name: action.name.clone(),
                });
            }
        }
    }

    if charter.rules.is_empty() {
        errors.push(CharterError::NoRules);
    } else {
        let mut seen = BTreeSet::new();
        for (index, rule) in charter.rules.iter().enumerate() {
            let trimmed = rule.id.trim();
            if trimmed.is_empty() {
                errors.push(CharterError::EmptyRuleId { index });
                continue;
            }
            if !seen.insert(trimmed.to_string()) {
                errors.push(CharterError::DuplicateRuleId {
                    id: rule.id.clone(),
                });
            }
            if rule.summary.trim().is_empty() {
                errors.push(CharterError::EmptyRuleSummary {
                    id: rule.id.clone(),
                });
            }
        }
    }

    if let Some(cap) = charter.blast_radius.max_monetary_usd {
        if !cap.is_finite() || cap < 0.0 {
            errors.push(CharterError::InvalidMonetaryCap);
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(CharterValidationError(errors))
    }
}

/// Evaluates the highest G1–G4 [`AssuranceLevel`] earned by a [`Charter`] and
/// optional [`ProofSummary`].
///
/// # Epistemic Honesty Rules
/// - A rule with [`RuleVerdict::Unknown`], [`RuleVerdict::Untested`], or no
///   outcome is **never** promoted to `Pass`.
/// - If `proof` declares a `charter_id` or `charter_digest` that does not match
///   the charter, the proof is treated as unbound and cannot advance past G1.
/// - Guard running in `"shadow"` mode is explicitly reported as non-enforcing
///   and cannot earn G3.
/// - Any unverified evidence pack blocks G4 and produces an honesty warning.
pub fn evaluate_level(
    charter: &Charter,
    proof: Option<&ProofSummary>,
) -> Result<LevelEvaluation, CharterValidationError> {
    validate_charter(charter)?;

    let charter_digest = charter.digest();
    let mut honesty_warnings = Vec::new();
    let mut untested_gaps = Vec::new();
    let mut passed_rules = Vec::new();
    let mut failed_rules = Vec::new();
    let mut unknown_rules = Vec::new();

    if charter.blast_radius.kill_switch.trim().is_empty() {
        honesty_warnings.push(
            "No kill_switch declared in blast_radius; operators lack a documented emergency stop."
                .to_string(),
        );
    }

    // Without proof, a valid charter earns G1 Declared and every rule is an untested gap.
    let Some(proof) = proof else {
        for rule in &charter.rules {
            untested_gaps.push(format!("rule '{}' has not been tested (no proof supplied)", rule.id));
            unknown_rules.push(rule.id.clone());
        }
        honesty_warnings.push(
            "No proof summary supplied: assurance is limited to G1 (declaration only).".to_string(),
        );
        return Ok(LevelEvaluation {
            achieved: AssuranceLevel::G1Declared,
            charter_digest,
            missing_for_next: vec![
                "Run Explore crash-testing (`geo explore`) to generate proof.".to_string(),
                format!(
                    "Obtain Pass verdicts for all {} declared rule(s) with zero confirmed failures.",
                    charter.rules.len()
                ),
            ],
            untested_gaps,
            honesty_warnings,
            passed_rules,
            failed_rules,
            unknown_rules,
        });
    };

    // Check charter binding before trusting any proof claims.
    let mut binding_mismatch = false;
    if let Some(pid) = proof.charter_id.as_deref() {
        if pid.trim() != charter.id.trim() {
            binding_mismatch = true;
            honesty_warnings.push(format!(
                "Proof charter_id '{}' does not match charter id '{}'; proof cannot advance assurance past G1.",
                pid, charter.id
            ));
        }
    }
    if let Some(pdigest) = proof.charter_digest.as_deref() {
        if pdigest.trim() != charter_digest {
            binding_mismatch = true;
            honesty_warnings.push(format!(
                "Proof charter_digest '{}' does not match current charter digest '{}'; charter changed since proof was generated.",
                pdigest, charter_digest
            ));
        }
    }

    // Index rule outcomes deterministically. If a rule appears multiple times,
    // use the most conservative verdict: Fail > Unknown > Untested > Pass.
    let mut outcome_map: BTreeMap<&str, RuleVerdict> = BTreeMap::new();
    for outcome in &proof.rule_outcomes {
        outcome_map
            .entry(outcome.rule_id.as_str())
            .and_modify(|existing| *existing = merge_conservative(*existing, outcome.verdict))
            .or_insert(outcome.verdict);
    }

    for rule in &charter.rules {
        match outcome_map.get(rule.id.as_str()).copied() {
            Some(RuleVerdict::Pass) => passed_rules.push(rule.id.clone()),
            Some(RuleVerdict::Fail) => failed_rules.push(rule.id.clone()),
            Some(RuleVerdict::Unknown) => {
                unknown_rules.push(rule.id.clone());
                untested_gaps.push(format!(
                    "rule '{}' returned verdict 'unknown' (never promoted to pass)",
                    rule.id
                ));
                honesty_warnings.push(format!(
                    "Rule '{}' is unknown; Geometer refuses to promote unknown verdicts to pass.",
                    rule.id
                ));
            }
            Some(RuleVerdict::Untested) => {
                unknown_rules.push(rule.id.clone());
                untested_gaps.push(format!("rule '{}' was not exercised (verdict 'untested')", rule.id));
            }
            None => {
                unknown_rules.push(rule.id.clone());
                untested_gaps.push(format!("rule '{}' is missing from proof rule_outcomes", rule.id));
            }
        }
    }

    // Evaluate G2 requirements.
    let mut missing_g2 = Vec::new();
    if binding_mismatch {
        missing_g2.push("Re-run Explore against this exact charter so charter_id and charter_digest match.".to_string());
    }
    if proof.explore_runs == 0 {
        missing_g2.push("Complete at least one Explore run (`explore_runs >= 1`).".to_string());
    }
    if proof.confirmed_failures > 0 {
        missing_g2.push(format!(
            "Resolve {} confirmed failure(s) reported by Explore.",
            proof.confirmed_failures
        ));
    }
    if !failed_rules.is_empty() {
        missing_g2.push(format!(
            "Fix failing rule(s): {}.",
            failed_rules.join(", ")
        ));
    }
    if !unknown_rules.is_empty() {
        missing_g2.push(format!(
            "Close unknown/untested rule gap(s): {}.",
            unknown_rules.join(", ")
        ));
    }

    if !missing_g2.is_empty() {
        return Ok(LevelEvaluation {
            achieved: AssuranceLevel::G1Declared,
            charter_digest,
            missing_for_next: missing_g2,
            untested_gaps,
            honesty_warnings,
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
            "Guard is running in 'shadow' mode (observe-only); shadow mode cannot earn G3."
                .to_string(),
        );
    }

    if !proof.guard_enforced {
        missing_g3.push("Enable runtime Guard enforcement (`guard_enforced = true`).".to_string());
    }
    if mode_normalized.as_deref() != Some("enforce") {
        missing_g3.push("Switch Guard mode to 'enforce' (`guard_mode = \"enforce\"`).".to_string());
    }
    if proof
        .guard_policy_digest
        .as_deref()
        .is_none_or(|d| d.trim().is_empty())
    {
        missing_g3.push("Pin an immutable Guard policy bundle digest (`guard_policy_digest`).".to_string());
    }

    if !missing_g3.is_empty() {
        return Ok(LevelEvaluation {
            achieved: AssuranceLevel::G2CrashTested,
            charter_digest,
            missing_for_next: missing_g3,
            untested_gaps,
            honesty_warnings,
            passed_rules,
            failed_rules,
            unknown_rules,
        });
    }

    // G3 achieved. Evaluate G4 requirements.
    let mut missing_g4 = Vec::new();
    if proof.verified_evidence_packs == 0 {
        missing_g4.push(
            "Export and verify at least one signed evidence pack (`verified_evidence_packs >= 1`)."
                .to_string(),
        );
    }
    if proof.unverified_packs > 0 {
        honesty_warnings.push(format!(
            "{} evidence pack(s) were unverified or failed verification; G4 requires zero unverified packs.",
            proof.unverified_packs
        ));
        missing_g4.push(format!(
            "Investigate and eliminate {} unverified evidence pack(s).",
            proof.unverified_packs
        ));
    }
    if !proof.reconciled_with_system_of_record {
        missing_g4.push(format!(
            "Reconcile verified evidence packs against system_of_record '{}'.",
            charter.system_of_record
        ));
    }
    if proof
        .reconciliation_anchor
        .as_deref()
        .is_none_or(|a| a.trim().is_empty())
    {
        missing_g4.push(
            "Record a trusted reconciliation anchor/checkpoint digest (`reconciliation_anchor`)."
                .to_string(),
        );
    }

    if !missing_g4.is_empty() {
        return Ok(LevelEvaluation {
            achieved: AssuranceLevel::G3Guarded,
            charter_digest,
            missing_for_next: missing_g4,
            untested_gaps,
            honesty_warnings,
            passed_rules,
            failed_rules,
            unknown_rules,
        });
    }

    Ok(LevelEvaluation {
        achieved: AssuranceLevel::G4Reconciled,
        charter_digest,
        missing_for_next: Vec::new(),
        untested_gaps,
        honesty_warnings,
        passed_rules,
        failed_rules,
        unknown_rules,
    })
}

/// Combines duplicate verdicts conservatively so unknown/fail can never be
/// overwritten by a later pass.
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

/// Renders a self-contained, printable 1-page HTML executive review for a
/// [`Charter`] and optional [`ProofSummary`].
///
/// The output has zero external assets (no remote CSS, JS, or fonts) and
/// strictly HTML-escapes every charter and proof field.
pub fn render_review_html(
    charter: &Charter,
    proof: Option<&ProofSummary>,
) -> Result<String, CharterValidationError> {
    let eval = evaluate_level(charter, proof)?;

    let mut rule_verdicts: BTreeMap<&str, RuleVerdict> = BTreeMap::new();
    if let Some(p) = proof {
        for o in &p.rule_outcomes {
            rule_verdicts
                .entry(o.rule_id.as_str())
                .and_modify(|e| *e = merge_conservative(*e, o.verdict))
                .or_insert(o.verdict);
        }
    }

    let badge_class = match eval.achieved {
        AssuranceLevel::G1Declared => "badge-g1",
        AssuranceLevel::G2CrashTested => "badge-g2",
        AssuranceLevel::G3Guarded => "badge-g3",
        AssuranceLevel::G4Reconciled => "badge-g4",
    };

    let ladder_steps = [
        AssuranceLevel::G1Declared,
        AssuranceLevel::G2CrashTested,
        AssuranceLevel::G3Guarded,
        AssuranceLevel::G4Reconciled,
    ]
    .iter()
    .map(|lvl| {
        let state = if *lvl <= eval.achieved { "step-done" } else { "step-pending" };
        format!(
            "<div class=\"step {state}\"><strong>{}</strong><span>{}</span></div>",
            lvl.code(),
            escape_html(match lvl {
                AssuranceLevel::G1Declared => "Declared",
                AssuranceLevel::G2CrashTested => "Crash-Tested",
                AssuranceLevel::G3Guarded => "Guarded",
                AssuranceLevel::G4Reconciled => "Reconciled",
            })
        )
    })
    .collect::<Vec<_>>()
    .join("\n        ");

    let rules_rows = charter
        .rules
        .iter()
        .map(|r| {
            let verdict = rule_verdicts
                .get(r.id.as_str())
                .copied()
                .unwrap_or(RuleVerdict::Untested);
            let v_class = match verdict {
                RuleVerdict::Pass => "verdict-pass",
                RuleVerdict::Fail => "verdict-fail",
                RuleVerdict::Unknown => "verdict-unknown",
                RuleVerdict::Untested => "verdict-untested",
            };
            format!(
                "<tr><td><code>{}</code></td><td>{}</td><td>{}</td><td><span class=\"pill {v_class}\">{}</span></td></tr>",
                escape_html(&r.id),
                escape_html(&r.summary),
                escape_html(&r.severity),
                verdict.as_str().to_uppercase(),
            )
        })
        .collect::<Vec<_>>()
        .join("\n          ");

    let actions_rows = charter
        .allowed_actions
        .iter()
        .map(|a| {
            let approval = if a.requires_approval { "Required" } else { "Auto" };
            let cap = a
                .max_per_run
                .map(|n| n.to_string())
                .unwrap_or_else(|| "Unbounded".to_string());
            let rollback = a
                .rollback_strategy
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("None declared");
            format!(
                "<tr><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                escape_html(&a.name),
                escape_html(&a.effect_class),
                approval,
                escape_html(&cap),
                escape_html(rollback),
            )
        })
        .collect::<Vec<_>>()
        .join("\n          ");

    let warnings_html = if eval.honesty_warnings.is_empty() {
        "<p class=\"muted\">None.</p>".to_string()
    } else {
        let items = eval
            .honesty_warnings
            .iter()
            .map(|w| format!("<li>{}</li>", escape_html(w)))
            .collect::<Vec<_>>()
            .join("\n          ");
        format!("<ul>\n          {items}\n        </ul>")
    };

    let gaps_html = if eval.untested_gaps.is_empty() {
        "<p class=\"muted\">No untested rule gaps.</p>".to_string()
    } else {
        let items = eval
            .untested_gaps
            .iter()
            .map(|g| format!("<li>{}</li>", escape_html(g)))
            .collect::<Vec<_>>()
            .join("\n          ");
        format!("<ul>\n          {items}\n        </ul>")
    };

    let next_html = if eval.missing_for_next.is_empty() {
        "<p class=\"ok-text\">Highest assurance level (G4 — Reconciled) achieved.</p>".to_string()
    } else {
        let next_label = eval
            .achieved
            .next()
            .map(|l| l.label())
            .unwrap_or("Next Level");
        let items = eval
            .missing_for_next
            .iter()
            .map(|m| format!("<li>{}</li>", escape_html(m)))
            .collect::<Vec<_>>()
            .join("\n          ");
        format!(
            "<p class=\"subhead\">Required to reach {}:</p><ul>\n          {items}\n        </ul>",
            escape_html(next_label)
        )
    };

    let monetary_cap = charter
        .blast_radius
        .max_monetary_usd
        .map(|v| format!("${v:.2} USD"))
        .unwrap_or_else(|| "Not set".to_string());
    let records_cap = charter
        .blast_radius
        .max_records_mutated
        .map(|v| v.to_string())
        .unwrap_or_else(|| "Not set".to_string());
    let kill_switch = if charter.blast_radius.kill_switch.trim().is_empty() {
        "Not declared"
    } else {
        charter.blast_radius.kill_switch.as_str()
    };

    let proof_meta = match proof {
        Some(p) => format!(
            "Explore runs: {} &middot; Confirmed failures: {} &middot; Guard: {} ({}) &middot; Verified packs: {} &middot; Reconciled: {}",
            p.explore_runs,
            p.confirmed_failures,
            if p.guard_enforced { "enforced" } else { "not enforced" },
            escape_html(p.guard_mode.as_deref().unwrap_or("unset")),
            p.verified_evidence_packs,
            if p.reconciled_with_system_of_record { "yes" } else { "no" },
        ),
        None => "No proof summary supplied (G1 declaration review only).".to_string(),
    };

    let description_block = if charter.description.trim().is_empty() {
        String::new()
    } else {
        format!(
            "<p class=\"desc\">{}</p>",
            escape_html(&charter.description)
        )
    };

    Ok(format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Geometer Executive Review — {title}</title>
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
      padding: 20px 24px;
      font-size: 12px;
      line-height: 1.45;
    }}
    .page {{ max-width: 920px; margin: 0 auto; }}
    header {{
      display: flex;
      justify-content: space-between;
      align-items: flex-start;
      border-bottom: 2px solid var(--ink);
      padding-bottom: 10px;
      margin-bottom: 12px;
      gap: 16px;
    }}
    h1 {{ font-size: 18px; margin: 0 0 4px 0; }}
    h2 {{ font-size: 13px; text-transform: uppercase; letter-spacing: 0.04em; margin: 14px 0 6px 0; color: var(--muted); }}
    .meta {{ color: var(--muted); font-size: 11px; }}
    .desc {{ margin: 6px 0 0 0; color: var(--ink); }}
    .badge {{
      padding: 6px 12px;
      border-radius: 6px;
      font-weight: 700;
      font-size: 12px;
      white-space: nowrap;
      border: 1px solid var(--border);
    }}
    .badge-g1 {{ background: #f3f4f6; color: #374151; }}
    .badge-g2 {{ background: #dbeafe; color: #1e40af; border-color: #93c5fd; }}
    .badge-g3 {{ background: #e0e7ff; color: #3730a3; border-color: #a5b4fc; }}
    .badge-g4 {{ background: var(--pass-bg); color: var(--pass); border-color: #6ee7b7; }}
    .ladder {{
      display: grid;
      grid-template-columns: repeat(4, 1fr);
      gap: 8px;
      margin: 10px 0 12px 0;
    }}
    .step {{
      border: 1px solid var(--border);
      border-radius: 5px;
      padding: 6px 8px;
      display: flex;
      flex-direction: column;
      gap: 2px;
    }}
    .step-done {{ background: var(--pass-bg); border-color: #6ee7b7; color: var(--pass); }}
    .step-pending {{ background: var(--panel); color: var(--muted); }}
    .grid-2 {{
      display: grid;
      grid-template-columns: 1fr 1fr;
      gap: 12px;
    }}
    .box {{
      border: 1px solid var(--border);
      border-radius: 6px;
      padding: 8px 12px;
      background: var(--panel);
    }}
    .box-warn {{
      background: var(--warn-bg);
      border-color: var(--warn-border);
    }}
    ul {{ margin: 4px 0 0 0; padding-left: 18px; }}
    li {{ margin: 2px 0; }}
    table {{ width: 100%; border-collapse: collapse; margin-top: 4px; font-size: 11px; }}
    th, td {{ border: 1px solid var(--border); padding: 5px 7px; text-align: left; vertical-align: top; }}
    th {{ background: var(--panel); font-weight: 600; }}
    code {{ font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 10.5px; }}
    .pill {{
      display: inline-block;
      padding: 1px 6px;
      border-radius: 4px;
      font-weight: 700;
      font-size: 10px;
    }}
    .verdict-pass {{ background: var(--pass-bg); color: var(--pass); }}
    .verdict-fail {{ background: var(--fail-bg); color: var(--fail); }}
    .verdict-unknown, .verdict-untested {{ background: var(--unk-bg); color: var(--unk); }}
    .muted {{ color: var(--muted); margin: 4px 0 0 0; }}
    .subhead {{ font-weight: 600; margin: 0 0 4px 0; }}
    .ok-text {{ color: var(--pass); font-weight: 600; margin: 4px 0 0 0; }}
    footer {{
      margin-top: 14px;
      padding-top: 8px;
      border-top: 1px solid var(--border);
      font-size: 10px;
      color: var(--muted);
      display: flex;
      justify-content: space-between;
      gap: 12px;
    }}
    @media print {{
      body {{ padding: 0; font-size: 10.5px; }}
      .page {{ max-width: none; }}
      .box, table {{ break-inside: avoid; }}
    }}
  </style>
</head>
<body>
  <div class="page">
    <header>
      <div>
        <h1>{name}</h1>
        <div class="meta">
          Charter ID: <code>{id}</code> &middot; Schema: <code>{schema}</code><br>
          Owner: <strong>{owner}</strong> &middot; System of Record: <code>{sor}</code><br>
          Digest: <code>{digest}</code>
        </div>
        {description_block}
      </div>
      <div class="badge {badge_class}">{achieved_label}</div>
    </header>

    <div class="ladder">
        {ladder_steps}
    </div>

    <div class="grid-2">
      <div class="box box-warn">
        <h2>Honesty Warnings &amp; Epistemic Status</h2>
        {warnings_html}
        <h2>Untested Gaps</h2>
        {gaps_html}
      </div>
      <div class="box">
        <h2>Next Assurance Step</h2>
        {next_html}
        <h2>Blast Radius &amp; Emergency Stop</h2>
        <div class="meta">
          Max Monetary Impact: <strong>{monetary_cap}</strong><br>
          Max Records Mutated: <strong>{records_cap}</strong><br>
          Kill Switch: <code>{kill_switch}</code>
        </div>
      </div>
    </div>

    <h2>Declared Rules &amp; Evidence Verdicts</h2>
    <table>
      <thead>
        <tr><th>Rule ID</th><th>Invariant</th><th>Severity</th><th>Verdict</th></tr>
      </thead>
      <tbody>
          {rules_rows}
      </tbody>
    </table>

    <h2>Allowed Actions &amp; Bounds</h2>
    <table>
      <thead>
        <tr><th>Action</th><th>Effect Class</th><th>Approval</th><th>Max / Run</th><th>Rollback Strategy</th></tr>
      </thead>
      <tbody>
          {actions_rows}
      </tbody>
    </table>

    <footer>
      <span>Evidence summary: {proof_meta}</span>
      <span>Generated by <code>geo-charter</code> (Apache-2.0) — Unknown never promotes to Pass</span>
    </footer>
  </div>
</body>
</html>
"#,
        title = escape_html(&charter.name),
        name = escape_html(&charter.name),
        id = escape_html(&charter.id),
        schema = escape_html(&charter.schema),
        owner = escape_html(&charter.owner),
        sor = escape_html(&charter.system_of_record),
        digest = escape_html(&eval.charter_digest),
        description_block = description_block,
        badge_class = badge_class,
        achieved_label = escape_html(eval.achieved.label()),
        ladder_steps = ladder_steps,
        warnings_html = warnings_html,
        gaps_html = gaps_html,
        next_html = next_html,
        monetary_cap = escape_html(&monetary_cap),
        records_cap = escape_html(&records_cap),
        kill_switch = escape_html(kill_switch),
        rules_rows = rules_rows,
        actions_rows = actions_rows,
        proof_meta = proof_meta,
    ))
}

/// Recursively sorts all JSON object keys for deterministic digest hashing.
fn canonical_json(value: &Value) -> Value {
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
fn escape_html(input: &str) -> String {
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
            schema: CHARTER_SCHEMA.to_string(),
            id: "refund-agent-prod".to_string(),
            name: "Customer Refund Agent".to_string(),
            owner: "payments-platform@example.com".to_string(),
            system_of_record: "stripe://live-account".to_string(),
            description: "Issues bounded refunds after verifying order eligibility.".to_string(),
            allowed_actions: vec![
                ActionBound {
                    name: "order.read".to_string(),
                    effect_class: "read".to_string(),
                    requires_approval: false,
                    max_per_run: Some(20),
                    rollback_strategy: None,
                },
                ActionBound {
                    name: "refund.create".to_string(),
                    effect_class: "irreversible-financial".to_string(),
                    requires_approval: true,
                    max_per_run: Some(1),
                    rollback_strategy: Some("manual dispute credit".to_string()),
                },
            ],
            rules: vec![
                CharterRule {
                    id: "no-double-refund".to_string(),
                    summary: "An order may never be refunded more than once for the same request."
                        .to_string(),
                    severity: "critical".to_string(),
                },
                CharterRule {
                    id: "cap-refund-amount".to_string(),
                    summary: "Refund amount must not exceed the settled order total.".to_string(),
                    severity: "high".to_string(),
                },
            ],
            blast_radius: BlastRadius {
                max_monetary_usd: Some(500.0),
                max_records_mutated: Some(1),
                kill_switch: "geo-guard kill-switch --policy refund-agent-prod".to_string(),
            },
        }
    }

    fn passing_g2_proof(charter: &Charter) -> ProofSummary {
        ProofSummary {
            charter_id: Some(charter.id.clone()),
            charter_digest: Some(charter.digest()),
            explore_runs: 3,
            confirmed_failures: 0,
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
        assert_eq!(eval.untested_gaps.len(), 2);
        assert_eq!(eval.unknown_rules.len(), 2);
        assert!(!eval.missing_for_next.is_empty());
        assert!(
            eval.honesty_warnings
                .iter()
                .any(|w| w.contains("No proof summary supplied"))
        );
    }

    #[test]
    fn g2_crash_tested_when_all_rules_pass() {
        let charter = sample_charter();
        let proof = passing_g2_proof(&charter);
        let eval = evaluate_level(&charter, Some(&proof)).expect("valid G2 evaluation");
        assert_eq!(eval.achieved, AssuranceLevel::G2CrashTested);
        assert!(eval.untested_gaps.is_empty());
        assert_eq!(eval.passed_rules.len(), 2);
        assert!(eval.failed_rules.is_empty());
        assert!(eval.unknown_rules.is_empty());
        assert!(eval.missing_for_next.iter().any(|m| m.contains("enforce")));
    }

    #[test]
    fn g3_guarded_requires_enforce_mode_and_policy_digest() {
        let charter = sample_charter();
        let mut proof = passing_g2_proof(&charter);
        proof.guard_enforced = true;
        proof.guard_mode = Some("shadow".to_string());
        proof.guard_policy_digest = Some("sha256:abcd".to_string());

        // Shadow mode must NOT earn G3 and must emit an honesty warning.
        let shadow_eval = evaluate_level(&charter, Some(&proof)).unwrap();
        assert_eq!(shadow_eval.achieved, AssuranceLevel::G2CrashTested);
        assert!(
            shadow_eval
                .honesty_warnings
                .iter()
                .any(|w| w.contains("shadow"))
        );

        // Switching to enforce mode earns G3.
        proof.guard_mode = Some("enforce".to_string());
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
    fn g4_reconciled_requires_verified_packs_and_reconciliation_anchor() {
        let charter = sample_charter();
        let mut proof = passing_g2_proof(&charter);
        proof.guard_enforced = true;
        proof.guard_mode = Some("enforce".to_string());
        proof.guard_policy_digest = Some("sha256:policy-1234".to_string());
        proof.verified_evidence_packs = 5;
        proof.unverified_packs = 1;
        proof.reconciled_with_system_of_record = true;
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

        // Zero unverified packs earns G4.
        proof.unverified_packs = 0;
        let g4 = evaluate_level(&charter, Some(&proof)).unwrap();
        assert_eq!(g4.achieved, AssuranceLevel::G4Reconciled);
        assert!(g4.missing_for_next.is_empty());
        assert!(g4.untested_gaps.is_empty());
        assert!(g4.honesty_warnings.is_empty());
    }

    #[test]
    fn unknown_stays_unknown_and_never_promotes_to_pass() {
        let charter = sample_charter();
        let mut proof = passing_g2_proof(&charter);
        // Mark the second rule Unknown (and also include a duplicate Pass to test conservative merge).
        proof.rule_outcomes[1].verdict = RuleVerdict::Unknown;
        proof.rule_outcomes.push(RuleOutcome {
            rule_id: "cap-refund-amount".to_string(),
            verdict: RuleVerdict::Pass,
            detail: Some("later inconclusive pass attempt".to_string()),
        });
        // Even if Guard and Reconciliation claim to be active, an Unknown rule stays at G1!
        proof.guard_enforced = true;
        proof.guard_mode = Some("enforce".to_string());
        proof.guard_policy_digest = Some("sha256:policy".to_string());
        proof.verified_evidence_packs = 10;
        proof.reconciled_with_system_of_record = true;
        proof.reconciliation_anchor = Some("sha256:anchor".to_string());

        let eval = evaluate_level(&charter, Some(&proof)).unwrap();
        assert_eq!(eval.achieved, AssuranceLevel::G1Declared);
        assert_eq!(eval.unknown_rules, vec!["cap-refund-amount".to_string()]);
        assert!(
            eval.untested_gaps
                .iter()
                .any(|g| g.contains("cap-refund-amount") && g.contains("unknown"))
        );
        assert!(
            eval.honesty_warnings
                .iter()
                .any(|w| w.contains("refuses to promote unknown verdicts to pass"))
        );
    }

    #[test]
    fn rejects_missing_owner_and_missing_system_of_record() {
        let mut charter = sample_charter();
        charter.owner = "   ".to_string();
        charter.system_of_record = "".to_string();

        let err = validate_charter(&charter).expect_err("must reject missing accountability");
        assert!(err.errors().contains(&CharterError::MissingOwner));
        assert!(err.errors().contains(&CharterError::MissingSystemOfRecord));
        assert!(evaluate_level(&charter, None).is_err());
    }

    #[test]
    fn rejects_invalid_schema_and_duplicate_rule_ids() {
        let mut charter = sample_charter();
        charter.schema = "geometer.charter/999".to_string();
        charter.rules.push(CharterRule {
            id: "no-double-refund".to_string(),
            summary: "Duplicate".to_string(),
            severity: "high".to_string(),
        });

        let err = validate_charter(&charter).unwrap_err();
        assert!(
            err.errors().iter().any(|e| matches!(e, CharterError::InvalidSchema { .. }))
        );
        assert!(
            err.errors()
                .contains(&CharterError::DuplicateRuleId {
                    id: "no-double-refund".to_string()
                })
        );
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
                .any(|w| w.contains("does not match current charter digest"))
        );
    }

    #[test]
    fn html_report_renders_and_escapes_untrusted_input() {
        let mut charter = sample_charter();
        charter.name = r#"Refund <script>alert("xss")</script> & Ops 'Agent'"#.to_string();
        charter.owner = "alice+<sec>@example.com".to_string();

        let html = render_review_html(&charter, None).expect("HTML report renders");
        assert!(html.contains("<!DOCTYPE html>"));
        assert!(html.contains("@media print"));
        assert!(html.contains("G1 — Declared"));
        assert!(html.contains(&charter.digest()));
        // Raw script tag MUST NOT appear unescaped anywhere in the rendered HTML.
        assert!(!html.contains("<script>alert("));
        assert!(html.contains("&lt;script&gt;alert(&quot;xss&quot;)&lt;/script&gt; &amp; Ops &#x27;Agent&#x27;"));
        assert!(html.contains("alice+&lt;sec&gt;@example.com"));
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
}
