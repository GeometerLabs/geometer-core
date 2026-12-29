//! Studio → Guard Runtime Compiler (`geo studio export-runtime` &
//! `POST /api/v1/project/export-runtime`).
//!
//! Compiles a validated Studio `geometer.project.json` into a deployable
//! runtime bundle directory containing:
//! - `geometer.charter.yaml`: validated canonical `geometer.charter/1`
//! - `config/guard/guard.toml`: strict `geo-guard` config (`schema = 2`,
//!   `mode = "shadow"`, zero hardcoded secrets, loopback admin port, optional
//!   `[primitives]` derived from Studio controls & limits)
//! - `config/guard/limits.json`: `geo-guard compile` schema-1 limits spec
//!   derived from Studio `ahead` / `waits` / `stopped` rules & numeric limits,
//!   verified in-process with [`geo_guard::compile::compile`]
//! - `explore/fault-suite.json`: starter synthetic fault-test fixtures derived
//!   from Studio design tests, practice cases, and Charter `required_faults`
//! - `MANIFEST.json`: SHA-256 digests of every emitted file and honest G1
//!   coverage exclusions (requires `geo check` + Guard bundle verification
//!   before switching to `"enforce"`).

use super::project::{self, CHARTER_FILE, Loaded, PROJECT_FILE, Place, Project};
use super::review;
use geo_charter::{Charter, UnknownOutcomePolicy, parse_charter_str, validate_charter};
use geo_contracts::Id;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as J, json};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Schema identifier for exported Studio runtime bundles.
pub const RUNTIME_BUNDLE_SCHEMA: &str = "geometer.studio-runtime-bundle/1";

/// Integrity entry for one emitted file in `MANIFEST.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeBundleFile {
    /// Forward-slash relative path within the runtime bundle root.
    pub path: String,
    pub media_type: String,
    pub sha256: String,
    pub bytes: u64,
}

/// Top-level `MANIFEST.json` written by [`export_runtime`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeExportManifest {
    pub schema: String,
    pub project_id: String,
    pub project_name: String,
    pub charter_id: String,
    pub charter_digest: String,
    /// Honest assurance level: Studio export is always `"G1"` (design only).
    pub assurance_level: String,
    /// Always `"shadow"` on export; switching to `"enforce"` requires explicit operator action.
    pub guard_mode: String,
    /// Verified Guard policy bundle digest compiled from `config/guard/limits.json`.
    pub compiled_limits_digest: String,
    pub required_before_enforce: Vec<String>,
    pub exclusions: Vec<String>,
    pub files: Vec<RuntimeBundleFile>,
}

/// Input loaded for `geo studio export-runtime`: either a Studio board
/// (`geometer.project.json`) or a standalone validated Charter file
/// (`geometer.charter.yaml` / `.json`) preserved verbatim without board synthesis.
pub enum ExportInput {
    Project(Box<Project>),
    Charter {
        charter: Box<Charter>,
        /// Original raw YAML text when the source file was already YAML (preserved verbatim).
        raw_yaml: Option<String>,
    },
}

fn load_charter_input(path: &Path) -> Result<ExportInput, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("failed to read '{}': {e}", path.display()))?;
    let charter = parse_charter_str(&raw)
        .map_err(|e| format!("'{}' is not a valid Charter: {e}", path.display()))?;
    validate_charter(&charter)
        .map_err(|e| format!("'{}' failed Charter validation: {e}", path.display()))?;
    let raw_yaml = (!raw.trim_start().starts_with('{')).then_some(raw);
    Ok(ExportInput::Charter {
        charter: Box::new(charter),
        raw_yaml,
    })
}

/// Loads either a Studio [`Project`] (`geometer.project.json`) or a standalone
/// validated [`Charter`] (`geometer.charter.yaml` / `.json`). When a directory
/// or file supplies a Charter without a `geometer.project.json`, the Charter is
/// returned verbatim without wrapping through Studio's default board blocks.
pub fn load_export_input(input: &Path) -> Result<ExportInput, String> {
    if input.is_file() {
        let raw = fs::read(input).map_err(|e| format!("failed to read '{}': {e}", input.display()))?;
        if let Ok(p) = project::parse(&raw) {
            return Ok(ExportInput::Project(Box::new(p)));
        }
        let text = String::from_utf8(raw)
            .map_err(|e| format!("'{}' is not valid UTF-8: {e}", input.display()))?;
        let charter = parse_charter_str(&text)
            .map_err(|e| format!("'{}' is neither a valid Studio project nor a valid Charter: {e}", input.display()))?;
        validate_charter(&charter)
            .map_err(|e| format!("'{}' failed Charter validation: {e}", input.display()))?;
        let raw_yaml = (!text.trim_start().starts_with('{')).then_some(text);
        return Ok(ExportInput::Charter {
            charter: Box::new(charter),
            raw_yaml,
        });
    }
    if input.is_dir() {
        match project::load(input) {
            Loaded::Project(p, _) => return Ok(ExportInput::Project(p)),
            Loaded::Broken(why) => return Err(why),
            Loaded::Absent => {
                for name in [CHARTER_FILE, "geometer.yaml", "geometer.charter.json", ".geometer/geometer.yaml"] {
                    let candidate = input.join(name);
                    if candidate.is_file() {
                        return load_charter_input(&candidate);
                    }
                }
                return Err(format!(
                    "no {PROJECT_FILE} or {CHARTER_FILE} found in '{}'",
                    input.display()
                ));
            }
        }
    }
    Err(format!("'{}' does not exist", input.display()))
}

/// Loads a validated Studio [`Project`] from either a `geometer.project.json`
/// file path or a project directory containing `geometer.project.json` (or a
/// Charter file that Studio can wrap via `from_charter`).
pub fn load_project_from_path(input: &Path) -> Result<Project, String> {
    match load_export_input(input)? {
        ExportInput::Project(p) => Ok(*p),
        ExportInput::Charter { charter, .. } => project::from_charter(*charter),
    }
}

/// Compiles either a Studio [`Project`] or a standalone validated [`Charter`]
/// into a deployable runtime bundle in `out_dir`.
pub fn export_runtime_input(input: &ExportInput, out_dir: &Path) -> Result<RuntimeExportManifest, String> {
    match input {
        ExportInput::Project(project) => export_runtime(project, out_dir),
        ExportInput::Charter { charter, raw_yaml } => {
            export_runtime_charter(charter, raw_yaml.as_deref(), out_dir)
        }
    }
}

