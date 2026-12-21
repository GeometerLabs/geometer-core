//! Qualification runner and gate checker (qualification.md §5).
//!
//! `geo-qual run` executes cases declared in `qualification/cases/*.toml`,
//! storing raw stdout/stderr and any declared report files under
//! `qualification/evidence/<case>/<run>/` together with a manifest of hashes,
//! the digest of the case's declared input paths, measured toolchains and the
//! outcome derived from the raw output.
//!
//! `geo-qual check` validates `qualification/status.toml`: every gate claimed
//! at `locally_verified` or beyond must have, for each required case, a latest
//! evidence run whose files still hash to the manifest, whose outcome re-derives
//! to `pass` from the raw logs (the manifest's own outcome field is never
//! trusted), and whose input digest matches the current tree (otherwise the
//! evidence is stale). A hand-written "passed" document therefore cannot close
//! a gate.

mod check;
mod crates;
mod digest;
mod model;
mod parse;
mod run;

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "geo-qual", about = "Geometer qualification runner and gate checker")]
struct Cli {
    /// Repository root (defaults to the current directory).
    #[arg(long, global = true, default_value = ".")]
    root: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run qualification cases and record evidence.
    Run {
        /// Only cases for this gate (e.g. R1).
        #[arg(long)]
        gate: Option<String>,
        /// Only these case ids.
        #[arg(long = "case")]
        cases: Vec<String>,
    },
    /// Validate gate status claims against stored evidence.
    Check {
        /// Emit a JSON report instead of text.
        #[arg(long)]
        json: bool,
    },
    /// List declared cases.
    List {
        /// Print each case's current inputs digest instead (what `check` compares with the evidence), e.g. to see
        /// which cases a change makes stale.
        #[arg(long)]
        digests: bool,
    },
    /// Delete superseded evidence runs, keeping the latest run of every case that
    /// has a manifest (the only one `check` reads) and any newer run without one.
    /// Older runs remain in git history.
    Prune {
        /// Show what would be deleted without deleting.
        #[arg(long)]
        dry_run: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let root = cli.root.canonicalize()?;
    match cli.cmd {
        Cmd::Run { gate, cases } => {
            let failed = run::run(&root, gate.as_deref(), &cases)?;
            std::process::exit(if failed { 1 } else { 0 });
        }
        Cmd::Check { json } => {
            let ok = check::check(&root, json)?;
            std::process::exit(if ok { 0 } else { 1 });
        }
        Cmd::Prune { dry_run } => {
            let (runs, bytes) = check::prune(&root, dry_run)?;
            println!("{} {runs} superseded run(s), {bytes} bytes", if dry_run { "would delete" } else { "deleted" });
            Ok(())
        }
        Cmd::List { digests } => {
            for c in model::load_cases(&root)? {
                if digests {
                    println!("{:<40} {}", c.id, digest::inputs_digest(&root, &c.inputs, &c.crates)?);
                } else {
                    println!("{:<40} {:<4} {:<18} {}", c.id, c.gate, c.class, c.title);
                }
            }
            Ok(())
        }
    }
}
