//! Real `geo-guard` processes over one PostgreSQL database, for the shared-state qualification (ADR-0052 slice 11):
//! start, kill and restart replicas, and ask which addresses are alive. The provider is whatever the caller points
//! `upstream` at (the HTTPS stand-in, with its CA and pin).
#![allow(dead_code)]

use geo_contracts::*;
use serde_json::Value as J;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct Upstream {
    pub addr: String,
    pub host: String,
    pub ca_file: PathBuf,
    pub pin: String,
    pub bearer: String,
}

pub struct Replica {
    child: Option<Child>,
    pub proxy: String,
    pub admin: String,
}

impl Drop for Replica {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

pub struct Cluster {
    dir: PathBuf,
    configs: Vec<PathBuf>,
    replicas: Mutex<Vec<Replica>>,
}

/// The guard.toml of replica `i`: the same database, bundle and agents, its own state folder and replica id.
pub fn config_toml(dir: &Path, i: usize, db_url: &str, up: &Upstream, extra: &str) -> String {
    format!(
        r#"listen = "127.0.0.1:0"
admin_listen = "127.0.0.1:0"
deployment = "prod-{i}"
tenant = "acme"
tool = "payments"
mode = "enforce"
upstream = "{addr}"
upstream_timeout_ms = 2000
reconcile_interval_ms = 400
state = "{dir}/state-{i}/state.db"
bundle = "{dir}/bundle.json"
replica_id = "r{i}"
database_url = "{db_url}"
statement_timeout_ms = 2000
{extra}

[upstream_headers]
Authorization = "Bearer {bearer}"

[upstream_tls]
server_name = "{host}"
ca_file = "{ca}"
system_roots = false
pins = ["{pin}"]

[[agents]]
id = "agent-py"
token_sha256 = "{agent}"
tenant = "acme"

[[admins]]
id = "owner"
token_sha256 = "{admin}"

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
"#,
        addr = up.addr,
        dir = dir.display(),
        bearer = up.bearer,
        host = up.host,
        ca = up.ca_file.display(),
        pin = up.pin,
        agent = geo_guard::util::sha256_hex("tok-py"),
        admin = geo_guard::util::sha256_hex(super::ADMIN),
    )
}

fn spawn(cfg: &Path) -> Replica {
    let mut c = Command::new(env!("CARGO_BIN_EXE_geo-guard"));
    c.args(["run", "--config"]).arg(cfg).stdout(Stdio::piped()).stderr(Stdio::inherit());
    let mut child = c.spawn().expect("spawn geo-guard");
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let field = |k: &str| {
        line.split_whitespace()
            .find_map(|w| w.strip_prefix(&format!("{k}=")))
            .unwrap_or_else(|| panic!("geo-guard did not start ({line:?})"))
            .to_string()
    };
    let (proxy, admin) = (field("proxy"), field("admin"));
    Replica { child: Some(child), proxy, admin }
}

impl Cluster {
    /// `n` replicas. `bundle` is the canonical bundle file's bytes; `extra` is added to every guard.toml (top level).
    pub fn start(n: usize, dir: &Path, db_url: &str, up: &Upstream, bundle: &[u8], extra: &str) -> Cluster {
        std::fs::write(dir.join("bundle.json"), bundle).unwrap();
        let mut configs = vec![];
        for i in 0..n {
            std::fs::create_dir_all(dir.join(format!("state-{i}"))).unwrap();
            let p = dir.join(format!("guard-{i}.toml"));
            std::fs::write(&p, config_toml(dir, i, db_url, up, extra)).unwrap();
            configs.push(p);
        }
        // The first one migrates and loads the policy; the rest find it.
        let mut rs = vec![spawn(&configs[0])];
        for c in &configs[1..] {
            rs.push(spawn(c));
        }
        Cluster { dir: dir.to_path_buf(), configs, replicas: Mutex::new(rs) }
    }

    pub fn len(&self) -> usize {
        self.configs.len()
    }

    /// (proxy, admin) of each replica that was started and not killed since.
    pub fn alive(&self) -> Vec<(String, String)> {
        self.replicas
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.child.is_some())
            .map(|r| (r.proxy.clone(), r.admin.clone()))
            .collect()
    }