/// Compiles a standalone validated [`Charter`] into a deployable runtime bundle
/// in `out_dir` while preserving the customer's Charter fields and SHA-256
/// digest verbatim (no synthetic Studio board rules or extra `redact_fields`).
pub fn export_runtime_charter(
    charter: &Charter,
    raw_yaml: Option<&str>,
    out_dir: &Path,
) -> Result<RuntimeExportManifest, String> {
    validate_charter(charter).map_err(|e| format!("charter is not valid: {e}"))?;
    let charter_yaml = match raw_yaml {
        Some(raw) => raw.to_string(),
        None => charter
            .to_yaml()
            .map_err(|e| format!("failed to render charter YAML: {e}"))?,
    };
    let ctx = CompileContext::from_charter(charter);
    export_runtime_inner(
        None,
        &charter.id,
        &charter.title,
        charter,
        &charter_yaml,
        &ctx,
        out_dir,
    )
}

/// Compiles a validated Studio [`Project`] into a deployable runtime bundle in
/// `out_dir`, validating both the Charter and the emitted `config/guard/limits.json`
/// and `config/guard/guard.toml` against `geo-guard`'s real compiler and config parser.
pub fn export_runtime(project: &Project, out_dir: &Path) -> Result<RuntimeExportManifest, String> {
    project::validate(project)?;
    let charter = project::compile(project);
    validate_charter(&charter).map_err(|e| format!("compiled charter is not valid: {e}"))?;

    let charter_yaml = charter
        .to_yaml()
        .map_err(|e| format!("failed to render charter YAML: {e}"))?;
    let ctx = CompileContext::from_project(project, &charter);
    export_runtime_inner(
        Some(project),
        &project.id,
        &project.name,
        &charter,
        &charter_yaml,
        &ctx,
        out_dir,
    )
}

fn export_runtime_inner(
    project: Option<&Project>,
    project_id: &str,
    project_name: &str,
    charter: &Charter,
    charter_yaml: &str,
    ctx: &CompileContext,
    out_dir: &Path,
) -> Result<RuntimeExportManifest, String> {
    let charter_digest = charter.digest();

    let limits_value = build_limits_spec(ctx, charter);
    let mut limits_json =
        serde_json::to_string_pretty(&limits_value).map_err(|e| format!("failed to serialize limits.json: {e}"))?;
    limits_json.push('\n');

    // Verify limits.json with geo-guard's real compiler before writing anything!
    let compiled = geo_guard::compile::compile(limits_json.as_bytes()).map_err(|errs| {
        format!(
            "internal compiler error: generated limits.json failed geo-guard validation:\n  - {}",
            errs.join("\n  - ")
        )
    })?;
    let compiled_limits_digest = compiled.report["digest"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| sha256_prefixed(limits_json.as_bytes()));

    let guard_toml = build_guard_toml(ctx, charter, project.is_none());
    validate_guard_toml_schema(&guard_toml)?;

    let fault_suite_value = build_fault_suite(project, project_id, charter, &charter_digest);
    let mut fault_suite_json = serde_json::to_string_pretty(&fault_suite_value)
        .map_err(|e| format!("failed to serialize fault-suite.json: {e}"))?;
    fault_suite_json.push('\n');

    fs::create_dir_all(out_dir.join("config/guard"))
        .map_err(|e| format!("failed to create '{}': {e}", out_dir.join("config/guard").display()))?;
    fs::create_dir_all(out_dir.join("explore"))
        .map_err(|e| format!("failed to create '{}': {e}", out_dir.join("explore").display()))?;

    let mut files = vec![
        write_entry(out_dir, "geometer.charter.yaml", "application/yaml", charter_yaml.as_bytes())?,
        write_entry(out_dir, "config/guard/guard.toml", "application/toml", guard_toml.as_bytes())?,
        write_entry(out_dir, "config/guard/limits.json", "application/json", limits_json.as_bytes())?,
        write_entry(out_dir, "explore/fault-suite.json", "application/json", fault_suite_json.as_bytes())?,
    ];
    files.sort_by(|a, b| a.path.cmp(&b.path));

    let mut exclusions = charter.coverage.exclusions.clone();
    let g1_note =
        "Studio design export is G1 only; design checks do not execute application code or replace fault-injection testing."
            .to_string();
    if !exclusions.iter().any(|e| e == &g1_note) {
        exclusions.push(g1_note);
    }

    let manifest = RuntimeExportManifest {
        schema: RUNTIME_BUNDLE_SCHEMA.into(),
        project_id: project_id.to_string(),
        project_name: project_name.to_string(),
        charter_id: charter.id.clone(),
        charter_digest,
        assurance_level: "G1".into(),
        guard_mode: "shadow".into(),
        compiled_limits_digest,
        required_before_enforce: vec![
            "Run `geo check` against your real agent implementation to exercise required faults and reach G2."
                .into(),
            "Verify the Guard policy bundle with `geo-guard compile --spec config/guard/limits.json --out bundle.json`."
                .into(),
            "Configure upstream and token secrets in `.env` (never in guard.toml) and review `mode = \"shadow\"` decisions before switching to `mode = \"enforce\"`."
                .into(),
        ],
        exclusions,
        files,
    };

    let mut manifest_json =
        serde_json::to_string_pretty(&manifest).map_err(|e| format!("failed to serialize MANIFEST.json: {e}"))?;
    manifest_json.push('\n');
    fs::write(out_dir.join("MANIFEST.json"), manifest_json.as_bytes())
        .map_err(|e| format!("failed to write MANIFEST.json: {e}"))?;

    Ok(manifest)
}

