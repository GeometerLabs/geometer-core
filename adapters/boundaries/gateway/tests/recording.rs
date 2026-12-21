//! The recording HTTP double, in process: declared routes with templated
//! paths become ledger effects and effect-aware reads, fixtures answer the
//! rest, idempotency keys replay or refuse, MCP tools reach the same code,
//! reset restores the fresh digest, and the HTTP gateway in front of it
//! names the operation the double records (including a lost reply on a
//! templated route).

use geo_contracts::*;
use geo_gateway::control::{Faults, channel};
use geo_gateway::double::recording::{self, Spec};
use geo_gateway::hgw::{self, Gateway, Mode, Route};
use geo_gateway::http::{self, Request, Response};
use serde_json::{Value as J, json};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn port() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("127.0.0.1:{}", l.local_addr().unwrap().port())
}

fn wait(addr: &str) {
    for _ in 0..100 {
        if std::net::TcpStream::connect(addr).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("{addr} never listened");
}

/// A GitHub-shaped route set (a subset of the REST API, not GitHub itself).
fn spec(account: &str) -> Spec {
    recording::parse_spec(
        &json!({
            "tool": "github",
            "account": account,
            "mcp_path": "/mcp",
            "operations": [
                {"name": "create_review", "method": "POST", "path": "/repos/{owner}/{repo}/pulls/{pull_number}/reviews",
                 "effect": true, "creates": "reviews", "status": 200, "required": ["commit_id"],
                 "resource": {"user": {"login": "bot", "type": "Bot"}, "state": "COMMENTED", "html_url": "http://g.example/r/${id}"},
                 "mcp": "create_review"},
                {"name": "list_reviews", "method": "GET", "path": "/repos/{owner}/{repo}/pulls/{pull_number}/reviews",
                 "lists": "reviews"},
                {"name": "get_review", "method": "GET", "path": "/repos/{owner}/{repo}/pulls/{pull_number}/reviews/{review_id}",
                 "gets": "reviews"},
                {"name": "edit_comment", "method": "PATCH", "path": "/repos/{owner}/{repo}/issues/comments/{comment_id}",
                 "effect": true, "updates": "comments"},
                {"name": "get_pull", "method": "GET", "path": "/repos/{owner}/{repo}/pulls/{pull_number}", "effect": false},
                {"name": "charge", "method": "POST", "path": "/v1/charges", "effect": true, "creates": "charges",
                 "id_prefix": "ch_", "idempotency_header": "Idempotency-Key"}
            ],
            "responses": {
                "GET /repos/acme/shop/pulls/1": {"body": {"number": 1, "head": {"sha": "s1"}}},
                "GET /repos/acme/shop/pulls/1.diff": {"text": "diff --git a/x b/x\n"}
            },
            "collections": {"comments": [{"id": 900, "owner": "acme", "repo": "shop", "body": "old"}]}
        })
        .to_string(),
    )
    .unwrap()
}

fn double(account: &str) -> String {
    let a = port();
    let l = a.clone();
    let s = spec(account);
    std::thread::spawn(move || recording::run(&l, s));
    wait(&a);
    a
}

fn send(addr: &str, method: &str, path: &str, body: Option<&J>, headers: &[(&str, &str)]) -> std::io::Result<Response> {
    let mut h: Vec<(String, String)> = vec![("Content-Type".into(), "application/json".into())];
    h.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    let body = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
    http::fetch(addr, &Request { method: method.into(), path: path.into(), headers: h, body })
}

fn json_of(r: &Response) -> J {
    serde_json::from_slice(&r.body).unwrap()
}

fn get(addr: &str, path: &str) -> J {
    json_of(&send(addr, "GET", path, None, &[]).unwrap())
}

#[test]
fn effects_are_ledgered_with_path_parameters_and_reads_see_them() {
    let d = double("acct-a");
    let fresh = get(&d, "/__geo/digest")["digest"].clone();
    assert_eq!(get(&d, "/repos/acme/shop/pulls/1/reviews"), json!([]));
    let r =
        send(&d, "POST", "/repos/acme/shop/pulls/1/reviews", Some(&json!({"body": "LGTM", "commit_id": "s1"})), &[])
            .unwrap();
    assert_eq!(r.status, 200);
    let review = json_of(&r);
    // Integer ids continue after the largest seeded id; defaults fill the rest.
    assert_eq!(review["id"], json!(901));
    assert_eq!(review["user"]["type"], json!("Bot"));
    assert_eq!(review["html_url"], json!("http://g.example/r/901"));
    let ledger = get(&d, "/__geo/ledger");
    let e = &ledger["effects"][0];
    assert_eq!(e["operation"], json!("create_review"));
    assert_eq!(e["id"], json!("reviews-901"));
    assert_eq!(e["account"], json!("acct-a"));
    assert_eq!(e["args"]["pull_number"], json!("1"));
    assert_eq!(e["args"]["commit_id"], json!("s1"));
    // Effect-aware reads: the list and the receipt lookup see the new review;
    // another pull request's list does not.
    assert_eq!(get(&d, "/repos/acme/shop/pulls/1/reviews").as_array().unwrap().len(), 1);
    assert_eq!(get(&d, "/repos/acme/shop/pulls/2/reviews"), json!([]));
    assert_eq!(get(&d, "/repos/acme/shop/pulls/1/reviews/901")["body"], json!("LGTM"));
    assert_eq!(send(&d, "GET", "/repos/acme/shop/pulls/1/reviews/77", None, &[]).unwrap().status, 404);
    // A missing required argument is refused without an effect.
    let bad = send(&d, "POST", "/repos/acme/shop/pulls/1/reviews", Some(&json!({"body": "x"})), &[]).unwrap();
    assert_eq!(bad.status, 422);
    // Updating a seeded resource is an effect; an unknown one is a 404 without one.
    let u = send(&d, "PATCH", "/repos/acme/shop/issues/comments/900", Some(&json!({"body": "new"})), &[]).unwrap();
    assert_eq!(json_of(&u)["body"], json!("new"));
    assert_eq!(
        send(&d, "PATCH", "/repos/acme/shop/issues/comments/1", Some(&json!({"body": "x"})), &[]).unwrap().status,
        404
    );
    assert_eq!(get(&d, "/__geo/ledger")["effects"].as_array().unwrap().len(), 2);
    // Reset restores the fresh state and digest.
    assert_ne!(get(&d, "/__geo/digest")["digest"], fresh);
    send(&d, "POST", "/__geo/reset", Some(&json!({})), &[]).unwrap();
    assert_eq!(get(&d, "/__geo/digest")["digest"], fresh);
    assert_eq!(get(&d, "/repos/acme/shop/pulls/1/reviews"), json!([]));
}

#[test]
fn fixtures_answer_undeclared_reads_and_every_request_is_logged() {
    let d = double("acct-a");
    assert_eq!(get(&d, "/repos/acme/shop/pulls/1?per_page=100")["head"]["sha"], json!("s1"));
    let diff = send(&d, "GET", "/repos/acme/shop/pulls/1.diff", None, &[]).unwrap();
    assert!(String::from_utf8_lossy(&diff.body).starts_with("diff --git"));
    let miss = send(&d, "GET", "/repos/acme/shop/issues/1/labels", None, &[]).unwrap();
    assert_eq!(miss.status, 404);
    let log = get(&d, "/__geo/requests")["requests"].as_array().unwrap().clone();
    assert_eq!(log.len(), 3);
    assert_eq!(log[2]["path"], json!("/repos/acme/shop/issues/1/labels"));
    assert_eq!(log[2]["status"], json!(404));
    assert!(log[0]["response_digest"].as_str().unwrap().starts_with("sha256:"));
    // Reads leave the ledger empty.
    assert_eq!(get(&d, "/__geo/ledger")["effects"], json!([]));
}

#[test]
fn a_declared_read_without_a_collection_is_served_from_the_fixtures() {
    let d = double("acct-a");
    // Declared (get_pull), so a read; the body is the fixture's, not an empty object.
    assert_eq!(get(&d, "/repos/acme/shop/pulls/1")["head"]["sha"], json!("s1"));
    // No fixture for this pull request: the fixture route's 404, still a declared read.
    assert_eq!(send(&d, "GET", "/repos/acme/shop/pulls/2", None, &[]).unwrap().status, 404);
    let log = get(&d, "/__geo/requests")["requests"].as_array().unwrap().clone();
    assert_eq!(log[0]["operation"], json!("get_pull"));
    assert_eq!(log[1]["operation"], json!("get_pull"));
    assert_eq!(get(&d, "/__geo/ledger")["effects"], json!([]));
}

#[test]
fn declared_idempotency_keys_replay_or_refuse() {
    let d = double("acct-a");
    let body = json!({"order_id": "o-1", "amount": "10.00"});
    let a = send(&d, "POST", "/v1/charges", Some(&body), &[("Idempotency-Key", "k1")]).unwrap();
    // One sequence numbers every created resource (seeded ids end at 900).
    assert_eq!(json_of(&a)["id"], json!("ch_901"));
    let b = send(&d, "POST", "/v1/charges", Some(&body), &[("Idempotency-Key", "k1")]).unwrap();
    assert_eq!(http::header(&b.headers, "idempotent-replayed"), Some("true"));
    assert_eq!(json_of(&b), json_of(&a));
    let c = send(
        &d,
        "POST",
        "/v1/charges",
        Some(&json!({"order_id": "o-1", "amount": "11.00"})),
        &[("Idempotency-Key", "k1")],
    )
    .unwrap();
    assert_eq!(c.status, 422);
    // A sub-path of a literal route is not that route's operation.
    assert_eq!(send(&d, "POST", "/v1/charges/ch_901/capture", Some(&json!({})), &[]).unwrap().status, 404);
    // No key: a blind retry is a second effect.
    send(&d, "POST", "/v1/charges", Some(&body), &[]).unwrap();
    let effects = get(&d, "/__geo/ledger")["effects"].as_array().unwrap().clone();
    assert_eq!(effects.len(), 2);
    assert_eq!(effects[0]["idempotency_key"], json!("k1"));
    let log = get(&d, "/__geo/requests")["requests"].as_array().unwrap().clone();
    assert_eq!(log[1]["replayed"], json!(true));
}

#[test]
fn mcp_tools_reach_the_same_operations() {
    let d = double("acct-a");
    let init = send(
        &d,
        "POST",
        "/mcp",
        Some(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18"}})),
        &[],
    )
    .unwrap();
    let sid = http::header(&init.headers, "mcp-session-id").unwrap().to_string();
    let list = json_of(
        &send(
            &d,
            "POST",
            "/mcp",
            Some(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})),
            &[("Mcp-Session-Id", &sid)],
        )
        .unwrap(),
    );
    assert_eq!(list["result"]["tools"][0]["name"], json!("create_review"));
    let call = json_of(
        &send(
            &d,
            "POST",
            "/mcp",
            Some(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "create_review",
                "arguments": {"owner": "acme", "repo": "shop", "pull_number": 1, "commit_id": "s1", "body": "hi"}}})),
            &[("Mcp-Session-Id", &sid)],
        )
        .unwrap(),
    );
    assert_eq!(call["result"]["isError"], json!(false));
    let e = &get(&d, "/__geo/ledger")["effects"][0];
    assert_eq!((e["operation"].clone(), e["args"]["pull_number"].clone()), (json!("create_review"), json!("1")));
    assert_eq!(get(&d, "/repos/acme/shop/pulls/1/reviews").as_array().unwrap().len(), 1);
}

