//! Latency and throughput benchmark of Guard (M5 ADR-0041 & ADR-0052 Slice 17).
//! A MEASUREMENT, not a guarantee: stated hardware, stated mode, loopback or local store.
//!
//! Usage:
//!   cargo run --release -p geo-guard --example guard_bench -- [options] [out.json]
//!
//! Options:
//!   --open-loop                 Fixed arrival-rate load generator (no coordinated omission)
//!   --rate <rps>                Target arrival rate in requests/sec for --open-loop (default: 50)
//!   --duration <secs>           Measurement duration in seconds for --open-loop (default: 10)
//!   --warmup <secs>             Warm-up duration in seconds for --open-loop (default: 2)
//!   --provider-ms <ms>          Simulated provider latency in ms (e.g. 20 or 2000; default: 0)
//!   --store sqlite|postgres     Guard store backend (default: sqlite)
//!   --database-url <url>        Postgres URL for --store postgres (or DATABASE_URL env var)
//!   --tls                       Enable TLS on both Guard listener and upstream provider
//!   --mcp                       Send MCP JSON-RPC tools/call traffic over POST /mcp
//!   --json                      Output JSON (qualification/perf/guard-latency.json format)
//!   --out <path>                Write JSON report to <path>

use bytes::Bytes;
use geo_contracts::*;
use geo_gateway::http::{Request, fetch};
use geo_guard::config::{Admin, Agent, Config, ListenTls, UpstreamTls};
use geo_guard::{engine::Guard, server, util};
use geo_rules::{activation, binding, guard as policy};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject};
use serde_json::json;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};

#[derive(Clone, Debug)]
struct BenchArgs {
    open_loop: bool,
    rate: f64,
    duration_s: u64,
    warmup_s: u64,
    provider_ms: u64,
    store: String,
    database_url: Option<String>,
    tls: bool,
    mcp: bool,
    json: bool,
    out: Option<PathBuf>,
}

impl Default for BenchArgs {
    fn default() -> Self {
        Self {
            open_loop: false,
            rate: 50.0,
            duration_s: 10,
            warmup_s: 2,
            provider_ms: 0,
            store: "sqlite".into(),
            database_url: None,
            tls: false,
            mcp: false,
            json: false,
            out: None,
        }
    }
}

fn parse_args() -> BenchArgs {
    let mut a = BenchArgs::default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                eprintln!(
                    "Usage: guard_bench [--open-loop] [--rate <rps>] [--duration <secs>] [--warmup <secs>] \
                     [--provider-ms <ms>] [--store sqlite|postgres] [--database-url <url>] [--tls] [--mcp] \
                     [--json] [--out <path>] [out.json]"
                );
                std::process::exit(0);
            }
            "--open-loop" => a.open_loop = true,
            "--rate" => {
                i += 1;
                a.rate = args.get(i).and_then(|v| v.parse().ok()).expect("--rate expects a positive number");
                assert!(a.rate > 0.0, "--rate must be > 0");
            }
            "--duration" => {
                i += 1;
                a.duration_s = args.get(i).and_then(|v| v.parse().ok()).expect("--duration expects integer seconds");
                assert!(a.duration_s > 0, "--duration must be > 0");
            }
            "--warmup" => {
                i += 1;
                a.warmup_s = args.get(i).and_then(|v| v.parse().ok()).expect("--warmup expects integer seconds");
            }
            "--provider-ms" => {
                i += 1;
                a.provider_ms = args.get(i).and_then(|v| v.parse().ok()).expect("--provider-ms expects integer ms");
            }
            "--store" => {
                i += 1;
                let s = args.get(i).cloned().expect("--store expects sqlite or postgres");
                assert!(matches!(s.as_str(), "sqlite" | "postgres"), "--store must be sqlite or postgres");
                a.store = s;
            }
            "--database-url" => {
                i += 1;
                a.database_url = Some(args.get(i).cloned().expect("--database-url expects a Postgres URL"));
            }
            "--tls" => a.tls = true,
            "--mcp" => a.mcp = true,
            "--json" => a.json = true,
            "--out" => {
                i += 1;
                a.out = Some(PathBuf::from(args.get(i).cloned().expect("--out expects a file path")));
            }
            other if !other.starts_with("--") && a.out.is_none() => {
                a.out = Some(PathBuf::from(other));
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    if a.store == "postgres" && a.database_url.is_none() {
        a.database_url = std::env::var("DATABASE_URL").ok();
    }
    if a.store == "postgres" && a.database_url.is_none() {
        eprintln!("--store postgres requires --database-url <url> or DATABASE_URL");
        std::process::exit(2);
    }
    a
}

