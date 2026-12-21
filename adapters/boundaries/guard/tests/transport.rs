//! ADR-0052 slice 12: Guard's own transport. Provider connections are reused; a provider that closes idle
//! connections does not turn calls into unknown outcomes; an agent that hangs up after the call was sent leaves an
//! unknown outcome (the effect may have happened). The assertions about the pool and the hang-up apply to the hyper
//! transport (the default); under `GEO_GUARD_TRANSPORT=threads` the same calls are made and must still succeed.

mod harness;
use geo_gateway::http;
use geo_guard::transport;
use harness::*;
use serde_json::json;
use std::io::BufReader;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

fn once_bundle() -> BundleOpts {
    BundleOpts {
        rules: vec![allowlist_rule(), once_rule()],
        intents: vec![once_intent(true, false)],
        ..Default::default()
    }
}

fn hyper(g: &G) -> bool {
    g.guard.upstream.pool_stats().is_some()
}

#[test]
fn provider_connections_are_reused() {
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(once_bundle())));
    for i in 0..30 {
        let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "1.00", &format!("rr-{i}")));
        assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    }
    assert_eq!(effects(&d), 30);
    if let Some((connects, reuses)) = g.guard.upstream.pool_stats() {
        assert!(connects <= 3, "30 sequential calls opened {connects} provider connections");
        assert!(reuses >= 27, "only {reuses} calls reused a connection");
    }
    let _ = transport::runtime();
}

/// A provider that answers one request per connection and then closes it, without saying `Connection: close`
/// (what an idle timeout looks like to the client). Each close is counted once it is done, so a test can wait for it
/// (D67): a request written in the instant the provider is closing may or may not have reached it, and Guard rightly
/// calls that an unknown outcome; the test is about a close that has already happened.
fn closing_provider(upstream: &str) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    let addr = port();
    let l = std::net::TcpListener::bind(&addr).unwrap();
    let up = upstream.to_string();
    let closed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c2 = closed.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let (up, closed) = (up.clone(), c2.clone());
            std::thread::spawn(move || {
                let mut w = c.try_clone().unwrap();
                let mut r = BufReader::new(c);
                if let Ok(Some(req)) = http::read_request(&mut r)
                    && let Ok(resp) = http::fetch(&up, &req)
                {
                    let _ = http::write_response(&mut w, &resp);
                }
                std::thread::sleep(Duration::from_millis(3));
                let _ = w.shutdown(std::net::Shutdown::Both);
                closed.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    wait(&addr);
    (addr, closed)
}

/// Wait until `ok` holds (at most 10 s).
fn wait_until(what: &str, ok: impl Fn() -> bool) {
    let t = std::time::Instant::now();
    while !ok() {
        assert!(t.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_provider_that_closes_idle_connections_does_not_make_calls_unknown() {
    let d = double();
    let (p, closed) = closing_provider(&d);
    let g = start(Opts::new("enforce", &p, bundle(once_bundle())));
    for i in 0..25 {
        let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "1.00", &format!("cl-{i}")));
        assert_eq!(r.status, 200, "call {i}: {}", String::from_utf8_lossy(&r.body));
        // Deterministic order (D67): the provider has closed this call's connection, and Guard's pool has seen the
        // close, before the next call is sent. Under load the pool may see it late; it is not a different case.
        wait_until("the provider's close", || closed.load(Ordering::SeqCst) > i);
        wait_until("Guard to see the close", || g.guard.upstream.pool_open_idle().unwrap_or(0) == 0);
    }
    assert_eq!(effects(&d), 25, "every refund happened once");
    let intents = admin_get(&g, "/admin/intents");
    assert!(intents["intents"].as_array().unwrap().iter().all(|i| i["state"] != json!("outcome_unknown")));
}

/// A provider that holds each request for `hold` before passing it on.
fn slow_provider(upstream: &str, hold: Duration, seen: Arc<AtomicBool>) -> String {
    let addr = port();
    let l = std::net::TcpListener::bind(&addr).unwrap();
    let up = upstream.to_string();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let (up, seen) = (up.clone(), seen.clone());
            std::thread::spawn(move || {
                let mut w = c.try_clone().unwrap();
                let mut r = BufReader::new(c);
                while let Ok(Some(req)) = http::read_request(&mut r) {
                    seen.store(true, Ordering::SeqCst);
                    std::thread::sleep(hold);
                    match http::fetch(&up, &req) {
                        Ok(resp) => {
                            let _ = http::write_response(&mut w, &resp);
                        }
                        Err(_) => return,
                    }
                }
            });
        }
    });
    wait(&addr);
    addr
}

