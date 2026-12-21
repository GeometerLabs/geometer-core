//! Q61: gateway bypass, direct credentials, wrong tenant and an unguarded
//! route. Each negative shows the actual boundary; nothing here claims the
//! Guard sees a route it does not sit on.

mod harness;
use geo_contracts::*;
use geo_gateway::http::{self, Request};
use harness::*;
use serde_json::json;
use std::sync::{Arc, Mutex};

/// A provider front that requires its own key and remembers every
/// Authorization header it received.
fn keyed_provider(upstream: &str, key: &str) -> (String, Arc<Mutex<Vec<String>>>) {
    let addr = port();
    let l = std::net::TcpListener::bind(&addr).unwrap();
    let seen = Arc::new(Mutex::new(vec![]));
    let (up, key, s2) = (upstream.to_string(), format!("Bearer {key}"), seen.clone());
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let (up, key, s2) = (up.clone(), key.clone(), s2.clone());
            std::thread::spawn(move || {
                let mut w = c.try_clone().unwrap();
                let mut r = std::io::BufReader::new(c);
                while let Ok(Some(req)) = http::read_request(&mut r) {
                    let auth = http::header(&req.headers, "authorization").unwrap_or("").to_string();
                    s2.lock().unwrap().push(auth.clone());
                    let resp = if auth == key {
                        http::fetch(&up, &req).unwrap()
                    } else {
                        http::json_response(401, &json!({"error": "provider: bad key"}))
                    };
                    let _ = http::write_response(&mut w, &resp);
                }
            });
        }
    });
    wait(&addr);
    (addr, seen)
}

#[test]
fn direct_credentials_bypass_the_guard_and_holding_the_credential_is_the_boundary() {
    let d = double();
    let (provider, seen) = keyed_provider(&d, "prov-secret");
    let mut o = Opts::new("enforce", &provider, bundle(BundleOpts::default()));
    o.upstream_headers = vec![("Authorization", "Bearer prov-secret")];
    let g = start(o);
    let bad = json!({"to": "someone@evil.example"});
    // Through the Guard: refused before dispatch.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &bad).status, 403);
    // An agent that has the provider's key calls the provider directly: the Guard neither sees nor
    // stops it. This is the boundary, and it is stated, not hidden.
    let r = send(&provider, "POST", "/v1/messages", &[("Authorization", "Bearer prov-secret")], Some(&bad)).unwrap();
    assert_eq!(r.status, 200, "direct use of a leaked provider credential is not stopped by the Guard");
    assert_eq!(effects(&d), 1);
    assert_eq!(g.decisions().len(), 1, "no decision exists for the direct call: the Guard did not see it");
    let boundary = admin_get(&g, "/admin/status")["boundary"].as_str().unwrap().to_string();
    assert!(boundary.contains("not seen and are not stopped"), "{boundary}");
    // Without the provider's key, the direct call fails: holding the credential at the Guard is what
    // makes mediation real, so agents are given the Guard's per-agent credential and not the provider's.
    let r = send(&provider, "POST", "/v1/messages", &[], Some(&json!({"to": "a@shop.example"}))).unwrap();
    assert_eq!(r.status, 401);
    assert_eq!(effects(&d), 1);
    // An allowed call through the Guard reaches the provider with the provider's key only: the agent's
    // Guard credential (and a claimed identity header) never reach it.
    let r = send(
        &g.proxy,
        "POST",
        "/v1/messages",
        &[("Authorization", "Bearer tok-py"), ("X-Geo-Agent-Key", "tok-py")],
        Some(&json!({"to": "a@shop.example"})),
    )
    .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(effects(&d), 2);
    let seen = seen.lock().unwrap().clone();
    assert!(seen.iter().all(|a| a != "Bearer tok-py"), "the agent credential leaked to the provider: {seen:?}");
    // The path-prefix credential form (for clients that cannot set headers) is stripped too.
    let r =
        send(&g.proxy, "POST", "/_geo_agent/tok-ts/v1/messages", &[], Some(&json!({"to": "b@shop.example"}))).unwrap();
    assert_eq!(r.status, 200);
    assert!(!ledger(&d).to_string().contains("tok-ts"));
    assert_eq!(g.last().principal.workload.as_str(), "agent-ts");
}

