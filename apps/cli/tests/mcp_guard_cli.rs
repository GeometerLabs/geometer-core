//! ADR-0053 slice M6, end to end through the real binaries: `geo mcp mode <server> guard --config guard.toml`, then
//! `geo mcp proxy` (which hands over to `geo-guard mcp-stdio`) in front of Guard's own fake MCP server. A call above a
//! limit is held in enforce mode and logged as "would have held" in shadow mode; every call leaves one evidence entry
//! (digests, not values); the chain verifies. Needs `geo-guard` and `geo-guard-fake-mcp` built with `test-hooks`
//! (`cargo build -p geo-guard --features test-hooks --bins`). The tests are `#[ignore]`d in the plain lane; the qualification
//! case R15-mcp-guard-wrapper builds the binaries and runs them with `--ignored`.

use geo_contracts::*;
use geo_evidence::export::{self, ExportOptions};
use geo_evidence::{Access, Ledger};
use geo_rules::{activation, binding, guard as policy};
use serde_json::{Value as J, json};
use sha2::{Digest as _, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const GEO: &str = env!("CARGO_BIN_EXE_geo");
const TENANT: &str = "acme";
const TOKEN: &str = "tok-agent-7";

fn target_bin(name: &str) -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    target.join(profile).join(name)
}

fn sha(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// Refunds above 50.00 need an approval; the tools are the fake server's `refund` and `send_email`.
fn bundle() -> PolicyBundle {
    let rule = binding::version(
        Id::new("large-refund-approval").unwrap(),
        RuleBody::CallBoundApproval {
            tool: Id::new("payments").unwrap(),
            operation: "refund".into(),
            amount_field: "amount".into(),
            threshold: Value::Dec("50.00".into()),
            approval_field: "approval".into(),
        },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    );
    let mut a = activation::candidate(&rule);
    for s in [
        ActivationState::IntentReviewed,
        ActivationState::CiEnabled,
        ActivationState::GuardShadow,
        ActivationState::Production,
    ] {
        let review = Review {
            reviewer: Id::new("owner").unwrap(),
            rule_digest: rule.digest.clone(),
            scope: "test".into(),
            accepted: true,
            note: "reviewed".into(),
        };
        a = activation::advance(&a, &rule, s, review).unwrap();
    }
    let route = |kind, path: &str, op: &str| GuardRoute {
        kind,
        method: (kind == RouteKind::Rest).then(|| "POST".into()),
        path: path.into(),
        operation: op.into(),
    };
    policy::build(policy::BundleSpec {
        tenant: Id::new(TENANT).unwrap(),
        name: Id::new("refunds").unwrap(),
        version: 1,
        valid_until_ms: None,
        eval_timeout_ms: 2_000,
        approval_ttl_seconds: 900,
        routes: vec![
            route(RouteKind::Rest, "/mcp", "mcp"),
            route(RouteKind::Mcp, "refund", "refund"),
            route(RouteKind::Mcp, "send_email", "send"),
        ],
        rules: vec![(rule, Some(a))],
        limits: vec![],
        intents: vec![],
        fail_policy: vec![],
    })
    .unwrap()
}

struct Setup {
    _d: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
    dir: PathBuf,
    cfg: PathBuf,
}

/// A project, a Geometer home and a Guard configuration in `mode` (state beside it, evidence under `dir/evidence`).
fn setup(mode: &str, record_values: bool) -> Setup {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let (home, project, dir) = (root.join("home"), root.join("project"), root.join("guard"));
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(project.join("package.json"), "{}").unwrap();
    std::fs::write(dir.join("bundle.json"), bundle().encode()).unwrap();
    let cfg = dir.join("guard.toml");
    std::fs::write(
        &cfg,
        format!(
            r#"listen = "127.0.0.1:0"
admin_listen = "127.0.0.1:0"
deployment = "wrapped"
tenant = "{TENANT}"
tool = "payments"
mode = "{mode}"
upstream = "127.0.0.1:1"
upstream_timeout_ms = 5000
reconcile_interval_ms = 0
state = "{d}/state.db"
bundle = "{d}/bundle.json"

[mcp]
record_values = {record_values}

[[agents]]
id = "agent-1"
token_sha256 = "{agent}"
tenant = "{TENANT}"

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
            d = dir.display(),
            agent = sha(TOKEN),
            admin = sha("admin-token-1"),
        ),
    )
    .unwrap();
    Setup { _d: d, home, project, dir, cfg }
}

fn geo(s: &Setup, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(GEO).arg("--home").arg(&s.home).args(args).current_dir(&s.project).output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

/// Run `geo mcp proxy --name fake -- <fake server>` as a client does; one request at a time. Returns the answers
/// (JSON-RPC lines on stdout only) and the error output.
fn proxy(s: &Setup, token: Option<&str>, requests: &[J]) -> (Vec<J>, String) {
    let fake = target_bin("geo-guard-fake-mcp");
    assert!(
        fake.exists() && target_bin("geo-guard").exists(),
        "build Guard's test binaries first: cargo build -p geo-guard --features test-hooks --bins ({})",
        fake.display()
    );
    let mut c = Command::new(GEO);
    c.arg("--home")
        .arg(&s.home)
        .args(["mcp", "proxy", "--name", "fake", "--"])
        .arg(&fake)
        .current_dir(&s.project)
        .env_remove("GEO_GUARD_AGENT_TOKEN")
        .env("FAKE_MCP_LOG", s.dir.join("effects.log"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(t) = token {
        c.env("GEO_GUARD_AGENT_TOKEN", t);
    }
    let mut child = c.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for l in BufReader::new(out).lines().map_while(Result::ok) {
            let _ = tx.send(l);
        }
    });
    let mut answers = vec![];
    for r in requests {
        writeln!(stdin, "{r}").unwrap();
        stdin.flush().unwrap();
        if r["id"].is_null() {
            continue;
        }
        let Ok(l) = rx.recv_timeout(std::time::Duration::from_secs(60)) else {
            let _ = child.kill();
            let mut err = String::new();
            std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut err).unwrap();
            panic!("no answer to {r}; the proxy said: {err}");
        };
        answers.push(serde_json::from_str::<J>(&l).unwrap_or_else(|e| panic!("stdout is JSON-RPC only ({e}): {l}")));
    }
    drop(stdin);
    let _ = child.wait();
    let mut err = String::new();
    std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut err).unwrap();
    (answers, err)
}

