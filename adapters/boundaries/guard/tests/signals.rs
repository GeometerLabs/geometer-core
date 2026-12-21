//! Slice 1 of ADR-0052 (Guard as a supervised container), with the real binary: SIGTERM while a
//! slow provider holds a call. The Guard reports "draining", finishes and settles the call, refuses
//! new connections, and exits 0 within the bound. Also the health listener and the secret
//! references in the configuration.

mod harness;
use harness::*;
use serde_json::json;
use std::io::{BufRead, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Read one whole HTTP request (headers and the Content-Length body) so that closing afterwards
/// never resets the connection under the sender.
fn read_request_text(c: &mut std::net::TcpStream) -> String {
    let mut got = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = c.read(&mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&got).to_string();
        if let Some(end) = text.find("\r\n\r\n") {
            let len = text[..end]
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            if got.len() >= end + 4 + len {
                break;
            }
        }
    }
    String::from_utf8_lossy(&got).to_string()
}

/// A provider that takes `hold_ms` to answer and counts the requests it has started.
fn slow_provider(hold_ms: u64) -> (String, Arc<AtomicU64>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let seen = Arc::new(AtomicU64::new(0));
    let s = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let s = s.clone();
            std::thread::spawn(move || {
                let mut c = c;
                if read_request_text(&mut c).is_empty() {
                    return;
                }
                s.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(hold_ms));
                let body = r#"{"id":"re_1","status":"succeeded"}"#;
                let _ = write!(
                    c,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    (addr, seen)
}

fn until(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let t = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < t {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for {what}");
}

fn config(dir: &std::path::Path, upstream: &str, extra: &str) -> std::path::PathBuf {
    let b = bundle(BundleOpts::default());
    std::fs::write(dir.join("bundle.json"), geo_contracts::Canon::encode(&b)).unwrap();
    let cfg = format!(
        "schema = 2\nlisten = \"127.0.0.1:0\"\nadmin_listen = \"127.0.0.1:0\"\nhealth_listen = \"127.0.0.1:0\"\ndrain_ms = 400\ndeployment = \"sig\"\ntenant = \"acme\"\ntool = \"payments\"\nmode = \"enforce\"\nupstream = \"{upstream}\"\nreconcile_interval_ms = 0\nstate = \"state/guard.db\"\nbundle = \"bundle.json\"\n{extra}\n[[agents]]\nid = \"agent-py\"\ntoken_sha256 = \"{}\"\ntenant = \"acme\"\n\n[[admins]]\nid = \"owner\"\ntoken_sha256 = \"{}\"\n",
        geo_guard::util::sha256_hex("tok-py"),
        geo_guard::util::sha256_hex(ADMIN)
    );
    let p = dir.join("guard.toml");
    std::fs::write(&p, cfg).unwrap();
    p
}

struct Spawned {
    child: Child,
    proxy: String,
    admin: String,
    health: String,
}

impl Drop for Spawned {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn(cfg: &std::path::Path, env: &[(&str, &str)]) -> Spawned {
    let mut c = Command::new(env!("CARGO_BIN_EXE_geo-guard"));
    c.args(["run", "--config"]).arg(cfg).stdout(Stdio::piped()).stderr(Stdio::inherit());
    for (k, v) in env {
        c.env(k, v);
    }
    let mut child = c.spawn().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let field = |k: &str| {
        line.split_whitespace()
            .find_map(|w| w.strip_prefix(&format!("{k}=")))
            .unwrap_or_else(|| panic!("no {k} in {line:?}"))
            .to_string()
    };
    Spawned { proxy: field("proxy"), admin: field("admin"), health: field("health"), child }
}

fn health(addr: &str, path: &str) -> Option<(u16, String)> {
    send(addr, "GET", path, &[], None).ok().map(|r| (r.status, body(&r)["status"].as_str().unwrap_or("").to_string()))
}

#[test]
fn sigterm_drains_a_call_in_flight_then_exits_zero() {
    let (up, seen) = slow_provider(1_500);
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(tmp.path(), &up, "");
    let mut g = spawn(&cfg, &[]);
    assert_eq!(health(&g.health, "/readyz"), Some((200, "ok".into())));
    assert_eq!(health(&g.health, "/healthz"), Some((200, "ok".into())));
    let proxy = g.proxy.clone();
    let call = std::thread::spawn(move || post(&proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1")));
    until("the provider to hold the call", 10, || seen.load(Ordering::SeqCst) == 1);
    let told = Instant::now();
    // SAFETY: stopping the Guard process this test started.
    unsafe { libc::kill(g.child.id() as i32, libc::SIGTERM) };
    until("draining", 2, || health(&g.health, "/readyz") == Some((503, "draining".into())));
    assert_eq!(health(&g.health, "/healthz").map(|h| h.0), Some(200), "still alive while draining");
    // After the drain window the ports are released: a new connection is refused.
    until("the proxy port to close", 5, || std::net::TcpStream::connect(&g.proxy).is_err());
    // The call that was in flight completes with the provider's answer.
    let r = call.join().unwrap();
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    until("exit", 10, || g.child.try_wait().unwrap().is_some());
    assert_eq!(g.child.try_wait().unwrap().unwrap().code(), Some(0));
    assert!(told.elapsed() < Duration::from_secs(8), "within the bound: {:?}", told.elapsed());
    // The call was settled in the store, not left unknown.
    let store = geo_guard::store::Store::open(&tmp.path().join("state/guard.db"), None).unwrap();
    let ds = store.decisions(10).unwrap();
    assert_eq!(ds.len(), 1);
    assert!(ds[0].dispatched, "{:?}", ds[0]);
    assert!(store.in_flight().unwrap().is_empty());
}

#[test]
fn sigint_also_stops_an_idle_guard_with_exit_zero() {
    let (up, _) = slow_provider(0);
    let tmp = tempfile::tempdir().unwrap();
    let mut g = spawn(&config(tmp.path(), &up, ""), &[]);
    // SAFETY: stopping the Guard process this test started.
    unsafe { libc::kill(g.child.id() as i32, libc::SIGINT) };
    until("exit", 10, || g.child.try_wait().unwrap().is_some());
    assert_eq!(g.child.try_wait().unwrap().unwrap().code(), Some(0));
}

#[test]
fn health_needs_no_token_and_says_nothing_else_while_status_still_needs_one() {
    let (up, _) = slow_provider(0);
    let tmp = tempfile::tempdir().unwrap();
    let g = spawn(&config(tmp.path(), &up, ""), &[]);
    let r = send(&g.health, "GET", "/readyz", &[], None).unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(body(&r), json!({"status": "ok"}));
    assert_eq!(send(&g.health, "GET", "/nothing", &[], None).unwrap().status, 404);
    assert_eq!(send(&g.health, "GET", "/admin/status", &[], None).unwrap().status, 404);
    assert_eq!(send(&g.admin, "GET", "/admin/status", &[], None).unwrap().status, 401);
    // `geo-guard health` is the check an image without a shell uses.
    let ok = Command::new(env!("CARGO_BIN_EXE_geo-guard")).args(["health", &g.health]).status().unwrap();
    assert!(ok.success());
    let bad = Command::new(env!("CARGO_BIN_EXE_geo-guard")).args(["health", "127.0.0.1:1"]).status().unwrap();
    assert!(!bad.success());
}

#[test]
fn secrets_come_from_the_environment_and_a_file_and_never_from_the_config_text() {
    let (up, _) = slow_provider(0);
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("notify.secret"), "file-secret-value\n").unwrap();
    let extra = format!(
        "[upstream_headers]\nAuthorization = \"${{env:GUARD_TEST_PROVIDER_KEY}}\"\n\n[notify_secrets]\nmanager-7 = \"${{file:{}/notify.secret}}\"\n",
        tmp.path().display()
    );
    // `extra` holds tables, so it goes after the top-level keys; the agents/admins tables follow it.
    let cfg = config(tmp.path(), &up, &extra);
    // A missing variable is refused, naming the variable and nothing secret.
    let out = Command::new(env!("CARGO_BIN_EXE_geo-guard")).args(["run", "--config"]).arg(&cfg).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("GUARD_TEST_PROVIDER_KEY"), "{err}");
    // With it set the Guard starts; the status shows no warning and never the value.
    let g = spawn(&cfg, &[("GUARD_TEST_PROVIDER_KEY", "sk-live-very-secret")]);
    let st = send(&g.admin, "GET", "/admin/status", &[("Authorization", &format!("Bearer {ADMIN}"))], None).unwrap();
    let text = String::from_utf8_lossy(&st.body).to_string();
    assert!(!text.contains("sk-live-very-secret") && !text.contains("file-secret-value"), "{text}");
    assert!(!text.contains("plain text"), "{text}");
}

#[test]
fn a_secret_written_in_the_file_still_works_but_is_warned_about() {
    let (up, _) = slow_provider(0);
    let tmp = tempfile::tempdir().unwrap();
    let extra = "[upstream_headers]\nAuthorization = \"Bearer literal-key\"\n";
    let cfg = config(tmp.path(), &up, extra);
    let g = spawn(&cfg, &[]);
    let st = send(&g.admin, "GET", "/admin/status", &[("Authorization", &format!("Bearer {ADMIN}"))], None).unwrap();
    let text = String::from_utf8_lossy(&st.body).to_string();
    assert!(text.contains("plain text") && text.contains("upstream_headers.Authorization"), "{text}");
    assert!(!text.contains("literal-key"), "the value is never shown: {text}");
}

#[test]
fn the_environment_overrides_addresses_and_the_state_path_but_never_the_mode() {
    let (up, _) = slow_provider(0);
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(tmp.path(), &up, "");
    let state = tmp.path().join("elsewhere/guard.db");
    let g = spawn(
        &cfg,
        &[
            ("GEO_GUARD_STATE", state.to_str().unwrap()),
            ("GEO_GUARD_LISTEN", "127.0.0.1:0"),
            ("GEO_GUARD_MODE", "shadow"),
        ],
    );
    assert!(state.exists());
    let st = send(&g.admin, "GET", "/admin/status", &[("Authorization", &format!("Bearer {ADMIN}"))], None).unwrap();
    assert_eq!(body(&st)["runtime"]["mode"], json!("enforce"));
}

/// A shipped binary (built without `test-hooks`) ignores the fault-injection variables: with the
/// reply-dropping one set, a call is answered normally.
#[test]
#[cfg(not(feature = "test-hooks"))]
fn a_release_binary_ignores_the_test_hook_variables() {
    let (up, seen) = slow_provider(0);
    let tmp = tempfile::tempdir().unwrap();
    let g = spawn(
        &config(tmp.path(), &up, ""),
        &[
            ("GEO_GUARD_TEST_LOSE_REPLY", "1"),
            ("GEO_GUARD_TEST_CRASH_BEFORE_SEND", "1"),
            ("GEO_GUARD_TEST_CRASH_AFTER_UPSTREAM", "1"),
        ],
    );
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1"));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}
