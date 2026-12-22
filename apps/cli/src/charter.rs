//! Charter validation, G1-G4 assurance level evaluation, and self-contained
//! 1-page executive review HTML generation for the unified `geo` CLI.
//!
//! Backed directly by [`geo_charter`] so `geo charter validate`,
//! `geo check-level`, and `geo report` accept both YAML (`.geometer.yaml`,
//! `.yaml`, `.yml`) and JSON (`.json`) files conforming to `geometer.charter/1`,
//! and produce identical digests, verdicts, honesty warnings, and HTML reports
//! to the standalone `geo-charter` binary. All three commands run completely
//! offline without touching `$GEO_HOME` or any runtime container.

use anyhow::{Context, Result};
use clap::Subcommand;
use geo_charter::{
    Charter, CharterParseError, ProofSummary, evaluate_level, read_charter_file_unchecked,
    render_review_html, validate_charter,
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

enum LoadedCharter {
    Parsed(Charter),
    SchemaInvalid { format: &'static str, message: String },
}

fn read_charter(path: &Path) -> Result<LoadedCharter> {
    match read_charter_file_unchecked(path) {
        Ok(charter) => Ok(LoadedCharter::Parsed(charter)),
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
                println!("Charter:  {} ({})", charter.title, charter.id);
                println!("Digest:   {}", eval.charter_digest);
                println!(
                    "Achieved: {} (target: {})",
                    eval.achieved.label(),
                    eval.target_level.code()
                );
                if !eval.honesty_warnings.is_empty() {
                    println!("\nHonesty warnings:");
                    for w in &eval.honesty_warnings {
                        println!("  ! {w}");
                    }
                }
                if !eval.untested_gaps.is_empty() {
                    println!("\nUntested gaps:");
                    for g in &eval.untested_gaps {
                        println!("  - {g}");
                    }
                }
                if !eval.missing_for_next.is_empty() {
                    println!("\nMissing for next level:");
                    for m in &eval.missing_for_next {
                        println!("  * {m}");
                    }
                }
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
            if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent).with_context(|| {
                    format!("failed to create output directory '{}'", parent.display())
                })?;
            }
            fs::write(out, html)
                .with_context(|| format!("failed to write report '{}'", out.display()))?;
            println!("Wrote executive review report to {}", out.display());
            Ok(0)
        }
        Err(err) => {
            print_validation_errors(&err);
            Ok(1)
        }
    }
}
