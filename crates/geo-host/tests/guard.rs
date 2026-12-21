//! Guard configuration through the host (R15): a policy proposed from the
//! project's reviewed rules and tool contracts, one plain question, files
//! written and nothing started; a separately running Guard inspected and
//! answered through its admin port; production enforcement only on an
//! explicit confirmation.

use geo_contracts::*;
use geo_gateway::http::{self, Request};
use geo_guard::{config::Config, engine::Guard, server, util};
use geo_host::{Home, app, guard as host_guard, rules};
use serde_json::{Value as J, json};
use std::path::PathBuf;

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications/r7/refund-lost-ack")
}

/// The payments double on a port this test holds from the start (no bind-release-rebind race with tests
/// running in parallel).
fn double() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let a = l.local_addr().unwrap().to_string();
    let cfg = geo_gateway::double::Config {
        listen: a.clone(),
        account: "acct".into(),
        orders: [("o-1".to_string(), "100.00".to_string())].into(),
    };
    std::thread::spawn(move || geo_gateway::double::run_on(l, cfg));
    a
}

/// A Guard runtime on the configuration the host wrote (what `geo guard start` would run as a process).
fn run_guard(dir: &std::path::Path) -> server::Running {
    let cfg = Config::load(&dir.join("guard.toml")).unwrap();
    let g = Guard::new(cfg, util::system_clock(), None).unwrap();
    server::start(g).unwrap()
}

/// The payments deployment in a view (mail is configured too but not started).
fn dep(v: &J) -> &J {
    v["deployments"].as_array().unwrap().iter().find(|d| d["tool"] == json!("payments")).unwrap()
}

