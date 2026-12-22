//! `geo-charter` CLI:
//!
//! - `geo-charter validate <charter.yaml|charter.json>`
//! - `geo-charter check-level <charter.yaml|charter.json> [--proof <proof.json>] [--json]`
//! - `geo-charter report <charter.yaml|charter.json> [--proof <proof.json>] --out <file.html>`

use geo_charter::{
    Charter, CharterParseError, ProofSummary, evaluate_level, read_charter_file_unchecked,
    render_review_html, validate_charter,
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
         \x20 geo-charter report <charter.yaml|charter.json> [--proof <proof.json>] --out <review.html>\n\n\
         EXIT CODES:\n\
         \x20 0  Valid charter / evaluation succeeded\n\
         \x20 1  Charter schema or validation failed\n\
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
                Err(err) => {
                    eprintln!("INVALID CHARTER ({} error(s)):", err.errors().len());
                    for e in err.errors() {
                        eprintln!("  - {e}");
                    }
                    process::exit(1);
                }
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
                Err(err) => {
                    eprintln!("INVALID CHARTER ({} error(s)):", err.errors().len());
                    for e in err.errors() {
                        eprintln!("  - {e}");
                    }
                    process::exit(1);
                }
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
                    if let Err(e) = fs::write(&out_path, html) {
                        eprintln!("error: failed to write report '{out_path}': {e}");
                        process::exit(64);
                    }
                    println!("Wrote executive review report to {out_path}");
                }
                Err(err) => {
                    eprintln!("INVALID CHARTER ({} error(s)):", err.errors().len());
                    for e in err.errors() {
                        eprintln!("  - {e}");
                    }
                    process::exit(1);
                }
            }
        }
        other => usage(&format!("unknown subcommand '{other}'")),
    }
}
