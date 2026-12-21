//! Environment runtime: Testcontainers-backed provisioning on a trial-owned
//! network, readiness, state projections and the reset barrier
//! (architecture §6.2).
//!
//! Lifecycle is owned by the host, not by Testcontainers handles: a
//! testcontainers-rs `Container` removes its container on drop (measured
//! 2026-09-26), while an environment must outlive the process that created
//! it (`geo env up`) and a crashed process never runs drop. Handles are
//! therefore released after start and every container, network and built
//! image carries ownership labels that `geo gc` reconciles.
//!
//! Reset barrier: fence application processes (consumers stop, unacked
//! deliveries are requeued), reset every participating service (targeted
//! method when admitted, otherwise recreate), recreate application
//! processes, then verify each service's state projection against the
//! baseline and publish one receipt. A trial can only start from a complete
//! receipt of the current generation (`permit_trial`).

use crate::plan::start_order;
use crate::recipes::{self, Recipe, split_image};
use anyhow::{Context, Result, anyhow, bail};
use geo_contracts::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use testcontainers::core::CopyDataSource;
use testcontainers::runners::SyncRunner;
use testcontainers::{GenericImage, ImageExt};

pub const LABEL_HOST: &str = "geometer.host";
pub const LABEL_KIND: &str = "geometer.kind";
pub const LABEL_OWNER: &str = "geometer.owner";
pub const LABEL_PID: &str = "geometer.pid";
pub const LABEL_SERVICE: &str = "geometer.service";

fn docker() -> Command {
    Command::new(std::env::var("GEO_DOCKER").unwrap_or_else(|_| "docker".into()))
}

pub fn dk(args: &[&str]) -> Result<String> {
    let out =
        docker().args(args).stdin(Stdio::null()).output().with_context(|| format!("docker {}", args.join(" ")))?;
    if !out.status.success() {
        bail!("docker {} failed: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn exec_sh(container: &str, script: &str) -> Result<(bool, Vec<u8>, String)> {
    exec_sh_as(container, None, script)
}

fn exec_sh_as(container: &str, user: Option<&str>, script: &str) -> Result<(bool, Vec<u8>, String)> {
    let mut c = docker();
    c.arg("exec");
    if let Some(u) = user {
        c.args(["-u", u]);
    }
    let out = c.args([container, "sh", "-c", script]).stdin(Stdio::null()).output()?;
    Ok((out.status.success(), out.stdout, String::from_utf8_lossy(&out.stderr).into_owned()))
}

fn exec_argv(container: &str, argv: &[String]) -> bool {
    docker()
        .arg("exec")
        .arg(container)
        .args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[derive(Debug, Clone)]
pub struct EnvOptions {
    pub host_id: String,
    /// Owner label: a campaign id, or "env-session" for `geo env up`.
    pub owner: String,
    pub kind: String,
    pub ready_timeout: Duration,
    pub build_timeout: Duration,
    /// Use targeted reset methods where the recipe declares one and the
    /// service's projection is deterministic; otherwise recreate everything.
    pub targeted: bool,
    /// Recreate once after provisioning and compare projections to decide
    /// whether each digest can verify a reset.
    pub verify_determinism: bool,
    /// Pull ledger (see `images`): images this environment pulls are recorded
    /// here and removed at teardown.
    pub pull_ledger: Option<PathBuf>,
    /// Place protocol gateways in front of services whose recipe has one
    /// (R4 observation). The real service moves to an inner network only the
    /// gateway joins, so applications cannot bypass it.
    pub gateways: bool,
    /// Secret values for the spec's `${geo-secret:..}` references (Q49).
    pub secrets: crate::plan::Secrets,
    /// Directory for per-instance secret files (0600), so a later process
    /// (`geo env reset`) can resolve them; never the artifact store.
    pub secret_vault: Option<PathBuf>,
    /// Model endpoints: record from the local stand-in, or replay a tape.
    pub model_mode: crate::tools::ModelMode,
    /// Per-call rules the tool gateways decide before dispatch (sandbox Guard).
    pub guard: Vec<RuleVersion>,
    /// "shadow" (record would-be decisions) or "enforce" (deny before dispatch).
    pub guard_mode: String,
    /// Gateway observation buffer (default 65536); tiny values force loss in tests.
    pub gateway_buffer: Option<usize>,
    /// Controlled mode (R6/R7 live): tool gateways hold every tool call until
    /// the host permits it over the control channel. Model endpoints are not
    /// held. Without a live adapter attached, held calls never dispatch.
    pub controlled: bool,
    /// Directory for per-environment test CAs (R11, ADR-0022; the Geometer home's `tls`).
    /// Without it a private directory under the system temp directory is used.
    pub tls_dir: Option<PathBuf>,
    /// Conversation scripts (first user turn, assistant turns) the model stand-in answers
    /// from, loaded again after every trial reset (a reset clears the stand-in's scripts).
    /// The model-upgrade check (Q56) serves sampled answers of another model this way.
    pub model_scripts: Vec<(String, serde_json::Value)>,
    /// service -> the bridge layer built over its own image (see `derive`).
    pub derive: BTreeMap<String, crate::derive::DeriveSpec>,
}

impl EnvOptions {
    pub fn new(host_id: &str, owner: &str) -> EnvOptions {
        EnvOptions {
            host_id: host_id.into(),
            owner: owner.into(),
            kind: "env".into(),
            ready_timeout: Duration::from_secs(180),
            build_timeout: Duration::from_secs(1800),
            targeted: true,
            verify_determinism: true,
            pull_ledger: None,
            gateways: false,
            gateway_buffer: None,
            controlled: false,
            tls_dir: None,
            model_scripts: vec![],
            derive: BTreeMap::new(),
            secrets: Default::default(),
            secret_vault: None,
            model_mode: Default::default(),
            guard: vec![],
            guard_mode: "shadow".into(),
        }
    }
}

/// Test hooks for the reset barrier's negative controls (Q06/Q07): skip the
/// reset of named participants, or fail after resetting a named one.
#[derive(Debug, Clone, Default)]
pub struct ResetControl {
    pub skip: Vec<String>,
    pub fail_after: Option<String>,
    /// Force recreate for every participant (the correctness baseline).
    pub recreate_all: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvState {
    pub instance: String,
    pub network: String,
    pub spec: String,
    /// service -> container name
    pub containers: BTreeMap<String, String>,
    /// service -> built image tag
    pub images: BTreeMap<String, String>,
    /// service -> resolved image digest
    pub image_digests: BTreeMap<String, String>,
    pub generation: u64,
    /// service -> (digest, deterministic)
    pub baseline: BTreeMap<String, (String, bool)>,
    pub last_receipt: Option<String>,
    pub snapshot_dir: String,
    /// Query-logging resolver on the trial network (container, ip).
    #[serde(default)]
    pub resolver: Option<(String, String)>,
    /// Images this environment pulled (removed at teardown).
    #[serde(default)]
    pub pulled: Vec<String>,
    /// service -> (gateway container, inner network)
    #[serde(default)]
    pub gateways: BTreeMap<String, (String, String)>,
    #[serde(default)]
    pub gateway_image: Option<String>,
    /// Directory holding this environment's test CA when it intercepts TLS (R11).
    #[serde(default)]
    pub tls: Option<String>,
    /// service -> what building its MCP bridge layer came to (`bridged ...` or `not bridged: why`).
    #[serde(default)]
    pub derived: BTreeMap<String, String>,
}

/// A hostname a service tried to resolve that is not part of the
/// environment: an undeclared dependency (Q42). The resolver answers
/// NXDOMAIN, so nothing leaves the trial network.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ObservedName {
    pub service: String,
    pub name: String,
}

pub const RESOLVER_IMAGE: (&str, &str) = ("coredns/coredns", "1.12.1");
const COREFILE: &str = ".:53 {\n    log\n    template ANY ANY {\n        rcode NXDOMAIN\n    }\n}\n";

pub struct Env {
    pub spec: EnvironmentSpec,
    pub state: EnvState,
    pub opts: EnvOptions,
    /// Live observation collectors (one per gateway; not persisted).
    pub collectors: Vec<crate::gateway::Collector>,
    /// Wall time (ms) of the phases of the latest `reset` (fence, flush,
    /// backing, tools, apps, verify). Measurement only; never part of a receipt.
    pub last_reset: BTreeMap<String, u64>,
    /// Wall time (ms) of the provisioning phases (world, builds, backing,
    /// snapshots, apps, baseline, determinism).
    pub provision_phases: BTreeMap<String, u64>,
    /// How the latest reset decided the previous trial's observations were
    /// delivered: "barrier", "timer" or "none".
    pub last_flush: &'static str,
    /// How each application container may be reset (see `inplace`); not persisted.
    pub app_baselines: BTreeMap<String, crate::inplace::AppBaseline>,
    pub(crate) keepalive_apps: std::collections::BTreeSet<String>,
    /// Rung by every collector when a controlled gateway's message arrives.
    pub bell: crate::gateway::Bell,
    /// Services left out of the trial because they needed the network to start and nothing else needs them:
    /// `(service, reason)`. Reported as "not started: <service>: <reason>".
    pub not_started: Vec<(String, String)>,
}

/// `GEO_PERF_LEGACY=1` restores the fixed timers and full recreation this
/// module replaced (Explanation 27), for before/after measurements and as a
/// escape hatch while the fast paths are young.
pub fn legacy_timers() -> bool {
    std::env::var_os("GEO_PERF_LEGACY").is_some_and(|v| v != "0" && !v.is_empty())
}

fn lap(phases: &mut BTreeMap<String, u64>, name: &str, at: &mut Instant) {
    phases.insert(name.to_string(), at.elapsed().as_millis() as u64);
    *at = Instant::now();
}

/// A permission to start a trial: only obtainable from a complete receipt
/// for the environment's current generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrialPermit {
    pub instance: String,
    pub generation: u64,
}

static INSTANCE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn now_nanos() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
}

fn recipe_of(s: &ServiceSpec) -> Option<Recipe> {
    s.recipe.as_ref().and_then(|r| recipes::get(r.as_str()))
}

/// External base images named by a Dockerfile's FROM lines (excluding
/// earlier stages and variable references, which cannot be resolved here).
pub fn dockerfile_bases(text: &str) -> Vec<String> {
    let froms: Vec<Vec<&str>> = text
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        .filter(|t| t.first().is_some_and(|w| w.eq_ignore_ascii_case("FROM")))
        .map(|t| t[1..].iter().copied().filter(|w| !w.starts_with("--")).collect())
        .collect();
    let stages: Vec<String> = froms
        .iter()
        .filter_map(|r| {
            r.iter().position(|w| w.eq_ignore_ascii_case("AS")).and_then(|p| r.get(p + 1)).map(|a| a.to_lowercase())
        })
        .collect();
    let mut out = vec![];
    for r in &froms {
        let Some(img) = r.first() else { continue };
        let lower = img.to_lowercase();
        if img.contains('$') || stages.contains(&lower) || lower == "scratch" {
            continue;
        }
        let full = if img.contains(':') || img.contains('@') { img.to_string() } else { format!("{img}:latest") };
        if !out.contains(&full) {
            out.push(full);
        }
    }
    out
}

/// A plain-words explanation when a build failed because this Docker has no BuildKit (a Linux host with the docker CLI
/// but without the `docker-buildx` plugin builds with the legacy builder, which rejects `FROM --platform=...`,
/// heredoc `RUN`s, `--mount` and other BuildKit syntax that most current Dockerfiles use).
fn buildkit_hint(stderr: &str) -> &'static str {
    let s = stderr.to_ascii_lowercase();
    if s.contains("buildx component") || s.contains("legacy builder") || s.contains("buildkit is enabled but") {
        " (this Docker builds without BuildKit: install the docker-buildx plugin, for example the docker-buildx-plugin package, and run the build again)"
    } else {
        ""
    }
}