fn call(addr: &str, token: &str, path: &str, body: &J) -> (u16, J) {
    let r = http::fetch(
        addr,
        &Request {
            method: "POST".into(),
            path: path.into(),
            headers: vec![
                ("Authorization".into(), format!("Bearer {token}")),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: body.to_string().into_bytes(),
        },
    )
    .unwrap();
    (r.status, serde_json::from_slice(&r.body).unwrap_or(J::Null))
}

#[test]
fn the_host_proposes_asks_once_configures_and_inspects_without_deploying() {
    let home_dir = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let p = app::open_project(&home, proj.path(), Some(&fixture())).unwrap();

    // The proposal: the declared rules of the project, in words, and exactly one question.
    let pr = host_guard::propose(&home, &p.id).unwrap();
    let text = pr.to_string();
    assert!(
        text.contains("at most once")
            && text.contains("needs an approval first")
            && text.contains("goes only to addresses"),
        "{text}"
    );
    assert_eq!(pr["configured"], json!(false));
    let q = &pr["question"];
    assert_eq!(q["recommended"], json!("watch"));
    assert_eq!(q["options"].as_array().unwrap().len(), 2, "one grouped question with a recommended default");
    assert!(q["text"].as_str().unwrap().contains("nothing is deployed"));
    // Nothing is written by proposing.
    assert!(!host_guard::root_dir(&home, &p.id).exists());
    let v = host_guard::view(&home, &p.id).unwrap();
    assert_eq!(v["state"], json!("not_set_up"));

    // "Not now" changes nothing.
    let r = host_guard::setup(&home, &p.id, "not_now", None).unwrap();
    assert_eq!(r["changed"], json!(false));
    assert!(!host_guard::root_dir(&home, &p.id).exists());

    // "Watch first": rules are reviewed up to guard_shadow, files are written, nothing runs.
    let up = double();
    let r = host_guard::setup(&home, &p.id, "watch", Some(&up)).unwrap();
    assert_eq!(r["changed"], json!(true));
    assert!(r["headline"].as_str().unwrap().contains("not running yet and nothing is blocked"));
    let root = host_guard::root_dir(&home, &p.id);
    let pay = root.join("payments");
    for f in ["guard.toml", "bundle.json", "admin.token"] {
        assert!(pay.join(f).exists(), "{f}");
    }
    let cfg = std::fs::read_to_string(pay.join("guard.toml")).unwrap();
    assert!(cfg.contains("mode = \"shadow\"") && cfg.contains("token_sha256"), "{cfg}");
    assert!(
        !cfg.contains(&std::fs::read_to_string(pay.join("admin.token")).unwrap().trim().to_string()),
        "the config never holds a token"
    );
    let bundle = PolicyBundle::decode(&std::fs::read(pay.join("bundle.json")).unwrap()).unwrap();
    assert_eq!(bundle.ceiling, ActivationState::GuardShadow);
    assert_eq!(bundle.rules.len(), 2, "at-most-once and the approval rule; unsupported ones are listed, not bundled");
    assert!(
        bundle.fail_policy.iter().all(|f| f.action == FailAction::FailClosed),
        "the default fail policy is fail-closed"
    );
    // The reviews were recorded against each rule's exact digest.
    for br in &bundle.rules {
        let a = rules::activation_of(&home, &br.rule.digest).unwrap().unwrap();
        assert_eq!(a.state, ActivationState::GuardShadow);
        assert!(a.reviews.iter().all(|r| r.accepted && r.rule_digest == br.rule.digest));
    }
    let v = host_guard::view(&home, &p.id).unwrap();
    assert_eq!(v["state"], json!("stopped"), "set up, not running: nothing is watched");
    assert!(v["headline"].as_str().unwrap().contains("not running"));

    // Start the Guard as its own runtime (a process in `geo guard start`) and watch a large refund.
    let running = run_guard(&pay);
    let agent_token = std::fs::read_dir(pay.join("agents"))
        .unwrap()
        .next()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap().trim().to_string())
        .unwrap();
    let (status, _) = call(
        &running.proxy,
        &agent_token,
        "/v1/refunds",
        &json!({"order_id": "o-1", "amount": "60.00", "refund_request": "rr-1"}),
    );
    assert_eq!(status, 200, "watch mode lets the call through");
    let v = host_guard::view(&home, &p.id).unwrap();
    assert_eq!(v["state"], json!("watching"));
    let plain = v["decisions"][0]["plain"].as_str().unwrap();
    assert!(
        plain.starts_with("Would have asked for approval for a refund") && plain.contains("Guard is only watching"),
        "{plain}"
    );
    assert_eq!(v["decisions"][0]["prevented"], json!(false));
    assert!(dep(&v)["status"]["boundary"].as_str().unwrap().contains("Watching only"));
    assert!(!dep(&v)["status"]["policy"]["stops_before_dispatch"].as_array().unwrap().is_empty());

    // Production is an explicit decision.
    assert!(host_guard::promote(&home, &p.id, false).unwrap_err().to_string().contains("your decision"));
    let r = host_guard::promote(&home, &p.id, true).unwrap();
    assert!(r["headline"].as_str().unwrap().contains("Restart it to apply"));
    let cfg = std::fs::read_to_string(pay.join("guard.toml")).unwrap();
    assert!(cfg.contains("mode = \"enforce\""));
    let bundle = PolicyBundle::decode(&std::fs::read(pay.join("bundle.json")).unwrap()).unwrap();
    assert!(geo_rules::guard::may_enforce(&bundle) && bundle.version == 2);
    // The running (watch) Guard is untouched until restarted; a restarted one enforces.
    let (status, _) = call(
        &running.proxy,
        &agent_token,
        "/v1/refunds",
        &json!({"order_id": "o-1", "amount": "60.00", "refund_request": "rr-2"}),
    );
    assert_eq!(status, 200, "promotion never changes a running Guard by itself");
    running.stop();
    std::thread::sleep(std::time::Duration::from_millis(100));
    // The restarted Guard keeps its store and rolls the newer promoted bundle out over the stored one.
    let running = run_guard(&pay);
    let (status, held) = call(
        &running.proxy,
        &agent_token,
        "/v1/refunds",
        &json!({"order_id": "o-1", "amount": "60.00", "refund_request": "rr-3"}),
    );
    assert_eq!(status, 202, "{held}");
    let v = host_guard::view(&home, &p.id).unwrap();
    assert_eq!(v["state"], json!("enforcing"));
    let ap = &v["approvals"][0];
    assert!(
        ap["plain"].as_str().unwrap().contains("wants to do: refund")
            && ap["plain"].as_str().unwrap().contains("60.00"),
        "{ap}"
    );
    // Approve from the host (what `geo guard approve <id>` and the Desktop button do): the exact call goes through once.
    let id = ap["id"].as_str().unwrap().to_string();
    host_guard::decide_approval(&home, &p.id, &id, "approve").unwrap();
    let (status, _) = call(
        &running.proxy,
        &agent_token,
        "/v1/refunds",
        &json!({"order_id": "o-1", "amount": "60.00", "refund_request": "rr-3"}),
    );
    assert_eq!(status, 200);
    let (status, _) = call(
        &running.proxy,
        &agent_token,
        "/v1/refunds",
        &json!({"order_id": "o-1", "amount": "60.00", "refund_request": "rr-3"}),
    );
    assert_eq!(status, 202, "the approval was used once");
    assert!(
        host_guard::decide_approval(&home, &p.id, &id, "approve").is_err(),
        "an approval already used cannot be decided again"
    );
    // The kill switch through the host.
    host_guard::kill(&home, &p.id, Some("payments"), true, "test").unwrap();
    assert_eq!(
        call(
            &running.proxy,
            &agent_token,
            "/v1/refunds",
            &json!({"order_id": "o-1", "amount": "5.00", "refund_request": "rr-4"})
        )
        .0,
        503
    );
    let v = host_guard::view(&home, &p.id).unwrap();
    assert_eq!(dep(&v)["status"]["kill_switch"]["on"], json!(true));
}

