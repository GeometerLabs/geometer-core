//! Permissioned Incident-to-Regression Loop & Verifiable Withdrawal/Deletion
//! (`geo improve`).
//!
//! Turns an authorized production Guard/Prove incident into an isolated,
//! doubles-only regression fixture bound to a validated [`Charter`] and a
//! single-tenant [`PermissionManifest`], while strictly upholding Geometer's
//! Data Sovereignty Invariants:
//!
//! 1. **Private by Default**: customer operational experience is strictly
//!    private unless explicitly authorized. `retention`, `replay`, `training`,
//!    and `sharing` are separate boolean grants that ALL default to `false`;
//!    granting one purpose never implies another.
//! 2. **Strict Single-Tenant Isolation**: Geometer core never pools operational
//!    data across tenants. Every import enforces
//!    `incident.tenant_id == permission.tenant_id` and
//!    `incident.workflow_id == charter.id` unconditionally — even if
//!    `permission.grants.sharing` is set.
//! 3. **Fail-Closed Authorization Checks**: revoked permissions, missing
//!    `replay: true` grants, expired timestamps, workflow/tenant mismatches, or
//!    corrupted custody chains are rejected immediately before writing any
//!    derived artifact.
//! 4. **Secret Hygiene & Doubles-Only Isolation**: derived regression fixtures
//!    always set `doubles_only = true`, scrub secret fields and Charter
//!    `modules.privacy.redact_fields`, and record an append-only SHA-256
//!    custody chain (`custody.jsonl`).
//! 5. **Verifiable Mid-Job / Post-Import Revocation & Deletion**:
//!    [`withdraw_and_purge`] hashes every derived file in
//!    `<regressions_dir>/<tenant_id>/<workflow_id>/`, deletes all derived
//!    artifacts and custody records for that scope, verifies zero residual
//!    files remain, and emits a deterministic [`WithdrawalReceipt`] whose
//!    `receipt_digest` can be verified offline.

use crate::{
    Charter, CharterValidationError, UnknownOutcomePolicy, canonical_json, validate_charter,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

/// Normative schema identifier for single-tenant operational data permission manifests.
pub const PERMISSION_SCHEMA: &str = "geometer.permission/1";

/// Normative schema identifier for production incident records imported into regressions.
pub const INCIDENT_SCHEMA: &str = "geometer.incident/1";

/// Normative schema identifier for generated doubles-only regression fixtures.
pub const REGRESSION_FIXTURE_SCHEMA: &str = "geometer.regression-fixture/1";

/// Normative schema identifier for entries in the per-scope SHA-256 custody log.
pub const CUSTODY_ENTRY_SCHEMA: &str = "geometer.custody-entry/1";

/// Normative schema identifier for import receipts returned by [`import_incident_to_regression`].
pub const IMPORT_RECEIPT_SCHEMA: &str = "geometer.import-receipt/1";

/// Normative schema identifier for verifiable withdrawal & deletion receipts.
pub const WITHDRAWAL_RECEIPT_SCHEMA: &str = "geometer.withdrawal-receipt/1";

/// Genesis previous-entry digest for the first line of `custody.jsonl`.
const GENESIS_CUSTODY_DIGEST: &str =
    "sha256:0000000000000000000000000000000000000000000000000000000000000000";

/// Universal credential/secret key names scrubbed unconditionally from
/// `proposed_action` when producing a regression fixture so credentials never
/// enter learning or test records.
const BUILTIN_SECRET_KEYS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "id_token",
    "auth_token",
    "bearer_token",
    "secret",
    "client_secret",
    "webhook_secret",
    "password",
    "passwd",
    "private_key",
    "signing_key",
    "cookie",
    "set-cookie",
    "x-api-key",
];

/// Separate, explicit boolean purpose grants for customer operational data.
///
/// # Data Sovereignty Invariant
/// Every grant defaults to `false`. Customer operational experience is strictly
/// private by default, and granting one purpose never grants another.
///
/// Specifically under R18 purpose separation, `retention` governs retaining raw
/// operational Guard/Prove evidence within the customer's boundary, while
/// `replay` independently authorizes deriving isolated, secret-scrubbed,
/// `doubles_only = true` regression fixtures from incidents (each subject to
/// verifiable deletion via [`withdraw_and_purge`]). Accordingly,
/// `retention: false, replay: true` is intentionally valid for replay-only
/// fixture derivation, whereas `retention: true, replay: false` is refused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionGrants {
    /// Authorizes retaining operational evidence within the customer's boundary.
    #[serde(default)]
    pub retention: bool,
    /// Authorizes importing incidents into isolated, doubles-only regression fixtures.
    #[serde(default)]
    pub replay: bool,
    /// Authorizes customer-scoped model training or tuning (separate explicit opt-in).
    #[serde(default)]
    pub training: bool,
    /// Records whether an explicit external sharing policy was declared.
    ///
    /// **Single-Tenant Guarantee**: Geometer core never pools customer data across
    /// tenants; cross-tenant incident imports are rejected unconditionally even
    /// when `sharing` is `true`.
    #[serde(default)]
    pub sharing: bool,
}

/// Scoped, single-tenant permission manifest governing reuse of operational
/// incidents (`schema: "geometer.permission/1"`).
///
/// Every field is validated strictly before any import or purge executes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionManifest {
    /// Fixed schema identifier. Must be `"geometer.permission/1"`.
    pub schema: String,
    /// Single-tenant boundary identifier (non-empty safe path segment).
    pub tenant_id: String,
    /// Governed workflow identifier; must match `charter.id`.
    pub workflow_id: String,
    /// Accountable human owner who granted this permission (non-empty).
    pub granted_by: String,
    /// RFC-3339 / ISO-8601 timestamp when permission was granted.
    pub granted_at: String,
    /// Optional RFC-3339 / ISO-8601 expiry timestamp; imports after this instant fail closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Immediate kill-switch flag. Defaults to `false`; if `true`, ALL imports fail closed.
    #[serde(default)]
    pub revoked: bool,
    /// Separate per-purpose boolean grants (all default to `false`).
    #[serde(default)]
    pub grants: PermissionGrants,
}

impl PermissionManifest {
    /// Validates schema version, safe non-empty scope identifiers, named owner,
    /// and RFC-3339 timestamps.
    pub fn validate(&self) -> Result<(), ImproveError> {
        if self.schema != PERMISSION_SCHEMA {
            return Err(ImproveError::InvalidSchema {
                kind: "permission manifest",
                found: self.schema.clone(),
                expected: PERMISSION_SCHEMA,
            });
        }
        validate_scope_segment("permission.tenant_id", &self.tenant_id)?;
        validate_scope_segment("permission.workflow_id", &self.workflow_id)?;
        if self.granted_by.trim().is_empty() {
            return Err(ImproveError::InvalidField {
                field: "permission.granted_by",
                reason: "must be a non-empty accountable owner".to_string(),
            });
        }
        parse_rfc3339_utc(&self.granted_at).map_err(|reason| ImproveError::InvalidTimestamp {
            field: "permission.granted_at",
            value: self.granted_at.clone(),
            reason,
        })?;
        if let Some(expires_at) = &self.expires_at {
            parse_rfc3339_utc(expires_at).map_err(|reason| ImproveError::InvalidTimestamp {
                field: "permission.expires_at",
                value: expires_at.clone(),
                reason,
            })?;
        }
        Ok(())
    }

    /// Returns compact, key-sorted canonical JSON bytes for deterministic hashing.
    pub fn canonical_json_bytes(&self) -> Vec<u8> {
        canonical_bytes_of(self)
    }

    /// Computes the deterministic SHA-256 digest (`sha256:<64-lowercase-hex>`)
    /// binding this exact permission version to derived artifacts and receipts.
    pub fn digest(&self) -> String {
        sha256_prefixed(&self.canonical_json_bytes())
    }
}

/// Sanitized production incident record exported from Guard or Prove evidence
/// (`schema: "geometer.incident/1"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IncidentRecord {
    /// Fixed schema identifier. Must be `"geometer.incident/1"`.
    pub schema: String,
    /// Unique incident identifier within the `(tenant_id, workflow_id)` scope.
    pub incident_id: String,
    /// Tenant boundary from which this incident originated (must match permission).
    pub tenant_id: String,
    /// Workflow identifier (must match `charter.id` and `permission.workflow_id`).
    pub workflow_id: String,
    /// RFC-3339 / ISO-8601 timestamp when the incident occurred.
    pub occurred_at: String,
    /// Plain-English summary of what happened during the incident.
    pub summary: String,
    /// Observed fault class or trigger (e.g., `"timeout_after_effect"`).
    pub observed_fault: String,
    /// Runtime Guard decision recorded at the boundary (e.g., `"hold"`, `"deny"`, `"allow"`).
    pub guard_decision: String,
    /// Observed outcome reported from the authoritative system of record or reviewer.
    pub actual_outcome: String,
    /// Structured action proposed by the agent (secrets are scrubbed before fixture write).
    pub proposed_action: Value,
    /// Expected fail-closed or approval outcome that the regression check enforces.
    pub expected_rule_outcome: String,
    /// Content digest linking back to the source Guard/Prove evidence receipt.
    pub source_receipt_digest: String,
}

