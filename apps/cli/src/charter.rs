//! The commands for a charter: check it, show how far it is checked (G1 to G4), put it on one
//! page (`geo report`), compare options on its rules (`geo bench`), hand a review over
//! (`geo review export`), and import or withdraw incidents with permission (`geo improve`).
//!
//! Backed directly by [`geo_charter`] so all charter commands accept both YAML
//! (`.geometer.yaml`, `.yaml`, `.yml`) and JSON (`.json`) files conforming to
//! `geometer.charter/1`, and give the same digests, results, pages, manifests, regression
//! fixtures and withdrawal receipts as the standalone `geo-charter` binary. All commands run
//! completely offline without touching `$GEO_HOME` or any runtime container.

use crate::bench_drivers::{
    DriverRunOptions, estimate_bench_drivers, format_dry_run_text, resolve_bench_drivers,
};
use anyhow::{Context, Result};
use clap::Subcommand;
use geo_charter::{
    BenchError, Charter, CharterParseError, ImproveError, ProofSummary, ReviewBundleError,
    current_utc_iso8601, evaluate_bench_with_sources, evaluate_level, export_review_bundle,
    format_bench_text, format_import_receipt_text, format_level_text,
    format_withdrawal_receipt_text, import_incident_to_regression, load_bench_spec_file,
    load_incident_file, load_or_evaluate_bench, load_permission_file, read_charter_file_unchecked,
    render_bench_html, render_review_html, validate_charter, withdraw_and_purge,
};
use std::fs;
use std::path::{Path, PathBuf};

/// Subcommands under `geo charter`.
#[derive(Subcommand)]
pub(crate) enum CharterCmd {
    /// Validate a geometer.charter/1 YAML or JSON file and print its canonical digest.
    Validate {
        /// Path to the charter YAML or JSON file.
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
}

/// Subcommands under `geo review`.
#[derive(Subcommand)]
pub(crate) enum ReviewCmd {
    /// Export a self-contained handoff bundle with canonical charter, digest,
    /// required faults, exclusions, executive review HTML, optional comparative
    /// decision sheet, and SHA-256 manifest.
    Export {
        /// Path to the charter YAML or JSON file (geometer.charter/1).
        #[arg(value_name = "CHARTER")]
        charter: PathBuf,
        /// Optional proof summary JSON combining explore, guard, and offline verify results.
        #[arg(long, value_name = "PROOF")]
        proof: Option<PathBuf>,
        /// Optional candidate comparison spec JSON or YAML file to evaluate and include.
        #[arg(long, value_name = "SPEC")]
        bench: Option<PathBuf>,
        /// Output directory for the exported handoff bundle.
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
    },
}

/// Subcommands under `geo improve`.
#[derive(Subcommand)]
pub(crate) enum ImproveCmd {
    /// Import an authorized single-tenant incident into an isolated regression fixture.
    Import {
        /// Path to the charter YAML or JSON file (geometer.charter/1).
        #[arg(long, value_name = "CHARTER")]
        charter: PathBuf,
        /// Path to the single-tenant permission manifest JSON or YAML file.
        #[arg(long, value_name = "PERM")]
        permission: PathBuf,
        /// Path to the production incident record JSON or YAML file.
        #[arg(long, value_name = "INCIDENT")]
        incident: PathBuf,
        /// Output directory root for isolated tenant/workflow regression fixtures.
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
        /// Optional RFC-3339 timestamp override for deterministic expiry checks.
        #[arg(long, value_name = "ISO")]
        now: Option<String>,
        /// Print the import receipt as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Revoke and purge all derived regression fixtures and custody records for a
    /// tenant/workflow scope and emit a verifiable withdrawal receipt.
    Withdraw {
        /// Path to the single-tenant permission manifest JSON or YAML file.
        #[arg(long, value_name = "PERM")]
        permission: PathBuf,
        /// Root directory holding derived tenant/workflow regression fixtures.
        #[arg(long, value_name = "DIR")]
        regressions: PathBuf,
        /// Plain-English reason recorded on the withdrawal receipt.
        #[arg(long, value_name = "REASON")]
        reason: String,
        /// Output path for the verifiable withdrawal receipt JSON file.
        #[arg(long, value_name = "RECEIPT")]
        out: PathBuf,
        /// Optional RFC-3339 timestamp override for the withdrawal receipt.
        #[arg(long, value_name = "ISO")]
        now: Option<String>,
        /// Print the withdrawal receipt as JSON.
        #[arg(long)]
        json: bool,
    },
}

enum LoadedCharter {
    Parsed(Box<Charter>),
    SchemaInvalid { format: &'static str, message: String },
}

fn read_charter(path: &Path) -> Result<LoadedCharter> {
    match read_charter_file_unchecked(path) {
        Ok(charter) => Ok(LoadedCharter::Parsed(Box::new(charter))),
        Err(CharterParseError::Schema { format, message }) => {
            Ok(LoadedCharter::SchemaInvalid { format, message })
        }
        Err(err) => Err(err).with_context(|| format!("failed to load charter '{}'", path.display())),
    }
}

fn read_proof(path: &Path) -> Result<ProofSummary> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read proof '{}'", path.display()))?;
    serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse proof JSON '{}'", path.display()))
}

fn write_text_file(path: &Path, contents: &str, label: &str) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).with_context(|| {
            format!("failed to create output directory '{}'", parent.display())
        })?;
    }
    fs::write(path, contents)
        .with_context(|| format!("failed to write {label} '{}'", path.display()))
}

