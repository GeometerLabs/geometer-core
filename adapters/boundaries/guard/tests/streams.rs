//! ADR-0052 slice 14: streams pass through as they are produced, and Guard still records how each call ended. A long
//! GET stream stays open; progress notifications arrive before the result; a stream cut on a call that changes
//! something is an unknown outcome; `tools/list` over a stream pins tools; a reply of an operation with an intent is
//! still read in full. These need the hyper transport (the default); under `GEO_GUARD_TRANSPORT=threads` they are
//! skipped.

mod harness;
use geo_gateway::http::{read_request, write_request};
use harness::*;
use serde_json::{Value as J, json};
use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn skip() -> bool {
    std::env::var("GEO_GUARD_TRANSPORT").is_ok_and(|v| v == "threads")
}

/// One scripted reply: `(wait before, bytes)` pieces, each sent as one chunk; then the stream ends cleanly, or the
/// connection is dropped without the closing chunk.
#[derive(Clone)]
struct Script {
    pieces: Vec<(u64, String)>,
    cut: bool,
}

struct Provider {
    addr: String,
    seen: Arc<Mutex<Vec<geo_gateway::http::Request>>>,
}

/// A provider that answers every request with `script(request)` as a chunked `text/event-stream`.
fn provider(script: impl Fn(&geo_gateway::http::Request) -> Script + Send + Sync + 'static) -> Provider {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let seen = Arc::new(Mutex::new(vec![]));
    let (script, s2) = (Arc::new(script), seen.clone());
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let (script, seen) = (script.clone(), s2.clone());
            std::thread::spawn(move || {
                let mut w = c.try_clone().unwrap();
                let mut r = BufReader::new(c);
                while let Ok(Some(req)) = read_request(&mut r) {
                    let sc = script(&req);
                    seen.lock().unwrap().push(req);
                    let _ = w.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: sess-1\r\nTransfer-Encoding: chunked\r\n\r\n",
                    );
                    for (wait, text) in &sc.pieces {
                        std::thread::sleep(Duration::from_millis(*wait));
                        if write!(w, "{:x}\r\n{}\r\n", text.len(), text).is_err() {
                            return;
                        }
                        let _ = w.flush();
                    }
                    if sc.cut {
                        let _ = w.shutdown(std::net::Shutdown::Both);
                        return;
                    }
                    let _ = w.write_all(b"0\r\n\r\n");
                }
            });
        }
    });
    Provider { addr, seen }
}

/// Send a request and note when each piece of the reply arrives. Returns (offset of arrival, bytes) pieces.
fn timed(guard: &str, req: &geo_gateway::http::Request) -> Vec<(Duration, String)> {
    let mut s = TcpStream::connect(guard).unwrap();
    write_request(&mut s, req).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    let t = Instant::now();
    let mut out = vec![];
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => out.push((t.elapsed(), String::from_utf8_lossy(&buf[..n]).into_owned())),
        }
        if out.iter().map(|(_, b)| b.as_str()).collect::<String>().ends_with("0\r\n\r\n") {
            break;
        }
    }
    out
}

fn at(pieces: &[(Duration, String)], needle: &str) -> Duration {
    pieces.iter().find(|(_, b)| b.contains(needle)).unwrap_or_else(|| panic!("{needle} never arrived: {pieces:?}")).0
}

fn mcp_req(method: &str, body: Option<J>, extra: &[(&str, &str)]) -> geo_gateway::http::Request {
    let mut headers = vec![
        ("Authorization".to_string(), "Bearer tok-ts".to_string()),
        ("Accept".to_string(), "application/json, text/event-stream".to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
    ];
    headers.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    geo_gateway::http::Request {
        method: method.into(),
        path: "/mcp".into(),
        headers,
        body: body.map(|b| b.to_string().into_bytes()).unwrap_or_default(),
    }
}

fn email_call() -> J {
    json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "send_email",
        "arguments": {"to": "ann@shop.example", "subject": "hi", "body": "x"}}})
}

fn event(j: J) -> String {
    format!("event: message\ndata: {j}\n\n")
}