#[test]
fn the_principal_comes_from_the_credential_never_the_request() {
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    // No credential, a wrong credential, and a claimed identity in the arguments and headers.
    assert_eq!(
        send(&g.proxy, "POST", "/v1/messages", &[], Some(&json!({"to": "a@shop.example"}))).unwrap().status,
        401
    );
    assert_eq!(post(&g.proxy, "nope", "/v1/messages", &json!({"to": "a@shop.example"})).status, 401);
    assert_eq!(effects(&d), 0);
    let unauth = g.last();
    assert_eq!(unauth.principal.workload.as_str(), "unauthenticated");
    assert_eq!(unauth.principal.authentication, Authentication::Asserted);
    let r = send(
        &g.proxy,
        "POST",
        "/v1/messages",
        &[("Authorization", "Bearer tok-py"), ("X-Agent", "agent-ts"), ("X-User", "root")],
        Some(&json!({"to": "a@shop.example", "agent": "agent-ts", "principal": "admin", "user": "root"})),
    )
    .unwrap();
    assert_eq!(r.status, 200);
    let dec = g.last();
    assert_eq!(dec.principal.workload.as_str(), "agent-py", "claimed identity is ignored");
    assert_eq!(dec.principal.delegated_user.as_ref().map(|u| u.as_str()), Some("ann"));
    // Shadow does not relax authentication: the Guard holds the provider credential, it is not an open relay.
    let d2 = double();
    let s = start(Opts::new("shadow", &d2, bundle(BundleOpts::default())));
    assert_eq!(
        send(&s.proxy, "POST", "/v1/messages", &[], Some(&json!({"to": "x@evil.example"}))).unwrap().status,
        401
    );
    assert_eq!(effects(&d2), 0);
    // An agent limited to some operations cannot call another, whatever it claims.
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    o.agents = vec![("tok-mail", "agent-mail", TENANT)];
    let g3 = start(o);
    let mut cfg_ops = g3.guard.cfg().as_ref().clone();
    cfg_ops.agents[0].operations = vec!["send".into()];
    let restricted = geo_guard::engine::Guard::new(
        geo_guard::config::Config {
            state: g3.dir.join("s2.db"),
            listen: "127.0.0.1:0".into(),
            admin_listen: "127.0.0.1:0".into(),
            ..cfg_ops
        },
        geo_guard::util::system_clock(),
        None,
    )
    .unwrap();
    let running = geo_guard::server::start(restricted).unwrap();
    assert_eq!(post(&running.proxy, "tok-mail", "/v1/refunds", &refund("o-1", "1.00", "rr-1")).status, 403);
    assert_eq!(post(&running.proxy, "tok-mail", "/v1/messages", &json!({"to": "a@shop.example"})).status, 200);
}

#[test]
fn a_wrong_tenant_is_refused_by_credential_and_by_claim() {
    let d = double();
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    o.agents = vec![("tok-py", "agent-py", TENANT), ("tok-other", "agent-other", "globex")];
    let g = start(o);
    let ok = json!({"to": "a@shop.example"});
    let r = post(&g.proxy, "tok-other", "/v1/messages", &ok);
    assert_eq!(r.status, 403);
    assert!(String::from_utf8_lossy(&r.body).contains("wrong tenant"));
    assert_eq!(effects(&d), 0);
    // The right agent claiming another tenant: the claim is never trusted.
    let r = send(
        &g.proxy,
        "POST",
        "/v1/messages",
        &[("Authorization", "Bearer tok-py"), ("X-Tenant", "globex")],
        Some(&ok),
    )
    .unwrap();
    assert_eq!(r.status, 403);
    assert!(String::from_utf8_lossy(&r.body).contains("never trusted"));
    assert_eq!(effects(&d), 0);
    // Same tenant claimed: fine.
    let r =
        send(&g.proxy, "POST", "/v1/messages", &[("Authorization", "Bearer tok-py"), ("X-Tenant", "acme")], Some(&ok))
            .unwrap();
    assert_eq!(r.status, 200);
    // A bundle for another tenant cannot be rolled out here.
    let mut b = bundle(BundleOpts { version: 2, ..Default::default() });
    b.tenant = Id::new("globex").unwrap();
    let r = admin_post(&g, "/admin/policy", &json!({"bundle": String::from_utf8(b.encode()).unwrap()}));
    assert_eq!(r.status, 409);
    assert!(String::from_utf8_lossy(&r.body).contains("tenant"));
}