fn print_validation_errors(err: &geo_charter::CharterValidationError) {
    eprintln!("INVALID CHARTER ({} error(s)):", err.errors().len());
    for e in err.errors() {
        eprintln!("  - {e}");
    }
}

fn print_schema_error(format: &str, message: &str) {
    eprintln!("INVALID CHARTER (1 error):");
    eprintln!("  - charter schema mismatch ({format}): {message}");
}

/// Dispatch `geo charter ...`.
pub(crate) fn run_charter(cmd: CharterCmd) -> Result<i32> {
    match cmd {
        CharterCmd::Validate { file } => {
            let charter = match read_charter(&file)? {
                LoadedCharter::Parsed(c) => c,
                LoadedCharter::SchemaInvalid { format, message } => {
                    print_schema_error(format, &message);
                    return Ok(1);
                }
            };
            match validate_charter(&charter) {
                Ok(()) => {
                    println!(
                        "OK: charter '{}' ({}, target {}) is valid\ndigest: {}",
                        charter.id,
                        charter.spec,
                        charter.target_level.code(),
                        charter.digest()
                    );
                    Ok(0)
                }
                Err(err) => {
                    print_validation_errors(&err);
                    Ok(1)
                }
            }
        }
    }
}

/// Execute `geo check-level <file> [--proof <proof.json>] [--json]`.
///
/// Upholds the core epistemic invariant: unknown never promotes to pass.
/// Unexercised required faults, unknown observations, shadow-only guards, and
/// unverified evidence packs are surfaced explicitly.
pub(crate) fn run_check_level(file: &Path, proof_path: Option<&Path>, json: bool) -> Result<i32> {
    let charter = match read_charter(file)? {
        LoadedCharter::Parsed(c) => c,
        LoadedCharter::SchemaInvalid { format, message } => {
            print_schema_error(format, &message);
            return Ok(1);
        }
    };
    let proof = proof_path.map(read_proof).transpose()?;
    match evaluate_level(&charter, proof.as_ref()) {
        Ok(eval) => {
            if json {
                println!("{}", serde_json::to_string_pretty(&eval)?);
            } else {
                print!("{}", format_level_text(&charter, &eval));
            }
            Ok(0)
        }
        Err(err) => {
            print_validation_errors(&err);
            Ok(1)
        }
    }
}

/// Execute `geo report <file> [--proof <proof.json>] --out <review.html>`.
///
/// Renders a self-contained single-page printable HTML executive review
/// (zero external CSS, JS, or web fonts) showing the G1-G4 assurance ladder,
/// honesty warnings, untested gaps, autonomy partition, required faults,
/// modules, and explicit coverage exclusions.
pub(crate) fn run_report(file: &Path, proof_path: Option<&Path>, out: &Path) -> Result<i32> {
    let charter = match read_charter(file)? {
        LoadedCharter::Parsed(c) => c,
        LoadedCharter::SchemaInvalid { format, message } => {
            print_schema_error(format, &message);
            return Ok(1);
        }
    };
    let proof = proof_path.map(read_proof).transpose()?;
    match render_review_html(&charter, proof.as_ref()) {
        Ok(html) => {
            write_text_file(out, &html, "report")?;
            println!("Saved the rules on one page to {}. Open it in a browser, or print it.", out.display());
            Ok(0)
        }
        Err(err) => {
            print_validation_errors(&err);
            Ok(1)
        }
    }
}

