//! Live R2 qualification: the real `geo` binary against owned fixtures in
//! real container sandboxes. Requires a container runtime; these tests are
//! `#[ignore]`d in the plain unit lane and run explicitly by the
//! qualification case (`-- --ignored`), where a missing runtime fails them.

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::{Read, Write};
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

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn geo() -> &'static str {
    env!("CARGO_BIN_EXE_geo")
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications/r2").join(name)
}

struct Host {
    home: tempfile::TempDir,
}

impl Host {
    fn new() -> Host {
        Host { home: tempfile::tempdir().unwrap() }
    }
    fn cmd(&self) -> Command {
        let mut c = Command::new(geo());
        c.arg("--home").arg(self.home.path());
        // One ledger for all hosts in this test process (see Home::pull_ledger).
        c.env("GEO_PULL_LEDGER", test_ledger());
        c
    }
    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).stdin(Stdio::null()).output().unwrap()
    }
    fn host_id(&self) -> String {
        std::fs::read_to_string(self.home.path().join("host-id")).unwrap().trim().to_string()
    }
    fn containers(&self) -> Vec<String> {
        let out = Command::new("docker")
            .args(["ps", "-aq", "--filter", &format!("label=geometer.host={}", self.host_id())])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).lines().map(String::from).collect()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // Never leave sandboxes behind, even when an assertion failed.
        if self.home.path().join("host-id").exists() {
            for c in self.containers() {
                let _ = Command::new("docker").args(["rm", "-f", &c]).output();
            }
            // Removes images this host pulled (pull ledger) that nothing uses.
            let _ = self.run(&["gc"]);
        }
    }
}

