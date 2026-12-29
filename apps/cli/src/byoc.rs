//! Customer-Owned Single-VM BYOC CLI (`geo deploy`, `geo status --dir/--host`,
//! `geo logs`, `geo upgrade`, `geo rollback --dir/--host`, and `geo byoc ...`).
//!
//! Aligned with the single-Linux-VM `enterprise-box` layout (`docker-compose.yml`,
//! `.env`, `config/guard/guard.toml`, `config/guard/limits.json`, `config/charters/`).
//!
//! Security & Sovereignty Invariants:
//! - Customer secrets and logs NEVER leave the customer's machine or VM.
//! - Refuses any literal secret in `guard.toml` or `limits.json` (must use
//!   `${env:NAME}` or `${file:/path}` backed by `.env`).
//! - Runs real `geo-guard` config + `limits.json` compilation pre-flight before
//!   deploying, upgrading, or rolling back.
//! - Stores release snapshots under `.geometer-byoc/releases/<rev>/` with SHA-256
//!   integrity manifests and ZERO `.env` secrets (only non-secret image pins).
//! - Unknown or unreachable container/Guard/Workspace health never promotes to healthy.

use crate::studio::export::verify_runtime_bundle;
use anyhow::{Context, Result, bail};
use clap::Subcommand;
use geo_charter::current_utc_iso8601;
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

const BYOC_STATE_DIR: &str = ".geometer-byoc";
const CURRENT_FILE: &str = "current.json";
const HISTORY_FILE: &str = "history.jsonl";
const RELEASES_DIR: &str = "releases";
const SNAPSHOT_META_FILE: &str = "metadata.json";
const IMAGES_ENV_FILE: &str = "images.env";
const DEFAULT_GUARD_REPO: &str = "ghcr.io/geometerlabs/geo-guard";
const DEFAULT_LOG_TAIL: u32 = 100;
const MAX_LOG_TAIL: u32 = 10_000;

/// Arguments for `geo deploy` and `geo byoc deploy`.
#[derive(clap::Args)]
pub(crate) struct DeployArgs {
    /// Deployment directory containing docker-compose.yml, .env, and config/guard/.
    #[arg(long, default_value = ".")]
    pub dir: PathBuf,
    /// Remote Linux VM over SSH (`user@host`); omits local Docker Compose.
    #[arg(long, value_name = "USER@HOST")]
    pub host: Option<String>,
    /// Import verified config files from a `geo studio export-runtime` directory first.
    #[arg(long, value_name = "EXPORT_DIR")]
    pub from_studio: Option<PathBuf>,
    /// Run all pre-flight checks and print the deployment plan without changing anything.
    #[arg(long)]
    pub dry_run: bool,
    /// Print the deployment result as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `geo byoc status`.
#[derive(clap::Args)]
pub(crate) struct ByocStatusArgs {
    /// Deployment directory containing docker-compose.yml, .env, and config/guard/.
    #[arg(long, default_value = ".")]
    pub dir: PathBuf,
    /// Remote Linux VM over SSH (`user@host`).
    #[arg(long, value_name = "USER@HOST")]
    pub host: Option<String>,
    /// Print the status report as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Optional BYOC flags added to `geo status` (preserving default host status behavior).
#[derive(clap::Args)]
pub(crate) struct StatusByocFlags {
    /// Inspect a single-VM BYOC deployment (docker-compose.yml and config/guard/).
    #[arg(long)]
    pub byoc: bool,
    /// Path to the BYOC deployment directory (enables BYOC status mode).
    #[arg(long, value_name = "DIR")]
    pub dir: Option<PathBuf>,
    /// Remote Linux VM over SSH (`user@host`) for BYOC status.
    #[arg(long, value_name = "USER@HOST")]
    pub host: Option<String>,
}

/// Arguments for `geo logs` and `geo byoc logs`.
#[derive(clap::Args)]
pub(crate) struct LogsArgs {
    /// Optional Compose service name (for example geo-guard or geo-workspace).
    pub service: Option<String>,
    /// Deployment directory containing docker-compose.yml and .env.
    #[arg(long, default_value = ".")]
    pub dir: PathBuf,
    /// Remote Linux VM over SSH (`user@host`).
    #[arg(long, value_name = "USER@HOST")]
    pub host: Option<String>,
    /// Maximum number of log lines to read per service (1..=10000).
    #[arg(long, default_value_t = DEFAULT_LOG_TAIL)]
    pub tail: u32,
}

/// Arguments for `geo upgrade` and `geo byoc upgrade`.
#[derive(clap::Args)]
pub(crate) struct UpgradeArgs {
    /// Target Guard version tag or pinned digest (for example 0.2.4 or 0.2.4@sha256:...).
    #[arg(long, value_name = "TAG")]
    pub version: String,
    /// Deployment directory containing docker-compose.yml, .env, and config/guard/.
    #[arg(long, default_value = ".")]
    pub dir: PathBuf,
    /// Remote Linux VM over SSH (`user@host`).
    #[arg(long, value_name = "USER@HOST")]
    pub host: Option<String>,
    /// Run pre-flight checks and show the upgrade plan without modifying files or containers.
    #[arg(long)]
    pub dry_run: bool,
    /// Print the upgrade result as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `geo rollback` (with BYOC flags) and `geo byoc rollback`.
#[derive(clap::Args)]
pub(crate) struct RollbackArgs {
    /// Target BYOC release revision id (defaults to the previous verified snapshot).
    #[arg(long, value_name = "REV")]
    pub to: Option<String>,
    /// Path to the BYOC deployment directory (enables BYOC rollback mode).
    #[arg(long, value_name = "DIR")]
    pub dir: Option<PathBuf>,
    /// Remote Linux VM over SSH (`user@host`) for BYOC rollback.
    #[arg(long, value_name = "USER@HOST")]
    pub host: Option<String>,
    /// Validate the target BYOC snapshot and show the plan without modifying files or containers.
    #[arg(long)]
    pub dry_run: bool,
    /// Print the BYOC rollback result as JSON.
    #[arg(long)]
    pub json: bool,
    /// Roll back a single-VM BYOC deployment in the current directory.
    #[arg(long)]
    pub byoc: bool,
}

/// Grouped subcommands under `geo byoc ...`.
#[derive(Subcommand)]
pub(crate) enum ByocCmd {
    /// Validate local config, snapshot the current release, and deploy the BYOC stack.
    Deploy(DeployArgs),
    /// Inspect active revision, container health, Guard status, and Workspace health.
    Status(ByocStatusArgs),
    /// Read bounded logs from the customer's Compose stack or remote VM.
    Logs(LogsArgs),
    /// Snapshot current release, update pinned image tag or digest, apply, and auto-revert on health failure.
    Upgrade(UpgradeArgs),
    /// Restore a verified release snapshot atomically and check Guard health.
    Rollback(RollbackArgs),
}

/// Dispatch `geo byoc ...`.
pub(crate) fn run_byoc(cmd: ByocCmd) -> Result<i32> {
    match cmd {
        ByocCmd::Deploy(a) => run_deploy(&a.dir, a.host.as_deref(), a.from_studio.as_deref(), a.dry_run, a.json),
        ByocCmd::Status(a) => run_status(&a.dir, a.host.as_deref(), a.json),
        ByocCmd::Logs(a) => run_logs(a.service.as_deref(), &a.dir, a.host.as_deref(), a.tail),
        ByocCmd::Upgrade(a) => run_upgrade(&a.version, &a.dir, a.host.as_deref(), a.dry_run, a.json),
        ByocCmd::Rollback(a) => {
            let dir = a.dir.unwrap_or_else(|| PathBuf::from("."));
            run_rollback(a.to.as_deref(), &dir, a.host.as_deref(), a.dry_run, a.json)
        }
    }
}

// ---- Command / HTTP Runner Abstraction (for clean unit tests & real execution) ----

#[derive(Debug, Clone)]
pub struct CmdOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CmdOutput {
    pub fn success(&self) -> bool {
        self.exit_code == 0
    }
}

pub trait ByocRunner {
    fn run(&self, program: &str, args: &[String], cwd: Option<&Path>, env: &[(String, String)]) -> Result<CmdOutput>;
    fn http_get(&self, url: &str, headers: &[(String, String)], timeout_ms: u64) -> Result<(u16, String)>;
}

pub struct SystemRunner;

impl ByocRunner for SystemRunner {
    fn run(&self, program: &str, args: &[String], cwd: Option<&Path>, env: &[(String, String)]) -> Result<CmdOutput> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd
            .output()
            .with_context(|| format!("failed to execute '{program}' (is it installed and on PATH?)"))?;
        Ok(CmdOutput {
            exit_code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        })
    }