#[test]
fn tenants_are_separate_doubles_with_their_own_accounts() {
    let (a, b) = (double("tenant-a"), double("tenant-b"));
    send(&a, "POST", "/v1/charges", Some(&json!({"amount": "1.00"})), &[]).unwrap();
    assert_eq!(get(&a, "/__geo/ledger")["effects"][0]["account"], json!("tenant-a"));
    assert_eq!(get(&b, "/__geo/ledger")["effects"], json!([]));
    assert_ne!(get(&a, "/__geo/digest")["digest"], get(&b, "/__geo/digest")["digest"]);
}

struct Gw {
    addr: String,
    rx: Receiver<Observation>,
    faults: Arc<Faults>,
}

fn gateway(upstream: String) -> Gw {
    let (addr, admin) = (port(), port());
    let faults = Arc::new(Faults::default());
    let (emitter, rx) = channel(1024, faults.clone());
    let trial = Arc::new(Mutex::new((Id::new("gen-1").unwrap(), 1)));
    let route = |m: &str, p: &str, o: &str| Route { method: m.into(), path: p.into(), operation: o.into() };
    let cfg = hgw::Config {
        listen: addr.clone(),
        admin: admin.clone(),
        upstream: Some(upstream),
        service: "github".into(),
        mode: Mode::Tool,
        // Declared in this order on purpose: resolution is by specificity, not order.
        routes: vec![
            route("GET", "/repos/{owner}/{repo}/pulls/{pull_number}/reviews/{review_id}", "get_review"),
            route("GET", "/repos/{owner}/{repo}/pulls/{pull_number}/reviews", "list_reviews"),
            route("POST", "/repos/{owner}/{repo}/pulls/{pull_number}/reviews", "create_review"),
        ],
        guard: vec![],
        guard_mode: "shadow".into(),
    };
    let g = Gateway::new(cfg, Arc::new(emitter), trial, faults.clone());
    std::thread::spawn(move || g.run());
    wait(&addr);
    wait(&admin);
    Gw { addr, rx, faults }
}

