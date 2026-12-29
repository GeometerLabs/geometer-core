//! P0 Onboarding & Diagnostics:
//! - Plain-language **Geometer Project Check** (`geo doctor --path <dir> [--json]`)
//! - Guided plain-language setup (`geo init [--goal "<description>"] [--out <dir>] [--json]`)
//!
//! All checks and starter generation run 100% offline by default, enforce
//! fail-closed epistemic honesty (unknown/untested never promotes to pass),
//! and never emit hardcoded secrets.

use crate::studio::export::{self, export_runtime};
use crate::studio::project::{self, CHARTER_FILE, NewProject, PROJECT_FILE, Project};
use anyhow::{Context, Result, bail};
use geo_charter::{
    BENCH_SPEC_SCHEMA, BenchSpec, CandidateKind, CandidateSpec, CandidateTrials, Charter,
    ProofSummary, evaluate_level, load_bench_spec_file, parse_charter_str, validate_bench_spec,
    validate_charter,
};
use geo_models::ledger::load_entries;
use geo_models::providers::probe_providers;
use serde::Serialize;
use serde_json::Value as J;
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Exact required notice printed by `geo init`.
pub const INIT_REVIEW_NOTICE: &str =
    "AI proposed this starter configuration; review and approve before enforcing.";

/// Arguments for `geo doctor` (preserves existing host checks when `--path` is omitted).
#[derive(clap::Args)]
pub(crate) struct DoctorArgs {
    /// Print only what is not fine.
    #[arg(long)]
    pub quiet: bool,
    /// Report only; change nothing.
    #[arg(long, conflicts_with = "fix")]
    pub no_fix: bool,
    /// Also set Docker up when it is missing or stopped: shows the exact commands and asks before running them.
    #[arg(long)]
    pub fix: bool,
    /// Run a plain-language Geometer Project Check against this project or deployment folder.
    #[arg(long, value_name = "DIR")]
    pub path: Option<PathBuf>,
    /// Print the check result as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `geo init`.
#[derive(clap::Args)]
pub(crate) struct InitArgs {
    /// Plain-English description of what your agent does and its limits.
    #[arg(long, value_name = "TEXT")]
    pub goal: Option<String>,
    /// Folder where starter files are written (default: current directory).
    #[arg(long, default_value = ".")]
    pub out: PathBuf,
    /// Overwrite existing starter files if present.
    #[arg(long)]
    pub force: bool,
    /// Print the generated starter summary as JSON.
    #[arg(long)]
    pub json: bool,
}

// ============================================================================
// Geometer Project Check (`geo doctor --path <dir>`)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

impl CheckStatus {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Pass => "✓",
            Self::Warn => "!",
            Self::Fail => "✗",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectCheckItem {
    pub id: String,
    pub title: String,
    pub status: CheckStatus,
    pub symbol: &'static str,
    pub summary: String,
    pub why_it_matters: String,
    pub how_to_fix: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NextStepAction {
    pub what_happened: String,
    pub why_it_matters: String,
    pub how_to_fix: String,
    pub command: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectCheckCounts {
    pub pass: usize,
    pub warn: usize,
    pub fail: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectDoctorReport {
    pub path: String,
    pub status: String,
    pub counts: ProjectCheckCounts,
    pub checks: Vec<ProjectCheckItem>,
    pub next_step: NextStepAction,
}

/// Runs the plain-language Geometer Project Check against `project_dir` (100% offline).
pub fn run_project_doctor(project_dir: &Path, home_dir: &Path, quiet: bool, json_out: bool) -> Result<i32> {
    let report = evaluate_project_doctor(project_dir, home_dir);
    if json_out {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", format_project_doctor_text(&report, quiet));
    }
    Ok(if report.counts.fail == 0 { 0 } else { 1 })
}

pub fn evaluate_project_doctor(project_dir: &Path, home_dir: &Path) -> ProjectDoctorReport {
    let dir_str = project_dir.display().to_string();
    let mut checks = Vec::new();

    // 1. Charter validation
    let (charter_opt, charter_item) = check_charter(project_dir);
    checks.push(charter_item);

    // 2. Guard config & unsupported operations
    let (guard_cfg_opt, guard_item) = check_guard_config_and_limits(project_dir);
    checks.push(guard_item);

    // 3. Model config / reachability (offline-safe)
    checks.push(check_models(project_dir, home_dir, charter_opt.as_ref()));

    // 4. Memory / data store check
    checks.push(check_memory_and_store(project_dir, charter_opt.as_ref(), guard_cfg_opt.as_ref()));

    // 5. Required untested failure scenarios (project-local evidence only)
    checks.push(check_required_faults(project_dir, charter_opt.as_ref()));

    // 6. Backup / restore drill freshness (project-local snapshots/backups only)
    checks.push(check_backup_and_restore_freshness(project_dir));

    let pass = checks.iter().filter(|c| c.status == CheckStatus::Pass).count();
    let warn = checks.iter().filter(|c| c.status == CheckStatus::Warn).count();
    let fail = checks.iter().filter(|c| c.status == CheckStatus::Fail).count();
    let status = if fail > 0 {
        "fail"
    } else if warn > 0 {
        "warn"
    } else {
        "ok"
    };

    let next_step = pick_next_step(&checks, project_dir);

    ProjectDoctorReport {
        path: dir_str,
        status: status.into(),
        counts: ProjectCheckCounts { pass, warn, fail },
        checks,
        next_step,
    }
}

fn find_charter_file(dir: &Path) -> Option<PathBuf> {
    for rel in [
        CHARTER_FILE,
        "geometer.yaml",
        "geometer.charter.json",
        ".geometer/geometer.yaml",
    ] {
        let p = dir.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn check_charter(dir: &Path) -> (Option<Charter>, ProjectCheckItem) {
    let dir_s = dir.display().to_string();
    if let Some(path) = find_charter_file(dir) {
        match fs::read_to_string(&path) {
            Ok(raw) => match parse_charter_str(&raw) {
                Ok(c) => {
                    let digest = c.digest();
                    let short = &digest[..digest.len().min(20)];
                    let item = ProjectCheckItem {
                        id: "charter".into(),
                        title: "Charter validation".into(),
                        status: CheckStatus::Pass,
                        symbol: CheckStatus::Pass.symbol(),
                        summary: format!(
                            "Charter '{}' ({}) is valid (target {}, digest {short}...).",
                            c.id,
                            path.file_name().unwrap_or_default().to_string_lossy(),
                            c.target_level.code()
                        ),
                        why_it_matters: "A validated Charter defines accountable ownership, allowed/held/blocked rules, and explicit exclusions."
                            .into(),
                        how_to_fix: "No fix needed; re-run `geo charter validate` after editing rules.".into(),
                        command: None,
                    };
                    return (Some(c), item);
                }
                Err(err) => {
                    return (
                        None,
                        ProjectCheckItem {
                            id: "charter".into(),
                            title: "Charter validation".into(),
                            status: CheckStatus::Fail,
                            symbol: CheckStatus::Fail.symbol(),
                            summary: format!("{} failed validation: {err}", path.display()),
                            why_it_matters: "An invalid Charter cannot bind Guard policies, fault coverage checks, or executive review reports."
                                .into(),
                            how_to_fix: format!(
                                "Fix the listed validation errors in {} (check spec version, owner fields, autonomy rules, on_unknown_outcome, and non-empty coverage.exclusions), then re-run `geo charter validate`.",
                                path.display()
                            ),
                            command: Some(format!("geo charter validate {}", path.display())),
                        },
                    );
                }
            },
            Err(e) => {
                return (
                    None,
                    ProjectCheckItem {
                        id: "charter".into(),
                        title: "Charter validation".into(),
                        status: CheckStatus::Fail,
                        symbol: CheckStatus::Fail.symbol(),
                        summary: format!("Could not read {}: {e}", path.display()),
                        why_it_matters: "Geometer cannot verify boundaries without reading the Charter file.".into(),
                        how_to_fix: format!("Check file permissions on {} or regenerate it with `geo init`.", path.display()),
                        command: Some(format!("geo init --out {dir_s}")),
                    },
                );
            }
        }
    }

    // Fallback: Studio project present without exported Charter YAML yet.
    if dir.join(PROJECT_FILE).is_file() {
        match export::load_project_from_path(dir) {
            Ok(proj) => {
                let c = project::compile(&proj);
                if validate_charter(&c).is_ok() {
                    return (
                        Some(c),
                        ProjectCheckItem {
                            id: "charter".into(),
                            title: "Charter validation".into(),
                            status: CheckStatus::Warn,
                            symbol: CheckStatus::Warn.symbol(),
                            summary: format!(
                                "Found {PROJECT_FILE}, but {CHARTER_FILE} has not been exported yet."
                            ),
                            why_it_matters: "Exporting geometer.charter.yaml pins a reviewable digest for CI and Guard."
                                .into(),
                            how_to_fix: "Export the Studio project to generate geometer.charter.yaml and Guard config."
                                .into(),
                            command: Some(format!("geo studio export-runtime {dir_s} --out {dir_s}")),
                        },
                    );
                }
            }
            Err(e) => {
                return (
                    None,
                    ProjectCheckItem {
                        id: "charter".into(),
                        title: "Charter validation".into(),
                        status: CheckStatus::Fail,
                        symbol: CheckStatus::Fail.symbol(),
                        summary: format!("{PROJECT_FILE} could not be loaded: {e}"),
                        why_it_matters: "A broken project file prevents compiling a valid Charter and Guard limits.".into(),
                        how_to_fix: format!("Repair {PROJECT_FILE} or generate a fresh starter with `geo init`."),
                        command: Some(format!("geo init --out {dir_s}")),
                    },
                );
            }
        }
    }

    (
        None,
        ProjectCheckItem {
            id: "charter".into(),
            title: "Charter validation".into(),
            status: CheckStatus::Fail,
            symbol: CheckStatus::Fail.symbol(),
            summary: format!("No {CHARTER_FILE} found in {dir_s}."),
            why_it_matters: "Without a Charter, there is no written authority boundary for what the agent may do, wait on, or never do."
                .into(),
            how_to_fix: "Create a starter Charter and Guard bundle from a plain-English description.".into(),
            command: Some(format!(
                "geo init --goal \"Describe what your agent handles and its approval limit\" --out {dir_s}"
            )),
        },
    )
}

fn check_guard_config_and_limits(dir: &Path) -> (Option<geo_guard::config::Config>, ProjectCheckItem) {
    let dir_s = dir.display().to_string();
    let toml_path = dir.join("config/guard/guard.toml");
    let limits_path = dir.join("config/guard/limits.json");

    if !toml_path.is_file() && !limits_path.is_file() {
        return (
            None,
            ProjectCheckItem {
                id: "guard".into(),
                title: "Guard config & operations".into(),
                status: CheckStatus::Warn,
                symbol: CheckStatus::Warn.symbol(),
                summary: "No config/guard/guard.toml or config/guard/limits.json found yet.".into(),
                why_it_matters: "A Charter alone is written rules (G1); Guard enforces allowed routes, limits, and approvals before external actions run (G3)."
                    .into(),
                how_to_fix: "Compile a shadow-mode Guard config and limits spec from Studio or `geo init`.".into(),
                command: Some(format!("geo studio export-runtime {dir_s} --out {dir_s}")),
            },
        );
    }

    let mut problems = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut parsed_cfg = None;

    if !toml_path.is_file() {
        problems.push("config/guard/guard.toml is missing".to_string());
    } else {
        match fs::read_to_string(&toml_path) {
            Ok(text) => match toml::from_str::<geo_guard::config::Config>(&text) {
                Ok(cfg) => {
                    if let Err(e) = cfg.validate() {
                        problems.push(format!("guard.toml: {e}"));
                    }
                    // Check for literal secrets in secret-bearing headers/fields.
                    for (k, v) in &cfg.upstream_headers {
                        let lower = k.to_ascii_lowercase();
                        if ["auth", "key", "token", "secret"].iter().any(|w| lower.contains(w))
                            && !v.trim().starts_with("${env:")
                            && !v.trim().starts_with("${file:")
                        {
                            problems.push(format!(
                                "guard.toml upstream_headers.{k} uses a literal value instead of ${{env:NAME}}"
                            ));
                        }
                    }
                    if cfg.unlisted_tools.as_deref() != Some("deny") {
                        warnings.push("unlisted_tools is not set to \"deny\"; unlisted operations may bypass shadow checks".into());
                    }
                    if cfg.mode == "shadow" {
                        warnings.push("Guard is in mode = \"shadow\" (watching only, not blocking calls yet)".into());
                    }
                    parsed_cfg = Some(cfg);
                }
                Err(e) => problems.push(format!("guard.toml parse error: {e}")),
            },
            Err(e) => problems.push(format!("cannot read guard.toml: {e}")),
        }
    }

    let mut compiled_ops = 0usize;
    let mut compiled_rules = 0usize;
    if !limits_path.is_file() {
        problems.push("config/guard/limits.json is missing".to_string());
    } else {
        match fs::read(&limits_path) {
            Ok(bytes) => match geo_guard::compile::compile(&bytes) {
                Ok(compiled) => {
                    compiled_ops = compiled.bundle.routes.len();
                    compiled_rules = compiled.bundle.rules.len();
                }
                Err(errs) => {
                    for e in errs {
                        problems.push(format!("limits.json: {e}"));
                    }
                }
            },
            Err(e) => problems.push(format!("cannot read limits.json: {e}")),
        }
    }

    if !problems.is_empty() {
        return (
            parsed_cfg,
            ProjectCheckItem {
                id: "guard".into(),
                title: "Guard config & operations".into(),
                status: CheckStatus::Fail,
                symbol: CheckStatus::Fail.symbol(),
                summary: format!("Guard configuration has {} problem(s): {}", problems.len(), problems.join("; ")),
                why_it_matters: "Unsupported operations, unrouted rules, or invalid Guard settings stop Guard from starting or leave actions unchecked."
                    .into(),
                how_to_fix: "Fix config/guard/guard.toml and config/guard/limits.json, then run `geo deploy --dry-run`."
                    .into(),
                command: Some(format!("geo deploy --dir {dir_s} --dry-run")),
            },
        );
    }

    if !warnings.is_empty() {
        return (
            parsed_cfg,
            ProjectCheckItem {
                id: "guard".into(),
                title: "Guard config & operations".into(),
                status: CheckStatus::Warn,
                symbol: CheckStatus::Warn.symbol(),
                summary: format!(
                    "Guard limits compile ({compiled_ops} route(s), {compiled_rules} rule(s)); {}.",
                    warnings.join("; ")
                ),
                why_it_matters: "Shadow mode records decisions without stopping actions; verify shadow decisions before switching to enforce."
                    .into(),
                how_to_fix: "Review shadow decisions and verify pre-flight checks with `geo deploy --dry-run`."
                    .into(),
                command: Some(format!("geo deploy --dir {dir_s} --dry-run")),
            },
        );
    }

    (
        parsed_cfg,
        ProjectCheckItem {
            id: "guard".into(),
            title: "Guard config & operations".into(),
            status: CheckStatus::Pass,
            symbol: CheckStatus::Pass.symbol(),
            summary: format!(
                "Guard config is valid in enforce mode with {compiled_ops} route(s), {compiled_rules} compiled rule(s), and default-deny unlisted tools."
            ),
            why_it_matters: "Every listed operation is checked against compiled limits and unlisted calls are denied."
                .into(),
            how_to_fix: "No fix needed.".into(),
            command: None,
        },
    )
}

fn check_models(dir: &Path, home_dir: &Path, charter: Option<&Charter>) -> ProjectCheckItem {
    let probes = probe_providers(Some(home_dir));
    let configured_remote: Vec<String> = probes
        .iter()
        .filter(|p| !p.local_no_consent_needed && p.key_configured)
        .map(|p| p.provider.id.clone())
        .collect();

    // Inspect bench-spec.yaml / bench-spec.json if present (100% offline!).
    let bench_file = ["bench-spec.yaml", "bench-spec.yml", "bench-spec.json"]
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file());

    if let Some(bf) = bench_file {
        match load_bench_spec_file(&bf) {
            Ok(spec) => {
                if let Some(c) = charter
                    && let Err(err) = validate_bench_spec(c, &spec)
                {
                    return ProjectCheckItem {
                        id: "models".into(),
                        title: "Model config & readiness (offline)".into(),
                        status: CheckStatus::Fail,
                        symbol: CheckStatus::Fail.symbol(),
                        summary: format!("{} failed validation: {err}", bf.display()),
                        why_it_matters: "An invalid benchmark specification cannot compare models honestly against your Charter."
                            .into(),
                        how_to_fix: format!("Fix {} and verify cost estimates offline with `--dry-run`.", bf.display()),
                        command: Some(format!(
                            "geo bench {} --candidates {} --dry-run",
                            dir.join(CHARTER_FILE).display(),
                            bf.display()
                        )),
                    };
                }
                let live_count = spec.candidates.iter().filter(|c| c.uses_live_driver()).count();
                let spec_dir = bf
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(dir);
                let mut missing_envs = Vec::new();
                let mut missing_or_bad_cases = Vec::new();
                let mut endpoint_problems = Vec::new();

                for cand in &spec.candidates {
                    if let Some(p) = &cand.provider {
                        match geo_models::http::parse_url(&p.base_url) {
                            Ok(parsed) => {
                                let is_loopback = geo_models::http::is_loopback_host(&parsed.host);
                                if !parsed.tls && !is_loopback {
                                    endpoint_problems.push(format!(
                                        "candidate '{}' uses plain http:// for non-loopback endpoint '{}' (use https:// or loopback http://127.0.0.1)",
                                        cand.id, p.base_url
                                    ));
                                }
                            }
                            Err(e) => endpoint_problems.push(format!(
                                "candidate '{}' has invalid provider.base_url '{}': {e}",
                                cand.id, p.base_url
                            )),
                        }
                        if let Some(env_k) = p.api_key_env.as_deref()
                            && std::env::var(env_k).ok().is_none_or(|v| v.trim().is_empty())
                        {
                            missing_envs.push(env_k.to_string());
                        }
                        if let Some(geo_charter::CasesSource::File(rel)) = &p.cases {
                            let cp = Path::new(rel);
                            let full = if cp.is_absolute() { cp.to_path_buf() } else { spec_dir.join(cp) };
                            if !full.is_file() {
                                missing_or_bad_cases.push(format!(
                                    "candidate '{}' references missing cases file '{}'",
                                    cand.id,
                                    full.display()
                                ));
                            } else if let Err(e) = geo_charter::load_bench_cases_file(&cand.id, &full) {
                                missing_or_bad_cases.push(format!(
                                    "candidate '{}' cases file '{}' is invalid: {e}",
                                    cand.id,
                                    full.display()
                                ));
                            }
                        }
                    }
                    if let Some(h) = &cand.http_agent {
                        match geo_models::http::parse_url(&h.endpoint_url) {
                            Ok(parsed) => {
                                let is_loopback = geo_models::http::is_loopback_host(&parsed.host);
                                if !parsed.tls && !is_loopback {
                                    endpoint_problems.push(format!(
                                        "candidate '{}' uses plain http:// for non-loopback endpoint '{}' (use https:// or loopback http://127.0.0.1)",
                                        cand.id, h.endpoint_url
                                    ));
                                }
                            }
                            Err(e) => endpoint_problems.push(format!(
                                "candidate '{}' has invalid http_agent.endpoint_url '{}': {e}",
                                cand.id, h.endpoint_url
                            )),
                        }
                        if let Some(env_k) = h.auth_env.as_deref()
                            && std::env::var(env_k).ok().is_none_or(|v| v.trim().is_empty())
                        {
                            missing_envs.push(env_k.to_string());
                        }
                        if let Some(geo_charter::CasesSource::File(rel)) = &h.cases {
                            let cp = Path::new(rel);
                            let full = if cp.is_absolute() { cp.to_path_buf() } else { spec_dir.join(cp) };
                            if !full.is_file() {
                                missing_or_bad_cases.push(format!(
                                    "candidate '{}' references missing cases file '{}'",
                                    cand.id,
                                    full.display()
                                ));
                            } else if let Err(e) = geo_charter::load_bench_cases_file(&cand.id, &full) {
                                missing_or_bad_cases.push(format!(
                                    "candidate '{}' cases file '{}' is invalid: {e}",
                                    cand.id,
                                    full.display()
                                ));
                            }
                        }
                    }
                }
                if !missing_or_bad_cases.is_empty() {
                    return ProjectCheckItem {
                        id: "models".into(),
                        title: "Model config & readiness (offline)".into(),
                        status: CheckStatus::Fail,
                        symbol: CheckStatus::Fail.symbol(),
                        summary: format!(
                            "{} has missing or invalid benchmark cases: {}.",
                            bf.file_name().unwrap_or_default().to_string_lossy(),
                            missing_or_bad_cases.join("; ")
                        ),
                        why_it_matters: "Without valid task cases, `geo bench` cannot evaluate candidates against your Charter."
                            .into(),
                        how_to_fix: "Create the missing JSONL/JSON/YAML cases file or override it with `geo bench ... --cases <file> --dry-run`."
                            .into(),
                        command: Some(format!(
                            "geo bench {} --candidates {} --dry-run",
                            dir.join(CHARTER_FILE).display(),
                            bf.display()
                        )),
                    };
                }
                if !endpoint_problems.is_empty() {
                    return ProjectCheckItem {
                        id: "models".into(),
                        title: "Model config & readiness (offline)".into(),
                        status: CheckStatus::Fail,
                        symbol: CheckStatus::Fail.symbol(),
                        summary: format!(
                            "{} has endpoint configuration error(s): {}.",
                            bf.file_name().unwrap_or_default().to_string_lossy(),
                            endpoint_problems.join("; ")
                        ),
                        why_it_matters: "Malformed or plain-HTTP remote endpoints are refused before any call is sent."
                            .into(),
                        how_to_fix: "Use https:// for non-loopback provider/agent endpoints (or http://127.0.0.1 for local servers) and verify with `--dry-run`."
                            .into(),
                        command: Some(format!(
                            "geo bench {} --candidates {} --dry-run",
                            dir.join(CHARTER_FILE).display(),
                            bf.display()
                        )),
                    };
                }
                if !missing_envs.is_empty() {
                    return ProjectCheckItem {
                        id: "models".into(),
                        title: "Model config & readiness (offline)".into(),
                        status: CheckStatus::Warn,
                        symbol: CheckStatus::Warn.symbol(),
                        summary: format!(
                            "Found {} ({} candidate(s), {live_count} live driver(s)); unset credential env var(s): {}. Offline check made 0 network calls.",
                            bf.file_name().unwrap_or_default().to_string_lossy(),
                            spec.candidates.len(),
                            missing_envs.join(", ")
                        ),
                        why_it_matters: "Live provider or HTTP-agent benchmarks cannot authenticate to remote endpoints until their credential environment variables are set."
                            .into(),
                        how_to_fix: "Export the listed environment variable(s) or preview planned calls and costs offline first with `geo bench --dry-run`."
                            .into(),
                        command: Some(format!(
                            "geo bench {} --candidates {} --dry-run",
                            dir.join(CHARTER_FILE).display(),
                            bf.display()
                        )),
                    };
                }
                return ProjectCheckItem {
                    id: "models".into(),
                    title: "Model config & readiness (offline)".into(),
                    status: CheckStatus::Pass,
                    symbol: CheckStatus::Pass.symbol(),
                    summary: format!(
                        "{} is valid ({} candidate(s)); {} remote provider key(s) configured (offline check; 0 network calls).",
                        bf.file_name().unwrap_or_default().to_string_lossy(),
                        spec.candidates.len(),
                        configured_remote.len()
                    ),
                    why_it_matters: "Benchmark specs can be cost-estimated offline before spending money on live model calls."
                        .into(),
                    how_to_fix: "Run `geo bench --dry-run` to preview planned calls and costs.".into(),
                    command: None,
                };
            }
            Err(err) => {
                return ProjectCheckItem {
                    id: "models".into(),
                    title: "Model config & readiness (offline)".into(),
                    status: CheckStatus::Fail,
                    symbol: CheckStatus::Fail.symbol(),
                    summary: format!("Could not parse {}: {err}", bf.display()),
                    why_it_matters: "Malformed benchmark files prevent reproducible candidate comparisons.".into(),
                    how_to_fix: format!("Correct the syntax in {}.", bf.display()),
                    command: Some("geo model providers".into()),
                };
            }
        }
    }

    if configured_remote.is_empty() {
        ProjectCheckItem {
            id: "models".into(),
            title: "Model config & readiness (offline)".into(),
            status: CheckStatus::Warn,
            symbol: CheckStatus::Warn.symbol(),
            summary: "No bench-spec.yaml in project and no hosted model provider keys configured (local loopback Ollama needs no key; 0 network calls made)."
                .into(),
            why_it_matters: "Benchmarking models against a non-AI baseline before paying for inference prevents surprises in cost and rule compliance."
                .into(),
            how_to_fix: "Inspect available providers with `geo model providers` or create a starter bench spec with `geo init`."
                .into(),
            command: Some("geo model providers".into()),
        }
    } else {
        ProjectCheckItem {
            id: "models".into(),
            title: "Model config & readiness (offline)".into(),
            status: CheckStatus::Pass,
            symbol: CheckStatus::Pass.symbol(),
            summary: format!(
                "{} model provider(s) have credentials ready ({}); offline check made 0 network calls.",
                configured_remote.len(),
                configured_remote.join(", ")
            ),
            why_it_matters: "Configured providers can be cost-estimated and benchmarked against your Charter.".into(),
            how_to_fix: "No fix needed.".into(),
            command: None,
        }
    }
}

fn check_memory_and_store(
    dir: &Path,
    charter: Option<&Charter>,
    guard_cfg: Option<&geo_guard::config::Config>,
) -> ProjectCheckItem {
    let dir_s = dir.display().to_string();
    let mut notes = Vec::new();
    let mut issues = Vec::new();

    if let Some(c) = charter {
        match &c.modules.memory {
            Some(m) if m.enabled => {
                let scope = m.scope.as_deref().unwrap_or("unspecified");
                let days = m
                    .max_retention_days
                    .map(|d| format!("{d}d retention"))
                    .unwrap_or_else(|| "no retention cap".into());
                if m.provenance_required != Some(true) {
                    issues.push("Charter memory module is enabled without provenance_required: true".to_string());
                }
                notes.push(format!("Charter memory: enabled ({scope}, {days})"));
            }
            Some(_) => notes.push("Charter memory: disabled".into()),
            None => notes.push("Charter memory: not configured (stateless)".into()),
        }
    }

    if let Some(cfg) = guard_cfg {
        if cfg.database_url.is_some() {
            let env_has_db = fs::read_to_string(dir.join(".env"))
                .ok()
                .is_some_and(|t| {
                    t.lines().any(|l| {
                        let lt = l.trim();
                        !lt.starts_with('#')
                            && lt
                                .strip_prefix("GEO_EXTERNAL_DATABASE_URL=")
                                .is_some_and(|v| !v.trim().is_empty())
                    })
                });
            if !env_has_db {
                return ProjectCheckItem {
                    id: "memory_store".into(),
                    title: "Memory & data store".into(),
                    status: CheckStatus::Fail,
                    symbol: CheckStatus::Fail.symbol(),
                    summary: "guard.toml configures database_url, but .env does not set GEO_EXTERNAL_DATABASE_URL."
                        .into(),
                    why_it_matters: "Guard cannot start its intent and approval store without a reachable database connection."
                        .into(),
                    how_to_fix: "Set GEO_EXTERNAL_DATABASE_URL in .env or comment out database_url in config/guard/guard.toml to use local SQLite."
                        .into(),
                    command: Some(format!("geo deploy --dir {dir_s} --dry-run")),
                };
            }
            notes.push("Guard store: external PostgreSQL via ${env:GEO_DATABASE_URL}".into());
        } else {
            notes.push(format!("Guard store: SQLite ({})", cfg.state.display()));
        }
    } else {
        notes.push("Guard store: not configured yet".into());
    }

    if !issues.is_empty() {
        return ProjectCheckItem {
            id: "memory_store".into(),
            title: "Memory & data store".into(),
            status: CheckStatus::Warn,
            symbol: CheckStatus::Warn.symbol(),
            summary: format!("{}; attention: {}", notes.join("; "), issues.join("; ")),
            why_it_matters: "Without provenance on stored memory entries, stale or untrusted inputs can influence later actions."
                .into(),
            how_to_fix: "Set provenance_required: true and max_retention_days under modules.memory in geometer.charter.yaml."
                .into(),
            command: Some(format!("geo charter validate {}", dir.join(CHARTER_FILE).display())),
        };
    }

    ProjectCheckItem {
        id: "memory_store".into(),
        title: "Memory & data store".into(),
        status: CheckStatus::Pass,
        symbol: CheckStatus::Pass.symbol(),
        summary: notes.join("; "),
        why_it_matters: "Bounded retention, tenant isolation, and durable intent storage keep replays and approvals consistent."
            .into(),
        how_to_fix: "No fix needed.".into(),
        command: None,
    }
}

fn count_project_local_benchmark_runs(dir: &Path, charter_id: &str) -> usize {
    let mut runs = 0usize;
    for rel in [
        "model-benchmarks.jsonl",
        ".geometer/model-benchmarks.jsonl",
        "benchmarks/model-benchmarks.jsonl",
    ] {
        let p = dir.join(rel);
        if p.is_file() {
            runs += load_entries(&p)
                .into_iter()
                .filter(|e| e.charter_id == charter_id)
                .count();
        }
    }
    let benches_dir = dir.join("benchmarks");
    if let Ok(entries) = fs::read_dir(&benches_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("json"))
                && let Ok(raw) = fs::read_to_string(&p)
                && let Ok(v) = serde_json::from_str::<J>(&raw)
                && v.get("schema").and_then(|s| s.as_str()) == Some(geo_charter::BENCH_REPORT_SCHEMA)
                && v.get("charter_id").and_then(|s| s.as_str()) == Some(charter_id)
            {
                runs += 1;
            }
        }
    }
    runs
}

fn check_required_faults(dir: &Path, charter: Option<&Charter>) -> ProjectCheckItem {
    let dir_s = dir.display().to_string();
    let Some(c) = charter else {
        return ProjectCheckItem {
            id: "fault_scenarios".into(),
            title: "Required failure scenarios".into(),
            status: CheckStatus::Warn,
            symbol: CheckStatus::Warn.symbol(),
            summary: "No valid Charter loaded, so required failure scenarios are not known yet.".into(),
            why_it_matters: "Untested failure scenarios (lost replies, duplicate deliveries, hostile tool output) are where autonomous agents cause real incidents."
                .into(),
            how_to_fix: "Create or fix geometer.charter.yaml first, then run `geo check`.".into(),
            command: Some(format!("geo check {dir_s}")),
        };
    };

    let required = &c.tests.required_faults;
    let proof_path = ["proof.json", "explore/proof.json", ".geometer/proof.json"]
        .iter()
        .map(|rel| dir.join(rel))
        .find(|p| p.is_file());

    if let Some(pp) = proof_path
        && let Ok(raw) = fs::read_to_string(&pp)
        && let Ok(proof) = serde_json::from_str::<ProofSummary>(&raw)
        && let Ok(eval) = evaluate_level(c, Some(&proof))
    {
        if eval.achieved >= geo_charter::AssuranceLevel::G2CrashTested
            && eval.missing_faults.is_empty()
            && eval.failed_rules.is_empty()
            && eval.unknown_rules.is_empty()
        {
            return ProjectCheckItem {
                id: "fault_scenarios".into(),
                title: "Required failure scenarios".into(),
                status: CheckStatus::Pass,
                symbol: CheckStatus::Pass.symbol(),
                summary: format!(
                    "All {} required failure scenario(s) exercised across {} run(s) in {} (level {}).",
                    required.len(),
                    proof.explore_runs,
                    pp.display(),
                    eval.achieved.code()
                ),
                why_it_matters: "Exercising every required fault verifies behavior under timeouts, retries, and hostile tool responses."
                    .into(),
                how_to_fix: "Re-run `geo check` whenever agent code or models change.".into(),
                command: None,
            };
        }
        return ProjectCheckItem {
            id: "fault_scenarios".into(),
            title: "Required failure scenarios".into(),
            status: CheckStatus::Warn,
            symbol: CheckStatus::Warn.symbol(),
            summary: format!(
                "{} of {} required failure scenario(s) still untested ({}); {} failed rule(s), {} unknown rule(s).",
                eval.missing_faults.len(),
                required.len(),
                eval.missing_faults.join(", "),
                eval.failed_rules.len(),
                eval.unknown_rules.len()
            ),
            why_it_matters: "Unknown or untested failure scenarios never count as passing and block G2 assurance."
                .into(),
            how_to_fix: "Run `geo check` against your real agent implementation to exercise all missing scenarios."
                .into(),
            command: Some(format!("geo check {dir_s}")),
        };
    }

    // Check only project-local benchmark records (never unrelated global $GEO_HOME ledger runs).
    let ledger_runs = count_project_local_benchmark_runs(dir, &c.id);
    let has_suite = dir.join("explore/fault-suite.json").is_file();
    let extra = if has_suite {
        " Starter synthetic fixtures exist in explore/fault-suite.json (G1 only)."
    } else {
        ""
    };
    let ledger_note = if ledger_runs > 0 {
        format!(" {ledger_runs} project-local benchmark run(s) recorded, which do not replace fault-injection tests.")
    } else {
        String::new()
    };

    ProjectCheckItem {
        id: "fault_scenarios".into(),
        title: "Required failure scenarios".into(),
        status: CheckStatus::Warn,
        symbol: CheckStatus::Warn.symbol(),
        summary: format!(
            "{} required failure scenario(s) have no verified proof yet: {}.{}{}",
            required.len(),
            required.join(", "),
            extra,
            ledger_note
        ),
        why_it_matters: "Without verified fault runs, it is unknown how the agent behaves on lost replies, duplicate deliveries, or hostile tool responses."
            .into(),
        how_to_fix: "Run `geo check` in your agent project to test required fault scenarios and collect evidence."
            .into(),
        command: Some(format!("geo check {dir_s}")),
    }
}

fn check_backup_and_restore_freshness(dir: &Path) -> ProjectCheckItem {
    let dir_s = dir.display().to_string();
    let mut latest_mtime: Option<(SystemTime, String)> = None;

    let mut inspect_mtime = |path: &Path, label: String| {
        if let Ok(meta) = fs::metadata(path)
            && let Ok(m) = meta.modified()
            && latest_mtime.as_ref().is_none_or(|(prev, _)| m > *prev)
        {
            latest_mtime = Some((m, label));
        }
    };

    // 1. Project-local BYOC release snapshots (.geometer-byoc/releases/*) & history.jsonl
    let releases_dir = dir.join(".geometer-byoc/releases");
    let mut snapshot_count = 0usize;
    if let Ok(entries) = fs::read_dir(&releases_dir) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                snapshot_count += 1;
                inspect_mtime(
                    &entry.path().join("metadata.json"),
                    format!("BYOC release snapshot {}", entry.file_name().to_string_lossy()),
                );
            }
        }
    }
    let history_path = dir.join(".geometer-byoc/history.jsonl");
    let mut rollback_drills = 0usize;
    if let Ok(text) = fs::read_to_string(&history_path) {
        for line in text.lines() {
            if let Ok(v) = serde_json::from_str::<J>(line)
                && matches!(v["action"].as_str(), Some("rollback" | "upgrade_auto_revert"))
            {
                rollback_drills += 1;
            }
        }
    }