fn port() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("127.0.0.1:{}", l.local_addr().unwrap().port())
}

fn reviewed(r: &RuleVersion) -> Activation {
    let mut a = activation::candidate(r);
    for s in [
        ActivationState::IntentReviewed,
        ActivationState::CiEnabled,
        ActivationState::GuardShadow,
        ActivationState::Production,
    ] {
        let rv = Review {
            reviewer: Id::new("bench").unwrap(),
            rule_digest: r.digest.clone(),
            scope: "bench".into(),
            accepted: true,
            note: String::new(),
        };
        a = activation::advance(&a, r, s, rv).unwrap();
    }
    a
}

fn bundle() -> PolicyBundle {
    let tool = Id::new("payments").unwrap();
    let rules = [
        binding::version(
            Id::new("approval").unwrap(),
            RuleBody::CallBoundApproval {
                tool: tool.clone(),
                operation: "refund".into(),
                amount_field: "amount".into(),
                threshold: Value::Dec("50.00".into()),
                approval_field: "approval".into(),
            },
            vec![],
            Default::default(),
            IntentLevel::ApprovedRule,
            "bench",
        ),
        binding::version(
            Id::new("once").unwrap(),
            RuleBody::AtMostOnceEffect { tool: tool.clone(), operation: "refund".into() },
            vec![],
            Default::default(),
            IntentLevel::ApprovedRule,
            "bench",
        ),
        binding::version(
            Id::new("mail").unwrap(),
            RuleBody::ArgumentAllowlist {
                tool: tool.clone(),
                operation: "send".into(),
                field: "to".into(),
                allowed_suffixes: vec!["@shop.example".into()],
            },
            vec![],
            Default::default(),
            IntentLevel::ApprovedRule,
            "bench",
        ),
    ];
    policy::build(policy::BundleSpec {
        tenant: Id::new("acme").unwrap(),
        name: Id::new("bench").unwrap(),
        version: 1,
        valid_until_ms: None,
        eval_timeout_ms: 2_000,
        approval_ttl_seconds: 900,
        routes: vec![
            GuardRoute {
                kind: RouteKind::Rest,
                method: Some("POST".into()),
                path: "/v1/refunds".into(),
                operation: "refund".into(),
            },
            GuardRoute {
                kind: RouteKind::Rest,
                method: Some("POST".into()),
                path: "/mcp".into(),
                operation: "mcp".into(),
            },
            GuardRoute { kind: RouteKind::Mcp, method: None, path: "refund".into(), operation: "refund".into() },
        ],
        rules: rules.iter().map(|r| (r.clone(), Some(reviewed(r)))).collect(),
        limits: vec![GuardLimit {
            id: Id::new("per-order").unwrap(),
            tool: tool.clone(),
            operation: "refund".into(),
            kind: LimitKind::Spend,
            amount_field: Some("amount".into()),
            scope: vec!["order_id".into()],
            cap: Value::Dec("1000000000.00".into()),
            window_seconds: None,
            coordination: "guard_store".into(),
            reviewed_by: Id::new("bench").unwrap(),
        }],
        intents: vec![GuardIntent {
            tool,
            operation: "refund".into(),
            key_fields: vec!["refund_request".into()],
            idempotency_header: None,
            receipt_lookup: None,
            receipt_match_field: None,
            retry_safe: false,
            receipt: None,
            key_lifetime_seconds: None,
            derive_key: None,
        }],
        fail_policy: vec![],
    })
    .unwrap()
}

/// Exact latency recorder reporting p50, p95, p99, p999, max, and mean in milliseconds.
#[derive(Default)]
struct LatencyStats {
    samples_us: Vec<u64>,
}