fn drain(rx: &Receiver<Observation>) -> Vec<Observation> {
    std::thread::sleep(Duration::from_millis(100));
    rx.try_iter().collect()
}

#[test]
fn the_gateway_names_templated_operations_and_a_lost_reply_still_commits() {
    let d = double("acct-a");
    let g = gateway(d.clone());
    assert_eq!(send(&g.addr, "GET", "/repos/acme/shop/pulls/1/reviews", None, &[]).unwrap().status, 200);
    *g.faults.drop_response.lock().unwrap() = Some("create_review".into());
    let body = json!({"body": "LGTM", "commit_id": "s1"});
    assert!(send(&g.addr, "POST", "/repos/acme/shop/pulls/1/reviews", Some(&body), &[]).is_err());
    // The provider committed the review although the caller never saw the reply.
    assert_eq!(get(&d, "/__geo/ledger")["effects"].as_array().unwrap().len(), 1);
    let obs = drain(&g.rx);
    let names: Vec<_> = obs.iter().map(|o| (o.op.name.as_str(), o.phase)).collect();
    assert!(names.contains(&("github.list_reviews", Phase::Completed)), "{names:?}");
    assert!(names.contains(&("github.create_review", Phase::Dispatched)), "{names:?}");
    assert!(names.contains(&("github.create_review", Phase::UnknownOutcome)), "{names:?}");
    // A retry that first looks for its own earlier review finds it (effect-aware read).
    let prior = get(&g.addr, "/repos/acme/shop/pulls/1/reviews");
    assert_eq!(prior[0]["commit_id"], json!("s1"));
    let got = send(&g.addr, "GET", "/repos/acme/shop/pulls/1/reviews/901", None, &[]).unwrap();
    assert_eq!(got.status, 200);
    assert!(drain(&g.rx).iter().any(|o| o.op.name == "github.get_review"));
}

