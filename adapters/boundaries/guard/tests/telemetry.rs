//! Logs, metrics and the audit trail (ADR-0052 slice 5): a decision moves the right counter, `/metrics` is scraped on
//! the health port, no argument value reaches a metric or a log line, and admin sign-ins that fail are recorded.

mod harness;
use geo_contracts::Canon;
use harness::*;
use serde_json::json;

const MARK: &str = "SECRETMARK-4711";

fn started(d: &str) -> G {
    let mut o = Opts::new("enforce", d, bundle(BundleOpts::default()));
    o.tweak = Some(Box::new(|c| {
        c.health_listen = Some("127.0.0.1:0".into());
        c.log_format = Some("json".into());
    }));
    let g = start(o);
    g.guard.telemetry.capture_logs();
    g
}

fn scrape(g: &G) -> (u16, String) {
    let r = send(g.health.as_ref().unwrap(), "GET", "/metrics", &[], None).unwrap();
    (r.status, String::from_utf8_lossy(&r.body).to_string())
}

#[test]
fn a_decision_moves_the_right_counter_and_is_scraped_on_the_health_port() {
    let d = double();
    let g = started(&d);
    let c = |outcome: &str, op: &str| {
        g.guard.telemetry.counter("geo_guard.decisions", &[("outcome", outcome), ("operation", op)])
    };
    assert_eq!(c("allow", "refund"), 0);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1")).status, 200);
    assert_eq!((c("allow", "refund"), c("deny", "refund"), c("hold", "refund")), (1, 0, 0));
    // A large refund is held, a mail to an unlisted recipient is denied.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "80.00", "rr-2")).status, 202);
    assert_eq!(c("hold", "refund"), 1);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": format!("{MARK}@bad.example")})).status, 403);
    assert_eq!(c("deny", "send"), 1);
    let (status, text) = scrape(&g);
    assert_eq!(status, 200);
    assert!(text.contains("geo_guard_decisions_total{outcome=\"allow\",operation=\"refund\"} 1"), "{text}");
    assert!(text.contains("geo_guard_decisions_total{outcome=\"hold\",operation=\"refund\"} 1"), "{text}");
    assert!(text.contains("geo_guard_held_approvals 1"), "{text}");
    assert!(text.contains("geo_guard_reconcile_backlog 0"), "{text}");
    assert!(text.contains("http_server_request_duration_seconds_count{http_response_status_code=\"200\"}"), "{text}");
    for phase in ["decide", "admit", "send", "settle"] {
        assert!(
            text.contains(&format!("geo_guard_phase_duration_seconds_count{{phase=\"{phase}\"}}")),
            "{phase}: {text}"
        );
    }
}

#[test]
fn no_argument_value_appears_in_metrics_or_logs() {
    let d = double();
    let g = started(&d);
    let bad = json!({"to": format!("{MARK}@bad.example"), "order_id": MARK, "note": MARK});
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &bad).status, 403);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", MARK)).status, 200);
    let (_, text) = scrape(&g);
    let logs = g.guard.telemetry.captured_logs();
    assert!(logs.len() >= 2, "one line per decision: {logs:?}");
    assert!(!text.contains(MARK), "{text}");
    for l in &logs {
        assert!(!l.contains(MARK), "{l}");
        let v: serde_json::Value = serde_json::from_str(l).expect("each line is JSON");
        assert_eq!(v["event"], "decision");
    }
    let denied = logs
        .iter()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|v| v["outcome"] == "deny")
        .unwrap();
    assert_eq!(denied["operation"], "send");
    assert!(denied["rules"].to_string().contains("mail-allowed-recipients"), "{denied}");
    assert!(g.last().arguments.len() <= 4);
}

