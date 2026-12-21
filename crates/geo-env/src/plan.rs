//! Environment planning (architecture §5.1, plan R3 "Discovery").
//!
//! Sources, in order of authority:
//! 1. The project's Compose model, normalized by `docker compose config`
//!    (interpolation, .env, overrides, profiles, extends). It is run with a
//!    scrubbed environment so the user's shell variables and secrets never
//!    enter a stored plan; unresolved variables become gaps.
//! 2. Otherwise, configuration URLs (.env files) and client libraries in
//!    manifests, which give service identity but not version (assumed and
//!    reported as a gap).
//!
//! Translation rules (architecture §3.1, §15): bind mounts of project paths
//! become snapshot copies; host paths and the container daemon socket are
//! refused; host networking, privileges, devices and capabilities are
//! dropped; published host ports are never published. Every such change is a
//! recorded fact or gap. Service identity is the Compose service name; the
//! recipe is chosen from the image repository only.

use crate::recipes::{self, Recipe, match_image, split_image, version_of};
use anyhow::{Context, Result};
use geo_contracts::*;
use serde_json::Value as J;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

pub const ANALYZER: &str = concat!("geo-env/", env!("CARGO_PKG_VERSION"));
pub const COMPOSE_FILES: &[&str] = &["compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"];

fn fact(kind: &str, detail: impl Into<String>, path: &str, confidence: Confidence) -> Fact {
    Fact {
        kind: kind.into(),
        detail: detail.into(),
        span: SourceSpan { path: path.into(), line: None },
        analyzer: ANALYZER.into(),
        confidence,
    }
}

fn id(s: &str) -> Id {
    let c: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' }).collect();
    Id::new(c.trim_start_matches(|c: char| !c.is_ascii_alphanumeric()).to_string())
        .unwrap_or_else(|_| Id::new("svc").unwrap())
}

struct Gaps(Vec<Gap>);

impl Gaps {
    fn add(
        &mut self,
        capability: Capability,
        subject: impl Into<String>,
        reason: impl Into<String>,
        needs_human: bool,
    ) {
        let n = self.0.len() + 1;
        self.0.push(Gap {
            id: id(&format!("env-gap-{n}")),
            capability,
            subject: subject.into(),
            reason: reason.into(),
            needs_human,
        });
    }
}

/// Normalize the project's Compose model. Returns (model, compose file, warnings).
pub fn normalize_compose(root: &Path) -> Result<Option<(J, String, Vec<String>)>> {
    normalize_compose_in(root, None)
}

/// Normalize a Compose model. With `declarations` (an external `.geometer/`
/// directory for a project Geometer must not modify) holding a Compose file,
/// that file is the model and the project root is its project directory, so
/// build contexts and relative paths still resolve inside the project.
pub fn normalize_compose_in(root: &Path, declarations: Option<&Path>) -> Result<Option<(J, String, Vec<String>)>> {
    let external = declarations.and_then(|d| COMPOSE_FILES.iter().map(|f| d.join(f)).find(|p| p.is_file()));
    let file = match &external {
        Some(p) => p.to_string_lossy().into_owned(),
        None => match COMPOSE_FILES.iter().find(|f| root.join(f).is_file()) {
            Some(f) => f.to_string(),
            None => return Ok(None),
        },
    };
    let docker_config = std::env::var("DOCKER_CONFIG")
        .unwrap_or_else(|_| format!("{}/.docker", std::env::var("HOME").unwrap_or_default()));
    let mut cmd = Command::new(std::env::var("GEO_DOCKER").unwrap_or_else(|_| "docker".into()));
    cmd.current_dir(root)
        // Scrubbed: only what the CLI needs to find its plugins and context.
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin:/opt/homebrew/bin")
        .env("DOCKER_CONFIG", docker_config)
        .arg("compose");
    if let Some(p) = &external {
        cmd.arg("-f").arg(p).arg("--project-directory").arg(root);
    }
    let out = cmd.args(["config", "--format", "json"]).output().context("docker compose config")?;
    let mut stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let mut stdout = out.stdout;
    let mut simulated = None;
    if !out.status.success() {
        // An `env_file` the project does not keep (it ships `.env.example`): read the model with the example's keys and
        // simulated values, never a real secret, and say so.
        let compose_path = external.clone().unwrap_or_else(|| root.join(&file));
        match simulated_env_model(root, &compose_path, &stderr, external.is_some()) {
            Some((out2, note)) if out2.status.success() => {
                stdout = out2.stdout;
                stderr = String::from_utf8_lossy(&out2.stderr).to_string();
                simulated = Some(note);
            }
            _ => anyhow::bail!("docker compose config failed for {file}: {}", stderr.trim()),
        }
    }
    let model: J = serde_json::from_slice(&stdout).context("compose config output")?;
    let mut warnings: Vec<String> =
        stderr.lines().filter(|l| l.contains("variable is not set")).map(|l| l.trim().to_string()).collect();
    warnings.extend(simulated.map(|n| format!("{SIMULATED_ENV}{n}")));
    Ok(Some((model, file, warnings)))
}