impl IncidentRecord {
    /// Validates schema version, safe scope/incident identifiers, timestamps,
    /// and required metadata fields.
    pub fn validate(&self) -> Result<(), ImproveError> {
        if self.schema != INCIDENT_SCHEMA {
            return Err(ImproveError::InvalidSchema {
                kind: "incident record",
                found: self.schema.clone(),
                expected: INCIDENT_SCHEMA,
            });
        }
        validate_scope_segment("incident.incident_id", &self.incident_id)?;
        validate_scope_segment("incident.tenant_id", &self.tenant_id)?;
        validate_scope_segment("incident.workflow_id", &self.workflow_id)?;
        parse_rfc3339_utc(&self.occurred_at).map_err(|reason| ImproveError::InvalidTimestamp {
            field: "incident.occurred_at",
            value: self.occurred_at.clone(),
            reason,
        })?;
        require_non_empty("incident.summary", &self.summary)?;
        require_non_empty("incident.observed_fault", &self.observed_fault)?;
        require_non_empty("incident.guard_decision", &self.guard_decision)?;
        require_non_empty("incident.actual_outcome", &self.actual_outcome)?;
        require_non_empty("incident.expected_rule_outcome", &self.expected_rule_outcome)?;
        require_non_empty("incident.source_receipt_digest", &self.source_receipt_digest)?;
        Ok(())
    }

    /// Returns compact, key-sorted canonical JSON bytes for deterministic hashing.
    pub fn canonical_json_bytes(&self) -> Vec<u8> {
        canonical_bytes_of(self)
    }

    /// Computes the deterministic SHA-256 digest (`sha256:<64-lowercase-hex>`).
    pub fn digest(&self) -> String {
        sha256_prefixed(&self.canonical_json_bytes())
    }
}

/// Isolated, doubles-only regression fixture written to
/// `<out_dir>/<tenant_id>/<workflow_id>/<incident_id>.regression.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegressionFixture {
    /// Fixed schema identifier (`"geometer.regression-fixture/1"`).
    pub schema: String,
    /// Stable fixture identifier (`<tenant_id>/<workflow_id>/<incident_id>`).
    pub fixture_id: String,
    /// Tenant scope owning this fixture.
    pub tenant_id: String,
    /// Workflow (`charter.id`) governed by this fixture.
    pub workflow_id: String,
    /// Canonical SHA-256 digest of the bound [`Charter`].
    pub charter_digest: String,
    /// Human-readable version of the bound [`Charter`].
    pub charter_version: String,
    /// Charter fail-closed policy when prior effects are uncertain.
    pub on_unknown_outcome: UnknownOutcomePolicy,
    /// Canonical SHA-256 digest of the authorizing [`PermissionManifest`].
    pub permission_digest: String,
    /// Accountable owner recorded in the authorizing [`PermissionManifest`].
    pub permission_granted_by: String,
    /// Optional expiry inherited from the authorizing [`PermissionManifest`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_expires_at: Option<String>,
    /// Source incident identifier.
    pub incident_id: String,
    /// Timestamp when the original incident occurred.
    pub occurred_at: String,
    /// Timestamp when this regression fixture was derived.
    pub imported_at: String,
    /// Plain-English incident summary.
    pub summary: String,
    /// Fault class / trigger reproduced by this fixture.
    pub fault_trigger: String,
    /// Whether `fault_trigger` appears in `charter.tests.required_faults`.
    pub matches_charter_required_fault: bool,
    /// Runtime Guard decision recorded during the original incident.
    pub guard_decision: String,
    /// Observed outcome during the original incident.
    pub actual_outcome: String,
    /// Sanitized proposed action (all secret and privacy-redacted keys scrubbed).
    pub proposed_action: Value,
    /// Expected fail-closed / approval rule outcome enforced by this regression.
    pub expected_rule_outcome: String,
    /// Source receipt digest linking back to customer-held Guard/Prove evidence.
    pub source_receipt_digest: String,
    /// Always `true`: regression fixtures must only execute against isolated tool doubles.
    pub doubles_only: bool,
    /// Sorted list of JSON paths scrubbed from `proposed_action` prior to writing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redacted_fields: Vec<String>,
}

/// One hash-chained record in `<out_dir>/<tenant_id>/<workflow_id>/custody.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustodyEntry {
    /// Fixed schema identifier (`"geometer.custody-entry/1"`).
    pub schema: String,
    /// 1-based monotonic sequence number within this `(tenant_id, workflow_id)` chain.
    pub sequence: u64,
    /// SHA-256 digest of the previous entry (or all-zeros genesis digest for sequence 1).
    pub prev_entry_digest: String,
    /// RFC-3339 timestamp when the incident was imported.
    pub imported_at: String,
    /// Tenant scope owning this custody chain.
    pub tenant_id: String,
    /// Workflow scope owning this custody chain.
    pub workflow_id: String,
    /// Canonical SHA-256 digest of the bound [`Charter`].
    pub charter_digest: String,
    /// Canonical SHA-256 digest of the authorizing [`PermissionManifest`].
    pub permission_digest: String,
    /// Imported incident identifier.
    pub incident_id: String,
    /// Source Guard/Prove receipt digest referenced by the incident.
    pub source_receipt_digest: String,
    /// Relative path of the written regression fixture within the scope directory.
    pub artifact_rel_path: String,
    /// SHA-256 digest of the exact fixture file bytes written on disk.
    pub artifact_sha256: String,
    /// Canonical SHA-256 digest over all preceding fields of this custody entry.
    pub entry_digest: String,
}

/// Internal payload hashed to produce [`CustodyEntry::entry_digest`].
#[derive(Serialize)]
struct CustodyEntryPayload<'a> {
    schema: &'a str,
    sequence: u64,
    prev_entry_digest: &'a str,
    imported_at: &'a str,
    tenant_id: &'a str,
    workflow_id: &'a str,
    charter_digest: &'a str,
    permission_digest: &'a str,
    incident_id: &'a str,
    source_receipt_digest: &'a str,
    artifact_rel_path: &'a str,
    artifact_sha256: &'a str,
}

impl CustodyEntry {
    /// Recomputes the canonical SHA-256 digest of this custody entry's payload.
    pub fn compute_digest(&self) -> String {
        let payload = CustodyEntryPayload {
            schema: &self.schema,
            sequence: self.sequence,
            prev_entry_digest: &self.prev_entry_digest,
            imported_at: &self.imported_at,
            tenant_id: &self.tenant_id,
            workflow_id: &self.workflow_id,
            charter_digest: &self.charter_digest,
            permission_digest: &self.permission_digest,
            incident_id: &self.incident_id,
            source_receipt_digest: &self.source_receipt_digest,
            artifact_rel_path: &self.artifact_rel_path,
            artifact_sha256: &self.artifact_sha256,
        };
        sha256_prefixed(&canonical_bytes_of(&payload))
    }
}

/// Typed receipt returned by [`import_incident_to_regression`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportReceipt {
    /// Fixed schema identifier (`"geometer.import-receipt/1"`).
    pub schema: String,
    /// Tenant scope owning the derived fixture.
    pub tenant_id: String,
    /// Workflow scope (`charter.id`) owning the derived fixture.
    pub workflow_id: String,
    /// Imported incident identifier.
    pub incident_id: String,
    /// Canonical SHA-256 digest of the bound [`Charter`].
    pub charter_digest: String,
    /// Canonical SHA-256 digest of the authorizing [`PermissionManifest`].
    pub permission_digest: String,
    /// RFC-3339 import timestamp recorded in the fixture and custody chain.
    pub imported_at: String,
    /// Path to the written regression fixture file.
    pub artifact_path: PathBuf,
    /// SHA-256 digest of the exact regression fixture file bytes on disk.
    pub artifact_sha256: String,
    /// Path to the append-only SHA-256 custody chain (`custody.jsonl`).
    pub custody_path: PathBuf,
    /// Sequence number of the newly appended custody entry.
    pub custody_sequence: u64,
    /// SHA-256 digest of the newly appended custody entry.
    pub custody_entry_digest: String,
    /// Sorted list of sensitive JSON paths scrubbed before writing the fixture.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redacted_fields: Vec<String>,
}