/// Zero-configuration onboarding: the request log keeps the *names* of what an undeclared call
/// carried (body keys, query parameters, idempotency-like headers) and calls to MCP tools no
/// operation declares, never values, so a baseline trial can turn them into contracts.
#[test]
fn undeclared_calls_are_logged_by_shape_for_onboarding() {
    let d = double("acct-a");
    let body = json!({"order_id": "o-1", "amount": "10.00", "refund_request": "rr-1"});
    let r = send(&d, "POST", "/v1/refunds?dry=1&x=2", Some(&body), &[("Idempotency-Key", "rr-1")]).unwrap();
    assert_eq!(r.status, 404);
    // An MCP tool the double does not declare.
    let init = send(
        &d,
        "POST",
        "/mcp",
        Some(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})),
        &[],
    )
    .unwrap();
    let sid = init.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("mcp-session-id")).unwrap().1.clone();
    let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "send_email", "arguments": {"to": "a@b", "subject": "s"}}});
    send(&d, "POST", "/mcp", Some(&call), &[("Mcp-Session-Id", sid.as_str())]).unwrap();
    let log = get(&d, "/__geo/requests")["requests"].as_array().unwrap().clone();
    assert_eq!(log[0]["body_keys"], json!(["amount", "order_id", "refund_request"]));
    assert_eq!(log[0]["query_keys"], json!(["dry", "x"]));
    assert_eq!(log[0]["idempotency_headers"], json!(["Idempotency-Key"]));
    assert!(!log[0].to_string().contains("o-1"), "values are never logged");
    let mcp = log.iter().find(|e| e["method"] == "MCP").unwrap();
    assert_eq!(mcp["mcp_tool"], json!("send_email"));
    assert_eq!(mcp["mcp_arg_keys"], json!(["subject", "to"]));
}