/// Copy the snapshot files into a directory (build contexts and bind-mount
/// translations read from here, never from the live checkout).
pub fn export_snapshot(root: &Path, files: &[PathBuf], dest: &Path) -> Result<()> {
    for f in files {
        let to = dest.join(f);
        std::fs::create_dir_all(to.parent().unwrap())?;
        // An MCP configuration `geo mcp wrap` changed goes into the sandbox as the project had it: `geo` is not there
        // to start a proxy (ADR-0053).
        if geo_discover::mcp_wrap::config_name(f)
            && let Some(original) = geo_discover::mcp_wrap::unwrapped(f, &std::fs::read(root.join(f))?)
        {
            std::fs::write(&to, original)?;
        } else {
            std::fs::copy(root.join(f), &to)?;
        }
    }
    Ok(())
}

impl Env {
    fn labels(&self, kind: &str) -> Vec<(String, String)> {
        vec![
            (LABEL_HOST.into(), self.opts.host_id.clone()),
            (LABEL_KIND.into(), kind.into()),
            (LABEL_OWNER.into(), format!("{}/{}", self.opts.owner, self.state.instance)),
            (LABEL_PID.into(), std::process::id().to_string()),
        ]
    }

    pub(crate) fn label_args(&self, kind: &str) -> Vec<String> {
        self.labels(kind).into_iter().flat_map(|(k, v)| ["--label".to_string(), format!("{k}={v}")]).collect()
    }

    pub fn service(&self, id: &str) -> Option<&ServiceSpec> {
        self.spec.services.iter().find(|s| s.id.as_str() == id)
    }

    pub fn container(&self, id: &str) -> Option<&str> {
        self.state.containers.get(id).map(String::as_str)
    }

    /// Provision the environment: network, builds, services, readiness,
    /// template snapshots, applications, baseline projections.
    pub fn provision(
        root: &Path,
        files: &[PathBuf],
        spec: EnvironmentSpec,
        opts: EnvOptions,
        log: &dyn Fn(&str),
    ) -> Result<Env> {
        // Clock + pid alone collide for environments created concurrently in
        // one process (measured); a process-wide counter makes ids unique.
        let n = INSTANCE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let instance = format!(
            "e{}",
            &hex::encode(Sha256::digest(format!("{}{}{}{n}", spec.id, now_nanos(), std::process::id())))[..10]
        );
        let snapshot_dir = std::env::temp_dir().join(format!("geo-env-{instance}"));
        export_snapshot(root, files, &snapshot_dir)?;
        let mut env = Env {
            last_reset: BTreeMap::new(),
            provision_phases: BTreeMap::new(),
            last_flush: "none",
            app_baselines: BTreeMap::new(),
            keepalive_apps: Default::default(),
            bell: crate::gateway::new_bell(),
            not_started: vec![],
            state: EnvState {
                instance: instance.clone(),
                network: format!("geo-net-{instance}"),
                spec: String::from_utf8(spec.encode())?,
                containers: BTreeMap::new(),
                images: BTreeMap::new(),
                image_digests: BTreeMap::new(),
                generation: 0,
                baseline: BTreeMap::new(),
                last_receipt: None,
                snapshot_dir: snapshot_dir.to_string_lossy().into(),
                resolver: None,
                pulled: vec![],
                gateways: BTreeMap::new(),
                gateway_image: None,
                tls: None,
                derived: BTreeMap::new(),
            },
            collectors: vec![],
            spec,
            opts,
        };
        env.store_secrets()?;
        let r = env.provision_inner(log);
        if let Err(e) = r {
            log(&format!("provisioning failed: {e:#}; removing everything it created"));
            for p in env.teardown(true) {
                log(&format!("  cleanup problem: {p}"));
            }
            return Err(e);
        }
        Ok(env)
    }