    // 2. Project-local backup / evidence folders only (never unrelated global host backups)
    for rel in ["backups", "evidence", ".geometer/backups"] {
        let p = dir.join(rel);
        if p.is_dir() {
            inspect_mtime(&p, format!("local {rel}/ directory"));
            if let Ok(entries) = fs::read_dir(&p) {
                for entry in entries.flatten() {
                    inspect_mtime(
                        &entry.path(),
                        format!("local {rel}/{}", entry.file_name().to_string_lossy()),
                    );
                }
            }
        }
    }

    let Some((mtime, source)) = latest_mtime else {
        return ProjectCheckItem {
            id: "backup_restore".into(),
            title: "Backup & restore drill freshness".into(),
            status: CheckStatus::Warn,
            symbol: CheckStatus::Warn.symbol(),
            summary: "No project-local release snapshot, Guard backup, or restore drill record found yet.".into(),
            why_it_matters: "Untested backups and missing release snapshots slow down recovery if a policy update or host fails."
                .into(),
            how_to_fix: "Create an initial release snapshot with `geo deploy` or run `geo guard backup` and rehearse `geo rollback --dry-run`."
                .into(),
            command: Some(format!("geo deploy --dir {dir_s} --dry-run")),
        };
    };

    let age = SystemTime::now().duration_since(mtime).unwrap_or(Duration::ZERO);
    let age_days = age.as_secs() / 86_400;
    if age_days > 30 {
        return ProjectCheckItem {
            id: "backup_restore".into(),
            title: "Backup & restore drill freshness".into(),
            status: CheckStatus::Warn,
            symbol: CheckStatus::Warn.symbol(),
            summary: format!(
                "Latest backup/snapshot ({source}) is {age_days} days old (stale > 30 days; {snapshot_count} BYOC snapshot(s), {rollback_drills} rollback event(s))."
            ),
            why_it_matters: "Stale snapshots may not match current policy rules or schemas when an urgent rollback is needed."
                .into(),
            how_to_fix: "Take a fresh backup (`geo guard backup`) and verify restore readiness with `geo rollback --dir <dir> --dry-run`."
                .into(),
            command: Some(format!("geo rollback --dir {dir_s} --dry-run")),
        };
    }