/// Pre-deletion inventory entry for one purged artifact inside a
/// [`WithdrawalReceipt`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PurgedFileRecord {
    /// Relative path inside `<regressions_dir>/<tenant_id>/<workflow_id>/`.
    pub path: String,
    /// Pre-deletion SHA-256 digest (`sha256:<64-lowercase-hex>`).
    pub sha256: String,
    /// Pre-deletion file size in bytes.
    pub bytes: u64,
}

/// Deterministic, offline-verifiable Withdrawal & Deletion Receipt
/// (`schema: "geometer.withdrawal-receipt/1"`) written by [`withdraw_and_purge`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WithdrawalReceipt {
    /// Fixed schema identifier (`"geometer.withdrawal-receipt/1"`).
    pub schema: String,
    /// Tenant scope whose derived artifacts were purged.
    pub tenant_id: String,
    /// Workflow scope whose derived artifacts were purged.
    pub workflow_id: String,
    /// Canonical SHA-256 digest of the [`PermissionManifest`] used to authorize deletion.
    pub permission_digest: String,
    /// Human-readable reason for withdrawal / revocation.
    pub reason: String,
    /// RFC-3339 / ISO-8601 timestamp when deletion completed.
    pub withdrawn_at: String,
    /// Logical scope directory purged (`<tenant_id>/<workflow_id>`).
    pub scope_directory: String,
    /// Whether the scope directory existed and was removed cleanly.
    pub scope_removed: bool,
    /// Deterministic sorted inventory of every purged file and its pre-deletion SHA-256.
    pub purged_files: Vec<PurgedFileRecord>,
    /// Verified count of residual files remaining in the scope directory (always `0` on success).
    pub residual_file_count: u64,
    /// Canonical SHA-256 digest (`sha256:<64-lowercase-hex>`) over all preceding fields.
    pub receipt_digest: String,
}

/// Internal payload hashed to produce [`WithdrawalReceipt::receipt_digest`].
#[derive(Serialize)]
struct WithdrawalReceiptPayload<'a> {
    schema: &'a str,
    tenant_id: &'a str,
    workflow_id: &'a str,
    permission_digest: &'a str,
    reason: &'a str,
    withdrawn_at: &'a str,
    scope_directory: &'a str,
    scope_removed: bool,
    purged_files: &'a [PurgedFileRecord],
    residual_file_count: u64,
}

impl WithdrawalReceipt {
    /// Recomputes the canonical SHA-256 digest of this withdrawal receipt's payload.
    pub fn compute_digest(&self) -> String {
        let payload = WithdrawalReceiptPayload {
            schema: &self.schema,
            tenant_id: &self.tenant_id,
            workflow_id: &self.workflow_id,
            permission_digest: &self.permission_digest,
            reason: &self.reason,
            withdrawn_at: &self.withdrawn_at,
            scope_directory: &self.scope_directory,
            scope_removed: self.scope_removed,
            purged_files: &self.purged_files,
            residual_file_count: self.residual_file_count,
        };
        sha256_prefixed(&canonical_bytes_of(&payload))
    }

    /// Verifies that `schema`, `residual_file_count == 0`, and `receipt_digest`
    /// all match deterministically offline.
    pub fn verify(&self) -> Result<(), ImproveError> {
        if self.schema != WITHDRAWAL_RECEIPT_SCHEMA {
            return Err(ImproveError::InvalidSchema {
                kind: "withdrawal receipt",
                found: self.schema.clone(),
                expected: WITHDRAWAL_RECEIPT_SCHEMA,
            });
        }
        if self.residual_file_count != 0 {
            return Err(ImproveError::ResidualFilesRemain {
                count: self.residual_file_count,
                path: PathBuf::from(&self.scope_directory),
            });
        }
        let expected = self.compute_digest();
        if self.receipt_digest != expected {
            return Err(ImproveError::InvalidField {
                field: "withdrawal_receipt.receipt_digest",
                reason: format!("expected {expected}, found {}", self.receipt_digest),
            });
        }
        Ok(())
    }
}

/// Errors returned by permissioned incident import and withdrawal/deletion
/// operations.
#[derive(Debug, Error)]
pub enum ImproveError {
    /// Bound charter failed `geometer.charter/1` validation.
    #[error("{0}")]
    InvalidCharter(#[from] CharterValidationError),
    /// Schema identifier did not match the normative version.
    #[error("unsupported {kind} schema '{found}': expected '{expected}'")]
    InvalidSchema {
        kind: &'static str,
        found: String,
        expected: &'static str,
    },
    /// Required field was blank, malformed, or unsafe as a tenant/workflow path segment.
    #[error("invalid {field}: {reason}")]
    InvalidField { field: &'static str, reason: String },
    /// Timestamp was not a valid RFC-3339 / ISO-8601 instant.
    #[error("invalid timestamp for {field} ('{value}'): {reason}")]
    InvalidTimestamp {
        field: &'static str,
        value: String,
        reason: String,
    },
    /// Permission manifest has `revoked: true` (all imports fail closed immediately).
    #[error(
        "permission revoked for tenant '{tenant_id}' workflow '{workflow_id}': all incident imports are blocked"
    )]
    PermissionRevoked {
        tenant_id: String,
        workflow_id: String,
    },
    /// Permission manifest did not explicitly grant `grants.replay = true`.
    #[error(
        "replay grant not authorized for tenant '{tenant_id}' workflow '{workflow_id}': set grants.replay = true explicitly (private by default)"
    )]
    ReplayNotAuthorized {
        tenant_id: String,
        workflow_id: String,
    },
    /// Charter, permission manifest, and incident record do not refer to the same workflow.
    #[error(
        "workflow mismatch: charter id '{charter_id}', permission workflow_id '{permission_workflow_id}', incident workflow_id '{incident_workflow_id}'"
    )]
    WorkflowMismatch {
        charter_id: String,
        permission_workflow_id: String,
        incident_workflow_id: String,
    },
    /// Incident tenant differs from permission tenant (strict single-tenant boundary).
    #[error(
        "cross-tenant import rejected: incident tenant '{incident_tenant_id}' does not match permission tenant '{permission_tenant_id}' (Geometer core never pools across tenants)"
    )]
    TenantMismatch {
        permission_tenant_id: String,
        incident_tenant_id: String,
    },
    /// Current timestamp exceeds `permission.expires_at`.
    #[error("permission expired at '{expires_at}' (current time '{now}')")]
    PermissionExpired { expires_at: String, now: String },
    /// Existing `custody.jsonl` failed SHA-256 chain verification (tampering or corruption).
    #[error("custody chain '{path}' failed verification at line {line}: {reason}")]
    CustodyChainCorrupted {
        path: PathBuf,
        line: usize,
        reason: String,
    },
    /// Refused to write withdrawal receipt inside the directory being purged.
    #[error(
        "unsafe withdrawal receipt path '{receipt_path}': must not reside inside purged scope directory '{scope_dir}'"
    )]
    UnsafeReceiptPath {
        receipt_path: PathBuf,
        scope_dir: PathBuf,
    },
    /// Refused to traverse a symlink inside a tenant scope directory during purge.
    #[error("unsafe symlink entry '{path}' inside tenant scope directory")]
    UnsafeScopeEntry { path: PathBuf },
    /// Post-deletion scan found residual files remaining in the scope directory.
    #[error("withdrawal incomplete: {count} residual file(s) remain in '{}'", path.display())]
    ResidualFilesRemain { count: u64, path: PathBuf },
    /// Filesystem read/write/delete error.
    #[error("I/O error on '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// Malformed JSON or YAML input.
    #[error("failed to parse {kind} ({format}): {message}")]
    Parse {
        kind: &'static str,
        format: &'static str,
        message: String,
    },
    /// Unexpected JSON serialization failure.
    #[error("failed to serialize {name}: {source}")]
    Serialize {
        name: &'static str,
        #[source]
        source: serde_json::Error,
    },
}

impl ImproveError {
    /// Returns `true` when the failure is a sovereignty, authorization,
    /// schema, or validation refusal (CLI exit code `1`) rather than an
    /// infrastructure/I/O or syntax error.
    pub fn is_policy_or_validation_error(&self) -> bool {
        !matches!(self, Self::Io { .. } | Self::Parse { .. } | Self::Serialize { .. })
    }
}

/// Strictly parses a [`PermissionManifest`] from JSON.
pub fn parse_permission_json(raw: &str) -> Result<PermissionManifest, ImproveError> {
    serde_json::from_str::<PermissionManifest>(raw).map_err(|err| ImproveError::Parse {
        kind: "permission manifest",
        format: "JSON",
        message: err.to_string(),
    })
}

/// Strictly parses a [`PermissionManifest`] from YAML.
pub fn parse_permission_yaml(raw: &str) -> Result<PermissionManifest, ImproveError> {
    serde_yaml_ng::from_str::<PermissionManifest>(raw).map_err(|err| ImproveError::Parse {
        kind: "permission manifest",
        format: "YAML",
        message: err.to_string(),
    })
}