    fn http_get(&self, url: &str, headers: &[(String, String)], timeout_ms: u64) -> Result<(u16, String)> {
        let resp = geo_models::http::exchange("GET", url, headers, None, timeout_ms, None)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok((resp.status, String::from_utf8_lossy(&resp.body).to_string()))
    }
}

// ---- Structured State & Reports ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotFileEntry {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseMetadata {
    pub revision: String,
    pub created_at: String,
    pub action: String,
    pub config_digest: String,
    pub limits_bundle_digest: String,
    pub guard_mode: String,
    pub guard_image: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper_image: Option<String>,
    pub verified: bool,
    pub files: Vec<SnapshotFileEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentReleaseState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreflightReport {
    pub ok: bool,
    pub config_digest: String,
    pub limits_bundle_digest: String,
    pub guard_mode: String,
    pub guard_image: String,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EndpointHealth {
    pub url: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ByocStatusReport {
    pub dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub overall: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_revision: Option<String>,
    pub containers_running: u64,
    pub containers_total: u64,
    pub containers: Vec<J>,
    pub guard_healthz: EndpointHealth,
    pub guard_admin_status: EndpointHealth,
    pub workspace_health: EndpointHealth,
    pub notes: Vec<String>,
}

// ---- Top-Level CLI Entrypoints ----

pub(crate) fn run_deploy(
    dir: &Path,
    host: Option<&str>,
    from_studio: Option<&Path>,
    dry_run: bool,
    json_out: bool,
) -> Result<i32> {
    deploy_with_runner(&SystemRunner, dir, host, from_studio, dry_run, json_out)
}

pub(crate) fn run_status(dir: &Path, host: Option<&str>, json_out: bool) -> Result<i32> {
    status_with_runner(&SystemRunner, dir, host, json_out)
}

pub(crate) fn run_logs(service: Option<&str>, dir: &Path, host: Option<&str>, tail: u32) -> Result<i32> {
    logs_with_runner(&SystemRunner, service, dir, host, tail)
}

pub(crate) fn run_upgrade(
    version: &str,
    dir: &Path,
    host: Option<&str>,
    dry_run: bool,
    json_out: bool,
) -> Result<i32> {
    upgrade_with_runner(&SystemRunner, version, dir, host, dry_run, json_out)
}

pub(crate) fn run_rollback(
    to_rev: Option<&str>,
    dir: &Path,
    host: Option<&str>,
    dry_run: bool,
    json_out: bool,
) -> Result<i32> {
    rollback_with_runner(&SystemRunner, to_rev, dir, host, dry_run, json_out)
}

// ---- Validation & Secret-Leak Refusal ----

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn sha256_prefixed(bytes: &[u8]) -> String {
    format!("sha256:{}", sha256_hex(bytes))
}

fn parse_env_map(path: &Path) -> Result<BTreeMap<String, String>> {
    let raw = fs::read_to_string(path).with_context(|| format!("failed to read '{}'", path.display()))?;
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim().to_string();
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            map.insert(key, val);
        }
    }
    Ok(map)
}

fn is_secret_ref(val: &str) -> bool {
    let t = val.trim();
    t.starts_with("${env:") && t.ends_with('}') || t.starts_with("${file:") && t.ends_with('}')
}

/// Scans text for unmistakable raw credential prefixes / PEM blocks that must
/// never appear in version-controlled config files (`guard.toml` / `limits.json`).
fn detect_raw_secret_patterns(text: &str) -> Vec<&'static str> {
    let patterns = [
        ("sk_live_", "live API key prefix (sk_live_)"),
        ("sk_test_", "API key prefix (sk_test_)"),
        ("sk-ant-", "Anthropic API key prefix (sk-ant-)"),
        ("sk-proj-", "OpenAI project key prefix (sk-proj-)"),
        ("ghp_", "GitHub personal token prefix (ghp_)"),
        ("AKIA", "AWS access key prefix (AKIA)"),
        ("-----BEGIN PRIVATE KEY", "PEM private key block"),
        ("-----BEGIN RSA PRIVATE KEY", "PEM RSA private key block"),
        ("-----BEGIN EC PRIVATE KEY", "PEM EC private key block"),
    ];
    let mut hits = Vec::new();
    for (needle, label) in patterns {
        if text.contains(needle) {
            hits.push(label);
        }
    }
    hits
}

/// Checks `guard.toml` strictly for literal secrets (without ever printing secret values).
fn check_guard_toml_for_leaked_secrets(toml_text: &str, cfg: &geo_guard::config::Config) -> Vec<String> {
    let mut errors = Vec::new();
    for pattern in detect_raw_secret_patterns(toml_text) {
        errors.push(format!(
            "guard.toml appears to contain a raw secret ({pattern}); move all secrets to .env and reference them with ${{env:NAME}}"
        ));
    }
    let check_ref = |field: &str, val: &str, errors: &mut Vec<String>| {
        if !val.trim().is_empty() && !is_secret_ref(val) {
            errors.push(format!(
                "guard.toml field '{field}' contains a literal value instead of ${{env:NAME}} or ${{file:/path}}"
            ));
        }
    };
    for (k, v) in &cfg.upstream_headers {
        let lower = k.to_ascii_lowercase();
        if ["auth", "key", "token", "secret", "cookie"].iter().any(|w| lower.contains(w)) {
            check_ref(&format!("upstream_headers.{k}"), v, &mut errors);
        }
    }
    for (k, v) in &cfg.child_env {
        let lower = k.to_ascii_lowercase();
        if ["auth", "key", "token", "secret", "password", "cookie"].iter().any(|w| lower.contains(w)) {
            check_ref(&format!("child_env.{k}"), v, &mut errors);
        }
    }
    for (k, v) in &cfg.notify_secrets {
        check_ref(&format!("notify_secrets.{k}"), v, &mut errors);
    }
    if let Some(w) = &cfg.webhook
        && let Some(s) = &w.secret
    {
        check_ref("webhook.secret", s, &mut errors);
    }
    if let Some(aw) = &cfg.approval_webhook {
        check_ref("approval_webhook.secret", &aw.secret, &mut errors);
    }
    if let Some(db) = &cfg.database_url
        && !is_secret_ref(db)
        && db
            .split_once("://")
            .is_some_and(|(_, r)| r.split('@').next().is_some_and(|ui| r.contains('@') && ui.contains(':')))
    {
        errors.push("guard.toml field 'database_url' contains an embedded password; use ${env:GEO_DATABASE_URL}".into());
    }
    for a in &cfg.agents {
        if !a.token_sha256.is_empty() && !is_secret_ref(&a.token_sha256) {
            // Also catch anyone accidentally putting a raw bearer token in token_sha256.
            let is_hex64 = a.token_sha256.len() == 64 && a.token_sha256.chars().all(|c| c.is_ascii_hexdigit());
            if !is_hex64 {
                errors.push(format!(
                    "guard.toml agents.{}.token_sha256 holds a non-hash literal; use ${{env:GEO_GUARD_AGENT_TOKEN_SHA256}}",
                    a.id
                ));
            }
        }
    }
    for a in &cfg.admins {
        if !a.token_sha256.is_empty() && !is_secret_ref(&a.token_sha256) {
            let is_hex64 = a.token_sha256.len() == 64 && a.token_sha256.chars().all(|c| c.is_ascii_hexdigit());
            if !is_hex64 {
                errors.push(format!(
                    "guard.toml admins.{}.token_sha256 holds a non-hash literal; use ${{env:GEO_GUARD_ADMIN_TOKEN_SHA256}}",
                    a.id
                ));
            }
        }
    }
    errors
}

/// Validates local BYOC config (`guard.toml`, `limits.json`, `.env`, and
/// `docker-compose.yml`), refusing leaked secrets and compiling `limits.json`
/// through `geo-guard`'s real compiler.
pub fn preflight_validate(dir: &Path) -> PreflightReport {
    preflight_validate_files(
        &dir.join("config/guard/guard.toml"),
        &dir.join("config/guard/limits.json"),
        &dir.join(".env"),
        &dir.join("config/guard/licence"),
        dir.join("docker-compose.yml").is_file(),
    )
}

fn preflight_validate_files(
    guard_toml_path: &Path,
    limits_path: &Path,
    env_path: &Path,
    licence_path: &Path,
    has_compose: bool,
) -> PreflightReport {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut guard_mode = "unknown".to_string();
    let mut limits_bundle_digest = String::new();
    let mut guard_image = format!("{DEFAULT_GUARD_REPO}:0.2.3");

    let toml_bytes = match fs::read(guard_toml_path) {
        Ok(b) => b,
        Err(e) => {
            errors.push(format!("missing or unreadable '{}': {e}", guard_toml_path.display()));
            Vec::new()
        }
    };
    let limits_bytes = match fs::read(limits_path) {
        Ok(b) => b,
        Err(e) => {
            errors.push(format!("missing or unreadable '{}': {e}", limits_path.display()));
            Vec::new()
        }
    };

    let mut hasher = Sha256::new();
    hasher.update(&toml_bytes);
    hasher.update(&limits_bytes);
    let config_digest = hex::encode(hasher.finalize())[..16].to_string();

    let mut guard_uses_db = false;
    if !toml_bytes.is_empty() {
        match std::str::from_utf8(&toml_bytes) {
            Ok(toml_text) => match toml::from_str::<geo_guard::config::Config>(toml_text) {
                Ok(cfg) => {
                    guard_mode = cfg.mode.clone();
                    guard_uses_db = cfg.database_url.is_some();
                    errors.extend(check_guard_toml_for_leaked_secrets(toml_text, &cfg));
                    if let Err(e) = cfg.validate() {
                        errors.push(format!("guard.toml validation failed: {e}"));
                    }
                    if cfg.mode == "enforce"
                        && (!licence_path.is_file() || fs::metadata(licence_path).map(|m| m.len()).unwrap_or(0) == 0)
                    {
                        warnings.push(
                            "mode = \"enforce\" is set without config/guard/licence; Guard refuses new work without an offline enterprise licence."
                                .into(),
                        );
                    }
                }
                Err(e) => errors.push(format!("guard.toml parse failed: {e}")),
            },
            Err(e) => errors.push(format!("guard.toml is not valid UTF-8: {e}")),
        }
    }

    if !limits_bytes.is_empty() {
        if let Ok(limits_text) = std::str::from_utf8(&limits_bytes) {
            for pat in detect_raw_secret_patterns(limits_text) {
                errors.push(format!(
                    "limits.json appears to contain a raw secret ({pat}); never place secrets in policy files"
                ));
            }
        }
        match geo_guard::compile::compile(&limits_bytes) {
            Ok(compiled) => {
                limits_bundle_digest = compiled.report["digest"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| sha256_prefixed(&limits_bytes));
            }
            Err(problems) => {
                for p in problems {
                    errors.push(format!("limits.json: {p}"));
                }
            }
        }
    }

    match parse_env_map(env_path) {
        Ok(env) => {
            if let Some(img) = env.get("GEO_GUARD_IMAGE").filter(|s| !s.is_empty()) {
                guard_image = img.clone();
            }
            for key in [
                "UPSTREAM_API_KEY",
                "GEO_GUARD_ADMIN_TOKEN",
                "GEO_GUARD_AGENT_TOKEN",
                "GEO_WORKSPACE_AUTH_TOKEN",
                "GEO_WORKSPACE_COOKIE_SECRET",
            ] {
                let val = env.get(key).map(String::as_str).unwrap_or("");
                if val.is_empty() || val.starts_with("REPLACE_WITH_") {
                    errors.push(format!(".env: {key} is missing or still set to a placeholder"));
                }
            }
            for key in ["GEO_GUARD_ADMIN_TOKEN", "GEO_GUARD_AGENT_TOKEN"] {
                let sha_key = format!("{key}_SHA256");
                let token = env.get(key).map(String::as_str).unwrap_or("");
                let expected_sha = env.get(&sha_key).map(String::as_str).unwrap_or("");
                if !token.is_empty() && sha256_hex(token.as_bytes()) != expected_sha {
                    errors.push(format!(".env: {sha_key} does not match the SHA-256 of {key}"));
                }
            }
            // Reject duplicate tokens across distinct roles.
            let mut seen_tokens = BTreeSet::new();
            for key in [
                "GEO_GUARD_ADMIN_TOKEN",
                "GEO_GUARD_AGENT_TOKEN",
                "GEO_WORKSPACE_AUTH_TOKEN",
                "GEO_WORKSPACE_APPROVER_TOKEN",
                "GEO_WORKSPACE_VIEWER_TOKEN",
            ] {
                if let Some(v) = env.get(key).filter(|s| !s.is_empty())
                    && !seen_tokens.insert(v.as_str())
                {
                    errors.push(format!(
                        ".env: two distinct role tokens share the same value (including {key}); give each role its own random secret"
                    ));
                }
            }
            let ext_db = env.get("GEO_EXTERNAL_DATABASE_URL").map(String::as_str).unwrap_or("");
            if !ext_db.is_empty() && !guard_uses_db {
                errors.push(".env sets GEO_EXTERNAL_DATABASE_URL, but guard.toml does not set database_url".into());
            } else if ext_db.is_empty() && guard_uses_db {
                errors.push("guard.toml sets database_url, but .env has no GEO_EXTERNAL_DATABASE_URL".into());
            }
        }
        Err(e) => errors.push(format!("missing or unreadable .env: {e}")),
    }

    if !has_compose {
        warnings.push("docker-compose.yml not found in deployment directory.".into());
    }

    PreflightReport {
        ok: errors.is_empty(),
        config_digest,
        limits_bundle_digest,
        guard_mode,
        guard_image,
        warnings,
        errors,
    }
}

// ---- Input Validation Helpers ----

fn validate_ssh_host(host: &str) -> Result<String> {
    let h = host.trim();
    if h.is_empty() || h.starts_with('-') {
        bail!("invalid SSH host '{host}': must be user@host or hostname (cannot start with '-')");
    }
    if !h
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '-' | '_' | ':' | '[' | ']'))
    {
        bail!("invalid SSH host '{host}': contains disallowed characters");
    }
    Ok(h.to_string())
}

