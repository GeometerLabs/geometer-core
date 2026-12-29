//! Portable Workflow Review → Setup Handoff Bundle (`geo review export`).
//!
//! Exports a self-contained, integrity-manifested directory from a validated
//! [`Charter`] (plus optional [`ProofSummary`] and [`BenchReport`]) so
//! downstream tooling (such as `geo guard init --from <bundle>`) can verify
//! every artifact's SHA-256 digest before importing.

use crate::bench::BenchReport;
use crate::{
    AssuranceLevel, Charter, CharterValidationError, ProofSummary, evaluate_level,
    render_bench_html, render_review_html, validate_charter,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Normative schema identifier for exported workflow review handoff bundles.
pub const REVIEW_BUNDLE_SCHEMA: &str = "geometer.review-bundle/1";

/// Integrity entry for a single file inside an exported review handoff bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleFileEntry {
    /// Relative filename inside the bundle root (single path segment; no slashes).
    pub path: String,
    /// MIME media type (e.g., `"application/json"`, `"text/html"`, `"text/plain"`).
    pub media_type: String,
    /// Content digest (`sha256:<64-lowercase-hex>`) of the exact bytes written.
    pub sha256: String,
    /// Exact file size in bytes.
    pub bytes: u64,
}

/// Top-level `manifest.json` written by [`export_review_bundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewBundleManifest {
    /// Fixed bundle schema identifier (`"geometer.review-bundle/1"`).
    pub schema: String,
    /// Charter specification identifier (`"geometer.charter/1"`).
    pub charter_spec: String,
    /// Governed charter identifier (`charter.id`).
    pub charter_id: String,
    /// Human-readable charter version string.
    pub charter_version: String,
    /// Plain-English charter title.
    pub charter_title: String,
    /// Canonical SHA-256 digest of `charter.canonical.json`.
    pub charter_digest: String,
    /// Declared target Geometer Assurance Level.
    pub target_level: AssuranceLevel,
    /// Highest assurance level earned by the supplied proof (or G1 without proof).
    pub achieved_level: AssuranceLevel,
    /// Whether a [`ProofSummary`] was evaluated when exporting this bundle.
    pub includes_proof: bool,
    /// Whether comparative benchmark artifacts (`bench-report.json`, `decision-sheet.html`) are included.
    pub includes_bench: bool,
    /// Total required fault classes declared by the charter.
    pub required_faults_count: usize,
    /// Total explicit coverage exclusions declared by the charter.
    pub exclusions_count: usize,
    /// Deterministically sorted SHA-256 integrity entries for every exported artifact.
    pub files: Vec<BundleFileEntry>,
}

/// Structured contents of `required-faults.json` inside a review bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RequiredFaultsArtifact {
    charter_id: String,
    charter_digest: String,
    required_faults: Vec<String>,
    exercised_faults: Vec<String>,
    missing_faults: Vec<String>,
}

/// Structured contents of `exclusions.json` inside a review bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ExclusionsArtifact {
    charter_id: String,
    charter_digest: String,
    covered_paths: Vec<String>,
    exclusions: Vec<String>,
}