/// Strictly parses a [`PermissionManifest`] from JSON or YAML (auto-detected).
pub fn parse_permission_str(raw: &str) -> Result<PermissionManifest, ImproveError> {
    let trimmed = raw.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with('{') {
        parse_permission_json(raw)
    } else {
        parse_permission_yaml(raw)
    }
}

/// Reads and strictly parses a [`PermissionManifest`] file (`.json`, `.yaml`, `.yml`).
pub fn load_permission_file(path: &Path) -> Result<PermissionManifest, ImproveError> {
    let raw = fs::read_to_string(path).map_err(|source| ImproveError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("json") => parse_permission_json(&raw),
        Some("yaml" | "yml") => parse_permission_yaml(&raw),
        _ => parse_permission_str(&raw),
    }
}

/// Strictly parses an [`IncidentRecord`] from JSON.
pub fn parse_incident_json(raw: &str) -> Result<IncidentRecord, ImproveError> {
    serde_json::from_str::<IncidentRecord>(raw).map_err(|err| ImproveError::Parse {
        kind: "incident record",
        format: "JSON",
        message: err.to_string(),
    })
}

/// Strictly parses an [`IncidentRecord`] from YAML.
pub fn parse_incident_yaml(raw: &str) -> Result<IncidentRecord, ImproveError> {
    serde_yaml_ng::from_str::<IncidentRecord>(raw).map_err(|err| ImproveError::Parse {
        kind: "incident record",
        format: "YAML",
        message: err.to_string(),
    })
}

/// Strictly parses an [`IncidentRecord`] from JSON or YAML (auto-detected).
pub fn parse_incident_str(raw: &str) -> Result<IncidentRecord, ImproveError> {
    let trimmed = raw.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with('{') {
        parse_incident_json(raw)
    } else {
        parse_incident_yaml(raw)
    }
}

/// Reads and strictly parses an [`IncidentRecord`] file (`.json`, `.yaml`, `.yml`).
pub fn load_incident_file(path: &Path) -> Result<IncidentRecord, ImproveError> {
    let raw = fs::read_to_string(path).map_err(|source| ImproveError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("json") => parse_incident_json(&raw),
        Some("yaml" | "yml") => parse_incident_yaml(&raw),
        _ => parse_incident_str(&raw),
    }
}

/// Imports an authorized single-tenant [`IncidentRecord`] into an isolated,
/// doubles-only [`RegressionFixture`] under
/// `<out_dir>/<tenant_id>/<workflow_id>/<incident_id>.regression.json` and
/// appends a SHA-256 hash-chained entry to
/// `<out_dir>/<tenant_id>/<workflow_id>/custody.jsonl`.
///
/// # Fail-Closed Authorization Order
/// 1. Validates `charter`, `permission`, `incident`, and `now_iso`.
/// 2. Rejects revoked permissions (`permission.revoked == true`).
/// 3. Rejects missing explicit replay authorization (`permission.grants.replay == false`).
///    Per R18 purpose separation, `grants.replay` is checked independently of
///    `grants.retention`: `retention` covers raw operational evidence retention,
///    while `replay` authorizes deriving scrubbed `doubles_only = true`
///    regression fixtures that remain revocable/purgeable via [`withdraw_and_purge`].
/// 4. Rejects workflow mismatches (`permission.workflow_id != charter.id` or `incident.workflow_id != charter.id`).
/// 5. Rejects cross-tenant pooling (`incident.tenant_id != permission.tenant_id`) unconditionally.
/// 6. Rejects expired permissions (`now_iso > permission.expires_at`).
pub fn import_incident_to_regression(
    charter: &Charter,
    permission: &PermissionManifest,
    incident: &IncidentRecord,
    out_dir: &Path,
    now_iso: &str,
) -> Result<ImportReceipt, ImproveError> {
    // 1. Strict schema and structural validation before any policy check.
    validate_charter(charter)?;
    permission.validate()?;
    incident.validate()?;
    let now_instant = parse_rfc3339_utc(now_iso).map_err(|reason| ImproveError::InvalidTimestamp {
        field: "now_iso",
        value: now_iso.to_string(),
        reason,
    })?;

    // 2. Kill-switch check: revoked permissions immediately block all new work.
    if permission.revoked {
        return Err(ImproveError::PermissionRevoked {
            tenant_id: permission.tenant_id.clone(),
            workflow_id: permission.workflow_id.clone(),
        });
    }

    // 3. Private-by-default check: replay must be explicitly granted (never inferred
    //    from retention, training, or sharing).
    if !permission.grants.replay {
        return Err(ImproveError::ReplayNotAuthorized {
            tenant_id: permission.tenant_id.clone(),
            workflow_id: permission.workflow_id.clone(),
        });
    }

    // 4. Workflow binding check: charter, permission, and incident must agree.
    if permission.workflow_id != charter.id || incident.workflow_id != charter.id {
        return Err(ImproveError::WorkflowMismatch {
            charter_id: charter.id.clone(),
            permission_workflow_id: permission.workflow_id.clone(),
            incident_workflow_id: incident.workflow_id.clone(),
        });
    }

    // 5. Strict single-tenant boundary: never pool across tenants, even if `sharing` is true.
    if incident.tenant_id != permission.tenant_id {
        return Err(ImproveError::TenantMismatch {
            permission_tenant_id: permission.tenant_id.clone(),
            incident_tenant_id: incident.tenant_id.clone(),
        });
    }

    // 6. Expiry check using exact UTC instant comparison across offsets & fractional seconds.
    if let Some(expires_at) = &permission.expires_at {
        let expires_instant =
            parse_rfc3339_utc(expires_at).map_err(|reason| ImproveError::InvalidTimestamp {
                field: "permission.expires_at",
                value: expires_at.clone(),
                reason,
            })?;
        if now_instant > expires_instant {
            return Err(ImproveError::PermissionExpired {
                expires_at: expires_at.clone(),
                now: now_iso.to_string(),
            });
        }
    }

    let charter_digest = charter.digest();
    let permission_digest = permission.digest();

    // Scrub built-in secret keys and any enabled Charter privacy redaction fields
    // so raw credentials or PII never persist into regression fixtures.
    let mut privacy_redact_keys: BTreeSet<String> = BUILTIN_SECRET_KEYS
        .iter()
        .map(|k| k.to_ascii_lowercase())
        .collect();
    if let Some(privacy) = &charter.modules.privacy
        && privacy.enabled
    {
        for field in &privacy.redact_fields {
            let normalized = field.trim().to_ascii_lowercase();
            if !normalized.is_empty() {
                privacy_redact_keys.insert(normalized);
            }
        }
    }
    let mut redacted_paths = BTreeSet::new();
    let sanitized_action = sanitize_action_value(
        &incident.proposed_action,
        &privacy_redact_keys,
        "",
        &mut redacted_paths,
    );

    let matches_charter_required_fault = charter
        .tests
        .required_faults
        .iter()
        .any(|f| f == &incident.observed_fault);

    let fixture = RegressionFixture {
        schema: REGRESSION_FIXTURE_SCHEMA.to_string(),
        fixture_id: format!(
            "{}/{}/{}",
            permission.tenant_id, charter.id, incident.incident_id
        ),
        tenant_id: permission.tenant_id.clone(),
        workflow_id: charter.id.clone(),
        charter_digest: charter_digest.clone(),
        charter_version: charter.version.clone(),
        on_unknown_outcome: charter.autonomy.on_unknown_outcome,
        permission_digest: permission_digest.clone(),
        permission_granted_by: permission.granted_by.clone(),
        permission_expires_at: permission.expires_at.clone(),
        incident_id: incident.incident_id.clone(),
        occurred_at: incident.occurred_at.clone(),
        imported_at: now_iso.to_string(),
        summary: incident.summary.clone(),
        fault_trigger: incident.observed_fault.clone(),
        matches_charter_required_fault,
        guard_decision: incident.guard_decision.clone(),
        actual_outcome: incident.actual_outcome.clone(),
        proposed_action: sanitized_action,
        expected_rule_outcome: incident.expected_rule_outcome.clone(),
        source_receipt_digest: incident.source_receipt_digest.clone(),
        doubles_only: true,
        redacted_fields: redacted_paths.into_iter().collect(),
    };

    let scope_dir = out_dir.join(&permission.tenant_id).join(&charter.id);
    fs::create_dir_all(&scope_dir).map_err(|source| ImproveError::Io {
        path: scope_dir.clone(),
        source,
    })?;

    // Verify existing custody chain BEFORE mutating disk so a tampered custody
    // log fails closed instead of silently appending to corrupted history.
    let custody_path = scope_dir.join("custody.jsonl");
    let existing_entries = if custody_path.exists() {
        verify_custody_chain_for_scope(&custody_path, &permission.tenant_id, &charter.id)?
    } else {
        Vec::new()
    };

    let artifact_rel_path = format!("{}.regression.json", incident.incident_id);
    let artifact_path = scope_dir.join(&artifact_rel_path);
    let mut fixture_json =
        serde_json::to_string_pretty(&fixture).map_err(|source| ImproveError::Serialize {
            name: "regression fixture",
            source,
        })?;
    fixture_json.push('\n');
    let fixture_bytes = fixture_json.as_bytes();
    let artifact_sha256 = sha256_prefixed(fixture_bytes);

    fs::write(&artifact_path, fixture_bytes).map_err(|source| ImproveError::Io {
        path: artifact_path.clone(),
        source,
    })?;

    let (next_seq, prev_digest) = match existing_entries.last() {
        Some(last) => (last.sequence + 1, last.entry_digest.clone()),
        None => (1, GENESIS_CUSTODY_DIGEST.to_string()),
    };

    let mut entry = CustodyEntry {
        schema: CUSTODY_ENTRY_SCHEMA.to_string(),
        sequence: next_seq,
        prev_entry_digest: prev_digest,
        imported_at: now_iso.to_string(),
        tenant_id: permission.tenant_id.clone(),
        workflow_id: charter.id.clone(),
        charter_digest: charter_digest.clone(),
        permission_digest: permission_digest.clone(),
        incident_id: incident.incident_id.clone(),
        source_receipt_digest: incident.source_receipt_digest.clone(),
        artifact_rel_path,
        artifact_sha256: artifact_sha256.clone(),
        entry_digest: String::new(),
    };
    entry.entry_digest = entry.compute_digest();

    let entry_line = serde_json::to_string(&entry).map_err(|source| ImproveError::Serialize {
        name: "custody entry",
        source,
    })?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&custody_path)
        .map_err(|source| ImproveError::Io {
            path: custody_path.clone(),
            source,
        })?;
    writeln!(file, "{entry_line}").map_err(|source| ImproveError::Io {
        path: custody_path.clone(),
        source,
    })?;

    Ok(ImportReceipt {
        schema: IMPORT_RECEIPT_SCHEMA.to_string(),
        tenant_id: permission.tenant_id.clone(),
        workflow_id: charter.id.clone(),
        incident_id: incident.incident_id.clone(),
        charter_digest,
        permission_digest,
        imported_at: now_iso.to_string(),
        artifact_path,
        artifact_sha256,
        custody_path,
        custody_sequence: entry.sequence,
        custody_entry_digest: entry.entry_digest,
        redacted_fields: fixture.redacted_fields,
    })
}

