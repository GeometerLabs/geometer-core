//! `geo assessment ...`: assessment reports from the command line (ADR-0046).
//! A thin client of `geo_host::assessment`, which the local API and
//! `geo ci` use too, so every surface shows the same report id and results.

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use geo_contracts::{AssessmentInvalidation, AssessmentTrustedKey, Canon};
use geo_host::Home;
use geo_host::assessment as asmt;
use serde_json::Value as J;
use std::path::PathBuf;

#[derive(Subcommand)]
pub enum AssessmentCmd {
    /// Create a certificate from a finished check (by default the newest finished check of the project here).
    /// Creating it again returns the same certificate.
    Create {
        /// The check id (see `geo assessment list`).
        check: Option<String>,
        /// The project (when no check id is given).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// How to sign it: classical (ed25519, the default) or hybrid (ed25519 and the post-quantum
        /// ML-DSA-65, both required; a larger file). A hybrid certificate makes this computer's ML-DSA-65
        /// key the first time. A check that already has a certificate keeps the certificate it has.
        #[arg(long, value_parser = ["classical", "hybrid"], default_value = "classical")]
        profile: String,
        #[arg(long)]
        json: bool,
    },
    /// The project's certificates, each with what it found, whether it is unchanged and whether it still applies.
    List {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// One certificate: in plain words, or as its stored HTML or Markdown page.
    Show {
        id: String,
        #[arg(long)]
        json: bool,
        #[arg(long, conflicts_with_all = ["json", "markdown"])]
        html: bool,
        #[arg(long, conflicts_with = "json")]
        markdown: bool,
    },
    /// Save a certificate as a folder anyone can read and check without Geometer. Private evidence stays on
    /// this computer unless you add --include-private; anything that looks like a secret is withheld.
    Export {
        id: String,
        /// Folder to write into (default: under the Geometer home).
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long)]
        include_private: bool,
        /// Export a separate redacted copy for sharing publicly (it gets its own id).
        #[arg(long)]
        public: bool,
        #[arg(long)]
        json: bool,
    },
    /// Check a certificate file or folder. It never trusts a key that came with the certificate: choose
    /// --trust-key (a key file you got from the issuer) or --trust-this-computer.
    Verify {
        bundle: PathBuf,
        #[arg(long, conflicts_with = "trust_this_computer")]
        trust_key: Option<PathBuf>,
        #[arg(long)]
        trust_this_computer: bool,
        #[arg(long = "anchor")]
        anchors: Vec<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// The certificate's status now (issued, replaced, marked as no longer applying, withdrawn), signed.
    Status {
        id: String,
        /// Also write it to this file, for someone checking the certificate elsewhere.
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Withdraw a certificate: you no longer stand behind it. Its results are kept as they were.
    Withdraw {
        id: String,
        #[arg(long)]
        reason: String,
    },
    /// Mark a certificate as no longer applying because something changed. Its results are not changed.
    Invalidate {
        id: String,
        /// What changed: subject_changed, rule_changed, config_changed, environment_changed,
        /// dependency_changed, model_changed, policy_changed, exception_changed (repeatable).
        #[arg(long = "because", required = true)]
        because: Vec<String>,
        #[arg(long)]
        reason: String,
    },
    /// Remove one evidence file of a certificate. The certificate keeps listing it, as deleted.
    Forget {
        id: String,
        evidence: String,
        #[arg(long)]
        reason: String,
    },
    /// Keep today's check of the certificate, a fresh signed status and an anchor of the evidence ledger with it.
    Renew { id: String },
    /// Save this computer's public key and key log, for the people who will check your certificates.
    Key {
        #[arg(long)]
        out: PathBuf,
    },
}

fn pretty(v: &J) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

fn s(v: &J) -> &str {
    v.as_str().unwrap_or("")
}

fn print_report(v: &J) {
    println!("Report {} (version {}) for {}", s(&v["id"]), v["version"], s(&v["project_name"]));
    println!("  What the check found: {}", s(&v["outcome_words"]));
    println!("  {}", s(&v["headline"]));
    let suites: Vec<&str> = v["signature_suites"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
    if suites.len() > 1 {
        println!(
            "  Signed twice: with the standard method (ed25519) and the newer post-quantum method (ML-DSA-65). Both are required."
        );
    }
    println!("  Is it unchanged since it was signed? {}", s(&v["axes"]["integrity_words"]));
    println!("  Does it still apply to the current code and settings? {}", s(&v["axes"]["applicability_words"]));
    println!("  Rule by rule:");
    for r in v["rules"].as_array().into_iter().flatten() {
        println!("    {}: {}", s(&r["rule"]), s(&r["outcome_words"]));
    }
    let l = &v["limits"];
    for (label, k) in [("Not reached", "not_reached"), ("Outside what was observed", "outside"), ("Notes", "notes")] {
        for x in l[k].as_array().into_iter().flatten() {
            println!("  {label}: {}", s(x));
        }
    }
}

fn latest_check(h: &Home, path: &std::path::Path) -> Result<String> {
    let root = path.canonicalize().with_context(|| path.display().to_string())?;
    let p = geo_host::app::projects(h)?
        .into_iter()
        .find(|p| std::path::Path::new(&p.root) == root)
        .with_context(|| format!("{} has not been checked yet: run `geo check` or `geo ci` first", root.display()))?;
    let l = asmt::list(h, &p.id)?;
    l["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .max_by_key(|c| c["finished_ms"].as_u64().unwrap_or(0))
        .and_then(|c| c["id"].as_str().map(String::from))
        .with_context(|| {
            "no finished check of this project explored agent tasks, so there is nothing to report on".to_string()
        })
}

pub fn run(home_dir: &Option<PathBuf>, cmd: AssessmentCmd) -> Result<i32> {
    let h = Home::open(&home_dir.clone().unwrap_or_else(Home::default_dir))?;
    match cmd {
        AssessmentCmd::Create { check, path, profile, json } => {
            let check = match check {
                Some(c) => c,
                None => latest_check(&h, &path)?,
            };
            let v = asmt::create_signed(&h, &check, asmt::Profile::parse(&profile)?)?;
            if json {
                pretty(&v);
            } else {
                println!(
                    "{} report {} from check {}.",
                    if v["existing"] == true { "This check already has" } else { "Created" },
                    s(&v["id"]),
                    check
                );
                print_report(&v);
            }
            Ok(0)
        }
        AssessmentCmd::List { path, json } => {
            let root = path.canonicalize().with_context(|| path.display().to_string())?;
            let Some(p) = geo_host::app::projects(&h)?.into_iter().find(|p| std::path::Path::new(&p.root) == root)
            else {
                if json {
                    pretty(&serde_json::json!({"reports": [], "checks": []}));
                } else {
                    println!("{} has no reports yet.", root.display());
                }
                return Ok(0);
            };
            let v = asmt::list(&h, &p.id)?;
            if json {
                pretty(&v);
            } else {
                let reports = v["reports"].as_array().cloned().unwrap_or_default();
                if reports.is_empty() {
                    println!("No reports yet. Create one from a finished check with `geo assessment create`.");
                }
                for r in &reports {
                    print_report(r);
                    println!();
                }
            }
            Ok(0)
        }
        AssessmentCmd::Show { id, json, html, markdown } => {
            if html || markdown {
                use std::io::Write;
                std::io::stdout().write_all(&asmt::page(&h, &id, if html { "html" } else { "markdown" })?)?;
                return Ok(0);
            }
            let v = asmt::view(&h, &id)?;
            if json {
                pretty(&v);
            } else {
                print_report(&v);
            }
            Ok(0)
        }
        AssessmentCmd::Export { id, out, include_private, public, json } => {
            let v = asmt::export(&h, &id, out.as_deref(), &asmt::ExportOptions { include_private, public })?;
            if json {
                pretty(&v);
            } else {
                println!("{}", s(&v["headline"]));
                if public {
                    println!("The public copy is report {} (made from {}).", s(&v["id"]), s(&v["derived_from"]));
                }
                println!("Open {}/report.html to read it.", s(&v["dir"]));
            }
            Ok(0)
        }
        AssessmentCmd::Verify { bundle, trust_key, trust_this_computer, anchors, json } => {
            let trust = match (trust_key, trust_this_computer) {
                (Some(p), _) => asmt::Trust::Key(
                    AssessmentTrustedKey::decode(&std::fs::read(&p).with_context(|| p.display().to_string())?)
                        .map_err(|e| anyhow::anyhow!("{}: not a key file: {e}", p.display()))?,
                ),
                (None, true) => asmt::Trust::ThisComputer,
                (None, false) => asmt::Trust::None,
            };
            let v = asmt::verify_file(&h, &bundle, trust, &anchors)?;
            if json {
                pretty(&v);
            } else {
                println!("Report {} for {}", s(&v["assessment"]), s(&v["name"]));
                println!("  What the check found: {}", s(&v["outcome_words"]));
                println!("  Is it unchanged since it was signed? {}", s(&v["axes"]["integrity_words"]));
                println!("  Does it still apply? {}", s(&v["axes"]["applicability_words"]));
                print!("{}", s(&v["text"]));
            }
            Ok(v["exit_code"].as_i64().unwrap_or(3) as i32)
        }
        AssessmentCmd::Status { id, out, json } => {
            let r = asmt::status_report(&h, &id)?;
            if let Some(p) = &out {
                std::fs::write(p, r.encode())?;
            }
            let v: J = serde_json::from_slice(&r.encode())?;
            if json {
                pretty(&v);
            } else {
                for e in &r.snapshot.events {
                    println!("  {}  {}", geo_verify_time(e.at_ms), String::from_utf8_lossy(&e.change.encode()));
                }
                if let Some(p) = out {
                    println!("Saved the signed status to {}.", p.display());
                }
            }
            Ok(0)
        }
        AssessmentCmd::Withdraw { id, reason } => {
            println!("{}", s(&asmt::withdraw(&h, &id, &reason)?["headline"]));
            Ok(0)
        }
        AssessmentCmd::Invalidate { id, because, reason } => {
            let mut t = vec![];
            for b in &because {
                let Some(x) = AssessmentInvalidation::parse(b) else {
                    bail!(
                        "{b} is not one of: {}",
                        AssessmentInvalidation::ALL.iter().map(|x| x.as_str()).collect::<Vec<_>>().join(", ")
                    );
                };
                t.push(x);
            }
            println!("{}", s(&asmt::invalidate(&h, &id, t, &reason)?["headline"]));
            Ok(0)
        }
        AssessmentCmd::Forget { id, evidence, reason } => {
            println!("{}", s(&asmt::forget_evidence(&h, &id, &evidence, &reason)?["headline"]));
            Ok(0)
        }
        AssessmentCmd::Renew { id } => {
            println!("{}", s(&asmt::renew(&h, &id)?["headline"]));
            Ok(0)
        }
        AssessmentCmd::Key { out } => {
            let v = asmt::export_key(&h, &out)?;
            println!("{}", s(&v["headline"]));
            println!("  key {}", s(&v["key"]));
            println!("  {}", s(&v["file"]));
            println!("  {}", s(&v["key_log"]));
            Ok(0)
        }
    }
}

fn geo_verify_time(ms: u64) -> String {
    geo_host::assessment::fmt_time(ms)
}