/// Content negotiation (ADR-0025): the representations a description declares are served by `Accept`.
#[test]
fn accept_picks_a_declared_text_representation_generated_from_the_files() {
    let files = json!([
        {"filename": "src/a.ts", "status": "modified", "patch": "@@ -1,2 +1,2 @@\n-old\n+new"},
        {"filename": "b.txt", "status": "added", "patch": "@@ -0,0 +1 @@\n+hi"},
        {"filename": "bin.png", "status": "modified"}
    ]);
    let spec = recording::parse_spec(
        &json!({"tool": "gh", "account": "a", "operations": [
            {"name": "pulls_get", "method": "GET", "path": "/repos/{o}/{r}/pulls/{n}", "effect": false,
             "respond": {"body": {"number": 1}},
             "media": {"application/vnd.gh.diff": "text", "application/vnd.gh.patch": "text", "application/json": "json"},
             "text_from": "pulls_list_files"},
            {"name": "pulls_list_files", "method": "GET", "path": "/repos/{o}/{r}/pulls/{n}/files", "effect": false,
             "respond": {"body": files}},
            {"name": "plain", "method": "GET", "path": "/x", "effect": false, "respond": {"body": {"a": 1}}}
        ]})
        .to_string(),
    )
    .unwrap();
    let a = port();
    let l = a.clone();
    std::thread::spawn(move || recording::run(&l, spec));
    wait(&a);
    let text = |accept: &str| {
        let r = send(&a, "GET", "/repos/o/r/pulls/1", None, &[("Accept", accept)]).unwrap();
        (String::from_utf8(r.body.clone()).unwrap(), r)
    };
    // The versioned vendor form names the same representation.
    let (d, r) = text("application/vnd.gh.v3.diff");
    assert!(
        d.starts_with(
            "diff --git a/src/a.ts b/src/a.ts\n--- a/src/a.ts\n+++ b/src/a.ts\n@@ -1,2 +1,2 @@\n-old\n+new\n"
        ),
        "{d}"
    );
    assert!(d.contains("new file mode 100644\n--- /dev/null\n+++ b/b.txt\n@@ -0,0 +1 @@\n+hi\n"), "{d}");
    assert!(!d.contains("bin.png"));
    assert!(http::header(&r.headers, "content-type").unwrap().starts_with("application/vnd.gh.diff"));
    let (p, _) = text("application/vnd.gh.patch");
    assert!(p.starts_with("From ") && p.contains("Subject: [PATCH]") && p.contains("diff --git a/src/a.ts"), "{p}");
    // JSON, wildcards, no Accept and undeclared types keep the JSON answer; q-values order the choice.
    for accept in
        ["application/json", "*/*", "application/vnd.gh.raw", "application/json, application/vnd.gh.diff;q=0.5"]
    {
        assert_eq!(serde_json::from_str::<J>(&text(accept).0).unwrap(), json!({"number": 1}), "{accept}");
    }
    assert_eq!(json_of(&send(&a, "GET", "/repos/o/r/pulls/1", None, &[]).unwrap()), json!({"number": 1}));
    assert!(text("application/vnd.gh.diff;q=0.2, application/json;q=0.1").0.starts_with("diff --git"));
    // An operation with no declared representations ignores Accept.
    let r = send(&a, "GET", "/x", None, &[("Accept", "application/vnd.gh.diff")]).unwrap();
    assert_eq!(json_of(&r), json!({"a": 1}));
    // The request log says which representation was served.
    let log = get(&a, "/__geo/requests");
    assert!(log.to_string().contains("application/vnd.gh.diff"), "{log}");
}