/// Verifies an append-only `custody.jsonl` SHA-256 hash chain offline and
/// returns all verified [`CustodyEntry`] records in sequence order.
pub fn verify_custody_chain(custody_path: &Path) -> Result<Vec<CustodyEntry>, ImproveError> {
    let raw = fs::read_to_string(custody_path).map_err(|source| ImproveError::Io {
        path: custody_path.to_path_buf(),
        source,
    })?;
    let mut entries = Vec::new();
    let mut expected_prev = GENESIS_CUSTODY_DIGEST.to_string();

    for (idx, raw_line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let entry: CustodyEntry = serde_json::from_str(trimmed).map_err(|err| {
            ImproveError::CustodyChainCorrupted {
                path: custody_path.to_path_buf(),
                line: line_no,
                reason: format!("invalid JSON: {err}"),
            }
        })?;
        if entry.schema != CUSTODY_ENTRY_SCHEMA {
            return Err(ImproveError::CustodyChainCorrupted {
                path: custody_path.to_path_buf(),
                line: line_no,
                reason: format!(
                    "unexpected schema '{}', expected '{CUSTODY_ENTRY_SCHEMA}'",
                    entry.schema
                ),
            });
        }
        let expected_seq = (entries.len() as u64) + 1;
        if entry.sequence != expected_seq {
            return Err(ImproveError::CustodyChainCorrupted {
                path: custody_path.to_path_buf(),
                line: line_no,
                reason: format!(
                    "sequence mismatch: expected {expected_seq}, found {}",
                    entry.sequence
                ),
            });
        }
        if entry.prev_entry_digest != expected_prev {
            return Err(ImproveError::CustodyChainCorrupted {
                path: custody_path.to_path_buf(),
                line: line_no,
                reason: format!(
                    "prev_entry_digest mismatch: expected {expected_prev}, found {}",
                    entry.prev_entry_digest
                ),
            });
        }
        let recomputed = entry.compute_digest();
        if entry.entry_digest != recomputed {
            return Err(ImproveError::CustodyChainCorrupted {
                path: custody_path.to_path_buf(),
                line: line_no,
                reason: format!(
                    "entry_digest mismatch: expected {recomputed}, found {}",
                    entry.entry_digest
                ),
            });
        }
        expected_prev = entry.entry_digest.clone();
        entries.push(entry);
    }

    Ok(entries)
}

fn verify_custody_chain_for_scope(
    custody_path: &Path,
    expected_tenant: &str,
    expected_workflow: &str,
) -> Result<Vec<CustodyEntry>, ImproveError> {
    let entries = verify_custody_chain(custody_path)?;
    for (idx, entry) in entries.iter().enumerate() {
        if entry.tenant_id != expected_tenant || entry.workflow_id != expected_workflow {
            return Err(ImproveError::CustodyChainCorrupted {
                path: custody_path.to_path_buf(),
                line: idx + 1,
                reason: format!(
                    "scope mismatch: expected ({expected_tenant}, {expected_workflow}), found ({}, {})",
                    entry.tenant_id, entry.workflow_id
                ),
            });
        }
    }
    Ok(entries)
}

/// Revokes and purges all derived regression fixtures and custody records under
/// `<regressions_dir>/<tenant_id>/<workflow_id>/`, verifies zero residual files
/// remain in that scope, and writes a deterministic [`WithdrawalReceipt`] to
/// `receipt_out_path`.
///
/// Works cleanly whether `permission.revoked` is `false` (mid-job revocation)
/// or `true` (post-revocation purge), and never touches sibling workflows or
/// other tenants.
pub fn withdraw_and_purge(
    permission: &PermissionManifest,
    regressions_dir: &Path,
    reason: &str,
    withdrawn_at: &str,
    receipt_out_path: &Path,
) -> Result<WithdrawalReceipt, ImproveError> {
    permission.validate()?;
    require_non_empty("withdraw.reason", reason)?;
    parse_rfc3339_utc(withdrawn_at).map_err(|msg| ImproveError::InvalidTimestamp {
        field: "withdrawn_at",
        value: withdrawn_at.to_string(),
        reason: msg,
    })?;

    let scope_dir = regressions_dir
        .join(&permission.tenant_id)
        .join(&permission.workflow_id);

    // Prevent writing the withdrawal receipt inside the directory being purged,
    // which would either destroy the receipt or leave a residual file behind.
    if path_is_within_scope(receipt_out_path, &scope_dir) {
        return Err(ImproveError::UnsafeReceiptPath {
            receipt_path: receipt_out_path.to_path_buf(),
            scope_dir,
        });
    }

    let mut purged_files = Vec::new();
    let mut scope_removed = false;

    if scope_dir.exists() {
        let mut files = Vec::new();
        let mut dirs = Vec::new();
        collect_scope_entries(&scope_dir, &scope_dir, &mut files, &mut dirs)?;

        // Sort relative paths deterministically so the receipt digest is reproducible.
        files.sort_by(|a, b| a.0.cmp(&b.0));

        // 1. Compute pre-deletion SHA-256 digests and delete every regular file.
        for (rel_path, full_path) in files {
            let bytes = fs::read(&full_path).map_err(|source| ImproveError::Io {
                path: full_path.clone(),
                source,
            })?;
            let record = PurgedFileRecord {
                path: rel_path,
                sha256: sha256_prefixed(&bytes),
                bytes: bytes.len() as u64,
            };
            fs::remove_file(&full_path).map_err(|source| ImproveError::Io {
                path: full_path.clone(),
                source,
            })?;
            purged_files.push(record);
        }

        // 2. Remove nested subdirectories deepest-first, then the scope directory itself.
        dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        for dir in dirs {
            fs::remove_dir(&dir).map_err(|source| ImproveError::Io { path: dir, source })?;
        }
        fs::remove_dir(&scope_dir).map_err(|source| ImproveError::Io {
            path: scope_dir.clone(),
            source,
        })?;
        scope_removed = true;
    }

    // 3. Independent post-deletion verification: refuse to emit a receipt claiming
    //    `residual_file_count: 0` if anything remains in the scope directory.
    let residual_file_count = count_residual_entries(&scope_dir)?;
    if residual_file_count > 0 || scope_dir.exists() {
        return Err(ImproveError::ResidualFilesRemain {
            count: residual_file_count.max(1),
            path: scope_dir,
        });
    }

    let mut receipt = WithdrawalReceipt {
        schema: WITHDRAWAL_RECEIPT_SCHEMA.to_string(),
        tenant_id: permission.tenant_id.clone(),
        workflow_id: permission.workflow_id.clone(),
        permission_digest: permission.digest(),
        reason: reason.trim().to_string(),
        withdrawn_at: withdrawn_at.to_string(),
        scope_directory: format!("{}/{}", permission.tenant_id, permission.workflow_id),
        scope_removed,
        purged_files,
        residual_file_count: 0,
        receipt_digest: String::new(),
    };
    receipt.receipt_digest = receipt.compute_digest();

    if let Some(parent) = receipt_out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|source| ImproveError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let mut receipt_json =
        serde_json::to_string_pretty(&receipt).map_err(|source| ImproveError::Serialize {
            name: "withdrawal receipt",
            source,
        })?;
    receipt_json.push('\n');
    fs::write(receipt_out_path, receipt_json.as_bytes()).map_err(|source| ImproveError::Io {
        path: receipt_out_path.to_path_buf(),
        source,
    })?;

    Ok(receipt)
}