/// Marks a warning that is a plain note (not an unresolved variable): the Compose model was read with simulated values.
pub const SIMULATED_ENV: &str = "simulated env: ";

/// A simulated value for a key of an example environment file: the example's own value when it is a plain setting,
/// a value of the same shape when it is a secret (so a project that checks the prefix of its key still starts), never
/// anything from the host.
pub fn simulated_value(key: &str, example: &str) -> String {
    let v = example.split(" #").next().unwrap_or("").trim().trim_matches(['"', '\'']).to_string();
    let k = key.to_ascii_uppercase();
    let secret = ["KEY", "TOKEN", "SECRET", "PASSWORD", "CERT"].iter().any(|w| k.contains(w));
    if !secret {
        return if v.contains("${") || v.contains("...") { String::new() } else { v };
    }
    if v.is_empty() {
        return String::new();
    }
    for prefix in ["sk_test_", "rk_test_", "pk_test_", "sk-proj-", "sk-ant-", "sk-"] {
        if v.starts_with(prefix) {
            return format!("{prefix}geometer0000000000000000");
        }
    }
    "geometer-simulated-secret".into()
}

/// `docker compose config` again for a project whose Compose file names an `env_file` that is not there while a
/// `<name>.example` is. The Compose file is rewritten into a temporary directory with the missing files pointing at
/// generated ones (the example's keys, simulated values); the project's own files are not touched. Returns the output
/// and a plain sentence saying what was simulated.
fn simulated_env_model(
    root: &Path,
    compose: &Path,
    stderr: &str,
    external: bool,
) -> Option<(std::process::Output, String)> {
    if !stderr.to_ascii_lowercase().contains("env file") {
        return None;
    }
    let text = std::fs::read_to_string(compose).ok()?;
    let tag = {
        use sha2::Digest as _;
        hex::encode(&sha2::Sha256::digest(root.to_string_lossy().as_bytes())[..6])
    };
    let dir = std::env::temp_dir().join(format!("geo-sim-env-{tag}"));
    std::fs::create_dir_all(&dir).ok()?;
    let mut simulated: Vec<String> = vec![];
    let mut keys = 0usize;
    let mut rewritten = String::new();
    for line in text.lines() {
        let t = line.trim();
        let name = t
            .strip_prefix("- ")
            .or_else(|| t.strip_prefix("env_file:"))
            .or_else(|| t.strip_prefix("path:"))
            .map(|n| n.trim().trim_matches(['"', '\'']))
            .filter(|n| n.starts_with('.') && n.contains("env") && !n.contains(' '));
        let Some(name) = name else {
            rewritten.push_str(line);
            rewritten.push('\n');
            continue;
        };
        let have = root.join(name);
        let example = root.join(format!("{name}.example"));
        if have.is_file() || !example.is_file() {
            rewritten.push_str(line);
            rewritten.push('\n');
            continue;
        }
        let mut out = String::new();
        for l in std::fs::read_to_string(&example).ok()?.lines() {
            let l = l.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            let Some((k, v)) = l.split_once('=') else { continue };
            out.push_str(&format!("{}={}\n", k.trim(), simulated_value(k.trim(), v)));
            keys += 1;
        }
        let target = dir.join(name.trim_start_matches('.').replace('/', "_"));
        std::fs::write(&target, out).ok()?;
        let indent = &line[..line.len() - line.trim_start().len()];
        let lead = if t.starts_with("- ") {
            "- "
        } else if t.starts_with("path:") {
            "path: "
        } else {
            "env_file: "
        };
        rewritten.push_str(&format!("{indent}{lead}{}\n", target.display()));
        simulated.push(name.to_string());
    }
    if simulated.is_empty() {
        return None;
    }
    let main = dir.join("compose.yaml");
    std::fs::write(&main, rewritten).ok()?;
    let docker_config = std::env::var("DOCKER_CONFIG")
        .unwrap_or_else(|_| format!("{}/.docker", std::env::var("HOME").unwrap_or_default()));
    let mut cmd = Command::new(std::env::var("GEO_DOCKER").unwrap_or_else(|_| "docker".into()));
    cmd.current_dir(root)
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin:/opt/homebrew/bin")
        .env("DOCKER_CONFIG", docker_config)
        .arg("compose")
        .arg("-f")
        .arg(&main);
    // Naming a file turns off the automatic merge of the override file; keep it.
    if !external
        && let Some(o) = [
            "compose.override.yaml",
            "compose.override.yml",
            "docker-compose.override.yaml",
            "docker-compose.override.yml",
        ]
        .iter()
        .map(|f| root.join(f))
        .find(|p| p.is_file())
    {
        cmd.arg("-f").arg(o);
    }
    cmd.arg("--project-directory").arg(root).args(["config", "--format", "json"]);
    let out = cmd.output().ok()?;
    let note = format!(
        "the Compose file names {} but the project has only the example file(s); Geometer read the Compose model with the {keys} keys of the example and simulated values (nothing from your computer, no real secret)",
        simulated.join(", ")
    );
    Some((out, note))
}

