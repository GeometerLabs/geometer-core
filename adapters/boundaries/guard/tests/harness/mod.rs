//! Shared harness: the payments/email double, policy bundles from reviewed
//! rules, Guards in shadow or enforce (several over one store stand in for
//! replicas), and HTTP helpers. Everything runs over real sockets.
#![allow(dead_code)]

pub mod licence;
pub mod pg;
pub mod prod;

use geo_contracts::*;
use geo_gateway::http::{self, Request, Response};
use geo_guard::config::{Admin, Agent, Config};
use geo_guard::engine::{Evaluator, Guard};
use geo_guard::server;
use geo_guard::util;
use geo_rules::{activation, binding, guard as policy};
use serde_json::{Value as J, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const ADMIN: &str = "admin-token-1";
pub const TENANT: &str = "acme";

/// A free loopback address for a listener some other code will bind. Not bind-to-0-and-drop: the kernel hands that
/// port out of the ephemeral range, and the same range supplies the source ports of every outgoing connection (a
/// Guard's pool to Postgres, the test clients), so the port could be taken in the gap before the listener binds
/// ("Address already in use"). These come from a range below the ephemeral ones, never twice in one process, and each
/// is checked free (the process's id spreads concurrent test binaries over different stretches).
pub fn port() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    const LOW: u32 = 14_000;
    const SPAN: u32 = 16_000;
    loop {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let p = LOW + (std::process::id().wrapping_mul(131) + n.wrapping_mul(7)) % SPAN;
        if std::net::TcpListener::bind(("127.0.0.1", p as u16)).is_ok() {
            return format!("127.0.0.1:{p}");
        }
    }
}