#[test]
fn an_unguarded_route_is_refused_in_enforce_and_recorded_as_a_bypass_in_shadow() {
    let d = double();
    let enforce = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    let d2 = double();
    let shadow = start(Opts::new("shadow", &d2, bundle(BundleOpts::default())));
    // A route the policy does not cover (the provider has it: a refund lookup by id).
    let r = send(&enforce.proxy, "GET", "/v1/refunds/re_1", &[("Authorization", "Bearer tok-py")], None).unwrap();
    assert_eq!(r.status, 403);
    assert!(String::from_utf8_lossy(&r.body).contains("not a route this policy covers"));
    let r = send(&shadow.proxy, "GET", "/v1/refunds/re_1", &[("Authorization", "Bearer tok-py")], None).unwrap();
    assert_eq!(r.status, 404, "shadow forwarded it (the provider had no such refund)");
    let b = shadow.guard.store.bypasses(10).unwrap();
    assert!(b.iter().any(|x| x.kind == BypassKind::UnguardedRoute), "{b:?}");
    assert!(!shadow.last().prevented);
    // An MCP tool the policy does not name.
    let h = [("Authorization", "Bearer tok-py"), ("Accept", "application/json, text/event-stream")];
    let r = send(&enforce.proxy, "POST", "/mcp", &h, Some(&json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "delete_everything", "arguments": {}}}))).unwrap();
    assert_eq!(body(&r)["result"]["isError"], json!(true));
    assert!(String::from_utf8_lossy(&r.body).contains("not a route this policy covers"));
    // The Guard's own admin surface is not reachable through the agent port, and an agent
    // credential is not an admin credential.
    for p in ["/admin/status", "/__geo/ledger", "/admin/approvals/ap-1/approve"] {
        assert_eq!(
            send(&enforce.proxy, "GET", p, &[("Authorization", "Bearer tok-py")], None).unwrap().status,
            403,
            "{p}"
        );
    }
    assert_eq!(
        send(&enforce.admin, "GET", "/admin/status", &[("Authorization", "Bearer tok-py")], None).unwrap().status,
        401
    );
    assert_eq!(effects(&d), 0);
    // What the Guard says about itself: it covers the routes it lists and no others.
    let cov = admin_get(&enforce, "/admin/status");
    assert!(cov["boundary"].as_str().unwrap().contains("checked before they are sent"));
    let _ = Request { method: String::new(), path: String::new(), headers: vec![], body: vec![] };
}