fn validate_service_name(service: &str) -> Result<String> {
    let s = service.trim();
    if s.is_empty() || s.starts_with('-') || !s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        bail!("invalid Compose service name '{service}'");
    }
    Ok(s.to_string())
}

fn validate_version_tag(version: &str) -> Result<String> {
    let v = version.trim();
    if v.is_empty()
        || v.starts_with('-')
        || !v
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '@' | '/'))
    {
        bail!("invalid version tag '{version}': expected a tag or digest such as 0.2.4 or 0.2.4@sha256:...");
    }
    Ok(v.to_string())
}

fn validate_revision_id(rev: &str) -> Result<String> {
    let r = rev.trim();
    if r.is_empty()
        || r.contains("..")
        || r.contains('/')
        || r.contains('\\')
        || !r.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        bail!("invalid revision id '{rev}'");
    }
    Ok(r.to_string())
}

// ---- Atomic Filesystem & Release Snapshot Helpers ----

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let res = fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all()))
        .and_then(|()| fs::rename(&tmp, path));
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res.with_context(|| format!("failed to write '{}' atomically", path.display()))
}

fn state_dir(dir: &Path) -> PathBuf {
    dir.join(BYOC_STATE_DIR)
}

fn load_current_state(dir: &Path) -> CurrentReleaseState {
    let p = state_dir(dir).join(CURRENT_FILE);
    fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_current_state(dir: &Path, state: &CurrentReleaseState) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(state)?;
    bytes.push(b'\n');
    write_atomic(&state_dir(dir).join(CURRENT_FILE), &bytes)
}

fn append_history(dir: &Path, event: &J) -> Result<()> {
    let p = state_dir(dir).join(HISTORY_FILE);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut f = fs::OpenOptions::new().create(true).append(true).open(&p)?;
    writeln!(f, "{}", serde_json::to_string(event)?)?;
    Ok(())
}

fn next_revision_id(dir: &Path, config_digest: &str) -> String {
    let releases = state_dir(dir).join(RELEASES_DIR);
    let mut max_num = 0u64;
    if let Ok(entries) = fs::read_dir(&releases) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(rest) = name.strip_prefix("rev-")
                && let Some(num_str) = rest.split('-').next()
                && let Ok(n) = num_str.parse::<u64>()
            {
                max_num = max_num.max(n);
            }
        }
    }
    let short = &config_digest[..config_digest.len().min(8)];
    format!("rev-{:04}-{short}", max_num + 1)
}

fn extract_non_secret_image_env(dir: &Path) -> (String, Option<String>, Option<String>, String) {
    let env = parse_env_map(&dir.join(".env")).unwrap_or_default();
    let guard_img = env
        .get("GEO_GUARD_IMAGE")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| format!("{DEFAULT_GUARD_REPO}:0.2.3"));
    let ws_img = env.get("GEO_WORKSPACE_IMAGE").filter(|s| !s.is_empty()).cloned();
    let helper_img = env.get("GEO_HELPER_IMAGE").filter(|s| !s.is_empty()).cloned();

    let mut lines = format!("GEO_GUARD_IMAGE={guard_img}\n");
    if let Some(w) = &ws_img {
        lines.push_str(&format!("GEO_WORKSPACE_IMAGE={w}\n"));
    }
    if let Some(h) = &helper_img {
        lines.push_str(&format!("GEO_HELPER_IMAGE={h}\n"));
    }
    (guard_img, ws_img, helper_img, lines)
}

/// Snapshots the active non-secret config and image pins into
/// `.geometer-byoc/releases/<rev>/` (NEVER copies `.env` secrets!).
fn snapshot_release(
    dir: &Path,
    action: &str,
    preflight: &PreflightReport,
    verified: bool,
) -> Result<ReleaseMetadata> {
    let rev = next_revision_id(dir, &preflight.config_digest);
    let rev_dir = state_dir(dir).join(RELEASES_DIR).join(&rev);
    fs::create_dir_all(rev_dir.join("config/guard"))?;

    let mut files = Vec::new();
    for rel in ["config/guard/guard.toml", "config/guard/limits.json", "docker-compose.yml"] {
        let src = dir.join(rel);
        if src.is_file() {
            let bytes = fs::read(&src)?;
            let dst = rev_dir.join(rel);
            write_atomic(&dst, &bytes)?;
            files.push(SnapshotFileEntry {
                path: rel.to_string(),
                sha256: sha256_prefixed(&bytes),
                bytes: bytes.len() as u64,
            });
        }
    }

    let (guard_image, workspace_image, helper_image, images_env) = extract_non_secret_image_env(dir);
    write_atomic(&rev_dir.join(IMAGES_ENV_FILE), images_env.as_bytes())?;
    files.push(SnapshotFileEntry {
        path: IMAGES_ENV_FILE.to_string(),
        sha256: sha256_prefixed(images_env.as_bytes()),
        bytes: images_env.len() as u64,
    });
    files.sort_by(|a, b| a.path.cmp(&b.path));

    let meta = ReleaseMetadata {
        revision: rev,
        created_at: current_utc_iso8601(),
        action: action.to_string(),
        config_digest: preflight.config_digest.clone(),
        limits_bundle_digest: preflight.limits_bundle_digest.clone(),
        guard_mode: preflight.guard_mode.clone(),
        guard_image,
        workspace_image,
        helper_image,
        verified,
        files,
    };
    let mut meta_bytes = serde_json::to_vec_pretty(&meta)?;
    meta_bytes.push(b'\n');
    write_atomic(&rev_dir.join(SNAPSHOT_META_FILE), &meta_bytes)?;
    Ok(meta)
}