    fn provision_inner(&mut self, log: &dyn Fn(&str)) -> Result<()> {
        // Internal network: services and applications reach each other by
        // name; nothing on it has egress.
        let mut at = Instant::now();
        let mut ph: BTreeMap<String, u64> = BTreeMap::new();
        let mut args = vec!["network".to_string(), "create".into(), "--internal".into()];
        args.extend(self.label_args("env-network"));
        args.push(self.state.network.clone());
        dk(&args.iter().map(String::as_str).collect::<Vec<_>>())?;
        self.start_resolver()?;
        if self.opts.gateways {
            self.plan_gateways()?;
        }
        // Tool hostnames must resolve to their gateways before applications start.
        self.start_tool_world(log)?;
        lap(&mut ph, "world_ms", &mut at);
        for s in self.spec.services.clone() {
            if s.kind == ServiceKind::Application {
                self.build(&s, log)?;
            }
        }
        let order = start_order(&self.spec);
        let (backing, apps): (Vec<Id>, Vec<Id>) = order
            .into_iter()
            .partition(|i| self.service(i.as_str()).is_some_and(|s| s.kind != ServiceKind::Application));
        lap(&mut ph, "build_ms", &mut at);
        for i in &backing {
            self.start_or_leave_out(i.as_str(), log)?;
        }
        let backing: Vec<Id> = backing.into_iter().filter(|i| self.service(i.as_str()).is_some()).collect();
        lap(&mut ph, "backing_start_ms", &mut at);
        for i in &backing {
            self.snapshot_template(i.as_str())?;
        }
        lap(&mut ph, "snapshot_ms", &mut at);
        for i in &apps {
            self.start(i.as_str(), log)?;
        }
        lap(&mut ph, "apps_start_ms", &mut at);
        self.state.generation = 1;
        let digests = self.projections()?;
        for (svc, d) in digests {
            self.state.baseline.insert(svc, (d, true));
        }
        if self.opts.verify_determinism && !self.state.baseline.is_empty() {
            log("checking that state projections are deterministic (recreate once and compare)");
            self.fence(&[])?;
            for i in &backing {
                self.recreate(i.as_str(), log)?;
            }
            for i in &apps {
                self.start(i.as_str(), log)?;
            }
            let again = self.projections()?;
            for (svc, d) in again {
                if let Some(b) = self.state.baseline.get_mut(&svc)
                    && b.0 != d
                {
                    b.1 = false;
                    log(&format!(
                        "  {svc}: projection differs between two fresh provisionings; it cannot verify resets (recreate only)"
                    ));
                }
            }
        }
        lap(&mut ph, "baseline_ms", &mut at);
        self.provision_phases = ph;
        let receipt = ResetReceipt {
            environment: Id::new(self.state.instance.clone())?,
            generation: 1,
            participants: self
                .spec
                .services
                .iter()
                .map(|s| s.id.clone())
                .chain(self.spec.tools.iter().map(|t| t.tool.clone()))
                .chain(self.spec.models.iter().map(|m| m.id.clone()))
                .map(|resource| ResetParticipant {
                    resource,
                    method: "provisioned".into(),
                    verified: true,
                    detail: "fresh container".into(),
                })
                .collect(),
            unknown_state: self.unknown_state(),
            complete: true,
        };
        self.state.last_receipt = Some(String::from_utf8(receipt.encode())?);
        Ok(())
    }

    fn unknown_state(&self) -> Vec<String> {
        let mut v = vec![];
        for s in &self.spec.services {
            match s.kind {
                ServiceKind::Application => {
                    v.push(format!("{}: process memory (cleared by recreating the process or, for an actor-only container, by killing every process outside its keepalive baseline; not observed)", s.id))
                }
                ServiceKind::Opaque => v.push(format!("{}: no state projection (reset by recreate only)", s.id)),
                ServiceKind::Recipe => {}
            }
        }
        v
    }

    /// Docker's embedded DNS answers the environment's own names; everything
    /// else is forwarded to this resolver, which logs the query (with the
    /// asking container's address) and answers NXDOMAIN. Measured 2026-09-26:
    /// forwarding works on --internal networks.
    fn start_resolver(&mut self) -> Result<()> {
        let name = format!("geo-{}-resolver", self.state.instance);
        let image = format!("{}:{}", RESOLVER_IMAGE.0, RESOLVER_IMAGE.1);
        self.ensure_image(&image)?;
        let mk = || {
            let mut req = GenericImage::new(RESOLVER_IMAGE.0, RESOLVER_IMAGE.1)
                .with_container_name(&name)
                .with_network(&self.state.network)
                .with_copy_to("/Corefile", CopyDataSource::Data(COREFILE.as_bytes().to_vec()))
                .with_cmd(["-conf", "/Corefile"]);
            for (k, v) in self.labels("env-resolver") {
                req = req.with_label(k, v);
            }
            req
        };
        let mut pulled_after_retry = false;
        let started = match mk().start() {
            Ok(c) => c,
            Err(e) if format!("{e:?}").to_lowercase().contains("no such image") => {
                pulled_after_retry = crate::images::ensure(&image, self.opts.pull_ledger.as_deref())?;
                mk().start().context("starting the environment resolver")?
            }
            Err(e) => return Err(anyhow::Error::new(e).context("starting the environment resolver")),
        };
        std::mem::forget(started);
        if pulled_after_retry && !self.state.pulled.iter().any(|p| p == &image) {
            self.state.pulled.push(image.clone());
        }
        if self.state.pulled.iter().any(|p| p == &image) {
            crate::images::reassert(&image, self.opts.pull_ledger.as_deref())?;
        }
        let ip = dk(&[
            "inspect",
            "-f",
            &format!("{{{{(index .NetworkSettings.Networks \"{}\").IPAddress}}}}", self.state.network),
            &name,
        ])?
        .trim()
        .to_string();
        anyhow::ensure!(!ip.is_empty(), "resolver has no address");
        self.state.resolver = Some((name, ip));
        Ok(())
    }

