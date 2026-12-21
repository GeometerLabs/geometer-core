//! M6: the OTLP/JSON export read by a real OpenTelemetry Collector.
//!
//! Starts `otel/opentelemetry-collector-contrib` (pinned, open source) with an
//! OTLP/HTTP receiver and the file exporter, posts the export of a small
//! ledger (an allowed tool call with the provider's receipt, a call the Guard
//! held, a call the provider refused with 500, and a policy record), and checks
//! that the collector accepted it (HTTP 200) and re-emitted every span with its
//! events and attributes, and that it refuses a malformed body. Needs Docker;
//! ignored by default:
//! `cargo test -p geo-evidence --test otlp_live -- --ignored --nocapture`.
//! Removes only the container it started.

use geo_contracts::*;
use geo_evidence::custody::MemoryStore;
use geo_evidence::export::{self, ExportOptions};
use geo_evidence::{Access, Ledger, NewEntry};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

const IMAGE: &str = "otel/opentelemetry-collector-contrib:0.163.1";

fn decision(id: &str, outcome: GuardOutcome, dispatched: bool) -> GuardDecision {
    GuardDecision {
        id: Id::new(id).unwrap(),
        context: ExecutionContext::ProductionSession {
            tenant: Id::new("acme").unwrap(),
            deployment: Id::new("d").unwrap(),
            session: Id::new("s").unwrap(),
            policy_generation: 1,
        },
        mode: GuardMode::Enforce,
        principal: PrincipalContext {
            workload: Id::new("refund-agent").unwrap(),
            delegated_user: None,
            tenant: Some(Id::new("acme").unwrap()),
            issuer: None,
            scopes: vec![],
            authentication: Authentication::GatewayVerified,
        },
        tool: Id::new("payments").unwrap(),
        operation: "refund".into(),
        call: Digest::of(id.as_bytes()),
        arguments: Default::default(),
        policy: Digest::of(b"policy"),
        policy_version: 1,
        evaluations: vec![],
        evidence_age_ms: None,
        freshness_ms: None,
        outcome,
        enforced: true,
        dispatched,
        prevented: outcome != GuardOutcome::Allow,
        fail_cause: None,
        fail_action: None,
        approval: None,
        reservations: vec![],
        reasons: vec![],
        at_ms: 1_790_000_000_000,
    }
}

struct Container(String);
impl Drop for Container {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "-f", &self.0]).output();
    }
}

