//! Offline CLI commands for ADR-0072 hardware-inspired software authority primitives:
//!
//! - `geo lease validate <file.json> [--json]` — validates a canonical `AuthorityLease`
//!   (space, time, saturating vector budgets, and optional freshness ceiling) and prints
//!   its canonical SHA-256 digest.
//! - `geo lease attenuate <parent.json> <child.json> [--now-ms <u64>] [--json]` — verifies
//!   strict monotonic attenuation (`child ⊑ parent`) for sub-agent delegation.
//! - `geo kernel eval <input.json> [--json]` — evaluates a canonical trace against the
//!   portable Layer-0 `AuthorityKernel` (`geo_rules::primitives::eval_canonical_json`),
//!   printing either the exact canonical JSON decisions or a counted plain-language report
//!   (count, never grade; unknown is never pass).
//!
//! All commands are completely offline and reuse [`geo_rules::primitives`] directly without
//! duplicating any enforcement logic.

use anyhow::{Context, Result};
use clap::Subcommand;
use geo_contracts::json::parse as parse_json;
use geo_contracts::{AuthorityLease, Canon, Digest, KernelDecision, KernelVerdict};
use geo_rules::primitives::{check_attenuation, eval_canonical_json, validate_lease};
use serde_json::json;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Subcommands under `geo lease`.
#[derive(Subcommand)]
pub(crate) enum LeaseCmd {
    /// Validate a canonical AuthorityLease JSON document and print its canonical digest.
    Validate {
        /// Path to the AuthorityLease JSON file (or '-' to read from stdin).
        #[arg(value_name = "FILE")]
        file: PathBuf,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Verify strict monotonic attenuation (child ⊑ parent) between a parent and child lease.
    Attenuate {
        /// Path to the parent AuthorityLease JSON file.
        #[arg(value_name = "PARENT")]
        parent: PathBuf,
        /// Path to the child AuthorityLease JSON file.
        #[arg(value_name = "CHILD")]
        child: PathBuf,
        /// Evaluation timestamp in milliseconds since Unix epoch (defaults to child.issued_ms).
        #[arg(long, value_name = "MS")]
        now_ms: Option<u64>,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

/// Subcommands under `geo kernel`.
#[derive(Subcommand)]
pub(crate) enum KernelCmd {
    /// Evaluate a canonical policy + trace document through the portable Layer-0 AuthorityKernel.
    Eval {
        /// Path to the canonical kernel input JSON file (or '-' to read from stdin).
        #[arg(value_name = "FILE")]
        file: PathBuf,
        /// Print the exact canonical JSON returned by eval_canonical_json.
        #[arg(long)]
        json: bool,
    },
}

/// Read raw bytes from a file path, or from stdin when the path is `"-"`.
fn read_input_bytes(path: &Path, label: &str) -> Result<Vec<u8>> {
    if path.as_os_str() == "-" {
        let mut buf = Vec::new();
        std::io::stdin()
            .read_to_end(&mut buf)
            .with_context(|| format!("failed to read {label} from stdin"))?;
        return Ok(buf);
    }
    fs::read(path).with_context(|| format!("failed to read {label} '{}'", path.display()))
}

/// Strictly decode an [`AuthorityLease`] using canonical contract decoding.
fn decode_lease_file(path: &Path, label: &str) -> Result<Result<AuthorityLease, String>> {
    let bytes = read_input_bytes(path, label)?;
    match AuthorityLease::decode(&bytes) {
        Ok(lease) => Ok(Ok(lease)),
        Err(err) => Ok(Err(format!("invalid {label} schema: {err}"))),
    }
}

/// Dispatch `geo lease ...`.
///
/// Exit codes follow the Geometer CLI contract:
/// - `0`: lease or attenuation check passed
/// - `1`: lease invalid or attenuation widening rejected
pub(crate) fn run_lease(cmd: LeaseCmd) -> Result<i32> {
    match cmd {
        LeaseCmd::Validate { file, json: as_json } => {
            let lease = match decode_lease_file(&file, "lease")? {
                Ok(l) => l,
                Err(msg) => return emit_lease_error("validate", &msg, as_json),
            };
            let digest = Digest::of(&lease.encode());
            match validate_lease(&lease) {
                Ok(()) => {
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "valid": true,
                                "lease_id": lease.id.as_str(),
                                "digest": digest.as_str(),
                                "tenant": lease.tenant.as_str(),
                                "subject": lease.subject.as_str(),
                                "parent_lease": lease.parent_lease.as_ref().map(|p| p.as_str()),
                                "issued_ms": lease.issued_ms,
                                "expires_ms": lease.expires_ms,
                                "max_staleness_ms": lease.max_staleness_ms,
                                "allowed_tools": lease.allowed_tools.iter().map(|t| t.as_str()).collect::<Vec<_>>(),
                                "allowed_operations": lease.allowed_operations,
                                "allowed_categories": lease.allowed_categories,
                                "budget_dimensions": lease.budgets.iter().map(|b| b.dimension.as_str()).collect::<Vec<_>>(),
                                "revoked_ms": lease.revoked_ms,
                            }))?
                        );
                    } else {
                        println!(
                            "OK: lease '{}' is valid\ndigest: {}\nscope: tenant={} subject={} tools={} operations={} budgets={}",
                            lease.id,
                            digest,
                            lease.tenant,
                            lease.subject,
                            lease.allowed_tools.len(),
                            lease.allowed_operations.len(),
                            lease.budgets.len(),
                        );
                    }
                    Ok(0)
                }
                Err(reason) => emit_lease_error("validate", &reason, as_json),
            }
        }
        LeaseCmd::Attenuate { parent, child, now_ms, json: as_json } => {
            let parent_lease = match decode_lease_file(&parent, "parent lease")? {
                Ok(l) => l,
                Err(msg) => return emit_lease_error("attenuate", &msg, as_json),
            };
            let child_lease = match decode_lease_file(&child, "child lease")? {
                Ok(l) => l,
                Err(msg) => return emit_lease_error("attenuate", &msg, as_json),
            };
            let eval_now_ms = now_ms.unwrap_or(child_lease.issued_ms);
            let parent_digest = Digest::of(&parent_lease.encode());
            let child_digest = Digest::of(&child_lease.encode());
            match check_attenuation(&parent_lease, &child_lease, eval_now_ms) {
                Ok(()) => {
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "valid": true,
                                "parent_lease": parent_lease.id.as_str(),
                                "parent_digest": parent_digest.as_str(),
                                "child_lease": child_lease.id.as_str(),
                                "child_digest": child_digest.as_str(),
                                "now_ms": eval_now_ms,
                            }))?
                        );
                    } else {
                        println!(
                            "OK: child lease '{}' strictly attenuates parent '{}' at {}ms\nparent_digest: {}\nchild_digest:  {}",
                            child_lease.id, parent_lease.id, eval_now_ms, parent_digest, child_digest
                        );
                    }
                    Ok(0)
                }
                Err(reason) => {
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "valid": false,
                                "parent_lease": parent_lease.id.as_str(),
                                "child_lease": child_lease.id.as_str(),
                                "now_ms": eval_now_ms,
                                "error": reason,
                            }))?
                        );
                    } else {
                        eprintln!(
                            "ATTENUATION REJECTED ('{}' -> '{}'): {reason}",
                            parent_lease.id, child_lease.id
                        );
                    }
                    Ok(1)
                }
            }
        }
    }
}

