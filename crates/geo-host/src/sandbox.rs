//! Container sandboxes (execution provider "docker").
//!
//! A sandbox is one container that owns every process started in it: the
//! container is the process-ownership boundary (the R0 probe measured that
//! exec'd processes survive their client, and that detached children remain
//! in the container). Source enters as a copy of the snapshot, never a bind
//! mount of the checkout. The daemon socket is never mounted. Network is
//! either none, or bridge during the prepare phase and disconnected (and the
//! disconnection verified) before tests run.

use crate::docker::{self, Exec, LABEL_HOST, LABEL_KIND, LABEL_OWNER, LABEL_PID};
use anyhow::{Context, Result, bail};
use geo_contracts::{
    EndpointAction, EndpointPolicy, EndpointPurpose, ModelAccess, NetworkPolicy, ProjectRevision, SandboxSession,
    SessionMode,
};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

pub const WORKSPACE: &str = "/workspace";
/// Unprivileged identity used for test targets.
pub const TEST_USER: &str = "1000:1000";

#[derive(Debug, Clone)]
pub struct Limits {
    pub memory: String,
    pub cpus: String,
    pub pids: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { memory: "4g".into(), cpus: "4".into(), pids: 4096 }
    }
}

pub struct Sandbox {
    pub id: String,
    pub container: String,
    pub image: String,
    pub image_digest: Option<String>,
    pub network: NetworkPolicy,
    pub network_connected: bool,
    /// Whether blocked egress was verified by a probe after disconnecting
    /// (None: never disconnected; Some(false): no probe was possible).
    pub egress_verified: Option<bool>,
    pub limits: Limits,
    pub revision: ProjectRevision,
    pub mode: SessionMode,
    /// Process command lines present right after creation (the baseline for
    /// leak detection).
    baseline: Vec<String>,
    removed: bool,
    /// Image pulled for this sandbox (removed with it) and the ledger it is in.
    pulled: Option<(String, Option<PathBuf>)>,
}

pub struct CreateSpec<'a> {
    pub host_id: &'a str,
    pub kind: &'a str,
    pub owner: &'a str,
    pub image: &'a str,
    pub network: NetworkPolicy,
    pub mode: SessionMode,
    pub limits: Limits,
    pub root: &'a Path,
    pub files: &'a [PathBuf],
    pub revision: ProjectRevision,
    /// Main process; interactive sessions use a shell with a TTY.
    pub main: Vec<String>,
    pub tty: bool,
    /// Pull ledger: an image this sandbox pulls is recorded and removed with it.
    pub pull_ledger: Option<&'a Path>,
}

/// Copy the snapshot files into the container's workspace via a tar stream.
fn copy_snapshot(container: &str, root: &Path, files: &[PathBuf]) -> Result<()> {
    let mut list = tempfile_path("geo-files");
    {
        let mut f = std::fs::File::create(&list)?;
        for p in files {
            f.write_all(p.to_string_lossy().as_bytes())?;
            f.write_all(b"\n")?;
        }
    }
    let mut tar = Command::new("tar");
    // Host filesystem metadata (macOS extended attributes, resource forks,
    // ACLs) is not part of the snapshot and is rejected by container filesystems.
    tar.env("COPYFILE_DISABLE", "1").arg("--no-xattrs");
    if cfg!(target_os = "macos") {
        tar.args(["--no-mac-metadata", "--no-acls"]);
    }
    let tar = tar
        .arg("-C")
        .arg(root)
        .arg("-cf")
        .arg("-")
        .arg("-T")
        .arg(&list)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("tar")?;
    let status = docker::docker()
        .args(["cp", "-", &format!("{container}:{WORKSPACE}")])
        .stdin(tar.stdout.unwrap())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()?;
    std::fs::remove_file(&list).ok();
    list.clear();
    if !status.status.success() {
        bail!("copying snapshot: {}", String::from_utf8_lossy(&status.stderr));
    }
    Ok(())
}