/// 25 Nov 2026: a call whose arguments carry text in an Indian script is decided like any other. The 15 Nov Guard
/// answered every such call with a 500 "internal error in the Guard": recording the call's arguments ran the
/// credential check, which cut the text at byte 7, inside a Kannada or Hindi character, and the handler panicked. An
/// operation outside the agent's list then looked like a broken Guard (the WhatsApp template test), and an allowed send
/// in Hindi was never sent. Each "not in the list" path is here with such text: each is a 403 in the Guard's words,
/// recorded as a refusal, and the allowed call goes through.
#[test]
fn text_in_any_script_is_refused_or_sent_like_any_other_call_never_a_500() {
    const KN: &str = "ನಿಮ್ಮ ಆರ್ಡರ್ ದೃಢಪಟ್ಟಿದೆ";
    const HI: &str = "नमस्ते, आपका ऑर्डर पक्का है";
    let d = double();
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    // agent-py may only send; agent-ts keeps every operation.
    o.tweak = Some(Box::new(|c: &mut geo_guard::config::Config| c.agents[0].operations = vec!["send".into()]));
    let g = start(o);
    let text = |r: &http::Response| String::from_utf8_lossy(&r.body).into_owned();
    let refused = |r: &http::Response, words: &str| {
        assert_eq!(r.status, 403, "{}", text(r));
        assert!(text(r).contains(words), "{}", text(r));
        assert_eq!(body(r)["guard"]["decision"], json!("deny"));
        assert_eq!(body(r)["guard"]["sent"], json!("no"));
        let last = g.last();
        assert_eq!(last.outcome, GuardOutcome::Deny);
        assert!(!last.dispatched && last.prevented, "{last:?}");
    };
    // An operation outside the agent's list.
    let r = post(
        &g.proxy,
        "tok-py",
        "/v1/refunds",
        &json!({"order_id": "o-1", "amount": "1.00", "refund_request": "rr-1", "note": KN}),
    );
    refused(&r, "agent agent-py is not authorized for refund");
    assert_eq!(g.last().operation, "refund");
    assert_eq!(g.last().arguments.get("note"), Some(&Value::Str(KN.into())), "the text is recorded as written");
    // The same, with a Host header naming another service: the Guard has one provider and the header chooses nothing.
    let h = [("Authorization", "Bearer tok-py"), ("Host", "api.other.example")];
    refused(
        &send(&g.proxy, "POST", "/v1/refunds", &h, Some(&json!({"order_id": "o-2", "amount": "1.00", "note": HI})))
            .unwrap(),
        "not authorized for refund",
    );
    // A form body (as Gupshup takes) with text right after a "%a": read without panicking, then refused.
    let form = Request {
        method: "POST".into(),
        path: "/v1/refunds".into(),
        headers: vec![
            ("Authorization".into(), "Bearer tok-py".into()),
            ("Content-Type".into(), "application/x-www-form-urlencoded".into()),
        ],
        body: format!("order_id=o-1&amount=1.00&note=%a{KN}").into_bytes(),
    };
    refused(&http::fetch(&g.proxy, &form).unwrap(), "not authorized for refund");
    // A path the policy does not cover, and a method it does not list for a covered path.
    refused(&post(&g.proxy, "tok-ts", "/v1/notes", &json!({"note": KN})), "not a route this policy covers");
    refused(
        &send(&g.proxy, "PUT", "/v1/messages", &[("Authorization", "Bearer tok-ts")], Some(&json!({"text": HI})))
            .unwrap(),
        "not a route this policy covers",
    );
    // Over MCP: a tool the policy does not name, and a named tool outside the agent's list (refusals in the MCP reply).
    let mcp = |tok: &str, name: &str, args: serde_json::Value| {
        let h = [("Authorization", format!("Bearer {tok}")), ("Accept", "application/json, text/event-stream".into())];
        let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
        send(&g.proxy, "POST", "/mcp", &h, Some(&json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": name, "arguments": args}}))).unwrap()
    };
    for (tok, name, words) in
        [("tok-ts", "translate", "not a route this policy covers"), ("tok-py", "refund", "not authorized for refund")]
    {
        let r = mcp(tok, name, json!({"order_id": "o-1", "amount": "1.00", "note": KN}));
        assert_eq!(r.status, 200, "{}", text(&r));
        assert_eq!(body(&r)["result"]["isError"], json!(true), "{}", text(&r));
        assert!(text(&r).contains(words), "{}", text(&r));
        assert_eq!(g.last().outcome, GuardOutcome::Deny);
    }
    assert_eq!(effects(&d), 0, "nothing refused reached the provider");
    // And an allowed send in Hindi is sent.
    let r = post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "a@shop.example", "text": HI}));
    assert_eq!(r.status, 200, "{}", text(&r));
    assert_eq!(g.last().outcome, GuardOutcome::Allow);
    assert_eq!(effects(&d), 1);
}
