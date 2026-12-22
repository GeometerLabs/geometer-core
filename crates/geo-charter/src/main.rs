//! `geo-charter` standalone CLI:
//!
//! - `geo-charter validate <charter.yaml|charter.json>`
//! - `geo-charter check-level <charter.yaml|charter.json> [--proof <proof.json>] [--json]`
//! - `geo-charter report <charter.yaml|charter.json> [--proof <proof.json>] --out <review.html>`
//! - `geo-charter bench <charter.yaml|charter.json> --candidates <spec.json|yaml> [--out <decision-sheet.html>] [--json]`
//! - `geo-charter review-export <charter.yaml|charter.json> [--proof <proof.json>] [--bench <spec.json|yaml>] --out <dir>`
//! - `geo-charter improve import --charter <charter> --permission <perm> --incident <incident> --out <dir> [--now <iso>] [--json]`
//! - `geo-charter improve withdraw --permission <perm> --regressions <dir> --reason <reason> --out <receipt.json> [--now <iso>] [--json]`

use geo_charter::{
    BenchError, Charter, CharterParseError, ImproveError, ProofSummary, ReviewBundleError,
    current_utc_iso8601, evaluate_bench, evaluate_level, export_review_bundle, format_bench_text,
    format_import_receipt_text, format_withdrawal_receipt_text, import_incident_to_regression,
    load_bench_spec_file, load_incident_file, load_or_evaluate_bench, load_permission_file,
    read_charter_file_unchecked, render_bench_html, render_review_html, validate_charter,
    withdraw_and_purge,
};
use std::fs;
use std::path::Path;
use std::process;

fn usage(msg: &str) -> ! {
    if !msg.is_empty() {
        eprintln!("error: {msg}\n");
    }
    eprintln!(
        "geo-charter {}\n\n\
         USAGE:\n\
         \x20 geo-charter validate <charter.yaml|charter.json>\n\
         \x20 geo-charter check-level <charter.yaml|charter.json> [--proof <proof.json>] [--json]\n\
         \x20 geo-charter report <charter.yaml|charter.json> [--proof <proof.json>] --out <review.html>\n\
         \x20 geo-charter bench <charter.yaml|charter.json> --candidates <spec.json|yaml> [--out <decision-sheet.html>] [--json]\n\
         \x20 geo-charter review-export <charter.yaml|charter.json> [--proof <proof.json>] [--bench <spec.json|yaml>] --out <dir>\n\
         \x20 geo-charter improve import --charter <charter> --permission <perm> --incident <incident> --out <dir> [--now <iso>] [--json]\n\
         \x20 geo-charter improve withdraw --permission <perm> --regressions <dir> --reason <reason> --out <receipt.json> [--now <iso>] [--json]\n\n\
         EXIT CODES:\n\
         \x20 0  Valid charter / evaluation / export / improve operation succeeded\n\
         \x20 1  Charter, permission, sovereignty, or spec validation failed\n\
         \x20 64 Bad CLI usage or unreadable/malformed input",
        env!("CARGO_PKG_VERSION")
    );
    process::exit(if msg.is_empty() { 0 } else { 64 });
}

fn read_charter(path: &str) -> Charter {
    match read_charter_file_unchecked(Path::new(path)) {
        Ok(charter) => charter,
        Err(CharterParseError::Schema { format, message }) => {
            eprintln!("INVALID CHARTER (1 error):");
            eprintln!("  - charter schema mismatch ({format}): {message}");
            process::exit(1);
        }
        Err(err) => {
            eprintln!("error: {err}");
            process::exit(64);
        }
    }
}

fn read_proof(path: &str) -> ProofSummary {
    let raw = fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!("error: failed to read proof '{path}': {e}");
        process::exit(64);
    });
    serde_json::from_str(&raw).unwrap_or_else(|e| {
        eprintln!("error: failed to parse proof JSON '{path}': {e}");
        process::exit(64);
    })
}

fn exit_validation_errors(err: &geo_charter::CharterValidationError) -> ! {
    eprintln!("INVALID CHARTER ({} error(s)):", err.errors().len());
    for e in err.errors() {
        eprintln!("  - {e}");
    }
    process::exit(1);
}