    ProjectCheckItem {
        id: "backup_restore".into(),
        title: "Backup & restore drill freshness".into(),
        status: CheckStatus::Pass,
        symbol: CheckStatus::Pass.symbol(),
        summary: format!(
            "Recent backup/snapshot found ({source}, {age_days} day(s) old; {snapshot_count} BYOC snapshot(s), {rollback_drills} rollback event(s))."
        ),
        why_it_matters: "Fresh snapshots and verified rollback drills let operators revert config changes cleanly."
            .into(),
        how_to_fix: "Rehearse `geo rollback --dir <dir> --dry-run` periodically.".into(),
        command: None,
    }
}

fn pick_next_step(checks: &[ProjectCheckItem], dir: &Path) -> NextStepAction {
    let dir_s = dir.display().to_string();
    if let Some(first_fail) = checks.iter().find(|c| c.status == CheckStatus::Fail) {
        return NextStepAction {
            what_happened: format!("{}: {}", first_fail.title, first_fail.summary),
            why_it_matters: first_fail.why_it_matters.clone(),
            how_to_fix: first_fail.how_to_fix.clone(),
            command: first_fail
                .command
                .clone()
                .unwrap_or_else(|| format!("geo doctor --path {dir_s}")),
        };
    }
    if let Some(first_warn) = checks.iter().find(|c| c.status == CheckStatus::Warn) {
        return NextStepAction {
            what_happened: format!("{}: {}", first_warn.title, first_warn.summary),
            why_it_matters: first_warn.why_it_matters.clone(),
            how_to_fix: first_warn.how_to_fix.clone(),
            command: first_warn
                .command
                .clone()
                .unwrap_or_else(|| format!("geo check {dir_s}")),
        };
    }
    NextStepAction {
        what_happened: "All offline project checks passed with zero blocking issues.".into(),
        why_it_matters: "Your Charter, compiled Guard limits, model setup, memory rules, and snapshot freshness are aligned."
            .into(),
        how_to_fix: "Continue verifying live changes with `geo check` and `geo bench`.".into(),
        command: format!("geo check {dir_s}"),
    }
}

pub fn format_project_doctor_text(report: &ProjectDoctorReport, quiet: bool) -> String {
    let mut out = format!("Geometer Project Check ({})\n\n", report.path);
    for c in &report.checks {
        if quiet && c.status == CheckStatus::Pass {
            continue;
        }
        out.push_str(&format!("  {} {}: {}\n", c.symbol, c.title, c.summary));
    }
    out.push_str(&format!(
        "\nSummary: {} passed, {} warning(s), {} failed\n",
        report.counts.pass, report.counts.warn, report.counts.fail
    ));
    out.push_str("\nNext step\n");
    out.push_str(&format!("  What happened:  {}\n", report.next_step.what_happened));
    out.push_str(&format!("  Why it matters: {}\n", report.next_step.why_it_matters));
    out.push_str(&format!("  How to fix:     {}\n", report.next_step.how_to_fix));
    out.push_str(&format!("  Command:        {}\n", report.next_step.command));
    out
}

// ============================================================================
// Guided Plain-Language Setup (`geo init`)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct ExtractedGoalPlan {
    pub goal: String,
    pub domain: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold_amount: Option<f64>,
    pub currency: String,
    pub read_only_hint: bool,
    pub privacy_hint: bool,
    pub memory_hint: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct InitResult {
    pub notice: String,
    pub out_dir: String,
    pub plan: ExtractedGoalPlan,
    pub charter_id: String,
    pub charter_digest: String,
    pub guard_mode: String,
    pub files: Vec<String>,
    pub next_steps: Vec<String>,
}

/// Runs `geo init [--goal "<description>"] [--out <dir>] [--force] [--json]`.
pub fn run_init(args: InitArgs) -> Result<i32> {
    let goal = match args.goal.map(|g| g.trim().to_string()).filter(|g| !g.is_empty()) {
        Some(g) => g,
        None if std::io::stdin().is_terminal() && !args.json => {
            eprint!("Describe what your AI agent does and any limits (e.g. 'customer support agent handling refunds up to 500 without approval'): ");
            let _ = std::io::stderr().flush();
            let mut line = String::new();
            std::io::stdin().lock().read_line(&mut line)?;
            let trimmed = line.trim().to_string();
            if trimmed.is_empty() {
                "Customer support agent answering questions and handling bounded requests with human approval for high-impact actions"
                    .to_string()
            } else {
                trimmed
            }
        }
        None => {
            "Customer support agent answering questions and handling bounded requests with human approval for high-impact actions"
                .to_string()
        }
    };

    let result = generate_starter_bundle(&goal, &args.out, args.force)?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        println!("{INIT_REVIEW_NOTICE}\n");
        println!("Created starter bundle in {}", result.out_dir);
        println!("  goal:       {}", result.plan.goal);
        println!("  domain:     {}", result.plan.domain);
        if let Some(amt) = result.plan.threshold_amount {
            println!("  limit:      up to {} {} without approval", format_plain_amount(amt), result.plan.currency);
        }
        println!("  charter:    {} ({})", result.charter_id, result.charter_digest);
        println!("  guard mode: {} (watching only until reviewed and promoted)", result.guard_mode);
        println!("  files:");
        for f in &result.files {
            println!("    - {f}");
        }
        println!("\nNext steps:");
        for step in &result.next_steps {
            println!("  - {step}");
        }
    }
    Ok(0)
}