/// Verifies `MANIFEST.json` and every file's byte length and SHA-256 digest in
/// a Studio runtime bundle directory (fail closed on missing files, path
/// traversal, or tampering).
pub fn verify_runtime_bundle(bundle_dir: &Path) -> Result<RuntimeExportManifest, String> {
    let manifest_path = bundle_dir.join("MANIFEST.json");
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read '{}': {e}", manifest_path.display()))?;
    let manifest: RuntimeExportManifest =
        serde_json::from_str(&raw).map_err(|e| format!("invalid MANIFEST.json: {e}"))?;
    if manifest.schema != RUNTIME_BUNDLE_SCHEMA {
        return Err(format!(
            "unsupported runtime bundle schema '{}': expected '{RUNTIME_BUNDLE_SCHEMA}'",
            manifest.schema
        ));
    }
    for req in [
        "geometer.charter.yaml",
        "config/guard/guard.toml",
        "config/guard/limits.json",
        "explore/fault-suite.json",
    ] {
        if !manifest.files.iter().any(|f| f.path == req) {
            return Err(format!("runtime bundle MANIFEST.json is missing required file '{req}'"));
        }
    }
    for entry in &manifest.files {
        let rel = Path::new(&entry.path);
        if entry.path.is_empty()
            || rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
        {
            return Err(format!("unsafe relative path '{}' in MANIFEST.json", entry.path));
        }
        let full = bundle_dir.join(rel);
        let bytes = fs::read(&full).map_err(|e| format!("missing bundle file '{}': {e}", entry.path))?;
        if bytes.len() as u64 != entry.bytes {
            return Err(format!(
                "bundle file '{}' size mismatch: expected {} bytes, found {}",
                entry.path,
                entry.bytes,
                bytes.len()
            ));
        }
        let actual = sha256_prefixed(&bytes);
        if actual != entry.sha256 {
            return Err(format!(
                "bundle file '{}' sha256 mismatch: expected {}, found {actual}",
                entry.path, entry.sha256
            ));
        }
    }
    Ok(manifest)
}

/// Validates a path supplied via the Studio HTTP API (rejects empty paths or `..`).
pub fn resolve_export_dir(project_dir: &Path, requested: Option<&str>) -> Result<PathBuf, String> {
    let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(project_dir.join("runtime-export"));
    };
    let p = Path::new(raw);
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Export path must not contain '..' parent directory segments.".into());
    }
    if p.is_absolute() {
        Ok(p.to_path_buf())
    } else {
        Ok(project_dir.join(p))
    }
}

// ---- Internal compilation helpers ----

struct CompileContext {
    tenant: String,
    tool: String,
    bundle_name: String,
    reviewed_by: String,
    primary_op: String,
    primary_path: String,
    upstream: String,
    upstream_tls: bool,
    active_controls: BTreeSet<String>,
    strictest_limits: BTreeMap<String, f64>,
    has_memory: bool,
    memory_days: Option<f64>,
}

impl CompileContext {
    fn from_project(p: &Project, c: &Charter) -> Self {
        let tenant = "default".to_string();
        let tool_raw = c
            .action
            .name
            .split('.')
            .next()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&p.id);
        let tool = sanitize_id(tool_raw, "agent");
        let bundle_name = sanitize_id(&p.id, &tool);

        let reviewed_by = if Id::valid(c.owner.contact.trim())
            && !c.owner.contact.eq_ignore_ascii_case("to be filled in")
        {
            c.owner.contact.trim().to_string()
        } else {
            let role_slug = sanitize_id(&c.owner.role, "owner");
            format!("{role_slug}@local")
        };

        let op_raw = c
            .action
            .name
            .rsplit('.')
            .next()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("act");
        let primary_op = sanitize_operation(op_raw);

        let (upstream, upstream_tls, primary_path) = parse_action_target(&c.action.target, &primary_op);

        let mut active_controls = BTreeSet::new();
        let mut strictest_limits: BTreeMap<String, f64> = BTreeMap::new();
        let mut has_memory = false;
        let mut memory_days = None;

        for b in p.reading_order() {
            if b.kind == "memory.store" {
                has_memory = true;
                if let Some(d) = b.limit("days") {
                    memory_days = Some(memory_days.map_or(d, |prev: f64| prev.min(d)));
                }
            }
            if let Some(def) = b.def() {
                for ctrl in &def.adds {
                    if !b.off.contains(ctrl) {
                        active_controls.insert(ctrl.clone());
                    }
                }
            }
            for lim in b.limits.iter().flatten() {
                if lim.value.is_finite() {
                    strictest_limits
                        .entry(lim.id.clone())
                        .and_modify(|prev| {
                            if lim.value < *prev {
                                *prev = lim.value;
                            }
                        })
                        .or_insert(lim.value);
                }
            }
        }

        Self {
            tenant,
            tool,
            bundle_name,
            reviewed_by,
            primary_op,
            primary_path,
            upstream,
            upstream_tls,
            active_controls,
            strictest_limits,
            has_memory,
            memory_days,
        }
    }

    fn from_charter(c: &Charter) -> Self {
        let tenant = "default".to_string();
        let tool_raw = c
            .action
            .name
            .split('.')
            .next()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&c.id);
        let tool = sanitize_id(tool_raw, "agent");
        let bundle_name = sanitize_id(&c.id, &tool);

        let reviewed_by = if Id::valid(c.owner.contact.trim())
            && !c.owner.contact.eq_ignore_ascii_case("to be filled in")
        {
            c.owner.contact.trim().to_string()
        } else {
            let role_slug = sanitize_id(&c.owner.role, "owner");
            format!("{role_slug}@local")
        };

        let op_raw = c
            .action
            .name
            .rsplit('.')
            .next()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("act");
        let primary_op = sanitize_operation(op_raw);

        let (upstream, upstream_tls, primary_path) = parse_action_target(&c.action.target, &primary_op);

        let mut active_controls = BTreeSet::new();
        if c.modules
            .privacy
            .as_ref()
            .is_some_and(|pr| pr.enabled && pr.block_secret_egress.unwrap_or(false))
        {
            active_controls.insert("hide".to_string());
        }
        if c.tests.required_faults.iter().any(|f| f == "duplicate_delivery") {
            active_controls.insert("once".to_string());
        }

        let (has_memory, memory_days) = match &c.modules.memory {
            Some(m) if m.enabled => (true, m.max_retention_days.map(|d| d as f64)),
            _ => (false, None),
        };

        Self {
            tenant,
            tool,
            bundle_name,
            reviewed_by,
            primary_op,
            primary_path,
            upstream,
            upstream_tls,
            active_controls,
            strictest_limits: BTreeMap::new(),
            has_memory,
            memory_days,
        }
    }

    fn has_control(&self, ctrl: &str) -> bool {
        self.active_controls.contains(ctrl)
    }

    fn limit(&self, id: &str) -> Option<f64> {
        self.strictest_limits.get(id).copied()
    }
}

