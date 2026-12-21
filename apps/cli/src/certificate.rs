//! `geo certificate ...`: publish a certificate to a link, and take it down again (U22).
//! Nothing is sent unless one of these commands is run on a certificate, and `publish` shows what will be
//! uploaded and waits for a yes first.

use anyhow::{Result, bail};
use clap::Subcommand;
use geo_host::Home;
use geo_host::certlink as cl;
use serde_json::Value as J;
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

#[derive(Subcommand)]
pub enum CertCmd {
    /// Publish the public part of a certificate to a link anyone can open. Shows exactly what will be uploaded
    /// and asks before sending. It is published by you; the service stores it and did not check it.
    Publish {
        /// The certificate id (see `geo assessment list`).
        id: String,
        /// The link service (default: Geometer's, when it is switched on).
        #[arg(long = "to", default_value = cl::DEFAULT_SERVICE)]
        to: String,
        /// Do not ask: for scripts. The preview is still printed.
        #[arg(long)]
        yes: bool,
        /// Only show what would be uploaded. Sends nothing.
        #[arg(long)]
        preview: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove a published certificate. The request is signed with the certificate's own key.
    Unpublish {
        /// The certificate id, or the link id.
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// What you have published from this computer.
    Published {
        #[arg(long)]
        json: bool,
    },
}

fn s(v: &J) -> &str {
    v.as_str().unwrap_or("")
}

/// The preview as plain words (what a person reads before saying yes).
pub fn preview_text(v: &J) -> String {
    let mut o = String::new();
    o.push_str(&format!("This will publish certificate {} to {}.\n\n", s(&v["report"]), s(&v["service"])));
    o.push_str("Files that will be uploaded:\n");
    for f in v["files"].as_array().into_iter().flatten() {
        o.push_str(&format!("  {}  ({} bytes)\n", s(&f["path"]), f["bytes"]));
    }
    o.push_str(&format!(
        "  Total: {} bytes. {} evidence file(s) stay on this computer.\n\n",
        v["bytes"], v["withheld"]
    ));
    o.push_str(&format!(
        "What it says (this can reveal what your project is):\n  Title: {}\n  Found: {}\n",
        s(&v["title"]),
        s(&v["outcome"])
    ));
    for r in v["rules"].as_array().into_iter().flatten() {
        o.push_str(&format!("  Rule: {}: {}\n", s(&r["rule"]), s(&r["statement"])));
    }
    o.push_str(&format!("  Code version: {}\n\n", s(&v["code_version"])));
    o.push_str(&format!("Issuer key: {}  ({})\n\n", s(&v["key_fingerprint"]), s(&v["key_id"])));
    for x in v["sentences"].as_array().into_iter().flatten() {
        o.push_str(&format!("  {}\n", s(x)));
    }
    o.push_str(&format!("\nAlso included: {}\n", s(&v["also_included"])));
    o.push_str(&format!("Not uploaded: {}\n", s(&v["not_uploaded"])));
    o.push_str(&format!("The link will be: {}\n", s(&v["link"])));
    o
}

pub fn run(home_dir: &Option<PathBuf>, cmd: CertCmd) -> Result<i32> {
    run_with(home_dir, cmd, &cl::HttpTransport::default(), &mut std::io::stdin().lock(), std::io::stdin().is_terminal())
}

pub fn run_with(
    home_dir: &Option<PathBuf>,
    cmd: CertCmd,
    t: &dyn cl::Transport,
    input: &mut dyn BufRead,
    interactive: bool,
) -> Result<i32> {
    let h = Home::open(&home_dir.clone().unwrap_or_else(Home::default_dir))?;
    match cmd {
        CertCmd::Publish { id, to, yes, preview, json } => {
            let p = cl::prepare(&h, &id)?;
            let v = cl::preview(&p, &to);
            if json && preview {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(0);
            }
            if !json || !yes {
                // With --json and --yes the preview is part of the JSON result instead.
                print!("{}", preview_text(&v));
            }
            if preview {
                println!("\nNothing was sent (--preview).");
                return Ok(0);
            }
            if !yes {
                if !interactive {
                    bail!(
                        "not sending: this is not an interactive terminal. Run it in a terminal, or add --yes to confirm."
                    );
                }
                print!("\nPublish this? Type yes to send it: ");
                std::io::stdout().flush()?;
                let mut line = String::new();
                input.read_line(&mut line)?;
                if line.trim() != "yes" {
                    println!("Nothing was sent.");
                    return Ok(1);
                }
            }
            let r = cl::publish(&h, &id, &to, Some(&p.id), t)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({"preview": v, "result": r}))?);
            } else {
                println!("\n{}\nLink: {}", s(&r["headline"]), s(&r["link"]));
                println!("Remove it any time with: geo certificate unpublish {id}");
            }
            Ok(0)
        }
        CertCmd::Unpublish { id, json } => {
            let r = cl::unpublish(&h, &id, t)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                println!("{}", s(&r["headline"]));
            }
            Ok(0)
        }
        CertCmd::Published { json } => {
            let v = cl::list(&h)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else if v.is_empty() {
                println!("Nothing is published from this computer.");
            } else {
                for r in v {
                    println!(
                        "{}  {}/c/{}  (certificate {})",
                        geo_host::assessment::fmt_time(r.published_ms),
                        r.service,
                        r.link,
                        r.assessment
                    );
                }
            }
            Ok(0)
        }
    }
}