    /// Names services tried to resolve that the environment does not provide.
    pub fn observed_dependencies(&self) -> Result<Vec<ObservedName>> {
        let Some((resolver, _)) = &self.state.resolver else { return Ok(vec![]) };
        let out = docker().args(["logs", resolver]).output()?;
        let text = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
        let mut by_ip: BTreeMap<String, String> = BTreeMap::new();
        for (svc, c) in &self.state.containers {
            if let Ok(ip) = dk(&[
                "inspect",
                "-f",
                &format!("{{{{(index .NetworkSettings.Networks \"{}\").IPAddress}}}}", self.state.network),
                c,
            ]) {
                by_ip.insert(ip.trim().to_string(), svc.clone());
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        for l in text.lines() {
            // [INFO] 172.27.0.4:50986 - 17543 "A IN payments.example.com. udp ..."
            let Some(rest) = l.strip_prefix("[INFO] ") else { continue };
            let ip = rest.split(':').next().unwrap_or("").to_string();
            let Some(q) = rest.split('"').nth(1) else { continue };
            let parts: Vec<&str> = q.split_whitespace().collect();
            if parts.len() < 3 || parts[1] != "IN" {
                continue;
            }
            let name = parts[2].trim_end_matches('.').to_string();
            let service = by_ip.get(&ip).cloned().unwrap_or_else(|| format!("unknown ({ip})"));
            seen.insert(ObservedName { service, name });
        }
        Ok(seen.into_iter().collect())
    }

    fn ensure_image(&mut self, image: &str) -> Result<()> {
        if crate::images::ensure(image, self.opts.pull_ledger.as_deref())?
            && !self.state.pulled.iter().any(|p| p == image)
        {
            self.state.pulled.push(image.to_string());
        }
        Ok(())
    }

    /// After a container exists: owned images are re-recorded (see `images::reassert`).
    fn reassert_images(&self) {
        for img in &self.state.pulled {
            let _ = crate::images::reassert(img, self.opts.pull_ledger.as_deref());
        }
    }

    fn build(&mut self, s: &ServiceSpec, log: &dyn Fn(&str)) -> Result<()> {
        let ctx = PathBuf::from(&self.state.snapshot_dir).join(s.build_context.as_deref().unwrap_or("."));
        // Pull base images through the ledger so the build cannot pull
        // images that teardown would not know to remove.
        let df = ctx.join(s.build_dockerfile.as_deref().unwrap_or("Dockerfile"));
        for base in dockerfile_bases(&std::fs::read_to_string(&df).unwrap_or_default()) {
            self.ensure_image(&base)?;
        }
        let tag = format!("geo-img-{}-{}:local", self.state.instance, s.id);
        let mut args: Vec<String> = vec!["build".into(), "-q".into(), "-t".into(), tag.clone()];
        args.extend(self.label_args("env-image"));
        if let Some(df) = &s.build_dockerfile {
            args.extend(["-f".into(), ctx.join(df).to_string_lossy().into()]);
        }
        if let Some(t) = &s.build_target {
            args.extend(["--target".into(), t.clone()]);
        }
        args.push(ctx.to_string_lossy().into());
        log(&format!("building {} (prepare phase; network used for the build only)", s.id));
        let t0 = Instant::now();
        let mut child =
            docker().args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        loop {
            if let Some(st) = child.try_wait()? {
                let out = child.wait_with_output()?;
                if !st.success() {
                    let e = String::from_utf8_lossy(&out.stderr);
                    bail!(
                        "build of {} failed: {}{}",
                        s.id,
                        e.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | "),
                        buildkit_hint(&e)
                    );
                }
                break;
            }
            if t0.elapsed() > self.opts.build_timeout {
                let _ = child.kill();
                bail!("build of {} exceeded {:?}", s.id, self.opts.build_timeout);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        self.state.images.insert(s.id.to_string(), tag.clone());
        if let Some(d) = self.opts.derive.get(s.id.as_str()).cloned() {
            self.derive(s.id.as_str(), &tag, &d, log);
        }
        Ok(())
    }

    /// The Testcontainers request for a service (rebuilt for a retry: requests are not cloneable).
    fn request(
        &self,
        s: &ServiceSpec,
        repo: &str,
        tag: &str,
        name: &str,
    ) -> Result<testcontainers::ContainerRequest<GenericImage>> {
        let mut image = GenericImage::new(repo, tag);
        if let Some(e) = s.entrypoint.first() {
            image = image.with_entrypoint(e);
        }
        let mut req = image.with_container_name(name).with_network(self.network_of(s.id.as_str()));
        let mut cmd = s.entrypoint.iter().skip(1).cloned().collect::<Vec<_>>();
        cmd.extend(s.command.iter().cloned());
        if !cmd.is_empty() {
            req = req.with_cmd(cmd);
        }
        for (k, v) in &s.env {
            // References resolve only here, at execution; an unresolvable one
            // stops the start rather than passing the placeholder on.
            let v =
                geo_contracts::redact::resolve(v, &self.opts.secrets.0).map_err(|e| anyhow!("{}: {k}: {e}", s.id))?;
            req = req.with_env_var(k, v);
        }
        if let Some((_, ip)) = &self.state.resolver {
            let ip = ip.clone();
            req = req.with_host_config_modifier(move |hc: &mut testcontainers::bollard::models::HostConfig| {
                hc.dns = Some(vec![ip.clone()]);
            });
        }
        // R11: TLS-intercepting environments trust their own CA inside application containers only.
        if s.kind == ServiceKind::Application {
            req = self.with_tls_trust(req);
        }
        for (k, v) in self.labels("env") {
            req = req.with_label(k, v);
        }
        req = req.with_label(LABEL_SERVICE, s.id.as_str());
        for c in &s.copies {
            let src = PathBuf::from(&self.state.snapshot_dir).join(&c.source);
            req = req.with_copy_to(c.target.clone(), CopyDataSource::File(src));
        }
        Ok(req)
    }

    fn vault_file(&self) -> Option<PathBuf> {
        self.opts.secret_vault.as_ref().map(|d| d.join(format!("{}.json", self.state.instance)))
    }

    fn store_secrets(&self) -> Result<()> {
        let Some(f) = self.vault_file() else { return Ok(()) };
        if self.opts.secrets.0.is_empty() {
            return Ok(());
        }
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::create_dir_all(f.parent().unwrap())?;
        let mut w = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&f)?;
        w.write_all(&serde_json::to_vec(&self.opts.secrets.0)?)?;
        Ok(())
    }

    /// Start a backing service; one that exits at start because it needed the network (a front end running
    /// `apk update` or `npm install`, which the sandbox cannot do at run time), when no other service depends on
    /// it, is left out of the trial with a plain "not started" line instead of stopping the whole check.
    fn start_or_leave_out(&mut self, id: &str, log: &dyn Fn(&str)) -> Result<()> {
        let Err(e) = self.start(id, log) else { return Ok(()) };
        let text = format!("{e:#}");
        let s = self.service(id).cloned();
        let depended =
            self.spec.services.iter().any(|o| o.id.as_str() != id && o.depends_on.iter().any(|d| d.as_str() == id));
        match s {
            Some(s) if s.kind == ServiceKind::Opaque && !depended && network_failure(&text) => {
                let reason =
                    text.rsplit(": ").next().map(str::trim).unwrap_or("").chars().take(200).collect::<String>();
                let reason = format!("it needs the network at start (the sandbox has none at run time): {reason}");
                log(&format!("not started: {id}: {reason}; the agent does not depend on it"));
                if let Some(c) = self.state.containers.remove(id) {
                    let _ = dk(&["rm", "-f", "-v", &c]);
                }
                self.spec.services.retain(|o| o.id.as_str() != id);
                self.not_started.push((id.to_string(), reason));
                Ok(())
            }
            _ => Err(e),
        }
    }

    fn start(&mut self, id: &str, log: &dyn Fn(&str)) -> Result<()> {
        let s = self.service(id).cloned().ok_or_else(|| anyhow!("no service {id}"))?;
        let image = match s.kind {
            ServiceKind::Application => {
                self.state.images.get(id).cloned().ok_or_else(|| anyhow!("{id} was not built"))?
            }
            _ if s.image.is_empty() => bail!("service {id} has no image"),
            _ => s.image.clone(),
        };
        let (repo, tag) = split_image(&image);
        let tag = if tag.is_empty() { "latest".to_string() } else { tag };
        if s.kind != ServiceKind::Application {
            self.ensure_image(&format!("{repo}:{tag}"))?;
        }
        let name = format!("geo-{}-{}", self.state.instance, id);
        log(&format!("starting {id} ({image})"));
        let container = match self.request(&s, &repo, &tag, &name)?.start() {
            Ok(c) => c,
            // Another run's cleanup may remove a pulled image between our
            // check and the start: pull again once, then start.
            Err(e)
                if s.kind != ServiceKind::Application && format!("{e:?}").to_lowercase().contains("no such image") =>
            {
                self.ensure_image(&format!("{repo}:{tag}"))?;
                self.request(&s, &repo, &tag, &name)?.start().with_context(|| format!("starting {id}"))?
            }
            Err(e) => return Err(anyhow::Error::new(e).context(format!("starting {id}"))),
        };
        // Host-owned lifecycle: keep the container after the handle goes away.
        std::mem::forget(container);
        self.reassert_images();
        // Re-attach with the service's aliases (testcontainers-rs has no alias
        // option), so hostnames hardcoded in application code resolve.
        let (net, aliases) = self.attachment(&s);
        dk(&["network", "disconnect", &net, &name])?;
        let mut a = vec!["network".to_string(), "connect".into()];
        for al in &aliases {
            a.extend(["--alias".into(), al.clone()]);
        }
        a.extend([net.clone(), name.clone()]);
        dk(&a.iter().map(String::as_str).collect::<Vec<_>>())?;
        self.state.containers.insert(id.to_string(), name.clone());
        if let Ok(d) = dk(&["inspect", "-f", "{{.Image}}", &name]) {
            self.state.image_digests.insert(id.to_string(), d.trim().to_string());
        }
        self.wait_ready(&s, &name)?;
        if s.kind == ServiceKind::Application {
            self.capture_app_baseline(id);
        }
        if self.state.gateways.get(id).is_some_and(|g| g.0.is_empty()) {
            self.start_gateway(&s)?;
        }
        Ok(())
    }

    /// Network and aliases a service joins: gatewayed services sit on their
    /// inner network under `<id>-upstream`; everything else on the trial
    /// network under its own aliases.
    fn attachment(&self, s: &ServiceSpec) -> (String, Vec<String>) {
        match self.state.gateways.get(s.id.as_str()) {
            Some((_, inner)) => (inner.clone(), vec![format!("{}-upstream", s.id)]),
            None => (self.state.network.clone(), s.aliases.clone()),
        }
    }

    fn network_of(&self, id: &str) -> String {
        self.state.gateways.get(id).map(|g| g.1.clone()).unwrap_or_else(|| self.state.network.clone())
    }

    /// Build the gateway image and create an inner network for every backing
    /// service whose recipe has a gateway.
    /// The gateway image also carries the tool doubles and model stand-in.
    pub(crate) fn ensure_gateway_image(&mut self) -> Result<()> {
        if self.state.gateway_image.is_none() {
            let tag = format!("geo-gw-{}:local", self.state.instance);
            crate::gateway::build_image(&tag, &self.label_args("env-image"))?;
            self.state.gateway_image = Some(tag);
        }
        Ok(())
    }

    fn plan_gateways(&mut self) -> Result<()> {
        let candidates: Vec<String> = self
            .spec
            .services
            .iter()
            .filter(|s| s.kind == ServiceKind::Recipe && recipe_of(s).is_some_and(|r| r.gateway.is_some()))
            .map(|s| s.id.to_string())
            .collect();
        if candidates.is_empty() {
            return Ok(());
        }
        self.ensure_gateway_image()?;
        for id in candidates {
            let inner = format!("geo-inner-{}-{id}", self.state.instance);
            let mut a = vec!["network".to_string(), "create".into(), "--internal".into()];
            a.extend(self.label_args("env-network"));
            a.push(inner.clone());
            dk(&a.iter().map(String::as_str).collect::<Vec<_>>())?;
            self.state.gateways.insert(id, (String::new(), inner));
        }
        Ok(())
    }

    fn start_gateway(&mut self, s: &ServiceSpec) -> Result<()> {
        let r = recipe_of(s).context("gateway without recipe")?;
        let (_, inner) = self.state.gateways.get(s.id.as_str()).cloned().context("no inner network")?;
        let name = format!("geo-{}-{}-gw", self.state.instance, s.id);
        let port = r.port;
        let mut a: Vec<String> = vec![
            "run".into(),
            "-d".into(),
            "--name".into(),
            name.clone(),
            "--network".into(),
            self.state.network.clone(),
        ];
        for al in &s.aliases {
            a.extend(["--network-alias".into(), al.clone()]);
        }
        a.extend(self.label_args("env-gateway"));
        a.extend(["--label".into(), format!("{LABEL_SERVICE}={}", s.id)]);
        a.push(self.state.gateway_image.clone().context("gateway image")?);
        a.extend([
            r.gateway.clone().unwrap_or_default(),
            "--listen".into(),
            format!("0.0.0.0:{port}"),
            "--upstream".into(),
            format!("{}-upstream:{port}", s.id),
            "--service".into(),
            s.id.to_string(),
            "--control".into(),
            crate::gateway::CONTROL_SOCKET.into(),
            "--session".into(),
            self.state.instance.clone(),
            "--generation".into(),
            self.state.generation.max(1).to_string(),
        ]);
        if let Some(n) = self.opts.gateway_buffer {
            a.extend(["--buffer".into(), n.to_string()]);
        }
        dk(&a.iter().map(String::as_str).collect::<Vec<_>>())?;
        dk(&["network", "connect", &inner, &name])?;
        self.state.gateways.insert(s.id.to_string(), (name, inner));
        Ok(())
    }

    /// Start collecting observations from every gateway.
    pub fn attach_observers(&mut self) -> Result<()> {
        self.collectors.clear();
        for (svc, (container, _)) in self.state.gateways.clone() {
            self.collectors.push(crate::gateway::Collector::start(
                &svc,
                &container,
                &self.state.instance,
                self.state.generation.max(1),
                self.bell.clone(),
            )?);
        }
        Ok(())
    }

    /// Observations collected since the last call.
    /// Arm a one-shot fault in a service's gateway (Q10: `fault-drop-after-commit`).
    pub fn inject_fault(&mut self, service: &str, decision: &str) -> Result<()> {
        self.inject_fault_choice(service, decision, "once")
    }

    pub fn inject_fault_choice(&mut self, service: &str, decision: &str, choice: &str) -> Result<()> {
        let c = self
            .collectors
            .iter_mut()
            .find(|c| c.service == service)
            .ok_or_else(|| anyhow!("{service} has no attached gateway"))?;
        c.apply_choice(decision, choice)
    }

    pub fn take_observations(&self) -> Vec<Observation> {
        self.collectors.iter().flat_map(|c| c.take()).collect()
    }

    pub fn observation_health(&self) -> Vec<(String, crate::gateway::Health)> {
        self.collectors.iter().map(|c| (c.service.clone(), c.health())).collect()
    }

    /// Primary/unique keys per service table (observer query).
    pub fn keys(&self) -> Result<TableKeys> {
        let mut m = BTreeMap::new();
        for s in &self.spec.services {
            let (Some(r), Some(c)) = (recipe_of(s), self.container(s.id.as_str())) else { continue };
            let Some(script) = &r.keys else { continue };
            let (ok, out, err) = exec_sh_as(c, r.exec_user.as_deref(), script)?;
            if !ok {
                bail!("{}: key introspection failed: {err}", s.id);
            }
            let rows = String::from_utf8_lossy(&out)
                .lines()
                .filter_map(|l| {
                    let p: Vec<&str> = l.split('|').collect();
                    (p.len() == 3)
                        .then(|| (p[0].to_string(), p[1].to_string(), p[2].split(',').map(String::from).collect()))
                })
                .collect();
            m.insert(s.id.to_string(), rows);
        }
        Ok(m)
    }

    /// Observer read of the given `<service>.<table>` namespaces, directly on
    /// the service container (never through a gateway, so it is not part of
    /// any actor's history). Tables of one database are read in a single
    /// REPEATABLE READ READ ONLY transaction. A table name found in several
    /// databases of one service is ambiguous and left out (rules that need it
    /// report unknown). Returns the snapshots, notes, and the wall time spent,
    /// which is the observer's perturbation of the trial.
    pub fn snapshot(&self, namespaces: &[String], moment: &str) -> Result<(Vec<StateSnapshot>, Vec<String>, Duration)> {
        let start = Instant::now();
        let mut by_service: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for ns in namespaces {
            let (svc, table) = ns.split_once('.').ok_or_else(|| anyhow!("namespace {ns} is not <service>.<table>"))?;
            if table.is_empty() || !table.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                bail!("unsupported table name in {ns}");
            }
            by_service.entry(svc).or_default().push(table);
        }
        let (mut snaps, mut notes) = (vec![], vec![]);
        for (svc, tables) in by_service {
            let spec = self
                .spec
                .services
                .iter()
                .find(|s| s.id.as_str() == svc)
                .ok_or_else(|| anyhow!("unknown service {svc}"))?;
            let (Some(r), Some(c)) = (recipe_of(spec), self.container(svc)) else {
                notes.push(format!("{svc}: no observer for this service"));
                continue;
            };
            let Some(script) = &r.rows else {
                notes.push(format!("{svc}: recipe has no row observer"));
                continue;
            };
            let (ok, out, err) =
                exec_sh_as(c, r.exec_user.as_deref(), &format!("GEO_TABLES='{}'; {script}", tables.join(" ")))?;
            if !ok {
                bail!("{svc}: observer read failed: {err}");
            }
            let mut found: BTreeMap<String, Vec<Vec<BTreeMap<String, Value>>>> = BTreeMap::new();
            for line in String::from_utf8_lossy(&out).lines() {
                let mut p = line.splitn(3, '\t');
                let (Some(_db), Some(t), Some(j)) = (p.next(), p.next(), p.next()) else { continue };
                let json = geo_contracts::json::parse(j.as_bytes()).map_err(|e| anyhow!("{svc}.{t}: rows: {e:?}"))?;
                let geo_contracts::json::Json::Arr(rows) = json else { bail!("{svc}.{t}: rows are not an array") };
                let rows = rows
                    .iter()
                    .map(|r| match json_value(r) {
                        Value::Map(m) => Ok(m),
                        _ => Err(anyhow!("{svc}.{t}: row is not an object")),
                    })
                    .collect::<Result<Vec<_>>>()?;
                found.entry(t.to_string()).or_default().push(rows);
            }
            for t in tables {
                match found.remove(t) {
                    Some(mut v) if v.len() == 1 => snaps.push(StateSnapshot {
                        ns: format!("{svc}.{t}"),
                        moment: moment.into(),
                        consistency: "repeatable_read_per_database".into(),
                        rows: v.remove(0),
                    }),
                    Some(v) => notes.push(format!("{svc}.{t}: table exists in {} databases (ambiguous)", v.len())),
                    None => notes.push(format!("{svc}.{t}: table not found")),
                }
            }
        }
        Ok((snaps, notes, start.elapsed()))
    }

    fn wait_ready(&self, s: &ServiceSpec, name: &str) -> Result<()> {
        let deadline = Instant::now() + self.opts.ready_timeout;
        let recipe = recipe_of(s);
        let running_since = Instant::now();
        loop {
            let running =
                dk(&["inspect", "-f", "{{.State.Running}}", name]).map(|o| o.trim() == "true").unwrap_or(false);
            if !running {
                let logs = docker()
                    .args(["logs", "--tail", "15", name])
                    .output()
                    .map(|o| String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).into_owned())
                    .unwrap_or_default();
                bail!("{} exited during startup: {}", s.id, logs.lines().collect::<Vec<_>>().join(" | "));
            }
            let ready = match (&recipe, s.healthcheck.is_empty()) {
                (Some(r), _) => exec_sh_as(name, r.exec_user.as_deref(), &r.ready).map(|x| x.0).unwrap_or(false),
                (None, false) => exec_argv(name, &s.healthcheck),
                // No readiness evidence at all: a weak "still running after 3 s"
                // (recorded in the service's facts by the planner as a limitation).
                (None, true) => running_since.elapsed() > Duration::from_secs(3),
            };
            if ready {
                return Ok(());
            }
            if Instant::now() > deadline {
                let logs = docker()
                    .args(["logs", "--tail", "15", name])
                    .output()
                    .map(|o| String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).into_owned())
                    .unwrap_or_default();
                bail!(
                    "{} not ready within {:?}; last output: {}",
                    s.id,
                    self.opts.ready_timeout,
                    logs.lines().collect::<Vec<_>>().join(" | ")
                );
            }
            std::thread::sleep(Duration::from_millis(400));
        }
    }

