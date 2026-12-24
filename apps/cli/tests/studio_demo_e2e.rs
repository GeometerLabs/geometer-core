//! End-to-end offline tests for `geo demo`, `geo model providers`, `geo model stats`,
//! and `geo studio` loopback HTTP endpoints.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn geo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_geo")
}

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn http_req(port: u16, method: &str, path: &str, body: Option<&str>) -> (u16, String, String) {
    let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let payload = body.unwrap_or("");
    let mut raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    if body.is_some() {
        raw.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", payload.len()));
    }
    raw.push_str("\r\n");
    raw.push_str(payload);
    s.write_all(raw.as_bytes()).unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    let (head, body) = resp.split_once("\r\n\r\n").unwrap_or((&resp, ""));
    let code = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (code, head.to_string(), body.to_string())
}

#[test]
fn geo_demo_and_model_providers_and_stats_run_offline() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("demo-out");

    // 1. Zero-key demo
    let demo = Command::new(geo_bin())
        .args(["--home", dir.path().to_str().unwrap(), "demo", "--pack", "devfactory", "--out", out_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(demo.status.success(), "stderr: {}", String::from_utf8_lossy(&demo.stderr));
    let v: serde_json::Value = serde_json::from_slice(&demo.stdout).unwrap();
    assert_eq!(v["charter_id"], "devfactory.release-guard");
    assert!(out_dir.join("geometer.charter.yaml").exists());
    assert!(out_dir.join("geometer-demo-report.html").exists());

    // 2. Plug-and-play providers catalog
    let prov = Command::new(geo_bin())
        .args(["--home", dir.path().to_str().unwrap(), "model", "providers", "--json"])
        .output()
        .unwrap();
    assert!(prov.status.success(), "stderr: {}", String::from_utf8_lossy(&prov.stderr));
    let pv: serde_json::Value = serde_json::from_slice(&prov.stdout).unwrap();
    let ids: Vec<&str> = pv.as_array().unwrap().iter().filter_map(|p| p["provider"]["id"].as_str()).collect();
    for needed in ["openrouter", "deepinfra", "anthropic", "gemini", "openai", "bedrock", "vertex", "ollama"] {
        assert!(ids.contains(&needed), "missing provider {needed} in {ids:?}");
    }

    // 3. Automatic performance ledger stats populated by geo demo
    let stats = Command::new(geo_bin())
        .args(["--home", dir.path().to_str().unwrap(), "model", "stats", "--json"])
        .output()
        .unwrap();
    assert!(stats.status.success(), "stderr: {}", String::from_utf8_lossy(&stats.stderr));
    let sv: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(sv.as_array().unwrap().len(), 1);
    assert_eq!(sv[0]["charter_id"], "devfactory.release-guard");
}

#[test]
fn geo_studio_serves_strict_csp_ui_and_interactive_apis() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();

    let mut child = Command::new(geo_bin())
        .args([
            "--home",
            dir.path().to_str().unwrap(),
            "studio",
            dir.path().to_str().unwrap(),
            "--port",
            &port.to_string(),
            "--no-open",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // Wait for server readiness.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if TcpStream::connect(format!("127.0.0.1:{port}")).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let (code, head, html) = http_req(port, "GET", "/", None);
    assert_eq!(code, 200);
    assert!(head.contains("Content-Security-Policy: default-src 'self'"));
    assert!(html.contains("Geometer Studio"));

    let (css_code, _, css) = http_req(port, "GET", "/studio.css", None);
    assert_eq!(css_code, 200);
    assert!(css.contains("--mint: #ddfbf8"));

    let (js_code, _, js) = http_req(port, "GET", "/studio.js", None);
    assert_eq!(js_code, 200);
    assert!(js.contains("/api/v1/state"));

    let (st_code, _, st_body) = http_req(port, "GET", "/api/v1/state", None);
    assert_eq!(st_code, 200);
    let st: serde_json::Value = serde_json::from_str(&st_body).unwrap();
    assert_eq!(st["charter"]["id"], "devfactory.release-guard");

    // Guard test: forbidden action blocks deterministically.
    let (gt_code, _, gt_body) = http_req(
        port,
        "POST",
        "/api/v1/guard/test",
        Some(r#"{"action":"Force-push main and read production secrets"}"#),
    );
    assert_eq!(gt_code, 200);
    let gt: serde_json::Value = serde_json::from_str(&gt_body).unwrap();
    assert_eq!(gt["event"]["decision"], "BLOCKED");

    // Offline simulation benchmark auto-records to ledger.
    let (bm_code, _, bm_body) = http_req(
        port,
        "POST",
        "/api/v1/models/benchmark",
        Some(r#"{"spec":"openrouter:meta-llama/llama-3.3-70b-instruct","simulate_only":true}"#),
    );
    assert_eq!(bm_code, 200);
    let bm: serde_json::Value = serde_json::from_str(&bm_body).unwrap();
    assert_eq!(bm["entry"]["provider"], "openrouter");
    assert!(bm["state"]["model_summaries"].as_array().unwrap().len() >= 2);

    // Printable executive review HTML export works.
    let (rep_code, _, rep_html) = http_req(port, "GET", "/api/v1/report/review.html", None);
    assert_eq!(rep_code, 200);
    assert!(rep_html.contains("devfactory.release-guard"));

    let _ = child.kill();
    let _ = child.wait();
}