fn capabilities(kind: ServiceKind, reset: ResetMethod, svc: &str) -> Vec<CapabilityObservation> {
    let c = |capability, status, attachment, limitations: Vec<&str>| CapabilityObservation {
        capability,
        status,
        scope: svc.to_string(),
        attachment,
        operations: vec![],
        limitations: limitations.into_iter().map(String::from).collect(),
        witness: None,
    };
    let reset_limits = match (kind, reset) {
        (ServiceKind::Opaque, _) => {
            vec!["no state projection: reset is recreate and cannot be verified beyond a fresh container"]
        }
        (ServiceKind::Application, _) => vec!["process memory is cleared by recreating the process, not observed"],
        _ => vec![],
    };
    vec![
        c(Capability::Environment, CapabilityStatus::Implemented, AttachmentMode::External, vec![]),
        c(Capability::Reset, CapabilityStatus::Implemented, AttachmentMode::External, reset_limits),
        c(
            Capability::Observe,
            CapabilityStatus::Unsupported,
            AttachmentMode::External,
            vec!["no boundary observation for this service yet (R4)"],
        ),
        c(
            Capability::Schedule,
            CapabilityStatus::Unsupported,
            AttachmentMode::External,
            vec!["no before-effect control for this service (R6)"],
        ),
    ]
}

fn strs(v: &J) -> Vec<String> {
    match v {
        J::Array(a) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
        J::String(s) => vec!["sh".into(), "-c".into(), s.clone()],
        _ => vec![],
    }
}