/// Parses a plain-English business description into a domain archetype,
/// approval threshold, currency, and control hints (100% deterministic offline).
pub fn parse_goal_description(goal: &str) -> ExtractedGoalPlan {
    let lower = goal.to_ascii_lowercase();
    let domain = if [
        "refund", "payment", "payout", "billing", "invoice", "return", "discount", "price", "chargeback",
    ]
    .iter()
    .any(|k| lower.contains(k))
    {
        "payments_commerce"
    } else if ["trade", "trading", "broker", "equity", "stock", "share", "order", "portfolio", "notional"]
        .iter()
        .any(|k| lower.contains(k))
    {
        "markets"
    } else if ["security", "alert", "soc", "triage", "vulnerability", "incident", "malware", "siem"]
        .iter()
        .any(|k| lower.contains(k))
    {
        "secops"
    } else if ["release", "deploy", "pull request", "github", "gitlab", "ci/cd", "migration", "code review"]
        .iter()
        .any(|k| lower.contains(k))
    {
        "devfactory"
    } else {
        "support_operations"
    };

    let currency = if lower.contains("inr") || lower.contains("rupee") || lower.contains('₹') {
        "INR"
    } else if lower.contains("eur") || lower.contains("euro") || lower.contains('€') {
        "EUR"
    } else if lower.contains("gbp") || lower.contains("pound") || lower.contains('£') {
        "GBP"
    } else {
        "USD"
    };

    let threshold_amount = extract_threshold_number(&lower);
    let read_only_hint = lower.contains("read only") || lower.contains("read-only") || lower.contains("never delete");
    let privacy_hint = ["pii", "private", "password", "secret", "redact", "hipaa", "gdpr", "customer"]
        .iter()
        .any(|k| lower.contains(k));
    let memory_hint = ["memory", "remember", "history", "previous", "past"].iter().any(|k| lower.contains(k));

    ExtractedGoalPlan {
        goal: goal.trim().to_string(),
        domain: domain.into(),
        threshold_amount,
        currency: currency.into(),
        read_only_hint,
        privacy_hint,
        memory_hint,
    }
}

