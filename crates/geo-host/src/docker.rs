//! Thin driver for the Docker CLI. Every container Geometer creates carries
//! `geometer.host=<host id>` plus a kind and owner, so cleanup is keyed on
//! ownership labels and never touches unrelated containers.

use anyhow::{Context, Result, bail};
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const LABEL_HOST: &str = "geometer.host";
pub const LABEL_KIND: &str = "geometer.kind";
pub const LABEL_OWNER: &str = "geometer.owner";
pub const LABEL_PID: &str = "geometer.pid";

pub fn docker() -> Command {
    match std::env::var_os("GEO_DOCKER") {
        Some(d) => Command::new(d),
        // A Docker command line installed while this process runs (Homebrew's folder, Docker Desktop's) is
        // used even if this process's PATH does not have its folder (a Desktop app started from Finder).
        None => Command::new(crate::docker_setup::find("docker").unwrap_or_else(|| "docker".into())),
    }
}

/// Run a short docker command and return stdout; fails with stderr on error.
pub fn run(args: &[&str]) -> Result<String> {
    let out =
        docker().args(args).stdin(Stdio::null()).output().with_context(|| format!("docker {}", args.join(" ")))?;
    if !out.status.success() {
        bail!("docker {} failed: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn ok(args: &[&str]) -> bool {
    docker()
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub const MAX_CAPTURE: usize = 8 * 1024 * 1024;

fn capped(mut r: impl Read) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 65536];
    let mut truncated = false;
    while let Ok(n) = r.read(&mut chunk) {
        if n == 0 {
            break;
        }
        let room = MAX_CAPTURE.saturating_sub(buf.len());
        if n > room {
            truncated = true;
        }
        buf.extend_from_slice(&chunk[..n.min(room)]);
    }
    (buf, truncated)
}

#[derive(Debug)]
pub struct Exec {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub truncated: bool,
    pub duration: Duration,
}

/// Run `cmd` (a docker CLI invocation) with a deadline and a cancellation
/// flag. On timeout or cancellation `on_abort` is called (it must stop the
/// work inside the sandbox, e.g. kill the container) and the client is
/// reaped; partial output is kept.
pub fn exec_bounded(mut cmd: Command, timeout: Duration, cancel: &AtomicBool, on_abort: &dyn Fn()) -> Result<Exec> {
    let t0 = Instant::now();
    let mut child =
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("spawning docker")?;
    let (o, e) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let ho = std::thread::spawn(move || capped(o));
    let he = std::thread::spawn(move || capped(e));
    let (mut timed_out, mut cancelled) = (false, false);
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if t0.elapsed() > timeout {
            timed_out = true;
        } else if cancel.load(Ordering::SeqCst) {
            cancelled = true;
        }
        if timed_out || cancelled {
            on_abort();
            let _ = child.kill();
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let (stdout, t1) = ho.join().unwrap();
    let (stderr, t2) = he.join().unwrap();
    Ok(Exec {
        exit_code: status.and_then(|s| s.code()),
        stdout,
        stderr,
        timed_out,
        cancelled,
        truncated: t1 || t2,
        duration: t0.elapsed(),
    })
}

/// Image digest (repo digest when pulled from a registry, else image id).
pub fn image_digest(image: &str) -> Option<String> {
    let s = run(&[
        "image",
        "inspect",
        "--format",
        "{{if .RepoDigests}}{{index .RepoDigests 0}}{{else}}{{.Id}}{{end}}",
        image,
    ])
    .ok()?;
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// Containers carrying this host's label, as (id, labels).
pub fn owned_containers(host: &str) -> Result<Vec<(String, String)>> {
    let out =
        run(&["ps", "-a", "--filter", &format!("label={LABEL_HOST}={host}"), "--format", "{{.ID}}\t{{.Labels}}"])?;
    Ok(out.lines().filter_map(|l| l.split_once('\t')).map(|(a, b)| (a.to_string(), b.to_string())).collect())
}

pub fn label_value(labels: &str, key: &str) -> Option<String> {
    labels.split(',').find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v.to_string()))
}

/// Oldest Docker engine Geometer supports. It is tested with the version in
/// `toolchains.lock`; older engines lack options the sandboxes rely on.
pub const MIN_DOCKER_MAJOR: u32 = 24;

/// True when `preflight` said Docker is missing or stopped: the two cases Geometer can offer to set up. The
/// words are `preflight`'s own, matched here, next to them, so they change together.
pub fn is_missing_or_stopped(message: &str) -> bool {
    message.starts_with("Docker is not installed") || message.starts_with("Docker is not running")
}

/// What the container runtime looks like: `Ok("29.8.0 (Docker Desktop)")`,
/// or a plain-language problem with what to do about it. Bounded in time
/// (a hung daemon must not hang the caller).
pub fn preflight() -> std::result::Result<String, String> {
    let mut cmd = docker();
    cmd.args(["version", "--format", "{{.Server.Version}}"]);
    let cancel = AtomicBool::new(false);
    let out = match exec_bounded(cmd, Duration::from_secs(15), &cancel, &|| {}) {
        Ok(o) => o,
        Err(e) => {
            let missing = e
                .chain()
                .any(|c| c.downcast_ref::<std::io::Error>().is_some_and(|i| i.kind() == std::io::ErrorKind::NotFound));
            return Err(if missing {
                "Docker is not installed (or is not on your PATH), and Geometer needs a container runtime to run checks in isolation. Install Docker (Docker Desktop, Colima or Docker Engine) and try again. Nothing was started.".into()
            } else {
                format!("Docker could not be started: {e:#}. Nothing was started.")
            });
        }
    };
    if out.timed_out {
        return Err(
            "Docker did not answer within 15 seconds, so nothing was started. Restart Docker and try again.".into()
        );
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.exit_code != Some(0) || text.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(
            if err.contains("Cannot connect")
                || err.contains("daemon")
                || err.contains("docker.sock")
                || text.is_empty()
            {
                "Docker is not running, so nothing was started. Start Docker (open Docker Desktop, or start your Docker engine) and try again.".into()
            } else {
                format!(
                    "Docker reported a problem, so nothing was started: {}",
                    err.lines().next().unwrap_or("").trim()
                )
            },
        );
    }
    let major: Option<u32> = text.split('.').next().and_then(|m| m.parse().ok());
    match major {
        Some(m) if m < MIN_DOCKER_MAJOR => Err(format!(
            "Docker {text} is older than Geometer supports (version {MIN_DOCKER_MAJOR} or newer), so nothing was started. Update Docker and try again."
        )),
        None => Err(format!(
            "Geometer could not tell which Docker version this is ({text}), so nothing was started. Update Docker and try again."
        )),
        Some(_) => {
            let os = run(&["info", "--format", "{{.OperatingSystem}}"]).unwrap_or_default();
            Ok(if os.trim().is_empty() { text } else { format!("{text} ({})", os.trim()) })
        }
    }
}
