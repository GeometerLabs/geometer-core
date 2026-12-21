//! Slice 1 of ADR-0052: the Guard image, run for real (`#[ignore]`: it needs Docker and a static Linux
//! `geo-guard`). Set `GEO_GUARD_LINUX_BIN` to the musl binary of this machine's architecture
//! (tools/release/build-linux.sh leaves it in <target>/<arch>-unknown-linux-musl/release/geo-guard).
//!
//! The image is built with tools/release/build-guard-image.sh, run read-only and non-root with the
//! configuration mounted (no secret in it) and the provider key passed with `-e`. A held call goes
//! through it against a simulated provider on the host, the container is killed, started again and has its
//! store, and `docker stop` exits 0 in under 10 s. Everything it creates is removed afterwards.
//!
//!   GEO_GUARD_LINUX_BIN=... cargo test -p geo-guard --test container -- --ignored --nocapture

mod harness;
use harness::*;
use serde_json::json;
use std::io::{Read, Write};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn docker(args: &[&str]) -> (bool, String) {
    let o = Command::new("docker").args(args).output().expect("docker");
    let mut s = String::from_utf8_lossy(&o.stdout).to_string();
    s.push_str(&String::from_utf8_lossy(&o.stderr));
    (o.status.success(), s.trim().to_string())
}

fn must(args: &[&str]) -> String {
    let (ok, out) = docker(args);
    assert!(ok, "docker {args:?}: {out}");
    out
}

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