/// Plan from a normalized Compose model. `declarations`: see [`normalize_compose_in`].
fn from_compose(
    root: &Path,
    declarations: Option<&Path>,
    model: &J,
    file: &str,
    warnings: Vec<String>,
    revision: ProjectRevision,
) -> Planned {
    let mut gaps = Gaps(vec![]);
    let mut secret_refs = vec![];
    let mut vault = Secrets::new();
    for w in warnings {
        match w.strip_prefix(SIMULATED_ENV) {
            Some(note) => gaps.add(Capability::Environment, file, format!("simulated settings: {note}"), false),
            None => gaps.add(
                Capability::Environment,
                file,
                format!("unresolved interpolation (the plan never uses your shell environment): {w}"),
                true,
            ),
        }
    }
    let root_s = root.to_string_lossy().to_string();
    let mut services = vec![];
    let empty = serde_json::Map::new();
    let svcs = model.get("services").and_then(|s| s.as_object()).unwrap_or(&empty);
    for (name, s) in svcs {
        let sid = id(name);
        let mut facts = vec![fact("compose_service", name.clone(), file, Confidence::Certain)];
        let image = s.get("image").and_then(|i| i.as_str()).unwrap_or("").to_string();
        let build = s.get("build");
        let (kind, recipe, version, confidence) = if build.is_some() {
            (ServiceKind::Application, None, "source".to_string(), Confidence::Certain)
        } else if let Some(r) = match_image(&image) {
            let (_, tag) = split_image(&image);
            match version_of(&tag) {
                Some(v) => (ServiceKind::Recipe, Some(r), v, Confidence::Certain),
                None => {
                    facts.push(fact(
                        "unpinned_image",
                        format!("{image}: no version tag; the image digest is pinned at provisioning"),
                        file,
                        Confidence::Certain,
                    ));
                    (
                        ServiceKind::Recipe,
                        Some(r),
                        if tag.is_empty() { "latest".into() } else { tag },
                        Confidence::Likely,
                    )
                }
            }
        } else {
            gaps.add(
                Capability::Reset,
                format!("{name} ({image})"),
                "no recipe for this image: provisioned as an opaque service (reset by recreate, no state projection, no observation or control)",
                false,
            );
            (ServiceKind::Opaque, None, split_image(&image).1, Confidence::Likely)
        };
        let mut env = BTreeMap::new();
        if let Some(e) = s.get("environment").and_then(|e| e.as_object()) {
            for (k, v) in e {
                match v {
                    J::String(x) => {
                        env.insert(k.clone(), x.clone());
                    }
                    J::Null => gaps.add(Capability::Environment, format!("{name}.{k}"), "environment variable passed through from the host shell is not provided (no host environment enters the plan)", true),
                    other => {
                        env.insert(k.clone(), other.to_string());
                    }
                }
            }
        }
        // Project-declared credentials leave the plan before anything records
        // it; recipe test credentials added below are Geometer's own values.
        protect(name, &mut env, file, &mut secret_refs, &mut vault);
        if let Some(r) = &recipe {
            // Fill only the credential the image needs in order to start, and
            // only when the project did not choose another auth mode.
            let required = match r.id.as_str() {
                "postgres" if !env.contains_key("POSTGRES_HOST_AUTH_METHOD") => Some("POSTGRES_PASSWORD"),
                "mysql"
                    if !env.contains_key("MYSQL_ALLOW_EMPTY_PASSWORD")
                        && !env.contains_key("MYSQL_RANDOM_ROOT_PASSWORD") =>
                {
                    Some("MYSQL_ROOT_PASSWORD")
                }
                _ => None,
            };
            if let Some(k) = required
                && !env.contains_key(k)
                && let Some(v) = r.default_env.get(k)
            {
                env.insert(k.to_string(), v.clone());
                facts.push(fact(
                    "default_credential",
                    format!("{k} set to a test-only value (not declared by the project)"),
                    file,
                    Confidence::Assumed,
                ));
            }
        }
        let mut copies = vec![];
        for v in s.get("volumes").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
            let ty = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
            let src = v.get("source").and_then(|t| t.as_str()).unwrap_or("").to_string();
            let target = v.get("target").and_then(|t| t.as_str()).unwrap_or("").to_string();
            match ty {
                "bind" if src.ends_with("docker.sock") => gaps.add(
                    Capability::Environment,
                    format!("{name} volume {src}"),
                    "the container daemon socket is never given to project services (architecture section 15); mount refused",
                    true,
                ),
                "bind" if src.starts_with(&root_s) => {
                    let rel = src[root_s.len()..].trim_start_matches('/').to_string();
                    let rel = if rel.is_empty() { ".".into() } else { rel };
                    facts.push(fact("bind_to_copy", format!("bind mount {rel} -> {target} becomes a snapshot copy (edits in the checkout are not seen)"), file, Confidence::Certain));
                    copies.push(CopySpec { source: rel, target });
                }
                "bind" => gaps.add(Capability::Environment, format!("{name} volume {src}"), "bind mount of a path outside the project is refused (host files never enter a sandbox)", true),
                "volume" => facts.push(fact("volume_ephemeral", format!("named volume {src} -> {target} is trial-scoped storage, recreated on reset"), file, Confidence::Certain)),
                _ => facts.push(fact("volume_other", format!("{ty} volume at {target}"), file, Confidence::Certain)),
            }
        }
        if s.get("ports").and_then(|p| p.as_array()).is_some_and(|p| !p.is_empty()) {
            facts.push(fact(
                "ports_not_published",
                "published host ports are dropped: services are reached by name on the trial network only",
                file,
                Confidence::Certain,
            ));
        }
        for (k, why) in [
            ("privileged", "privileged mode"),
            ("network_mode", "host/other network mode"),
            ("pid", "host PID namespace"),
            ("ipc", "shared IPC namespace"),
            ("cap_add", "added capabilities"),
            ("devices", "host devices"),
            ("userns_mode", "user namespace mode"),
        ] {
            if let Some(v) = s.get(k)
                && !(v.is_null() || v == &J::Bool(false) || v.as_array().is_some_and(|a| a.is_empty()))
            {
                gaps.add(
                    Capability::Environment,
                    format!("{name}.{k}"),
                    format!("{why} ({v}) is dropped; behaviour that depends on it is not reproduced"),
                    false,
                );
            }
        }
        let (mut ctx_rel, mut dockerfile, mut target) = (None, None, None);
        if let Some(b) = build {
            let c = b.get("context").and_then(|c| c.as_str()).unwrap_or(".");
            if c.starts_with(&root_s) {
                let r = c[root_s.len()..].trim_start_matches('/').to_string();
                ctx_rel = Some(if r.is_empty() { ".".into() } else { r });
            } else {
                gaps.add(
                    Capability::Environment,
                    format!("{name}.build.context"),
                    format!("build context {c} is outside the project"),
                    true,
                );
            }
            dockerfile = b.get("dockerfile").and_then(|d| d.as_str()).map(String::from);
            if let (Some(d), Some(ctx), Some(decl)) = (&dockerfile, &ctx_rel, declarations)
                && let Some(p) = declared_dockerfile(root, ctx, d, decl)
            {
                facts.push(fact(
                    "dockerfile_from_declarations",
                    format!("{d}: not in the project; the declarations provide {}", p.display()),
                    file,
                    Confidence::Certain,
                ));
                dockerfile = Some(p.to_string_lossy().into_owned());
            }
            target = b.get("target").and_then(|d| d.as_str()).map(String::from);
            for k in ["ssh", "secrets"] {
                if b.get(k).is_some_and(|v| !v.is_null()) {
                    gaps.add(
                        Capability::Environment,
                        format!("{name}.build.{k}"),
                        "build-time forwarding of host SSH agents or secrets is refused",
                        true,
                    );
                }
            }
            facts.push(fact(
                "build",
                format!("built from {} (prepare phase only)", ctx_rel.clone().unwrap_or_default()),
                file,
                Confidence::Certain,
            ));
        }
        let healthcheck = s.get("healthcheck").and_then(|h| h.get("test")).map(|t| {
            let v = strs(t);
            match v.first().map(String::as_str) {
                Some("CMD-SHELL") => vec!["sh".into(), "-c".into(), v[1..].join(" ")],
                Some("CMD") => v[1..].to_vec(),
                Some("NONE") => vec![],
                _ => v,
            }
        });
        let mut aliases = vec![name.clone()];
        if let Some(nets) = s.get("networks").and_then(|n| n.as_object()) {
            for (_, cfg) in nets {
                for a in cfg.get("aliases").and_then(|a| a.as_array()).cloned().unwrap_or_default() {
                    if let Some(a) = a.as_str()
                        && !aliases.iter().any(|x| x == a)
                    {
                        aliases.push(a.to_string());
                    }
                }
            }
            if nets.len() > 1 {
                facts.push(fact(
                    "networks_flattened",
                    format!("{} networks flattened into one trial network", nets.len()),
                    file,
                    Confidence::Certain,
                ));
            }
        }
        let depends_on: Vec<Id> = match s.get("depends_on") {
            Some(J::Object(o)) => o.keys().map(|k| id(k)).collect(),
            Some(J::Array(a)) => a.iter().filter_map(|x| x.as_str()).map(id).collect(),
            _ => vec![],
        };
        let reset = match (kind, recipe.as_ref().and_then(|r| r.targeted.as_deref())) {
            (ServiceKind::Recipe, Some("template_restore")) => ResetMethod::TemplateRestore,
            (ServiceKind::Recipe, Some("flush")) => ResetMethod::Flush,
            (ServiceKind::Recipe, Some("purge_queues")) => ResetMethod::PurgeQueues,
            _ => ResetMethod::Recreate,
        };
        services.push(ServiceSpec {
            id: sid.clone(),
            kind,
            recipe: recipe.as_ref().map(|r| id(&r.id)),
            image: image.clone(),
            version,
            confidence,
            build_context: ctx_rel,
            build_dockerfile: dockerfile,
            build_target: target,
            env,
            command: s.get("command").map(strs).unwrap_or_default(),
            entrypoint: s.get("entrypoint").map(strs).unwrap_or_default(),
            aliases,
            depends_on,
            copies,
            healthcheck: healthcheck.unwrap_or_default(),
            reset,
            capabilities: capabilities(kind, reset, name),
            facts,
        });
    }
    let env_id = id(&format!("env-{}", &revision.digest.hex()[..12]));
    let spec = EnvironmentSpec {
        id: env_id,
        revision,
        source: format!("compose:{file}"),
        services,
        bindings: vec![],
        secrets: secret_refs,
        tools: vec![],
        models: vec![],
        gaps: gaps.0,
    };
    Planned { spec, secrets: vault }
}