fn run_json(h: &Host, fixture_name: &str, extra: &[&str]) -> (i32, serde_json::Value) {
    let p = fixture(fixture_name);
    let mut args = vec!["run", p.to_str().unwrap(), "--json"];
    args.extend_from_slice(extra);
    let o = h.run(&args);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!(
            "{fixture_name}: {e}\nstdout {}\nstderr {}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    });
    (o.status.code().unwrap_or(-1), v)
}

fn counts(v: &serde_json::Value) -> (usize, usize) {
    let mut p = 0;
    let mut f = 0;
    for r in v["runs"].as_array().unwrap() {
        for c in r["cases"].as_array().unwrap() {
            match c["outcome"].as_str().unwrap() {
                "passed" => p += 1,
                "failed" | "errored" => f += 1,
                _ => {}
            }
        }
    }
    (p, f)
}

#[test]
#[ignore = "live: requires a container runtime"]
fn fixtures_across_ecosystems_run_with_imported_results() {
    // (fixture, expected exit, passed, failed, every run complete)
    let cases: &[(&str, i32, usize, usize, bool)] = &[
        ("node-npm", 0, 2, 0, true),
        ("node-failing", 1, 1, 1, true),
        ("node-workspaces", 0, 1, 0, true),
        ("python-pytest", 0, 2, 0, true),
        ("go-module", 0, 2, 0, true),
        ("jvm-gradle", 0, 1, 0, true),
        ("jvm-maven", 0, 2, 0, true),
        ("node-pnpm", 0, 1, 0, true),
        ("native-cmake", 0, 1, 0, true),
        ("generic-make", 0, 0, 0, true),
        ("explicit-generic", 0, 0, 0, true),
    ];
    let h = Host::new();
    for (name, code, p, f, complete) in cases {
        let (got, v) = run_json(&h, name, &[]);
        assert_eq!(got, *code, "{name}: {v:#}");
        assert_eq!(counts(&v), (*p, *f), "{name}");
        for r in v["runs"].as_array().unwrap() {
            assert_eq!(r["complete"].as_bool(), Some(*complete), "{name}: {r:#}");
            assert_eq!(r["session"]["limits"]["test_user"], "1000:1000", "{name}: tests run unprivileged");
            // Network was either never attached or disconnected and verified.
            let net = r["session"]["network"].as_str().unwrap();
            if net == "prepare_only" {
                assert!(
                    r["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().contains("egress blocked")),
                    "{name}: egress not verified: {r:#}"
                );
            } else {
                assert_eq!(net, "none", "{name}");
            }
        }
        assert!(h.containers().is_empty(), "{name}: sandboxes left behind");
    }
}

#[test]
#[ignore = "live: requires a container runtime"]
fn untested_and_ambiguous_projects_report_gaps_not_passes() {
    let h = Host::new();
    let (code, v) = run_json(&h, "python-no-tests", &[]);
    assert_eq!(code, 2, "nothing ran: incomplete, never green");
    assert!(v["runs"].as_array().unwrap().is_empty());
    assert!(!v["graph"]["gaps"].as_array().unwrap().is_empty());
    let (code, v) = run_json(&h, "ambiguous-lockfiles", &[]);
    assert_eq!(code, 2);
    assert_eq!(v["graph"]["ambiguities"].as_array().unwrap().len(), 1);
    assert!(h.containers().is_empty());
}

#[test]
#[ignore = "live: requires a container runtime"]
fn leaked_daemon_is_detected_and_removed_with_the_sandbox() {
    let h = Host::new();
    let (code, v) = run_json(&h, "leaky-daemon", &[]);
    assert_eq!(code, 0);
    let notes: Vec<String> =
        v["runs"][0]["notes"].as_array().unwrap().iter().map(|n| n.as_str().unwrap().to_string()).collect();
    assert!(notes.iter().any(|n| n.contains("left running") && n.contains("sleep 7777")), "{notes:?}");
    assert!(h.containers().is_empty());
}

#[test]
#[ignore = "live: requires a container runtime"]
fn hanging_test_is_killed_at_the_deadline_and_reported_incomplete() {
    let h = Host::new();
    let t0 = Instant::now();
    let (code, v) = run_json(&h, "hanging-test", &["--timeout", "5"]);
    assert_eq!(code, 2, "{v:#}");
    let r = &v["runs"][0];
    assert_eq!(r["execution"], "budget_exhausted");
    assert_eq!(r["complete"], false);
    assert!(t0.elapsed() < Duration::from_secs(180), "deadline not enforced: {:?}", t0.elapsed());
    assert!(h.containers().is_empty(), "the hanging process tree must die with the sandbox");
}

#[test]
#[ignore = "live: requires a container runtime"]
fn sigint_cancels_kills_sandboxes_and_exits_130() {
    let h = Host::new();
    h.run(&["shell", "list"]); // create the home (host id) before polling for sandboxes
    let p = fixture("hanging-test");
    let log = h.home.path().join("sigint-run.log");
    let out = std::fs::File::create(&log).unwrap();
    let mut child = h
        .cmd()
        .args(["run", p.to_str().unwrap(), "--timeout", "600"])
        .stdin(Stdio::null())
        .stderr(out.try_clone().unwrap())
        .stdout(out)
        .spawn()
        .unwrap();
    // Wait until the hanging test is actually running inside the sandbox.
    let deadline = Instant::now() + Duration::from_secs(240);
    loop {
        if Instant::now() >= deadline || child.try_wait().unwrap().is_some() {
            let ps = Command::new("docker").args(["ps", "-a"]).output().unwrap();
            let exited = child.try_wait().unwrap();
            let _ = child.kill();
            panic!(
                "sandbox never started the hanging test (geo run exited: {exited:?})\n--- geo run output ---\n{}\n--- docker ps -a ---\n{}",
                std::fs::read_to_string(&log).unwrap_or_default(),
                String::from_utf8_lossy(&ps.stdout)
            );
        }
        let running = h.containers().first().is_some_and(|c| {
            let o = Command::new("docker").args(["top", c, "-eo", "pid,args"]).output().unwrap();
            String::from_utf8_lossy(&o.stdout).contains("sleep 7788")
        });
        if running {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap();
    let t0 = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        assert!(t0.elapsed() < Duration::from_secs(60), "geo did not stop after SIGINT");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(status.code(), Some(130));
    assert!(h.containers().is_empty(), "cancellation must remove the sandbox and everything in it");
}

/// Drive a command on a real PTY: send `input` once `ready` appears (or
/// immediately when empty), collect output until `until` appears, then kill
/// the client (a disconnect).
fn pty_session(cmd: &mut CommandBuilder, input: &str, until: &str, timeout: Duration) -> String {
    let pty = native_pty_system().openpty(PtySize { rows: 30, cols: 100, pixel_width: 0, pixel_height: 0 }).unwrap();
    let mut child = pty.slave.spawn_command(cmd.clone()).unwrap();
    drop(pty.slave);
    let mut reader = pty.master.try_clone_reader().unwrap();
    let mut writer = pty.master.take_writer().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut out = String::new();
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_millis(800));
    writer.write_all(input.as_bytes()).unwrap();
    writer.flush().unwrap();
    while t0.elapsed() < timeout && !out.contains(until) {
        if let Ok(b) = rx.recv_timeout(Duration::from_millis(200)) {
            out.push_str(&String::from_utf8_lossy(&b));
        } else if t0.elapsed() > Duration::from_secs(3) && !out.contains(until) {
            // Nudge the shell: a fresh attach may need a keystroke to redraw.
            let _ = writer.write_all(input.as_bytes());
        }
    }
    child.kill().unwrap();
    let _ = child.wait();
    out
}

fn session_ps(h: &Host, id: &str) -> String {
    let o = h.run(&[
        "shell",
        "exec",
        id,
        "sh",
        "-c",
        "for p in /proc/[0-9]*; do tr '\\000' ' ' < $p/cmdline 2>/dev/null; echo; done",
    ]);
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
#[ignore = "live: requires a container runtime"]
fn shell_session_owns_processes_survives_disconnect_and_reattaches() {
    // Q40: commands run in the declared sandbox; a detached child stays owned;
    // disconnecting keeps the session; reattach works; stop removes everything;
    // no container daemon socket is inherited.
    let h = Host::new();
    let p = fixture("node-npm");
    let o = h.run(&["shell", p.to_str().unwrap(), "--detach"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let id = String::from_utf8_lossy(&o.stdout).trim().to_string();
    assert!(h.run(&["shell", "exec", &id, "sh", "-c", "nohup sleep 991 >/dev/null 2>&1 &"]).status.success());
    let sock =
        h.run(&["shell", "exec", &id, "sh", "-c", "test -e /var/run/docker.sock && echo present || echo absent"]);
    assert_eq!(String::from_utf8_lossy(&sock.stdout).trim(), "absent");

    let mut attach = CommandBuilder::new(geo());
    attach.args(["--home", h.home.path().to_str().unwrap(), "shell", "attach", &id]);
    let out = pty_session(&mut attach, "echo marker-$((6*7)); sleep 992 &\r", "marker-42", Duration::from_secs(30));
    assert!(out.contains("marker-42"), "first attach saw: {out:?}");
    // The client is gone; the session and both background processes are not.
    let list = String::from_utf8_lossy(&h.run(&["shell", "list"]).stdout).into_owned();
    assert!(list.contains(&format!("{id} running")), "{list}");
    let ps = session_ps(&h, &id);
    assert!(ps.contains("sleep 991") && ps.contains("sleep 992"), "{ps}");

    let out = pty_session(&mut attach, "echo again-$((1+1))\r", "again-2", Duration::from_secs(30));
    assert!(out.contains("again-2"), "reattach saw: {out:?}");

    let stop = h.run(&["shell", "stop", &id]);
    let msg = String::from_utf8_lossy(&stop.stdout);
    assert!(msg.contains("not a workload"), "{msg}");
    assert!(h.containers().is_empty(), "stop must remove the sandbox and every process in it");
}

#[test]
#[ignore = "live: requires a container runtime"]
fn shell_edits_create_a_new_revision() {
    // Q41: source edits inside a session are a new revision, never folded
    // into the original one.
    let h = Host::new();
    let p = fixture("python-pytest");
    let o = h.run(&["shell", p.to_str().unwrap(), "--detach"]);
    let id = String::from_utf8_lossy(&o.stdout).trim().to_string();
    let r = h.run(&["shell", "revision", &id]);
    assert_eq!(r.status.code(), Some(0), "{}", String::from_utf8_lossy(&r.stdout));
    assert!(h.run(&["shell", "exec", &id, "sh", "-c", "echo '# edited' >> calc/__init__.py"]).status.success());
    let r = h.run(&["shell", "revision", &id]);
    assert_eq!(r.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&r.stdout).starts_with("CHANGED"));
    // The checkout on the host is untouched: the session works on a copy.
    assert!(!std::fs::read_to_string(p.join("calc/__init__.py")).unwrap().contains("edited"));
    h.run(&["shell", "stop", &id]);
    assert!(h.containers().is_empty());
}

#[test]
#[ignore = "live: requires a container runtime"]
fn gc_removes_only_orphaned_sandboxes_owned_by_this_host() {
    with_image("alpine:3.20", || {
        let h = Host::new();
        // Initialize the home (host id).
        h.run(&["shell", "list"]);
        let hid = h.host_id();
        let orphan = Command::new("docker")
            .args([
                "run",
                "-d",
                "--label",
                &format!("geometer.host={hid}"),
                "--label",
                "geometer.kind=run",
                "--label",
                "geometer.pid=999999",
                "alpine:3.20",
                "sleep",
                "300",
            ])
            .output()
            .unwrap();
        let orphan = String::from_utf8_lossy(&orphan.stdout).trim().to_string();
        let unrelated = Command::new("docker")
            .args(["run", "-d", "--label", "geometer.probe=unrelated", "alpine:3.20", "sleep", "300"])
            .output()
            .unwrap();
        let unrelated = String::from_utf8_lossy(&unrelated.stdout).trim().to_string();
        let _unrelated_guard = ContainerGuard(unrelated.clone());
        let _orphan_guard = ContainerGuard(orphan.clone());
        let o = h.run(&["gc"]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let alive = |c: &str| Command::new("docker").args(["inspect", c]).output().unwrap().status.success();
        assert!(!alive(&orphan));
        assert!(alive(&unrelated), "gc touched a container it does not own");
    })
}

#[allow(dead_code)]
fn exists(p: &Path) -> bool {
    p.exists()
}