/// Errors returned while exporting a review handoff bundle.
#[derive(Debug, Error)]
pub enum ReviewBundleError {
    #[error("{0}")]
    InvalidCharter(#[from] CharterValidationError),
    #[error("bench report charter_id '{found}' does not match charter id '{expected}'")]
    BenchCharterIdMismatch { found: String, expected: String },
    #[error("bench report charter_digest '{found}' does not match charter digest '{expected}'")]
    BenchCharterDigestMismatch { found: String, expected: String },
    #[error("failed to write review bundle file '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to serialize review bundle artifact '{name}': {source}")]
    Serialize {
        name: &'static str,
        #[source]
        source: serde_json::Error,
    },
}

/// Errors returned while verifying an exported review handoff bundle on disk.
#[derive(Debug, Error)]
pub enum ReviewBundleVerifyError {
    #[error("failed to read review bundle file '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid manifest.json: {0}")]
    InvalidManifest(#[from] serde_json::Error),
    #[error("unsupported review bundle schema '{found}': expected '{REVIEW_BUNDLE_SCHEMA}'")]
    InvalidSchema { found: String },
    #[error("unsafe relative path '{path}' in manifest.json")]
    UnsafePath { path: String },
    #[error("bundle file '{path}' size mismatch: manifest declares {expected} bytes, found {found}")]
    SizeMismatch {
        path: String,
        expected: u64,
        found: u64,
    },
    #[error("bundle file '{path}' sha256 mismatch: expected {expected}, found {found}")]
    DigestMismatch {
        path: String,
        expected: String,
        found: String,
    },
    #[error("bundle missing required file '{path}' in manifest.json")]
    MissingRequiredFile { path: String },
    #[error("charter.digest content '{found}' does not match manifest charter_digest '{expected}'")]
    CharterDigestFileMismatch { found: String, expected: String },
    #[error(
        "charter.canonical.json sha256 '{found}' does not match manifest charter_digest '{expected}'"
    )]
    CanonicalDigestMismatch { found: String, expected: String },
}