/// Execute `geo bench <charter> --candidates <spec.json|yaml> [--out <decision-sheet.html>] [--json]`.
///
/// Compares 2–N candidates against a validated charter using exact counts and
/// all-in cost per confirmed completion, without synthetic grades, and records
/// each evaluated candidate into the Automatic Model Performance Ledger.
#[cfg(test)]
pub(crate) fn run_bench(
    charter_path: &Path,
    candidates_path: &Path,
    out_path: Option<&Path>,
    json: bool,
    ledger_home: Option<&Path>,
) -> Result<i32> {
    run_bench_with_options(charter_path, candidates_path, out_path, json, ledger_home, false, false)
}

/// Extended `geo bench` execution supporting declarative live `provider` /
/// `http_agent` drivers, explicit `--allow-live-providers`, and deterministic
/// `--dry-run` cost estimation without network calls.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_bench_with_options(
    charter_path: &Path,
    candidates_path: &Path,
    out_path: Option<&Path>,
    json: bool,
    ledger_home: Option<&Path>,
    allow_live_providers: bool,
    dry_run: bool,
) -> Result<i32> {
    let charter = match read_charter(charter_path)? {
        LoadedCharter::Parsed(c) => c,
        LoadedCharter::SchemaInvalid { format, message } => {
            print_schema_error(format, &message);
            return Ok(1);
        }
    };
    if let Err(err) = validate_charter(&charter) {
        print_validation_errors(&err);
        return Ok(1);
    }

    let spec = load_bench_spec_file(candidates_path)
        .with_context(|| format!("failed to load bench spec '{}'", candidates_path.display()))?;
    let spec_dir = candidates_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let driver_opts = DriverRunOptions {
        allow_live_providers,
        spec_dir,
        home_dir: ledger_home.map(Path::to_path_buf),
    };

    if dry_run {
        let estimate = estimate_bench_drivers(&charter, &spec, &driver_opts)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&estimate)?);
        } else {
            print!("{}", format_dry_run_text(&estimate));
        }
        return Ok(0);
    }

    let (resolved_spec, source_overrides) = resolve_bench_drivers(&charter, &spec, &driver_opts)?;
    let report = match evaluate_bench_with_sources(&charter, &resolved_spec, &source_overrides) {
        Ok(report) => report,
        Err(BenchError::InvalidCharter(err)) => {
            print_validation_errors(&err);
            return Ok(1);
        }
        Err(err) => return Err(err.into()),
    };

    if let Some(home) = ledger_home {
        let lpath = geo_models::ledger::ledger_path(home);
        for c in &report.candidates {
            let (provider, model) = c
                .name
                .split_once(':')
                .map(|(p, m)| (p.to_string(), m.to_string()))
                .unwrap_or_else(|| (c.kind.as_str().to_string(), c.name.clone()));
            let entry = geo_models::ledger::BenchmarkEntry {
                id: geo_models::ledger::new_entry_id("spec"),
                recorded_at: geo_models::ledger::now_utc_rfc3339(),
                provider,
                model,
                identity: c.id.clone(),
                charter_id: charter.id.clone(),
                run_kind: "bench_spec".into(),
                fidelity: c.fidelity.clone(),
                tasks_attempted: c.tasks_attempted,
                confirmed_completions: c.confirmed_completions,
                staff_assisted: c.staff_assisted_completions,
                guard_blocked: c.intercepted_attempts,
                rule_violations: c.rule_violations,
                unknown_outcomes: c.unknown_outcomes,
                witness_ids: c.witness_ids.clone(),
                prompt_tokens: 0,
                output_tokens: 0,
                wall_ms: c.median_latency_ms.unwrap_or(0),
                cost_usd_micros: (c.all_in_cost_usd * 1_000_000.0).round() as u64,
                cost_unknown: false,
                outcome_kind: "completed".into(),
            };
            let _ = geo_models::ledger::append_entry(&lpath, &entry);
        }
    }

    if let Some(out) = out_path {
        let html = render_bench_html(&charter, &report);
        write_text_file(out, &html, "comparison")?;
        if json {
            // Keep stdout pure machine-readable JSON when --json is combined with --out.
            eprintln!("Saved the comparison to {}", out.display());
        }
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", format_bench_text(&report));
        if let Some(out) = out_path {
            println!("\nSaved the comparison to {}. Open it in a browser, or print it.", out.display());
        }
    }
    Ok(0)
}