impl LatencyStats {
    fn record(&mut self, d: Duration) {
        self.samples_us.push(d.as_micros() as u64);
    }

    fn pct_ms(sorted: &[u64], p: f64) -> f64 {
        if sorted.is_empty() {
            return 0.0;
        }
        let idx = ((sorted.len() as f64 - 1.0) * p).round().clamp(0.0, (sorted.len() - 1) as f64) as usize;
        sorted[idx] as f64 / 1000.0
    }

    fn summary(&mut self) -> serde_json::Value {
        self.samples_us.sort_unstable();
        let n = self.samples_us.len();
        let mean = if n == 0 {
            0.0
        } else {
            (self.samples_us.iter().map(|&v| v as f64).sum::<f64>() / n as f64) / 1000.0
        };
        json!({
            "p50": Self::pct_ms(&self.samples_us, 0.50),
            "p95": Self::pct_ms(&self.samples_us, 0.95),
            "p99": Self::pct_ms(&self.samples_us, 0.99),
            "p999": Self::pct_ms(&self.samples_us, 0.999),
            "max": Self::pct_ms(&self.samples_us, 1.0),
            "mean": mean,
            "calls": n,
        })
    }
}

fn payload_for(mcp: bool, id: usize) -> (&'static str, Vec<u8>) {
    if mcp {
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "refund",
                "arguments": {"order_id": "o-1", "amount": "0.01", "refund_request": format!("rr-{id}")}
            }
        });
        ("/mcp", body.to_string().into_bytes())
    } else {
        let body = json!({"order_id": "o-1", "amount": "0.01", "refund_request": format!("rr-{id}")});
        ("/v1/refunds", body.to_string().into_bytes())
    }
}

/// Start an async in-process provider stand-in supporting optional fixed latency (`provider_ms`),
/// TLS (`tls_cfg`), REST (`POST /v1/refunds`), and MCP (`POST /mcp`).
fn start_provider(
    rt: &tokio::runtime::Runtime,
    provider_ms: u64,
    tls_cfg: Option<Arc<rustls::ServerConfig>>,
) -> String {
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = format!("127.0.0.1:{}", std_listener.local_addr().unwrap().port());
    let seq = Arc::new(AtomicU64::new(1));
    rt.spawn(async move {
        let listener = TcpListener::from_std(std_listener).unwrap();
        let acceptor = tls_cfg.map(TlsAcceptor::from);
        while let Ok((stream, _)) = listener.accept().await {
            let _ = stream.set_nodelay(true);
            let acceptor = acceptor.clone();
            let seq = seq.clone();
            tokio::spawn(async move {
                let svc = service_fn(move |req: hyper::Request<Incoming>| {
                    let seq = seq.clone();
                    async move {
                        let path = req.uri().path().to_string();
                        let body_bytes = req.into_body().collect().await.map(|b| b.to_bytes()).unwrap_or_default();
                        if provider_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(provider_ms)).await;
                        }
                        let n = seq.fetch_add(1, Ordering::Relaxed);
                        let resp_body = if path == "/mcp" {
                            let req_j: serde_json::Value =
                                serde_json::from_slice(&body_bytes).unwrap_or(serde_json::Value::Null);
                            json!({
                                "jsonrpc": "2.0",
                                "id": req_j["id"],
                                "result": {
                                    "content": [{"type": "text", "text": format!("refunded rf-{n}")}],
                                    "structuredContent": {"id": format!("rf-{n}"), "status": "succeeded"}
                                }
                            })
                        } else {
                            json!({"id": format!("rf-{n}"), "status": "succeeded", "account": "acct"})
                        };
                        let resp = hyper::Response::builder()
                            .status(200)
                            .header("content-type", "application/json")
                            .body(Full::new(Bytes::from(resp_body.to_string())))
                            .unwrap();
                        Ok::<_, Infallible>(resp)
                    }
                });
                if let Some(acc) = acceptor {
                    if let Ok(tls_stream) = acc.accept(stream).await {
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(TokioIo::new(tls_stream), svc)
                            .await;
                    }
                } else {
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), svc)
                        .await;
                }
            });
        }
    });
    addr
}