    /// Kill replica `i` outright (SIGKILL).
    pub fn kill(&self, i: usize) {
        let mut rs = self.replicas.lock().unwrap();
        if let Some(mut c) = rs[i].child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Stop replica `i` the way an orchestrator does: SIGTERM, wait for it to drain and exit. Returns its exit code.
    pub fn terminate(&self, i: usize) -> Option<i32> {
        let mut rs = self.replicas.lock().unwrap();
        let mut c = rs[i].child.take()?;
        // SAFETY: signalling a child process this test started.
        unsafe { libc::kill(c.id() as libc::pid_t, libc::SIGTERM) };
        c.wait().ok().and_then(|s| s.code())
    }

    /// Start replica `i` again (new ports).
    pub fn restart(&self, i: usize) {
        let r = spawn(&self.configs[i]);
        self.replicas.lock().unwrap()[i] = r;
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

// ------------------------------------------------------------------ the provider-shaped workload

pub fn receipt() -> ReceiptLookup {
    ReceiptLookup {
        v: 1,
        by_identity: "/v1/refunds?payment_intent={payment_intent}&limit=100".into(),
        by_id: Some("/v1/refunds/{effect}".into()),
        identity_field: "metadata.refund_request".into(),
        identity_arg: "metadata[refund_request]".into(),
        status_field: Some("status".into()),
        confirmed: vec!["succeeded".into()],
        pending: vec!["pending".into(), "requires_action".into()],
        failed: vec!["failed".into(), "canceled".into()],
        ambiguous: vec!["409".into(), "400:idempotency_error".into()],
        page_cursor: Some("starting_after".into()),
    }
}

pub fn intent() -> GuardIntent {
    GuardIntent {
        tool: super::tool(),
        operation: "refund".into(),
        key_fields: vec!["metadata[refund_request]".into()],
        idempotency_header: Some("Idempotency-Key".into()),
        receipt_lookup: None,
        receipt_match_field: None,
        retry_safe: true,
        receipt: Some(receipt()),
        key_lifetime_seconds: Some(86_400),
        derive_key: Some(true),
    }
}

/// Approval above 50.00 in minor units.
pub fn approval_minor() -> geo_contracts::RuleVersion {
    geo_rules::binding::version(
        Id::new("large-refund-approval-cents").unwrap(),
        RuleBody::CallBoundApproval {
            tool: super::tool(),
            operation: "refund".into(),
            amount_field: "amount".into(),
            threshold: Value::Int("5000".into()),
            approval_field: "approval".into(),
        },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    )
}

pub fn pi_limit(cap: i64) -> GuardLimit {
    GuardLimit {
        id: Id::new("refund-per-payment-intent").unwrap(),
        tool: super::tool(),
        operation: "refund".into(),
        kind: LimitKind::Spend,
        amount_field: Some("amount".into()),
        scope: vec!["payment_intent".into()],
        cap: Value::Dec(format!("{cap}.00")),
        window_seconds: None,
        coordination: "guard_store".into(),
        reviewed_by: Id::new("owner").unwrap(),
    }
}

pub fn form(pi: &str, amount: i64, rr: &str, approval: Option<&str>) -> String {
    let mut f = format!("payment_intent={pi}&amount={amount}&metadata%5Brefund_request%5D={rr}");
    if let Some(a) = approval {
        f.push_str(&format!("&approval={a}"));
    }
    f
}

pub fn fetch(
    addr: &str,
    method: &str,
    path: &str,
    token: &str,
    body: Vec<u8>,
) -> std::io::Result<geo_gateway::http::Response> {
    geo_gateway::http::fetch(
        addr,
        &geo_gateway::http::Request {
            method: method.into(),
            path: path.into(),
            headers: vec![
                ("Authorization".into(), format!("Bearer {token}")),
                ("Content-Type".into(), "application/x-www-form-urlencoded".into()),
            ],
            body,
        },
    )
}

#[derive(Clone)]
pub struct Job {
    pub rr: String,
    pub pi: String,
    pub amount: i64,
    pub approval_needed: bool,
}

#[derive(Debug, PartialEq)]
pub enum End {
    Succeeded,
    Refused,
    GaveUp(String),
}

pub fn work(job: &Job, cluster: &Cluster, deadline: Duration) -> End {
    let started = Instant::now();
    let mut approval: Option<String> = None;
    let mut attempt = 0usize;
    let mut last = String::new();
    while started.elapsed() < deadline {
        attempt += 1;
        let alive = cluster.alive();
        if alive.is_empty() {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        let (proxy, admin) = alive[(attempt + job.rr.len()) % alive.len()].clone();
        let body = form(&job.pi, job.amount, &job.rr, approval.as_deref()).into_bytes();
        match fetch(&proxy, "POST", "/v1/refunds", "tok-py", body) {
            Err(e) => last = format!("io: {e}"),
            Ok(r) if r.status == 200 => return End::Succeeded,
            Ok(r) if r.status == 403 => return End::Refused,
            Ok(r) if r.status == 202 && job.approval_needed => {
                let b: J = serde_json::from_slice(&r.body).unwrap_or(J::Null);
                if let Some(ap) = b["guard"]["detail"]["approval"].as_str() {
                    // A person (here, the test) approves through any replica's admin port.
                    let _ =
                        fetch(&admin, "POST", &format!("/admin/approvals/{ap}/approve"), super::ADMIN, b"{}".to_vec());
                    approval = Some(ap.to_string());
                    continue;
                }
                last = format!("202 {}", String::from_utf8_lossy(&r.body));
            }
            Ok(r) => last = format!("{} {}", r.status, String::from_utf8_lossy(&r.body)),
        }
        std::thread::sleep(Duration::from_millis(20 + (attempt as u64 % 5) * 20));
    }
    End::GaveUp(last)
}

// ------------------------------------------------------------------ a database to break

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

pub const PASS: u8 = 0;
/// Connections are accepted and nothing is forwarded either way: a network partition (the client hangs).
pub const BLACKHOLE: u8 = 1;
/// Connections are closed at once, and the open ones are cut: the database is not there.
pub const REFUSE: u8 = 2;

/// A TCP relay between the Guards and the database, whose target can change (a failover) and whose behaviour can be
/// switched (a partition, a refusal). Plays the part the task gave to toxiproxy; written here so the test needs no
/// further image.
pub struct PgRelay {
    pub addr: String,
    mode: Arc<AtomicU8>,
    target: Arc<Mutex<String>>,
    open: Arc<Mutex<Vec<std::net::TcpStream>>>,
    pub accepted: Arc<AtomicUsize>,
}

impl PgRelay {
    pub fn start(target: &str) -> PgRelay {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("127.0.0.1:{}", l.local_addr().unwrap().port());
        let mode = Arc::new(AtomicU8::new(PASS));
        let target = Arc::new(Mutex::new(target.to_string()));
        let open: Arc<Mutex<Vec<std::net::TcpStream>>> = Arc::default();
        let accepted = Arc::new(AtomicUsize::new(0));
        let (m, t, o, a) = (mode.clone(), target.clone(), open.clone(), accepted.clone());
        std::thread::spawn(move || {
            for client in l.incoming().flatten() {
                a.fetch_add(1, Ordering::SeqCst);
                if m.load(Ordering::SeqCst) == REFUSE {
                    let _ = client.shutdown(std::net::Shutdown::Both);
                    continue;
                }
                let blackhole = m.load(Ordering::SeqCst) == BLACKHOLE;
                let server = if blackhole {
                    None
                } else {
                    match std::net::TcpStream::connect(t.lock().unwrap().as_str()) {
                        Ok(s) => Some(s),
                        Err(_) => {
                            let _ = client.shutdown(std::net::Shutdown::Both);
                            continue;
                        }
                    }
                };
                o.lock().unwrap().push(client.try_clone().unwrap());
                if let Some(s) = &server {
                    o.lock().unwrap().push(s.try_clone().unwrap());
                }
                let pump = |mut from: std::net::TcpStream, to: Option<std::net::TcpStream>, m: Arc<AtomicU8>| {
                    std::thread::spawn(move || {
                        let mut buf = [0u8; 16384];
                        while let Ok(n) = from.read(&mut buf) {
                            if n == 0 {
                                break;
                            }
                            match m.load(Ordering::SeqCst) {
                                PASS => {}
                                BLACKHOLE => continue, // swallowed
                                _ => break,
                            }
                            match &to {
                                Some(t) => {
                                    if (&*t).write_all(&buf[..n]).is_err() {
                                        break;
                                    }
                                }
                                None => continue,
                            }
                        }
                        if let Some(t) = &to {
                            let _ = t.shutdown(std::net::Shutdown::Both);
                        }
                        let _ = from.shutdown(std::net::Shutdown::Both);
                    });
                };
                pump(client.try_clone().unwrap(), server.as_ref().map(|s| s.try_clone().unwrap()), m.clone());
                if let Some(s) = server {
                    pump(s, Some(client), m.clone());
                }
            }
        });
        PgRelay { addr, mode, target, open, accepted }
    }

    pub fn set_mode(&self, mode: u8) {
        self.mode.store(mode, Ordering::SeqCst);
        // Connections made under the old behaviour (a swallowed one, a cut one) do not carry over.
        self.sever();
    }

    pub fn set_target(&self, target: &str) {
        *self.target.lock().unwrap() = target.to_string();
    }

    /// Close every connection through the relay now.
    pub fn sever(&self) {
        for s in self.open.lock().unwrap().drain(..) {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn docker(args: &[&str]) -> std::process::Output {
    Command::new("docker").args(args).output().expect("docker")
}

/// A PostgreSQL container of this test's own (not the shared one), so it can be stopped, paused and killed. Removed,
/// with its anonymous volume, when dropped.
pub struct Pg {
    pub name: String,
    pub network: Option<String>,
}

impl Pg {
    pub const IMAGE: &'static str = "postgres:16-alpine";

    /// `args` are server settings, each `-c k=v`.
    pub fn start(name: &str, network: Option<&str>, publish: bool, server_args: &[&str]) -> Pg {
        let mut a: Vec<&str> = vec!["run", "-d", "--name", name, "-e", "POSTGRES_PASSWORD=geometer"];
        if let Some(n) = network {
            a.extend(["--network", n]);
        }
        if publish {
            a.extend(["-p", "127.0.0.1::5432"]);
        }
        a.push(Self::IMAGE);
        a.extend(server_args);
        let o = docker(&a);
        assert!(o.status.success(), "docker run {name}: {}", String::from_utf8_lossy(&o.stderr));
        Pg { name: name.into(), network: network.map(str::to_string) }
    }

    pub fn host_port(&self) -> u16 {
        for _ in 0..50 {
            let o = docker(&["port", &self.name, "5432/tcp"]);
            if let Some(p) = String::from_utf8_lossy(&o.stdout)
                .lines()
                .next()
                .and_then(|l| l.rsplit(':').next()?.trim().parse().ok())
            {
                return p;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("no published port for {}", self.name);
    }

    pub fn wait_ready(&self) {
        for _ in 0..300 {
            let o = docker(&["exec", &self.name, "pg_isready", "-U", "postgres"]);
            if o.status.success() {
                // pg_isready answers during the entrypoint's temporary server too: ask over the real socket.
                let q = docker(&["exec", &self.name, "psql", "-U", "postgres", "-tAc", "SELECT 1"]);
                if q.status.success() && String::from_utf8_lossy(&q.stdout).trim() == "1" {
                    let again = docker(&["exec", &self.name, "pg_isready", "-U", "postgres", "-h", "127.0.0.1"]);
                    if again.status.success() {
                        return;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        panic!("{} never became ready", self.name);
    }

    pub fn psql(&self, sql: &str) -> String {
        let o = docker(&["exec", &self.name, "psql", "-U", "postgres", "-tAc", sql]);
        assert!(o.status.success(), "psql: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    pub fn stop(&self) {
        assert!(docker(&["stop", "-t", "1", &self.name]).status.success());
    }
    pub fn kill(&self) {
        assert!(docker(&["kill", &self.name]).status.success());
    }
    pub fn start_again(&self) {
        assert!(docker(&["start", &self.name]).status.success());
    }
    pub fn pause(&self) {
        assert!(docker(&["pause", &self.name]).status.success());
    }
    pub fn unpause(&self) {
        assert!(docker(&["unpause", &self.name]).status.success());
    }
}

impl Drop for Pg {
    fn drop(&mut self) {
        let _ = docker(&["rm", "-f", "-v", &self.name]);
    }
}

pub struct Net(pub String);

impl Net {
    pub fn create(name: &str) -> Net {
        let o = docker(&["network", "create", name]);
        assert!(o.status.success(), "docker network create: {}", String::from_utf8_lossy(&o.stderr));
        Net(name.into())
    }
}

impl Drop for Net {
    fn drop(&mut self) {
        let _ = docker(&["network", "rm", &self.0]);
    }
}

pub fn db_url(port: u16) -> String {
    format!("postgres://postgres:geometer@127.0.0.1:{port}/postgres")
}

/// Run ordinary one-unit refunds from `workers` threads for `duration`, a few milliseconds apart. Returns what each
/// worker was told.
pub fn drive(
    cluster: &Arc<Cluster>,
    workers: usize,
    duration: Duration,
    pace_ms: u64,
    prefix: &str,
) -> Vec<(Job, End)> {
    let counter = Arc::new(AtomicUsize::new(0));
    let results: Arc<Mutex<Vec<(Job, End)>>> = Arc::default();
    let t0 = Instant::now();
    let hs: Vec<_> = (0..workers)
        .map(|_| {
            let (c, counter, results, cluster, prefix) =
                (cluster.clone(), counter.clone(), results.clone(), cluster.clone(), prefix.to_string());
            let _ = c;
            std::thread::spawn(move || {
                while t0.elapsed() < duration {
                    let n = counter.fetch_add(1, Ordering::SeqCst);
                    let job = Job {
                        rr: format!("{prefix}-{n}"),
                        pi: ["pi_1", "pi_2", "pi_3", "pi_4"][n % 4].into(),
                        amount: 1,
                        approval_needed: false,
                    };
                    let end = work(&job, &cluster, Duration::from_secs(120));
                    results.lock().unwrap().push((job, end));
                    std::thread::sleep(Duration::from_millis(pace_ms));
                }
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
    let mut r = results.lock().unwrap();
    std::mem::take(&mut *r)
}

/// The provider's own ledger against what the workers were told: no intent has two effects; an intent any worker was
/// told succeeded has exactly one; one every worker was refused has none. Returns effects per intent.
pub fn one_effect_per_intent(refunds: &[J], results: &[(Job, End)]) -> std::collections::BTreeMap<String, usize> {
    let mut per_rr: std::collections::BTreeMap<String, usize> = Default::default();
    for r in refunds.iter().filter(|r| !matches!(r["status"].as_str(), Some("failed" | "canceled"))) {
        *per_rr.entry(r["metadata"]["refund_request"].as_str().unwrap().to_string()).or_default() += 1;
    }
    for (rr, n) in &per_rr {
        assert_eq!(*n, 1, "{rr}: {n} provider effects for one intent");
    }
    let mut told: std::collections::BTreeMap<&str, (usize, usize)> = Default::default();
    for (j, e) in results {
        let t = told.entry(j.rr.as_str()).or_default();
        match e {
            End::Succeeded => t.0 += 1,
            End::Refused => t.1 += 1,
            End::GaveUp(why) => panic!("{} never got an answer: {why}", j.rr),
        }
    }
    for (rr, (done, refused)) in &told {
        let effects = per_rr.get(*rr).copied().unwrap_or(0);
        if *done > 0 {
            assert_eq!(effects, 1, "{rr} was reported done but the provider has {effects} effects");
        } else {
            assert!(*refused > 0 && effects == 0, "{rr} was refused but the provider has {effects} effects");
        }
    }
    per_rr
}