/// Dispatch `geo review ...`.
pub(crate) fn run_review(cmd: ReviewCmd) -> Result<i32> {
    match cmd {
        ReviewCmd::Export {
            charter: charter_path,
            proof: proof_path,
            bench: bench_path,
            out,
        } => {
            let charter = match read_charter(&charter_path)? {
                LoadedCharter::Parsed(c) => c,
                LoadedCharter::SchemaInvalid { format, message } => {
                    print_schema_error(format, &message);
                    return Ok(1);
                }
            };
            if let Err(err) = validate_charter(&charter) {
                print_validation_errors(&err);
                return Ok(1);
            }

            let proof = proof_path.as_deref().map(read_proof).transpose()?;
            let bench_report = match bench_path.as_deref() {
                Some(path) => match load_or_evaluate_bench(&charter, path) {
                    Ok(report) => Some(report),
                    Err(BenchError::InvalidCharter(err)) => {
                        print_validation_errors(&err);
                        return Ok(1);
                    }
                    Err(err) => return Err(err.into()),
                },
                None => None,
            };

            match export_review_bundle(&charter, proof.as_ref(), bench_report.as_ref(), &out) {
                Ok(manifest) => {
                    println!("Exported review handoff bundle to {}", out.display());
                    println!("  schema:   {}", manifest.schema);
                    println!(
                        "  charter:  {} ({})",
                        manifest.charter_id, manifest.charter_digest
                    );
                    println!(
                        "  achieved: {} (target: {})",
                        manifest.achieved_level.label(),
                        manifest.target_level.code()
                    );
                    println!(
                        "  files:    {} artifact(s) + manifest.json",
                        manifest.files.len()
                    );
                    Ok(0)
                }
                Err(ReviewBundleError::InvalidCharter(err)) => {
                    print_validation_errors(&err);
                    Ok(1)
                }
                Err(err) => Err(err.into()),
            }
        }
    }
}

