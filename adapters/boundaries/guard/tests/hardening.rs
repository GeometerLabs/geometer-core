//! ADR-0052 slice 6: calls in flight are limited (503 at once, the running calls finish), a smaller body limit,
//! the same machine-readable fields on every refusal (HTTP and MCP), and the production profile.

mod harness;
use geo_contracts::*;
use geo_guard::config::Config;
use harness::*;
use serde_json::{Value as J, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn slow_mail(addr: &str, token: &'static str, ms: u64) -> std::thread::JoinHandle<u16> {
    let a = addr.to_string();
    std::thread::spawn(move || post(&a, token, "/v1/messages", &json!({"to": "a@shop.example", "delay_ms": ms})).status)
}

fn headers(r: &geo_gateway::http::Response, name: &str) -> Option<String> {
    http_header(r, name)
}

#[test]
fn saturation_answers_503_at_once_and_calls_in_flight_finish() {
    let d = double();
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    o.tweak = Some(Box::new(|c: &mut Config| c.max_in_flight = Some(2)));
    let g = Arc::new(start(o));
    let a = slow_mail(&g.proxy, "tok-py", 700);
    let b = slow_mail(&g.proxy, "tok-ts", 700);
    std::thread::sleep(Duration::from_millis(250));
    let t = Instant::now();
    let r = post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "c@shop.example"}));
    assert!(t.elapsed() < Duration::from_millis(300), "busy is answered quickly, took {:?}", t.elapsed());
    assert_eq!(r.status, 503);
    assert_eq!(headers(&r, "retry-after").as_deref(), Some("1"));
    let j = body(&r);
    assert_eq!(j["error"], json!("Guard is busy; nothing was sent"));
    assert_eq!(j["guard"]["code"], json!("busy"));
    assert_eq!((j["guard"]["sent"].as_str(), j["guard"]["retry"].as_str()), (Some("no"), Some("later")));
    // The two calls already running finish and are recorded; the refused one was never sent.
    assert_eq!((a.join().unwrap(), b.join().unwrap()), (200, 200));
    assert_eq!(effects(&d), 2);
    // Room again: it works.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "d@shop.example"})).status, 200);
}

#[test]
fn one_agent_cannot_fill_the_whole_guard() {
    let d = double();
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    o.tweak = Some(Box::new(|c: &mut Config| c.max_in_flight_per_agent = Some(1)));
    let g = Arc::new(start(o));
    let slow = slow_mail(&g.proxy, "tok-py", 600);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "x@shop.example"})).status, 503);
    assert_eq!(post(&g.proxy, "tok-ts", "/v1/messages", &json!({"to": "y@shop.example"})).status, 200);
    assert_eq!(slow.join().unwrap(), 200);
}

#[test]
fn a_body_over_the_limit_is_refused_and_the_default_is_smaller_than_before() {
    let d = double();
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    o.tweak = Some(Box::new(|c: &mut Config| c.max_body_bytes = Some(2_000)));
    let g = start(o);
    let big = json!({"to": "a@shop.example", "body": "x".repeat(5_000)});
    let r = post(&g.proxy, "tok-py", "/v1/messages", &big);
    assert_eq!(r.status, 413, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(body(&r)["guard"]["code"], json!("body_too_large"));
    assert_eq!(effects(&d), 0);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "a@shop.example"})).status, 200);
    // Default: 1 MiB, not the gateway's 16 MiB.
    let g2 = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    let huge = json!({"to": "a@shop.example", "body": "x".repeat(1_100_000)});
    assert_eq!(post(&g2.proxy, "tok-py", "/v1/messages", &huge).status, 413);
}

/// Every refusal an agent can get names why (`code`), whether the call went out (`sent`) and whether to try
/// again (`retry`), without changing `error`, `decision`, `reason` or `detail`.
#[test]
fn every_refusal_carries_code_sent_and_retry() {
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    let check = |r: &geo_gateway::http::Response, status: u16, code: &str, sent: &str, retry: &str| {
        assert_eq!(r.status, status, "{}", String::from_utf8_lossy(&r.body));
        let j = body(r);
        assert!(j["error"].is_string(), "the earlier `error` field stays: {j}");
        let gd = &j["guard"];
        assert_eq!(gd["code"], json!(code), "{j}");
        assert_eq!((gd["sent"].as_str(), gd["retry"].as_str()), (Some(sent), Some(retry)), "{j}");
        assert!(gd["decision"].is_string());
    };
    // Unauthenticated.
    let r = send(&g.proxy, "POST", "/v1/messages", &[], Some(&json!({"to": "a@shop.example"}))).unwrap();
    check(&r, 401, "unauthenticated", "no", "no");
    // Refused by a rule.
    let r = post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "x@evil.example"}));
    check(&r, 403, "refused_by_policy", "no", "no");
    assert!(body(&r)["guard"]["reason"].is_string() && body(&r)["guard"].get("detail").is_some());
    // Held for approval.
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "60.00", "rr-1"));
    check(&r, 202, "held_for_approval", "no", "after_approval");
    // Reserved path.
    let r = send(&g.proxy, "GET", "/__geo/ledger", &[("Authorization", "Bearer tok-py")], None).unwrap();
    check(&r, 403, "refused_by_policy", "no", "no");
    // Store gone: not sent, try later.
    g.guard.store.simulate_unavailable(true);
    let r = post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "a@shop.example"}));
    check(&r, 503, "guard_unavailable", "no", "later");
    g.guard.store.simulate_unavailable(false);
    // MCP: the same fields inside structuredContent.guard.
    let h = [("Authorization", "Bearer tok-ts"), ("Accept", "application/json, text/event-stream")];
    let init = send(
        &g.proxy,
        "POST",
        "/mcp",
        &h,
        Some(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}})),
    )
    .unwrap();
    let sid = http_header(&init, "mcp-session-id").unwrap();
    let hv = [h[0], h[1], ("Mcp-Session-Id", sid.as_str())];
    let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "send_email", "arguments": {"to": "x@evil.example"}}});
    let r = send(&g.proxy, "POST", "/mcp", &hv, Some(&call)).unwrap();
    let j = body(&r);
    assert_eq!(j["result"]["isError"], json!(true));
    let gd: &J = &j["result"]["structuredContent"]["guard"];
    assert_eq!(
        (gd["code"].as_str(), gd["sent"].as_str(), gd["retry"].as_str()),
        (Some("refused_by_policy"), Some("no"), Some("no"))
    );
    assert!(gd["reason"].is_string() && gd["decision"] == json!("deny"));
}