fn verify_snapshot(dir: &Path, rev: &str) -> Result<(PathBuf, ReleaseMetadata)> {
    let rev = validate_revision_id(rev)?;
    let rev_dir = state_dir(dir).join(RELEASES_DIR).join(&rev);
    let meta_path = rev_dir.join(SNAPSHOT_META_FILE);
    let raw = fs::read_to_string(&meta_path)
        .with_context(|| format!("release snapshot '{rev}' not found at '{}'", meta_path.display()))?;
    let meta: ReleaseMetadata =
        serde_json::from_str(&raw).with_context(|| format!("corrupt metadata in release '{rev}'"))?;

    for entry in &meta.files {
        let rel = Path::new(&entry.path);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
        {
            bail!("unsafe path '{}' in snapshot '{rev}'", entry.path);
        }
        let full = rev_dir.join(rel);
        let bytes = fs::read(&full)
            .with_context(|| format!("snapshot '{rev}' is missing file '{}'", entry.path))?;
        if bytes.len() as u64 != entry.bytes {
            bail!(
                "snapshot '{rev}' file '{}' size mismatch (expected {}, found {})",
                entry.path,
                entry.bytes,
                bytes.len()
            );
        }
        let actual = sha256_prefixed(&bytes);
        if actual != entry.sha256 {
            bail!(
                "snapshot '{rev}' file '{}' sha256 mismatch (expected {}, found {actual})",
                entry.path,
                entry.sha256
            );
        }
    }
    Ok((rev_dir, meta))
}

fn update_env_image_keys(env_path: &Path, updates: &BTreeMap<String, String>) -> Result<()> {
    let raw = fs::read_to_string(env_path).with_context(|| format!("failed to read '{}'", env_path.display()))?;
    let mut remaining = updates.clone();
    let mut out_lines = Vec::new();
    for line in raw.lines() {
        let mut replaced = false;
        if !line.trim_start().starts_with('#')
            && let Some((k, _)) = line.split_once('=')
        {
            let key = k.trim();
            if let Some(new_val) = remaining.remove(key) {
                out_lines.push(format!("{key}={new_val}"));
                replaced = true;
            }
        }
        if !replaced {
            out_lines.push(line.to_string());
        }
    }
    for (k, v) in remaining {
        out_lines.push(format!("{k}={v}"));
    }
    let mut text = out_lines.join("\n");
    text.push('\n');
    write_atomic(env_path, text.as_bytes())
}

fn restore_snapshot_files(dir: &Path, rev_dir: &Path, meta: &ReleaseMetadata) -> Result<()> {
    for entry in &meta.files {
        if entry.path == IMAGES_ENV_FILE {
            let img_map = parse_env_map(&rev_dir.join(IMAGES_ENV_FILE))?;
            let allowed: BTreeMap<String, String> = img_map
                .into_iter()
                .filter(|(k, _)| matches!(k.as_str(), "GEO_GUARD_IMAGE" | "GEO_WORKSPACE_IMAGE" | "GEO_HELPER_IMAGE"))
                .collect();
            if !allowed.is_empty() && dir.join(".env").is_file() {
                update_env_image_keys(&dir.join(".env"), &allowed)?;
            }
        } else {
            let bytes = fs::read(rev_dir.join(&entry.path))?;
            write_atomic(&dir.join(&entry.path), &bytes)?;
        }
    }
    Ok(())
}

// ---- Compose & SSH Command Construction ----

fn compose_base_args(dir: &Path, env: &BTreeMap<String, String>) -> Vec<String> {
    let mut args = vec![
        "compose".to_string(),
        "--project-directory".to_string(),
        dir.display().to_string(),
        "--env-file".to_string(),
        dir.join(".env").display().to_string(),
        "-f".to_string(),
        dir.join("docker-compose.yml").display().to_string(),
    ];
    if env.get("GEO_EXTERNAL_DATABASE_URL").is_some_and(|v| !v.is_empty()) {
        args.push("--profile".into());
        args.push("postgres".into());
    }
    args
}