/// Secret values by SecretRef id. Held by the host outside plans and the
/// artifact store; Debug never prints values.
#[derive(Clone, Default, PartialEq)]
pub struct Secrets(pub BTreeMap<String, String>);

impl Secrets {
    pub fn new() -> Self {
        Secrets(BTreeMap::new())
    }
}

impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Secrets({:?} redacted)", self.0.keys().collect::<Vec<_>>())
    }
}

/// A plan whose spec holds only secret references, and the values they name.
pub struct Planned {
    pub spec: EnvironmentSpec,
    pub secrets: Secrets,
}

fn secret_id(parts: &[&str]) -> Id {
    let raw = parts.join(".");
    let clean: String =
        raw.chars().map(|c| if c.is_ascii_alphanumeric() || "._:/@+-".contains(c) { c } else { '_' }).collect();
    id(&clean)
}

/// Replace credentials in one service's env by references (Q49).
fn protect(
    service: &str,
    env: &mut BTreeMap<String, String>,
    file: &str,
    refs: &mut Vec<SecretRef>,
    vault: &mut Secrets,
) {
    use geo_contracts::redact::{is_secret_key, looks_like_credential, placeholder, split_url_password};
    for (k, v) in env.iter_mut() {
        if v.is_empty() || v.contains("${geo-secret:") {
            continue;
        }
        let location = format!("{file}: services.{service}.environment.{k}");
        if is_secret_key(k) || looks_like_credential(v) {
            let sid = secret_id(&[service, k]);
            vault.0.insert(sid.to_string(), std::mem::replace(v, placeholder(&sid)));
            refs.push(SecretRef { id: sid, origin: SecretOrigin::ProjectConfig, location });
        } else {
            let sid = secret_id(&[service, k, "password"]);
            if let Some((redacted, pw)) = split_url_password(v, &placeholder(&sid)) {
                *v = redacted;
                vault.0.insert(sid.to_string(), pw);
                refs.push(SecretRef {
                    id: sid,
                    origin: SecretOrigin::ProjectConfig,
                    location: format!("{location} (URL password)"),
                });
            }
        }
    }
}