    fn snapshot_template(&self, id: &str) -> Result<()> {
        let s = self.service(id).unwrap();
        if let (Some(r), Some(c)) = (recipe_of(s), self.container(id))
            && let Some(snap) = &r.snapshot
        {
            let (ok, _, err) = exec_sh_as(c, r.exec_user.as_deref(), snap)?;
            if !ok {
                bail!("{id}: template snapshot failed: {err}");
            }
        }
        Ok(())
    }

    /// State projection digests of every recipe service.
    pub fn projections(&self) -> Result<BTreeMap<String, String>> {
        let mut m = BTreeMap::new();
        for s in &self.spec.services {
            let Some(r) = recipe_of(s) else { continue };
            let c = self.container(s.id.as_str()).ok_or_else(|| anyhow!("{} not running", s.id))?;
            let (ok, out, err) = exec_sh_as(c, r.exec_user.as_deref(), &r.digest)?;
            if !ok {
                bail!("{}: state projection failed: {err}", s.id);
            }
            m.insert(s.id.to_string(), format!("sha256:{}", hex::encode(Sha256::digest(&out))));
        }
        Ok(m)
    }

    fn recreate(&mut self, id: &str, log: &dyn Fn(&str)) -> Result<()> {
        if let Some(c) = self.state.containers.remove(id) {
            dk(&["rm", "-f", "-v", &c])?;
        }
        self.start(id, log)?;
        self.snapshot_template(id)
    }