/// Host-provided helper files available to targets at /geo/support.
pub const SUPPORT_FILES: &[(&str, &str)] = &[(
    "resolve-all.gradle",
    // Resolves every resolvable configuration so a later --offline test run
    // has runtime-only test dependencies (e.g. the JUnit platform launcher).
    "allprojects {\n  tasks.register('geoResolveAll') {\n    notCompatibleWithConfigurationCache('resolves configurations at execution')\n    doLast {\n      project.configurations.findAll { it.canBeResolved }.each { c ->\n        try { c.resolve() } catch (Exception e) { logger.warn(\"geo: could not resolve ${c.name}: ${e.message}\") }\n      }\n    }\n  }\n}\n",
)];

fn install_support_files(container: &str) -> Result<()> {
    for (name, content) in SUPPORT_FILES {
        let mut child = docker::docker()
            .args(["exec", "-i", container, "sh", "-c", &format!("cat > /geo/support/{name}")])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().unwrap().write_all(content.as_bytes())?;
        let out = child.wait_with_output()?;
        if !out.status.success() {
            bail!("writing support file {name}: {}", String::from_utf8_lossy(&out.stderr));
        }
    }
    Ok(())
}

pub fn tempfile_path(prefix: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ))
}

impl Sandbox {
    pub fn create(spec: CreateSpec) -> Result<Sandbox> {
        let pulled_now = geo_env::images::ensure(spec.image, spec.pull_ledger)?;
        let digest = docker::image_digest(spec.image).context("image digest")?;
        let id = format!(
            "{}-{}",
            spec.kind,
            &hex::encode(Sha256::digest(format!(
                "{}{:?}{}",
                spec.owner,
                std::time::SystemTime::now(),
                std::process::id()
            )))[..10]
        );
        let name = format!("geo-{id}");
        let mut args: Vec<String> = vec!["create".into(), "--init".into(), "--name".into(), name.clone()];
        for (k, v) in [(LABEL_HOST, spec.host_id), (LABEL_KIND, spec.kind), (LABEL_OWNER, spec.owner)] {
            args.push("--label".into());
            args.push(format!("{k}={v}"));
        }
        args.extend(["--label".into(), format!("{LABEL_PID}={}", std::process::id())]);
        args.extend([
            "--memory".into(),
            spec.limits.memory.clone(),
            "--cpus".into(),
            spec.limits.cpus.clone(),
            "--pids-limit".into(),
            spec.limits.pids.to_string(),
            "--security-opt".into(),
            "no-new-privileges".into(),
            "-w".into(),
            WORKSPACE.into(),
            "-e".into(),
            "CI=true".into(),
        ]);
        let network = match spec.network {
            NetworkPolicy::None => "none",
            _ => "bridge",
        };
        args.extend(["--network".into(), network.into()]);
        if spec.tty {
            args.push("-it".into());
        }
        args.push(spec.image.into());
        args.extend(spec.main.iter().cloned());
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        docker::run(&a)?;
        if pulled_now {
            // `docker create` re-pulls silently if a concurrent run removed the
            // image after `ensure`; make sure an owned image stays recorded.
            geo_env::images::reassert(spec.image, spec.pull_ledger)?;
        }
        let mut sb = Sandbox {
            id,
            container: name.clone(),
            image: spec.image.into(),
            image_digest: Some(digest),
            network: spec.network,
            network_connected: network == "bridge",
            egress_verified: None,
            limits: spec.limits,
            revision: spec.revision,
            mode: spec.mode,
            baseline: vec![],
            removed: false,
            pulled: pulled_now.then(|| (spec.image.to_string(), spec.pull_ledger.map(Path::to_path_buf))),
        };
        let setup = (|| -> Result<()> {
            // The workspace must exist before copying into it.
            docker::run(&["start", &name])?;
            docker::run(&[
                "exec",
                &name,
                "mkdir",
                "-p",
                WORKSPACE,
                "/geo/out",
                "/geo/session",
                "/geo/support",
                "/geo/home",
                "/geo/build",
            ])?;
            install_support_files(&name)?;
            copy_snapshot(&name, spec.root, spec.files)?;
            Ok(())
        })();
        if let Err(e) = setup {
            sb.remove();
            return Err(e);
        }
        sb.baseline = sb.processes().unwrap_or_default();
        Ok(sb)
    }