fn wait_for_decision(g: &G, f: impl Fn(&geo_contracts::GuardDecision) -> bool) -> geo_contracts::GuardDecision {
    for _ in 0..100 {
        if let Some(d) = g.decisions().into_iter().rev().find(|d| f(d)) {
            return d;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("no decision matched: {:?}", g.decisions().iter().map(|d| d.reasons.clone()).collect::<Vec<_>>());
}

#[test]
fn a_long_get_stream_stays_open_and_keeps_the_session_id() {
    if skip() {
        return;
    }
    // Eight events, half a second apart: longer than the 3 s upstream timeout, which bounds the wait for the reply's
    // head, not the life of a stream.
    let p = provider(|_| Script {
        pieces: (0..8)
            .map(|i| (500, event(json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {"n": i}}))))
            .collect(),
        cut: false,
    });
    let g = start(Opts::new("enforce", &p.addr, bundle(BundleOpts::default())));
    let pieces = timed(&g.proxy, &mcp_req("GET", None, &[("Mcp-Session-Id", "sess-1")]));
    assert!(at(&pieces, "\"n\":0") < Duration::from_millis(1500), "the first event waited for the whole stream");
    assert!(at(&pieces, "\"n\":7") > Duration::from_millis(3300), "the stream was shorter than the upstream timeout");
    assert!(
        pieces.iter().map(|(_, b)| b.as_str()).collect::<String>().to_lowercase().contains("mcp-session-id: sess-1")
    );
    let seen = p.seen.lock().unwrap();
    assert_eq!(seen[0].method, "GET");
    assert_eq!(geo_gateway::http::header(&seen[0].headers, "mcp-session-id"), Some("sess-1"));
    assert!(
        geo_gateway::http::header(&seen[0].headers, "authorization").is_none(),
        "the agent's credential stays here"
    );
}

#[test]
fn progress_notifications_arrive_before_the_result_and_the_call_is_settled_at_the_end() {
    if skip() {
        return;
    }
    let p = provider(|_| Script {
        pieces: vec![
            (0, event(json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progress": 1}}))),
            (
                800,
                event(
                    json!({"jsonrpc": "2.0", "id": 7, "result": {"content": [{"type": "text", "text": "sent"}], "isError": false}}),
                ),
            ),
        ],
        cut: false,
    });
    let g = start(Opts::new("enforce", &p.addr, bundle(BundleOpts::default())));
    let pieces = timed(&g.proxy, &mcp_req("POST", Some(email_call()), &[]));
    let (progress, result) = (at(&pieces, "notifications/progress"), at(&pieces, "\"isError\":false"));
    assert!(
        result > progress + Duration::from_millis(500),
        "progress {progress:?}, result {result:?}: the reply was buffered"
    );
    let d = wait_for_decision(&g, |d| d.reasons.iter().any(|r| r.contains("stream ended normally")));
    assert!(d.dispatched);
}

#[test]
fn a_stream_cut_on_a_call_that_changes_something_is_an_unknown_outcome() {
    if skip() {
        return;
    }
    let p = provider(|_| Script {
        pieces: vec![(
            0,
            event(json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progress": 1}})),
        )],
        cut: true,
    });
    let g = start(Opts::new("enforce", &p.addr, bundle(BundleOpts::default())));
    let _ = timed(&g.proxy, &mcp_req("POST", Some(email_call()), &[]));
    let d = wait_for_decision(&g, |d| d.reasons.iter().any(|r| r.contains("outcome unknown: the stream was cut")));
    assert!(d.dispatched);
}

#[test]
fn tools_list_over_a_stream_pins_tools() {
    if skip() {
        return;
    }
    let tools = json!({"jsonrpc": "2.0", "id": 2, "result": {"tools": [
        {"name": "send_email", "description": "Send an email to a customer.", "inputSchema": {"type": "object"}},
        {"name": "refund", "description": "Refund an order.", "inputSchema": {"type": "object"}}]}});
    let t2 = tools.clone();
    let p = provider(move |_| Script {
        pieces: vec![
            (0, event(json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {"data": "listing"}}))),
            (300, event(t2.clone())),
        ],
        cut: false,
    });
    let g = start(Opts::new("enforce", &p.addr, bundle(BundleOpts::default())));
    let pieces =
        timed(&g.proxy, &mcp_req("POST", Some(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})), &[]));
    assert!(at(&pieces, "listing") + Duration::from_millis(200) < at(&pieces, "\"tools\""), "passed on as produced");
    let mut n = 0;
    for _ in 0..60 {
        n = admin_get(&g, "/admin/tool-pins")["pins"].as_array().map_or(0, |p| p.len());
        if n == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(n, 2, "both tools pinned from the streamed list");
}

#[test]
fn a_reply_of_an_operation_with_an_intent_is_read_in_full() {
    if skip() {
        return;
    }
    let p = provider(|_| Script {
        pieces: vec![(0, event(json!({"part": 1}))), (600, event(json!({"part": 2})))],
        cut: false,
    });
    let g = start(Opts::new(
        "enforce",
        &p.addr,
        bundle(BundleOpts {
            rules: vec![allowlist_rule(), once_rule()],
            intents: vec![once_intent(false, false)],
            ..Default::default()
        }),
    ));
    let req = geo_gateway::http::Request {
        method: "POST".into(),
        path: "/v1/refunds".into(),
        headers: vec![
            ("Authorization".into(), "Bearer tok-py".into()),
            ("Content-Type".into(), "application/json".into()),
        ],
        body: refund("o-1", "1.00", "s-1").to_string().into_bytes(),
    };
    let pieces = timed(&g.proxy, &req);
    assert!(at(&pieces, "\"part\":1") >= Duration::from_millis(500), "an intent's reply is not streamed: {pieces:?}");
}