#[test]
fn a_project_without_reviewed_rules_gets_no_question_and_no_files() {
    let home_dir = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let p = app::open_project(&home, proj.path(), None).unwrap();
    let pr = host_guard::propose(&home, &p.id).unwrap();
    assert!(pr["question"].is_null());
    assert!(pr["headline"].as_str().unwrap().contains("No rule is ready"));
    assert!(host_guard::setup(&home, &p.id, "watch", None).is_err());
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            copy_dir(&p, &to.join(e.file_name()));
        } else {
            std::fs::copy(&p, to.join(e.file_name())).unwrap();
        }
    }
}

/// M3 (ADR-0039) through the host: new setups refuse unlisted tools (also while watching), derive
/// the provider's idempotency key, and pin each operation's tool contract; a changed contract
/// rolled out later holds that operation until a person accepts it, in the CLI and the workspace
/// alike (`review_tool`). `https://` upstreams get TLS checked against the system's roots.
#[test]
fn setup_refuses_unlisted_tools_derives_keys_and_pins_tool_contracts() {
    let home_dir = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let decl = tempfile::tempdir().unwrap();
    copy_dir(&fixture(), decl.path());
    let home = Home::open(home_dir.path()).unwrap();
    let p = app::open_project(&home, proj.path(), Some(decl.path())).unwrap();
    let up = double();
    host_guard::setup(&home, &p.id, "watch", Some(&up)).unwrap();
    let pay = host_guard::root_dir(&home, &p.id).join("payments");
    let cfg = std::fs::read_to_string(pay.join("guard.toml")).unwrap();
    assert!(cfg.contains("unlisted_tools = \"deny\""), "{cfg}");
    let b = PolicyBundle::decode(&std::fs::read(pay.join("bundle.json")).unwrap()).unwrap();
    let refund = b.intents.iter().find(|i| i.operation == "refund").unwrap();
    assert_eq!(refund.derive_key, Some(true));
    assert_eq!(refund.key_lifetime_seconds, Some(86_400));
    let pins = b.contract_pins.clone().unwrap();
    assert!(pins.contains_key("refund"), "{pins:?}");
    let running = run_guard(&pay);
    let agent_token = std::fs::read_dir(pay.join("agents"))
        .unwrap()
        .next()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap().trim().to_string())
        .unwrap();
    let (status, _) = call(
        &running.proxy,
        &agent_token,
        "/v1/refunds",
        &json!({"order_id": "o-1", "amount": "5.00", "refund_request": "rr-1"}),
    );
    assert_eq!(status, 200);
    // The refund agents' lookup of an order's refunds (CHECK_REFUNDS=1) is a declared route, so it
    // keeps working under the new default.
    let lookup = http::fetch(
        &running.proxy,
        &Request {
            method: "GET".into(),
            path: "/v1/refunds?order_id=o-1".into(),
            headers: vec![("Authorization".into(), format!("Bearer {agent_token}"))],
            body: vec![],
        },
    )
    .unwrap();
    assert_eq!(lookup.status, 200, "{}", String::from_utf8_lossy(&lookup.body));
    let listed: J = serde_json::from_slice(&lookup.body).unwrap();
    assert_eq!(listed["data"][0]["refund_request"], json!("rr-1"), "{listed}");
    // While watching, a route the policy does not list is refused (the new default), not forwarded.
    let (status, body) = call(&running.proxy, &agent_token, "/v1/payouts", &json!({"amount": "5.00"}));
    assert_eq!(status, 403, "{body}");
    let t = host_guard::tools(&home, &p.id).unwrap().to_string();
    assert!(t.contains("http:refund") && t.contains("unreviewed"), "{t}");
    // The tool's contract changes; the next promoted bundle pins a different digest.
    let tools = std::fs::read_to_string(decl.path().join("tools.toml")).unwrap();
    std::fs::write(
        decl.path().join("tools.toml"),
        tools.replace("semantics = \"refund/1\"", "semantics = \"refund/2\""),
    )
    .unwrap();
    host_guard::promote(&home, &p.id, true).unwrap();
    running.stop();
    std::thread::sleep(std::time::Duration::from_millis(100));
    let running = run_guard(&pay);
    let (status, body) = call(
        &running.proxy,
        &agent_token,
        "/v1/refunds",
        &json!({"order_id": "o-1", "amount": "5.00", "refund_request": "rr-2"}),
    );
    assert_eq!(status, 202, "held for a review of the changed contract: {body}");
    let v = host_guard::view(&home, &p.id).unwrap();
    let changes = v["tool_changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1, "{v}");
    assert!(changes[0]["plain"].as_str().unwrap().contains("Calls to it are held until you look at the change"));
    host_guard::review_tool(&home, &p.id, "http:refund", true).unwrap();
    let (status, _) = call(
        &running.proxy,
        &agent_token,
        "/v1/refunds",
        &json!({"order_id": "o-1", "amount": "5.00", "refund_request": "rr-2"}),
    );
    assert_eq!(status, 200);
    assert!(host_guard::view(&home, &p.id).unwrap()["tool_changes"].as_array().unwrap().is_empty());
    running.stop();

    // An https:// upstream: TLS with the system's roots for that name.
    host_guard::setup(&home, &p.id, "watch", Some("https://payments.example.com")).unwrap();
    let c = Config::load(&pay.join("guard.toml")).unwrap();
    assert_eq!(c.upstream, "payments.example.com:443");
    let tls = c.upstream_tls.unwrap();
    assert_eq!(tls.server_name.as_deref(), Some("payments.example.com"));
    assert_eq!(tls.system_roots, Some(true));
}

