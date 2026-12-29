//! Integration tests for the Studio → Guard Compiler:
//! - `geo studio export-runtime <project-or-dir> --out <dir>`
//! - `POST /api/v1/project/export-runtime` in `geo studio`
//!
//! Verifies emitted `config/guard/limits.json` and `config/guard/guard.toml`
//! directly against `geo-guard`'s real compiler and configuration validator.

use serde_json::{Value as J, json};
use sha2::{Digest as _, Sha256};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn geo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_geo")
}

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn sample_project(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/studio/samples")
        .join(name)
}

#[test]
fn geo_studio_export_runtime_cli_compiles_valid_guard_artifacts_and_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("runtime-bundle");

    let out = Command::new(geo_bin())
        .args([
            "studio",
            "export-runtime",
            sample_project("shop-returns.json").to_str().unwrap(),
            "--out",
            out_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let v: J = serde_json::from_slice(&out.stdout).expect("valid export JSON");
    let manifest = &v["manifest"];
    assert_eq!(manifest["schema"], "geometer.studio-runtime-bundle/1");
    assert_eq!(manifest["assurance_level"], "G1");
    assert_eq!(manifest["guard_mode"], "shadow");
    assert_eq!(manifest["files"].as_array().unwrap().len(), 4);
    assert!(!manifest["exclusions"].as_array().unwrap().is_empty());

    // Verify all 5 expected bundle files exist and SHA-256 digests match MANIFEST.json.
    assert!(out_dir.join("MANIFEST.json").is_file());
    for entry in manifest["files"].as_array().unwrap() {
        let rel = entry["path"].as_str().unwrap();
        let expected_sha = entry["sha256"].as_str().unwrap();
        let expected_bytes = entry["bytes"].as_u64().unwrap();
        let bytes = std::fs::read(out_dir.join(rel)).expect(rel);
        assert_eq!(bytes.len() as u64, expected_bytes, "{rel}");
        assert_eq!(format!("sha256:{}", hex::encode(Sha256::digest(&bytes))), expected_sha, "{rel}");
    }

    // Verify config/guard/limits.json compiles with geo-guard's real compiler!
    let limits_bytes = std::fs::read(out_dir.join("config/guard/limits.json")).unwrap();
    let compiled = geo_guard::compile::compile(&limits_bytes)
        .unwrap_or_else(|errs| panic!("limits.json failed geo-guard compile: {errs:?}"));
    assert_eq!(compiled.bundle.version, 1);

    // Verify config/guard/guard.toml parses & validates strictly with geo-guard's real Config!
    let guard_toml_text = std::fs::read_to_string(out_dir.join("config/guard/guard.toml")).unwrap();
    let cfg: geo_guard::config::Config =
        toml::from_str(&guard_toml_text).expect("guard.toml parses cleanly with geo-guard");
    cfg.validate().expect("guard.toml validates cleanly with geo-guard");
    assert_eq!(cfg.mode, "shadow");
    assert_eq!(cfg.admin_listen, "127.0.0.1:8082");
    assert!(!cfg.primitives.read_operations.is_empty());
    assert!(!cfg.primitives.freshness_rules.is_empty());
    assert!(!cfg.primitives.provenance_rules.is_empty());

    // Verify geometer.charter.yaml parses & validates with geo-charter.
    let charter_yaml = std::fs::read_to_string(out_dir.join("geometer.charter.yaml")).unwrap();
    let charter = geo_charter::parse_charter_str(&charter_yaml).expect("valid charter");
    assert_eq!(charter.digest(), manifest["charter_digest"].as_str().unwrap());

    // Verify explore/fault-suite.json is valid and honestly marks G1 design export.
    let suite: J =
        serde_json::from_str(&std::fs::read_to_string(out_dir.join("explore/fault-suite.json")).unwrap()).unwrap();
    assert_eq!(suite["design_export_only"], true);
    assert_eq!(suite["fidelity"], "simulated");
    assert!(!suite["fixtures"].as_array().unwrap().is_empty());
}

struct StudioProc {
    child: Child,
}

impl Drop for StudioProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn http_post_json(port: u16, path: &str, body: &str) -> (u16, String) {
    let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    let (head, body) = resp.split_once("\r\n\r\n").unwrap_or((&resp, ""));
    let code = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (code, body.to_string())
}

#[test]
fn studio_http_api_export_runtime_endpoint_compiles_and_rejects_path_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let proj_dir = dir.path().join("proj");
    std::fs::create_dir(&proj_dir).unwrap();
    let port = free_port();
    let child = Command::new(geo_bin())
        .args([
            "--home",
            dir.path().to_str().unwrap(),
            "studio",
            proj_dir.to_str().unwrap(),
            "--port",
            &port.to_string(),
            "--no-open",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _proc = StudioProc { child };

    let deadline = Instant::now() + Duration::from_secs(20);
    while TcpStream::connect(format!("127.0.0.1:{port}")).is_err() {
        assert!(Instant::now() < deadline, "studio server did not start");
        std::thread::sleep(Duration::from_millis(50));
    }

    // Open trading-orders starter.
    let (code, body) = http_post_json(port, "/api/v1/project/open", r#"{"starter":"trading-orders"}"#);
    assert_eq!(code, 200, "{body}");

    // Export via POST /api/v1/project/export-runtime.
    let (code, body) = http_post_json(
        port,
        "/api/v1/project/export-runtime",
        &json!({"out": "exported-runtime"}).to_string(),
    );
    assert_eq!(code, 200, "{body}");
    let v: J = serde_json::from_str(&body).unwrap();
    assert_eq!(v["manifest"]["project_id"], "trading-orders");
    assert_eq!(v["manifest"]["guard_mode"], "shadow");

    let exported = proj_dir.join("exported-runtime");
    let limits_bytes = std::fs::read(exported.join("config/guard/limits.json")).unwrap();
    geo_guard::compile::compile(&limits_bytes).expect("trading-orders limits compile cleanly");

    // Path traversal via '..' MUST be refused with HTTP 400!
    let (code, body) = http_post_json(
        port,
        "/api/v1/project/export-runtime",
        &json!({"out": "../escaped"}).to_string(),
    );
    assert_eq!(code, 400, "{body}");
}