    pub fn session_record(&self) -> SandboxSession {
        let mut limits = BTreeMap::new();
        limits.insert("memory".to_string(), self.limits.memory.clone());
        limits.insert("cpus".to_string(), self.limits.cpus.clone());
        limits.insert("pids".to_string(), self.limits.pids.to_string());
        limits.insert("test_user".to_string(), TEST_USER.to_string());
        SandboxSession {
            id: geo_contracts::Id::new(self.id.clone()).unwrap(),
            provider: "docker".into(),
            image: self.image.clone(),
            image_digest: self.image_digest.clone(),
            mode: self.mode,
            network: self.network,
            endpoints: Some(endpoint_policy(self.network, self.egress_verified)),
            revision: self.revision.clone(),
            limits,
        }
    }

    /// Run `argv` in `cwd` (relative to the workspace) with a deadline. On
    /// timeout/cancellation the whole container is killed, so no descendant
    /// survives, then restarted (main process only) for result collection.
    pub fn exec(
        &self,
        argv: &[String],
        cwd: &str,
        env: &[(String, String)],
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Exec> {
        self.exec_as(None, argv, cwd, env, timeout, cancel)
    }

    /// As `exec`, optionally as another user (`uid:gid`). Every exec uses
    /// HOME=/geo/home so tool caches (Go modules, Gradle, npm, pip, Maven)
    /// written during the prepare phase are found by the test phase.
    pub fn exec_as(
        &self,
        user: Option<&str>,
        argv: &[String],
        cwd: &str,
        env: &[(String, String)],
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Exec> {
        let mut cmd = docker::docker();
        let wd = if cwd == "." { WORKSPACE.to_string() } else { format!("{WORKSPACE}/{cwd}") };
        // JVM tools take user.home from /etc/passwd, not $HOME: pin their caches too.
        cmd.args([
            "exec",
            "-w",
            &wd,
            "-e",
            "HOME=/geo/home",
            "-e",
            "GRADLE_USER_HOME=/geo/home/.gradle",
            "-e",
            "MAVEN_OPTS=-Dmaven.repo.local=/geo/home/.m2/repository",
        ]);
        if let Some(u) = user {
            cmd.args(["--user", u]);
        }
        for (k, v) in env {
            cmd.args(["-e", &format!("{k}={v}")]);
        }
        cmd.arg(&self.container).args(argv);
        let name = self.container.clone();
        let abort = move || {
            let _ = docker::run(&["kill", &name]);
        };
        let r = docker::exec_bounded(cmd, timeout, cancel, &abort)?;
        if r.timed_out || r.cancelled {
            // Everything that was running is gone; bring back the idle main
            // process so reports can be collected.
            docker::run(&["start", &self.container]).ok();
        }
        Ok(r)
    }

    /// Command lines of processes currently running in the sandbox.
    pub fn processes(&self) -> Result<Vec<String>> {
        // docker top requires a pid column; strip it to compare command lines.
        let out = docker::run(&["top", &self.container, "-eo", "pid,args"])?;
        Ok(out
            .lines()
            .skip(1)
            .filter_map(|l| l.trim().split_once(char::is_whitespace).map(|(_, a)| a.trim().to_string()))
            .filter(|l| !l.is_empty())
            .collect())
    }

    /// Processes not present at creation: work left running by a target.
    pub fn leaked(&self) -> Vec<String> {
        let mut base = self.baseline.clone();
        let mut out = vec![];
        for p in self.processes().unwrap_or_default() {
            if let Some(i) = base.iter().position(|b| *b == p) {
                base.remove(i);
            } else {
                out.push(p);
            }
        }
        out
    }

    /// Disconnect the network and verify egress is actually blocked.
    pub fn disconnect_network(&mut self) -> Result<String> {
        if !self.network_connected {
            return Ok("network was never connected".into());
        }
        docker::run(&["network", "disconnect", "bridge", &self.container])?;
        self.network_connected = false;
        let probe = docker::run(&[
            "exec",
            &self.container,
            "sh",
            "-c",
            "if command -v bash >/dev/null; then timeout 3 bash -c '</dev/tcp/1.1.1.1/80' 2>/dev/null && echo reached || echo blocked; else echo unverified; fi",
        ])
        .unwrap_or_else(|_| "unverified".into());
        match probe.trim() {
            "blocked" => {
                self.egress_verified = Some(true);
                Ok("egress blocked (verified by a TCP connect attempt)".into())
            }
            "unverified" => {
                self.egress_verified = Some(false);
                Ok("egress disconnected; not verified (no bash in image)".into())
            }
            other => bail!("network disconnected but egress probe returned {other}"),
        }
    }

    /// Join an environment's (internal) network so services resolve by name.
    pub fn connect_network(&mut self, network: &str) -> Result<()> {
        docker::run(&["network", "connect", network, &self.container])?;
        Ok(())
    }

    /// Read a file from the sandbox (works after a timeout restart).
    pub fn read_file(&self, path: &str) -> Option<Vec<u8>> {
        let out = docker::docker().args(["exec", &self.container, "cat", path]).stdin(Stdio::null()).output().ok()?;
        out.status.success().then_some(out.stdout)
    }

    /// Files under the workspace matching a `**/`-style glob (translated to `find -path`).
    pub fn find(&self, glob: &str) -> Vec<String> {
        let pat = match glob.strip_prefix("**/") {
            Some(rest) => format!("*/{}", rest.replace("**/", "*/")),
            None => format!("{WORKSPACE}/{}", glob.replace("**/", "*/")),
        };
        docker::run(&["exec", &self.container, "find", WORKSPACE, "-path", &pat, "-type", "f"])
            .map(|o| o.lines().map(String::from).collect())
            .unwrap_or_default()
    }

    /// Digest of the workspace as it is now inside the sandbox (same
    /// algorithm as the host snapshot digest, over files outside generated
    /// and dependency directories).
    pub fn workspace_digest(&self) -> Result<String> {
        let prune: Vec<String> = geo_discover::SKIP_DIRS.iter().map(|d| format!("-name {d} -prune -o")).collect();
        let script =
            format!("cd {WORKSPACE} && find . {} -type f -print0 | sort -z | xargs -0 -r sha256sum", prune.join(" "));
        let out = docker::run(&["exec", &self.container, "sh", "-c", &script])?;
        let mut h = Sha256::new();
        for l in out.lines() {
            let Some((hash, path)) = l.split_once("  ") else { continue };
            h.update(path.trim_start_matches("./").as_bytes());
            h.update([0]);
            h.update(hash.as_bytes());
            h.update([b'\n']);
        }
        Ok(format!("sha256:{}", hex::encode(h.finalize())))
    }

    /// Hand the workspace, home and output directories to the unprivileged
    /// test user. Tests then run without root (root ignores file permissions,
    /// which changes the behaviour of tests that exercise them).
    pub fn drop_to_test_user(&self) -> Result<()> {
        docker::run(&[
            "exec",
            &self.container,
            "chown",
            "-R",
            TEST_USER,
            WORKSPACE,
            "/geo/home",
            "/geo/out",
            "/geo/build",
        ])?;
        // The test user has no account in the image: `getpass.getuser()`/`pwd.getpwuid()` (GitPython's commit author,
        // Python's `os.path.expanduser("~user")`) and Node's `os.userInfo()` fail with "uid not found: 1000". Give it
        // one, so a test that commits to a scratch repository behaves as it does for a developer.
        let _ = docker::run(&[
            "exec",
            &self.container,
            "sh",
            "-c",
            "grep -q '^[^:]*:[^:]*:1000:' /etc/group || echo 'geo:x:1000:' >> /etc/group; \
             grep -q '^[^:]*:[^:]*:1000:' /etc/passwd || echo 'geo:x:1000:1000:geo:/geo/home:/bin/sh' >> /etc/passwd; true",
        ]);
        Ok(())
    }

    /// Keep the container after this handle is dropped (interactive
    /// sessions outlive the process that created them).
    pub fn persist(mut self) -> String {
        self.removed = true;
        self.container.clone()
    }

    /// Dependency cache (see `depcache`): take the marker the installs are
    /// measured against.
    pub fn mark_install_start(&self) -> Result<()> {
        docker::run(&["exec", &self.container, "sh", "-c", "touch /geo/.install-marker"])?;
        Ok(())
    }

    /// Write every file and symlink created or changed since the marker
    /// (workspace, tool caches under /geo/home, system site-packages) to `dest`
    /// as a tar. Returns its size.
    ///
    /// "Since" is the inode change time as well as the modification time when `find` supports `-cnewer` (GNU find;
    /// busybox does not): a package manager (dpkg) unpacks files with the *package's* old modification time, so a
    /// modification-time test alone misses `/usr/bin/make` after `apt-get install make` and stores only the dpkg
    /// database, and a restore then claims a package that is not there (found on Linux, R2-live-sandbox).
    pub fn capture_install(&self, dest: &Path) -> Result<u64> {
        let script = "M=/geo/.install-marker; \
            if find / -maxdepth 0 -cnewer $M >/dev/null 2>&1; then N='( -newer '$M' -o -cnewer '$M' )'; else N='-newer '$M; fi; \
            find / -xdev \\( -path /proc -o -path /sys -o -path /dev \\) -prune -o \\( -type f -o -type l \\) \
            $N ! -path /geo/.install-marker ! -path /geo/.install-list -print > /geo/.install-list \
            && tar -cf - -T /geo/.install-list";
        let f = std::fs::File::create(dest)?;
        let out = docker::docker()
            .args(["exec", &self.container, "sh", "-c", script])
            .stdin(Stdio::null())
            .stdout(f)
            .stderr(Stdio::piped())
            .output()?;
        if !out.status.success() {
            let _ = std::fs::remove_file(dest);
            bail!("capturing the install: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(std::fs::metadata(dest)?.len())
    }

    /// Extract a captured install into this sandbox (as root, like the install).
    pub fn restore_install(&self, tar: &Path) -> Result<()> {
        let out = docker::docker()
            .args(["exec", "-i", &self.container, "tar", "-xf", "-", "-C", "/"])
            .stdin(std::fs::File::open(tar)?)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()?;
        if !out.status.success() {
            bail!("restoring the cached install: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }

    pub fn remove(&mut self) {
        if !self.removed {
            let _ = docker::run(&["rm", "-f", "-v", &self.container]);
            self.removed = true;
            if let Some((img, ledger)) = self.pulled.take() {
                // Kept for the next check while the disk has room; otherwise removed, not forced (an image
                // another run is still using is kept). Either way it stays in the ledger for `geo gc`.
                geo_env::images::release_after_run(&[img], ledger.as_deref());
            }
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.remove();
    }
}

/// The endpoint policy a sandbox's network setting actually enforces. Only
/// no-network or prepare-then-disconnect sandboxes are test purpose; an open
/// discovery shell is live discovery and never supports a safe-test claim.
pub fn endpoint_policy(network: NetworkPolicy, egress_verified: Option<bool>) -> EndpointPolicy {
    match network {
        NetworkPolicy::Open => EndpointPolicy {
            purpose: EndpointPurpose::LiveDiscovery,
            default: EndpointAction::Allow,
            rules: vec![],
            model_access: ModelAccess::None,
            enforcement: "bridge network with unrestricted egress".into(),
        },
        NetworkPolicy::None | NetworkPolicy::PrepareOnly => EndpointPolicy {
            purpose: EndpointPurpose::Test,
            default: EndpointAction::Deny,
            rules: vec![],
            model_access: ModelAccess::None,
            enforcement: match (network, egress_verified) {
                (NetworkPolicy::None, _) => {
                    "no network interface except loopback; trial services only on an internal network without egress".into()
                }
                (_, Some(true)) => "bridge during prepare only, disconnected before tests and blocked egress verified by a probe; trial services only on an internal network without egress".into(),
                (_, Some(false)) => "bridge during prepare only, disconnected before tests; blocked egress NOT verified (no probe possible in this image); trial services only on an internal network without egress".into(),
                (_, None) => "bridge during prepare only, to be disconnected before tests; trial services only on an internal network without egress".into(),
            },
        },
    }
}

#[cfg(test)]
mod endpoint_tests {
    use super::*;

    #[test]
    fn discovery_shell_is_never_a_safe_test_and_campaigns_are_test_purpose() {
        assert!(geo_contracts::endpoint::safe_test_claim(&endpoint_policy(NetworkPolicy::Open, None), &[]).is_err());
        assert!(endpoint_policy(NetworkPolicy::PrepareOnly, Some(false)).enforcement.contains("NOT verified"));
        for n in [NetworkPolicy::None, NetworkPolicy::PrepareOnly] {
            let p = endpoint_policy(n, Some(true));
            assert_eq!(p.purpose, EndpointPurpose::Test);
            assert!(geo_contracts::endpoint::safe_test_claim(&p, &[]).is_ok());
        }
    }
}