    /// Make sure every gateway has delivered the observations it queued before
    /// this call: a barrier acknowledged over each control stream, waiting at
    /// most `limit` in all. A gateway that does not acknowledge in time (an
    /// older gateway, a broken channel) is covered by the fixed wait this
    /// replaces: the caller has then waited `limit`, the old timer. Returns
    /// how it was decided: "barrier", "timer" (fallback or `GEO_PERF_LEGACY`)
    /// or "none" (no gateways).
    pub fn flush_gateways(&mut self, limit: Duration) -> &'static str {
        if self.collectors.is_empty() {
            return "none";
        }
        if legacy_timers() {
            std::thread::sleep(limit);
            return "timer";
        }
        let deadline = Instant::now() + limit;
        let mut sent = vec![];
        for (i, c) in self.collectors.iter_mut().enumerate() {
            match c.flush_request() {
                Ok(id) => sent.push((i, id)),
                Err(_) => {
                    // The channel is broken: wait out the timer instead.
                    let left = deadline.saturating_duration_since(Instant::now());
                    std::thread::sleep(left);
                    return "timer";
                }
            }
        }
        for (i, id) in sent {
            let left = deadline.saturating_duration_since(Instant::now());
            if !self.collectors[i].wait_ack(&id, left) {
                return "timer";
            }
        }
        "barrier"
    }

    /// Stop and remove application processes (except `keep`): consumers are
    /// fenced and their connections closed, so unacknowledged deliveries
    /// return to their queues.
    fn fence(&mut self, keep: &[String]) -> Result<()> {
        let apps: Vec<String> = start_order(&self.spec)
            .into_iter()
            .rev()
            .filter(|i| self.service(i.as_str()).is_some_and(|s| s.kind == ServiceKind::Application))
            .map(|i| i.to_string())
            .filter(|i| !keep.contains(i))
            .collect();
        for a in apps {
            if let Some(c) = self.state.containers.remove(&a) {
                // A keepalive (`sleep infinity`) ignores SIGTERM: stopping it
                // only waits out the timeout, so it is removed at once.
                if !self.keepalive_apps.contains(&a) || legacy_timers() {
                    let _ = dk(&["stop", "-t", "5", &c]);
                }
                dk(&["rm", "-f", "-v", &c])?;
            }
        }
        Ok(())
    }

    /// The reset barrier. Always returns a receipt for the new generation;
    /// the environment only permits a trial if that receipt is complete.
    pub fn reset(&mut self, ctl: &ResetControl, log: &dyn Fn(&str)) -> Result<ResetReceipt> {
        self.state.generation += 1;
        let generation = self.state.generation;
        let mut at = Instant::now();
        let mut phases: BTreeMap<String, u64> = BTreeMap::new();
        let mut participants = vec![];
        let mut failed: Option<String> = None;
        let order = start_order(&self.spec);
        let backing: Vec<String> = order
            .iter()
            .filter(|i| self.service(i.as_str()).is_some_and(|s| s.kind != ServiceKind::Application))
            .map(|i| i.to_string())
            .collect();
        let apps: Vec<String> = order
            .iter()
            .filter(|i| self.service(i.as_str()).is_some_and(|s| s.kind == ServiceKind::Application))
            .map(|i| i.to_string())
            .collect();
        let skip = |i: &str| ctl.skip.iter().any(|s| s == i);
        // 1-2. Fence.
        let keep: Vec<String> = ctl.skip.clone();
        // Applications that only host actors are fenced in place and proven
        // equal to a fresh container (`inplace`); the others are removed and
        // recreated below.
        let mut in_place: BTreeMap<String, std::thread::JoinHandle<Result<String, String>>> = BTreeMap::new();
        let mut recreate_why: BTreeMap<String, String> = BTreeMap::new();
        for a in apps.iter().rev().filter(|a| !keep.contains(a)) {
            if !self.state.containers.contains_key(a) {
                continue;
            }
            match self.fence_in_place(a) {
                // The filesystem half runs beside the rest of the reset.
                Ok(check) => {
                    in_place.insert(a.clone(), std::thread::spawn(move || check.run()));
                }
                Err(why) => {
                    recreate_why.insert(a.clone(), why);
                }
            }
        }
        let mut in_place_notes: BTreeMap<String, String> = BTreeMap::new();
        let mut removable = keep.clone();
        removable.extend(in_place.keys().cloned());
        if let Err(e) = self.fence(&removable) {
            failed = Some(format!("fencing failed: {e:#}"));
        }
        lap(&mut phases, "fence_ms", &mut at);
        // Applications are fenced: let gateways flush the previous trial's
        // observations, then move collectors to the new generation.
        if !self.collectors.is_empty() {
            let how = self.flush_gateways(Duration::from_millis(500));
            self.last_flush = how;
            for c in &mut self.collectors {
                let _ = c.reset(generation);
            }
        }
        lap(&mut phases, "flush_ms", &mut at);
        // 3. Reset backing services.
        let mut methods: BTreeMap<String, String> = BTreeMap::new();
        for id in backing {
            if failed.is_some() {
                methods.insert(id, "not_reset".into());
                continue;
            }
            if skip(&id) {
                methods.insert(id, "skipped".into());
                continue;
            }
            let s = self.service(&id).unwrap().clone();
            let deterministic = self.state.baseline.get(&id).is_none_or(|b| b.1);
            let targeted = self.opts.targeted
                && !ctl.recreate_all
                && deterministic
                && !matches!(s.reset, ResetMethod::Recreate | ResetMethod::None);
            let res = if targeted {
                let r = recipe_of(&s).unwrap();
                match r
                    .restore
                    .as_deref()
                    .map(|script| exec_sh_as(self.container(&id).unwrap(), r.exec_user.as_deref(), script))
                {
                    Some(Ok((true, _, _))) => Ok(s.reset.as_str().to_string()),
                    Some(Ok((false, _, err))) => Err(anyhow!("{} failed: {err}", s.reset.as_str())),
                    Some(Err(e)) => Err(e),
                    None => Err(anyhow!("recipe declares no restore")),
                }
            } else {
                self.recreate(&id, log).map(|_| "recreate".to_string())
            };
            match res {
                Ok(m) => {
                    methods.insert(id.clone(), m);
                }
                Err(e) => {
                    methods.insert(id.clone(), "failed".into());
                    failed = Some(format!("{id}: {e:#}"));
                }
            }
            if ctl.fail_after.as_deref() == Some(id.as_str()) {
                failed = Some(format!("injected failure after resetting {id}"));
            }
        }
        lap(&mut phases, "backing_ms", &mut at);
        // 3b. Tool ledgers and model cursors (the controlled tool world).
        let tool_participants = if failed.is_none() {
            self.reset_tools(&ctl.skip, !self.collectors.is_empty())
        } else {
            self.spec
                .tools
                .iter()
                .map(|t| t.tool.clone())
                .chain(self.spec.models.iter().map(|m| m.id.clone()))
                .map(|resource| ResetParticipant {
                    resource,
                    method: "not_reset".into(),
                    verified: false,
                    detail: "not_reset: state from the previous trial may remain".into(),
                })
                .collect()
        };
        lap(&mut phases, "tools_ms", &mut at);
        // 4. Recreate application processes.
        for id in apps {
            if skip(&id) {
                methods.insert(id, "skipped".into());
                continue;
            }
            if failed.is_some() {
                methods.insert(id, "not_reset".into());
                continue;
            }
            if let Some(h) = in_place.remove(&id) {
                match h.join().unwrap_or_else(|_| Err("verification panicked".into())) {
                    Ok(note) => {
                        in_place_notes.insert(id.clone(), note);
                        methods.insert(id, "in_place".into());
                        continue;
                    }
                    Err(why) => {
                        // Not provable in place: recreate from the image.
                        recreate_why.insert(id.clone(), why);
                        if let Some(c) = self.state.containers.remove(&id) {
                            let _ = dk(&["rm", "-f", "-v", &c]);
                        }
                    }
                }
            }
            match self.start(&id, log) {
                Ok(()) => {
                    methods.insert(id, "recreate".into());
                }
                Err(e) => {
                    methods.insert(id.clone(), "failed".into());
                    failed = Some(format!("{id}: {e:#}"));
                }
            }
        }
        lap(&mut phases, "apps_ms", &mut at);
        // 5. Verify.
        let now = if failed.is_none() { self.projections().ok() } else { None };
        for s in &self.spec.services {
            let id = s.id.to_string();
            let method = methods.get(&id).cloned().unwrap_or_else(|| "not_reset".into());
            let (verified, detail) = match (method.as_str(), s.kind) {
                ("skipped" | "not_reset" | "failed", _) => {
                    (false, format!("{method}: state from the previous trial may remain"))
                }
                ("in_place", ServiceKind::Application) => (
                    true,
                    format!(
                        "in place: every process outside the start-up baseline killed, process set equals the keepalive baseline, no volume or mount, /dev/shm empty, filesystem: {}; the keepalive's own memory is reused (it runs no agent code; not observed)",
                        in_place_notes.get(&id).map(String::as_str).unwrap_or("")
                    ),
                ),
                (_, ServiceKind::Application) => (
                    true,
                    match recreate_why.get(&id) {
                        Some(why) => format!(
                            "process recreated from its image; memory cleared by recreation (not observed); in place not used: {why}"
                        ),
                        None => "process recreated from its image; memory cleared by recreation (not observed)".into(),
                    },
                ),
                (_, ServiceKind::Opaque) => (true, "fresh container; no state projection".into()),
                (m, ServiceKind::Recipe) => {
                    let (base, det) = self.state.baseline.get(&id).cloned().unwrap_or_default();
                    match now.as_ref().and_then(|n| n.get(&id)) {
                        Some(d) if *d == base => (true, format!("{m}; projection equals baseline {}", &base[..19])),
                        Some(d) if !det && m == "recreate" => (
                            true,
                            format!(
                                "fresh container; projection {} is nondeterministic so it is not compared",
                                &d[..19]
                            ),
                        ),
                        Some(d) => {
                            (false, format!("{m}; projection {} differs from baseline {}", &d[..19], &base[..19]))
                        }
                        None => (false, format!("{m}; projection unavailable")),
                    }
                }
            };
            participants.push(ResetParticipant { resource: s.id.clone(), method, verified, detail });
        }
        participants.extend(tool_participants);
        lap(&mut phases, "verify_ms", &mut at);
        self.last_reset = phases;
        let complete = failed.is_none() && participants.iter().all(|p| p.verified);
        let mut unknown = self.unknown_state();
        if let Some(f) = &failed {
            unknown.push(format!("reset failed: {f}"));
        }
        let receipt = ResetReceipt {
            environment: Id::new(self.state.instance.clone())?,
            generation,
            participants,
            unknown_state: unknown,
            complete,
        };
        self.state.last_receipt = Some(String::from_utf8(receipt.encode())?);
        Ok(receipt)
    }

    /// Permission to start the next trial: requires a complete receipt for
    /// the current generation. A partial reset never yields a permit.
    pub fn permit_trial(&self) -> Result<TrialPermit> {
        let r = self.state.last_receipt.as_ref().ok_or_else(|| anyhow!("no reset receipt"))?;
        let r = ResetReceipt::decode(r.as_bytes())?;
        if r.generation != self.state.generation {
            bail!("latest receipt is for generation {}, environment is at {}", r.generation, self.state.generation);
        }
        if !r.complete {
            let bad: Vec<String> = r
                .participants
                .iter()
                .filter(|p| !p.verified)
                .map(|p| format!("{} ({})", p.resource, p.detail))
                .collect();
            bail!("reset generation {} is incomplete: {}", r.generation, bad.join("; "));
        }
        Ok(TrialPermit { instance: self.state.instance.clone(), generation: r.generation })
    }

    /// Recover from an incomplete reset: recreate every participant.
    pub fn recover(&mut self, log: &dyn Fn(&str)) -> Result<ResetReceipt> {
        self.reset(&ResetControl { recreate_all: true, ..Default::default() }, log)
    }

    /// Remove every container, the network, built images and the snapshot copy.
    /// Remove everything this instance owns; returns every failure (never silent).
    pub fn teardown(&mut self, remove_images: bool) -> Vec<String> {
        fn rm(problems: &mut Vec<String>, args: &[&str]) {
            if let Err(e) = dk(args) {
                problems.push(format!("{e:#}"));
            }
        }
        let mut problems = vec![];
        for c in self.state.containers.values() {
            rm(&mut problems, &["rm", "-f", "-v", c]);
        }
        // Anything carrying this instance's owner label (e.g. a failed start).
        match dk(&[
            "ps",
            "-aq",
            "--filter",
            &format!("label={LABEL_OWNER}={}/{}", self.opts.owner, self.state.instance),
        ]) {
            Ok(out) => {
                for c in out.lines() {
                    rm(&mut problems, &["rm", "-f", "-v", c]);
                }
            }
            Err(e) => problems.push(format!("listing owned containers failed: {e:#}")),
        }
        self.state.containers.clear();
        self.collectors.clear();
        for (_, (_, inner)) in std::mem::take(&mut self.state.gateways) {
            rm(&mut problems, &["network", "rm", &inner]);
        }
        rm(&mut problems, &["network", "rm", &self.state.network]);
        if let Some(img) = self.state.gateway_image.take() {
            rm(&mut problems, &["rmi", "-f", &img]);
        }
        if remove_images {
            for img in self.state.images.values() {
                rm(&mut problems, &["rmi", "-f", img]);
            }
            // Images this environment pulled stay for the next run while the disk has room
            // (`images::keep_after_run`); otherwise they are removed, and ones still used by another
            // run stay in the ledger. `geo gc` removes whatever is left.
            let (_, kept) = crate::images::release_after_run(&self.state.pulled, self.opts.pull_ledger.as_deref());
            self.state.pulled = kept;
        }
        let _ = std::fs::remove_dir_all(&self.state.snapshot_dir);
        // R11: the CA key goes with the environment.
        if let Some(d) = self.state.tls.take() {
            geo_tls::remove(std::path::Path::new(&d));
        }
        if let Some(f) = self.vault_file() {
            let _ = std::fs::remove_file(f);
        }
        problems
    }

    /// Run a command in a service (tests and harnesses).
    pub fn exec(&self, id: &str, script: &str) -> Result<String> {
        let c = self.container(id).ok_or_else(|| anyhow!("no running service {id}"))?;
        let (ok, out, err) = exec_sh(c, script)?;
        if !ok {
            bail!("{id}: {err}");
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Run a command in a service and return its raw output (a file's bytes), or None when it failed.
    pub fn exec_bytes(&self, id: &str, script: &str) -> Result<Option<Vec<u8>>> {
        let c = self.container(id).ok_or_else(|| anyhow!("no running service {id}"))?;
        let (ok, out, _) = exec_sh(c, script)?;
        Ok(ok.then_some(out))
    }

    /// Start a command in a service without waiting (a live actor): stdout
    /// and stderr are piped to the caller. Killing the returned client does
    /// not stop the process inside the container; the next reset's fence does.
    pub fn spawn(&self, id: &str, script: &str) -> Result<std::process::Child> {
        let c = self.container(id).ok_or_else(|| anyhow!("no running service {id}"))?;
        docker()
            .args(["exec", c, "sh", "-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("starting a command in {id}"))
    }

    /// `spawn` with a marker in the process's environment (`GEO_ACTOR_RUN`), so
    /// [`Env::kill_marked`] can find every process of that run (R7 crash/restart).
    pub fn spawn_marked(&self, id: &str, script: &str, mark: &str) -> Result<std::process::Child> {
        if !mark.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
            bail!("run marker {mark:?} has characters a shell would interpret");
        }
        self.spawn(id, &format!("export GEO_ACTOR_RUN={mark}; {script}"))
    }

    /// Kill (SIGKILL) every process in the service's container whose environment carries the
    /// marker, whatever it was forked from: a crash, not a stop. Killing the local `docker exec`
    /// client would leave the process running, so the kill runs in the container.
    pub fn kill_marked(&self, id: &str, mark: &str) -> Result<()> {
        if !mark.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
            bail!("run marker {mark:?} has characters a shell would interpret");
        }
        let c = self.container(id).ok_or_else(|| anyhow!("no running service {id}"))?;
        let script = format!(
            "for p in /proc/[0-9]*; do if tr '\\0' '\\n' < \"$p/environ\" 2>/dev/null | grep -qx 'GEO_ACTOR_RUN={mark}'; then kill -9 \"${{p#/proc/}}\" 2>/dev/null; fi; done; true"
        );
        let out = docker().args(["exec", c, "sh", "-c", &script]).output().context("killing an actor's processes")?;
        if !out.status.success() {
            bail!("killing the processes of {mark} in {id}: {}", String::from_utf8_lossy(&out.stderr));
        }
        Ok(())
    }

    /// Tell every tool gateway which fault classes (`FaultClass::as_str`) it offers on effectful
    /// calls until the next reset. Returns (tool, command id) per gateway; each acknowledges `accepted`.
    pub fn set_fault_classes(&mut self, classes: &[&str]) -> Result<Vec<(String, Id)>> {
        let tools: Vec<String> = self.spec.tools.iter().map(|t| t.tool.to_string()).collect();
        let mut sent = vec![];
        for c in self.collectors.iter_mut().filter(|c| tools.contains(&c.service)) {
            let choice = if classes.is_empty() { "none".to_string() } else { classes.join("+") };
            sent.push((c.service.clone(), c.permit("geo-faults", &choice)?));
        }
        Ok(sent)
    }

    /// Tell every tool gateway that `actor`'s process is gone: its held calls are dropped, never
    /// dispatched. Returns (tool, command id) per gateway.
    pub fn discard_actor(&mut self, actor: &str) -> Result<Vec<(String, Id)>> {
        let tools: Vec<String> = self.spec.tools.iter().map(|t| t.tool.to_string()).collect();
        let mut sent = vec![];
        for c in self.collectors.iter_mut().filter(|c| tools.contains(&c.service)) {
            sent.push((c.service.clone(), c.permit("geo-crash", actor)?));
        }
        Ok(sent)
    }

    /// A service's address on the trial network (what a gateway sees as the
    /// caller's peer address).
    pub fn address(&self, id: &str) -> Result<String> {
        let c = self.container(id).ok_or_else(|| anyhow!("no running service {id}"))?;
        let f = format!("{{{{(index .NetworkSettings.Networks \"{}\").IPAddress}}}}", self.state.network);
        let ip = dk(&["inspect", "-f", &f, c])?.trim().to_string();
        if ip.is_empty() {
            bail!("{id} has no address on {}", self.state.network);
        }
        Ok(ip)
    }

    /// Tell every tool gateway that calls from `address` belong to `actor`
    /// (until the next reset). Returns (tool, command id) per gateway: a
    /// controlled gateway acknowledges each `accepted`.
    pub fn map_actor(&mut self, actor: &str, address: &str) -> Result<Vec<(String, Id)>> {
        let tools: Vec<String> = self.spec.tools.iter().map(|t| t.tool.to_string()).collect();
        let mut sent = vec![];
        for c in self.collectors.iter_mut().filter(|c| tools.contains(&c.service)) {
            sent.push((c.service.clone(), c.permit("geo-actor", &format!("{actor}@{address}"))?));
        }
        Ok(sent)
    }

    pub fn save(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&self.state)?)
    }

    pub fn load(bytes: &[u8], opts: EnvOptions) -> Result<Env> {
        let state: EnvState = serde_json::from_slice(bytes)?;
        // Records written before geo/2 lack later list fields; migrate them.
        let spec = geo_contracts::compat::decode_environment_spec(state.spec.as_bytes())?;
        let mut env = Env {
            spec,
            state,
            opts,
            collectors: vec![],
            last_reset: BTreeMap::new(),
            provision_phases: BTreeMap::new(),
            last_flush: "none",
            app_baselines: BTreeMap::new(),
            keepalive_apps: Default::default(),
            bell: crate::gateway::new_bell(),
            not_started: vec![],
        };
        if let Some(f) = env.vault_file().filter(|f| f.exists()) {
            env.opts.secrets = crate::plan::Secrets(serde_json::from_slice(&std::fs::read(f)?)?);
        }
        Ok(env)
    }
}