/// URL-valued settings in the project's environment example files.
fn config_urls(root: &Path) -> Vec<(String, String, String)> {
    let mut out = vec![];
    for f in [".env", ".env.example", ".env.sample", ".env.test", ".env.dev", ".env.local.example", "env.example"] {
        let Ok(text) = std::fs::read_to_string(root.join(f)) else { continue };
        for l in text.lines() {
            let l = l.trim().trim_start_matches("export ");
            if l.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = l.split_once('=') {
                let v = v.trim().trim_matches(['"', '\'']);
                if v.contains("://") {
                    out.push((f.to_string(), k.trim().to_string(), v.to_string()));
                }
            }
        }
    }
    out
}

fn manifest_text(root: &Path, graph: &ProjectGraph) -> Vec<(String, Ecosystem, String)> {
    let mut v = vec![];
    for m in &graph.modules {
        for f in &m.manifests {
            if let Ok(t) = std::fs::read_to_string(root.join(f)) {
                v.push((f.clone(), m.ecosystem, t));
            }
        }
    }
    v
}

fn eco_key(e: Ecosystem) -> &'static str {
    match e {
        Ecosystem::Javascript => "javascript",
        Ecosystem::Python => "python",
        Ecosystem::Go => "go",
        Ecosystem::Jvm => "jvm",
        _ => "other",
    }
}

fn mentions(text: &str, lib: &str, eco: Ecosystem) -> bool {
    match eco {
        Ecosystem::Javascript => text.contains(&format!("\"{lib}\"")),
        Ecosystem::Go => text.contains(lib),
        Ecosystem::Jvm => {
            let (g, a) = lib.split_once(':').unwrap_or(("", lib));
            text.contains(a) && (g.is_empty() || text.contains(g))
        }
        _ => text.lines().any(|l| {
            let l = l.trim().trim_start_matches(['"', '\'']).to_lowercase();
            l == lib
                || l.starts_with(&format!("{lib}="))
                || l.starts_with(&format!("{lib}>"))
                || l.starts_with(&format!("{lib}<"))
                || l.starts_with(&format!("{lib}["))
                || l.starts_with(&format!("{lib}~"))
                || l.starts_with(&format!("{lib} "))
                || l.starts_with(&format!("{lib}\","))
        }),
    }
}