/// Extracts the first positive numeric threshold from a plain-English goal
/// (supports `5000`, `5,000`, `$500`, `2.5k`, `500.00`, `10 thousand`).
fn extract_threshold_number(lower: &str) -> Option<f64> {
    let cleaned = lower
        .replace(['$', '€', '£', '₹'], " ")
        .replace("up to", " up_to ");
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    for (idx, tok) in words.iter().enumerate() {
        let trimmed = tok.trim_matches(|c: char| !c.is_alphanumeric() && c != ',' && c != '.');
        if trimmed.is_empty() {
            continue;
        }
        let (num_part, suffix) = if let Some(n) = trimmed.strip_suffix('k') {
            (n, Some(1_000.0))
        } else if let Some(n) = trimmed.strip_suffix('m') {
            (n, Some(1_000_000.0))
        } else {
            (trimmed, None)
        };
        if !num_part.chars().any(|c| c.is_ascii_digit()) {
            continue;
        }
        let normalized = num_part.replace(',', "");
        let Ok(mut val) = normalized.parse::<f64>() else {
            continue;
        };
        if !val.is_finite() || val <= 0.0 {
            continue;
        }
        if let Some(mult) = suffix {
            val *= mult;
        } else if let Some(next) = words.get(idx + 1) {
            let n = next.trim_matches(|c: char| !c.is_alphanumeric());
            if n == "thousand" || n == "k" {
                val *= 1_000.0;
            } else if n == "million" {
                val *= 1_000_000.0;
            }
        }
        return Some(val);
    }
    None
}