fn exit_bench_error(err: BenchError) -> ! {
    match err {
        BenchError::InvalidCharter(v) => exit_validation_errors(&v),
        BenchError::Io { .. }
        | BenchError::Parse { .. }
        | BenchError::CommandSpawn { .. }
        | BenchError::CommandFailed { .. }
        | BenchError::CommandInvalidOutput { .. } => {
            eprintln!("error: {err}");
            process::exit(64);
        }
        other => {
            eprintln!("INVALID BENCH SPEC: {other}");
            process::exit(1);
        }
    }
}

fn exit_improve_error(err: ImproveError) -> ! {
    match err {
        ImproveError::InvalidCharter(v) => exit_validation_errors(&v),
        other if other.is_policy_or_validation_error() => {
            eprintln!("REFUSED: {other}");
            process::exit(1);
        }
        other => {
            eprintln!("error: {other}");
            process::exit(64);
        }
    }
}

fn write_file_creating_parents(path: &str, contents: &str, label: &str) {
    let p = Path::new(path);
    if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty())
        && let Err(e) = fs::create_dir_all(parent)
    {
        eprintln!(
            "error: failed to create output directory '{}': {e}",
            parent.display()
        );
        process::exit(64);
    }
    if let Err(e) = fs::write(p, contents) {
        eprintln!("error: failed to write {label} '{path}': {e}");
        process::exit(64);
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(cmd) = args.next() else {
        usage("missing subcommand");
    };

    match cmd.as_str() {
        "-h" | "--help" => usage(""),
        "-V" | "--version" => {
            println!("geo-charter {}", env!("CARGO_PKG_VERSION"));
            process::exit(0);
        }
        "validate" => {
            let Some(file) = args.next() else {
                usage("validate requires <charter.yaml|charter.json>");
            };
            if let Some(extra) = args.next() {
                usage(&format!("unexpected argument '{extra}'"));
            }
            let charter = read_charter(&file);
            match validate_charter(&charter) {
                Ok(()) => {
                    println!(
                        "OK: charter '{}' ({}, target {}) is valid\ndigest: {}",
                        charter.id,
                        charter.spec,
                        charter.target_level.code(),
                        charter.digest()
                    );
                }
                Err(err) => exit_validation_errors(&err),
            }
        }
        "check-level" => {
            let Some(file) = args.next() else {
                usage("check-level requires <charter.yaml|charter.json>");
            };
            let mut proof_path: Option<String> = None;
            let mut json = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--proof" => {
                        proof_path = Some(
                            args.next()
                                .unwrap_or_else(|| usage("--proof requires a file path")),
                        );
                    }
                    "--json" => json = true,
                    other => usage(&format!("unknown argument '{other}'")),
                }
            }
            let charter = read_charter(&file);
            let proof = proof_path.as_deref().map(read_proof);
            match evaluate_level(&charter, proof.as_ref()) {
                Ok(eval) => {
                    if json {
                        println!("{}", serde_json::to_string_pretty(&eval).unwrap());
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
                }
                Err(err) => exit_validation_errors(&err),
            }
        }
        "report" => {
            let Some(file) = args.next() else {
                usage("report requires <charter.yaml|charter.json>");
            };
            let mut proof_path: Option<String> = None;
            let mut out_path: Option<String> = None;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--proof" => {
                        proof_path = Some(
                            args.next()
                                .unwrap_or_else(|| usage("--proof requires a file path")),
                        );
                    }
                    "--out" => {
                        out_path = Some(
                            args.next()
                                .unwrap_or_else(|| usage("--out requires an output HTML path")),
                        );
                    }
                    other => usage(&format!("unknown argument '{other}'")),
                }
            }
            let Some(out_path) = out_path else {
                usage("report requires --out <review.html>");
            };
            let charter = read_charter(&file);
            let proof = proof_path.as_deref().map(read_proof);
            match render_review_html(&charter, proof.as_ref()) {
                Ok(html) => {
                    write_file_creating_parents(&out_path, &html, "report");
                    println!("Wrote executive review report to {out_path}");
                }
                Err(err) => exit_validation_errors(&err),
            }
        }
        "bench" => {
            let Some(file) = args.next() else {
                usage("bench requires <charter.yaml|charter.json>");
            };
            let mut candidates_path: Option<String> = None;
            let mut out_path: Option<String> = None;
            let mut json = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--candidates" => {
                        candidates_path = Some(
                            args.next()
                                .unwrap_or_else(|| usage("--candidates requires a file path")),
                        );
                    }
                    "--out" => {
                        out_path = Some(
                            args.next()
                                .unwrap_or_else(|| usage("--out requires an output HTML path")),
                        );
                    }
                    "--json" => json = true,
                    other => usage(&format!("unknown argument '{other}'")),
                }
            }
            let Some(candidates_path) = candidates_path else {
                usage("bench requires --candidates <spec.json|yaml>");
            };
            let charter = read_charter(&file);
            if let Err(err) = validate_charter(&charter) {
                exit_validation_errors(&err);
            }
            let spec = load_bench_spec_file(Path::new(&candidates_path))
                .unwrap_or_else(|err| exit_bench_error(err));
            let report =
                evaluate_bench(&charter, &spec).unwrap_or_else(|err| exit_bench_error(err));

            if let Some(out) = &out_path {
                let html = render_bench_html(&charter, &report);
                write_file_creating_parents(out, &html, "decision sheet");
                if json {
                    // Keep stdout pure JSON when --json is combined with --out.
                    eprintln!("Wrote comparative decision sheet to {out}");
                }
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&report).unwrap());
            } else {
                print!("{}", format_bench_text(&report));
                if let Some(out) = &out_path {
                    println!("\nWrote comparative decision sheet to {out}");
                }
            }
        }
        "review-export" => {
            let Some(file) = args.next() else {
                usage("review-export requires <charter.yaml|charter.json>");
            };
            let mut proof_path: Option<String> = None;
            let mut bench_path: Option<String> = None;
            let mut out_dir: Option<String> = None;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--proof" => {
                        proof_path = Some(
                            args.next()
                                .unwrap_or_else(|| usage("--proof requires a file path")),
                        );
                    }
                    "--bench" => {
                        bench_path = Some(
                            args.next()
                                .unwrap_or_else(|| usage("--bench requires a file path")),
                        );
                    }
                    "--out" => {
                        out_dir = Some(
                            args.next()
                                .unwrap_or_else(|| usage("--out requires an output directory")),
                        );
                    }
                    other => usage(&format!("unknown argument '{other}'")),
                }
            }
            let Some(out_dir) = out_dir else {
                usage("review-export requires --out <dir>");
            };
            let charter = read_charter(&file);
            if let Err(err) = validate_charter(&charter) {
                exit_validation_errors(&err);
            }
            let proof = proof_path.as_deref().map(read_proof);
            let bench_report = bench_path
                .as_deref()
                .map(|p| {
                    load_or_evaluate_bench(&charter, Path::new(p))
                        .unwrap_or_else(|err| exit_bench_error(err))
                });
            match export_review_bundle(
                &charter,
                proof.as_ref(),
                bench_report.as_ref(),
                Path::new(&out_dir),
            ) {
                Ok(manifest) => {
                    println!("Exported review handoff bundle to {out_dir}");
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
                }
                Err(ReviewBundleError::InvalidCharter(err)) => exit_validation_errors(&err),
                Err(err) => {
                    eprintln!("error: {err}");
                    process::exit(64);
                }
            }
        }
        "improve" => {
            let Some(sub) = args.next() else {
                usage("improve requires a subcommand: import or withdraw");
            };
            match sub.as_str() {
                "import" => {
                    let mut charter_path: Option<String> = None;
                    let mut permission_path: Option<String> = None;
                    let mut incident_path: Option<String> = None;
                    let mut out_dir: Option<String> = None;
                    let mut now_iso: Option<String> = None;
                    let mut json = false;
                    while let Some(arg) = args.next() {
                        match arg.as_str() {
                            "--charter" => {
                                charter_path = Some(
                                    args.next()
                                        .unwrap_or_else(|| usage("--charter requires a file path")),
                                );
                            }
                            "--permission" => {
                                permission_path = Some(args.next().unwrap_or_else(|| {
                                    usage("--permission requires a file path")
                                }));
                            }
                            "--incident" => {
                                incident_path = Some(
                                    args.next()
                                        .unwrap_or_else(|| usage("--incident requires a file path")),
                                );
                            }
                            "--out" => {
                                out_dir = Some(
                                    args.next().unwrap_or_else(|| {
                                        usage("--out requires an output directory")
                                    }),
                                );
                            }
                            "--now" => {
                                now_iso = Some(
                                    args.next().unwrap_or_else(|| {
                                        usage("--now requires an RFC-3339 timestamp")
                                    }),
                                );
                            }
                            "--json" => json = true,
                            other => usage(&format!("unknown argument '{other}'")),
                        }
                    }
                    let charter_path = charter_path
                        .unwrap_or_else(|| usage("improve import requires --charter <CHARTER>"));
                    let permission_path = permission_path.unwrap_or_else(|| {
                        usage("improve import requires --permission <PERM.json|yaml>")
                    });
                    let incident_path = incident_path.unwrap_or_else(|| {
                        usage("improve import requires --incident <INCIDENT.json|yaml>")
                    });
                    let out_dir =
                        out_dir.unwrap_or_else(|| usage("improve import requires --out <DIR>"));

                    let charter = read_charter(&charter_path);
                    if let Err(err) = validate_charter(&charter) {
                        exit_validation_errors(&err);
                    }
                    let permission = load_permission_file(Path::new(&permission_path))
                        .unwrap_or_else(|err| exit_improve_error(err));
                    let incident = load_incident_file(Path::new(&incident_path))
                        .unwrap_or_else(|err| exit_improve_error(err));
                    let now = now_iso.unwrap_or_else(current_utc_iso8601);

                    let receipt = import_incident_to_regression(
                        &charter,
                        &permission,
                        &incident,
                        Path::new(&out_dir),
                        &now,
                    )
                    .unwrap_or_else(|err| exit_improve_error(err));

                    if json {
                        println!("{}", serde_json::to_string_pretty(&receipt).unwrap());
                    } else {
                        print!("{}", format_import_receipt_text(&receipt));
                    }
                }
                "withdraw" => {
                    let mut permission_path: Option<String> = None;
                    let mut regressions_dir: Option<String> = None;
                    let mut reason: Option<String> = None;
                    let mut out_receipt: Option<String> = None;
                    let mut now_iso: Option<String> = None;
                    let mut json = false;
                    while let Some(arg) = args.next() {
                        match arg.as_str() {
                            "--permission" => {
                                permission_path = Some(args.next().unwrap_or_else(|| {
                                    usage("--permission requires a file path")
                                }));
                            }
                            "--regressions" => {
                                regressions_dir = Some(args.next().unwrap_or_else(|| {
                                    usage("--regressions requires a directory path")
                                }));
                            }
                            "--reason" => {
                                reason = Some(
                                    args.next()
                                        .unwrap_or_else(|| usage("--reason requires text")),
                                );
                            }
                            "--out" => {
                                out_receipt = Some(
                                    args.next()
                                        .unwrap_or_else(|| usage("--out requires a receipt path")),
                                );
                            }
                            "--now" => {
                                now_iso = Some(
                                    args.next().unwrap_or_else(|| {
                                        usage("--now requires an RFC-3339 timestamp")
                                    }),
                                );
                            }
                            "--json" => json = true,
                            other => usage(&format!("unknown argument '{other}'")),
                        }
                    }
                    let permission_path = permission_path.unwrap_or_else(|| {
                        usage("improve withdraw requires --permission <PERM.json|yaml>")
                    });
                    let regressions_dir = regressions_dir.unwrap_or_else(|| {
                        usage("improve withdraw requires --regressions <DIR>")
                    });
                    let reason = reason
                        .unwrap_or_else(|| usage("improve withdraw requires --reason <REASON>"));
                    let out_receipt = out_receipt.unwrap_or_else(|| {
                        usage("improve withdraw requires --out <RECEIPT.json>")
                    });

                    let permission = load_permission_file(Path::new(&permission_path))
                        .unwrap_or_else(|err| exit_improve_error(err));
                    let now = now_iso.unwrap_or_else(current_utc_iso8601);

                    let receipt = withdraw_and_purge(
                        &permission,
                        Path::new(&regressions_dir),
                        &reason,
                        &now,
                        Path::new(&out_receipt),
                    )
                    .unwrap_or_else(|err| exit_improve_error(err));

                    if json {
                        println!("{}", serde_json::to_string_pretty(&receipt).unwrap());
                    } else {
                        print!("{}", format_withdrawal_receipt_text(&receipt));
                        println!("  receipt:      {out_receipt}");
                    }
                }
                other => usage(&format!(
                    "unknown improve subcommand '{other}' (expected import or withdraw)"
                )),
            }
        }
        other => usage(&format!("unknown subcommand '{other}'")),
    }
}