fn write_cfg(dir: &std::path::Path, extra: &str, header: &str) -> std::path::PathBuf {
    std::fs::write(dir.join("bundle.json"), b"{}").unwrap();
    let p = dir.join("guard.toml");
    std::fs::write(
        &p,
        format!(
            "{extra}\nlisten=\"127.0.0.1:0\"\nadmin_listen=\"127.0.0.1:0\"\ndeployment=\"d\"\ntenant=\"acme\"\ntool=\"payments\"\nmode=\"shadow\"\nupstream=\"x:1\"\nstate=\"s.db\"\nbundle=\"bundle.json\"\n[upstream_headers]\n{header}\n[[admins]]\nid=\"o\"\ntoken_sha256=\"{}\"\n",
            geo_guard::util::sha256_hex("t")
        ),
    )
    .unwrap();
    p
}

#[test]
fn the_production_profile_refuses_a_literal_secret_and_an_approver_without_expiry() {
    let t = tempfile::tempdir().unwrap();
    // Development (the default): a literal secret loads, with the warning list.
    let p = write_cfg(t.path(), "", "Authorization = \"Bearer sk_live_abc\"");
    assert_eq!(Config::load(&p).unwrap().literal_secrets, ["upstream_headers.Authorization"]);
    // Production: refused in words, naming the setting and never the value.
    let p = write_cfg(t.path(), "profile = \"production\"", "Authorization = \"Bearer sk_live_abc\"");
    let e = Config::load(&p).unwrap_err();
    assert!(e.contains("production") && e.contains("upstream_headers.Authorization") && !e.contains("sk_live"), "{e}");
    // A file reference is fine.
    std::fs::write(t.path().join("key"), "sk_live_abc\n").unwrap();
    let p = write_cfg(
        t.path(),
        "profile = \"production\"",
        &format!("Authorization = \"${{file:{}}}\"", t.path().join("key").display()),
    );
    assert!(Config::load(&p).unwrap().production());
    // An approver credential written in the file never expires: refused.
    let p = write_cfg(
        t.path(),
        "profile = \"production\"\n[[approvers]]\nid = \"boss\"\ntoken_sha256 = \"abc\"\nroles = []\n",
        "X = \"1\"",
    );
    // (the [[approvers]] table must come after the top-level keys, so rewrite with it last)
    let text = std::fs::read_to_string(&p).unwrap();
    let (head, tail) = text.split_once("[[approvers]]").unwrap();
    let approver = format!("[[approvers]]{}", tail.split("listen").next().unwrap());
    let rest = tail.split_once("roles = []\n").unwrap().1;
    std::fs::write(&p, format!("{head}{rest}\n{approver}")).unwrap();
    let e = Config::load(&p).unwrap_err();
    assert!(e.contains("approver credential") && e.contains("boss") && e.contains("ttl_seconds"), "{e}");
    // An unknown profile is a typo, not silently development.
    let p = write_cfg(t.path(), "profile = \"prod\"", "X = \"1\"");
    assert!(Config::load(&p).unwrap_err().contains("profile must be"));
}

#[test]
fn production_issues_approver_credentials_only_with_an_expiry() {
    let d = double();
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    o.tweak = Some(Box::new(|c: &mut Config| c.profile = Some("production".into())));
    let g = start(o);
    let r = admin_post(&g, "/admin/credentials", &json!({"kind": "approver", "subject": "manager-7"}));
    assert_eq!(r.status, 400);
    assert!(String::from_utf8_lossy(&r.body).contains("no expiry"), "{}", String::from_utf8_lossy(&r.body));
    let r =
        admin_post(&g, "/admin/credentials", &json!({"kind": "approver", "subject": "manager-7", "ttl_seconds": 3600}));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let r = admin_post(&g, "/admin/approvers", &json!({"id": "new-one", "roles": ["any"]}));
    assert_eq!(r.status, 400);
    let r = admin_post(&g, "/admin/approvers", &json!({"id": "new-one", "roles": ["any"], "ttl_seconds": 3600}));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let _ = ActivationState::Production;
}