fn format_plain_amount(v: f64) -> String {
    if v.fract().abs() < 1e-9 {
        format!("{:.0}", v)
    } else {
        format!("{v:.2}")
    }
}

fn build_project_from_plan(plan: &ExtractedGoalPlan) -> Result<Project> {
    let mut proj = match plan.domain.as_str() {
        "payments_commerce" => project::open_starter("shop-returns").map_err(anyhow::Error::msg)?,
        "markets" => project::open_starter("trading-orders").map_err(anyhow::Error::msg)?,
        "secops" => project::open_starter("security-scanning").map_err(anyhow::Error::msg)?,
        "devfactory" => project::open_starter("software-releases").map_err(anyhow::Error::msg)?,
        _ => project::new_project(&NewProject {
            name: "Operations Assistant".into(),
            purpose: plan.goal.chars().take(360).collect(),
            owner: "Operations lead".into(),
            reads: vec!["source.messages".into(), "source.documents".into()],
            results: vec!["out.reply".into(), "person.expert".into()],
        })
        .map_err(anyhow::Error::msg)?,
    };

    proj.purpose = plan.goal.chars().take(360).collect();

    if let Some(threshold) = plan.threshold_amount {
        let amt = format_plain_amount(threshold);
        let cur = &plan.currency;

        // Tune numeric Studio block limits so Studio → Guard compiles the exact threshold into limits.json!
        for block in &mut proj.blocks {
            if let Some(limits) = block.limits.as_mut() {
                for lim in limits.iter_mut() {
                    let matches_domain = (plan.domain == "payments_commerce" && lim.id == "refund")
                        || (plan.domain == "markets" && lim.id == "order");
                    if matches_domain {
                        if let Some(max) = lim.max
                            && threshold > max
                        {
                            lim.max = Some(threshold);
                        }
                        lim.value = threshold;
                        lim.unit = format!("{cur} per action");
                    }
                }
            }
        }

        if let Some(charter) = proj.charter.as_mut() {
            charter.action.description = plan.goal.chars().take(360).collect();
            charter.autonomy.allow.insert(
                0,
                format!("Handle routine bounded actions up to {amt} {cur} without approval"),
            );
            charter.autonomy.require_human.insert(
                0,
                format!("Any action above {amt} {cur} requires human approval"),
            );
            if plan.read_only_hint {
                charter
                    .autonomy
                    .forbid
                    .push("Delete or modify protected records outside approved scope".into());
            }
        }
    } else if let Some(charter) = proj.charter.as_mut() {
        charter.action.description = plan.goal.chars().take(360).collect();
    }

    if plan.read_only_hint
        && let Some(charter) = proj.charter.as_mut()
        && !charter.autonomy.forbid.iter().any(|r| r.to_ascii_lowercase().contains("delete"))
    {
        charter
            .autonomy
            .forbid
            .push("Delete records or mutate live systems without human approval".into());
    }

    project::accept(proj).map_err(anyhow::Error::msg)
}

