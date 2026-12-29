//! End-to-end CLI integration tests for customer-owned single-VM BYOC DX:
//! `geo deploy`, `geo status --dir`, `geo logs`, `geo upgrade`, `geo rollback --dir`,
//! and `geo byoc ...`.
//!
//! Uses a local `127.0.0.1` mock HTTP health server and mock `docker` shim on PATH
//! (zero external network calls, zero live Docker daemon dependency).

use serde_json::Value as J;
use sha2::{Digest as _, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::thread;
use std::time::Duration;

fn geo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_geo")
}

fn sample_project(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/studio/samples")
        .join(name)
}

struct MockHealthServer {
    port: u16,
    status_code: Arc<AtomicU16>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockHealthServer {
    fn start(expected_admin_token: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();

        let status_code = Arc::new(AtomicU16::new(200));
        let stop = Arc::new(AtomicBool::new(false));
        let sc = Arc::clone(&status_code);
        let st = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !st.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut first = String::new();
                        if reader.read_line(&mut first).is_err() {
                            continue;
                        }
                        let path = first.split_whitespace().nth(1).unwrap_or("");
                        let mut auth_header = None;
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
                                break;
                            }
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("authorization")
                            {
                                auth_header = Some(v.trim().to_string());
                            }
                        }

                        let (code, body) = if path == "/admin/status" {
                            if auth_header.as_deref() == Some(&format!("Bearer {expected_admin_token}")) {
                                (sc.load(Ordering::SeqCst), r#"{"mode":"shadow","ok":true}"#)
                            } else {
                                (401, r#"{"error":"unauthorized"}"#)
                            }
                        } else if path == "/healthz" {
                            (sc.load(Ordering::SeqCst), "ok")
                        } else if path == "/api/v1/health" {
                            (sc.load(Ordering::SeqCst), r#"{"ok":true}"#)
                        } else {
                            (404, "not found")
                        };

                        let resp = format!(
                            "HTTP/1.1 {code} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            port,
            status_code,
            stop,
            handle: Some(handle),
        }
    }

    fn set_status(&self, code: u16) {
        self.status_code.store(code, Ordering::SeqCst);
    }
}

impl Drop for MockHealthServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn install_mock_docker(bin_dir: &Path, log_file: &Path) {
    let docker_path = bin_dir.join("docker");
    let script = format!(
        r#"#!/bin/sh
echo "docker $*" >> "{}"
for arg in "$@"; do
  if [ "$arg" = "ps" ]; then
    printf '[{{"Service":"geo-guard","State":"running"}},{{"Service":"geo-workspace","State":"running"}}]\n'
    exit 0
  fi
  if [ "$arg" = "logs" ]; then
    echo "geo-guard  | started in shadow mode"
    exit 0
  fi
done
echo "compose ok"
exit 0
"#,
        log_file.display()
    );
    std::fs::write(&docker_path, script).unwrap();
    let mut perms = std::fs::metadata(&docker_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&docker_path, perms).unwrap();
}

fn write_byoc_env(dir: &Path, port: u16, admin_tok: &str) {
    let agent_tok = "agent-secret-token-222222222222";
    let admin_sha = hex::encode(Sha256::digest(admin_tok.as_bytes()));
    let agent_sha = hex::encode(Sha256::digest(agent_tok.as_bytes()));
    std::fs::write(
        dir.join(".env"),
        format!(
            "UPSTREAM_API_KEY=Bearer tool-secret-value\n\
             GEO_GUARD_IMAGE=ghcr.io/geometerlabs/geo-guard:0.2.3\n\
             GEO_WORKSPACE_IMAGE=geo-workspace:0.2.0\n\
             GEO_HELPER_IMAGE=alpine:3.22\n\
             GEO_GUARD_BIND_ADDRESS=127.0.0.1:8080\n\
             GEO_WORKSPACE_BIND_ADDRESS=127.0.0.1:{port}\n\
             GEO_GUARD_ADMIN_TOKEN={admin_tok}\n\
             GEO_GUARD_ADMIN_TOKEN_SHA256={admin_sha}\n\
             GEO_GUARD_AGENT_TOKEN={agent_tok}\n\
             GEO_GUARD_AGENT_TOKEN_SHA256={agent_sha}\n\
             GEO_WORKSPACE_AUTH_TOKEN=ws-admin-3333333333333333\n\
             GEO_WORKSPACE_COOKIE_SECRET=ws-cookie-4444444444444444\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join("docker-compose.yml"), "name: geometer-enterprise-box\nservices: {}\n").unwrap();
}

#[test]
fn byoc_studio_deploy_status_logs_upgrade_auto_revert_and_rollback_e2e() {
    let dir = tempfile::tempdir().unwrap();
    let studio_out = dir.path().join("studio-export");
    let vm_dir = dir.path().join("enterprise-box");
    let mock_bin = dir.path().join("mock-bin");
    let docker_log = dir.path().join("docker.log");
    std::fs::create_dir_all(&vm_dir).unwrap();
    std::fs::create_dir_all(&mock_bin).unwrap();
    install_mock_docker(&mock_bin, &docker_log);

    let admin_tok = "admin-secret-token-111111111111";
    let health_srv = MockHealthServer::start(admin_tok.into());
    write_byoc_env(&vm_dir, health_srv.port, admin_tok);

    let path_env = format!("{}:{}", mock_bin.display(), std::env::var("PATH").unwrap_or_default());

    // 1. Export Studio project to a runtime bundle.
    let exp = Command::new(geo_bin())
        .args([
            "studio",
            "export-runtime",
            sample_project("shop-returns.json").to_str().unwrap(),
            "--out",
            studio_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(exp.status.success(), "stderr: {}", String::from_utf8_lossy(&exp.stderr));

    // Point exported guard.toml's health_listen and admin_listen at our local mock server port
    // (and recompute MANIFEST.json sha256 or update after first deploy — better: deploy --from-studio first,
    // then update ports so we verify unmodified Studio MANIFEST verification!).
    let dry = Command::new(geo_bin())
        .env("PATH", &path_env)
        .args([
            "deploy",
            "--dir",
            vm_dir.to_str().unwrap(),
            "--from-studio",
            studio_out.to_str().unwrap(),
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(dry.status.success(), "stderr: {}", String::from_utf8_lossy(&dry.stderr));
    let dv: J = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dv["dry_run"], true);
    assert_eq!(dv["preflight"]["ok"], true);
    assert!(!vm_dir.join("config/guard/guard.toml").exists(), "dry-run must not write files");
    assert!(!docker_log.exists(), "dry-run must not invoke docker");

    // 2. Real deploy importing from Studio bundle.
    let dep = Command::new(geo_bin())
        .env("PATH", &path_env)
        .args([
            "deploy",
            "--dir",
            vm_dir.to_str().unwrap(),
            "--from-studio",
            studio_out.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(dep.status.success(), "stderr: {}", String::from_utf8_lossy(&dep.stderr));
    let dep_v: J = serde_json::from_slice(&dep.stdout).unwrap();
    assert_eq!(dep_v["ok"], true);
    let rev1 = dep_v["revision"].as_str().unwrap().to_string();
    assert!(vm_dir.join("config/guard/guard.toml").is_file());
    assert!(vm_dir.join("config/guard/limits.json").is_file());
    assert!(vm_dir.join("config/charters/commerce.margin-guard.geometer.yaml").is_file());

    // Retarget guard.toml ports to mock health server and deploy rev2 so status/upgrade/rollback probe it live!
    let guard_toml = std::fs::read_to_string(vm_dir.join("config/guard/guard.toml"))
        .unwrap()
        .replace("127.0.0.1:8082", &format!("127.0.0.1:{}", health_srv.port))
        .replace("0.0.0.0:8081", &format!("127.0.0.1:{}", health_srv.port));
    std::fs::write(vm_dir.join("config/guard/guard.toml"), guard_toml).unwrap();
    let dep2 = Command::new(geo_bin())
        .env("PATH", &path_env)
        .args(["deploy", "--dir", vm_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(dep2.status.success(), "stderr: {}", String::from_utf8_lossy(&dep2.stderr));
    let dep2_v: J = serde_json::from_slice(&dep2.stdout).unwrap();
    let rev2 = dep2_v["revision"].as_str().unwrap().to_string();
    assert_ne!(rev1, rev2);

    // 3. `geo status --dir <vm_dir> --json` checks active revision, containers, /healthz, /admin/status, and /api/v1/health.
    let st = Command::new(geo_bin())
        .env("PATH", &path_env)
        .args(["status", "--dir", vm_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(st.status.success(), "stdout: {}\nstderr: {}", String::from_utf8_lossy(&st.stdout), String::from_utf8_lossy(&st.stderr));
    let st_v: J = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(st_v["overall"], "healthy");
    assert_eq!(st_v["active_revision"], rev2);
    assert_eq!(st_v["containers_running"], 2);
    assert_eq!(st_v["guard_healthz"]["status"], "healthy");
    assert_eq!(st_v["guard_admin_status"]["status"], "healthy");
    assert_eq!(st_v["workspace_health"]["status"], "healthy");

    // 4. `geo logs geo-guard --dir <vm_dir> --tail 25` streams bounded logs.
    let logs = Command::new(geo_bin())
        .env("PATH", &path_env)
        .args(["logs", "geo-guard", "--dir", vm_dir.to_str().unwrap(), "--tail", "25"])
        .output()
        .unwrap();
    assert!(logs.status.success());
    assert!(String::from_utf8_lossy(&logs.stdout).contains("started in shadow mode"));

    // 5. `geo upgrade --version 0.2.4` auto-reverts when Guard /healthz returns 503!
    health_srv.set_status(503);
    let upg_fail = Command::new(geo_bin())
        .env("PATH", &path_env)
        .args([
            "upgrade",
            "--version",
            "0.2.4",
            "--dir",
            vm_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!upg_fail.status.success());
    let uf_v: J = serde_json::from_slice(&upg_fail.stdout).unwrap();
    assert_eq!(uf_v["auto_reverted"], true);
    let env_text = std::fs::read_to_string(vm_dir.join(".env")).unwrap();
    assert!(env_text.contains("GEO_GUARD_IMAGE=ghcr.io/geometerlabs/geo-guard:0.2.3"));

    // 6. `geo upgrade --version 0.2.4` succeeds when Guard /healthz is 200!
    health_srv.set_status(200);
    let upg_ok = Command::new(geo_bin())
        .env("PATH", &path_env)
        .args([
            "upgrade",
            "--version",
            "0.2.4",
            "--dir",
            vm_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(upg_ok.status.success(), "stderr: {}", String::from_utf8_lossy(&upg_ok.stderr));
    let uo_v: J = serde_json::from_slice(&upg_ok.stdout).unwrap();
    assert_eq!(uo_v["to_guard_image"], "ghcr.io/geometerlabs/geo-guard:0.2.4");

    // 7. `geo rollback --dir <vm_dir> --json` restores previous snapshot (0.2.3) atomically!
    let rb = Command::new(geo_bin())
        .env("PATH", &path_env)
        .args(["rollback", "--dir", vm_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(rb.status.success(), "stderr: {}", String::from_utf8_lossy(&rb.stderr));
    let rb_v: J = serde_json::from_slice(&rb.stdout).unwrap();
    assert_eq!(rb_v["ok"], true);
    assert_eq!(rb_v["guard_image"], "ghcr.io/geometerlabs/geo-guard:0.2.3");
    let env_after_rb = std::fs::read_to_string(vm_dir.join(".env")).unwrap();
    assert!(env_after_rb.contains("GEO_GUARD_IMAGE=ghcr.io/geometerlabs/geo-guard:0.2.3"));
    assert!(env_after_rb.contains("UPSTREAM_API_KEY=Bearer tool-secret-value"));
}

#[test]
fn byoc_deploy_refuses_leaked_secrets_and_invalid_limits_without_echoing_secret() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("config/guard")).unwrap();
    write_byoc_env(dir.path(), 18099, "admin-tok-9999999999999999");

    // Leaked secret in guard.toml
    std::fs::write(
        dir.path().join("config/guard/guard.toml"),
        r#"schema = 2
profile = "production"
deployment = "enterprise-box"
tenant = "default"
tool = "payments"
mode = "shadow"
upstream = "payments.internal:443"
listen = "0.0.0.0:8080"
admin_listen = "127.0.0.1:8082"
state = "/var/lib/geo-guard/state.db"
bundle = "/var/lib/geo-guard/bundle.json"

[upstream_headers]
Authorization = "Bearer sk_live_DO_NOT_LEAK_ME"

[[admins]]
id = "workspace"
token_sha256 = "${env:GEO_GUARD_ADMIN_TOKEN_SHA256}"
"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("config/guard/limits.json"),
        r#"{"schema":1,"tenant":"default","tool":"payments","name":"payments","version":1,"reviewed_by":"a@b.c","routes":[],"rules":[]}"#,
    )
    .unwrap();

    let out = Command::new(geo_bin())
        .args(["deploy", "--dir", dir.path().to_str().unwrap(), "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: J = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["preflight"]["ok"], false);
    assert!(!stdout.contains("DO_NOT_LEAK_ME"), "secret must never be echoed: {stdout}");
    let errs: Vec<&str> = v["preflight"]["errors"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(J::as_str)
        .collect();
    assert!(errs.iter().any(|e| e.contains("guard.toml")));
    assert!(errs.iter().any(|e| e.contains("limits.json")));
}