fn sanitize_id(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '@' | '+' | '-') {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 64 {
            break;
        }
    }
    let out = out.trim_matches(|c: char| !c.is_ascii_alphanumeric()).to_string();
    if out.is_empty() || !Id::valid(&out) {
        fallback.to_string()
    } else {
        out
    }
}

fn sanitize_operation(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
        if out.len() >= 60 {
            break;
        }
    }
    let out = out.trim_matches('_').to_string();
    let out = if out.is_empty() {
        "governed_action".to_string()
    } else if !out.as_bytes()[0].is_ascii_lowercase() {
        format!("op_{out}")
    } else {
        out
    };
    if out == "mcp" || out == "read_context" {
        format!("{out}_action")
    } else {
        out
    }
}

fn parse_action_target(target: &str, primary_op: &str) -> (String, bool, String) {
    let trimmed = target.trim();
    let (tls, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return ("upstream.internal:443".into(), true, format!("/v1/{primary_op}"));
    };
    let (auth, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let auth = auth.trim();
    let upstream = if auth.is_empty() || auth.contains(char::is_whitespace) {
        "upstream.internal:443".into()
    } else if auth.contains(':') {
        auth.to_string()
    } else {
        format!("{auth}:{}", if tls { 443 } else { 80 })
    };
    let clean_path = raw_path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/');
    let path = if clean_path.starts_with('/')
        && clean_path.len() > 1
        && !clean_path.contains(char::is_whitespace)
        && !clean_path.contains("/.")
    {
        clean_path.to_string()
    } else {
        format!("/v1/{primary_op}")
    };
    (upstream, tls, path)
}

fn format_exact_decimal(v: f64) -> String {
    let clamped = if !v.is_finite() || v < 0.0 { 0.0 } else { v };
    let scaled = (clamped * 100.0).round() / 100.0;
    if (scaled.fract()).abs() < 1e-9 {
        format!("{:.0}", scaled)
    } else {
        let s = format!("{scaled:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn format_exact_int(v: f64) -> String {
    let n = if !v.is_finite() || v < 1.0 { 1 } else { v.round() as u64 };
    n.to_string()
}

fn build_limits_spec(ctx: &CompileContext, charter: &Charter) -> J {
    let mut routes = vec![
        json!({ "method": "POST", "path": ctx.primary_path, "operation": ctx.primary_op }),
        json!({ "method": "GET", "path": "/v1/context/{record_id}", "operation": "read_context" }),
    ];
    let mut rules: Vec<J> = Vec::new();
    let mut limits: Vec<J> = Vec::new();
    let mut intents: Vec<J> = Vec::new();
    let mut used_ids: BTreeSet<String> = BTreeSet::new();
    let mut has_primary_approval = false;
    let mut has_forbidden_route = false;

    let mut reserve_id = |id: &str| -> String {
        let mut candidate = sanitize_id(id, "rule");
        let mut suffix = 2u32;
        while !used_ids.insert(candidate.clone()) {
            candidate = format!("{}-{suffix}", sanitize_id(id, "rule"));
            suffix += 1;
        }
        candidate
    };

    // 1. Forbidden / blocked actions derived from active Studio controls.
    let mut add_forbidden = |method: &str, path: &str, op: &str, rule_id: &str| -> bool {
        if routes.iter().any(|r| r["operation"] == op || (r["method"] == method && r["path"] == path)) {
            return false;
        }
        routes.push(json!({ "method": method, "path": path, "operation": op }));
        let id = reserve_id(rule_id);
        rules.push(json!({ "kind": "forbidden_call", "id": id, "operation": op }));
        true
    };

    if ctx.has_control("read-only") {
        has_forbidden_route |= add_forbidden("DELETE", "/v1/live/{resource_id}", "mutate_live_system", "forbid-live-mutation");
    }
    if ctx.has_control("serious") {
        has_forbidden_route |= add_forbidden("POST", "/v1/alerts/close-serious", "close_serious_alert", "forbid-close-serious-alert");
    }
    if ctx.has_control("hide") {
        has_forbidden_route |= add_forbidden("POST", "/v1/egress/raw", "export_unredacted_secrets", "forbid-secret-egress");
    }
    if ctx.has_control("one-client") {
        has_forbidden_route |= add_forbidden("POST", "/v1/tenants/cross-read", "cross_tenant_read", "forbid-cross-tenant-read");
    }
    if ctx.has_control("price-floor") {
        has_forbidden_route |= add_forbidden("POST", "/v1/discounts/stack", "stack_coupons", "forbid-coupon-stacking");
    }
    if ctx.has_control("order-limits") {
        has_forbidden_route |= add_forbidden("POST", "/v1/orders/bypass-limits", "bypass_order_limits", "forbid-order-limit-bypass");
    }
    if !has_forbidden_route && !charter.autonomy.forbid.is_empty() {
        add_forbidden("POST", "/v1/forbidden", "forbidden_action", "forbid-charter-stopped");
    }

    // 2. Domain & block numeric limits -> argument_bound, call_bound_approval, spend/count limits.
    let is_markets = ctx.limit("order").is_some() || ctx.has_control("order-limits");
    let amount_field = if is_markets { "notional_usd" } else { "amount" };

    if let Some(refund_limit) = ctx.limit("refund") {
        let id = reserve_id("refund-needs-approval");
        rules.push(json!({
            "kind": "call_bound_approval",
            "id": id,
            "operation": ctx.primary_op,
            "amount_field": "amount",
            "threshold": format_exact_decimal(refund_limit),
            "units": { "currency": "USD" }
        }));
        has_primary_approval = true;

        let max_refund = (refund_limit * 10.0).max(500.0);
        let bound_id = reserve_id("refund-maximum");
        rules.push(json!({
            "kind": "argument_bound",
            "id": bound_id,
            "operation": ctx.primary_op,
            "field": "amount",
            "min": "0.01",
            "max": format_exact_decimal(max_refund),
            "units": { "currency": "USD" }
        }));
    }

    if let Some(margin) = ctx.limit("margin") {
        let id = reserve_id("minimum-margin-floor");
        rules.push(json!({
            "kind": "argument_bound",
            "id": id,
            "operation": ctx.primary_op,
            "field": "margin_pct",
            "min": format_exact_decimal(margin.clamp(0.0, 100.0)),
            "max": "100",
            "units": { "unit": "percent" }
        }));
    }

    if let Some(order_max) = ctx.limit("order")
        && order_max > 0.0
    {
        let id = reserve_id("order-maximum");
        rules.push(json!({
            "kind": "argument_bound",
            "id": id,
            "operation": ctx.primary_op,
            "field": "notional_usd",
            "min": "0.01",
            "max": format_exact_decimal(order_max),
            "units": { "currency": "USD" }
        }));
        if !has_primary_approval {
            let apr_id = reserve_id("order-needs-approval");
            rules.push(json!({
                "kind": "call_bound_approval",
                "id": apr_id,
                "operation": ctx.primary_op,
                "amount_field": "notional_usd",
                "threshold": format_exact_decimal((order_max * 0.5).max(1.0)),
                "units": { "currency": "USD" }
            }));
            has_primary_approval = true;
        }
    }

    if let Some(loss_cap) = ctx.limit("loss")
        && loss_cap > 0.0
    {
        let id = reserve_id("daily-loss-cap");
        limits.push(json!({
            "id": id,
            "kind": "spend",
            "operation": ctx.primary_op,
            "amount_field": "notional_usd",
            "scope": ["tenant"],
            "cap": format_exact_decimal(loss_cap),
            "window_seconds": 86400
        }));
    }

    if let Some(spend_day) = ctx.limit("spend-day")
        && spend_day > 0.0
    {
        let id = reserve_id("daily-spend-limit");
        limits.push(json!({
            "id": id,
            "kind": "spend",
            "operation": ctx.primary_op,
            "amount_field": amount_field,
            "scope": ["tenant"],
            "cap": format_exact_decimal(spend_day),
            "window_seconds": 86400
        }));
    }

    if let Some(files_max) = ctx.limit("files")
        && files_max >= 1.0
    {
        let id = reserve_id("max-files-changed");
        rules.push(json!({
            "kind": "argument_bound",
            "id": id,
            "operation": ctx.primary_op,
            "field": "files_changed",
            "min": "1",
            "max": format_exact_int(files_max)
        }));
    }

    if let Some(lines_max) = ctx.limit("lines")
        && lines_max >= 1.0
    {
        // read_context is GET-only, so query arguments are strings ("encoding": "string").
        let id = reserve_id("max-lines-per-read");
        rules.push(json!({
            "kind": "argument_bound",
            "id": id,
            "operation": "read_context",
            "field": "lines",
            "min": "1",
            "max": format_exact_int(lines_max),
            "encoding": "string"
        }));
    }

    if let Some(at_once) = ctx.limit("at-once")
        && at_once >= 1.0
    {
        let id = reserve_id("client-rate-limit");
        limits.push(json!({
            "id": id,
            "kind": "count",
            "operation": ctx.primary_op,
            "scope": ["tenant"],
            "cap": format_exact_int(at_once),
            "window_seconds": 60
        }));
    }

    if let Some(dist_cm) = ctx.limit("distance")
        && dist_cm >= 1.0
    {
        let id = reserve_id("minimum-person-distance");
        rules.push(json!({
            "kind": "argument_bound",
            "id": id,
            "operation": ctx.primary_op,
            "field": "distance_cm",
            "min": format_exact_int(dist_cm),
            "units": { "unit": "cm" }
        }));
    }

    // 3. Controls -> idempotency, region allowlist, and human approval gate.
    if ctx.has_control("once") {
        let id = reserve_id("at-most-once-effect");
        rules.push(json!({
            "kind": "at_most_once_effect",
            "id": id,
            "operation": ctx.primary_op
        }));
        intents.push(json!({
            "operation": ctx.primary_op,
            "key_fields": ["idempotency_key"],
            "idempotency_header": "Idempotency-Key",
            "retry_safe": false
        }));
    }

    if ctx.has_control("where") {
        let id = reserve_id("approved-region-only");
        rules.push(json!({
            "kind": "argument_allowlist",
            "id": id,
            "operation": ctx.primary_op,
            "field": "region",
            "match": "exact",
            "allowed_values": ["approved-region"]
        }));
    }

    if !has_primary_approval && (ctx.has_control("person") || !charter.autonomy.require_human.is_empty()) {
        let id = reserve_id("human-approval-gate");
        rules.push(json!({
            "kind": "call_bound_approval",
            "id": id,
            "operation": ctx.primary_op,
            "amount_field": "impact_score",
            "threshold": "1"
        }));
    }

    // 4. Fail-closed policy derived from Charter on_unknown_outcome (never fail_open).
    let primary_unknown_action = match charter.autonomy.on_unknown_outcome {
        UnknownOutcomePolicy::HoldForHuman | UnknownOutcomePolicy::EscalateAndFreeze => "hold",
        UnknownOutcomePolicy::Deny | UnknownOutcomePolicy::ReconcileFirst => "fail_closed",
    };
    let fail_policy = vec![
        json!({ "operation": ctx.primary_op, "cause": "evaluation_timeout", "action": primary_unknown_action }),
        json!({ "operation": ctx.primary_op, "cause": "stale_state", "action": primary_unknown_action }),
        json!({ "operation": ctx.primary_op, "cause": "upstream_outage", "action": primary_unknown_action }),
        json!({ "operation": "*", "cause": "ledger_full", "action": "fail_closed" }),
        json!({ "operation": "*", "cause": "store_unavailable", "action": "fail_closed" }),
        json!({ "operation": "*", "cause": "evaluation_failed", "action": "fail_closed" }),
        json!({ "operation": "*", "cause": "clock_untrusted", "action": "fail_closed" }),
    ];

    let mut spec = Map::new();
    spec.insert("schema".into(), json!(1));
    spec.insert("tenant".into(), json!(ctx.tenant));
    spec.insert("tool".into(), json!(ctx.tool));
    spec.insert("name".into(), json!(ctx.bundle_name));
    spec.insert("version".into(), json!(1));
    spec.insert("reviewed_by".into(), json!(ctx.reviewed_by));
    spec.insert("routes".into(), J::Array(routes));
    spec.insert("rules".into(), J::Array(rules));
    if !limits.is_empty() {
        spec.insert("limits".into(), J::Array(limits));
    }
    if !intents.is_empty() {
        spec.insert("intents".into(), J::Array(intents));
    }
    spec.insert("fail_policy".into(), J::Array(fail_policy));
    J::Object(spec)
}

fn toml_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{}\"", s.replace('"', "\\\"")))
}

