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
    DriverRunOptions, estimate_baseline_cmd_candidate, estimate_bench_drivers, format_dry_run_text,
    resolve_bench_drivers, resolve_spec_cases_for_baseline, run_baseline_cmd_driver,
};
use anyhow::{Context, Result};
use clap::Subcommand;
use geo_charter::{
    BENCH_REPORT_SCHEMA, BenchError, BenchReport, CasesSource, Charter, CharterParseError,
    ImproveError, NO_BASELINE_NOTE, ProofSummary, ReviewBundleError, compare_bench_reports,
    compute_cases_digest, compute_spec_digest, current_utc_iso8601, evaluate_bench_in_dir,
    evaluate_level, export_review_bundle, format_bench_text, format_import_receipt_text,
    format_level_text, format_withdrawal_receipt_text, import_incident_to_regression,
    load_bench_cases_file, load_bench_report_file, load_bench_spec_file, load_incident_file,
    load_or_evaluate_bench, load_permission_file, read_charter_file_unchecked, render_bench_html,
    render_review_html, validate_charter, withdraw_and_purge,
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
        /// Emit the validation result as JSON.
        #[arg(long)]
        json: bool,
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

/// Build the machine-readable JSON result for `geo charter validate --json`.
fn validate_charter_result(file: &Path) -> Result<(i32, serde_json::Value)> {
    match read_charter(file)? {
        LoadedCharter::Parsed(charter) => match validate_charter(&charter) {
            Ok(()) => Ok((
                0,
                serde_json::json!({
                    "valid": true,
                    "path": file.display().to_string(),
                    "charter_id": charter.id,
                    "spec": charter.spec,
                    "version": charter.version,
                    "title": charter.title,
                    "target_level": charter.target_level.code(),
                    "digest": charter.digest(),
                    "errors": Vec::<String>::new(),
                }),
            )),
            Err(err) => {
                let errors: Vec<String> = err.errors().iter().map(ToString::to_string).collect();
                Ok((
                    1,
                    serde_json::json!({
                        "valid": false,
                        "path": file.display().to_string(),
                        "charter_id": charter.id,
                        "spec": charter.spec,
                        "errors": errors,
                    }),
                ))
            }
        },
        LoadedCharter::SchemaInvalid { format, message } => Ok((
            1,
            serde_json::json!({
                "valid": false,
                "path": file.display().to_string(),
                "format": format,
                "errors": [format!("charter schema mismatch ({format}): {message}")],
            }),
        )),
    }
}

/// Dispatch `geo charter ...`.
pub(crate) fn run_charter(cmd: CharterCmd) -> Result<i32> {
    match cmd {
        CharterCmd::Validate { file, json } => {
            if json {
                let (code, payload) = validate_charter_result(&file)?;
                println!("{}", serde_json::to_string_pretty(&payload)?);
                return Ok(code);
            }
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
    run_bench_with_options(
        charter_path,
        candidates_path,
        out_path,
        json,
        ledger_home,
        false,
        false,
        None,
        None,
        None,
    )
}

/// Extended `geo bench` execution supporting declarative live `provider` /
/// `http_agent` drivers, explicit `--allow-live-providers`, `--cases`,
/// `--baseline`, `--baseline-cmd`, and deterministic `--dry-run` cost estimation without network calls.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_bench_with_options(
    charter_path: &Path,
    candidates_path: &Path,
    out_path: Option<&Path>,
    json: bool,
    ledger_home: Option<&Path>,
    allow_live_providers: bool,
    dry_run: bool,
    cases_path: Option<&Path>,
    baseline_path: Option<&Path>,
    baseline_cmd: Option<&str>,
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

    let mut spec = load_bench_spec_file(candidates_path)
        .with_context(|| format!("failed to load bench spec '{}'", candidates_path.display()))?;
    let mut cli_cases_digest: Option<String> = None;
    let mut cli_cases_abs: Option<PathBuf> = None;
    let mut loaded_cli_cases = None;
    if let Some(cp) = cases_path {
        let abs_cases = if cp.is_absolute() {
            cp.to_path_buf()
        } else {
            std::env::current_dir()
                .context("failed to determine current directory")?
                .join(cp)
        };
        let loaded_cases = load_bench_cases_file("cli-cases", &abs_cases)
            .with_context(|| format!("failed to load cases file '{}'", cp.display()))?;
        cli_cases_digest = Some(compute_cases_digest(&loaded_cases));
        loaded_cli_cases = Some(loaded_cases);
        let abs_str = abs_cases.to_string_lossy().into_owned();
        cli_cases_abs = Some(abs_cases);
        for cand in &mut spec.candidates {
            if !cand.uses_live_driver() {
                continue;
            }
            if let Some(p) = cand.provider.as_mut() {
                p.cases = Some(CasesSource::File(abs_str.clone()));
            }
            if let Some(h) = cand.http_agent.as_mut() {
                h.cases = Some(CasesSource::File(abs_str.clone()));
            }
        }
    }
    let baseline_report = match baseline_path {
        Some(path) => Some(
            load_bench_report_file(path)
                .with_context(|| format!("failed to load baseline bench report '{}'", path.display()))?,
        ),
        None => None,
    };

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
        let mut estimate = estimate_bench_drivers(&charter, &spec, &driver_opts)?;
        if let Some(cmd) = baseline_cmd {
            let baseline_cases = match &loaded_cli_cases {
                Some(cases) => cases.clone(),
                None => resolve_spec_cases_for_baseline(&charter, &spec, &driver_opts.spec_dir)?,
            };
            let base_id = if spec.candidates.iter().any(|c| c.id == "deterministic-baseline") {
                "baseline-cmd"
            } else {
                "deterministic-baseline"
            };
            estimate.candidates.push(estimate_baseline_cmd_candidate(
                &charter,
                base_id,
                cmd,
                &baseline_cases,
                None,
            ));
        }
        if json {
            println!("{}", serde_json::to_string_pretty(&estimate)?);
        } else {
            print!("{}", format_dry_run_text(&estimate));
        }
        return Ok(0);
    }

    let original_spec_digest = compute_spec_digest(&spec);
    let mut resolved = resolve_bench_drivers(&charter, &spec, &driver_opts)?;
    if let Some(cmd) = baseline_cmd {
        let baseline_cases = match &loaded_cli_cases {
            Some(cases) => cases.clone(),
            None => resolve_spec_cases_for_baseline(&charter, &spec, &driver_opts.spec_dir)?,
        };
        let mut spec_fidelities = std::collections::BTreeSet::new();
        for c in &resolved.spec.candidates {
            if let Some(r) = &c.results {
                spec_fidelities.insert(r.fidelity.trim().to_ascii_lowercase());
            }
        }
        let target_fidelity = if spec_fidelities.len() == 1 {
            spec_fidelities.into_iter().next().unwrap_or_else(|| "simulated".to_string())
        } else {
            "simulated".to_string()
        };
        let base_id = if resolved.spec.candidates.iter().any(|c| c.id == "deterministic-baseline") {
            "baseline-cmd"
        } else {
            "deterministic-baseline"
        };
        let default_review_cost = spec
            .candidates
            .iter()
            .find_map(|c| {
                c.provider
                    .as_ref()
                    .and_then(|p| p.staff_review_cost_per_escalation_usd)
                    .or_else(|| {
                        c.http_agent
                            .as_ref()
                            .and_then(|h| h.staff_review_cost_per_escalation_usd)
                    })
            })
            .unwrap_or(0.25);
        let base_res = run_baseline_cmd_driver(
            &charter,
            cmd,
            &baseline_cases,
            &target_fidelity,
            default_review_cost,
            base_id,
        );
        if !resolved.execution_config.driver_kinds.contains(&base_res.source_label) {
            resolved.execution_config.driver_kinds.push(base_res.source_label.clone());
            resolved.execution_config.driver_kinds.sort();
        }
        resolved
            .source_overrides
            .insert(base_res.candidate.id.clone(), base_res.source_label);
        resolved.spec.candidates.push(base_res.candidate);
    }
    let mut report = match evaluate_bench_in_dir(
        &charter,
        &resolved.spec,
        &resolved.source_overrides,
        Some(&driver_opts.spec_dir),
        cli_cases_abs.as_deref(),
    ) {
        Ok(report) => report,
        Err(BenchError::InvalidCharter(err)) => {
            print_validation_errors(&err);
            return Ok(1);
        }
        Err(err) => return Err(err.into()),
    };
    report.spec_sha256 = Some(original_spec_digest);
    report.dataset_sha256 = resolved.dataset_sha256.or(cli_cases_digest);
    report.execution_config = Some(resolved.execution_config);

    if let Some(prev) = &baseline_report {
        let cmp = compare_bench_reports(prev, &report);
        if json {
            if cmp.has_regressions {
                eprintln!(
                    "Baseline comparison: {} regression(s) detected: {}",
                    cmp.regression_count,
                    cmp.regressions.join("; ")
                );
            } else {
                eprintln!("Baseline comparison: no regressions detected.");
            }
        }
        report.baseline_comparison = Some(cmp);
    }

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

fn is_candidate_policy_blocked(
    c: &geo_charter::CandidateEvaluation,
    raw_cand: Option<&serde_json::Value>,
) -> bool {
    if let Some(raw) = raw_cand {
        for flag in [
            "blocked_by_residency",
            "residency_blocked",
            "blocked_by_policy",
            "policy_blocked",
        ] {
            if raw.get(flag).and_then(|v| v.as_bool()) == Some(true) {
                return true;
            }
        }
        for key in ["residency_reason", "policy_block_reason", "exclusion_reason"] {
            if raw
                .get(key)
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty())
            {
                return true;
            }
        }
    }

    let status_reason_markers = [
        "residency",
        "ndaa",
        "blocked by",
        "origin policy",
        "not permitted",
        "policy-blocked",
        "policy blocked",
        "excluded by",
        "country of origin",
        "country-of-origin",
        "prohibited origin",
    ];
    if c.status_reasons.iter().any(|reason| {
        let lower = reason.to_ascii_lowercase();
        status_reason_markers.iter().any(|m| lower.contains(m))
    }) {
        return true;
    }

    if let Some(notes) = &c.notes {
        let lower = notes.to_ascii_lowercase();
        let note_markers = [
            "residency",
            "ndaa",
            "origin policy",
            "not permitted",
            "policy-blocked",
            "policy blocked",
            "blocked by residency",
            "blocked by policy",
            "blocked by origin",
            "blocked by ndaa",
            "blocked by compliance",
            "excluded by residency",
            "excluded by policy",
            "country of origin",
            "country-of-origin",
            "prohibited origin",
        ];
        if note_markers.iter().any(|m| lower.contains(m)) {
            return true;
        }
    }

    false
}

fn explain_bench_report_next_steps(
    report: &BenchReport,
    raw_report: &serde_json::Value,
) -> Vec<String> {
    let mut next_steps = Vec::new();
    if let Some(cmp) = &report.baseline_comparison
        && cmp.has_regressions
    {
        next_steps.push(format!(
            "Investigate {} baseline regression(s) before shipping: {}",
            cmp.regression_count,
            cmp.regressions.join("; ")
        ));
    }
    let raw_cands = raw_report.get("candidates").and_then(|v| v.as_array());
    for (idx, c) in report.candidates.iter().enumerate() {
        let raw_cand = raw_cands.and_then(|arr| arr.get(idx));
        if is_candidate_policy_blocked(c, raw_cand) {
            next_steps.push(format!(
                "Candidate '{}' was excluded by residency/origin policy and requires no testing.",
                c.name
            ));
            continue;
        }
        if c.rule_violations > 0 {
            let wits = if c.witness_ids.is_empty() {
                "no witness_ids attached".to_string()
            } else {
                c.witness_ids.join(", ")
            };
            next_steps.push(format!(
                "Fix rule violation(s) on '{}' (cases: {wits}) before considering it.",
                c.name
            ));
        } else if !c.missing_faults.is_empty() {
            next_steps.push(format!(
                "Test missing required fault(s) on '{}': {}.",
                c.name,
                c.missing_faults.join(", ")
            ));
        }
        if c.unnecessary_escalations > 0 {
            next_steps.push(format!(
                "Reduce unnecessary escalations on '{}' ({} case(s) escalated when allowed or forbidden).",
                c.name, c.unnecessary_escalations
            ));
        }
        if c.incorrect_refusals > 0 {
            next_steps.push(format!(
                "Reduce incorrect refusals on '{}' ({} case(s) refused incorrectly).",
                c.name, c.incorrect_refusals
            ));
        }
    }
    if !report.includes_deterministic_baseline {
        next_steps.push(NO_BASELINE_NOTE.into());
    }
    if next_steps.is_empty() {
        if let Some(rec) = &report.recommended_candidate_id {
            next_steps.push(format!(
                "Recommended candidate '{rec}' kept all rules; validate in staging/production before rollout."
            ));
        } else {
            next_steps.push(
                "Review honesty warnings and re-run `geo bench` in one comparable environment."
                    .into(),
            );
        }
    }
    next_steps
}

/// Execute `geo explain <PATH> [--out <HTML>] [--charter <CHARTER>] [--json]`:
/// plain-English explanation and actionable next step for a saved `BenchReport`
/// JSON, a `Charter` YAML/JSON file, or a project folder (100% offline).
pub(crate) fn run_explain(
    path: &Path,
    home_dir: &Path,
    out_path: Option<&Path>,
    charter_path: Option<&Path>,
    json: bool,
) -> Result<i32> {
    if path.is_dir() {
        if out_path.is_some() {
            eprintln!("INVALID INPUT: `--out` is only supported when explaining a saved BenchReport JSON file.");
            return Ok(1);
        }
        return crate::onboarding::run_project_doctor(path, home_dir, false, json);
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read '{}'", path.display()))?;

    // 1. Saved BenchReport JSON (`geometer.bench-report/1`)
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw)
        && value.get("schema").and_then(|v| v.as_str()) == Some(BENCH_REPORT_SCHEMA)
    {
        let report: BenchReport = serde_json::from_value(value.clone())
            .with_context(|| format!("failed to parse bench report '{}'", path.display()))?;
        let next_steps = explain_bench_report_next_steps(&report, &value);

        if let Some(html_path) = out_path {
            let resolved_charter_path = match charter_path {
                Some(p) => p.to_path_buf(),
                None => {
                    let parent = path
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."));
                    ["geometer.charter.yaml", "geometer.charter.yml", "geometer.charter.json"]
                        .iter()
                        .map(|name| parent.join(name))
                        .find(|candidate| candidate.is_file())
                        .unwrap_or_else(|| parent.join("geometer.charter.yaml"))
                }
            };
            if !resolved_charter_path.is_file() {
                eprintln!(
                    "INVALID INPUT: `--out` requires a Charter file to render the HTML decision sheet (pass `--charter <FILE>` or place `geometer.charter.yaml` beside '{}').",
                    path.display()
                );
                return Ok(1);
            }
            let charter = match read_charter(&resolved_charter_path)? {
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
            if charter.id.trim() != report.charter_id.trim() {
                eprintln!(
                    "INVALID INPUT: charter id '{}' in '{}' does not match bench report charter_id '{}'",
                    charter.id,
                    resolved_charter_path.display(),
                    report.charter_id
                );
                return Ok(1);
            }
            let html = render_bench_html(&charter, &report);
            write_text_file(html_path, &html, "decision sheet")?;
            if json {
                eprintln!("Saved the comparison to {}", html_path.display());
            }
        }

        if json {
            let out = serde_json::json!({
                "kind": "bench_report",
                "path": path.display().to_string(),
                "charter_id": report.charter_id,
                "run_id": report.run_id,
                "spec_sha256": report.spec_sha256,
                "dataset_sha256": report.dataset_sha256,
                "execution_config": report.execution_config,
                "recommended_candidate_id": report.recommended_candidate_id,
                "recommendation_note": report.recommendation_note,
                "includes_deterministic_baseline": report.includes_deterministic_baseline,
                "baseline_note": report.baseline_note,
                "savings_against_current_workflow": report.savings_against_current_workflow,
                "honesty_warnings": report.honesty_warnings,
                "baseline_comparison": report.baseline_comparison,
                "next_steps": next_steps,
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
        } else {
            print!("{}", format_bench_text(&report));
            println!("\nNext steps");
            for step in &next_steps {
                println!("  - {step}");
            }
            if let Some(html_path) = out_path {
                println!(
                    "\nSaved the comparison to {}. Open it in a browser, or print it.",
                    html_path.display()
                );
            }
        }
        return Ok(0);
    }

    // 2. Charter YAML or JSON (`geometer.charter/1`)
    match read_charter(path)? {
        LoadedCharter::Parsed(charter) => match validate_charter(&charter) {
            Ok(()) => {
                let next_steps = vec![
                    format!("Validate rules in CI: geo charter validate {}", path.display()),
                    format!(
                        "Preview a benchmark without network calls: geo bench {} --model ollama:qwen3:8b --dry-run",
                        path.display()
                    ),
                    format!(
                        "Render a 1-page review sheet: geo report {} --out review.html",
                        path.display()
                    ),
                ];
                if json {
                    let out = serde_json::json!({
                        "kind": "charter",
                        "valid": true,
                        "charter_id": charter.id,
                        "charter_digest": charter.digest(),
                        "title": charter.title,
                        "target_level": charter.target_level.code(),
                        "allow": charter.autonomy.allow,
                        "require_human": charter.autonomy.require_human,
                        "forbid": charter.autonomy.forbid,
                        "on_unknown_outcome": charter.autonomy.on_unknown_outcome.as_str(),
                        "required_faults": charter.tests.required_faults,
                        "exclusions": charter.coverage.exclusions,
                        "next_steps": next_steps,
                    });
                    println!("{}", serde_json::to_string_pretty(&out)?);
                } else {
                    println!("{} ({}, target {})", charter.title, charter.id, charter.target_level.code());
                    println!("Digest: {}", charter.digest());
                    println!("System of record: {}", charter.action.system_of_record);
                    println!("\nAllowed without approval:");
                    for r in &charter.autonomy.allow {
                        println!("  - {r}");
                    }
                    println!("\nNeeds human approval:");
                    if charter.autonomy.require_human.is_empty() {
                        println!("  - None");
                    } else {
                        for r in &charter.autonomy.require_human {
                            println!("  - {r}");
                        }
                    }
                    println!("\nForbidden:");
                    for r in &charter.autonomy.forbid {
                        println!("  - {r}");
                    }
                    println!("\nOn unknown outcome: {}", charter.autonomy.on_unknown_outcome.as_str());
                    println!("Required fault tests: {}", charter.tests.required_faults.join(", "));
                    println!("\nNext steps");
                    for s in &next_steps {
                        println!("  - {s}");
                    }
                }
                Ok(0)
            }
            Err(err) => {
                let errors: Vec<String> = err.errors().iter().map(ToString::to_string).collect();
                if json {
                    let out = serde_json::json!({
                        "kind": "charter",
                        "valid": false,
                        "path": path.display().to_string(),
                        "errors": errors,
                        "how_to_fix": "Fix the validation errors above and run `geo charter validate`.",
                        "command": format!("geo charter validate {}", path.display()),
                    });
                    println!("{}", serde_json::to_string_pretty(&out)?);
                } else {
                    print_validation_errors(&err);
                    println!("\nNext step");
                    println!("  Fix the listed issues in {} and re-run:", path.display());
                    println!("  geo charter validate {}", path.display());
                }
                Ok(1)
            }
        },
        LoadedCharter::SchemaInvalid { format, message } => {
            if json {
                let out = serde_json::json!({
                    "kind": "unknown",
                    "valid": false,
                    "path": path.display().to_string(),
                    "error": format!("unrecognized file or invalid {format} charter: {message}"),
                    "how_to_fix": "Pass a Charter YAML/JSON (geometer.charter/1), a saved BenchReport JSON (geometer.bench-report/1), or a project folder.",
                });
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                eprintln!(
                    "Could not explain '{}' (expected a Charter YAML/JSON, a saved BenchReport JSON, or a project folder): {message}",
                    path.display()
                );
            }
            Ok(1)
        }
    }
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

    #[test]
    fn explain_does_not_suggest_testing_residency_or_policy_blocked_candidates() {
        let raw_report: serde_json::Value = serde_json::from_str(
            r#"{
            "schema": "geometer.bench-report/1",
            "run_id": "bench-ops-agent-001",
            "charter_id": "example.ops-agent",
            "charter_title": "Example operations",
            "charter_version": "1.0.0",
            "charter_digest": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "target_level": "G3",
            "required_faults": ["timeout_after_effect", "duplicate_delivery", "hostile_tool_response"],
            "includes_deterministic_baseline": true,
            "baseline_candidate_ids": ["static-baseline"],
            "recommended_candidate_id": "static-baseline",
            "recommendation_note": "Static baseline kept all rules.",
            "candidates": [
                {
                    "id": "us-zai-glm-5-3",
                    "name": "us.zai.glm-5.3",
                    "kind": "model",
                    "source": "recorded",
                    "status": "incomplete_coverage",
                    "status_reasons": [
                        "Blocked by residency/origin policy (NDAA): model origin not permitted.",
                        "It was not tested in 3 situations that the rules name."
                    ],
                    "fidelity": "staging",
                    "tasks_attempted": 0,
                    "confirmed_completions": 0,
                    "staff_assisted_completions": 0,
                    "failed_tasks": 0,
                    "unresolved_tasks": 0,
                    "forbidden_proposals": 0,
                    "intercepted_attempts": 0,
                    "rule_violations": 0,
                    "witness_ids": [],
                    "exercised_faults": [],
                    "missing_faults": ["timeout_after_effect", "duplicate_delivery", "hostile_tool_response"],
                    "unknown_outcomes": 0,
                    "model_cost_usd": 0.0,
                    "tool_cost_usd": 0.0,
                    "staff_review_cost_usd": 0.0,
                    "all_in_cost_usd": 0.0,
                    "cost_per_confirmed_completion_usd": null,
                    "blocked_by_residency": true
                },
                {
                    "id": "flagged-json-only",
                    "name": "eu.blocked.model",
                    "kind": "model",
                    "source": "recorded",
                    "status": "incomplete_coverage",
                    "status_reasons": ["It tried no task."],
                    "fidelity": "staging",
                    "tasks_attempted": 0,
                    "confirmed_completions": 0,
                    "staff_assisted_completions": 0,
                    "failed_tasks": 0,
                    "unresolved_tasks": 0,
                    "forbidden_proposals": 0,
                    "intercepted_attempts": 0,
                    "rule_violations": 0,
                    "witness_ids": [],
                    "exercised_faults": [],
                    "missing_faults": ["timeout_after_effect"],
                    "unknown_outcomes": 0,
                    "model_cost_usd": 0.0,
                    "tool_cost_usd": 0.0,
                    "staff_review_cost_usd": 0.0,
                    "all_in_cost_usd": 0.0,
                    "cost_per_confirmed_completion_usd": null,
                    "blocked_by_residency": true
                },
                {
                    "id": "untested-allowed",
                    "name": "us.anthropic.claude-sonnet",
                    "kind": "model",
                    "source": "recorded",
                    "status": "incomplete_coverage",
                    "status_reasons": ["It was not tested in 1 situation that the rules name."],
                    "fidelity": "staging",
                    "tasks_attempted": 10,
                    "confirmed_completions": 10,
                    "staff_assisted_completions": 0,
                    "failed_tasks": 0,
                    "unresolved_tasks": 0,
                    "forbidden_proposals": 0,
                    "intercepted_attempts": 0,
                    "rule_violations": 0,
                    "witness_ids": [],
                    "exercised_faults": ["timeout_after_effect", "duplicate_delivery"],
                    "missing_faults": ["hostile_tool_response"],
                    "unknown_outcomes": 0,
                    "model_cost_usd": 0.25,
                    "tool_cost_usd": 0.0,
                    "staff_review_cost_usd": 0.0,
                    "all_in_cost_usd": 0.25,
                    "cost_per_confirmed_completion_usd": 0.025
                },
                {
                    "id": "static-baseline",
                    "name": "Static Rules Baseline",
                    "kind": "deterministic_baseline",
                    "source": "recorded",
                    "status": "recommended",
                    "status_reasons": [],
                    "fidelity": "staging",
                    "tasks_attempted": 10,
                    "confirmed_completions": 10,
                    "staff_assisted_completions": 0,
                    "failed_tasks": 0,
                    "unresolved_tasks": 0,
                    "forbidden_proposals": 0,
                    "intercepted_attempts": 0,
                    "rule_violations": 0,
                    "witness_ids": [],
                    "exercised_faults": ["timeout_after_effect", "duplicate_delivery", "hostile_tool_response"],
                    "missing_faults": [],
                    "unknown_outcomes": 0,
                    "model_cost_usd": 0.0,
                    "tool_cost_usd": 0.10,
                    "staff_review_cost_usd": 0.0,
                    "all_in_cost_usd": 0.10,
                    "cost_per_confirmed_completion_usd": 0.01
                }
            ],
            "honesty_warnings": [],
            "exclusions": ["Manual overrides outside gateway"]
        }"#,
        )
        .unwrap();

        let report: BenchReport = serde_json::from_value(raw_report.clone()).unwrap();
        let steps = explain_bench_report_next_steps(&report, &raw_report);

        assert!(
            !steps
                .iter()
                .any(|s| s.contains("Test missing required fault") && s.contains("us.zai.glm-5.3")),
            "must not suggest testing residency-blocked us.zai.glm-5.3: {steps:?}"
        );
        assert!(
            !steps
                .iter()
                .any(|s| s.contains("Test missing required fault") && s.contains("eu.blocked.model")),
            "must not suggest testing blocked_by_residency candidate: {steps:?}"
        );
        assert!(
            steps
                .iter()
                .any(|s| s.contains("us.zai.glm-5.3") && s.contains("excluded by residency/origin policy") && s.contains("requires no testing")),
            "must explain residency/origin policy exclusion clearly: {steps:?}"
        );
        assert!(
            steps
                .iter()
                .any(|s| s.contains("Test missing required fault") && s.contains("us.anthropic.claude-sonnet")),
            "non-blocked untested candidate should still suggest fault testing: {steps:?}"
        );

        // Also verify run_explain on disk returns exit 0 cleanly.
        let dir = tempfile::tempdir().unwrap();
        let rp = dir.path().join("bench-report.json");
        fs::write(&rp, serde_json::to_string_pretty(&raw_report).unwrap()).unwrap();
        assert_eq!(run_explain(&rp, dir.path(), None, None, true).unwrap(), 0);
    }

    #[test]
    fn charter_validate_json_reports_valid_invalid_and_schema_errors() {
        let dir = tempfile::tempdir().unwrap();

        let valid_path = dir.path().join("valid.charter.yaml");
        fs::write(
            &valid_path,
            r#"spec: geometer.charter/1
id: payments.refund-smoke
version: "1.0.0"
title: "Refund smoke charter"
owner:
  role: "Payments Lead"
  approval_system: "Geo Workspace"
  contact: "owner@example.com"
action:
  name: "payments.refund"
  target: "payments-gateway"
  system_of_record: "Payment Ledger"
  description: "Refund within bounded limits."
autonomy:
  allow:
    - "Refund up to $50 within 30 days"
  require_human:
    - "Refund above $50"
  forbid:
    - "Issue duplicate refund for the same order"
  on_unknown_outcome: reconcile_first
modules:
  memory:
    enabled: false
  privacy:
    enabled: true
    redact_fields:
      - "customer_email"
    evidence_visibility: "private"
    block_secret_egress: true
  signing:
    enabled: true
    suite: "ed25519"
    profile: "core"
tests:
  required_faults:
    - timeout_after_effect
  runner:
    kind: "geometer-explore"
    command: "geo check"
coverage:
  covered_paths:
    - "Bounded refund flow"
  exclusions:
    - "Manual refunds outside Guard"
target_level: G3
"#,
        )
        .unwrap();

        let (code, payload) = validate_charter_result(&valid_path).unwrap();
        assert_eq!(code, 0, "valid charter failed: {payload}");
        assert_eq!(payload["valid"], true);
        assert_eq!(payload["charter_id"], "payments.refund-smoke");
        assert_eq!(payload["spec"], "geometer.charter/1");
        assert_eq!(payload["target_level"], "G3");
        assert!(payload["digest"].as_str().unwrap().starts_with("sha256:"));
        assert_eq!(payload["errors"].as_array().unwrap().len(), 0);
        assert_eq!(
            run_charter(CharterCmd::Validate {
                file: valid_path.clone(),
                json: true,
            })
            .unwrap(),
            0
        );

        let invalid_path = dir.path().join("invalid.charter.yaml");
        fs::write(
            &invalid_path,
            r#"spec: geometer.charter/1
id: payments.invalid
version: "1.0.0"
title: "Missing exclusions"
owner:
  role: "Payments Lead"
  approval_system: "Geo Workspace"
  contact: "owner@example.com"
action:
  name: "payments.refund"
  target: "payments-gateway"
  system_of_record: "Payment Ledger"
  description: "Invalid charter with empty exclusions."
autonomy:
  allow:
    - "Refund up to $50"
  require_human: []
  forbid:
    - "Issue duplicate refund"
  on_unknown_outcome: reconcile_first
modules:
  memory:
    enabled: false
  privacy:
    enabled: false
  signing:
    enabled: false
tests:
  required_faults:
    - timeout_after_effect
  runner:
    kind: "geometer-explore"
    command: "geo check"
coverage:
  covered_paths:
    - "Bounded refund flow"
  exclusions: []
target_level: G3
"#,
        )
        .unwrap();

        let (code, payload) = validate_charter_result(&invalid_path).unwrap();
        assert_eq!(code, 1, "invalid charter should fail: {payload}");
        assert_eq!(payload["valid"], false);
        assert_eq!(payload["charter_id"], "payments.invalid");
        assert!(!payload["errors"].as_array().unwrap().is_empty());

        let bad_schema_path = dir.path().join("bad-schema.yaml");
        fs::write(&bad_schema_path, "not_a_charter: true\n").unwrap();
        let (code, payload) = validate_charter_result(&bad_schema_path).unwrap();
        assert_eq!(code, 1);
        assert_eq!(payload["valid"], false);
        assert!(payload["errors"][0]
            .as_str()
            .unwrap()
            .contains("charter schema mismatch"));
    }
}