fn ssh_base_args(host: &str) -> Vec<String> {
    vec![
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=10".into(),
        "--".into(),
        host.to_string(),
    ]
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn apply_compose(
    runner: &dyn ByocRunner,
    dir: &Path,
    host: Option<&str>,
    config_digest: &str,
) -> Result<CmdOutput> {
    let env_map = parse_env_map(&dir.join(".env")).unwrap_or_default();
    if let Some(h) = host {
        let host = validate_ssh_host(h)?;
        let remote_dir = dir.display().to_string();
        // Sync non-secret guard config & compose file (never copies .env secrets over CLI args).
        let mut scp_args = vec![
            "-o".into(),
            "BatchMode=yes".into(),
            "-o".into(),
            "ConnectTimeout=10".into(),
            "-r".into(),
            dir.join("config/guard").display().to_string(),
            format!("{host}:{remote_dir}/config/"),
        ];
        if dir.join("docker-compose.yml").is_file() {
            let mut mk = ssh_base_args(&host);
            mk.push(format!("mkdir -p {}/config", shell_quote(&remote_dir)));
            let mk_out = runner.run("ssh", &mk, None, &[])?;
            if !mk_out.success() {
                return Ok(mk_out);
            }
            let scp_out = runner.run("scp", &scp_args, None, &[])?;
            if !scp_out.success() {
                return Ok(scp_out);
            }
            scp_args = vec![
                "-o".into(),
                "BatchMode=yes".into(),
                "-o".into(),
                "ConnectTimeout=10".into(),
                dir.join("docker-compose.yml").display().to_string(),
                format!("{host}:{remote_dir}/docker-compose.yml"),
            ];
            let _ = runner.run("scp", &scp_args, None, &[])?;
        }
        let mut ssh_args = ssh_base_args(&host);
        let profile_flag = if env_map.get("GEO_EXTERNAL_DATABASE_URL").is_some_and(|v| !v.is_empty()) {
            " --profile postgres"
        } else {
            ""
        };
        ssh_args.push(format!(
            "cd {} && GEO_GUARD_CONFIG_DIGEST={} docker compose --env-file .env -f docker-compose.yml{} up -d",
            shell_quote(&remote_dir),
            shell_quote(config_digest),
            profile_flag
        ));
        runner.run("ssh", &ssh_args, None, &[])
    } else {
        let mut args = compose_base_args(dir, &env_map);
        args.push("up".into());
        args.push("-d".into());
        runner.run(
            "docker",
            &args,
            Some(dir),
            &[("GEO_GUARD_CONFIG_DIGEST".into(), config_digest.to_string())],
        )
    }
}

fn probe_guard_and_workspace_health(
    runner: &dyn ByocRunner,
    dir: &Path,
    host: Option<&str>,
) -> (EndpointHealth, EndpointHealth, EndpointHealth) {
    let env = parse_env_map(&dir.join(".env")).unwrap_or_default();
    let guard_cfg = fs::read_to_string(dir.join("config/guard/guard.toml"))
        .ok()
        .and_then(|t| toml::from_str::<geo_guard::config::Config>(&t).ok());

    let health_port = guard_cfg
        .as_ref()
        .and_then(|c| c.health_listen.as_deref())
        .and_then(|a| a.rsplit_once(':').map(|(_, p)| p))
        .unwrap_or("8081");
    let admin_addr = guard_cfg
        .as_ref()
        .map(|c| c.admin_listen.as_str())
        .unwrap_or("127.0.0.1:8082");
    let workspace_addr = env
        .get("GEO_WORKSPACE_BIND_ADDRESS")
        .filter(|s| !s.is_empty())
        .map(String::as_str)
        .unwrap_or("127.0.0.1:8090");

    let healthz_url = format!("http://127.0.0.1:{health_port}/healthz");
    let admin_url = format!("http://{admin_addr}/admin/status");
    let ws_url = format!("http://{workspace_addr}/api/v1/health");

    if let Some(h) = host {
        let probe_remote = |url: &str, with_admin_token: bool| -> EndpointHealth {
            let Ok(clean_host) = validate_ssh_host(h) else {
                return EndpointHealth {
                    url: url.to_string(),
                    status: "unreachable".into(),
                    http_code: None,
                    detail: Some("invalid SSH host".into()),
                };
            };
            let mut ssh_args = ssh_base_args(&clean_host);
            let cmd = if with_admin_token {
                format!(
                    "cd {} && tok=$(awk -F= '/^GEO_GUARD_ADMIN_TOKEN=/{{print $2; exit}}' .env) && curl -sS -m 5 -w '\\n%{{http_code}}' -H \"Authorization: Bearer $tok\" {}",
                    shell_quote(&dir.display().to_string()),
                    shell_quote(url)
                )
            } else {
                format!("curl -sS -m 5 -w '\\n%{{http_code}}' {}", shell_quote(url))
            };
            ssh_args.push(cmd);
            match runner.run("ssh", &ssh_args, None, &[]) {
                Ok(out) if out.success() => parse_curl_probe(url, &out.stdout),
                Ok(out) => EndpointHealth {
                    url: url.to_string(),
                    status: "unreachable".into(),
                    http_code: None,
                    detail: Some(out.stderr.trim().to_string()).filter(|s| !s.is_empty()),
                },
                Err(e) => EndpointHealth {
                    url: url.to_string(),
                    status: "unreachable".into(),
                    http_code: None,
                    detail: Some(e.to_string()),
                },
            }
        };
        return (
            probe_remote(&healthz_url, false),
            probe_remote(&admin_url, true),
            probe_remote(&ws_url, false),
        );
    }

    let probe_local = |url: &str, headers: &[(String, String)]| -> EndpointHealth {
        match runner.http_get(url, headers, 3000) {
            Ok((code, body)) if (200..300).contains(&code) => EndpointHealth {
                url: url.to_string(),
                status: "healthy".into(),
                http_code: Some(code),
                detail: Some(body.trim().chars().take(160).collect()).filter(|s: &String| !s.is_empty()),
            },
            Ok((code, body)) => EndpointHealth {
                url: url.to_string(),
                status: "degraded".into(),
                http_code: Some(code),
                detail: Some(body.trim().chars().take(160).collect()).filter(|s: &String| !s.is_empty()),
            },
            Err(e) => EndpointHealth {
                url: url.to_string(),
                status: "unreachable".into(),
                http_code: None,
                detail: Some(e.to_string()),
            },
        }
    };

    let admin_headers: Vec<(String, String)> = env
        .get("GEO_GUARD_ADMIN_TOKEN")
        .filter(|s| !s.is_empty())
        .map(|tok| vec![("Authorization".into(), format!("Bearer {tok}"))])
        .unwrap_or_default();

    (
        probe_local(&healthz_url, &[]),
        probe_local(&admin_url, &admin_headers),
        probe_local(&ws_url, &[]),
    )
}

fn parse_curl_probe(url: &str, stdout: &str) -> EndpointHealth {
    let mut lines: Vec<&str> = stdout.trim_end().lines().collect();
    let code = lines.pop().and_then(|s| s.trim().parse::<u16>().ok());
    let body = lines.join("\n");
    match code {
        Some(c) if (200..300).contains(&c) => EndpointHealth {
            url: url.to_string(),
            status: "healthy".into(),
            http_code: Some(c),
            detail: Some(body.trim().chars().take(160).collect()).filter(|s: &String| !s.is_empty()),
        },
        Some(c) => EndpointHealth {
            url: url.to_string(),
            status: "degraded".into(),
            http_code: Some(c),
            detail: Some(body.trim().chars().take(160).collect()).filter(|s: &String| !s.is_empty()),
        },
        None => EndpointHealth {
            url: url.to_string(),
            status: "unreachable".into(),
            http_code: None,
            detail: Some("unable to parse remote health HTTP status".into()),
        },
    }
}

// ---- Core Operations (injectable runner for testing) ----

pub fn deploy_with_runner(
    runner: &dyn ByocRunner,
    dir: &Path,
    host: Option<&str>,
    from_studio: Option<&Path>,
    dry_run: bool,
    json_out: bool,
) -> Result<i32> {
    if let Some(h) = host {
        validate_ssh_host(h)?;
    }

    // Verify Studio export bundle first if --from-studio was supplied.
    let studio_manifest = if let Some(export_dir) = from_studio {
        Some(verify_runtime_bundle(export_dir).map_err(|e| anyhow::anyhow!("--from-studio verification failed: {e}"))?)
    } else {
        None
    };

    if dry_run {
        // Validate either an overlay view of Studio export + target .env (zero temp files!) or dir directly.
        let (preflight, studio_files) = if let Some(export_dir) = from_studio {
            let report = preflight_validate_files(
                &export_dir.join("config/guard/guard.toml"),
                &export_dir.join("config/guard/limits.json"),
                &dir.join(".env"),
                &dir.join("config/guard/licence"),
                dir.join("docker-compose.yml").is_file(),
            );
            let files = vec![
                "config/guard/guard.toml".to_string(),
                "config/guard/limits.json".to_string(),
                format!(
                    "config/charters/{}.geometer.yaml",
                    studio_manifest.as_ref().unwrap().charter_id
                ),
            ];
            (report, Some(files))
        } else {
            (preflight_validate(dir), None)
        };

        let payload = json!({
            "action": "deploy",
            "dry_run": true,
            "dir": dir.display().to_string(),
            "host": host,
            "from_studio": from_studio.map(|p| p.display().to_string()),
            "studio_import_files": studio_files,
            "preflight": preflight,
        });
        if json_out {
            println!("{}", serde_json::to_string_pretty(&payload)?);
        } else {
            print_preflight_summary("Deploy (dry run)", dir, host, &preflight);
            if let Some(files) = studio_files {
                println!("  would import from Studio: {}", files.join(", "));
            }
        }
        return Ok(if preflight.ok { 0 } else { 1 });
    }

    // Before overwriting active files from Studio, snapshot the existing active config if valid.
    let mut current = load_current_state(dir);
    let mut prior_rev = current.active_revision.clone();
    if let Some(export_dir) = from_studio {
        if dir.join("config/guard/guard.toml").is_file()
            && dir.join("config/guard/limits.json").is_file()
            && prior_rev.is_none()
        {
            let existing = preflight_validate(dir);
            if existing.ok {
                let snap = snapshot_release(dir, "pre-studio-import", &existing, true)?;
                prior_rev = Some(snap.revision);
            }
        }
        let manifest = studio_manifest.as_ref().unwrap();
        fs::create_dir_all(dir.join("config/guard"))?;
        fs::create_dir_all(dir.join("config/charters"))?;
        write_atomic(
            &dir.join("config/guard/guard.toml"),
            &fs::read(export_dir.join("config/guard/guard.toml"))?,
        )?;
        write_atomic(
            &dir.join("config/guard/limits.json"),
            &fs::read(export_dir.join("config/guard/limits.json"))?,
        )?;
        let charter_name = format!("{}.geometer.yaml", manifest.charter_id.replace(['/', '\\'], "_"));
        write_atomic(
            &dir.join("config/charters").join(charter_name),
            &fs::read(export_dir.join("geometer.charter.yaml"))?,
        )?;
    }

    let preflight = preflight_validate(dir);
    if !preflight.ok {
        let payload = json!({
            "action": "deploy",
            "ok": false,
            "dir": dir.display().to_string(),
            "host": host,
            "preflight": preflight,
        });
        if json_out {
            println!("{}", serde_json::to_string_pretty(&payload)?);
        } else {
            print_preflight_summary("Deploy refused (pre-flight failed)", dir, host, &preflight);
        }
        return Ok(1);
    }

    let snap = snapshot_release(dir, "deploy", &preflight, true)?;
    let cmd_out = apply_compose(runner, dir, host, &preflight.config_digest)?;
    if !cmd_out.success() {
        let payload = json!({
            "action": "deploy",
            "ok": false,
            "revision": snap.revision,
            "exit_code": cmd_out.exit_code,
            "stderr": cmd_out.stderr.trim(),
            "preflight": preflight,
        });
        if json_out {
            println!("{}", serde_json::to_string_pretty(&payload)?);
        } else {
            eprintln!("Deploy failed (exit {}): {}", cmd_out.exit_code, cmd_out.stderr.trim());
        }
        return Ok(1);
    }

    current.previous_revision = prior_rev;
    current.active_revision = Some(snap.revision.clone());
    current.updated_at = Some(current_utc_iso8601());
    save_current_state(dir, &current)?;
    let _ = append_history(
        dir,
        &json!({
            "at": current.updated_at,
            "action": "deploy",
            "revision": snap.revision,
            "previous_revision": current.previous_revision,
            "config_digest": preflight.config_digest,
            "guard_mode": preflight.guard_mode,
            "host": host,
        }),
    );

    let payload = json!({
        "action": "deploy",
        "ok": true,
        "dir": dir.display().to_string(),
        "host": host,
        "revision": snap.revision,
        "previous_revision": current.previous_revision,
        "preflight": preflight,
    });
    if json_out {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!("Deployed revision {} ({})", snap.revision, preflight.guard_mode);
        println!("  config digest: {}", preflight.config_digest);
        println!("  limits digest: {}", preflight.limits_bundle_digest);
        if let Some(prev) = &current.previous_revision {
            println!("  previous rev:  {prev} (rollback with `geo rollback --dir {}`)", dir.display());
        }
        for w in &preflight.warnings {
            println!("  warning: {w}");
        }
    }
    Ok(0)
}

pub fn status_with_runner(
    runner: &dyn ByocRunner,
    dir: &Path,
    host: Option<&str>,
    json_out: bool,
) -> Result<i32> {
    if let Some(h) = host {
        validate_ssh_host(h)?;
    }
    let current = load_current_state(dir);
    let env_map = parse_env_map(&dir.join(".env")).unwrap_or_default();
    let mut notes = Vec::new();

    let ps_out = if let Some(h) = host {
        let clean = validate_ssh_host(h)?;
        let mut args = ssh_base_args(&clean);
        args.push(format!(
            "cd {} && docker compose --env-file .env -f docker-compose.yml ps --format json",
            shell_quote(&dir.display().to_string())
        ));
        runner.run("ssh", &args, None, &[])
    } else {
        let mut args = compose_base_args(dir, &env_map);
        args.extend(["ps".into(), "--format".into(), "json".into()]);
        runner.run("docker", &args, Some(dir), &[])
    };

    let mut containers = Vec::new();
    let mut containers_running = 0u64;
    match ps_out {
        Ok(out) if out.success() => {
            let trimmed = out.stdout.trim();
            if trimmed.starts_with('[') {
                if let Ok(arr) = serde_json::from_str::<Vec<J>>(trimmed) {
                    containers = arr;
                }
            } else {
                for line in trimmed.lines().filter(|l| !l.trim().is_empty()) {
                    if let Ok(obj) = serde_json::from_str::<J>(line) {
                        containers.push(obj);
                    }
                }
            }
            for c in &containers {
                let st = c["State"].as_str().unwrap_or("").to_ascii_lowercase();
                if st == "running" {
                    containers_running += 1;
                }
            }
        }
        Ok(out) => notes.push(format!(
            "docker compose ps exited with {}: {}",
            out.exit_code,
            out.stderr.trim()
        )),
        Err(e) => notes.push(format!("could not inspect containers: {e}")),
    }
    let containers_total = containers.len() as u64;

    let (guard_healthz, guard_admin_status, workspace_health) = probe_guard_and_workspace_health(runner, dir, host);

    let overall = if guard_healthz.status == "healthy"
        && guard_admin_status.status == "healthy"
        && workspace_health.status == "healthy"
        && containers_running > 0
    {
        "healthy"
    } else if guard_healthz.status == "unreachable" && containers_running == 0 {
        "unreachable"
    } else {
        "degraded"
    };

    let report = ByocStatusReport {
        dir: dir.display().to_string(),
        host: host.map(str::to_string),
        overall: overall.into(),
        active_revision: current.active_revision,
        previous_revision: current.previous_revision,
        containers_running,
        containers_total,
        containers,
        guard_healthz,
        guard_admin_status,
        workspace_health,
        notes,
    };

    if json_out {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "BYOC status: {} ({}{})",
            report.overall,
            report.dir,
            report.host.as_deref().map_or(String::new(), |h| format!(" on {h}"))
        );
        println!(
            "  active revision:   {}",
            report.active_revision.as_deref().unwrap_or("none recorded")
        );
        if let Some(prev) = &report.previous_revision {
            println!("  previous revision: {prev}");
        }
        println!("  containers:        {} running of {}", report.containers_running, report.containers_total);
        println!(
            "  guard /healthz:        {} ({})",
            report.guard_healthz.status, report.guard_healthz.url
        );
        println!(
            "  guard /admin/status:   {} ({})",
            report.guard_admin_status.status, report.guard_admin_status.url
        );
        println!(
            "  workspace /api/v1/health: {} ({})",
            report.workspace_health.status, report.workspace_health.url
        );
        for n in &report.notes {
            println!("  note: {n}");
        }
    }
    Ok(if report.overall == "healthy" { 0 } else { 1 })
}