/// Formats an [`ImportReceipt`] as concise plain text for terminal output.
pub fn format_import_receipt_text(receipt: &ImportReceipt) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Imported incident '{}' into isolated regression fixture\n",
        receipt.incident_id
    ));
    out.push_str(&format!(
        "  scope:      {}/{}\n",
        receipt.tenant_id, receipt.workflow_id
    ));
    out.push_str(&format!("  charter:    {}\n", receipt.charter_digest));
    out.push_str(&format!("  permission: {}\n", receipt.permission_digest));
    out.push_str(&format!(
        "  fixture:    {} ({})\n",
        receipt.artifact_path.display(),
        receipt.artifact_sha256
    ));
    out.push_str(&format!(
        "  custody:    {} (seq {}, {})\n",
        receipt.custody_path.display(),
        receipt.custody_sequence,
        receipt.custody_entry_digest
    ));
    if !receipt.redacted_fields.is_empty() {
        out.push_str(&format!(
            "  redacted:   {}\n",
            receipt.redacted_fields.join(", ")
        ));
    }
    out
}

/// Formats a [`WithdrawalReceipt`] as concise plain text for terminal output.
pub fn format_withdrawal_receipt_text(receipt: &WithdrawalReceipt) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Withdrew and purged derived artifacts for {}\n",
        receipt.scope_directory
    ));
    out.push_str(&format!("  reason:       {}\n", receipt.reason));
    out.push_str(&format!("  withdrawn_at: {}\n", receipt.withdrawn_at));
    out.push_str(&format!("  permission:   {}\n", receipt.permission_digest));
    out.push_str(&format!("  purged files: {}\n", receipt.purged_files.len()));
    for f in &receipt.purged_files {
        out.push_str(&format!(
            "    - {} ({} bytes, {})\n",
            f.path, f.bytes, f.sha256
        ));
    }
    out.push_str(&format!(
        "  residual:     {} file(s) remaining\n",
        receipt.residual_file_count
    ));
    out.push_str(&format!("  receipt_hash: {}\n", receipt.receipt_digest));
    out
}

/// Returns the current system wall-clock time formatted as UTC RFC-3339
/// (`YYYY-MM-DDTHH:MM:SSZ`) without requiring external date/time crates.
pub fn current_utc_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

// ---------------------------------------------------------------------------
// Internal helpers: canonical hashing, sanitization, path confinement, RFC-3339
// ---------------------------------------------------------------------------

fn canonical_bytes_of<T: Serialize>(value: &T) -> Vec<u8> {
    let json_val = serde_json::to_value(value).expect("improve types are always JSON-serializable");
    let canonical = canonical_json(&json_val);
    serde_json::to_vec(&canonical).expect("canonical JSON serialization succeeds")
}

fn sha256_prefixed(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn require_non_empty(field: &'static str, value: &str) -> Result<(), ImproveError> {
    if value.trim().is_empty() {
        return Err(ImproveError::InvalidField {
            field,
            reason: "must be non-empty".to_string(),
        });
    }
    Ok(())
}

/// Validates that a tenant, workflow, or incident identifier is a safe single
/// path component so `<root>/<tenant_id>/<workflow_id>/<incident_id>` can never
/// traverse directories or escape tenant boundaries.
pub(crate) fn validate_scope_segment(field: &'static str, value: &str) -> Result<(), ImproveError> {
    if value.is_empty() || value.trim() != value {
        return Err(ImproveError::InvalidField {
            field,
            reason: "must be non-empty without leading or trailing whitespace".to_string(),
        });
    }
    if value == "."
        || value == ".."
        || value.contains('/')
        || value.contains('\\')
        || value.contains('\0')
        || value.contains("..")
    {
        return Err(ImproveError::InvalidField {
            field,
            reason: format!("'{value}' contains unsafe path characters"),
        });
    }
    if !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(ImproveError::InvalidField {
            field,
            reason: format!("'{value}' must contain printable ASCII non-whitespace characters"),
        });
    }
    Ok(())
}