fn post(addr: &str, path: &str, body: &[u8]) -> std::io::Result<(u16, String)> {
    let mut s = std::net::TcpStream::connect(addr)?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    write!(
        s,
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    s.write_all(body)?;
    let mut out = String::new();
    s.read_to_string(&mut out)?;
    let code = out.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    Ok((code, out))
}

#[test]
#[ignore]
fn an_opentelemetry_collector_accepts_and_re_emits_the_export() {
    // A small ledger with tool calls of each kind.
    let d = tempfile::tempdir().unwrap();
    let l = Ledger::open_with_store(d.path(), Arc::new(MemoryStore::new())).unwrap();
    let t = "acme";
    let put = |kind, subject: &str, bt: &str, body: String| {
        l.append(t, NewEntry::new(kind, subject, bt, body).at(1_790_000_000_000)).unwrap();
    };
    put(EvidenceKind::ObservedFact, "policy:p1", "PolicyScope", r#"{"mode":"enforce","rules":[]}"#.into());
    let ok = decision("gd-1", GuardOutcome::Allow, true);
    put(EvidenceKind::GuardDecision, "gd-1", "GuardDecision", String::from_utf8(ok.encode()).unwrap());
    put(EvidenceKind::ObservedFact, "gd-1", "GuardDispatch", r#"{"decision":"gd-1"}"#.into());
    put(EvidenceKind::ProviderReceipt, "gd-1", "ProviderReceipt", r#"{"decision":"gd-1","status":200}"#.into());
    let held = decision("gd-2", GuardOutcome::Hold, false);
    put(EvidenceKind::GuardDecision, "gd-2", "GuardDecision", String::from_utf8(held.encode()).unwrap());
    let refused = decision("gd-3", GuardOutcome::Allow, true);
    put(EvidenceKind::GuardDecision, "gd-3", "GuardDecision", String::from_utf8(refused.encode()).unwrap());
    put(EvidenceKind::ObservedFact, "gd-3", "GuardDispatch", r#"{"decision":"gd-3"}"#.into());
    put(EvidenceKind::ObservedFact, "gd-3", "ProviderReply", r#"{"decision":"gd-3","status":500}"#.into());
    let pack = export::pack(&l, &Access::Operator, t, &ExportOptions::default()).unwrap();
    let body = serde_json::to_vec(&export::otlp(&pack)).unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let sent_spans = sent["resourceSpans"][0]["scopeSpans"][0]["spans"].as_array().unwrap().clone();
    let sent_ids: BTreeSet<String> = sent_spans.iter().map(|s| s["spanId"].as_str().unwrap().to_string()).collect();
    assert_eq!(sent_ids.len(), 4);

    // The collector: OTLP/HTTP in, the file exporter out.
    let work = tempfile::tempdir().unwrap();
    let out = work.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o777)).unwrap();
    }
    let cfg = work.path().join("config.yaml");
    std::fs::write(
        &cfg,
        "receivers:\n  otlp:\n    protocols:\n      http:\n        endpoint: 0.0.0.0:4318\nexporters:\n  file:\n    path: /out/traces.json\n    flush_interval: 1s\nservice:\n  pipelines:\n    traces:\n      receivers: [otlp]\n      exporters: [file]\n",
    )
    .unwrap();
    let name = format!("geo-otlp-{}", std::process::id());
    let run = Command::new("docker")
        .args(["run", "-d", "--name", &name, "-p", "127.0.0.1::4318"])
        .arg("-v")
        .arg(format!("{}:/etc/otelcol-contrib/config.yaml:ro", cfg.display()))
        .arg("-v")
        .arg(format!("{}:/out", out.display()))
        .args([IMAGE, "--config=/etc/otelcol-contrib/config.yaml"])
        .output()
        .expect("docker");
    assert!(run.status.success(), "docker run: {}", String::from_utf8_lossy(&run.stderr));
    let _c = Container(name.clone());
    let port =
        String::from_utf8(Command::new("docker").args(["port", &name, "4318/tcp"]).output().unwrap().stdout).unwrap();
    let addr = port.lines().next().expect("a published port").trim().to_string();

    // Wait until the receiver answers, then send the export.
    let start = Instant::now();
    let (code, resp) = loop {
        match post(&addr, "/v1/traces", &body) {
            Ok(r) if r.0 != 0 => break r,
            _ if start.elapsed() > Duration::from_secs(60) => {
                let logs = Command::new("docker").args(["logs", &name]).output().unwrap();
                panic!("the collector did not answer: {}", String::from_utf8_lossy(&logs.stderr));
            }
            _ => std::thread::sleep(Duration::from_millis(500)),
        }
    };
    assert_eq!(code, 200, "the collector refused the export: {resp}");
    // A malformed body is refused: the receiver really parses what it is given.
    let (bad, _) =
        post(&addr, "/v1/traces", br#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"zz"}]}]}]}"#).unwrap();
    assert_eq!(bad, 400, "a malformed trace must be refused");

    // The file exporter re-emits what it accepted.
    let file = out.join("traces.json");
    let start = Instant::now();
    let emitted: Vec<serde_json::Value> = loop {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let lines: Vec<serde_json::Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        let n: usize = lines
            .iter()
            .flat_map(|l| l["resourceSpans"].as_array().cloned().unwrap_or_default())
            .flat_map(|r| r["scopeSpans"].as_array().cloned().unwrap_or_default())
            .map(|s| s["spans"].as_array().map_or(0, |a| a.len()))
            .sum();
        if n >= sent_ids.len() {
            break lines;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "the collector wrote {n} spans: {text}");
        std::thread::sleep(Duration::from_millis(500));
    };
    let spans: Vec<serde_json::Value> = emitted
        .iter()
        .flat_map(|l| l["resourceSpans"].as_array().cloned().unwrap_or_default())
        .flat_map(|r| r["scopeSpans"].as_array().cloned().unwrap_or_default())
        .flat_map(|s| s["spans"].as_array().cloned().unwrap_or_default())
        .collect();
    let ids: BTreeSet<String> = spans.iter().map(|s| s["spanId"].as_str().unwrap_or("").to_lowercase()).collect();
    assert_eq!(ids, sent_ids, "every span came back out");
    let attr = |s: &serde_json::Value, k: &str| -> Option<String> {
        s["attributes"].as_array()?.iter().find(|a| a["key"] == k).and_then(|a| {
            a["value"]["stringValue"]
                .as_str()
                .map(str::to_string)
                .or_else(|| a["value"]["intValue"].as_str().map(str::to_string))
        })
    };
    let tools: Vec<&serde_json::Value> = spans.iter().filter(|s| s["name"] == "execute_tool payments").collect();
    assert_eq!(tools.len(), 3);
    for s in &tools {
        assert_eq!(attr(s, "gen_ai.operation.name").as_deref(), Some("execute_tool"));
        assert_eq!(attr(s, "gen_ai.tool.name").as_deref(), Some("payments"));
    }
    let failed = spans.iter().find(|s| attr(s, "geometer.subject").as_deref() == Some("gd-3")).unwrap();
    assert_eq!(attr(failed, "error.type").as_deref(), Some("500"));
    assert_eq!(failed["status"]["code"], 2);
    let events: usize = spans.iter().map(|s| s["events"].as_array().map_or(0, |a| a.len())).sum();
    assert_eq!(events, pack.entries.len(), "one event per entry");
    let policy = spans.iter().find(|s| s["name"] == "PolicyScope").unwrap();
    assert!(attr(policy, "gen_ai.operation.name").is_none(), "only tool calls are labelled GenAI");
    let resource = &emitted[0]["resourceSpans"][0]["resource"];
    assert!(resource.to_string().contains("geometer-evidence"));
    println!("collector {IMAGE} accepted {} spans and {events} events and re-emitted them", ids.len());
    if let Ok(dir) = std::env::var("GEO_QUAL_RUN_DIR") {
        let r = serde_json::json!({"cases": [{"id": "otlp-collector-roundtrip", "outcome": "pass",
            "detail": format!("{IMAGE}: HTTP 200 for the export, 400 for a malformed body; {} spans and {events} events re-emitted by the file exporter with their GenAI and Geometer attributes", ids.len())}]});
        std::fs::write(std::path::Path::new(&dir).join("report.json"), serde_json::to_vec_pretty(&r).unwrap()).unwrap();
    }
}