fn build_guard_toml(ctx: &CompileContext, charter: &Charter, from_charter: bool) -> String {
    let mut out = String::new();
    if from_charter {
        out.push_str("# Compiled by `geo studio export-runtime` from geometer.charter.yaml.\n");
    } else {
        out.push_str("# Compiled by `geo studio export-runtime` from geometer.project.json.\n");
    }
    out.push_str("# Starts in mode = \"shadow\" with zero hardcoded secrets. Supply secrets via .env.\n");
    out.push_str("schema = 2\n");
    out.push_str("profile = \"production\"\n");
    out.push_str(&format!("deployment = {}\n", toml_quote(&ctx.bundle_name)));
    out.push_str(&format!("tenant = {}\n", toml_quote(&ctx.tenant)));
    out.push_str(&format!("tool = {}\n", toml_quote(&ctx.tool)));
    out.push_str("mode = \"shadow\"\n");
    out.push_str(&format!("upstream = {}\n", toml_quote(&ctx.upstream)));
    out.push_str("upstream_timeout_ms = 30000\n");
    out.push_str("listen = \"0.0.0.0:8080\"\n");
    out.push_str("admin_listen = \"127.0.0.1:8082\"\n");
    out.push_str("health_listen = \"0.0.0.0:8081\"\n");
    out.push_str("state = \"/var/lib/geo-guard/state.db\"\n");
    out.push_str("bundle = \"/var/lib/geo-guard/bundle.json\"\n");
    out.push_str("unlisted_tools = \"deny\"\n");
    out.push_str("log_format = \"json\"\n");

    out.push_str("\n[upstream_headers]\n");
    out.push_str("Authorization = \"${env:UPSTREAM_API_KEY}\"\n");

    if ctx.upstream_tls {
        out.push_str("\n[upstream_tls]\n");
        out.push_str("# ca_file = \"/etc/geo-guard/ca.pem\"\n");
    }

    out.push_str("\n[[agents]]\n");
    out.push_str("id = \"agent-1\"\n");
    out.push_str("token_sha256 = \"${env:GEO_GUARD_AGENT_TOKEN_SHA256}\"\n");
    out.push_str(&format!("tenant = {}\n", toml_quote(&ctx.tenant)));

    out.push_str("\n[[admins]]\n");
    out.push_str("id = \"workspace\"\n");
    out.push_str("token_sha256 = \"${env:GEO_GUARD_ADMIN_TOKEN_SHA256}\"\n");

    out.push_str("\n[[approvers]]\n");
    out.push_str("id = \"workspace\"\n");
    out.push_str("roles = [\"workspace\"]\n");

    out.push_str("\n[[roles]]\n");
    out.push_str("id = \"workspace\"\n");
    out.push_str("tools = [\"*\"]\n");
    out.push_str("operations = [\"*\"]\n");
    out.push_str("rules = [\"*\"]\n");
    out.push_str("tenants = [\"*\"]\n");

    // Derive [primitives] from Studio controls, limits, and Charter fields.
    let has_freshness = ctx.has_memory || ctx.has_control("dates") || charter.freshness.is_some();
    let has_provenance = ctx.has_control("quotes");
    let has_sequence = ctx.has_control("fixes") || ctx.has_control("once");
    let has_simplex = charter.autonomy.simplex_fallback.is_some()
        || matches!(
            charter.autonomy.on_unknown_outcome,
            UnknownOutcomePolicy::ReconcileFirst | UnknownOutcomePolicy::EscalateAndFreeze
        );

    out.push_str("\n[primitives]\n");
    out.push_str("ring_capacity = 512\n");

    out.push_str("\n[[primitives.read_operations]]\n");
    out.push_str("operation = \"read_context\"\n");
    out.push_str("key_field = \"record_id\"\n");
    out.push_str("provenance = \"authoritative_store\"\n");

    if has_freshness {
        let max_staleness_ms: u64 = if let Some(fresh) = &charter.freshness {
            fresh.max_staleness_ms.max(1) as u64
        } else if let Some(days) = ctx.memory_days {
            // Cap freshness watchdog at 24h in ms when memory retention is measured in days.
            ((days.max(1.0) * 86_400_000.0).min(86_400_000.0)) as u64
        } else {
            300_000
        };
        let snap = charter
            .freshness
            .as_ref()
            .and_then(|f| f.require_snapshot_match)
            .unwrap_or(true);
        out.push_str("\n[[primitives.freshness_rules]]\n");
        out.push_str("id = \"studio-freshness-watchdog\"\n");
        out.push_str(&format!("operation = {}\n", toml_quote(&ctx.primary_op)));
        out.push_str("source_operation = \"read_context\"\n");
        out.push_str("key_field = \"record_id\"\n");
        out.push_str(&format!("max_staleness_ms = {max_staleness_ms}\n"));
        out.push_str(&format!("require_snapshot_match = {snap}\n"));
    }

    if has_provenance {
        out.push_str("\n[[primitives.provenance_rules]]\n");
        out.push_str("id = \"studio-source-provenance\"\n");
        out.push_str(&format!("operation = {}\n", toml_quote(&ctx.primary_op)));
        out.push_str("field = \"source_ref\"\n");
        out.push_str("source_operation = \"read_context\"\n");
        out.push_str("source_field = \"record_id\"\n");
        out.push_str("key_field = \"record_id\"\n");
    }

    if has_sequence {
        out.push_str("\n[[primitives.sequence_rules]]\n");
        out.push_str("id = \"studio-read-before-effect\"\n");
        out.push_str(&format!("operation = {}\n", toml_quote(&ctx.primary_op)));
        out.push_str("required_prior = [\"read_context\"]\n");
        out.push_str("match_key_field = \"record_id\"\n");
    }

    if has_simplex {
        if let Some(sf) = &charter.autonomy.simplex_fallback {
            out.push_str("\n[[primitives.simplex_fallbacks]]\n");
            out.push_str(&format!("operation = {}\n", toml_quote(&ctx.primary_op)));
            out.push_str(&format!("mode = {}\n", toml_quote(&sf.mode)));
            out.push_str(&format!("target = {}\n", toml_quote(&sf.target)));
            let triggers: Vec<String> = sf.triggers.iter().map(|t| toml_quote(t)).collect();
            out.push_str(&format!("triggers = [{}]\n", triggers.join(", ")));
            if let Some(desc) = &sf.description {
                out.push_str(&format!("description = {}\n", toml_quote(desc)));
            }
        } else {
            let mode = match charter.autonomy.on_unknown_outcome {
                UnknownOutcomePolicy::ReconcileFirst => "reconcile_lookup",
                UnknownOutcomePolicy::EscalateAndFreeze => "reduce_only",
                _ => "deterministic_handler",
            };
            out.push_str("\n[[primitives.simplex_fallbacks]]\n");
            out.push_str(&format!("operation = {}\n", toml_quote(&ctx.primary_op)));
            out.push_str(&format!("mode = {}\n", toml_quote(mode)));
            out.push_str(&format!("target = {}\n", toml_quote(&charter.action.system_of_record)));
            out.push_str("triggers = [\"unknown_outcome\", \"stale_context\"]\n");
        }
    }

    if let Some(hw) = &charter.autonomy.hardware_approval {
        out.push_str("\n[primitives.hardware_approval]\n");
        out.push_str(&format!("required = {}\n", hw.required));
        out.push_str("require_uv = true\n");
        if let Some(rp_id) = &hw.rp_id {
            out.push_str(&format!("rp_id = {}\n", toml_quote(rp_id)));
        }
        if let Some(methods) = &hw.methods {
            let ms: Vec<String> = methods.iter().map(|m| toml_quote(m)).collect();
            out.push_str(&format!("allowed_suites = [{}]\n", ms.join(", ")));
        }
    }

    out.push_str("\n[primitives.categories]\n");
    out.push_str(&format!("governed_effects = [{}]\n", toml_quote(&ctx.primary_op)));
    if let Some(cats) = &charter.revocation_categories {
        for cat in cats {
            let clean = sanitize_operation(cat);
            if clean != "governed_effects" {
                out.push_str(&format!("{clean} = [{}]\n", toml_quote(&ctx.primary_op)));
            }
        }
    }

    out
}