/// Per database: (table, key kind, columns) for primary and unique keys.
pub type TableKeys = BTreeMap<String, Vec<(String, String, Vec<String>)>>;

fn json_value(j: &geo_contracts::json::Json) -> Value {
    Value::from_plain_json(j)
}

#[cfg(test)]
mod tests {
    /// ADR-0053: a wrapped MCP configuration goes into the sandbox's copy as the project had it (the proxy's program is
    /// not in the image), whatever the file is called; other files are copied as they are.
    #[test]
    fn a_wrapped_mcp_configuration_is_exported_as_it_was() {
        let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let plain = "{\"servers\": [{\"name\": \"t\", \"type\": \"http\", \"url\": \"http://tools.example/mcp\"}]}";
        let wrapped = geo_discover::mcp_wrap::wrap_text(
            plain,
            &geo_discover::mcp_wrap::Wrapper { geo: "/opt/geo", before: &[], pack: None, project: None },
            None,
        )
        .unwrap()
        .text;
        assert_ne!(wrapped, plain);
        std::fs::write(from.path().join("mcp.json"), &wrapped).unwrap();
        std::fs::write(from.path().join("a.txt"), "x").unwrap();
        let files = [std::path::PathBuf::from("mcp.json"), std::path::PathBuf::from("a.txt")];
        super::export_snapshot(from.path(), &files, to.path()).unwrap();
        assert_eq!(std::fs::read_to_string(to.path().join("mcp.json")).unwrap(), plain);
        assert_eq!(std::fs::read_to_string(to.path().join("a.txt")).unwrap(), "x");
    }