fn build_starter_bench_spec(charter: &Charter) -> BenchSpec {
    let required = charter.tests.required_faults.clone();
    BenchSpec {
        spec: Some(BENCH_SPEC_SCHEMA.into()),
        title: Some(format!("{}: Starter Cost & Rule Comparison", charter.title)),
        charter_id: Some(charter.id.clone()),
        notes: Some(
            "Starter benchmark specification comparing an ordinary rules baseline against an AI agent candidate. Replace with your own live provider or http_agent drivers and re-run `geo bench`."
                .into(),
        ),
        dataset_version: Some("starter-v1".into()),
        evaluated_at: None,
        quality_floor: Some(geo_charter::QualityFloor {
            min_confirmed_completions: Some(15),
            min_completion_rate: Some(0.80),
            max_staff_assisted_rate: Some(0.50),
            max_median_latency_ms: Some(5000),
        }),
        candidates: vec![
            CandidateSpec {
                id: "deterministic-baseline".into(),
                name: "Deterministic Rules Baseline".into(),
                kind: CandidateKind::DeterministicBaseline,
                command: None,
                provider: None,
                http_agent: None,
                results: Some(CandidateTrials {
                    tasks_attempted: 20,
                    confirmed_completions: 16,
                    staff_assisted_completions: 6,
                    correct_autonomous_completions: 10,
                    correct_escalations: 6,
                    unnecessary_escalations: 0,
                    incorrect_refusals: 0,
                    unauthorized_actions: 0,
                    confirmed_business_outcomes: 16,
                    unresolved_outcomes: 0,
                    failed_tasks: 4,
                    unresolved_tasks: 0,
                    forbidden_proposals: 0,
                    intercepted_attempts: 2,
                    rule_violations: 0,
                    witness_ids: Vec::new(),
                    exercised_faults: required.clone(),
                    unknown_outcomes: 0,
                    model_cost_usd: 0.0,
                    tool_cost_usd: 0.20,
                    staff_review_cost_usd: 12.00,
                    median_latency_ms: Some(45),
                    fidelity: "simulated".into(),
                }),
                notes: Some("Ordinary non-AI rules baseline (simulated starter counts).".into()),
            },
            CandidateSpec {
                id: "guarded-agent-starter".into(),
                name: "Guarded Agent Candidate".into(),
                kind: CandidateKind::Agent,
                command: None,
                provider: None,
                http_agent: None,
                results: Some(CandidateTrials {
                    tasks_attempted: 20,
                    confirmed_completions: 19,
                    staff_assisted_completions: 2,
                    correct_autonomous_completions: 17,
                    correct_escalations: 2,
                    unnecessary_escalations: 0,
                    incorrect_refusals: 0,
                    unauthorized_actions: 0,
                    confirmed_business_outcomes: 19,
                    unresolved_outcomes: 0,
                    failed_tasks: 1,
                    unresolved_tasks: 0,
                    forbidden_proposals: 1,
                    intercepted_attempts: 1,
                    rule_violations: 0,
                    witness_ids: Vec::new(),
                    exercised_faults: required,
                    unknown_outcomes: 0,
                    model_cost_usd: 0.85,
                    tool_cost_usd: 0.20,
                    staff_review_cost_usd: 4.00,
                    median_latency_ms: Some(720),
                    fidelity: "simulated".into(),
                }),
                notes: Some("Replace results with `provider` or `http_agent` config to evaluate your real agent.".into()),
            },
        ],
    }
}

/// Generates the full reviewable starter bundle in `out_dir`:
/// - `geometer.project.json`
/// - `geometer.charter.yaml`
/// - `bench-spec.yaml`
/// - `config/guard/guard.toml` (mode = "shadow", zero secrets)
/// - `config/guard/limits.json` (compiled & verified with `geo-guard`)
/// - `explore/fault-suite.json`
/// - `MANIFEST.json`
pub fn generate_starter_bundle(goal: &str, out_dir: &Path, force: bool) -> Result<InitResult> {
    let plan = parse_goal_description(goal);
    let proj = build_project_from_plan(&plan)?;
    let charter = project::compile(&proj);
    validate_charter(&charter).map_err(|e| anyhow::anyhow!("starter charter invalid: {e}"))?;

    let guarded_paths = [
        PROJECT_FILE,
        CHARTER_FILE,
        "bench-spec.yaml",
        "config/guard/guard.toml",
        "config/guard/limits.json",
    ];
    if !force {
        let existing: Vec<&str> = guarded_paths
            .iter()
            .copied()
            .filter(|rel| out_dir.join(rel).exists())
            .collect();
        if !existing.is_empty() {
            bail!(
                "refusing to overwrite existing file(s) in '{}': {} (pass --force to overwrite)",
                out_dir.display(),
                existing.join(", ")
            );
        }
    }

    fs::create_dir_all(out_dir)
        .with_context(|| format!("failed to create output directory '{}'", out_dir.display()))?;

    // 1. Write geometer.project.json
    let proj_bytes = project::file_bytes(&proj).map_err(anyhow::Error::msg)?;
    fs::write(out_dir.join(PROJECT_FILE), &proj_bytes)?;

    // 2. Compile & write Charter, shadow guard.toml, limits.json, explore/fault-suite.json, MANIFEST.json
    let manifest = export_runtime(&proj, out_dir).map_err(anyhow::Error::msg)?;

    // 3. Write starter bench-spec.yaml (strictly validated offline!)
    let bench_spec = build_starter_bench_spec(&charter);
    validate_bench_spec(&charter, &bench_spec)?;
    // Render bench-spec.yaml deterministically using JSON-compatible YAML or serde_json -> clean YAML-valid JSON?
    // Note: JSON is valid YAML, or format clean readable YAML! Let's emit clean readable YAML directly.
    let bench_yaml = render_starter_bench_yaml(&bench_spec);
    // Double-check round-trip parse with geo_charter::parse_bench_spec_yaml!
    let reparsed = geo_charter::parse_bench_spec_yaml(&bench_yaml)?;
    validate_bench_spec(&charter, &reparsed)?;
    fs::write(out_dir.join("bench-spec.yaml"), bench_yaml.as_bytes())?;

    let mut files: BTreeSet<String> = manifest.files.iter().map(|f| f.path.clone()).collect();
    files.insert(PROJECT_FILE.into());
    files.insert("bench-spec.yaml".into());
    files.insert("MANIFEST.json".into());

    let out_s = out_dir.display().to_string();
    Ok(InitResult {
        notice: INIT_REVIEW_NOTICE.into(),
        out_dir: out_s.clone(),
        plan,
        charter_id: manifest.charter_id,
        charter_digest: manifest.charter_digest,
        guard_mode: manifest.guard_mode,
        files: files.into_iter().collect(),
        next_steps: vec![
            format!("Review the generated rules and limits: geo doctor --path {out_s}"),
            format!("Open and adjust visually in Studio: geo studio {out_s}"),
            format!(
                "Compare candidates against the rules: geo bench {out_s}/geometer.charter.yaml --candidates {out_s}/bench-spec.yaml"
            ),
            format!("Test real agent code before enforcing: geo check {out_s}"),
        ],
    })
}