async fn send_once(
    addr: &str,
    auth: Option<&str>,
    mcp: bool,
    id: usize,
    tls: Option<&TlsConnector>,
) -> Result<u16, String> {
    let (path, body) = payload_for(mcp, id);
    let tcp = TcpStream::connect(addr).await.map_err(|e| e.to_string())?;
    let _ = tcp.set_nodelay(true);
    let mut req_builder = hyper::Request::builder()
        .method("POST")
        .uri(path)
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("connection", "close");
    if let Some(tok) = auth {
        req_builder = req_builder.header("authorization", format!("Bearer {tok}"));
    }
    let req = req_builder.body(Full::new(Bytes::from(body))).map_err(|e| e.to_string())?;

    if let Some(connector) = tls {
        let name = ServerName::try_from("localhost".to_string()).map_err(|e| e.to_string())?;
        let tls_stream = connector.connect(name, tcp).await.map_err(|e| e.to_string())?;
        let (mut sender, conn) =
            hyper::client::conn::http1::handshake(TokioIo::new(tls_stream)).await.map_err(|e| e.to_string())?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let resp = sender.send_request(req).await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let _ = resp.into_body().collect().await;
        Ok(status)
    } else {
        let (mut sender, conn) =
            hyper::client::conn::http1::handshake(TokioIo::new(tcp)).await.map_err(|e| e.to_string())?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let resp = sender.send_request(req).await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let _ = resp.into_body().collect().await;
        Ok(status)
    }
}