pub fn logs_with_runner(
    runner: &dyn ByocRunner,
    service: Option<&str>,
    dir: &Path,
    host: Option<&str>,
    tail: u32,
) -> Result<i32> {
    let bounded_tail = tail.clamp(1, MAX_LOG_TAIL);
    let clean_service = service.map(validate_service_name).transpose()?;
    let env_map = parse_env_map(&dir.join(".env")).unwrap_or_default();

    let out = if let Some(h) = host {
        let clean_host = validate_ssh_host(h)?;
        let mut args = ssh_base_args(&clean_host);
        let svc = clean_service.as_deref().map(|s| format!(" {s}")).unwrap_or_default();
        args.push(format!(
            "cd {} && docker compose --env-file .env -f docker-compose.yml logs --no-color --tail {bounded_tail}{svc}",
            shell_quote(&dir.display().to_string())
        ));
        runner.run("ssh", &args, None, &[])?
    } else {
        let mut args = compose_base_args(dir, &env_map);
        args.extend(["logs".into(), "--no-color".into(), "--tail".into(), bounded_tail.to_string()]);
        if let Some(svc) = clean_service {
            args.push(svc);
        }
        runner.run("docker", &args, Some(dir), &[])?
    };

    if !out.stdout.is_empty() {
        print!("{}", out.stdout);
    }
    if !out.stderr.is_empty() {
        eprint!("{}", out.stderr);
    }
    Ok(if out.success() { 0 } else { 1 })
}

fn resolve_target_guard_image(current_image: &str, version: &str) -> String {
    if version.contains('/') {
        return version.to_string();
    }
    let repo = current_image
        .split_once('@')
        .map_or(current_image, |(r, _)| r);
    let repo = match repo.rsplit_once(':') {
        Some((r, tag)) if !tag.contains('/') => r,
        _ => repo,
    };
    let repo = if repo.is_empty() { DEFAULT_GUARD_REPO } else { repo };
    format!("{repo}:{version}")
}

pub fn upgrade_with_runner(
    runner: &dyn ByocRunner,
    version: &str,
    dir: &Path,
    host: Option<&str>,
    dry_run: bool,
    json_out: bool,
) -> Result<i32> {
    let tag = validate_version_tag(version)?;
    if let Some(h) = host {
        validate_ssh_host(h)?;
    }

    let preflight = preflight_validate(dir);
    let new_guard_image = resolve_target_guard_image(&preflight.guard_image, &tag);

    if !preflight.ok {
        let payload = json!({
            "action": "upgrade",
            "ok": false,
            "target_version": tag,
            "preflight": preflight,
        });
        if json_out {
            println!("{}", serde_json::to_string_pretty(&payload)?);
        } else {
            print_preflight_summary("Upgrade refused (pre-flight failed)", dir, host, &preflight);
        }
        return Ok(1);
    }

    if dry_run {
        let payload = json!({
            "action": "upgrade",
            "dry_run": true,
            "dir": dir.display().to_string(),
            "host": host,
            "from_guard_image": preflight.guard_image,
            "to_guard_image": new_guard_image,
            "preflight": preflight,
        });
        if json_out {
            println!("{}", serde_json::to_string_pretty(&payload)?);
        } else {
            println!("Upgrade (dry run): {} -> {}", preflight.guard_image, new_guard_image);
            println!("  pre-flight: ok (config digest {}, limits digest {})", preflight.config_digest, preflight.limits_bundle_digest);
            println!("  no files or containers were modified.");
        }
        return Ok(0);
    }

    // 1. Snapshot current verified state before upgrading so auto-revert and rollback have an exact anchor.
    let mut current = load_current_state(dir);
    let pre_upgrade_snap = snapshot_release(dir, "pre-upgrade", &preflight, true)?;
    let pre_rev = pre_upgrade_snap.revision.clone();
    let pre_rev_dir = state_dir(dir).join(RELEASES_DIR).join(&pre_rev);

    // 2. Update GEO_GUARD_IMAGE in .env (secrets untouched).
    let mut updates = BTreeMap::new();
    updates.insert("GEO_GUARD_IMAGE".into(), new_guard_image.clone());
    update_env_image_keys(&dir.join(".env"), &updates)?;

    // 3. Re-validate and apply.
    let post_preflight = preflight_validate(dir);
    if !post_preflight.ok {
        let _ = restore_snapshot_files(dir, &pre_rev_dir, &pre_upgrade_snap);
        bail!("post-update pre-flight failed; restored pre-upgrade snapshot '{pre_rev}'");
    }

    let apply_out = apply_compose(runner, dir, host, &post_preflight.config_digest)?;
    let (healthz, _admin, _ws) = if apply_out.success() {
        probe_guard_and_workspace_health(runner, dir, host)
    } else {
        (
            EndpointHealth {
                url: "compose".into(),
                status: "unreachable".into(),
                http_code: None,
                detail: Some(apply_out.stderr.trim().to_string()),
            },
            EndpointHealth {
                url: "admin".into(),
                status: "unreachable".into(),
                http_code: None,
                detail: None,
            },
            EndpointHealth {
                url: "workspace".into(),
                status: "unreachable".into(),
                http_code: None,
                detail: None,
            },
        )
    };

    if !apply_out.success() || healthz.status != "healthy" {
        // Auto-revert to the pre-upgrade snapshot!
        restore_snapshot_files(dir, &pre_rev_dir, &pre_upgrade_snap)?;
        let revert_out = apply_compose(runner, dir, host, &pre_upgrade_snap.config_digest)?;
        let _ = append_history(
            dir,
            &json!({
                "at": current_utc_iso8601(),
                "action": "upgrade_auto_revert",
                "failed_target_image": new_guard_image,
                "reverted_to_revision": pre_rev,
                "health_status": healthz.status,
                "revert_ok": revert_out.success(),
            }),
        );
        let payload = json!({
            "action": "upgrade",
            "ok": false,
            "auto_reverted": true,
            "reverted_to_revision": pre_rev,
            "revert_compose_ok": revert_out.success(),
            "failed_target_image": new_guard_image,
            "guard_healthz": healthz,
        });
        if json_out {
            println!("{}", serde_json::to_string_pretty(&payload)?);
        } else {
            eprintln!(
                "Upgrade to {} failed health verification ({}); automatically reverted to {} ({}).",
                new_guard_image,
                healthz.status,
                pre_rev,
                pre_upgrade_snap.guard_image
            );
        }
        return Ok(1);
    }

    let upgraded_snap = snapshot_release(dir, "upgrade", &post_preflight, true)?;
    current.previous_revision = Some(pre_rev.clone());
    current.active_revision = Some(upgraded_snap.revision.clone());
    current.updated_at = Some(current_utc_iso8601());
    save_current_state(dir, &current)?;
    let _ = append_history(
        dir,
        &json!({
            "at": current.updated_at,
            "action": "upgrade",
            "revision": upgraded_snap.revision,
            "previous_revision": pre_rev,
            "guard_image": new_guard_image,
        }),
    );

    let payload = json!({
        "action": "upgrade",
        "ok": true,
        "revision": upgraded_snap.revision,
        "previous_revision": pre_rev,
        "from_guard_image": pre_upgrade_snap.guard_image,
        "to_guard_image": new_guard_image,
        "guard_healthz": healthz,
    });
    if json_out {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!(
            "Upgraded Guard image {} -> {} (revision {}, Guard /healthz healthy)",
            pre_upgrade_snap.guard_image, new_guard_image, upgraded_snap.revision
        );
    }
    Ok(0)
}

