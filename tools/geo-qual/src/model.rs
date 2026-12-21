use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Evidence classes from qualification.md §1. They are reported separately and
/// a lower class can never satisfy a requirement for a higher one.
pub const CLASSES: &[&str] = &["contract_vectors", "reference_model", "live_owned", "independent", "installed"];

/// Gate states from plan.md §2, in order.
pub const STATES: &[&str] =
    &["not_started", "design_ready", "implemented", "locally_verified", "independently_qualified", "released"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub id: String,
    pub gate: String,
    pub title: String,
    /// Scenario ids from qualification.md §2 (Q01...) this case exercises.
    #[serde(default)]
    pub scenarios: Vec<String>,
    /// Automation register rows (A01...) this case provides evidence for.
    #[serde(default)]
    pub automation: Vec<String>,
    pub class: String,
    /// Shell command, run from the repository root with `/bin/sh -c`.
    pub run: String,
    /// How the outcome is derived from raw output: exit, cargo-test,
    /// node-test, pytest, go-test, or report:<relative json path>.
    pub parser: String,
    /// Paths whose content determines evidence freshness.
    pub inputs: Vec<String>,
    /// Workspace crates the case builds: what they compile is an input too (crates.rs, ADR-0066). A case that
    /// names crates does not list Cargo.lock; the lock entries of their dependencies are part of the digest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crates: Vec<String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    /// Extra environment variables for the command.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

fn default_timeout() -> u64 {
    900
}

#[derive(Deserialize)]
struct CaseFile {
    #[serde(default)]
    case: Vec<Case>,
}

pub fn load_cases(root: &Path) -> Result<Vec<Case>> {
    let dir = root.join("qualification/cases");
    let mut out: Vec<Case> = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.path());
    for e in entries {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("toml") {
            continue;
        }
        let f: CaseFile =
            toml::from_str(&std::fs::read_to_string(&p)?).with_context(|| format!("parsing {}", p.display()))?;
        for c in f.case {
            if !CLASSES.contains(&c.class.as_str()) {
                bail!("case {}: unknown class {}", c.id, c.class);
            }
            if c.inputs.is_empty() && c.crates.is_empty() {
                bail!("case {}: inputs must name the paths that determine freshness", c.id);
            }
            check_crates(&c)?;
            if out.iter().any(|o| o.id == c.id) {
                bail!("duplicate case id {}", c.id);
            }
            crate::parse::validate_parser(&c.parser).with_context(|| format!("case {}", c.id))?;
            out.push(c);
        }
    }
    Ok(out)
}

/// Packages a command builds with `-p` / `--package`.
pub fn packages_in(run: &str) -> Vec<String> {
    let toks: Vec<&str> = run.split_whitespace().collect();
    let mut out = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        let name =
            if *t == "-p" || *t == "--package" { toks.get(i + 1).copied() } else { t.strip_prefix("--package=") };
        if let Some(n) = name {
            out.push(n.trim_matches(['"', '\'']).to_owned());
        }
    }
    out
}

/// A case either names the crates it builds or keeps the whole Cargo.lock as an input; never neither, never both.
fn check_crates(c: &Case) -> Result<()> {
    let lock = c.inputs.iter().any(|i| i == "Cargo.lock");
    if lock && !c.crates.is_empty() {
        bail!("case {}: lists Cargo.lock and crates; the crates' dependencies replace the whole lock (ADR-0066)", c.id);
    }
    if !lock && let Some(p) = packages_in(&c.run).into_iter().find(|p| !c.crates.contains(p)) {
        bail!("case {}: its command builds crate {p}: name it in crates (or list Cargo.lock)", c.id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(run: &str, inputs: &[&str], crates: &[&str]) -> Case {
        Case {
            id: "T".into(),
            gate: "R0".into(),
            title: "t".into(),
            scenarios: vec![],
            automation: vec![],
            class: "contract_vectors".into(),
            run: run.into(),
            parser: "exit".into(),
            inputs: inputs.iter().map(|s| s.to_string()).collect(),
            crates: crates.iter().map(|s| s.to_string()).collect(),
            timeout_secs: 900,
            env: BTreeMap::new(),
        }
    }

    #[test]
    fn a_command_that_builds_a_crate_must_name_it_or_keep_the_lock() {
        let run = "cargo build -p geo-verify --locked && cargo test --package=geo-cli --test x";
        assert_eq!(packages_in(run), ["geo-verify", "geo-cli"]);
        assert!(check_crates(&case(run, &["src"], &["geo-verify"])).unwrap_err().to_string().contains("geo-cli"));
        assert!(check_crates(&case(run, &["src"], &["geo-cli", "geo-verify"])).is_ok());
        assert!(check_crates(&case(run, &["src", "Cargo.lock"], &[])).is_ok());
        assert!(check_crates(&case(run, &["Cargo.lock"], &["geo-cli", "geo-verify"])).is_err());
    }

    #[test]
    fn a_case_without_crates_serialises_as_before() {
        let v = serde_json::to_value(case("true", &["src"], &[])).unwrap();
        assert!(v.get("crates").is_none(), "evidence recorded before ADR-0066 keeps matching its case");
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Derived {
    /// pass | fail | unexercised | error | inconclusive
    pub outcome: String,
    pub passed: u64,
    pub failed: u64,
    #[serde(default)]
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileRef {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub producer: String,
    pub case: Case,
    pub run_id: String,
    pub started_unix_ms: u128,
    pub duration_ms: u128,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub vcs_head: Option<String>,
    pub vcs_dirty: bool,
    pub inputs_digest: String,
    pub toolchains: BTreeMap<String, String>,
    pub platform: BTreeMap<String, String>,
    pub files: Vec<FileRef>,
    pub derived: Derived,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateStatus {
    pub status: String,
    pub title: String,
    #[serde(default)]
    pub required_cases: Vec<String>,
    /// Known limitations/gaps that remain even at the claimed status.
    #[serde(default)]
    pub gaps: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct StatusFile {
    pub gates: BTreeMap<String, GateStatus>,
}
