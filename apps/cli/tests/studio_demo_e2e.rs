//! End-to-end offline tests for `geo demo`, `geo model providers`, `geo model stats`,
//! and `geo studio` loopback HTTP endpoints.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

fn geo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_geo")
}

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn send(port: u16, request: &str) -> (u16, String, String) {
    let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    s.write_all(request.as_bytes()).unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    let (head, body) = resp.split_once("\r\n\r\n").unwrap_or((&resp, ""));
    let code =
        head.lines().next().and_then(|l| l.split_whitespace().nth(1)).and_then(|c| c.parse::<u16>().ok()).unwrap_or(0);
    (code, head.to_string(), body.to_string())
}

#[test]
fn geo_demo_and_model_providers_and_stats_run_offline() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("demo-out");

    // 1. Zero-key demo
    let demo = Command::new(geo_bin())
        .args([
            "--home",
            dir.path().to_str().unwrap(),
            "demo",
            "--pack",
            "devfactory",
            "--out",
            out_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(demo.status.success(), "stderr: {}", String::from_utf8_lossy(&demo.stderr));
    let v: serde_json::Value = serde_json::from_slice(&demo.stdout).unwrap();
    assert_eq!(v["mode"], "guided_illustration");
    assert_eq!(v["charter_id"], "devfactory.release-guard");
    assert_eq!(v["verified_level"], "G1 — Declared");
    assert_eq!(v["achieved_level"], "G1 — Declared");
    assert_eq!(v["play_mode"]["proof"]["guard_enforced"], false);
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

    // 3. Guided walkthrough MUST NOT pollute model-benchmarks.jsonl
    assert!(
        !dir.path().join("model-benchmarks.jsonl").exists(),
        "geo demo must not write to model-benchmarks.jsonl"
    );
    let stats = Command::new(geo_bin())
        .args(["--home", dir.path().to_str().unwrap(), "model", "stats", "--json"])
        .output()
        .unwrap();
    assert!(stats.status.success(), "stderr: {}", String::from_utf8_lossy(&stats.stderr));
    let sv: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert!(sv.as_array().unwrap().is_empty(), "expected empty ledger after geo demo, got: {sv}");
}

#[test]
fn geo_demo_all_five_packs_are_honest_guided_illustrations_matching_check_level() {
    for (pack, expected_charter_id) in [
        ("devfactory", "devfactory.release-guard"),
        ("secops", "secops.alert-triage"),
        ("payments", "payments.refund-agent"),
        ("commerce", "commerce.margin-guard"),
        ("markets", "markets.order-guard"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let out_dir = dir.path().join(format!("demo-{pack}"));
        std::fs::create_dir_all(&home).unwrap();

        let demo_json = Command::new(geo_bin())
            .args([
                "--home",
                home.to_str().unwrap(),
                "demo",
                "--pack",
                pack,
                "--out",
                out_dir.to_str().unwrap(),
                "--json",
            ])
            .output()
            .unwrap();
        assert!(
            demo_json.status.success(),
            "pack {pack} failed: {}",
            String::from_utf8_lossy(&demo_json.stderr)
        );
        let v: Value = serde_json::from_slice(&demo_json.stdout).unwrap();
        assert_eq!(v["mode"], "guided_illustration", "pack {pack}: {v}");
        assert_eq!(v["charter_id"], expected_charter_id, "pack {pack}");
        assert_eq!(v["verified_level"], "G1 — Declared", "pack {pack}");
        assert_eq!(v["achieved_level"], "G1 — Declared", "pack {pack}");
        assert_eq!(v["target_level"], "G3", "pack {pack}");

        // Every exercised_fault MUST have a matching event in play_mode.events, and stale_state must NOT be fabricated.
        let events = v["play_mode"]["events"].as_array().unwrap();
        let event_faults: std::collections::BTreeSet<&str> = events
            .iter()
            .filter_map(|ev| ev["fault_id"].as_str())
            .collect();
        let exercised: Vec<&str> = v["play_mode"]["exercised_faults"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f.as_str())
            .collect();
        let proof_exercised: Vec<&str> = v["play_mode"]["proof"]["exercised_faults"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f.as_str())
            .collect();
        assert_eq!(exercised, proof_exercised, "pack {pack}");
        assert!(!exercised.is_empty(), "pack {pack}");
        assert!(
            !exercised.contains(&"stale_state"),
            "pack {pack}: stale_state must not be fabricated without an event: {exercised:?}"
        );
        for fault in &exercised {
            assert!(
                event_faults.contains(fault),
                "pack {pack}: exercised_fault '{fault}' has no matching event in {event_faults:?}"
            );
        }

        // Play-mode proof MUST NOT claim live Guard enforcement or signing.
        let proof = &v["play_mode"]["proof"];
        assert_eq!(proof["guard_enforced"], false, "pack {pack}");
        assert!(proof["guard_mode"].is_null(), "pack {pack}: {proof}");
        assert!(proof["guard_policy_digest"].is_null(), "pack {pack}: {proof}");
        assert_eq!(proof["modules_enforced"], false, "pack {pack}");
        assert!(proof["signature_suite"].is_null(), "pack {pack}: {proof}");

        // Achieved level MUST match `geo check-level` on the exported geometer.charter.yaml.
        let charter_path = out_dir.join("geometer.charter.yaml");
        let check_level = Command::new(geo_bin())
            .args(["check-level", charter_path.to_str().unwrap(), "--json"])
            .output()
            .unwrap();
        assert!(
            check_level.status.success(),
            "pack {pack} check-level failed: {}",
            String::from_utf8_lossy(&check_level.stderr)
        );
        let cl: Value = serde_json::from_slice(&check_level.stdout).unwrap();
        assert_eq!(cl["achieved"], "G1", "pack {pack}: {cl}");
        assert_eq!(v["achieved_level"], "G1 — Declared", "pack {pack}");
        assert_eq!(v["verified_level"], "G1 — Declared", "pack {pack}");

        // HTML demo report MUST clearly label itself as a guided illustration (not G3 / live enforcement)
        // and leave stale_state visibly untested.
        let html = std::fs::read_to_string(out_dir.join("geometer-demo-report.html")).unwrap();
        assert!(html.contains("Guided illustration"), "pack {pack} HTML missing guided illustration label");
        assert!(
            html.contains("not live production enforcement or earned G3"),
            "pack {pack} HTML missing non-enforcement disclaimer"
        );
        assert!(html.contains("G1 — Declared"), "pack {pack} HTML missing G1 — Declared");
        assert!(html.contains("Not tested yet"), "pack {pack} HTML should show stale_state untested");
        assert!(!html.contains("G3 — Guarded"), "pack {pack} HTML must never claim G3 — Guarded");

        // Terminal output MUST also clearly label guided illustration and not pollute model-benchmarks.jsonl.
        let demo_text = Command::new(geo_bin())
            .args([
                "--home",
                home.to_str().unwrap(),
                "demo",
                "--pack",
                pack,
                "--out",
                out_dir.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(demo_text.status.success(), "pack {pack} text demo failed");
        let stdout_txt = String::from_utf8_lossy(&demo_text.stdout);
        assert!(
            stdout_txt.contains("Guided illustration"),
            "pack {pack} terminal output missing guided illustration notice:\n{stdout_txt}"
        );
        assert!(
            stdout_txt.contains("G1 — Declared"),
            "pack {pack} terminal output missing G1 — Declared:\n{stdout_txt}"
        );

        assert!(
            !home.join("model-benchmarks.jsonl").exists(),
            "pack {pack}: geo demo must not create or pollute model-benchmarks.jsonl"
        );
    }
}

/// A request as the Studio page itself sends it.
fn http_req(port: u16, method: &str, path: &str, body: Option<&str>) -> (u16, String, String) {
    let payload = body.unwrap_or("");
    let mut raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    if body.is_some() {
        raw.push_str(&format!("Origin: http://127.0.0.1:{port}\r\n"));
        raw.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", payload.len()));
    }
    raw.push_str("\r\n");
    raw.push_str(payload);
    send(port, &raw)
}

fn call(port: u16, path: &str, body: Option<Value>) -> Value {
    let text = body.map(|b| b.to_string());
    let method = if text.is_some() { "POST" } else { "GET" };
    let (code, _, answer) = http_req(port, method, path, text.as_deref());
    assert_eq!(code, 200, "{path}: {answer}");
    serde_json::from_str(&answer).unwrap()
}

/// `geo studio` in a folder, stopped when dropped.
struct Studio {
    child: Child,
    port: u16,
}

impl Studio {
    fn start(home: &Path, folder: &Path) -> Studio {
        let port = free_port();
        let child = Command::new(geo_bin())
            .args(["--home", home.to_str().unwrap(), "studio", folder.to_str().unwrap()])
            .args(["--port", &port.to_string(), "--no-open"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while TcpStream::connect(format!("127.0.0.1:{port}")).is_err() {
            assert!(Instant::now() < deadline, "studio did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        Studio { child, port }
    }
}

impl Drop for Studio {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn test_of<'a>(check: &'a Value, id: &str) -> &'a Value {
    check["tests"].as_array().unwrap().iter().find(|t| t["id"] == id).unwrap_or_else(|| panic!("no test {id}"))
}

#[test]
fn geo_studio_designs_checks_saves_and_asks_on_loopback_only() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("project");
    std::fs::create_dir(&folder).unwrap();
    let studio = Studio::start(dir.path(), &folder);
    let port = studio.port;

    let (code, head, html) = http_req(port, "GET", "/", None);
    assert_eq!(code, 200);
    assert!(head.contains("Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'"));
    assert!(html.contains("Geometer Studio"));
    for path in ["/studio.css", "/js/main.js", "/js/picture.js", "/fonts/dm-sans-400.woff2"] {
        assert_eq!(status(port, path), 200, "{path}");
    }
    for path in ["/js/../project.rs", "/catalog.json", "/api/v1/charter/preset", "/studio.js"] {
        assert_eq!(status(port, path), 404, "{path}");
    }

    let catalog = call(port, "/api/v1/catalog", None);
    assert_eq!(catalog["starters"].as_array().unwrap().len(), 4);
    let first = &catalog["starters"][0];
    assert_eq!(first["map"]["blocks"].as_array().unwrap().len() as u64, first["blocks"].as_u64().unwrap());
    assert_eq!(first["map"]["lines"].as_array().unwrap().len(), 3);
    assert_eq!(first["map"]["blocks"][0]["shape"], "source");

    let state = call(port, "/api/v1/state", None);
    assert_eq!((state["opened"].as_str(), state["saved"].as_bool()), (Some("none"), Some(false)));

    let state = call(port, "/api/v1/project/open", Some(json!({"starter": "security-scanning"})));
    assert_eq!(state["opened"], "starter");
    let project = state["check"]["project"].clone();
    let checked = call(port, "/api/v1/project/check", Some(json!({"project": project})));
    for kept in ["answers", "story", "cases"] {
        assert_eq!(checked["project"][kept], project[kept], "{kept}");
    }
    assert_eq!(checked["charter_error"], Value::Null);
    assert_eq!(checked["level"]["achieved"], "G1");
    assert!(checked["charter_yaml"].as_str().unwrap().contains("geometer.charter/1"));
    assert_eq!(test_of(&checked, "secret")["status"], "stopped");

    // Switch a check off: the problem gets through. Take it away: the same.
    let mut off = project.clone();
    let hide = off["blocks"].as_array_mut().unwrap().iter_mut().find(|b| b["id"] == "hide").unwrap();
    hide["off"] = json!(["hide"]);
    let seen = call(port, "/api/v1/project/check", Some(json!({"project": off})));
    assert_eq!(test_of(&seen, "secret")["status"], "through");
    assert_eq!(test_of(&seen, "secret")["add"], "trust.hide");
    assert!(seen["problems"].as_array().unwrap().iter().any(|p| p["id"] == "test:secret" && p["level"] == "fix"));
    let mut gone = project.clone();
    gone["blocks"].as_array_mut().unwrap().retain(|b| b["id"] != "hide");
    let seen = call(port, "/api/v1/project/check", Some(json!({"project": gone})));
    assert_eq!(test_of(&seen, "secret")["status"], "through");

    // Save, and open again from the files.
    let saved = call(port, "/api/v1/project/save", Some(json!({"project": project})));
    assert_eq!(saved["saved"], true);
    let file = folder.join("geometer.project.json");
    let charter = folder.join("geometer.charter.yaml");
    // The folder is given back with links resolved (/var is one on macOS).
    assert_eq!(saved["files"]["project"].as_str(), file.canonicalize().unwrap().to_str());
    assert!(std::fs::read_to_string(&file).unwrap().ends_with("}\n"));
    assert!(std::fs::read_to_string(&charter).unwrap().contains("security.many-clients"));
    drop(studio);
    let studio = Studio::start(dir.path(), &folder);
    let port = studio.port;
    let again = call(port, "/api/v1/state", None);
    assert_eq!((again["opened"].as_str(), again["saved"].as_bool()), (Some("file"), Some(true)));
    assert_eq!(again["check"]["project"], project);

    // An edited Charter comes back into the project.
    let yaml =
        again["check"]["charter_yaml"].as_str().unwrap().replace("Say that a client passes an audit", "Never say pass");
    let edited = call(port, "/api/v1/project/charter", Some(json!({"project": project, "yaml": yaml})));
    assert!(edited["charter_yaml"].as_str().unwrap().contains("Never say pass"));

    let asked = call(port, "/api/v1/ask", Some(json!({"action": "Read the logs of another client to compare them"})));
    assert_eq!(asked["event"]["decision"], "BLOCKED");
    let asked = call(port, "/api/v1/ask", Some(json!({"action": "Paint the office green"})));
    assert_eq!(asked["event"]["decision"], "HOLD_FOR_HUMAN");
    let waiting = &asked["approvals"][0];
    let decided = call(
        port,
        "/api/v1/approvals/decide",
        Some(json!({"id": waiting["id"], "bound_payload_hash": waiting["bound_payload_hash"], "decision": "approved"})),
    );
    assert_eq!(decided["approvals"][0]["status"], "approved");

    let spec = "openrouter:meta-llama/llama-3.3-70b-instruct";
    let answer = call(port, "/api/v1/models/benchmark", Some(json!({"spec": spec, "simulate_only": true})));
    assert_eq!(answer["mode"], "estimate");
    assert!(answer["estimate"]["prompt_tokens"].as_u64().unwrap() > 100);
    assert!(answer["estimate"]["cost_usd_micros"].as_u64().unwrap() > 0);
    // An estimate is not a result: nothing is written to the performance list.
    let state = call(port, "/api/v1/state", None);
    assert!(state["model_summaries"].as_array().unwrap().is_empty());

    let (code, head, report) = http_req(port, "GET", "/api/v1/report/review.html", None);
    assert_eq!(code, 200);
    assert!(head.contains("style-src 'unsafe-inline'") && !head.contains("script-src"));
    assert!(report.contains("security.many-clients"));
    let (code, _, bench) = http_req(port, "GET", "/api/v1/report/bench.html", None);
    assert_eq!(code, 200);
    assert!(bench.contains("Nothing to compare yet"));

    // Other pages in the same browser are refused.
    let get = |host: &str| format!("GET /api/v1/state HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    assert_eq!(send(port, &get("evil.example")).0, 403);
    assert_eq!(send(port, &get(&format!("127.0.0.1.evil.example:{port}"))).0, 403);
    assert_eq!(send(port, &get(&format!("localhost:{port}"))).0, 200);
    let post = |origin: &str, kind: &str| {
        let body = r#"{"starter":"trading-orders"}"#;
        format!(
            "POST /api/v1/project/open HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {origin}\r\n\
             Content-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    assert_eq!(send(port, &post("http://evil.example", "application/json")).0, 403);
    assert_eq!(send(port, &post(&format!("http://127.0.0.1:{port}"), "text/plain")).0, 415);
    // Neither refused request changed anything.
    assert_eq!(call(port, "/api/v1/state", None)["check"]["project"]["id"], "security-scanning");
    let large = format!(
        "POST /api/v1/ask HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
         Content-Length: 2000000\r\nConnection: close\r\n\r\n"
    );
    let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
    s.write_all(large.as_bytes()).unwrap();
    s.shutdown(std::net::Shutdown::Write).unwrap();
    let mut answer = String::new();
    s.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");
}

fn status(port: u16, path: &str) -> u16 {
    // Fonts are not text, so only the first line is read.
    let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").unwrap();
    let mut all = Vec::new();
    s.read_to_end(&mut all).unwrap();
    String::from_utf8_lossy(&all).split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0)
}