pub fn rollback_with_runner(
    runner: &dyn ByocRunner,
    to_rev: Option<&str>,
    dir: &Path,
    host: Option<&str>,
    dry_run: bool,
    json_out: bool,
) -> Result<i32> {
    if let Some(h) = host {
        validate_ssh_host(h)?;
    }
    let mut current = load_current_state(dir);
    let target_rev = match to_rev {
        Some(r) => validate_revision_id(r)?,
        None => match current.previous_revision.clone() {
            Some(prev) => prev,
            None => find_latest_prior_verified_revision(dir, current.active_revision.as_deref())
                .context("no previous verified release snapshot found under .geometer-byoc/releases/")?,
        },
    };

    let (rev_dir, meta) = verify_snapshot(dir, &target_rev)?;

    // Validate the snapshot's limits.json with geo-guard before restoring!
    let snap_limits = fs::read(rev_dir.join("config/guard/limits.json"))
        .with_context(|| format!("snapshot '{target_rev}' is missing config/guard/limits.json"))?;
    geo_guard::compile::compile(&snap_limits).map_err(|errs| {
        anyhow::anyhow!(
            "snapshot '{target_rev}' limits.json failed Guard validation:\n  - {}",
            errs.join("\n  - ")
        )
    })?;

    if dry_run {
        let payload = json!({
            "action": "rollback",
            "dry_run": true,
            "dir": dir.display().to_string(),
            "host": host,
            "from_revision": current.active_revision,
            "to_revision": target_rev,
            "target_metadata": meta,
        });
        if json_out {
            println!("{}", serde_json::to_string_pretty(&payload)?);
        } else {
            println!(
                "Rollback (dry run): {} -> {} (config digest {}, image {})",
                current.active_revision.as_deref().unwrap_or("unknown"),
                target_rev,
                meta.config_digest,
                meta.guard_image
            );
            println!("  snapshot SHA-256 integrity and Guard limits verified; no files modified.");
        }
        return Ok(0);
    }

    let previous_active = current.active_revision.clone();
    restore_snapshot_files(dir, &rev_dir, &meta)?;

    let apply_out = apply_compose(runner, dir, host, &meta.config_digest)?;
    if !apply_out.success() {
        bail!(
            "rollback restored files for '{}' but docker compose failed (exit {}): {}",
            target_rev,
            apply_out.exit_code,
            apply_out.stderr.trim()
        );
    }

    let (healthz, _admin, _ws) = probe_guard_and_workspace_health(runner, dir, host);
    current.previous_revision = previous_active.filter(|p| p != &target_rev);
    current.active_revision = Some(target_rev.clone());
    current.updated_at = Some(current_utc_iso8601());
    save_current_state(dir, &current)?;
    let _ = append_history(
        dir,
        &json!({
            "at": current.updated_at,
            "action": "rollback",
            "to_revision": target_rev,
            "previous_revision": current.previous_revision,
            "guard_healthz": healthz.status,
        }),
    );

    let healthy = healthz.status == "healthy";
    let payload = json!({
        "action": "rollback",
        "ok": healthy,
        "to_revision": target_rev,
        "previous_revision": current.previous_revision,
        "guard_image": meta.guard_image,
        "config_digest": meta.config_digest,
        "guard_healthz": healthz,
    });
    if json_out {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!(
            "Rolled back to {} (image {}, Guard /healthz: {})",
            target_rev, meta.guard_image, healthz.status
        );
    }
    Ok(if healthy { 0 } else { 1 })
}

fn find_latest_prior_verified_revision(dir: &Path, active: Option<&str>) -> Option<String> {
    let releases = state_dir(dir).join(RELEASES_DIR);
    let mut candidates = Vec::new();
    for entry in fs::read_dir(&releases).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if active == Some(name.as_str()) {
            continue;
        }
        if let Ok((_, meta)) = verify_snapshot(dir, &name)
            && meta.verified
        {
            candidates.push(name);
        }
    }
    candidates.sort();
    candidates.pop()
}