fn tool_call(id: u64, name: &str, args: J) -> J {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}})
}

fn session(calls: Vec<J>) -> Vec<J> {
    let mut v = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    ];
    v.extend(calls);
    v
}

fn effects(s: &Setup) -> Vec<String> {
    std::fs::read_to_string(s.dir.join("effects.log")).unwrap_or_default().lines().map(str::to_string).collect()
}

fn mcp_entries(s: &Setup) -> (Ledger, Vec<J>) {
    let l = Ledger::open(&s.dir.join("evidence")).unwrap();
    let p = export::pack(&l, &Access::Operator, TENANT, &ExportOptions::default()).unwrap();
    let v = p
        .entries
        .iter()
        .filter(|e| e.body_type == "McpCall")
        .map(|e| serde_json::from_str::<J>(&e.body).unwrap())
        .collect();
    (l, v)
}

fn chain_verifies(l: &Ledger) {
    let anchor = l.anchor(TENANT, "test").unwrap();
    let p = export::pack(l, &Access::Operator, TENANT, &ExportOptions::default()).unwrap();
    let r = geo_verify::verify_pack(&p, &[anchor]);
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
}

fn is_error(r: &J) -> bool {
    r["result"]["isError"] == json!(true)
}

#[test]
#[ignore = "needs geo-guard with test-hooks: cargo build -p geo-guard --features test-hooks --bins"]
fn enforce_holds_a_call_above_the_limit_through_the_wrapper_and_the_evidence_verifies() {
    let s = setup("enforce", false);
    let (code, out, err) = geo(&s, &["mcp", "mode", "fake", "guard", "--config", s.cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    let reqs = session(vec![
        tool_call(3, "send_email", json!({"to": "ann@shop.example"})),
        tool_call(4, "refund", json!({"order_id": "o-77", "amount": "60.00", "refund_request": "rr-77"})),
        tool_call(5, "refund", json!({"order_id": "o-78", "amount": "5.00", "refund_request": "rr-78"})),
    ]);
    let (a, err) = proxy(&s, Some(TOKEN), &reqs);
    // The proxy names the mode and the configuration it uses.
    assert!(
        err.contains("fake is in guard mode") && err.contains(&s.cfg.display().to_string()),
        "the mode and the Guard configuration are named: {err}"
    );
    assert_eq!(a.len(), 5, "{a:?}");
    assert!(!is_error(&a[2]), "{:?}", a[2]);
    assert!(is_error(&a[3]), "the large refund is held: {:?}", a[3]);
    assert!(a[3].to_string().contains("held by the Guard"), "{:?}", a[3]);
    assert!(!is_error(&a[4]), "the small refund goes through: {:?}", a[4]);
    let fx = effects(&s);
    assert_eq!(fx.len(), 2, "the held call never reached the server: {fx:?}");
    assert!(fx.iter().all(|l| !l.contains("o-77")));

    // One entry per call: digests, not values.
    let (l, e) = mcp_entries(&s);
    let kinds: Vec<_> = e.iter().map(|b| (b["tool"].as_str().unwrap(), b["decision"].as_str().unwrap())).collect();
    assert_eq!(kinds, [("send_email", "allowed"), ("refund", "held"), ("refund", "allowed")]);
    assert!(e.iter().all(|b| b["server"] == json!("fake")), "the entry names the wrapped server: {e:?}");
    assert_eq!(e[1]["reply"], json!("none"));
    assert_eq!(e[2]["reply"], json!("digest"));
    let all = serde_json::to_string(&e).unwrap();
    assert!(!all.contains("o-77") && !all.contains("ann@shop.example"), "{all}");
    chain_verifies(&l);
    // The policy bundle verifies with Guard's own command.
    let v = Command::new(target_bin("geo-guard")).arg("verify-bundle").arg(s.dir.join("bundle.json")).output().unwrap();
    assert!(v.status.success(), "{}", String::from_utf8_lossy(&v.stderr));
}

#[test]
#[ignore = "needs geo-guard with test-hooks: cargo build -p geo-guard --features test-hooks --bins"]
fn shadow_logs_would_have_held_and_sends_the_call() {
    let s = setup("shadow", false);
    geo(&s, &["mcp", "mode", "fake", "guard", "--config", s.cfg.to_str().unwrap()]);
    let reqs = session(vec![tool_call(
        3,
        "refund",
        json!({"order_id": "o-77", "amount": "60.00", "refund_request": "rr-77"}),
    )]);
    let (a, err) = proxy(&s, Some(TOKEN), &reqs);
    assert!(!is_error(&a[2]), "watching: the call was sent: {:?}", a[2]);
    assert_eq!(effects(&s).len(), 1);
    assert!(err.contains("would have held refund"), "{err}");
    let (l, e) = mcp_entries(&s);
    assert_eq!(e.len(), 1);
    assert_eq!((e[0]["decision"].as_str(), e[0]["enforced"].as_bool()), (Some("would_hold"), Some(false)));
    chain_verifies(&l);
}

#[test]
#[ignore = "needs geo-guard with test-hooks: cargo build -p geo-guard --features test-hooks --bins"]
fn values_are_kept_only_with_the_opt_in() {
    let s = setup("enforce", true);
    geo(&s, &["mcp", "mode", "fake", "guard", "--config", s.cfg.to_str().unwrap()]);
    let reqs = session(vec![tool_call(3, "send_email", json!({"to": "ann@shop.example"}))]);
    proxy(&s, Some(TOKEN), &reqs);
    let (l, e) = mcp_entries(&s);
    assert_eq!(e[0]["values_recorded"], json!(true));
    let p = export::pack(&l, &Access::Operator, TENANT, &ExportOptions::default()).unwrap();
    let seq = p.entries.iter().find(|x| x.body_type == "McpCall").unwrap().seq;
    let v = l.payload(&Access::Operator, TENANT, seq).unwrap();
    assert!(String::from_utf8(v.bytes.unwrap()).unwrap().contains("ann@shop.example"));
    chain_verifies(&l);
}

#[test]
#[ignore = "needs geo-guard with test-hooks: cargo build -p geo-guard --features test-hooks --bins"]
fn a_missing_or_wrong_token_is_a_clear_json_rpc_error_and_nothing_reaches_the_server() {
    let s = setup("enforce", false);
    geo(&s, &["mcp", "mode", "fake", "guard", "--config", s.cfg.to_str().unwrap()]);
    let call = tool_call(3, "send_email", json!({"to": "ann@shop.example"}));
    let (a, _) = proxy(&s, None, std::slice::from_ref(&call));
    assert_eq!(a[0]["error"]["code"], json!(-32001), "{a:?}");
    let m = a[0]["error"]["message"].as_str().unwrap();
    assert!(m.contains("GEO_GUARD_AGENT_TOKEN") && m.contains("Nothing was sent"), "{m}");
    let (a, _) = proxy(&s, Some("not-the-token"), std::slice::from_ref(&call));
    assert_eq!(a[0]["error"]["code"], json!(-32001), "{a:?}");
    assert!(a[0]["error"]["message"].as_str().unwrap().contains("authentication required"), "{a:?}");
    assert!(effects(&s).is_empty(), "nothing reached the server");
}