    #[test]
    fn dockerfile_bases_skip_stages_variables_and_scratch() {
        let d = "FROM --platform=${BUILDPLATFORM} mcr.microsoft.com/dotnet/sdk:7.0 AS build\nFROM python:3.11-slim AS base\nFROM base AS dev\nFROM ${IMG}\nFROM scratch\nFROM alpine\n";
        assert_eq!(
            super::dockerfile_bases(d),
            vec!["mcr.microsoft.com/dotnet/sdk:7.0", "python:3.11-slim", "alpine:latest"]
        );
    }
}

/// True when a service's start-up failure reads as a missing network (a name that cannot be resolved, a host that
/// cannot be reached), not a defect of the service.
pub fn network_failure(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("exited during startup")
        && [
            "dns lookup error",
            "temporary failure in name resolution",
            "could not resolve host",
            "could not resolve",
            "getaddrinfo",
            "enotfound",
            "eai_again",
            "network is unreachable",
            "no route to host",
            "name or service not known",
            "unable to resolve",
            "failed to connect to",
            "apkindex.tar.gz",
            "unable to get local issuer",
        ]
        .iter()
        .any(|m| t.contains(m))
}

#[cfg(test)]
mod network_failure_tests {
    use super::network_failure;

    #[test]
    fn only_a_missing_network_at_start_counts() {
        let apk = "frontend exited during startup: fetch https://dl-cdn.alpinelinux.org/alpine/v3.21/main/aarch64/APKINDEX.tar.gz | WARNING: updating and opening https://dl-cdn.alpinelinux.org/alpine/v3.21/main: DNS lookup error";
        assert!(network_failure(apk));
        assert!(network_failure(
            "web exited during startup: npm ERR! code EAI_AGAIN | getaddrinfo EAI_AGAIN registry.npmjs.org"
        ));
        // A crash with another cause is a defect of the service, not the network.
        assert!(!network_failure("web exited during startup: Error: Cannot find module './server'"));
        // Not ready within the time limit is not "exited at start".
        assert!(!network_failure("web not ready within 30s; last output: dns lookup error"));
    }
}