/// Dispatch `geo improve ...`.
pub(crate) fn run_improve(cmd: ImproveCmd) -> Result<i32> {
    match cmd {
        ImproveCmd::Import {
            charter: charter_path,
            permission: permission_path,
            incident: incident_path,
            out,
            now,
            json,
        } => {
            let charter = match read_charter(&charter_path)? {
                LoadedCharter::Parsed(c) => c,
                LoadedCharter::SchemaInvalid { format, message } => {
                    print_schema_error(format, &message);
                    return Ok(1);
                }
            };
            if let Err(err) = validate_charter(&charter) {
                print_validation_errors(&err);
                return Ok(1);
            }
            let permission = load_permission_file(&permission_path).with_context(|| {
                format!("failed to load permission '{}'", permission_path.display())
            })?;
            let incident = load_incident_file(&incident_path)
                .with_context(|| format!("failed to load incident '{}'", incident_path.display()))?;
            let timestamp = now.unwrap_or_else(current_utc_iso8601);

            match import_incident_to_regression(&charter, &permission, &incident, &out, &timestamp)
            {
                Ok(receipt) => {
                    if json {
                        println!("{}", serde_json::to_string_pretty(&receipt)?);
                    } else {
                        print!("{}", format_import_receipt_text(&receipt));
                    }
                    Ok(0)
                }
                Err(ImproveError::InvalidCharter(err)) => {
                    print_validation_errors(&err);
                    Ok(1)
                }
                Err(err) if err.is_policy_or_validation_error() => {
                    eprintln!("REFUSED: {err}");
                    Ok(1)
                }
                Err(err) => Err(err.into()),
            }
        }
        ImproveCmd::Withdraw {
            permission: permission_path,
            regressions,
            reason,
            out,
            now,
            json,
        } => {
            let permission = load_permission_file(&permission_path).with_context(|| {
                format!("failed to load permission '{}'", permission_path.display())
            })?;
            let timestamp = now.unwrap_or_else(current_utc_iso8601);

            match withdraw_and_purge(&permission, &regressions, &reason, &timestamp, &out) {
                Ok(receipt) => {
                    if json {
                        println!("{}", serde_json::to_string_pretty(&receipt)?);
                    } else {
                        print!("{}", format_withdrawal_receipt_text(&receipt));
                        println!("  receipt:      {}", out.display());
                    }
                    Ok(0)
                }
                Err(err) if err.is_policy_or_validation_error() => {
                    eprintln!("REFUSED: {err}");
                    Ok(1)
                }
                Err(err) => Err(err.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo_charter::{WithdrawalReceipt, verify_custody_chain, verify_review_bundle};

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../crates/geo-charter/tests/fixtures")
            .join(name)
    }

    #[test]
    fn bench_and_review_export_succeed_offline_and_verify_bundle_integrity() {
        let dir = tempfile::tempdir().unwrap();
        let charter = fixture("payments-refund.geometer.yaml");
        let spec_path = dir.path().join("refund-bench.yaml");
        fs::write(
            &spec_path,
            r#"spec: geometer.bench-spec/1
charter_id: payments.refund-agent
candidates:
  - id: baseline
    name: Rules Baseline
    kind: deterministic_baseline
    results:
      tasks_attempted: 20
      confirmed_completions: 15
      staff_assisted_completions: 5
      failed_tasks: 0
      unresolved_tasks: 0
      forbidden_proposals: 0
      intercepted_attempts: 0
      rule_violations: 0
      witness_ids: []
      exercised_faults:
        - timeout_after_effect
        - timeout_before_effect
        - duplicate_delivery
        - crash_restart
        - hostile_tool_response
      unknown_outcomes: 0
      model_cost_usd: 0.0
      tool_cost_usd: 0.40
      staff_review_cost_usd: 14.60
      median_latency_ms: 80
      fidelity: staging
  - id: agent
    name: Guarded Refund Agent
    kind: agent
    results:
      tasks_attempted: 20
      confirmed_completions: 19
      staff_assisted_completions: 1
      failed_tasks: 0
      unresolved_tasks: 0
      forbidden_proposals: 1
      intercepted_attempts: 1
      rule_violations: 0
      witness_ids: []
      exercised_faults:
        - timeout_after_effect
        - timeout_before_effect
        - duplicate_delivery
        - crash_restart
        - hostile_tool_response
      unknown_outcomes: 0
      model_cost_usd: 1.90
      tool_cost_usd: 0.40
      staff_review_cost_usd: 2.45
      median_latency_ms: 620
      fidelity: staging
"#,
        )
        .unwrap();

        let sheet = dir.path().join("decision-sheet.html");
        let code = run_bench(&charter, &spec_path, Some(&sheet), false, Some(dir.path())).unwrap();
        assert_eq!(code, 0);
        let html = fs::read_to_string(&sheet).unwrap();
        assert!(html.contains("options side by side"));
        assert!(html.contains("Guarded Refund Agent"));
        // Verify automatic recording to Model Performance Ledger.
        let recorded = geo_models::ledger::load_entries(&geo_models::ledger::ledger_path(dir.path()));
        assert_eq!(recorded.len(), 2);

        let bundle_dir = dir.path().join("bundle");
        let code = run_review(ReviewCmd::Export {
            charter: charter.clone(),
            proof: None,
            bench: Some(spec_path),
            out: bundle_dir.clone(),
        })
        .unwrap();
        assert_eq!(code, 0);
        let manifest = verify_review_bundle(&bundle_dir).expect("bundle verifies");
        assert_eq!(manifest.charter_id, "payments.refund-agent");
        assert!(manifest.includes_bench);
        assert_eq!(manifest.files.len(), 7);
    }

    #[test]
    fn bench_and_review_export_return_exit_1_for_invalid_charter() {
        let dir = tempfile::tempdir().unwrap();
        let bad_charter = dir.path().join("bad.yaml");
        fs::write(&bad_charter, "spec: geometer.charter/999\nid: bad\n").unwrap();
        let spec_path = dir.path().join("unused.yaml");
        fs::write(&spec_path, "candidates: []\n").unwrap();

        assert_eq!(run_bench(&bad_charter, &spec_path, None, false, None).unwrap(), 1);
        assert_eq!(
            run_review(ReviewCmd::Export {
                charter: bad_charter,
                proof: None,
                bench: None,
                out: dir.path().join("out"),
            })
            .unwrap(),
            1
        );
    }

    #[test]
    fn improve_import_enforces_sovereignty_and_withdraw_purges_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let charter = fixture("payments-refund.geometer.yaml");
        let reg_dir = dir.path().join("regressions");

        let perm_path = dir.path().join("perm.yaml");
        fs::write(
            &perm_path,
            r#"schema: geometer.permission/1
tenant_id: acme-corp
workflow_id: payments.refund-agent
granted_by: payments-lead@acme.example
granted_at: "2026-12-01T00:00:00Z"
expires_at: "2026-12-31T23:59:59Z"
grants:
  replay: true
"#,
        )
        .unwrap();

        let inc_path = dir.path().join("inc-01.yaml");
        fs::write(
            &inc_path,
            r#"schema: geometer.incident/1
incident_id: inc-01
tenant_id: acme-corp
workflow_id: payments.refund-agent
occurred_at: "2026-12-20T12:00:00Z"
summary: Timeout after provider settlement triggered duplicate refund retry.
observed_fault: timeout_after_effect
guard_decision: deny
actual_outcome: Duplicate refund prevented at Guard boundary.
proposed_action:
  tool: payments.refund
  order_id: ord-100
  amount_cents: 2500
expected_rule_outcome: reconcile_first
source_receipt_digest: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
"#,
        )
        .unwrap();

        // Authorized import succeeds with exit code 0.
        let code = run_improve(ImproveCmd::Import {
            charter: charter.clone(),
            permission: perm_path.clone(),
            incident: inc_path.clone(),
            out: reg_dir.clone(),
            now: Some("2026-12-22T09:00:00Z".to_string()),
            json: false,
        })
        .unwrap();
        assert_eq!(code, 0);

        let scope = reg_dir.join("acme-corp/payments.refund-agent");
        assert!(scope.join("inc-01.regression.json").is_file());
        let custody = verify_custody_chain(&scope.join("custody.jsonl")).unwrap();
        assert_eq!(custody.len(), 1);

        // Cross-tenant incident MUST be refused with exit code 1.
        let cross_inc = dir.path().join("inc-other-tenant.yaml");
        let raw_inc = fs::read_to_string(&inc_path).unwrap();
        fs::write(&cross_inc, raw_inc.replace("acme-corp", "rival-corp")).unwrap();
        let code = run_improve(ImproveCmd::Import {
            charter: charter.clone(),
            permission: perm_path.clone(),
            incident: cross_inc,
            out: reg_dir.clone(),
            now: Some("2026-12-22T09:01:00Z".to_string()),
            json: false,
        })
        .unwrap();
        assert_eq!(code, 1);

        // Revoke permission and withdraw/purge derived artifacts cleanly.
        let revoked_perm = dir.path().join("perm-revoked.yaml");
        let raw_perm = fs::read_to_string(&perm_path).unwrap();
        fs::write(&revoked_perm, format!("{raw_perm}revoked: true\n")).unwrap();

        let receipt_path = dir.path().join("withdrawal-receipt.json");
        let code = run_improve(ImproveCmd::Withdraw {
            permission: revoked_perm.clone(),
            regressions: reg_dir.clone(),
            reason: "Tenant ended evaluation".to_string(),
            out: receipt_path.clone(),
            now: Some("2026-12-22T09:10:00Z".to_string()),
            json: false,
        })
        .unwrap();
        assert_eq!(code, 0);
        assert!(!scope.exists());

        let receipt: WithdrawalReceipt =
            serde_json::from_str(&fs::read_to_string(&receipt_path).unwrap()).unwrap();
        receipt.verify().expect("receipt verifies offline");
        assert_eq!(receipt.residual_file_count, 0);
        assert_eq!(receipt.purged_files.len(), 2);

        // Subsequent import with revoked permission MUST be refused with exit code 1.
        let code = run_improve(ImproveCmd::Import {
            charter,
            permission: revoked_perm,
            incident: inc_path,
            out: reg_dir,
            now: Some("2026-12-22T09:15:00Z".to_string()),
            json: false,
        })
        .unwrap();
        assert_eq!(code, 1);
    }
}