fn emit_lease_error(op: &str, reason: &str, as_json: bool) -> Result<i32> {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "valid": false,
                "operation": op,
                "error": reason,
            }))?
        );
    } else {
        eprintln!("INVALID LEASE: {reason}");
    }
    Ok(1)
}

/// Summary counts over a batch of [`KernelDecision`] outputs.
///
/// Follows the Geometer "count, never grade" discipline: every verdict class is counted
/// verbatim without collapsing `Unknown` into pass or inventing an aggregate score.
#[derive(Debug, Default, PartialEq, Eq)]
struct KernelCounts {
    total: usize,
    allow: usize,
    deny: usize,
    hold: usize,
    simplex_fallback: usize,
    unknown: usize,
}

impl KernelCounts {
    fn tally(decisions: &[KernelDecision]) -> Self {
        let mut c = Self { total: decisions.len(), ..Self::default() };
        for d in decisions {
            match d.verdict {
                KernelVerdict::Allow => c.allow += 1,
                KernelVerdict::Deny => c.deny += 1,
                KernelVerdict::Hold => c.hold += 1,
                KernelVerdict::SimplexFallback => c.simplex_fallback += 1,
                KernelVerdict::Unknown => c.unknown += 1,
            }
        }
        c
    }

    /// Exit code per Geometer CLI policy:
    /// - `1` if any confirmed deny or Simplex fallback occurred;
    /// - `2` if no deny/fallback occurred, but any call is `Unknown` or `Hold`
    ///   (unknown never passes);
    /// - `0` if every evaluated call was explicitly `Allow`.
    fn exit_code(&self) -> i32 {
        if self.deny > 0 || self.simplex_fallback > 0 {
            1
        } else if self.unknown > 0 || self.hold > 0 {
            2
        } else {
            0
        }
    }
}