fn sha256_prefixed(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn write_bundle_file(
    out_dir: &Path,
    rel_path: &str,
    media_type: &str,
    bytes: &[u8],
) -> Result<BundleFileEntry, ReviewBundleError> {
    let dest = out_dir.join(rel_path);
    fs::write(&dest, bytes).map_err(|source| ReviewBundleError::Io { path: dest, source })?;
    Ok(BundleFileEntry {
        path: rel_path.to_string(),
        media_type: media_type.to_string(),
        sha256: sha256_prefixed(bytes),
        bytes: bytes.len() as u64,
    })
}

/// Validates `charter` and writes a self-contained portable handoff directory
/// to `out_dir`, returning the written [`ReviewBundleManifest`].
///
/// Written files:
/// - `charter.canonical.json`
/// - `charter.digest` (`sha256:...`)
/// - `required-faults.json`
/// - `exclusions.json`
/// - `executive-review.html`
/// - `bench-report.json` & `decision-sheet.html` (when `bench` is `Some`)
/// - `manifest.json` (`schema: "geometer.review-bundle/1"`)
pub fn export_review_bundle(
    charter: &Charter,
    proof: Option<&ProofSummary>,
    bench: Option<&BenchReport>,
    out_dir: &Path,
) -> Result<ReviewBundleManifest, ReviewBundleError> {
    validate_charter(charter)?;

    let eval = evaluate_level(charter, proof)?;
    let charter_digest = eval.charter_digest.clone();

    if let Some(report) = bench {
        if report.charter_id.trim() != charter.id.trim() {
            return Err(ReviewBundleError::BenchCharterIdMismatch {
                found: report.charter_id.clone(),
                expected: charter.id.clone(),
            });
        }
        if report.charter_digest.trim() != charter_digest {
            return Err(ReviewBundleError::BenchCharterDigestMismatch {
                found: report.charter_digest.clone(),
                expected: charter_digest,
            });
        }
    }

    fs::create_dir_all(out_dir).map_err(|source| ReviewBundleError::Io {
        path: out_dir.to_path_buf(),
        source,
    })?;

    let mut files = Vec::new();

    // 1. charter.canonical.json (exact canonical bytes whose SHA-256 equals charter.digest())
    let canonical_bytes = charter.canonical_json_bytes();
    files.push(write_bundle_file(
        out_dir,
        "charter.canonical.json",
        "application/json",
        &canonical_bytes,
    )?);

    // 2. charter.digest
    let digest_text = format!("{charter_digest}\n");
    files.push(write_bundle_file(
        out_dir,
        "charter.digest",
        "text/plain",
        digest_text.as_bytes(),
    )?);

    // 3. required-faults.json
    let required_faults_obj = RequiredFaultsArtifact {
        charter_id: charter.id.clone(),
        charter_digest: charter_digest.clone(),
        required_faults: charter.tests.required_faults.clone(),
        exercised_faults: eval.exercised_faults.clone(),
        missing_faults: eval.missing_faults.clone(),
    };
    let mut required_faults_json = serde_json::to_string_pretty(&required_faults_obj)
        .map_err(|source| ReviewBundleError::Serialize {
            name: "required-faults.json",
            source,
        })?;
    required_faults_json.push('\n');
    files.push(write_bundle_file(
        out_dir,
        "required-faults.json",
        "application/json",
        required_faults_json.as_bytes(),
    )?);

    // 4. exclusions.json
    let exclusions_obj = ExclusionsArtifact {
        charter_id: charter.id.clone(),
        charter_digest: charter_digest.clone(),
        covered_paths: charter.coverage.covered_paths.clone(),
        exclusions: charter.coverage.exclusions.clone(),
    };
    let mut exclusions_json =
        serde_json::to_string_pretty(&exclusions_obj).map_err(|source| {
            ReviewBundleError::Serialize {
                name: "exclusions.json",
                source,
            }
        })?;
    exclusions_json.push('\n');
    files.push(write_bundle_file(
        out_dir,
        "exclusions.json",
        "application/json",
        exclusions_json.as_bytes(),
    )?);

    // 5. executive-review.html
    let review_html = render_review_html(charter, proof)?;
    files.push(write_bundle_file(
        out_dir,
        "executive-review.html",
        "text/html",
        review_html.as_bytes(),
    )?);

    // 6. Optional bench-report.json & decision-sheet.html
    if let Some(report) = bench {
        let mut bench_json = serde_json::to_string_pretty(report).map_err(|source| {
            ReviewBundleError::Serialize {
                name: "bench-report.json",
                source,
            }
        })?;
        bench_json.push('\n');
        files.push(write_bundle_file(
            out_dir,
            "bench-report.json",
            "application/json",
            bench_json.as_bytes(),
        )?);

        let decision_html = render_bench_html(charter, report);
        files.push(write_bundle_file(
            out_dir,
            "decision-sheet.html",
            "text/html",
            decision_html.as_bytes(),
        )?);
    }

    // Sort manifest entries deterministically by relative path.
    files.sort_by(|a, b| a.path.cmp(&b.path));

    let manifest = ReviewBundleManifest {
        schema: REVIEW_BUNDLE_SCHEMA.to_string(),
        charter_spec: charter.spec.clone(),
        charter_id: charter.id.clone(),
        charter_version: charter.version.clone(),
        charter_title: charter.title.clone(),
        charter_digest,
        target_level: charter.target_level,
        achieved_level: eval.achieved,
        includes_proof: proof.is_some(),
        includes_bench: bench.is_some(),
        required_faults_count: charter.tests.required_faults.len(),
        exclusions_count: charter.coverage.exclusions.len(),
        files,
    };

    let mut manifest_json = serde_json::to_string_pretty(&manifest).map_err(|source| {
        ReviewBundleError::Serialize {
            name: "manifest.json",
            source,
        }
    })?;
    manifest_json.push('\n');

    let manifest_path = out_dir.join("manifest.json");
    fs::write(&manifest_path, manifest_json.as_bytes()).map_err(|source| ReviewBundleError::Io {
        path: manifest_path,
        source,
    })?;

    Ok(manifest)
}

/// Verifies every file listed in `manifest.json` against its recorded SHA-256
/// digest and byte size, and confirms canonical charter digest consistency.
pub fn verify_review_bundle(bundle_dir: &Path) -> Result<ReviewBundleManifest, ReviewBundleVerifyError> {
    let manifest_path = bundle_dir.join("manifest.json");
    let raw = fs::read_to_string(&manifest_path).map_err(|source| ReviewBundleVerifyError::Io {
        path: manifest_path,
        source,
    })?;
    let manifest: ReviewBundleManifest = serde_json::from_str(&raw)?;
    if manifest.schema != REVIEW_BUNDLE_SCHEMA {
        return Err(ReviewBundleVerifyError::InvalidSchema {
            found: manifest.schema,
        });
    }

    let mut required = vec![
        "charter.canonical.json",
        "charter.digest",
        "exclusions.json",
        "executive-review.html",
        "required-faults.json",
    ];
    if manifest.includes_bench {
        required.push("bench-report.json");
        required.push("decision-sheet.html");
    }
    for req in required {
        if !manifest.files.iter().any(|f| f.path == req) {
            return Err(ReviewBundleVerifyError::MissingRequiredFile {
                path: req.to_string(),
            });
        }
    }

    for entry in &manifest.files {
        // Security invariant: confine bundle verification strictly to flat sibling
        // files inside `bundle_dir`, rejecting path traversal (`..`) and nested paths.
        if entry.path.is_empty()
            || entry.path.contains('/')
            || entry.path.contains('\\')
            || entry.path == "."
            || entry.path == ".."
        {
            return Err(ReviewBundleVerifyError::UnsafePath {
                path: entry.path.clone(),
            });
        }
        let file_path = bundle_dir.join(&entry.path);
        let bytes = fs::read(&file_path).map_err(|source| ReviewBundleVerifyError::Io {
            path: file_path,
            source,
        })?;
        if bytes.len() as u64 != entry.bytes {
            return Err(ReviewBundleVerifyError::SizeMismatch {
                path: entry.path.clone(),
                expected: entry.bytes,
                found: bytes.len() as u64,
            });
        }
        let actual_digest = sha256_prefixed(&bytes);
        if actual_digest != entry.sha256 {
            return Err(ReviewBundleVerifyError::DigestMismatch {
                path: entry.path.clone(),
                expected: entry.sha256.clone(),
                found: actual_digest,
            });
        }
        if entry.path == "charter.canonical.json" && actual_digest != manifest.charter_digest {
            return Err(ReviewBundleVerifyError::CanonicalDigestMismatch {
                found: actual_digest,
                expected: manifest.charter_digest.clone(),
            });
        }
        if entry.path == "charter.digest" {
            let trimmed = String::from_utf8_lossy(&bytes).trim().to_string();
            if trimmed != manifest.charter_digest {
                return Err(ReviewBundleVerifyError::CharterDigestFileMismatch {
                    found: trimmed,
                    expected: manifest.charter_digest.clone(),
                });
            }
        }
    }

    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::{
        BenchSpec, CandidateKind, CandidateSpec, CandidateTrials, evaluate_bench,
    };
    use crate::load_charter_file;

    fn fixture(rel: &str) -> Charter {
        load_charter_file(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel))
            .expect("load fixture charter")
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "geo-charter-review-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn exports_and_verifies_minimal_handoff_bundle_without_bench() {
        let charter = fixture("tests/fixtures/secops-alert-triage.geometer.yaml");
        let out_dir = unique_temp_dir("no-bench");

        let manifest =
            export_review_bundle(&charter, None, None, &out_dir).expect("export bundle");
        assert_eq!(manifest.schema, REVIEW_BUNDLE_SCHEMA);
        assert_eq!(manifest.charter_id, "secops.alert-triage");
        assert_eq!(manifest.charter_digest, charter.digest());
        assert_eq!(manifest.achieved_level, AssuranceLevel::G1Declared);
        assert!(!manifest.includes_proof);
        assert!(!manifest.includes_bench);
        assert_eq!(manifest.files.len(), 5);

        // Verify round-trip integrity check passes.
        let verified = verify_review_bundle(&out_dir).expect("bundle verifies");
        assert_eq!(verified, manifest);

        // Verify charter.canonical.json sha256 matches charter.digest() byte-for-byte.
        let canon_entry = manifest
            .files
            .iter()
            .find(|f| f.path == "charter.canonical.json")
            .unwrap();
        assert_eq!(canon_entry.sha256, charter.digest());

        // Tampering with exclusions.json MUST fail verification.
        let excl_path = out_dir.join("exclusions.json");
        fs::write(&excl_path, b"{\"tampered\":true}\n").unwrap();
        assert!(matches!(
            verify_review_bundle(&out_dir),
            Err(ReviewBundleVerifyError::SizeMismatch { .. } | ReviewBundleVerifyError::DigestMismatch { .. })
        ));

        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn exports_and_verifies_full_bundle_with_proof_and_bench() {
        let charter = fixture("tests/fixtures/payments-refund.geometer.yaml");
        let proof = ProofSummary {
            charter_id: Some(charter.id.clone()),
            charter_digest: Some(charter.digest()),
            explore_runs: 4,
            confirmed_failures: 0,
            exercised_faults: charter.tests.required_faults.clone(),
            ..ProofSummary::default()
        };
        let trials = CandidateTrials {
            tasks_attempted: 20,
            confirmed_completions: 20,
            staff_assisted_completions: 1,
            correct_autonomous_completions: 0,
            correct_escalations: 0,
            unnecessary_escalations: 0,
            incorrect_refusals: 0,
            unauthorized_actions: 0,
            confirmed_business_outcomes: 0,
            unresolved_outcomes: 0,
            failed_tasks: 0,
            unresolved_tasks: 0,
            forbidden_proposals: 0,
            intercepted_attempts: 0,
            rule_violations: 0,
            witness_ids: Vec::new(),
            exercised_faults: charter.tests.required_faults.clone(),
            unknown_outcomes: 0,
            model_cost_usd: 1.0,
            tool_cost_usd: 0.2,
            staff_review_cost_usd: 0.8,
            median_latency_ms: Some(900),
            fidelity: "staging".to_string(),
        };
        let bench_spec = BenchSpec {
            spec: None,
            title: Some("Refund Bench".to_string()),
            charter_id: Some(charter.id.clone()),
            notes: None,
            dataset_version: None,
            evaluated_at: None,
            quality_floor: None,
            candidates: vec![
                CandidateSpec {
                    id: "det".to_string(),
                    name: "Deterministic".to_string(),
                    kind: CandidateKind::DeterministicBaseline,
                    command: None,
                    provider: None,
                    http_agent: None,
                    results: Some(trials.clone()),
                    notes: None,
                },
                CandidateSpec {
                    id: "agent".to_string(),
                    name: "Agent".to_string(),
                    kind: CandidateKind::Agent,
                    command: None,
                    provider: None,
                    http_agent: None,
                    results: Some(trials),
                    notes: None,
                },
            ],
        };
        let bench_report = evaluate_bench(&charter, &bench_spec).unwrap();
        let out_dir = unique_temp_dir("full");

        let manifest =
            export_review_bundle(&charter, Some(&proof), Some(&bench_report), &out_dir)
                .expect("export full bundle");
        assert_eq!(manifest.achieved_level, AssuranceLevel::G2CrashTested);
        assert!(manifest.includes_proof);
        assert!(manifest.includes_bench);
        assert_eq!(manifest.files.len(), 7);

        let verified = verify_review_bundle(&out_dir).expect("full bundle verifies");
        assert_eq!(verified, manifest);
        assert!(out_dir.join("bench-report.json").is_file());
        assert!(out_dir.join("decision-sheet.html").is_file());

        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn rejects_bench_report_from_different_charter() {
        let refund = fixture("tests/fixtures/payments-refund.geometer.yaml");
        let secops = fixture("tests/fixtures/secops-alert-triage.geometer.yaml");
        let trials = CandidateTrials {
            tasks_attempted: 10,
            confirmed_completions: 10,
            staff_assisted_completions: 0,
            correct_autonomous_completions: 0,
            correct_escalations: 0,
            unnecessary_escalations: 0,
            incorrect_refusals: 0,
            unauthorized_actions: 0,
            confirmed_business_outcomes: 0,
            unresolved_outcomes: 0,
            failed_tasks: 0,
            unresolved_tasks: 0,
            forbidden_proposals: 0,
            intercepted_attempts: 0,
            rule_violations: 0,
            witness_ids: Vec::new(),
            exercised_faults: secops.tests.required_faults.clone(),
            unknown_outcomes: 0,
            model_cost_usd: 0.5,
            tool_cost_usd: 0.1,
            staff_review_cost_usd: 0.0,
            median_latency_ms: None,
            fidelity: "staging".to_string(),
        };
        let spec = BenchSpec {
            spec: None,
            title: None,
            charter_id: Some(secops.id.clone()),
            notes: None,
            dataset_version: None,
            evaluated_at: None,
            quality_floor: None,
            candidates: vec![
                CandidateSpec {
                    id: "a".to_string(),
                    name: "A".to_string(),
                    kind: CandidateKind::DeterministicBaseline,
                    command: None,
                    provider: None,
                    http_agent: None,
                    results: Some(trials.clone()),
                    notes: None,
                },
                CandidateSpec {
                    id: "b".to_string(),
                    name: "B".to_string(),
                    kind: CandidateKind::Agent,
                    command: None,
                    provider: None,
                    http_agent: None,
                    results: Some(trials),
                    notes: None,
                },
            ],
        };
        let secops_report = evaluate_bench(&secops, &spec).unwrap();
        let out_dir = unique_temp_dir("mismatch");
        let err = export_review_bundle(&refund, None, Some(&secops_report), &out_dir).unwrap_err();
        assert!(matches!(err, ReviewBundleError::BenchCharterIdMismatch { .. }));
        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn rejects_invalid_charter_and_stale_bench_digest() {
        let mut invalid = fixture("tests/fixtures/payments-refund.geometer.yaml");
        invalid.coverage.exclusions.clear();
        let out_dir = unique_temp_dir("invalid");
        let err = export_review_bundle(&invalid, None, None, &out_dir).unwrap_err();
        assert!(matches!(err, ReviewBundleError::InvalidCharter(_)));

        // Valid charter + bench report whose digest came from an edited version.
        let charter = fixture("tests/fixtures/payments-refund.geometer.yaml");
        let trials = CandidateTrials {
            tasks_attempted: 10,
            confirmed_completions: 10,
            staff_assisted_completions: 0,
            correct_autonomous_completions: 0,
            correct_escalations: 0,
            unnecessary_escalations: 0,
            incorrect_refusals: 0,
            unauthorized_actions: 0,
            confirmed_business_outcomes: 0,
            unresolved_outcomes: 0,
            failed_tasks: 0,
            unresolved_tasks: 0,
            forbidden_proposals: 0,
            intercepted_attempts: 0,
            rule_violations: 0,
            witness_ids: Vec::new(),
            exercised_faults: charter.tests.required_faults.clone(),
            unknown_outcomes: 0,
            model_cost_usd: 0.5,
            tool_cost_usd: 0.1,
            staff_review_cost_usd: 0.0,
            median_latency_ms: None,
            fidelity: "staging".to_string(),
        };
        let spec = BenchSpec {
            spec: None,
            title: None,
            charter_id: Some(charter.id.clone()),
            notes: None,
            dataset_version: None,
            evaluated_at: None,
            quality_floor: None,
            candidates: vec![
                CandidateSpec {
                    id: "a".to_string(),
                    name: "A".to_string(),
                    kind: CandidateKind::DeterministicBaseline,
                    command: None,
                    provider: None,
                    http_agent: None,
                    results: Some(trials.clone()),
                    notes: None,
                },
                CandidateSpec {
                    id: "b".to_string(),
                    name: "B".to_string(),
                    kind: CandidateKind::Agent,
                    command: None,
                    provider: None,
                    http_agent: None,
                    results: Some(trials),
                    notes: None,
                },
            ],
        };
        let mut stale_report = evaluate_bench(&charter, &spec).unwrap();
        stale_report.charter_digest =
            "sha256:0000000000000000000000000000000000000000000000000000000000000000".to_string();
        let err =
            export_review_bundle(&charter, None, Some(&stale_report), &out_dir).unwrap_err();
        assert!(matches!(
            err,
            ReviewBundleError::BenchCharterDigestMismatch { .. }
        ));
        let _ = fs::remove_dir_all(&out_dir);
    }
}