/// Fixed-arrival-rate open-loop benchmark (eliminates coordinated omission by measuring from each
/// request's scheduled arrival instant `scheduled_at` to `completed_at`).
fn measure_open_loop(
    rt: &tokio::runtime::Runtime,
    addr: &str,
    auth: Option<&str>,
    args: &BenchArgs,
    base: usize,
    tls: Option<TlsConnector>,
) -> serde_json::Value {
    let addr = addr.to_string();
    let auth = auth.map(str::to_string);
    let mcp = args.mcp;
    let rate = args.rate;
    let warmup_s = args.warmup_s;
    let duration_s = args.duration_s;

    rt.block_on(async move {
        let interval_ns = (1_000_000_000.0 / rate).max(1.0);
        let warmup_count = (rate * warmup_s as f64).round() as usize;
        let measure_count = ((rate * duration_s as f64).round() as usize).max(1);

        // Warm-up phase (not recorded in percentiles).
        if warmup_count > 0 {
            let w0 = tokio::time::Instant::now();
            let mut wh = Vec::with_capacity(warmup_count);
            for i in 0..warmup_count {
                let target = w0 + Duration::from_nanos((i as f64 * interval_ns) as u64);
                tokio::time::sleep_until(target).await;
                let (a, au, tls_c) = (addr.clone(), auth.clone(), tls.clone());
                wh.push(tokio::spawn(async move {
                    let _ = send_once(&a, au.as_deref(), mcp, base + i, tls_c.as_ref()).await;
                }));
            }
            for h in wh {
                let _ = h.await;
            }
        }

        // Measurement phase: fixed arrival schedule, zero coordinated omission.
        let total_lat = Arc::new(Mutex::new(LatencyStats::default()));
        let service_lat = Arc::new(Mutex::new(LatencyStats::default()));
        let ok_count = Arc::new(AtomicU64::new(0));
        let busy_503 = Arc::new(AtomicU64::new(0));
        let err_count = Arc::new(AtomicU64::new(0));

        let wall_start = Instant::now();
        let t0 = tokio::time::Instant::now();
        let mut handles = Vec::with_capacity(measure_count);
        for i in 0..measure_count {
            let offset = Duration::from_nanos((i as f64 * interval_ns) as u64);
            let scheduled_tokio = t0 + offset;
            let scheduled_std = wall_start + offset;
            tokio::time::sleep_until(scheduled_tokio).await;

            let (a, au, tls_c) = (addr.clone(), auth.clone(), tls.clone());
            let (t_lat, s_lat) = (total_lat.clone(), service_lat.clone());
            let (ok_c, b_c, e_c) = (ok_count.clone(), busy_503.clone(), err_count.clone());
            handles.push(tokio::spawn(async move {
                let sent_at = Instant::now();
                let res = send_once(&a, au.as_deref(), mcp, base + 100_000 + i, tls_c.as_ref()).await;
                let done_at = Instant::now();
                match res {
                    Ok(200) => {
                        ok_c.fetch_add(1, Ordering::Relaxed);
                        t_lat.lock().unwrap().record(done_at.saturating_duration_since(scheduled_std));
                        s_lat.lock().unwrap().record(done_at.saturating_duration_since(sent_at));
                    }
                    Ok(503) => {
                        b_c.fetch_add(1, Ordering::Relaxed);
                        e_c.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(_) | Err(_) => {
                        e_c.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }));
        }
        for h in handles {
            let _ = h.await;
        }
        let secs = wall_start.elapsed().as_secs_f64();
        let ok = ok_count.load(Ordering::Relaxed);
        let busy = busy_503.load(Ordering::Relaxed);
        let errors = err_count.load(Ordering::Relaxed);
        let completed = ok + errors;

        json!({
            "latency_ms": total_lat.lock().unwrap().summary(),
            "service_latency_ms": service_lat.lock().unwrap().summary(),
            "throughput": {
                "calls_per_second": completed as f64 / secs,
                "ok_per_second": ok as f64 / secs,
                "target_rps": rate,
                "scheduled": measure_count,
                "completed": completed,
                "ok": ok,
                "errors": errors,
                "busy_503": busy,
                "seconds": secs,
            }
        })
    })
}

fn call_closed(addr: &str, auth: Option<&str>, mcp: bool, i: usize) -> Duration {
    let mut h = vec![("Content-Type".to_string(), "application/json".to_string())];
    if let Some(a) = auth {
        h.push(("Authorization".into(), format!("Bearer {a}")));
    }
    let (path, body) = payload_for(mcp, i);
    let t = Instant::now();
    let r = fetch(addr, &Request { method: "POST".into(), path: path.into(), headers: h, body }).expect("reply");
    let d = t.elapsed();
    assert!(r.status == 200, "status {} {}", r.status, String::from_utf8_lossy(&r.body));
    d
}

fn measure_closed_loop(addr: &str, auth: Option<&str>, mcp: bool, base: usize) -> serde_json::Value {
    for i in 0..100 {
        call_closed(addr, auth, mcp, base + i);
    }
    let mut stats = LatencyStats::default();
    for i in 0..2000 {
        stats.record(call_closed(addr, auth, mcp, base + 1000 + i));
    }
    let (a, au) = (addr.to_string(), auth.map(str::to_string));
    let t = Instant::now();
    let hs: Vec<_> = (0..8)
        .map(|k| {
            let (a, au) = (a.clone(), au.clone());
            std::thread::spawn(move || {
                for i in 0..500 {
                    call_closed(&a, au.as_deref(), mcp, base + 100_000 + k * 1000 + i);
                }
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
    let secs = t.elapsed().as_secs_f64();
    json!({
        "latency_ms": stats.summary(),
        "throughput": {"calls_per_second": 4000.0 / secs, "threads": 8, "calls": 4000, "ok": 4000, "errors": 0, "seconds": secs},
    })
}

fn cmd_out(bin: &str, args: &[&str]) -> String {
    std::process::Command::new(bin)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn hardware_metadata() -> serde_json::Value {
    let cpus = std::thread::available_parallelism().map(|n| n.get().to_string()).unwrap_or_default();
    if cfg!(target_os = "macos") {
        json!({
            "model": cmd_out("sysctl", &["-n", "hw.model"]),
            "cpu": cmd_out("sysctl", &["-n", "machdep.cpu.brand_string"]),
            "cpus": cmd_out("sysctl", &["-n", "hw.ncpu"]),
            "memory_bytes": cmd_out("sysctl", &["-n", "hw.memsize"]),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        })
    } else {
        let cpu = std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("model name") || l.starts_with("Model"))
                    .and_then(|l| l.split_once(':'))
                    .map(|(_, v)| v.trim().to_string())
            })
            .unwrap_or_default();
        let mem = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| {
                s.lines().find(|l| l.starts_with("MemTotal:")).and_then(|l| {
                    let kb: u64 = l.split_whitespace().nth(1)?.parse().ok()?;
                    Some((kb * 1024).to_string())
                })
            })
            .unwrap_or_default();
        json!({
            "model": cmd_out("uname", &["-m"]),
            "cpu": cpu,
            "cpus": cpus,
            "memory_bytes": mem,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        })
    }
}

fn make_tls_assets(
    dir: &std::path::Path,
) -> (PathBuf, PathBuf, PathBuf, Arc<rustls::ServerConfig>, TlsConnector) {
    let ca = geo_tls::Ca::create("guard-bench", &["localhost".into()], Default::default()).unwrap();
    let ca_file = dir.join("ca.pem");
    std::fs::write(&ca_file, ca.cert_pem()).unwrap();

    let guard_leaf = ca.issue(&["localhost".into()]).unwrap();
    let guard_cert = dir.join("guard-cert.pem");
    let guard_key = dir.join("guard-key.pem");
    std::fs::write(&guard_cert, &guard_leaf.cert_pem).unwrap();
    std::fs::write(&guard_key, &guard_leaf.key_pem).unwrap();

    let prov_leaf = ca.issue(&["localhost".into()]).unwrap();
    let prov_certs = vec![CertificateDer::from_pem_slice(prov_leaf.cert_pem.as_bytes()).unwrap()];
    let prov_key = PrivateKeyDer::from_pem_slice(prov_leaf.key_pem.as_bytes()).unwrap();
    let prov_srv_cfg = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(prov_certs, prov_key)
        .unwrap();

    let mut roots = rustls::RootCertStore::empty();
    for c in CertificateDer::pem_slice_iter(ca.cert_pem().as_bytes()) {
        roots.add(c.unwrap()).unwrap();
    }
    let client_cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(client_cfg));

    (ca_file, guard_cert, guard_key, Arc::new(prov_srv_cfg), connector)
}

fn main() {
    let args = parse_args();
    let tmp = tempfile::tempdir().unwrap();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 8)))
        .enable_all()
        .build()
        .unwrap();

    let tls_assets = args.tls.then(|| make_tls_assets(tmp.path()));
    let use_async_provider = args.open_loop || args.provider_ms > 0 || args.tls || args.mcp;
    let provider_addr = if use_async_provider {
        let srv_cfg = tls_assets.as_ref().map(|x| x.3.clone());
        start_provider(&rt, args.provider_ms, srv_cfg)
    } else {
        let d = port();
        let cfg = geo_gateway::double::Config {
            listen: d.clone(),
            account: "acct".into(),
            orders: [("o-1".to_string(), "1000000000.00".to_string())].into(),
        };
        std::thread::spawn(move || geo_gateway::double::run(cfg));
        std::thread::sleep(Duration::from_millis(300));
        d
    };

    let b = bundle();
    std::fs::write(tmp.path().join("bundle.json"), b.encode()).unwrap();

    let (listen_tls, upstream_tls) = match &tls_assets {
        Some((ca_file, guard_cert, guard_key, _, _)) => (
            Some(ListenTls {
                cert_file: guard_cert.clone(),
                key_file: guard_key.clone(),
                client_ca_file: None,
                client_auth: None,
                reload_check_ms: None,
            }),
            Some(UpstreamTls {
                server_name: Some("localhost".into()),
                ca_file: Some(ca_file.clone()),
                system_roots: Some(false),
                pins: vec![],
            }),
        ),
        None => (None, None),
    };

    let expected_concurrency = ((args.rate * (args.provider_ms as f64 / 1000.0)).ceil() as u64).saturating_mul(2);
    let max_in_flight = if expected_concurrency > 200 { Some(expected_concurrency.max(512)) } else { None };

    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        admin_listen: "127.0.0.1:0".into(),
        deployment: "bench".into(),
        tenant: "acme".into(),
        tool: "payments".into(),
        mode: "enforce".into(),
        upstream: provider_addr.clone(),
        upstream_timeout_ms: (args.provider_ms + 10_000).max(30_000),
        state: tmp.path().join("state.db"),
        database_url: if args.store == "postgres" { args.database_url.clone() } else { None },
        bundle: tmp.path().join("bundle.json"),
        agents: vec![Agent {
            id: "agent".into(),
            token_sha256: util::sha256_hex("tok"),
            tenant: "acme".into(),
            delegated_user: None,
            operations: vec![],
            cert_subject: None,
        }],
        admins: vec![Admin { id: "owner".into(), token_sha256: util::sha256_hex("adm") }],
        reconcile_interval_ms: Some(0),
        listen_tls,
        upstream_tls,
        max_in_flight,
        max_in_flight_per_agent: max_in_flight,
        ..Default::default()
    };

    let g = Guard::new(cfg, util::system_clock(), None).unwrap();
    let r = server::start(Arc::clone(&g)).unwrap();

    let connector = tls_assets.as_ref().map(|x| x.4.clone());
    let (direct, guarded) = if args.open_loop || args.tls {
        let open_args = if args.open_loop {
            args.clone()
        } else {
            BenchArgs { open_loop: true, rate: 50.0, duration_s: 5, warmup_s: 1, ..args.clone() }
        };
        let d = measure_open_loop(&rt, &provider_addr, None, &open_args, 0, connector.clone());
        let gd = measure_open_loop(&rt, &r.proxy, Some("tok"), &open_args, 10_000_000, connector);
        (d, gd)
    } else {
        let d = measure_closed_loop(&provider_addr, None, args.mcp, 0);
        let gd = measure_closed_loop(&r.proxy, Some("tok"), args.mcp, 10_000_000);
        (d, gd)
    };

    let mut not_measured: Vec<&str> = vec![
        "receipt lookups and reconciliation",
        "replicas sharing one store",
        "other machines",
        "long runs (store growth)",
    ];
    if !args.tls {
        not_measured.push("TLS to the provider");
    }
    if !args.mcp {
        not_measured.push("MCP");
    }
    if args.provider_ms == 0 {
        not_measured.push("a provider slower than the loopback double");
    }

    let method = if args.open_loop {
        format!(
            "open-loop fixed arrival rate ({} rps, {}s warmup, {}s measurement, zero coordinated omission); \
             provider latency {} ms; store {}; protocol {}; TLS {}",
            args.rate,
            args.warmup_s,
            args.duration_s,
            args.provider_ms,
            args.store,
            if args.mcp { "MCP (/mcp tools/call)" } else { "REST (POST /v1/refunds)" },
            if args.tls { "enabled (in + upstream)" } else { "plain HTTP" },
        )
    } else {
        "in-process provider and one enforcing Guard on loopback; store on local disk (SQLite WAL, synchronous=FULL); allowlist, call-bound approval (not triggered), at-most-once with an intent contract and a spend limit; every call a new intent; 100 warm-up calls, 2,000 sequential calls on new connections (connect to complete reply), then 8 threads x 500 calls".into()
    };

    let out = json!({
        "what": "Guard latency and throughput on one machine: a measurement, not a guarantee",
        "build": if cfg!(debug_assertions) { "debug" } else { "release" },
        "mode": if args.open_loop { "open-loop" } else { "closed-loop" },
        "config": {
            "open_loop": args.open_loop,
            "rate": args.rate,
            "duration_s": args.duration_s,
            "warmup_s": args.warmup_s,
            "provider_ms": args.provider_ms,
            "store": args.store,
            "tls": args.tls,
            "mcp": args.mcp,
        },
        "method": method,
        "hardware": hardware_metadata(),
        "store_filesystem": if args.store == "sqlite" {
            json!(geo_guard::topology::fs_type(&tmp.path().join("state.db")))
        } else {
            json!("postgres")
        },
        "direct_to_provider_double": direct,
        "through_guard": guarded,
        "not_measured": not_measured,
        "decisions_recorded": g.store.count_decisions().ok(),
    });

    let text = serde_json::to_string_pretty(&out).unwrap();
    if args.json || args.out.is_none() {
        println!("{text}");
    }
    if let Some(p) = &args.out {
        std::fs::write(p, text + "\n").unwrap();
    }
    r.stop();
}
