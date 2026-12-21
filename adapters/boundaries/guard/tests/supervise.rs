//! `geo-guard supervise` (M5, ADR-0041), with the real binary: a Guard killed outright is started
//! again with backoff, keeps its store across the restart, and stopping the supervisor stops it.

mod harness;
use harness::*;
use serde_json::{Value as J, json};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn state(dir: &std::path::Path) -> J {
    std::fs::read(dir.join("supervisor.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(J::Null)
}

fn until(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let t = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < t {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[test]
fn a_killed_guard_is_started_again_and_stopping_the_supervisor_stops_it() {
    let d = double();
    let tmp = tempfile::tempdir().unwrap();
    let b = bundle(BundleOpts::default());
    std::fs::write(tmp.path().join("bundle.json"), geo_contracts::Canon::encode(&b)).unwrap();
    let cfg = format!(
        "schema = 2\nlisten = \"127.0.0.1:0\"\nadmin_listen = \"127.0.0.1:0\"\ndeployment = \"sup\"\ntenant = \"acme\"\ntool = \"payments\"\nmode = \"enforce\"\nupstream = \"{d}\"\nreconcile_interval_ms = 0\nstate = \"state.db\"\nbundle = \"bundle.json\"\n\n[[agents]]\nid = \"agent-py\"\ntoken_sha256 = \"{}\"\ntenant = \"acme\"\n\n[[admins]]\nid = \"owner\"\ntoken_sha256 = \"{}\"\n",
        geo_guard::util::sha256_hex("tok-py"),
        geo_guard::util::sha256_hex(ADMIN)
    );
    let cfg_path = tmp.path().join("guard.toml");
    std::fs::write(&cfg_path, cfg).unwrap();
    let mut sup = Command::new(env!("CARGO_BIN_EXE_geo-guard"))
        .args(["supervise", "--config"])
        .arg(&cfg_path)
        .args(["--initial-backoff-ms", "200"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    until("the first Guard", 20, || state(tmp.path())["proxy"].is_string());
    let s1 = state(tmp.path());
    let proxy = s1["proxy"].as_str().unwrap().to_string();
    assert_eq!(post(&proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1")).status, 200);
    let pid1: i32 = s1["child_pid"].as_str().unwrap().parse().unwrap();
    // The Guard dies outright.
    // SAFETY: killing the Guard process this test started (through the supervisor).
    unsafe { libc::kill(pid1, 9) };
    until("a restarted Guard", 20, || {
        let s = state(tmp.path());
        s["restarts"] == json!(1)
            && s["proxy"].is_string()
            && s["child_pid"].as_str().is_some_and(|p| p != pid1.to_string())
    });
    let s2 = state(tmp.path());
    assert!(s2["last_exit"].as_str().unwrap().contains("signal 9"), "{s2}");
    let admin = s2["admin"].as_str().unwrap().to_string();
    let st = send(&admin, "GET", "/admin/status", &[("Authorization", &format!("Bearer {ADMIN}"))], None).unwrap();
    assert_eq!(st.status, 200);
    assert_eq!(body(&st)["counts"]["decisions"], json!(1), "the store survived the restart");
    let proxy2 = s2["proxy"].as_str().unwrap().to_string();
    assert_eq!(post(&proxy2, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-2")).status, 200);
    // Stopping the supervisor stops the Guard too.
    let pid2: i32 = s2["child_pid"].as_str().unwrap().parse().unwrap();
    // SAFETY: stopping the supervisor this test started.
    unsafe { libc::kill(sup.id() as i32, 15) };
    let t = Instant::now();
    while sup.try_wait().unwrap().is_none() && t.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(sup.try_wait().unwrap().is_some(), "the supervisor stopped");
    until("the Guard to stop", 10, || !alive(pid2));
    assert_eq!(state(tmp.path())["running"], json!(false));
    assert_eq!(effects(&d), 2);
}

fn config_with_health(tmp: &std::path::Path, d: &str) -> std::path::PathBuf {
    let b = bundle(BundleOpts::default());
    std::fs::write(tmp.join("bundle.json"), geo_contracts::Canon::encode(&b)).unwrap();
    let cfg = format!(
        "schema = 2\nlisten = \"127.0.0.1:0\"\nadmin_listen = \"127.0.0.1:0\"\nhealth_listen = \"127.0.0.1:0\"\ndeployment = \"sup\"\ntenant = \"acme\"\ntool = \"payments\"\nmode = \"enforce\"\nupstream = \"{d}\"\nreconcile_interval_ms = 0\nstate = \"state.db\"\nbundle = \"bundle.json\"\n\n[[agents]]\nid = \"agent-py\"\ntoken_sha256 = \"{}\"\ntenant = \"acme\"\n\n[[admins]]\nid = \"owner\"\ntoken_sha256 = \"{}\"\n",
        geo_guard::util::sha256_hex("tok-py"),
        geo_guard::util::sha256_hex(ADMIN)
    );
    let p = tmp.join("guard.toml");
    std::fs::write(&p, cfg).unwrap();
    p
}

/// Slice 3: a Guard that is up but stuck (SIGSTOP: the kernel still accepts connections, nothing answers) is
/// found by the supervisor's `/healthz` poll, stopped and started again, and the reason is recorded.
#[test]
fn a_hung_guard_is_restarted_by_the_supervisor_and_the_reason_is_recorded() {
    let d = double();
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = config_with_health(tmp.path(), &d);
    let mut sup = Command::new(env!("CARGO_BIN_EXE_geo-guard"))
        .args(["supervise", "--config"])
        .arg(&cfg_path)
        .args(["--initial-backoff-ms", "200", "--health-interval-ms", "300", "--health-failures", "3"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    until("the first Guard", 20, || state(tmp.path())["ready"].as_str().is_some_and(|r| r.contains("health=")));
    let s1 = state(tmp.path());
    let proxy = s1["proxy"].as_str().unwrap().to_string();
    assert_eq!(post(&proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1")).status, 200);
    let pid1: i32 = s1["child_pid"].as_str().unwrap().parse().unwrap();
    // Hang it. It stays a live process, so waiting for an exit would wait forever.
    // SAFETY: stopping the Guard process this test started (through the supervisor).
    unsafe { libc::kill(pid1, libc::SIGSTOP) };
    until("a restarted Guard", 30, || {
        let s = state(tmp.path());
        s["restarts"] == json!(1)
            && s["ready"].is_string()
            && s["child_pid"].as_str().is_some_and(|p| p != pid1.to_string())
    });
    let s2 = state(tmp.path());
    let why = s2["last_exit"].as_str().unwrap();
    assert!(why.contains("/healthz failed") && why.contains("hung"), "{s2}");
    until("the hung Guard to be gone", 10, || !alive(pid1));
    // The restarted Guard has the store: the decision before the hang is still there.
    let admin = s2["admin"].as_str().unwrap().to_string();
    let st = send(&admin, "GET", "/admin/status", &[("Authorization", &format!("Bearer {ADMIN}"))], None).unwrap();
    assert_eq!(body(&st)["counts"]["decisions"], json!(1));
    // SAFETY: stopping the supervisor this test started.
    unsafe { libc::kill(sup.id() as i32, 15) };
    until("the supervisor to stop", 10, || sup.try_wait().unwrap().is_some());
}

/// Slice 3: under `Type=notify` the Guard says READY once, then WATCHDOG while its self-check passes; a stuck
/// Guard sends none.
#[test]
fn the_guard_sends_ready_and_watchdog_to_the_notify_socket_until_it_is_stuck() {
    use std::os::unix::net::UnixDatagram;
    let d = double();
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = config_with_health(tmp.path(), &d);
    let sock_path = tmp.path().join("notify.sock");
    let sock = UnixDatagram::bind(&sock_path).unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_geo-guard"))
        .args(["run", "--config"])
        .arg(&cfg_path)
        .env("NOTIFY_SOCKET", &sock_path)
        .env("WATCHDOG_USEC", "600000")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let recv = |s: &UnixDatagram| {
        let mut b = [0u8; 64];
        s.recv(&mut b).ok().map(|n| String::from_utf8_lossy(&b[..n]).to_string())
    };
    let mut got = vec![];
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(10)
        && !(got.contains(&"READY=1".to_string()) && got.iter().filter(|m| *m == "WATCHDOG=1").count() >= 2)
    {
        if let Some(m) = recv(&sock) {
            got.push(m);
        }
    }
    assert_eq!(got.first().map(String::as_str), Some("READY=1"), "{got:?}");
    assert!(got.iter().filter(|m| *m == "WATCHDOG=1").count() >= 2, "{got:?}");
    // Stuck: the heartbeats stop.
    let pid = child.id() as i32;
    // SAFETY: stopping the Guard this test started.
    unsafe { libc::kill(pid, libc::SIGSTOP) };
    while recv(&sock).is_some() {}
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(recv(&sock), None, "a stuck Guard must send no heartbeat");
    // SAFETY: continuing, then stopping, the Guard this test started.
    unsafe {
        libc::kill(pid, libc::SIGCONT);
        libc::kill(pid, libc::SIGTERM);
    }
    let _ = child.wait();
}