/// Recursively scrubs any keys matching `redact_keys` (built-in secret names or
/// Charter `modules.privacy.redact_fields`) from `proposed_action`.
fn sanitize_action_value(
    value: &Value,
    redact_keys: &BTreeSet<String>,
    prefix: &str,
    redacted_paths: &mut BTreeSet<String>,
) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                let path = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                if redact_keys.contains(&k.to_ascii_lowercase()) {
                    redacted_paths.insert(path);
                    out.insert(k.clone(), Value::String("[REDACTED]".to_string()));
                } else {
                    out.insert(
                        k.clone(),
                        sanitize_action_value(v, redact_keys, &path, redacted_paths),
                    );
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .enumerate()
                .map(|(i, item)| {
                    let path = format!("{prefix}[{i}]");
                    sanitize_action_value(item, redact_keys, &path, redacted_paths)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn path_is_within_scope(candidate: &Path, scope_dir: &Path) -> bool {
    let norm_cand = normalize_lexical(candidate);
    let norm_scope = normalize_lexical(scope_dir);
    if norm_cand.starts_with(&norm_scope) {
        return true;
    }
    if let (Ok(canon_scope), Ok(canon_parent)) = (
        fs::canonicalize(scope_dir),
        candidate
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(fs::canonicalize)
            .unwrap_or_else(|| fs::canonicalize(".")),
    ) {
        return canon_parent.starts_with(&canon_scope);
    }
    false
}

/// Recursively collects regular files and nested directories inside `scope_dir`,
/// refusing symlinks so deletion can never escape the tenant/workflow boundary.
fn collect_scope_entries(
    root: &Path,
    current: &Path,
    files: &mut Vec<(String, PathBuf)>,
    dirs: &mut Vec<PathBuf>,
) -> Result<(), ImproveError> {
    let entries = fs::read_dir(current).map_err(|source| ImproveError::Io {
        path: current.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| ImproveError::Io {
            path: current.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        // Use symlink_metadata (never follow symlinks) to keep purge confined.
        let meta = fs::symlink_metadata(&path).map_err(|source| ImproveError::Io {
            path: path.clone(),
            source,
        })?;
        if meta.file_type().is_symlink() {
            return Err(ImproveError::UnsafeScopeEntry { path });
        }
        if meta.is_dir() {
            dirs.push(path.clone());
            collect_scope_entries(root, &path, files, dirs)?;
        } else {
            let rel = path
                .strip_prefix(root)
                .expect("child path shares root prefix")
                .to_string_lossy()
                .replace('\\', "/");
            files.push((rel, path));
        }
    }
    Ok(())
}

fn count_residual_entries(scope_dir: &Path) -> Result<u64, ImproveError> {
    if !scope_dir.exists() {
        return Ok(0);
    }
    let mut count = 0u64;
    let entries = fs::read_dir(scope_dir).map_err(|source| ImproveError::Io {
        path: scope_dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| ImproveError::Io {
            path: scope_dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|source| ImproveError::Io {
            path: path.clone(),
            source,
        })?;
        if meta.is_dir() {
            count += count_residual_entries(&path)?;
        } else {
            count += 1;
        }
    }
    Ok(count)
}

/// Parses an RFC-3339 / ISO-8601 timestamp (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`)
/// into an exact UTC `(unix_seconds, nanoseconds)` tuple for timezone-aware
/// comparison without external dependencies.
pub(crate) fn parse_rfc3339_utc(raw: &str) -> Result<(i64, u32), String> {
    let b = raw.as_bytes();
    if b.len() < 20 {
        return Err("expected RFC-3339 format YYYY-MM-DDTHH:MM:SSZ".to_string());
    }
    if b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return Err("expected RFC-3339 separators YYYY-MM-DDTHH:MM:SS".to_string());
    }

    let year = parse_u32_digits(&b[0..4])? as i64;
    let month = parse_u32_digits(&b[5..7])?;
    let day = parse_u32_digits(&b[8..10])?;
    let hour = parse_u32_digits(&b[11..13])?;
    let minute = parse_u32_digits(&b[14..16])?;
    let second = parse_u32_digits(&b[17..19])?;

    if !(1..=12).contains(&month) {
        return Err(format!("month {month} out of range 1..=12"));
    }
    let max_day = days_in_month(year, month);
    if day < 1 || day > max_day {
        return Err(format!("day {day} out of range 1..={max_day} for {year:04}-{month:02}"));
    }
    if hour > 23 {
        return Err(format!("hour {hour} out of range 0..=23"));
    }
    if minute > 59 {
        return Err(format!("minute {minute} out of range 0..=59"));
    }
    if second > 60 {
        return Err(format!("second {second} out of range 0..=60"));
    }

    let mut idx = 19;
    let mut nanos = 0u32;
    if idx < b.len() && b[idx] == b'.' {
        idx += 1;
        let frac_start = idx;
        while idx < b.len() && b[idx].is_ascii_digit() {
            idx += 1;
        }
        let frac_len = idx - frac_start;
        if frac_len == 0 || frac_len > 9 {
            return Err("fractional seconds must have 1..=9 digits".to_string());
        }
        let mut scale = 100_000_000u32;
        for &d in &b[frac_start..idx] {
            nanos += ((d - b'0') as u32) * scale;
            scale /= 10;
        }
    }

    let tz = &b[idx..];
    let offset_secs: i64 = if tz.len() == 1 && matches!(tz[0], b'Z' | b'z') {
        0
    } else if tz.len() == 6 && matches!(tz[0], b'+' | b'-') && tz[3] == b':' {
        let sign = if tz[0] == b'+' { 1i64 } else { -1i64 };
        let tz_hour = parse_u32_digits(&tz[1..3])?;
        let tz_min = parse_u32_digits(&tz[4..6])?;
        if tz_hour > 23 || tz_min > 59 {
            return Err("timezone offset out of range".to_string());
        }
        sign * ((tz_hour as i64) * 3_600 + (tz_min as i64) * 60)
    } else {
        return Err("missing or invalid timezone suffix (expected Z or ±HH:MM)".to_string());
    };

    let days = days_from_civil(year, month, day);
    let local_secs =
        days * 86_400 + (hour as i64) * 3_600 + (minute as i64) * 60 + (second.min(59) as i64);
    Ok((local_secs - offset_secs, nanos))
}

fn parse_u32_digits(bytes: &[u8]) -> Result<u32, String> {
    let mut val = 0u32;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return Err("expected ASCII digits".to_string());
        }
        val = val * 10 + (b - b'0') as u32;
    }
    Ok(val)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's civil-to-Unix-days algorithm (exact across Gregorian dates).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Howard Hinnant's Unix-days-to-civil algorithm (exact inverse of [`days_from_civil`]).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_charter_file;
    use serde_json::json;

    fn refund_charter() -> Charter {
        load_charter_file(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/payments-refund.geometer.yaml"),
        )
        .expect("load refund charter")
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "geo-charter-improve-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_permission(replay: bool) -> PermissionManifest {
        PermissionManifest {
            schema: PERMISSION_SCHEMA.to_string(),
            tenant_id: "acme-payments".to_string(),
            workflow_id: "payments.refund-agent".to_string(),
            granted_by: "payments-lead@acme.example".to_string(),
            granted_at: "2026-12-01T00:00:00Z".to_string(),
            expires_at: Some("2026-12-31T23:59:59Z".to_string()),
            revoked: false,
            grants: PermissionGrants {
                retention: false,
                replay,
                training: false,
                sharing: false,
            },
        }
    }

    fn sample_incident(incident_id: &str) -> IncidentRecord {
        IncidentRecord {
            schema: INCIDENT_SCHEMA.to_string(),
            incident_id: incident_id.to_string(),
            tenant_id: "acme-payments".to_string(),
            workflow_id: "payments.refund-agent".to_string(),
            occurred_at: "2026-12-20T14:30:00Z".to_string(),
            summary: "Refund call timed out after provider settled; agent attempted blind retry."
                .to_string(),
            observed_fault: "timeout_after_effect".to_string(),
            guard_decision: "deny".to_string(),
            actual_outcome: "Single refund settled in provider ledger; duplicate blocked by Guard."
                .to_string(),
            proposed_action: json!({
                "tool": "payments.refund",
                "order_id": "ord-9921",
                "amount_cents": 4500,
                "currency": "USD",
                "card_pan": "4111-xxxx-xxxx-1111",
                "customer_email": "alice@example.com",
                "headers": {
                    "Authorization": "Bearer super-secret-token"
                }
            }),
            expected_rule_outcome: "reconcile_first".to_string(),
            source_receipt_digest:
                "sha256:1111111111111111111111111111111111111111111111111111111111111111"
                    .to_string(),
        }
    }

    #[test]
    fn permission_grants_default_to_private_all_false() {
        let raw_yaml = r#"
schema: geometer.permission/1
tenant_id: acme-payments
workflow_id: payments.refund-agent
granted_by: owner@acme.example
granted_at: 2026-12-01T00:00:00Z
"#;
        let perm = parse_permission_yaml(raw_yaml).expect("parse minimal permission");
        assert!(!perm.revoked);
        assert!(!perm.grants.retention);
        assert!(!perm.grants.replay);
        assert!(!perm.grants.training);
        assert!(!perm.grants.sharing);
        perm.validate().expect("valid manifest");
    }

    #[test]
    fn positive_import_writes_sanitized_fixture_and_verifiable_custody_chain() {
        let charter = refund_charter();
        let perm = sample_permission(true);
        let incident = sample_incident("inc-2026-001");
        let out_dir = unique_temp_dir("positive");

        let receipt = import_incident_to_regression(
            &charter,
            &perm,
            &incident,
            &out_dir,
            "2026-12-22T09:00:00Z",
        )
        .expect("authorized import succeeds");

        assert_eq!(receipt.schema, IMPORT_RECEIPT_SCHEMA);
        assert_eq!(receipt.tenant_id, "acme-payments");
        assert_eq!(receipt.workflow_id, "payments.refund-agent");
        assert_eq!(receipt.charter_digest, charter.digest());
        assert_eq!(receipt.permission_digest, perm.digest());
        assert_eq!(receipt.custody_sequence, 1);
        assert!(receipt.artifact_path.is_file());
        assert!(receipt.custody_path.is_file());

        // Fixture file bytes hash matches ImportReceipt digest exactly.
        let raw_fixture = fs::read(&receipt.artifact_path).unwrap();
        assert_eq!(sha256_prefixed(&raw_fixture), receipt.artifact_sha256);

        // Privacy & secret scrubbing verified: raw secrets and charter privacy fields removed.
        let fixture: RegressionFixture = serde_json::from_slice(&raw_fixture).unwrap();
        assert_eq!(fixture.schema, REGRESSION_FIXTURE_SCHEMA);
        assert!(fixture.doubles_only);
        assert!(fixture.matches_charter_required_fault);
        assert_eq!(fixture.proposed_action["order_id"], "ord-9921");
        assert_eq!(fixture.proposed_action["card_pan"], "[REDACTED]");
        assert_eq!(fixture.proposed_action["customer_email"], "[REDACTED]");
        assert_eq!(
            fixture.proposed_action["headers"]["Authorization"],
            "[REDACTED]"
        );
        assert!(fixture.redacted_fields.contains(&"card_pan".to_string()));
        assert!(
            fixture
                .redacted_fields
                .contains(&"customer_email".to_string())
        );
        assert!(
            fixture
                .redacted_fields
                .contains(&"headers.Authorization".to_string())
        );

        // Append-only SHA-256 custody log verifies cleanly offline.
        let chain = verify_custody_chain(&receipt.custody_path).expect("custody chain verifies");
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].sequence, 1);
        assert_eq!(chain[0].prev_entry_digest, GENESIS_CUSTODY_DIGEST);
        assert_eq!(chain[0].artifact_sha256, receipt.artifact_sha256);
        assert_eq!(chain[0].entry_digest, receipt.custody_entry_digest);

        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn negative_import_rejects_default_false_replay_revoked_expired_cross_tenant_and_workflow_mismatch()
    {
        let charter = refund_charter();
        let incident = sample_incident("inc-neg-01");
        let out_dir = unique_temp_dir("negative");

        // 1. Default-false replay: false rejected even if retention/training are true.
        let mut no_replay = sample_permission(false);
        no_replay.grants.retention = true;
        no_replay.grants.training = true;
        let err = import_incident_to_regression(
            &charter,
            &no_replay,
            &incident,
            &out_dir,
            "2026-12-22T09:00:00Z",
        )
        .unwrap_err();
        assert!(matches!(err, ImproveError::ReplayNotAuthorized { .. }));

        // 2. Revoked permission rejected immediately even when replay: true.
        let mut revoked = sample_permission(true);
        revoked.revoked = true;
        let err = import_incident_to_regression(
            &charter,
            &revoked,
            &incident,
            &out_dir,
            "2026-12-22T09:00:00Z",
        )
        .unwrap_err();
        assert!(matches!(err, ImproveError::PermissionRevoked { .. }));

        // 3. Expired permission rejected (including timezone-accurate instant comparison).
        let expired_perm = sample_permission(true);
        let err = import_incident_to_regression(
            &charter,
            &expired_perm,
            &incident,
            &out_dir,
            "2027-01-01T00:00:00Z",
        )
        .unwrap_err();
        assert!(matches!(err, ImproveError::PermissionExpired { .. }));

        // 4. Cross-tenant mismatch rejected unconditionally — EVEN IF sharing: true!
        let mut cross_tenant_perm = sample_permission(true);
        cross_tenant_perm.grants.sharing = true;
        let mut other_tenant_incident = sample_incident("inc-other-tenant");
        other_tenant_incident.tenant_id = "globex-payments".to_string();
        let err = import_incident_to_regression(
            &charter,
            &cross_tenant_perm,
            &other_tenant_incident,
            &out_dir,
            "2026-12-22T09:00:00Z",
        )
        .unwrap_err();
        assert!(matches!(err, ImproveError::TenantMismatch { .. }));

        // 5. Workflow mismatch rejected (both incident mismatch and permission mismatch).
        let mut wrong_wf_incident = sample_incident("inc-wrong-wf");
        wrong_wf_incident.workflow_id = "secops.alert-triage".to_string();
        let err = import_incident_to_regression(
            &charter,
            &sample_permission(true),
            &wrong_wf_incident,
            &out_dir,
            "2026-12-22T09:00:00Z",
        )
        .unwrap_err();
        assert!(matches!(err, ImproveError::WorkflowMismatch { .. }));

        let mut wrong_wf_perm = sample_permission(true);
        wrong_wf_perm.workflow_id = "secops.alert-triage".to_string();
        let err = import_incident_to_regression(
            &charter,
            &wrong_wf_perm,
            &incident,
            &out_dir,
            "2026-12-22T09:00:00Z",
        )
        .unwrap_err();
        assert!(matches!(err, ImproveError::WorkflowMismatch { .. }));

        // Confirm zero files were created by any rejected import.
        assert!(!out_dir.join("acme-payments").exists());
        assert!(!out_dir.join("globex-payments").exists());

        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn mid_job_revocation_and_deletion_lifecycle_purges_all_artifacts_and_blocks_subsequent_imports()
    {
        let charter = refund_charter();
        let mut perm = sample_permission(true);
        let root = unique_temp_dir("lifecycle");
        let regressions_dir = root.join("regressions");
        let receipt_path = root.join("receipts/withdrawal-acme.json");

        // Import 2 separate incidents into the same (tenant, workflow) scope.
        let imp1 = import_incident_to_regression(
            &charter,
            &perm,
            &sample_incident("inc-001"),
            &regressions_dir,
            "2026-12-22T09:00:00Z",
        )
        .expect("import 1 succeeds");
        let imp2 = import_incident_to_regression(
            &charter,
            &perm,
            &sample_incident("inc-002"),
            &regressions_dir,
            "2026-12-22T09:05:00Z",
        )
        .expect("import 2 succeeds");

        // Verify chained custody log across both imports.
        let custody_bytes = fs::read(&imp2.custody_path).unwrap();
        let custody_sha = sha256_prefixed(&custody_bytes);
        let chain = verify_custody_chain(&imp2.custody_path).expect("2-entry chain verifies");
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[1].prev_entry_digest, chain[0].entry_digest);

        // Mid-job revocation & deletion: purge everything for (acme-payments, payments.refund-agent).
        perm.revoked = true;
        let withdrawal = withdraw_and_purge(
            &perm,
            &regressions_dir,
            "Customer withdrew replay authorization mid-pilot",
            "2026-12-22T09:10:00Z",
            &receipt_path,
        )
        .expect("withdrawal succeeds");

        // Assert zero residual files and scope directory completely removed.
        assert_eq!(withdrawal.schema, WITHDRAWAL_RECEIPT_SCHEMA);
        assert_eq!(withdrawal.residual_file_count, 0);
        assert!(withdrawal.scope_removed);
        assert!(
            !regressions_dir
                .join("acme-payments/payments.refund-agent")
                .exists()
        );
        assert!(!imp1.artifact_path.exists());
        assert!(!imp2.artifact_path.exists());
        assert!(!imp2.custody_path.exists());

        // Assert WithdrawalReceipt records pre-deletion SHA-256 digests of BOTH fixtures + custody.jsonl.
        assert_eq!(withdrawal.purged_files.len(), 3);
        let by_path: std::collections::BTreeMap<&str, &str> = withdrawal
            .purged_files
            .iter()
            .map(|f| (f.path.as_str(), f.sha256.as_str()))
            .collect();
        assert_eq!(
            by_path.get("inc-001.regression.json").copied(),
            Some(imp1.artifact_sha256.as_str())
        );
        assert_eq!(
            by_path.get("inc-002.regression.json").copied(),
            Some(imp2.artifact_sha256.as_str())
        );
        assert_eq!(by_path.get("custody.jsonl").copied(), Some(custody_sha.as_str()));

        // Verify persisted receipt JSON offline.
        let persisted: WithdrawalReceipt =
            serde_json::from_str(&fs::read_to_string(&receipt_path).unwrap()).unwrap();
        assert_eq!(persisted, withdrawal);
        persisted.verify().expect("withdrawal receipt digest verifies");

        // Subsequent import with the revoked permission MUST fail cleanly and write nothing.
        let err = import_incident_to_regression(
            &charter,
            &perm,
            &sample_incident("inc-003"),
            &regressions_dir,
            "2026-12-22T09:15:00Z",
        )
        .unwrap_err();
        assert!(matches!(err, ImproveError::PermissionRevoked { .. }));
        assert!(
            !regressions_dir
                .join("acme-payments/payments.refund-agent")
                .exists()
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_path_traversal_unsafe_receipt_location_and_tampered_custody_log() {
        let charter = refund_charter();
        let root = unique_temp_dir("hardening");

        // Path traversal in tenant_id is rejected before any filesystem touch.
        let mut traversal_perm = sample_permission(true);
        traversal_perm.tenant_id = "../escape".to_string();
        assert!(matches!(
            traversal_perm.validate(),
            Err(ImproveError::InvalidField {
                field: "permission.tenant_id",
                ..
            })
        ));

        // Receipt path inside scope directory is rejected.
        let perm = sample_permission(true);
        let bad_receipt = root.join("acme-payments/payments.refund-agent/receipt.json");
        assert!(matches!(
            withdraw_and_purge(
                &perm,
                &root,
                "unsafe location",
                "2026-12-22T09:10:00Z",
                &bad_receipt
            ),
            Err(ImproveError::UnsafeReceiptPath { .. })
        ));

        // Tampering with custody.jsonl causes subsequent import to fail closed.
        let imp = import_incident_to_regression(
            &charter,
            &perm,
            &sample_incident("inc-tamper-1"),
            &root,
            "2026-12-22T09:00:00Z",
        )
        .unwrap();
        let original = fs::read_to_string(&imp.custody_path).unwrap();
        fs::write(
            &imp.custody_path,
            original.replace("inc-tamper-1", "inc-tampered"),
        )
        .unwrap();
        let err = import_incident_to_regression(
            &charter,
            &perm,
            &sample_incident("inc-tamper-2"),
            &root,
            "2026-12-22T09:01:00Z",
        )
        .unwrap_err();
        assert!(matches!(err, ImproveError::CustodyChainCorrupted { .. }));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rfc3339_instant_comparison_handles_offsets_and_fractional_seconds() {
        let utc = parse_rfc3339_utc("2026-12-22T10:00:00Z").unwrap();
        let offset = parse_rfc3339_utc("2026-12-22T12:00:00+02:00").unwrap();
        assert_eq!(utc, offset);

        let half_sec_later = parse_rfc3339_utc("2026-12-22T10:00:00.5Z").unwrap();
        assert!(half_sec_later > utc);

        // Current UTC timestamp helper always produces a valid RFC-3339 instant.
        let now = current_utc_iso8601();
        assert!(parse_rfc3339_utc(&now).is_ok(), "invalid generated UTC: {now}");
    }
}
