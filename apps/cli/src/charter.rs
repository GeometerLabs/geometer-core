//! Charter validation, G1-G4 assurance level evaluation, and self-contained
//! 1-page executive review HTML generation for the unified `geo` CLI.
//!
//! Backed directly by [`geo_charter`] so `geo charter validate`,
//! `geo check-level`, and `geo report` produce identical digests, verdicts,
//! honesty warnings, and HTML reports to the standalone `geo-charter` binary.
//! All three commands run completely offline without touching `$GEO_HOME` or
//! any runtime container.

use anyhow::{Context, Result};
use clap::Subcommand;
use geo_charter::{Charter, ProofSummary, evaluate_level, render_review_html, validate_charter};
use std::fs;
use std::path::{Path, PathBuf};

/// Subcommands under `geo charter`.
#[derive(Subcommand)]
pub(crate) enum CharterCmd {
    /// Validate a geometer.charter/1 JSON file and print its canonical digest.
    Validate {
        /// Path to the charter JSON file.
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
}

fn read_charter(path: &Path) -> Result<Charter> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read charter '{}'", path.display()))?;
    serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse charter JSON '{}'", path.display()))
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

/// Dispatch `geo charter ...`.
pub(crate) fn run_charter(cmd: CharterCmd) -> Result<i32> {
    match cmd {
        CharterCmd::Validate { file } => {
            let charter = read_charter(&file)?;
            match validate_charter(&charter) {
                Ok(()) => {
                    println!(
                        "OK: charter '{}' ({}) is valid\ndigest: {}",
                        charter.id,
                        charter.schema,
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

/// Execute `geo check-level <file.json> [--proof <proof.json>] [--json]`.
///
/// Upholds the core epistemic invariant: unknown never promotes to pass.
/// Untested rules, inconclusive observations, shadow-only guards, and
/// unverified evidence packs are surfaced explicitly.
pub(crate) fn run_check_level(file: &Path, proof_path: Option<&Path>, json: bool) -> Result<i32> {
    let charter = read_charter(file)?;
    let proof = proof_path.map(read_proof).transpose()?;
    match evaluate_level(&charter, proof.as_ref()) {
        Ok(eval) => {
            if json {
                println!("{}", serde_json::to_string_pretty(&eval)?);
            } else {
                println!("Charter:  {} ({})", charter.name, charter.id);
                println!("Digest:   {}", eval.charter_digest);
                println!("Achieved: {}", eval.achieved.label());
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

/// Execute `geo report <file.json> [--proof <proof.json>] --out <review.html>`.
///
/// Renders a self-contained single-page printable HTML executive review
/// (zero external CSS, JS, or web fonts) showing the G1-G4 assurance ladder,
/// honesty warnings, untested gaps, rule verdicts, and blast-radius bounds.
pub(crate) fn run_report(file: &Path, proof_path: Option<&Path>, out: &Path) -> Result<i32> {
    let charter = read_charter(file)?;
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