pub fn wait(addr: &str) {
    for _ in 0..200 {
        if std::net::TcpStream::connect(addr).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("{addr} never listened");
}

/// The payments and email provider double (orders o-1..o-4, 100.00 each).
pub fn double() -> String {
    let a = port();
    let cfg = geo_gateway::double::Config {
        listen: a.clone(),
        account: "acct-1".into(),
        orders: ["o-1", "o-2", "o-3", "o-4"].iter().map(|o| (o.to_string(), "100.00".to_string())).collect(),
    };
    std::thread::spawn(move || geo_gateway::double::run(cfg));
    wait(&a);
    a
}

pub fn effects(double: &str) -> usize {
    ledger(double)["effects"].as_array().unwrap().len()
}

pub fn ledger(double: &str) -> J {
    get(double, "/__geo/ledger")
}

pub fn send(
    addr: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&J>,
) -> std::io::Result<Response> {
    let mut h: Vec<(String, String)> = vec![("Content-Type".into(), "application/json".into())];
    h.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    http::fetch(
        addr,
        &Request {
            method: method.into(),
            path: path.into(),
            headers: h,
            body: body.map(|b| b.to_string().into_bytes()).unwrap_or_default(),
        },
    )
}

pub fn get(addr: &str, path: &str) -> J {
    let r = send(addr, "GET", path, &[], None).unwrap();
    serde_json::from_slice(&r.body).unwrap_or(J::Null)
}

pub fn body(r: &Response) -> J {
    serde_json::from_slice(&r.body).unwrap_or(J::Null)
}

/// A tool call as an agent sends it (Authorization: Bearer <agent token>).
pub fn post(addr: &str, token: &str, path: &str, b: &J) -> Response {
    send(addr, "POST", path, &[("Authorization", &format!("Bearer {token}"))], Some(b)).unwrap()
}

pub fn admin_get(g: &G, path: &str) -> J {
    let r = send(&g.admin, "GET", path, &[("Authorization", &format!("Bearer {ADMIN}"))], None).unwrap();
    body(&r)
}

pub fn admin_post(g: &G, path: &str, b: &J) -> Response {
    send(&g.admin, "POST", path, &[("Authorization", &format!("Bearer {ADMIN}"))], Some(b)).unwrap()
}

// ------------------------------------------------------------------ rules

pub fn tool() -> Id {
    Id::new("payments").unwrap()
}

pub fn allowlist_rule() -> RuleVersion {
    binding::version(
        Id::new("mail-allowed-recipients").unwrap(),
        RuleBody::ArgumentAllowlist {
            tool: tool(),
            operation: "send".into(),
            field: "to".into(),
            allowed_suffixes: vec!["@shop.example".into()],
        },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    )
}

pub fn approval_rule() -> RuleVersion {
    binding::version(
        Id::new("large-refund-approval").unwrap(),
        RuleBody::CallBoundApproval {
            tool: tool(),
            operation: "refund".into(),
            amount_field: "amount".into(),
            threshold: Value::Dec("50.00".into()),
            approval_field: "approval".into(),
        },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    )
}

pub fn once_rule() -> RuleVersion {
    binding::version(
        Id::new("refund-once").unwrap(),
        RuleBody::AtMostOnceEffect { tool: tool(), operation: "refund".into() },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    )
}

pub fn review(r: &RuleVersion) -> Review {
    Review {
        reviewer: Id::new("owner").unwrap(),
        rule_digest: r.digest.clone(),
        scope: "test".into(),
        accepted: true,
        note: "reviewed".into(),
    }
}

/// A rule reviewed step by step up to `to` (one accepted review per step).
pub fn reviewed(r: &RuleVersion, to: ActivationState) -> Activation {
    let mut a = activation::candidate(r);
    for s in [
        ActivationState::IntentReviewed,
        ActivationState::CiEnabled,
        ActivationState::GuardShadow,
        ActivationState::Production,
    ] {
        if activation::rank(a.state) >= activation::rank(to) {
            break;
        }
        a = activation::advance(&a, r, s, review(r)).unwrap();
    }
    a
}

pub fn routes() -> Vec<GuardRoute> {
    let rest = |m: &str, p: &str, o: &str| GuardRoute {
        kind: RouteKind::Rest,
        method: Some(m.into()),
        path: p.into(),
        operation: o.into(),
    };
    vec![
        rest("POST", "/v1/refunds", "refund"),
        rest("GET", "/v1/refunds", "refund_lookup"),
        rest("POST", "/v1/messages", "send"),
        rest("POST", "/mcp", "mcp"),
        GuardRoute { kind: RouteKind::Mcp, method: None, path: "refund".into(), operation: "refund".into() },
        GuardRoute { kind: RouteKind::Mcp, method: None, path: "send_email".into(), operation: "send".into() },
    ]
}

pub fn fail(op: &str, cause: FailCause, action: FailAction) -> FailPolicyEntry {
    FailPolicyEntry { operation: op.into(), cause, action }
}

pub fn spend_limit(cap: &str) -> GuardLimit {
    GuardLimit {
        id: Id::new("refund-per-order").unwrap(),
        tool: tool(),
        operation: "refund".into(),
        kind: LimitKind::Spend,
        amount_field: Some("amount".into()),
        scope: vec!["order_id".into()],
        cap: Value::Dec(cap.into()),
        window_seconds: None,
        coordination: "guard_store".into(),
        reviewed_by: Id::new("owner").unwrap(),
    }
}

pub fn once_intent(lookup: bool, idem: bool) -> GuardIntent {
    GuardIntent {
        tool: tool(),
        operation: "refund".into(),
        key_fields: vec!["refund_request".into()],
        idempotency_header: idem.then(|| "Idempotency-Key".into()),
        receipt_lookup: lookup.then(|| "/v1/refunds?order_id={order_id}".into()),
        receipt_match_field: Some("refund_request".into()),
        retry_safe: idem,
        receipt: None,
        key_lifetime_seconds: None,
        derive_key: None,
    }
}

pub struct BundleOpts {
    pub version: u64,
    pub state: ActivationState,
    pub rules: Vec<RuleVersion>,
    pub limits: Vec<GuardLimit>,
    pub intents: Vec<GuardIntent>,
    pub fail_policy: Vec<FailPolicyEntry>,
    pub valid_until_ms: Option<u64>,
    pub eval_timeout_ms: u64,
    pub ttl: u64,
}

impl Default for BundleOpts {
    fn default() -> Self {
        BundleOpts {
            version: 1,
            state: ActivationState::Production,
            rules: vec![allowlist_rule(), approval_rule()],
            limits: vec![],
            intents: vec![],
            fail_policy: vec![],
            valid_until_ms: None,
            eval_timeout_ms: 2_000,
            ttl: 900,
        }
    }
}

pub fn bundle(o: BundleOpts) -> PolicyBundle {
    policy::build(policy::BundleSpec {
        tenant: Id::new(TENANT).unwrap(),
        name: Id::new("refunds").unwrap(),
        version: o.version,
        valid_until_ms: o.valid_until_ms,
        eval_timeout_ms: o.eval_timeout_ms,
        approval_ttl_seconds: o.ttl,
        routes: routes(),
        rules: o.rules.iter().map(|r| (r.clone(), Some(reviewed(r, o.state)))).collect(),
        limits: o.limits,
        intents: o.intents,
        fail_policy: o.fail_policy,
    })
    .unwrap()
}

// ------------------------------------------------------------------ guards

pub struct G {
    pub guard: Arc<Guard>,
    pub proxy: String,
    pub admin: String,
    pub dir: PathBuf,
    pub clock: Arc<AtomicU64>,
    pub tmp: Arc<tempfile::TempDir>,
    /// The provider-events port, when configured.
    pub webhook: Option<String>,
    /// The health listener (`/healthz`, `/readyz`, `/metrics`), when configured.
    pub health: Option<String>,
}

/// A change to the Guard's configuration before it starts.
pub type Tweak = Box<dyn FnOnce(&mut Config)>;

pub struct Opts {
    pub mode: &'static str,
    pub upstream: String,
    pub bundle: PolicyBundle,
    pub tenant: &'static str,
    pub agents: Vec<(&'static str, &'static str, &'static str)>,
    pub evaluator: Option<Arc<dyn Evaluator>>,
    pub max_page_count: Option<u32>,
    pub upstream_headers: Vec<(&'static str, &'static str)>,
    pub clock: Arc<AtomicU64>,
    /// Share the store (and directory) of another Guard: a replica.
    pub share: Option<(Arc<tempfile::TempDir>, u32)>,
    pub notify: Vec<(&'static str, &'static str)>,
    /// Any further configuration (TLS to the provider, webhooks, unlisted tools).
    pub tweak: Option<Tweak>,
}

impl Opts {
    pub fn new(mode: &'static str, upstream: &str, bundle: PolicyBundle) -> Opts {
        Opts {
            mode,
            upstream: upstream.into(),
            bundle,
            tenant: TENANT,
            agents: vec![("tok-py", "agent-py", TENANT), ("tok-ts", "agent-ts", TENANT)],
            evaluator: None,
            max_page_count: None,
            upstream_headers: vec![],
            clock: Arc::new(AtomicU64::new(1_800_000_000_000)),
            share: None,
            notify: vec![("manager-7", "notify-secret-7")],
            tweak: None,
        }
    }
}

pub fn start(o: Opts) -> G {
    try_start(o).unwrap_or_else(|e| panic!("the Guard did not start: {e}"))
}

/// Like [`start`], but a Guard that refuses to start is an `Err` carrying its reason.
pub fn try_start(mut o: Opts) -> Result<G, String> {
    let tmp = o.share.as_ref().map(|s| s.0.clone()).unwrap_or_else(|| Arc::new(tempfile::tempdir().unwrap()));
    let dir = tmp.path().to_path_buf();
    let n = o.share.as_ref().map_or(0, |s| s.1);
    let bundle_path = dir.join(format!("bundle-{n}.json"));
    std::fs::write(&bundle_path, o.bundle.encode()).unwrap();
    let cfg = Config {
        listen: "127.0.0.1:0".into(),
        admin_listen: "127.0.0.1:0".into(),
        deployment: format!("guard-{n}"),
        tenant: o.tenant.into(),
        tool: "payments".into(),
        mode: o.mode.into(),
        upstream: o.upstream,
        upstream_headers: o.upstream_headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        upstream_timeout_ms: 3_000,
        state: dir.join("state.db"),
        bundle: bundle_path,
        bundle_digest: Some(policy::digest(&o.bundle).to_string()),
        max_page_count: o.max_page_count,
        fallback_log: Some(dir.join(format!("fallback-{n}.log"))),
        agents: o
            .agents
            .iter()
            .map(|(t, id, tenant)| Agent {
                id: id.to_string(),
                token_sha256: util::sha256_hex(t),
                tenant: tenant.to_string(),
                delegated_user: Some("ann".into()),
                operations: vec![],
                cert_subject: None,
            })
            .collect(),
        admins: vec![Admin { id: "owner".into(), token_sha256: util::sha256_hex(ADMIN) }],
        notify_secrets: o.notify.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        // Tests drive background reconciliation directly (`reconcile_once`) on the injected clock.
        reconcile_interval_ms: Some(0),
        // M4: an admin credential alone never approves. The earlier tests approve with the owner's
        // token, so the owner (and the notifying manager) are declared approvers with an explicit,
        // all-covering role; the review tests build narrower directories.
        roles: vec![geo_guard::config::RoleDecl {
            id: "any".into(),
            tools: vec!["*".into()],
            operations: vec!["*".into()],
            rules: vec!["*".into()],
            tenants: vec!["*".into()],
            max_amount: None,
            amount_unit: None,
            escalate_after_seconds: None,
            escalates_to: None,
            approvals_needed: None,
        }],
        approvers: vec![
            geo_guard::config::ApproverDecl {
                id: "owner".into(),
                token_sha256: Some(util::sha256_hex(ADMIN)),
                roles: vec!["any".into()],
            },
            geo_guard::config::ApproverDecl { id: "manager-7".into(), token_sha256: None, roles: vec!["any".into()] },
        ],
        ..Default::default()
    };
    let mut cfg = cfg;
    if pg::enabled() {
        // The same tests on the shared store: replicas of one test share one database. The tests drive their own
        // clock, so the database's is not substituted (`time_source = "local"`).
        cfg.database_url = Some(pg::database_for(&dir));
        cfg.time_source = Some("local".into());
    }
    if let Some(t) = o.tweak.take() {
        t(&mut cfg);
    }
    let c = o.clock.clone();
    let clock: util::Clock = Arc::new(move || c.load(Ordering::SeqCst));
    let guard = Guard::new(cfg, clock, o.evaluator)?;
    let r = server::start(guard.clone()).unwrap();
    Ok(G { guard, proxy: r.proxy, admin: r.admin, dir, clock: o.clock, tmp, webhook: r.webhook, health: r.health })
}

impl G {
    /// The evidence ledger of this Guard. On SQLite it is the file ledger next to the store. On Postgres the replicas
    /// keep no ledger: a ledger writer (here, in the test process) drains the outbox into `<dir>/evidence` first.
    pub fn ledger(&self) -> geo_evidence::Ledger {
        let root = self.dir.join("evidence");
        if pg::enabled() {
            let mut cfg = (*self.guard.cfg()).clone();
            cfg.evidence_dir = Some(root.clone());
            let mut w = geo_guard::ledger_writer::Writer::open(&cfg).unwrap();
            assert!(w.take_over().unwrap(), "another ledger writer holds the lock");
            while w.drain(500).unwrap() > 0 {}
        }
        geo_evidence::Ledger::open(&root).unwrap()
    }

    pub fn advance(&self, ms: u64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
    }

    pub fn now(&self) -> u64 {
        self.clock.load(Ordering::SeqCst)
    }

    pub fn decisions(&self) -> Vec<GuardDecision> {
        let mut v = self.guard.store.decisions(500).unwrap();
        v.reverse();
        v
    }

    pub fn last(&self) -> GuardDecision {
        self.guard.store.decisions(1).unwrap().remove(0)
    }
}

pub fn refund(order: &str, amount: &str, req: &str) -> J {
    json!({"order_id": order, "amount": amount, "refund_request": req})
}

/// Sign a notification the way an approval channel would.
pub fn signed_notify(g: &G, secret: &str, approval: &str, decision: &str, approver: &str, at_ms: u64) -> Response {
    let b = json!({"approval": approval, "decision": decision, "approver": approver, "at_ms": at_ms.to_string(),
        "nonce": util::random_hex(12)});
    notify_body(g, secret, &b)
}

/// Sign and send any notification body (for tests of missing or repeated fields).
pub fn notify_body(g: &G, secret: &str, b: &J) -> Response {
    let raw = b.to_string();
    let sig = util::hmac_sha256_hex(secret.as_bytes(), raw.as_bytes());
    http::fetch(
        &g.admin,
        &Request {
            method: "POST".into(),
            path: "/admin/notify".into(),
            headers: vec![("X-Geo-Signature".into(), sig), ("Content-Type".into(), "application/json".into())],
            body: raw.into_bytes(),
        },
    )
    .unwrap()
}

pub fn http_header(r: &Response, name: &str) -> Option<String> {
    http::header(&r.headers, name).map(str::to_string)
}

/// A relay in front of the provider that forwards requests but drops the
/// replies of the first `drops` requests (the provider commits; the reply is
/// lost on the way back): the lost-ack of the R7 fixtures.
pub fn lossy_relay(upstream: &str, drops: usize) -> String {
    let addr = port();
    let l = std::net::TcpListener::bind(&addr).unwrap();
    let up = upstream.to_string();
    let left = Arc::new(std::sync::atomic::AtomicUsize::new(drops));
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let (up, left) = (up.clone(), left.clone());
            std::thread::spawn(move || {
                let mut w = c.try_clone().unwrap();
                let mut r = std::io::BufReader::new(c);
                while let Ok(Some(req)) = http::read_request(&mut r) {
                    let resp = http::fetch(&up, &req);
                    let drop_it = req.path.starts_with("/v1/refunds")
                        && req.method == "POST"
                        && left.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok();
                    match resp {
                        Ok(resp) if !drop_it => {
                            let _ = http::write_response(&mut w, &resp);
                        }
                        _ => {
                            let _ = w.shutdown(std::net::Shutdown::Both);
                            return;
                        }
                    }
                }
            });
        }
    });
    wait(&addr);
    addr
}