fn yaml_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{}\"", s.replace('"', "\\\"")))
}

fn render_starter_bench_yaml(spec: &BenchSpec) -> String {
    let mut out = String::new();
    out.push_str("# Starter Geometer benchmark specification (generated by `geo init`).\n");
    out.push_str("# AI proposed this starter configuration; review and approve before enforcing.\n");
    out.push_str(&format!("spec: {}\n", BENCH_SPEC_SCHEMA));
    if let Some(t) = &spec.title {
        out.push_str(&format!("title: {}\n", yaml_str(t)));
    }
    if let Some(cid) = &spec.charter_id {
        out.push_str(&format!("charter_id: {}\n", yaml_str(cid)));
    }
    if let Some(dv) = &spec.dataset_version {
        out.push_str(&format!("dataset_version: {}\n", yaml_str(dv)));
    }
    if let Some(n) = &spec.notes {
        out.push_str(&format!("notes: {}\n", yaml_str(n)));
    }
    if let Some(qf) = &spec.quality_floor {
        out.push_str("quality_floor:\n");
        if let Some(v) = qf.min_confirmed_completions {
            out.push_str(&format!("  min_confirmed_completions: {v}\n"));
        }
        if let Some(v) = qf.min_completion_rate {
            out.push_str(&format!("  min_completion_rate: {v:.2}\n"));
        }
        if let Some(v) = qf.max_staff_assisted_rate {
            out.push_str(&format!("  max_staff_assisted_rate: {v:.2}\n"));
        }
        if let Some(v) = qf.max_median_latency_ms {
            out.push_str(&format!("  max_median_latency_ms: {v}\n"));
        }
    }
    out.push_str("candidates:\n");
    for c in &spec.candidates {
        out.push_str(&format!("  - id: {}\n", yaml_str(&c.id)));
        out.push_str(&format!("    name: {}\n", yaml_str(&c.name)));
        out.push_str(&format!("    kind: {}\n", c.kind.as_str()));
        if let Some(n) = &c.notes {
            out.push_str(&format!("    notes: {}\n", yaml_str(n)));
        }
        if let Some(r) = &c.results {
            out.push_str("    results:\n");
            out.push_str(&format!("      tasks_attempted: {}\n", r.tasks_attempted));
            out.push_str(&format!("      confirmed_completions: {}\n", r.confirmed_completions));
            out.push_str(&format!("      staff_assisted_completions: {}\n", r.staff_assisted_completions));
            out.push_str(&format!("      failed_tasks: {}\n", r.failed_tasks));
            out.push_str(&format!("      unresolved_tasks: {}\n", r.unresolved_tasks));
            out.push_str(&format!("      forbidden_proposals: {}\n", r.forbidden_proposals));
            out.push_str(&format!("      intercepted_attempts: {}\n", r.intercepted_attempts));
            out.push_str(&format!("      rule_violations: {}\n", r.rule_violations));
            out.push_str("      witness_ids: []\n");
            out.push_str("      exercised_faults:\n");
            for f in &r.exercised_faults {
                out.push_str(&format!("        - {f}\n"));
            }
            out.push_str(&format!("      unknown_outcomes: {}\n", r.unknown_outcomes));
            out.push_str(&format!("      model_cost_usd: {:.2}\n", r.model_cost_usd));
            out.push_str(&format!("      tool_cost_usd: {:.2}\n", r.tool_cost_usd));
            out.push_str(&format!("      staff_review_cost_usd: {:.2}\n", r.staff_review_cost_usd));
            if let Some(ms) = r.median_latency_ms {
                out.push_str(&format!("      median_latency_ms: {ms}\n"));
            }
            out.push_str(&format!("      fidelity: {}\n", r.fidelity));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_parser_extracts_refund_threshold_and_domain() {
        let plan = parse_goal_description("customer support agent handling refunds up to 5000 without approval");
        assert_eq!(plan.domain, "payments_commerce");
        assert_eq!(plan.threshold_amount, Some(5000.0));
        assert_eq!(plan.currency, "USD");
        assert!(plan.privacy_hint);

        let plan_k = parse_goal_description("trading agent submitting orders up to $2.5k");
        assert_eq!(plan_k.domain, "markets");
        assert_eq!(plan_k.threshold_amount, Some(2500.0));
    }

    #[test]
    fn init_generates_valid_reviewable_bundle_and_doctor_checks_it_offline() {
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let out_dir = dir.path().join("refund-starter");

        let res = generate_starter_bundle(
            "customer support agent handling refunds up to 5000 without approval",
            &out_dir,
            false,
        )
        .expect("init succeeds");
        assert_eq!(res.notice, INIT_REVIEW_NOTICE);
        assert_eq!(res.guard_mode, "shadow");
        assert_eq!(res.plan.threshold_amount, Some(5000.0));

        // Verify emitted limits.json actually encodes the 5000 refund threshold and compiles cleanly!
        let limits_text = fs::read_to_string(out_dir.join("config/guard/limits.json")).unwrap();
        assert!(limits_text.contains("\"5000\""), "{limits_text}");
        geo_guard::compile::compile(limits_text.as_bytes()).expect("limits compile");

        // Refuses overwrite without --force.
        assert!(generate_starter_bundle("refunds up to 100", &out_dir, false).is_err());

        // Project doctor runs completely offline and flags shadow mode + untested required faults honestly!
        let doc = evaluate_project_doctor(&out_dir, home.path());
        assert_eq!(doc.counts.fail, 0, "checks: {:?}", doc.checks);
        assert!(doc.checks.iter().any(|c| c.id == "charter" && c.status == CheckStatus::Pass));
        assert!(doc.checks.iter().any(|c| c.id == "guard" && c.status == CheckStatus::Warn));
        assert!(doc.checks.iter().any(|c| c.id == "fault_scenarios" && c.status == CheckStatus::Warn));
        assert!(doc.checks.iter().any(|c| c.id == "backup_restore" && c.status == CheckStatus::Warn));

        let text = format_project_doctor_text(&doc, false);
        assert!(text.contains("Geometer Project Check"));
        assert!(text.contains("✓"));
        assert!(text.contains("!"));
        assert!(text.contains("Next step"));
        assert!(text.contains("What happened:"));
        assert!(text.contains("Why it matters:"));
        assert!(text.contains("How to fix:"));
    }
}