fn print_preflight_summary(heading: &str, dir: &Path, host: Option<&str>, pre: &PreflightReport) {
    println!(
        "{heading} ({}{})",
        dir.display(),
        host.map_or(String::new(), |h| format!(" -> {h}"))
    );
    println!("  status:        {}", if pre.ok { "ok" } else { "failed" });
    println!("  guard mode:    {}", pre.guard_mode);
    println!("  guard image:   {}", pre.guard_image);
    println!("  config digest: {}", pre.config_digest);
    if !pre.limits_bundle_digest.is_empty() {
        println!("  limits digest: {}", pre.limits_bundle_digest);
    }
    for w in &pre.warnings {
        println!("  warning: {w}");
    }
    for e in &pre.errors {
        println!("  error: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct MockRunner {
        commands: Mutex<Vec<(String, Vec<String>)>>,
        cmd_exit: Mutex<Vec<CmdOutput>>,
        http_responses: Mutex<BTreeMap<String, (u16, String)>>,
    }

    impl MockRunner {
        fn healthy() -> Self {
            let mut http = BTreeMap::new();
            http.insert("http://127.0.0.1:8081/healthz".into(), (200, "ok".into()));
            http.insert("http://127.0.0.1:8082/admin/status".into(), (200, r#"{"mode":"shadow"}"#.into()));
            http.insert("http://127.0.0.1:8090/api/v1/health".into(), (200, r#"{"ok":true}"#.into()));
            Self {
                commands: Mutex::new(Vec::new()),
                cmd_exit: Mutex::new(Vec::new()),
                http_responses: Mutex::new(http),
            }
        }

        fn push_cmd_output(&self, out: CmdOutput) {
            self.cmd_exit.lock().unwrap().push(out);
        }

        fn set_http(&self, url: &str, code: u16, body: &str) {
            self.http_responses
                .lock()
                .unwrap()
                .insert(url.to_string(), (code, body.to_string()));
        }

        fn recorded_commands(&self) -> Vec<(String, Vec<String>)> {
            self.commands.lock().unwrap().clone()
        }
    }

    impl ByocRunner for MockRunner {
        fn run(
            &self,
            program: &str,
            args: &[String],
            _cwd: Option<&Path>,
            _env: &[(String, String)],
        ) -> Result<CmdOutput> {
            self.commands
                .lock()
                .unwrap()
                .push((program.to_string(), args.to_vec()));
            let mut q = self.cmd_exit.lock().unwrap();
            if !q.is_empty() {
                return Ok(q.remove(0));
            }
            if args.iter().any(|a| a == "ps") {
                return Ok(CmdOutput {
                    exit_code: 0,
                    stdout: r#"[{"Service":"geo-guard","State":"running"},{"Service":"geo-workspace","State":"running"}]"#
                        .into(),
                    stderr: String::new(),
                });
            }
            Ok(CmdOutput {
                exit_code: 0,
                stdout: "ok\n".into(),
                stderr: String::new(),
            })
        }

        fn http_get(&self, url: &str, _headers: &[(String, String)], _timeout_ms: u64) -> Result<(u16, String)> {
            match self.http_responses.lock().unwrap().get(url).cloned() {
                Some(r) => Ok(r),
                None => bail!("mock connection refused: {url}"),
            }
        }
    }

    fn write_valid_byoc_dir(dir: &Path) {
        fs::create_dir_all(dir.join("config/guard")).unwrap();
        let admin_tok = "11111111111111111111111111111111";
        let agent_tok = "22222222222222222222222222222222";
        let admin_sha = sha256_hex(admin_tok.as_bytes());
        let agent_sha = sha256_hex(agent_tok.as_bytes());
        fs::write(
            dir.join(".env"),
            format!(
                "UPSTREAM_API_KEY=Bearer test-tool-key\n\
                 GEO_GUARD_IMAGE=ghcr.io/geometerlabs/geo-guard:0.2.3\n\
                 GEO_WORKSPACE_IMAGE=geo-workspace:0.2.0\n\
                 GEO_HELPER_IMAGE=alpine:3.22\n\
                 GEO_GUARD_BIND_ADDRESS=127.0.0.1:8080\n\
                 GEO_WORKSPACE_BIND_ADDRESS=127.0.0.1:8090\n\
                 GEO_GUARD_ADMIN_TOKEN={admin_tok}\n\
                 GEO_GUARD_ADMIN_TOKEN_SHA256={admin_sha}\n\
                 GEO_GUARD_AGENT_TOKEN={agent_tok}\n\
                 GEO_GUARD_AGENT_TOKEN_SHA256={agent_sha}\n\
                 GEO_WORKSPACE_AUTH_TOKEN=33333333333333333333333333333333\n\
                 GEO_WORKSPACE_COOKIE_SECRET=44444444444444444444444444444444\n"
            ),
        )
        .unwrap();
        fs::write(dir.join("docker-compose.yml"), "name: geometer-enterprise-box\nservices: {}\n").unwrap();
        fs::write(
            dir.join("config/guard/guard.toml"),
            r#"schema = 2
profile = "production"
deployment = "enterprise-box"
tenant = "default"
tool = "payments"
mode = "shadow"
upstream = "payments.internal:443"
listen = "0.0.0.0:8080"
admin_listen = "127.0.0.1:8082"
health_listen = "0.0.0.0:8081"
state = "/var/lib/geo-guard/state.db"
bundle = "/var/lib/geo-guard/bundle.json"
unlisted_tools = "deny"
log_format = "json"

[upstream_headers]
Authorization = "${env:UPSTREAM_API_KEY}"

[[agents]]
id = "agent-1"
token_sha256 = "${env:GEO_GUARD_AGENT_TOKEN_SHA256}"
tenant = "default"

[[admins]]
id = "workspace"
token_sha256 = "${env:GEO_GUARD_ADMIN_TOKEN_SHA256}"
"#,
        )
        .unwrap();
        fs::write(
            dir.join("config/guard/limits.json"),
            r#"{
  "schema": 1,
  "tenant": "default",
  "tool": "payments",
  "name": "payments",
  "version": 1,
  "reviewed_by": "reviewer@example.com",
  "routes": [{ "method": "POST", "path": "/v1/refunds", "operation": "refund" }],
  "rules": [
    { "kind": "call_bound_approval", "id": "refund-needs-approval", "operation": "refund", "amount_field": "amount", "threshold": "50.00", "units": { "currency": "USD" } }
  ]
}
"#,
        )
        .unwrap();
    }

    #[test]
    fn refuses_literal_secrets_in_guard_toml_and_mismatched_env_hashes() {
        let dir = tempfile::tempdir().unwrap();
        write_valid_byoc_dir(dir.path());
        assert!(preflight_validate(dir.path()).ok);

        // Leak a literal secret into guard.toml -> MUST fail preflight!
        let leaked = fs::read_to_string(dir.path().join("config/guard/guard.toml"))
            .unwrap()
            .replace("${env:UPSTREAM_API_KEY}", "Bearer sk_live_supersecret999");
        fs::write(dir.path().join("config/guard/guard.toml"), leaked).unwrap();
        let report = preflight_validate(dir.path());
        assert!(!report.ok);
        assert!(report.errors.iter().any(|e| e.contains("upstream_headers.Authorization") || e.contains("raw secret")));
        // Secret value MUST NEVER be echoed in any error message!
        assert!(report.errors.iter().all(|e| !e.contains("supersecret999")));
    }

    #[test]
    fn deploy_snapshot_upgrade_auto_revert_and_atomic_rollback_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        write_valid_byoc_dir(dir.path());
        let runner = MockRunner::healthy();

        // 1. Dry run invokes zero docker commands and writes no snapshot.
        assert_eq!(deploy_with_runner(&runner, dir.path(), None, None, true, false).unwrap(), 0);
        assert!(runner.recorded_commands().is_empty());
        assert!(!dir.path().join(BYOC_STATE_DIR).exists());

        // 2. First deploy creates rev-0001 and invokes docker compose up -d.
        assert_eq!(deploy_with_runner(&runner, dir.path(), None, None, false, false).unwrap(), 0);
        let st1 = load_current_state(dir.path());
        let rev1 = st1.active_revision.clone().expect("rev1 active");
        assert!(rev1.starts_with("rev-0001-"));
        // Verify snapshot contains NO .env secret!
        let snap1_dir = state_dir(dir.path()).join(RELEASES_DIR).join(&rev1);
        assert!(!snap1_dir.join(".env").exists());
        assert!(snap1_dir.join(IMAGES_ENV_FILE).is_file());
        let img_text = fs::read_to_string(snap1_dir.join(IMAGES_ENV_FILE)).unwrap();
        assert!(!img_text.contains("test-tool-key"));

        // 3. Status reports healthy when containers + healthz + admin + workspace respond 200.
        assert_eq!(status_with_runner(&runner, dir.path(), None, false).unwrap(), 0);

        // 4. Modify limits.json (version 2) and deploy rev-0002.
        let lim2 = fs::read_to_string(dir.path().join("config/guard/limits.json"))
            .unwrap()
            .replace("\"version\": 1", "\"version\": 2")
            .replace("\"50.00\"", "\"100.00\"");
        fs::write(dir.path().join("config/guard/limits.json"), lim2).unwrap();
        assert_eq!(deploy_with_runner(&runner, dir.path(), None, None, false, false).unwrap(), 0);
        let st2 = load_current_state(dir.path());
        let rev2 = st2.active_revision.clone().unwrap();
        assert_eq!(st2.previous_revision.as_deref(), Some(rev1.as_str()));
        assert_ne!(rev1, rev2);

        // 5. Upgrade when Guard /healthz fails MUST auto-revert .env image back to 0.2.3!
        runner.set_http("http://127.0.0.1:8081/healthz", 503, "unhealthy");
        assert_eq!(upgrade_with_runner(&runner, "0.2.4", dir.path(), None, false, false).unwrap(), 1);
        let env_after_fail = parse_env_map(&dir.path().join(".env")).unwrap();
        assert_eq!(
            env_after_fail.get("GEO_GUARD_IMAGE").map(String::as_str),
            Some("ghcr.io/geometerlabs/geo-guard:0.2.3")
        );

        // 6. Upgrade when Guard /healthz is healthy succeeds and updates image to 0.2.4!
        runner.set_http("http://127.0.0.1:8081/healthz", 200, "ok");
        assert_eq!(upgrade_with_runner(&runner, "0.2.4", dir.path(), None, false, false).unwrap(), 0);
        let env_after_ok = parse_env_map(&dir.path().join(".env")).unwrap();
        assert_eq!(
            env_after_ok.get("GEO_GUARD_IMAGE").map(String::as_str),
            Some("ghcr.io/geometerlabs/geo-guard:0.2.4")
        );

        // 7. Rollback --to rev1 restores original threshold "50.00" and image 0.2.3 atomically!
        assert_eq!(
            rollback_with_runner(&runner, Some(&rev1), dir.path(), None, false, false).unwrap(),
            0
        );
        let restored_limits = fs::read_to_string(dir.path().join("config/guard/limits.json")).unwrap();
        assert!(restored_limits.contains("\"50.00\""));
        let env_after_rb = parse_env_map(&dir.path().join(".env")).unwrap();
        assert_eq!(
            env_after_rb.get("GEO_GUARD_IMAGE").map(String::as_str),
            Some("ghcr.io/geometerlabs/geo-guard:0.2.3")
        );
        // Secrets in .env MUST survive untouched!
        assert_eq!(env_after_rb.get("UPSTREAM_API_KEY").map(String::as_str), Some("Bearer test-tool-key"));
    }

    #[test]
    fn ssh_remote_host_deploy_logs_and_rejection_of_injection() {
        let dir = tempfile::tempdir().unwrap();
        write_valid_byoc_dir(dir.path());
        let runner = MockRunner::healthy();

        // SSH option injection rejected fail-closed.
        assert!(deploy_with_runner(&runner, dir.path(), Some("-oProxyCommand=evil"), None, true, false).is_err());
        assert!(deploy_with_runner(&runner, dir.path(), Some("user@10.0.0.5;rm -rf /"), None, true, false).is_err());
        assert!(logs_with_runner(&runner, Some("-f"), dir.path(), None, 50).is_err());

        // Valid SSH host runs scp + ssh commands cleanly.
        assert_eq!(
            deploy_with_runner(&runner, dir.path(), Some("ubuntu@10.0.0.5"), None, false, false).unwrap(),
            0
        );
        let cmds = runner.recorded_commands();
        assert!(cmds.iter().any(|(p, a)| p == "scp" && a.iter().any(|x| x.contains("ubuntu@10.0.0.5"))));
        assert!(cmds.iter().any(|(p, a)| p == "ssh" && a.iter().any(|x| x == "ubuntu@10.0.0.5")));

        // Bounded logs over SSH.
        runner.push_cmd_output(CmdOutput {
            exit_code: 0,
            stdout: "guard log line 1\n".into(),
            stderr: String::new(),
        });
        assert_eq!(
            logs_with_runner(&runner, Some("geo-guard"), dir.path(), Some("ubuntu@10.0.0.5"), 50).unwrap(),
            0
        );
        let last = runner.recorded_commands().pop().unwrap();
        assert_eq!(last.0, "ssh");
        assert!(last.1.last().unwrap().contains("--tail 50 geo-guard"));
    }
}