fn verdict_label(v: KernelVerdict) -> &'static str {
    match v {
        KernelVerdict::Allow => "allow",
        KernelVerdict::Deny => "deny",
        KernelVerdict::Hold => "hold",
        KernelVerdict::SimplexFallback => "simplex_fallback",
        KernelVerdict::Unknown => "unknown",
    }
}

/// Dispatch `geo kernel ...`.
pub(crate) fn run_kernel(cmd: KernelCmd) -> Result<i32> {
    match cmd {
        KernelCmd::Eval { file, json: as_json } => {
            let input_bytes = read_input_bytes(&file, "kernel input")?;
            let canonical_out = match eval_canonical_json(&input_bytes) {
                Ok(bytes) => bytes,
                Err(msg) => {
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&json!({ "error": msg }))?);
                    } else {
                        eprintln!("KERNEL EVAL ERROR: {msg}");
                    }
                    return Ok(3);
                }
            };

            let parsed = parse_json(&canonical_out)
                .map_err(|e| anyhow::anyhow!("internal error parsing canonical kernel output: {e}"))?;
            let decisions = match parsed {
                geo_contracts::json::Json::Obj(ref m) => match m.get("decisions") {
                    Some(arr) => Vec::<KernelDecision>::from_json(arr, "$.decisions")
                        .map_err(|e| anyhow::anyhow!("internal error decoding kernel decisions: {e}"))?,
                    None => anyhow::bail!("internal error: canonical kernel output missing 'decisions'"),
                },
                _ => anyhow::bail!("internal error: canonical kernel output is not an object"),
            };

            let counts = KernelCounts::tally(&decisions);
            if as_json {
                // Emit the exact canonical JSON bytes returned by `eval_canonical_json` so CLI
                // output is byte-for-byte identical to direct Layer-0 / FFI / WASM calls.
                println!("{}", String::from_utf8(canonical_out)?);
            } else {
                for (idx, d) in decisions.iter().enumerate() {
                    let fallback_note = d
                        .fallback
                        .as_ref()
                        .map(|f| format!(" fallback={:?}:{}", f.mode, f.target))
                        .unwrap_or_default();
                    let lease_note = d
                        .stage_receipt
                        .lease_id
                        .as_ref()
                        .map(|l| format!(" lease={l}"))
                        .unwrap_or_default();
                    let reasons = if d.reasons.is_empty() {
                        String::new()
                    } else {
                        format!(" | {}", d.reasons.join("; "))
                    };
                    println!(
                        "call[{idx}]: {}{lease_note}{fallback_note} (freshness_ok={}, stage3={}){reasons}",
                        verdict_label(d.verdict),
                        d.stage_receipt.freshness_ok,
                        d.stage_receipt.confirmed_effect_status,
                    );
                }
                println!(
                    "summary: total={} allow={} deny={} hold={} simplex_fallback={} unknown={}",
                    counts.total,
                    counts.allow,
                    counts.deny,
                    counts.hold,
                    counts.simplex_fallback,
                    counts.unknown
                );
            }

            Ok(counts.exit_code())
        }
    }
}