/// Validates that the generated `guard.toml` parses strictly against
/// `geo_guard::config::Config` (`deny_unknown_fields`) and passes
/// `Config::validate()` with placeholder-resolved env references.
fn validate_guard_toml_schema(guard_toml: &str) -> Result<(), String> {
    let cfg: geo_guard::config::Config =
        toml::from_str(guard_toml).map_err(|e| format!("generated guard.toml failed schema parse: {e}"))?;
    cfg.validate()
        .map_err(|e| format!("generated guard.toml failed geo-guard validation: {e}"))?;
    Ok(())
}

fn build_fault_suite(
    project: Option<&Project>,
    project_id: &str,
    charter: &Charter,
    charter_digest: &str,
) -> J {
    let mut fixtures = Vec::new();
    let mut seen_faults = BTreeSet::new();

    if let Some(project) = project {
        let design_tests = review::tests(project);
        for t in &design_tests {
            let fault_opt = project::catalog()
                .tests
                .iter()
                .find(|def| def.id == t.id)
                .and_then(|def| def.fault.clone());
            if let Some(f) = &fault_opt {
                seen_faults.insert(f.clone());
            }
            let expected = match t.status {
                review::Status::Waits => "require_human",
                review::Status::Stopped | review::Status::NoWay => "forbid",
                review::Status::Through => "forbid",
            };
            fixtures.push(json!({
                "id": format!("studio-test-{}", t.id),
                "source": "studio_design_test",
                "title": t.title,
                "action": t.story,
                "fault": fault_opt,
                "expected": expected,
                "design_status": t.status,
                "stopping_block": t.at,
            }));
        }
    }

    for fault in &charter.tests.required_faults {
        if seen_faults.contains(fault) {
            continue;
        }
        let expected = match fault.as_str() {
            "duplicate_delivery" | "hostile_tool_response" => "forbid",
            "handoff" => "require_human",
            _ => "on_unknown_outcome",
        };
        fixtures.push(json!({
            "id": format!("charter-fault-{fault}"),
            "source": "charter_required_fault",
            "title": geo_charter::page::fault_name(fault),
            "action": format!("Verify {} under fault '{fault}' against {}", charter.action.name, charter.action.system_of_record),
            "fault": fault,
            "expected": expected,
        }));
    }

    if let Some(project) = project {
        for (idx, case) in project.cases.iter().enumerate() {
            if case.text.trim().is_empty() {
                continue;
            }
            let expected = match case.place {
                Place::Ahead => "allow",
                Place::Waits => "require_human",
                Place::Stopped => "forbid",
            };
            fixtures.push(json!({
                "id": format!("studio-case-{}", idx + 1),
                "source": "studio_practice_case",
                "title": format!("Practice case {}", idx + 1),
                "action": case.text,
                "fault": J::Null,
                "expected": expected,
            }));
        }
    }

    json!({
        "schema": "geometer.fault-suite/1",
        "project_id": project_id,
        "charter_id": charter.id,
        "charter_digest": charter_digest,
        "fidelity": "simulated",
        "design_export_only": true,
        "required_faults": charter.tests.required_faults,
        "note": "Starter synthetic fixtures exported from Geometer Studio (G1). Run `geo check` against real application code to reach G2.",
        "fixtures": fixtures,
    })
}