/// A provider on the host that records every request it receives, headers included.
fn provider() -> (u16, Arc<Mutex<Vec<String>>>) {
    let l = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(vec![]));
    let s = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let s = s.clone();
            std::thread::spawn(move || {
                let mut c = c;
                let text = read_request_text(&mut c);
                if text.is_empty() {
                    return;
                }
                s.lock().unwrap().push(text);
                let body = r#"{"id":"re_1","status":"succeeded"}"#;
                let _ = write!(
                    c,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    (port, seen)
}

struct Cleanup(Vec<Vec<String>>);
impl Drop for Cleanup {
    fn drop(&mut self) {
        for a in self.0.iter().rev() {
            let a: Vec<&str> = a.iter().map(String::as_str).collect();
            let _ = docker(&a);
        }
    }
}

fn until(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let t = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < t {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    panic!("timed out waiting for {what}");
}

#[test]
#[ignore = "needs Docker and GEO_GUARD_LINUX_BIN"]
fn the_image_serves_a_held_call_survives_a_kill_and_stops_cleanly() {
    let bin = std::env::var("GEO_GUARD_LINUX_BIN").expect("GEO_GUARD_LINUX_BIN: a static Linux geo-guard");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let id = std::process::id();
    let (image, name, vol) =
        (format!("geo-guard-test:{id}"), format!("geo-guard-test-{id}"), format!("geo-guard-test-vol-{id}"));
    let mut clean = Cleanup(vec![]);
    clean.0.push(vec!["image".into(), "rm".into(), "-f".into(), image.clone()]);
    clean.0.push(vec!["volume".into(), "rm".into(), "-f".into(), vol.clone()]);
    clean.0.push(vec!["rm".into(), "-f".into(), name.clone()]);

    let built = Command::new(root.join("tools/release/build-guard-image.sh"))
        .args(["--version", "test", "--binary", &bin, "--tag", &image])
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );
    println!("{}", String::from_utf8_lossy(&built.stdout).lines().last().unwrap_or(""));

    // The configuration: no secret in it. The provider key is a reference to an environment variable.
    let (pport, seen) = provider();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("bundle.json"), geo_contracts::Canon::encode(&bundle(BundleOpts::default())))
        .unwrap();
    let cfg = format!(
        r#"schema = 2
listen = "0.0.0.0:8080"
admin_listen = "0.0.0.0:8082"
health_listen = "0.0.0.0:8081"
deployment = "ctr"
tenant = "acme"
tool = "payments"
mode = "enforce"
upstream = "host.docker.internal:{pport}"
reconcile_interval_ms = 0
state = "/var/lib/geo-guard/state.db"
bundle = "bundle.json"

[upstream_headers]
Authorization = "${{env:PROVIDER_API_KEY}}"

[[roles]]
id = "any"
tools = ["*"]
operations = ["*"]
rules = ["*"]
tenants = ["*"]

[[approvers]]
id = "owner"
token_sha256 = "{admin}"
roles = ["any"]

[[agents]]
id = "agent-py"
token_sha256 = "{agent}"
tenant = "acme"

[[admins]]
id = "owner"
token_sha256 = "{admin}"
"#,
        admin = geo_guard::util::sha256_hex(ADMIN),
        agent = geo_guard::util::sha256_hex("tok-py"),
    );
    assert!(!cfg.contains("sk-container-key"));
    std::fs::write(tmp.path().join("guard.toml"), &cfg).unwrap();
    for p in ["guard.toml", "bundle.json"] {
        // Readable by the non-root user inside.
        let _ = Command::new("chmod").args(["644", tmp.path().join(p).to_str().unwrap()]).status();
    }
    let _ = Command::new("chmod").args(["755", tmp.path().to_str().unwrap()]).status();

    let (proxy_p, admin_p, health_p) = (port(), port(), port());
    let pub_ = |h: &str, c: u16| format!("127.0.0.1:{}:{c}", h.rsplit(':').next().unwrap());
    let (px, ad, hl) = (pub_(&proxy_p, 8080), pub_(&admin_p, 8082), pub_(&health_p, 8081));
    let mount = format!("{}:/etc/geo-guard:ro", tmp.path().display());
    let volm = format!("{vol}:/var/lib/geo-guard");
    must(&[
        "run",
        "-d",
        "--name",
        &name,
        "--read-only",
        "--restart",
        "unless-stopped",
        "--add-host",
        "host.docker.internal:host-gateway",
        "-v",
        &mount,
        "-v",
        &volm,
        "-e",
        "PROVIDER_API_KEY=sk-container-key",
        "-p",
        &px,
        "-p",
        &ad,
        "-p",
        &hl,
        &image,
    ]);
    assert_eq!(must(&["inspect", "-f", "{{.Config.User}}", &name]), "65532:65532");
    until("ready", 30, || send(&health_p, "GET", "/readyz", &[], None).is_ok_and(|r| r.status == 200));
    // The image checks itself without a shell or curl.
    must(&["exec", &name, "/usr/local/bin/geo-guard", "health", "127.0.0.1:8081/readyz"]);

    // A small call goes through carrying the key; a larger one is held, approved, then sent.
    let small = post(&proxy_p, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1"));
    assert_eq!(small.status, 200, "{}", String::from_utf8_lossy(&small.body));
    let held = post(&proxy_p, "tok-py", "/v1/refunds", &refund("o-2", "60.00", "rr-2"));
    assert_eq!(held.status, 202, "{}", String::from_utf8_lossy(&held.body));
    let approval = body(&held)["guard"]["detail"]["approval"].as_str().unwrap().to_string();
    let ok = send(
        &admin_p,
        "POST",
        &format!("/admin/approvals/{approval}/approve"),
        &[("Authorization", &format!("Bearer {ADMIN}"))],
        Some(&json!({})),
    )
    .unwrap();
    assert_eq!(ok.status, 200, "{}", String::from_utf8_lossy(&ok.body));
    let sent = post(&proxy_p, "tok-py", "/v1/refunds", &refund("o-2", "60.00", "rr-2"));
    assert_eq!(sent.status, 200, "{}", String::from_utf8_lossy(&sent.body));
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "the held call reached the provider only after approval");
        assert!(seen.iter().all(|r| r.to_ascii_lowercase().contains("authorization: sk-container-key")), "{seen:?}");
    }
    let status = |a: &str| {
        let r = send(a, "GET", "/admin/status", &[("Authorization", &format!("Bearer {ADMIN}"))], None).unwrap();
        (r.status, body(&r))
    };
    let (code, st) = status(&admin_p);
    assert_eq!(code, 200);
    assert!(!st.to_string().contains("sk-container-key"));
    let decisions_before = st["counts"]["decisions"].as_u64().unwrap();
    assert!(decisions_before >= 2);

    // Killed outright, then started again. (Docker treats `docker kill` as a manual stop, so a restart
    // policy does not bring it back; a crash or a non-zero exit does. The point here is the store: it is
    // in the volume, not in the container.)
    must(&["kill", "-s", "KILL", &name]);
    assert_eq!(must(&["inspect", "-f", "{{.State.ExitCode}}", &name]), "137");
    must(&["start", &name]);
    until("the container to be ready again", 60, || {
        send(&health_p, "GET", "/readyz", &[], None).is_ok_and(|r| r.status == 200)
    });
    let (code, st) = status(&admin_p);
    assert_eq!(code, 200);
    assert_eq!(st["counts"]["decisions"].as_u64().unwrap(), decisions_before, "the store survived the kill");

    // `docker stop` drains and exits 0 within 10 s.
    let t = Instant::now();
    must(&["stop", &name]);
    let took = t.elapsed();
    assert_eq!(
        must(&["inspect", "-f", "{{.State.ExitCode}}", &name]),
        "0",
        "stopped in {took:?}; state: {}; logs: {}",
        docker(&["inspect", "-f", "{{json .State}}", &name]).1,
        docker(&["logs", &name]).1
    );
    assert!(took < Duration::from_secs(10), "stopped in {took:?}");
    println!("docker stop exited 0 in {took:?}; size {} bytes", must(&["image", "inspect", "-f", "{{.Size}}", &image]));
}