/// Plan inferred from configuration URLs and client libraries.
fn inferred(root: &Path, graph: &ProjectGraph, revision: ProjectRevision) -> EnvironmentSpec {
    let mut gaps = Gaps(vec![]);
    let mut services: BTreeMap<String, (Recipe, Vec<Fact>)> = BTreeMap::new();
    let mut bindings = vec![];
    let all = recipes::all();
    for (file, key, url) in config_urls(root) {
        let scheme = url.split("://").next().unwrap_or("").to_lowercase();
        if let Some(r) = all.iter().find(|r| r.url_schemes.contains(&scheme)) {
            let e = services.entry(r.id.clone()).or_insert_with(|| (r.clone(), vec![]));
            e.1.push(fact("config_url", format!("{key} in {file} uses {scheme}://"), &file, Confidence::Likely));
            let why = format!("{file} declares {key} as a {scheme} URL");
            bindings.push((key, r.id.clone(), why));
        } else if !scheme.starts_with("http") {
            gaps.add(
                Capability::Environment,
                format!("{key} ({file})"),
                format!("URL scheme {scheme}:// has no recipe; the dependency is not provisioned"),
                true,
            );
        }
    }
    for (file, eco, text) in manifest_text(root, graph) {
        for r in &all {
            for lib in r.libraries.get(eco_key(eco)).cloned().unwrap_or_default() {
                if mentions(&text, &lib, eco) {
                    let e = services.entry(r.id.clone()).or_insert_with(|| (r.clone(), vec![]));
                    e.1.push(fact("client_library", format!("{lib} in {file}"), &file, Confidence::Likely));
                }
            }
        }
    }
    let mut specs = vec![];
    let mut out_bindings = vec![];
    for (rid, (r, facts)) in services {
        gaps.add(
            Capability::Environment,
            format!("{rid} version"),
            format!("no declared server version (no Compose service); {} assumed", r.default_version),
            false,
        );
        let reset = match r.targeted.as_deref() {
            Some("template_restore") => ResetMethod::TemplateRestore,
            Some("flush") => ResetMethod::Flush,
            Some("purge_queues") => ResetMethod::PurgeQueues,
            _ => ResetMethod::Recreate,
        };
        let mut env: BTreeMap<String, String> = r.default_env.clone();
        if r.id == "postgres" {
            env.entry("POSTGRES_DB".into()).or_insert_with(|| "app".into());
        }
        let url = expand_url(&r.url, &rid, &env);
        let declared: Vec<&(String, String, String)> = bindings.iter().filter(|b| b.1 == rid).collect();
        for (k, _, why) in &declared {
            out_bindings.push(EnvBinding {
                variable: k.clone(),
                value: url.clone(),
                service: id(&rid),
                reason: why.clone(),
            });
        }
        if declared.is_empty()
            && let Some(k) = r.env_hints.first()
        {
            out_bindings.push(EnvBinding {
                variable: k.clone(),
                value: url.clone(),
                service: id(&rid),
                reason: "conventional variable for this client library (no declaration found)".into(),
            });
        }
        specs.push(ServiceSpec {
            id: id(&rid),
            kind: ServiceKind::Recipe,
            recipe: Some(id(&rid)),
            image: r.image_template.replace("{version}", &r.default_version),
            version: r.default_version.clone(),
            confidence: Confidence::Assumed,
            build_context: None,
            build_dockerfile: None,
            build_target: None,
            env,
            command: vec![],
            entrypoint: vec![],
            aliases: vec![rid.clone()],
            depends_on: vec![],
            copies: vec![],
            healthcheck: vec![],
            reset,
            capabilities: capabilities(ServiceKind::Recipe, reset, &rid),
            facts,
        });
    }
    let env_id = id(&format!("env-{}", &revision.digest.hex()[..12]));
    EnvironmentSpec {
        id: env_id,
        revision,
        source: "inferred:config+libraries".into(),
        services: specs,
        bindings: out_bindings,
        secrets: vec![],
        tools: vec![],
        models: vec![],
        gaps: gaps.0,
    }
}