/// M4 (ADR-0040) through the host: each lifecycle step is its own recorded decision; production
/// makes the local person the named approver (approving never uses the admin credential); other
/// approvers get a limit and a credential shown once and never stored here; one agent can be
/// stopped; an exception is granted as the local approver; the view carries what a reviewer needs.
#[test]
fn reviews_approvers_agents_exceptions_and_recorded_decisions_through_the_host() {
    let home_dir = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let p = app::open_project(&home, proj.path(), Some(&fixture())).unwrap();
    let up = double();
    host_guard::setup(&home, &p.id, "watch", Some(&up)).unwrap();
    let kinds = |v: &J| -> Vec<String> {
        v["decisions"].as_array().unwrap().iter().map(|d| d["kind"].as_str().unwrap().to_string()).collect()
    };
    let ds = geo_host::decisions::list(&home, Some(&p.id)).unwrap();
    let k = kinds(&ds);
    for want in ["propose_rule", "accept_meaning", "activate_ci"] {
        assert!(k.iter().any(|x| x == want), "{want} missing: {k:?}");
    }
    assert!(!k.iter().any(|x| x == "deploy_production"), "watching is not production");
    let first = &ds["decisions"][0];
    assert_eq!(first["evidence_age"], json!("unknown"), "unknown evidence age is shown as unknown");
    assert!(first["rule_digest"].as_str().unwrap().starts_with("sha256:"));
    host_guard::promote(&home, &p.id, true).unwrap();
    let k = kinds(&geo_host::decisions::list(&home, Some(&p.id)).unwrap());
    assert!(k.iter().any(|x| x == "deploy_production"), "{k:?}");
    let pay = host_guard::root_dir(&home, &p.id).join("payments");
    let cfg = std::fs::read_to_string(pay.join("guard.toml")).unwrap();
    assert!(cfg.contains("[[approvers]]") && cfg.contains("payments-approver"), "{cfg}");
    let running = run_guard(&pay);
    let agent_token = std::fs::read_dir(pay.join("agents"))
        .unwrap()
        .next()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap().trim().to_string())
        .unwrap();
    let refund = |amount: &str, rr: &str| {
        call(
            &running.proxy,
            &agent_token,
            "/v1/refunds",
            &json!({"order_id": "o-1", "amount": amount, "refund_request": rr}),
        )
    };
    assert_eq!(refund("60.00", "rr-1").0, 202);
    let v = host_guard::view(&home, &p.id).unwrap();
    let ap = &v["approvals"][0];
    assert_eq!(ap["you_may_decide"], json!(true), "{ap}");
    assert!(ap["details"].as_array().unwrap().iter().any(|x| x == "amount: 60.00"), "{ap}");
    assert!(ap["rule_digest"].as_str().unwrap().starts_with("sha256:"));
    assert_eq!(ap["waiting_for"], json!("payments-approver"));
    host_guard::decide_approval(&home, &p.id, ap["id"].as_str().unwrap(), "approve").unwrap();
    assert_eq!(refund("60.00", "rr-1").0, 200);
    // Another approver with a limit: their credential is shown once and not kept here.
    let added = host_guard::add_approver(&home, &p.id, "payments", "maria", Some("80.00")).unwrap();
    let tok = added["token"].as_str().unwrap().to_string();
    let mut all = String::new();
    for e in walk(&host_guard::root_dir(&home, &p.id)) {
        all.push_str(&std::fs::read_to_string(e).unwrap_or_default());
    }
    assert!(!all.contains(&tok), "another person's credential is never written to this home");
    let dir = host_guard::directory(&home, &p.id).unwrap().to_string();
    assert!(dir.contains("maria") && dir.contains("payments-up-to-80-00"), "{dir}");
    host_guard::remove_approver(&home, &p.id, "maria").unwrap();
    // Stop one agent, then allow it again.
    host_guard::stop_agent(&home, &p.id, &agent_id(&pay), true, "looping").unwrap();
    assert_eq!(refund("1.00", "rr-2").0, 503);
    host_guard::stop_agent(&home, &p.id, &agent_id(&pay), false, "").unwrap();
    assert_eq!(refund("1.00", "rr-2").0, 200);
    // An exception granted as the local approver: that order needs no approval for an hour.
    let m: std::collections::BTreeMap<String, String> = [("order_id".to_string(), "o-1".to_string())].into();
    let rule = v["approvals"][0]["rule"].as_str().unwrap().to_string();
    host_guard::grant_exception(&home, &p.id, "payments", &rule, &m, None, 1, "agreed refund").unwrap();
    assert_eq!(refund("70.00", "rr-3").0, 200);
    let v = host_guard::view(&home, &p.id).unwrap();
    assert!(v["exceptions"][0]["plain"].as_str().unwrap().contains("agreed refund"), "{}", v["exceptions"]);
    running.stop();
}