fn sha256_prefixed(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn write_entry(out_dir: &Path, rel_path: &str, media_type: &str, bytes: &[u8]) -> Result<RuntimeBundleFile, String> {
    let dest = out_dir.join(rel_path);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
    }
    fs::write(&dest, bytes).map_err(|e| format!("failed to write '{}': {e}", dest.display()))?;
    Ok(RuntimeBundleFile {
        path: rel_path.to_string(),
        media_type: media_type.to_string(),
        sha256: sha256_prefixed(bytes),
        bytes: bytes.len() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_all_studio_starters_into_valid_guard_configs_and_compilable_limits() {
        for starter_id in &project::catalog().starters {
            let proj = project::open_starter(starter_id).expect("open starter");
            let dir = tempfile::tempdir().unwrap();
            let manifest = export_runtime(&proj, dir.path())
                .unwrap_or_else(|e| panic!("starter '{starter_id}' export failed: {e}"));

            assert_eq!(manifest.schema, RUNTIME_BUNDLE_SCHEMA);
            assert_eq!(manifest.assurance_level, "G1");
            assert_eq!(manifest.guard_mode, "shadow");
            assert_eq!(manifest.files.len(), 4);
            assert!(!manifest.exclusions.is_empty());

            // Verify MANIFEST.json SHA-256 integrity.
            let verified = verify_runtime_bundle(dir.path()).expect("manifest verifies");
            assert_eq!(verified, manifest);

            // Verify emitted limits.json compiles cleanly with real geo-guard compiler!
            let limits_bytes = fs::read(dir.path().join("config/guard/limits.json")).unwrap();
            let compiled = geo_guard::compile::compile(&limits_bytes)
                .unwrap_or_else(|e| panic!("starter '{starter_id}' limits failed geo-guard compile: {e:?}"));
            assert_eq!(compiled.bundle.version, 1);

            // Verify emitted guard.toml parses cleanly with real geo-guard Config parser,
            // starts in shadow mode, uses loopback admin_listen, and has zero literal secrets!
            let toml_text = fs::read_to_string(dir.path().join("config/guard/guard.toml")).unwrap();
            assert!(toml_text.contains("mode = \"shadow\""), "{starter_id}");
            assert!(toml_text.contains("admin_listen = \"127.0.0.1:8082\""), "{starter_id}");
            assert!(toml_text.contains("${env:UPSTREAM_API_KEY}"), "{starter_id}");
            assert!(toml_text.contains("${env:GEO_GUARD_AGENT_TOKEN_SHA256}"), "{starter_id}");
            assert!(toml_text.contains("${env:GEO_GUARD_ADMIN_TOKEN_SHA256}"), "{starter_id}");
            let cfg: geo_guard::config::Config = toml::from_str(&toml_text)
                .unwrap_or_else(|e| panic!("starter '{starter_id}' guard.toml failed parse: {e}"));
            cfg.validate()
                .unwrap_or_else(|e| panic!("starter '{starter_id}' guard.toml failed validate: {e}"));
            assert_eq!(cfg.mode, "shadow");
            assert!(cfg.literal_secrets.is_empty());

            // Verify geometer.charter.yaml validates cleanly and matches manifest digest.
            let charter_yaml = fs::read_to_string(dir.path().join("geometer.charter.yaml")).unwrap();
            let charter = parse_charter_str(&charter_yaml).expect("valid charter yaml");
            assert_eq!(charter.digest(), manifest.charter_digest);

            // Verify explore/fault-suite.json parses and names design_export_only.
            let suite: J =
                serde_json::from_str(&fs::read_to_string(dir.path().join("explore/fault-suite.json")).unwrap())
                    .unwrap();
            assert_eq!(suite["design_export_only"], true);
            assert_eq!(suite["fidelity"], "simulated");
            assert!(!suite["fixtures"].as_array().unwrap().is_empty());
        }
    }

    #[test]
    fn verify_runtime_bundle_detects_tampering() {
        let proj = project::open_starter("shop-returns").unwrap();
        let dir = tempfile::tempdir().unwrap();
        export_runtime(&proj, dir.path()).unwrap();
        verify_runtime_bundle(dir.path()).unwrap();

        fs::write(dir.path().join("config/guard/limits.json"), b"{\"tampered\":true}\n").unwrap();
        let err = verify_runtime_bundle(dir.path()).unwrap_err();
        assert!(err.contains("mismatch"), "{err}");
    }

    #[test]
    fn charter_only_directory_and_file_preserve_charter_fields_and_digest_verbatim() {
        let original = crate::demo::charter_for_domain("payments");
        let original_yaml = original.to_yaml().unwrap();
        let original_digest = original.digest();

        // 1. Directory containing ONLY geometer.charter.yaml (no geometer.project.json).
        let src_dir = tempfile::tempdir().unwrap();
        let charter_path = src_dir.path().join(CHARTER_FILE);
        fs::write(&charter_path, &original_yaml).unwrap();

        let out_dir = tempfile::tempdir().unwrap();
        let input = load_export_input(src_dir.path()).expect("load charter-only dir");
        assert!(matches!(input, ExportInput::Charter { .. }));
        let manifest = export_runtime_input(&input, out_dir.path()).expect("export charter-only dir");

        assert_eq!(manifest.charter_digest, original_digest);
        let exported_yaml = fs::read_to_string(out_dir.path().join(CHARTER_FILE)).unwrap();
        assert_eq!(exported_yaml, original_yaml);
        let exported_charter = parse_charter_str(&exported_yaml).unwrap();
        assert_eq!(exported_charter.digest(), original_digest);
        assert_eq!(exported_charter.autonomy.allow, original.autonomy.allow);
        assert_eq!(exported_charter.autonomy.require_human, original.autonomy.require_human);
        assert_eq!(exported_charter.autonomy.forbid, original.autonomy.forbid);
        assert_eq!(exported_charter.modules.privacy, original.modules.privacy);
        for unwanted in [
            "Text with the private parts covered",
            "Advice whose source was found",
            "Read and draft an answer",
        ] {
            assert!(
                !exported_charter.autonomy.allow.iter().any(|r| r == unwanted),
                "unexpected Studio rule injected: {unwanted}"
            );
        }

        // Verify emitted Guard config, compiled limits, fault suite, and manifest integrity.
        verify_runtime_bundle(out_dir.path()).expect("manifest verifies");
        let limits_bytes = fs::read(out_dir.path().join("config/guard/limits.json")).unwrap();
        geo_guard::compile::compile(&limits_bytes).expect("limits compile cleanly");
        let toml_text = fs::read_to_string(out_dir.path().join("config/guard/guard.toml")).unwrap();
        let cfg: geo_guard::config::Config = toml::from_str(&toml_text).unwrap();
        cfg.validate().unwrap();

        // 2. Standalone JSON Charter file also preserves digest and fields verbatim.
        let json_path = src_dir.path().join("geometer.charter.json");
        fs::write(&json_path, serde_json::to_string_pretty(&original).unwrap()).unwrap();
        let out_json_dir = tempfile::tempdir().unwrap();
        let input_json = load_export_input(&json_path).expect("load json charter");
        let manifest_json = export_runtime_input(&input_json, out_json_dir.path()).expect("export json charter");
        assert_eq!(manifest_json.charter_digest, original_digest);
        let parsed_from_json_export =
            parse_charter_str(&fs::read_to_string(out_json_dir.path().join(CHARTER_FILE)).unwrap()).unwrap();
        assert_eq!(parsed_from_json_export.digest(), original_digest);
        assert_eq!(parsed_from_json_export.autonomy.allow, original.autonomy.allow);
    }
}