/// Expand a recipe URL template with the service host and its env.
pub fn expand_url(template: &str, host: &str, env: &BTreeMap<String, String>) -> String {
    let mut out = template.replace("{host}", host);
    for (k, v) in env {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    // Unset optional parts fall back to recipe conventions.
    out.replace("{POSTGRES_DB}", env.get("POSTGRES_USER").map(String::as_str).unwrap_or("postgres"))
        .replace("{MYSQL_DATABASE}", "")
}

/// Plan the environment for a project.
/// The spec holds secret references only, so it can be printed and stored;
/// provisioning needs [`plan_with_secrets`].
pub fn plan(root: &Path, graph: &ProjectGraph) -> Result<EnvironmentSpec> {
    Ok(plan_with_secrets(root, graph)?.spec)
}

pub fn plan_with_secrets(root: &Path, graph: &ProjectGraph) -> Result<Planned> {
    plan_with_declarations(root, graph, None)
}

/// Plan with declarations kept outside the project (for a project Geometer
/// must not modify): `declarations` stands in for the project's
/// `.geometer/` directory. Its Compose file, when present, replaces the
/// project's (see [`normalize_compose_in`]) and its `tools.toml` declares
/// the tool world. `None` is exactly [`plan_with_secrets`].
pub fn plan_with_declarations(root: &Path, graph: &ProjectGraph, declarations: Option<&Path>) -> Result<Planned> {
    let root = root.canonicalize()?;
    let declarations = declarations.map(Path::canonicalize).transpose()?;
    let mut p = plan_services(&root, graph, declarations.as_deref())?;
    match &declarations {
        Some(d) => crate::tools::attach_file(&d.join(crate::tools::FILE_NAME), &mut p.spec),
        None => crate::tools::attach(&root, &mut p.spec),
    }
    Ok(p)
}

/// A Dockerfile a declarations-provided Compose file names that the project
/// does not have: the file of that name in the declarations directory. Only
/// a relative name that stays inside the declarations directory qualifies;
/// anything else is left to the ordinary (project-relative) handling.
pub fn declared_dockerfile(
    root: &Path,
    ctx: &str,
    dockerfile: &str,
    declarations: &Path,
) -> Option<std::path::PathBuf> {
    let rel = Path::new(dockerfile);
    if rel.is_absolute() || root.join(ctx).join(rel).exists() {
        return None;
    }
    let decl = declarations.canonicalize().ok()?;
    let p = decl.join(rel).canonicalize().ok()?;
    (p.starts_with(&decl) && p.is_file()).then_some(p)
}

fn plan_services(root: &Path, graph: &ProjectGraph, declarations: Option<&Path>) -> Result<Planned> {
    let root = root.canonicalize()?;
    // Inferred plans hold only recipe test credentials: nothing to protect.
    let bare = |spec| Planned { spec, secrets: Secrets::new() };
    match normalize_compose_in(&root, declarations) {
        Ok(Some((model, file, warnings))) => {
            Ok(from_compose(&root, declarations, &model, &file, warnings, graph.revision.clone()))
        }
        Ok(None) => Ok(bare(inferred(&root, graph, graph.revision.clone()))),
        Err(e) => {
            let mut spec = inferred(&root, graph, graph.revision.clone());
            let n = spec.gaps.len() + 1;
            spec.gaps.push(Gap {
                id: id(&format!("env-gap-{n}")),
                capability: Capability::Environment,
                subject: "compose".into(),
                reason: format!("Compose model could not be normalized: {e:#}"),
                needs_human: true,
            });
            Ok(bare(spec))
        }
    }
}

/// Topological order of services by depends_on (stable by name); cycles
/// keep declaration order for the remainder.
pub fn start_order(spec: &EnvironmentSpec) -> Vec<Id> {
    let mut done: Vec<Id> = vec![];
    let mut left: Vec<&ServiceSpec> = spec.services.iter().collect();
    while !left.is_empty() {
        let before = left.len();
        left.retain(|s| {
            if s.depends_on.iter().all(|d| done.contains(d) || !spec.services.iter().any(|x| &x.id == d)) {
                done.push(s.id.clone());
                false
            } else {
                true
            }
        });
        if left.len() == before {
            done.extend(left.iter().map(|s| s.id.clone()));
            break;
        }
    }
    done
}

#[cfg(test)]
mod simulated_env_tests {
    use super::*;

    #[test]
    fn simulated_values_keep_the_shape_of_a_secret_and_never_a_real_one() {
        assert_eq!(simulated_value("STRIPE_API_KEY", "sk_test_51J..."), concat!("sk_test_", "geometer0000000000000000"));
        assert_eq!(simulated_value("LLM_KEY", "sk-proj-..."), concat!("sk-proj-", "geometer0000000000000000"));
        assert_eq!(simulated_value("OPENAI_API_KEY", "abc123"), "geometer-simulated-secret");
        assert_eq!(simulated_value("FOOTBALL_DATA_API_KEY", ""), "");
        assert_eq!(simulated_value("LLM_MODEL", "openai/gpt-4o"), "openai/gpt-4o");
        assert_eq!(simulated_value("SHOW_CONFIRM", "True # a switch"), "True");
        assert_eq!(simulated_value("LLM_KEY", "${ANTHROPIC_API_KEY}"), "geometer-simulated-secret");
        assert_eq!(simulated_value("GOAL", "${X}"), "");
    }

    /// A Compose file that names `env_file: .env` with only `.env.example` in the project is read with the example's keys
    /// and simulated values; the project's files are untouched. Needs the Compose CLI (not a daemon).
    #[test]
    fn a_missing_env_file_with_an_example_is_read_with_simulated_values() {
        let ok = Command::new("docker").args(["compose", "version"]).output().is_ok_and(|o| o.status.success());
        if !ok {
            return;
        }
        let d = std::env::temp_dir().join(format!("geo-sim-env-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("docker-compose.yml"),
            "services:\n  api:\n    image: busybox\n    env_file:\n      - .env\n  worker:\n    image: busybox\n    env_file: .env\n",
        )
        .unwrap();
        std::fs::write(d.join(".env.example"), "STRIPE_API_KEY=sk_test_51J...\nLLM_MODEL=openai/gpt-4o\n# c\n")
            .unwrap();
        let (model, _, warnings) = normalize_compose(&d).unwrap().expect("a model");
        let env = &model["services"]["api"]["environment"];
        assert_eq!(env["LLM_MODEL"], "openai/gpt-4o", "{model}");
        assert_eq!(env["STRIPE_API_KEY"], concat!("sk_test_", "geometer0000000000000000"), "{model}");
        assert!(warnings.iter().any(|w| w.starts_with(SIMULATED_ENV) && w.contains("no real secret")), "{warnings:?}");
        assert!(!d.join(".env").exists(), "the project is not written to");
        // Without an example, the Compose file stays unreadable and says why.
        std::fs::remove_file(d.join(".env.example")).unwrap();
        assert!(normalize_compose(&d).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