#[test]
fn an_agent_that_hangs_up_after_the_call_was_sent_leaves_an_unknown_outcome() {
    let d = double();
    let seen = Arc::new(AtomicBool::new(false));
    let p = slow_provider(&d, Duration::from_millis(1200), seen.clone());
    let g = start(Opts::new("enforce", &p, bundle(once_bundle())));
    {
        let mut s = std::net::TcpStream::connect(&g.proxy).unwrap();
        let body = refund("o-3", "2.00", "hang-1").to_string().into_bytes();
        http::write_request(
            &mut s,
            &http::Request {
                method: "POST".into(),
                path: "/v1/refunds".into(),
                headers: vec![
                    ("Authorization".into(), "Bearer tok-py".into()),
                    ("Content-Type".into(), "application/json".into()),
                ],
                body,
            },
        )
        .unwrap();
        // Wait until the provider has the request, then hang up.
        for _ in 0..100 {
            if seen.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(seen.load(Ordering::SeqCst), "the provider never saw the call");
    }
    if !hyper(&g) {
        return; // the thread transport finishes the call without noticing the agent left
    }
    let mut state = json!(null);
    for _ in 0..100 {
        state = admin_get(&g, "/admin/intents")["intents"][0]["state"].clone();
        if state == json!("outcome_unknown") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(state, json!("outcome_unknown"), "a call cancelled by the agent after sending is recorded as unknown");
    // The blind retry does not send again: it asks the provider, which did act once.
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-3", "2.00", "hang-1"));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(effects(&d), 1);
}

#[test]
fn one_span_per_call_goes_to_the_collector_without_a_credential() {
    if std::env::var("GEO_GUARD_TRANSPORT").is_ok_and(|v| v == "threads") {
        return; // traces belong to the hyper transport
    }
    let d = double();
    let collector = port();
    let l = std::net::TcpListener::bind(&collector).unwrap();
    let got = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let g2 = got.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let mut w = c.try_clone().unwrap();
            let mut r = BufReader::new(c);
            while let Ok(Some(req)) = http::read_request(&mut r) {
                assert_eq!((req.method.as_str(), req.path.as_str()), ("POST", "/v1/traces"));
                g2.lock().unwrap().push(String::from_utf8_lossy(&req.body).into_owned());
                let _ = http::write_response(&mut w, &http::json_response(200, &json!({})));
            }
        }
    });
    let mut o = Opts::new("enforce", &d, bundle(once_bundle()));
    let c2 = collector.clone();
    o.tweak = Some(Box::new(move |c| c.otlp_endpoint = Some(c2.clone())));
    let g = start(o);
    // The credential in a path form must not reach a span.
    let r = send(&g.proxy, "POST", "/_geo_agent/tok-py/v1/refunds?x=secret", &[], Some(&refund("o-1", "1.00", "sp-1")))
        .unwrap();
    assert_eq!(r.status, 200);
    let mut text = String::new();
    for _ in 0..100 {
        text = got.lock().unwrap().join("\n");
        if text.contains("guard.agent") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(text.contains("guard.agent") && text.contains("\"http.route\""), "no span arrived: {text}");
    assert!(text.contains("/_geo_agent/<credential>/v1/refunds"), "{text}");
    assert!(!text.contains("tok-py") && !text.contains("secret"), "a credential or query reached the collector");
}