#[test]
fn a_refused_admin_sign_in_is_recorded_with_its_source() {
    let d = double();
    let g = started(&d);
    for _ in 0..3 {
        let r = send(&g.admin, "GET", "/admin/status", &[("Authorization", "Bearer not-a-credential")], None).unwrap();
        assert_eq!(r.status, 401);
    }
    assert_eq!(g.guard.telemetry.counter("geo_guard.admin_sign_in_refused", &[]), 3);
    // Reads of approvals and exports are control entries of the evidence ledger.
    let _ = admin_get(&g, "/admin/approvals");
    let out = g.dir.join("bk");
    let _ = admin_post(&g, "/admin/backup", &json!({"to": out.display().to_string()}));
    let l = g.ledger();
    let p = geo_evidence::export::pack(&l, &geo_evidence::Access::Operator, TENANT, &Default::default()).unwrap();
    let all = p.entries.iter().map(|e| format!("{} {:?}", e.subject, e.body_type)).collect::<Vec<_>>().join("\n")
        + &String::from_utf8(p.encode()).unwrap();
    for want in ["control:admin_sign_in_refused", "127.0.0.1", "control:approvals_read", "control:export_requested"] {
        assert!(all.contains(want), "{want} missing from the ledger: {}", &all[..all.len().min(400)]);
    }
    assert_eq!(
        p.entries.iter().filter(|e| e.subject == "control:admin_sign_in_refused").count(),
        1,
        "one entry per source per minute"
    );
}

/// Optional (Docker): a real OpenTelemetry Collector scrapes `/metrics` with its Prometheus receiver and re-emits the
/// metrics through the file exporter. The image is the one R16-otlp-collector pins. Ignored by default:
/// `cargo test -p geo-guard --test telemetry -- --ignored --nocapture`. Removes only the container it started.
#[test]
#[ignore]
fn an_opentelemetry_collector_scrapes_the_metrics() {
    use std::process::Command;
    let d = double();
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    o.tweak = Some(Box::new(|c| c.health_listen = Some("0.0.0.0:0".into())));
    let g = start(o);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1")).status, 200);
    let port = g.health.as_ref().unwrap().rsplit(':').next().unwrap().to_string();
    let work = tempfile::tempdir().unwrap();
    let out = work.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o777)).unwrap();
    }
    let cfg = work.path().join("config.yaml");
    std::fs::write(
        &cfg,
        format!("receivers:\n  prometheus:\n    config:\n      scrape_configs:\n        - job_name: guard\n          scrape_interval: 1s\n          static_configs:\n            - targets: ['host.docker.internal:{port}']\nexporters:\n  file:\n    path: /out/metrics.json\n    flush_interval: 1s\nservice:\n  pipelines:\n    metrics:\n      receivers: [prometheus]\n      exporters: [file]\n"),
    )
    .unwrap();
    let name = format!("geo-guard-otel-{}", std::process::id());
    struct Rm(String);
    impl Drop for Rm {
        fn drop(&mut self) {
            let _ = Command::new("docker").args(["rm", "-f", &self.0]).output();
        }
    }
    let _rm = Rm(name.clone());
    let run = Command::new("docker")
        .args(["run", "-d", "--name", &name])
        .arg("-v")
        .arg(format!("{}:/etc/otelcol-contrib/config.yaml:ro", cfg.display()))
        .arg("-v")
        .arg(format!("{}:/out", out.display()))
        .args(["otel/opentelemetry-collector-contrib:0.163.1", "--config=/etc/otelcol-contrib/config.yaml"])
        .output()
        .expect("docker");
    assert!(run.status.success(), "docker run: {}", String::from_utf8_lossy(&run.stderr));
    let file = out.join("metrics.json");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut text = String::new();
    while std::time::Instant::now() < deadline {
        text = std::fs::read_to_string(&file).unwrap_or_default();
        if text.contains("geo_guard_decisions_total") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    assert!(text.contains("geo_guard_decisions_total"), "the collector did not receive the metrics: {text}");
    assert!(text.contains("http_server_request_duration_seconds"), "{text}");
    assert!(!text.contains("tok-py"));
}