fn agent_id(pay: &std::path::Path) -> String {
    std::fs::read_dir(pay.join("agents"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn walk(d: &std::path::Path) -> Vec<PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else if p.extension().is_none_or(|x| x != "db" && x != "jsonl" && x != "wal" && x != "shm") {
            out.push(p);
        }
    }
    out
}

/// Granting a level was removed (ADR-0069). Files an earlier version wrote under `<project>/authority/` are no longer
/// read, so building a bundle is refused while one is there, instead of dropping their approvals and caps in silence.
#[test]
fn a_bundle_is_not_built_while_grant_files_from_an_earlier_version_are_there() {
    let home_dir = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let p = app::open_project(&home, proj.path(), Some(&fixture())).unwrap();
    let authority = host_guard::root_dir(&home, &p.id).join("authority");
    std::fs::create_dir_all(&authority).unwrap();
    std::fs::write(authority.join("payments.json"), "{}").unwrap();
    let up = double();
    let e = host_guard::setup(&home, &p.id, "watch", Some(&up)).unwrap_err().to_string();
    assert!(e.contains("no longer reads them") && e.contains("Nothing was changed"), "{e}");
    assert!(!host_guard::root_dir(&home, &p.id).join("payments").exists(), "nothing was written");
    let e = host_guard::promote(&home, &p.id, true).unwrap_err().to_string();
    assert!(e.contains("no longer reads them"), "{e}");
    // Reading is still allowed, and moving the folder away lets Guard be set up again.
    host_guard::propose(&home, &p.id).unwrap();
    std::fs::remove_dir_all(&authority).unwrap();
    assert_eq!(host_guard::setup(&home, &p.id, "watch", Some(&up)).unwrap()["changed"], json!(true));
}
