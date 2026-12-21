//! Live R3 CLI qualification: environments outlive their command, are
//! reconciled by ownership after SIGKILL (Q08), and removal is complete.

/// Removes a container when dropped, including when the test panics.
struct ContainerGuard(String);

impl Drop for ContainerGuard {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "-f", &self.0]).output();
    }
}

fn test_ledger() -> PathBuf {
    std::env::temp_dir().join(format!("geo-test-ledger-{}", std::process::id()))
}

/// Run `f` with `image` available. If the image is absent it is pulled
/// through the shared test ledger, so whichever host's gc runs last removes
/// it (a per-test "did I pull it" check leaks when tests overlap).
fn with_image<T>(image: &str, f: impl FnOnce() -> T) -> T {
    geo_env::images::ensure(image, Some(&test_ledger())).unwrap();
    f()
}

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn geo() -> &'static str {
    env!("CARGO_BIN_EXE_geo")
}

fn shop() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications/r3/shop")
}

struct Host {
    home: tempfile::TempDir,
}

impl Host {
    fn new() -> Host {
        let h = Host { home: tempfile::tempdir().unwrap() };
        h.run(&["shell", "list"]);
        h
    }
    fn cmd(&self) -> Command {
        let mut c = Command::new(geo());
        c.arg("--home").arg(self.home.path());
        // One ledger for all hosts in this test process (see Home::pull_ledger).
        c.env("GEO_PULL_LEDGER", test_ledger());
        c
    }
    fn run(&self, args: &[&str]) -> std::process::Output {
        self.cmd().args(args).stdin(Stdio::null()).output().unwrap()
    }
    fn id(&self) -> String {
        std::fs::read_to_string(self.home.path().join("host-id")).unwrap().trim().into()
    }
    fn owned(&self, what: &[&str]) -> Vec<String> {
        let f = format!("label=geometer.host={}", self.id());
        let mut a: Vec<&str> = what.to_vec();
        a.extend(["--filter", &f, "-q"]);
        let o = Command::new("docker").args(&a).output().unwrap();
        String::from_utf8_lossy(&o.stdout).lines().map(String::from).collect()
    }
    fn all_owned(&self) -> (usize, usize, usize) {
        (self.owned(&["ps", "-a"]).len(), self.owned(&["network", "ls"]).len(), self.owned(&["images"]).len())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.run(&["gc"]);
        for (list, rm) in [
            (vec!["ps", "-a"], vec!["rm", "-f"]),
            (vec!["network", "ls"], vec!["network", "rm"]),
            (vec!["images"], vec!["rmi", "-f"]),
        ] {
            for id in self.owned(&list) {
                let mut a = rm.clone();
                a.push(&id);
                let _ = Command::new("docker").args(&a).output();
            }
        }
    }
}

#[test]
#[ignore = "live: requires a container runtime"]
fn env_up_outlives_the_command_is_kept_by_gc_and_down_removes_everything() {
    let h = Host::new();
    let o = h.run(&["env", "up", shop().to_str().unwrap()]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let inst = String::from_utf8_lossy(&o.stdout).trim().to_string();
    let (c, n, i) = h.all_owned();
    assert!(c >= 7 && n == 1 && i == 2, "containers {c} (6 services + resolver), network {n}, built images {i}");
    // The creating process has exited; a live record owns the environment.
    let gc = h.run(&["gc"]);
    assert!(String::from_utf8_lossy(&gc.stdout).contains("removed 0"), "{}", String::from_utf8_lossy(&gc.stdout));
    let r = h.run(&["env", "reset", &inst]);
    assert_eq!(r.status.code(), Some(0), "{}", String::from_utf8_lossy(&r.stdout));
    assert!(String::from_utf8_lossy(&r.stdout).contains("complete"));
    let d = h.run(&["env", "down", &inst]);
    assert!(d.status.success(), "{}", String::from_utf8_lossy(&d.stderr));
    assert_eq!(h.all_owned(), (0, 0, 0), "down must remove containers, network and built images");
}

#[test]
#[ignore = "live: requires a container runtime"]
fn sigkill_during_provisioning_is_reconciled_by_ownership() {
    with_image("alpine:3.20", || {
        // Q08: the host dies with live containers; gc removes exactly what this
        // host owned and nothing else.
        let h = Host::new();
        let unrelated = Command::new("docker")
            .args(["run", "-d", "--label", "geometer.probe=unrelated-r3", "alpine:3.20", "sleep", "600"])
            .output()
            .unwrap();
        let unrelated = String::from_utf8_lossy(&unrelated.stdout).trim().to_string();
        let _unrelated_guard = ContainerGuard(unrelated.clone());
        let mut child = h
            .cmd()
            .args(["env", "up", shop().to_str().unwrap()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(600);
        while h.owned(&["ps", "-a"]).len() < 3 {
            assert!(Instant::now() < deadline, "provisioning never started containers");
            std::thread::sleep(Duration::from_millis(300));
        }
        Command::new("kill").args(["-KILL", &child.id().to_string()]).status().unwrap();
        child.wait().unwrap();
        let (c, n, _) = h.all_owned();
        assert!(c >= 3 && n == 1, "orphans exist after SIGKILL: {c} containers, {n} network");
        let o = h.run(&["gc"]);
        assert!(o.status.success());
        assert_eq!(h.all_owned(), (0, 0, 0), "gc: {}", String::from_utf8_lossy(&o.stdout));
        let alive = Command::new("docker").args(["inspect", &unrelated]).output().unwrap().status.success();
        Command::new("docker").args(["rm", "-f", &unrelated]).output().unwrap();
        assert!(alive, "gc removed a container it did not own");
    })
}
