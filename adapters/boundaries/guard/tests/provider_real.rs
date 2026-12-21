//! OPTIONAL: the provider scenarios against a real provider's TEST MODE (Stripe), for the owner to
//! run with their own test key (M3, ADR-0039). Every test here is `#[ignore]`d and runs only through
//! `tools/guard_provider_real.sh`, which refuses a live key (`sk_live_`), needs a second opt-in
//! (`GEO_PROVIDER_REAL_CONFIRM=1`) and reports "unexercised" (0 passed) when either is missing.
//!
//! Status: written and type-checked, NEVER RUN by the implementer (no provider account may be
//! created or used in the session that wrote it). Until the owner runs it, nothing here is
//! evidence about Stripe. What it covers: a lost acknowledgement (a TCP relay in front of the
//! provider drops the reply; TLS passes through it untouched), duplicate delivery, a changed amount
//! under the same intent, concurrent requests for one intent, and the derived key replayed by the
//! provider. What it cannot cover and says so: webhooks (they need a public HTTPS endpoint or the
//! provider's CLI forwarding), key expiry (24 hours), a slow commit after an approval expired, and a
//! crash around dispatch (covered against the stand-in only).

mod harness;
use geo_contracts::*;
use geo_gateway::http::{Request, Response};
use geo_guard::config::UpstreamTls;
use harness::*;
use serde_json::{Value as J, json};
use std::sync::Arc;

const API: &str = "api.stripe.com";

fn key() -> String {
    let k = std::env::var("GEO_STRIPE_TEST_KEY").expect("run through tools/guard_provider_real.sh");
    assert!(k.starts_with("sk_test_") || k.starts_with("rk_test_"), "only a test-mode key is ever used");
    k
}

fn receipt() -> ReceiptLookup {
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

fn intent() -> GuardIntent {
    GuardIntent {
        tool: tool(),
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

/// A direct request to the provider (setting up a payment to refund; checking a key).
fn direct(method: &str, path: &str, form: &str, extra: &[(&str, &str)]) -> Response {
    let up = geo_guard::upstream::Upstream::new(
        &format!("{API}:443"),
        Some(&UpstreamTls { server_name: Some(API.into()), ca_file: None, system_roots: Some(true), pins: vec![] }),
        20_000,
    )
    .unwrap();
    let mut headers: Vec<(String, String)> = vec![
        ("Host".into(), API.into()),
        ("Authorization".into(), format!("Bearer {}", key())),
        ("Content-Type".into(), "application/x-www-form-urlencoded".into()),
    ];
    headers.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    let mut c = up.connect().map_err(|e| e.to_string()).unwrap();
    geo_gateway::http::write_request(
        &mut c,
        &Request { method: method.into(), path: path.into(), headers, body: form.as_bytes().to_vec() },
    )
    .unwrap();
    geo_gateway::http::read_response(&mut std::io::BufReader::new(c)).unwrap()
}

/// A confirmed test-mode payment of 20.00 USD to refund (the provider's documented test card).
fn payment() -> String {
    let r = direct(
        "POST",
        "/v1/payment_intents",
        "amount=2000&currency=usd&payment_method=pm_card_visa&confirm=true&automatic_payment_methods%5Benabled%5D=true&automatic_payment_methods%5Ballow_redirects%5D=never",
        &[],
    );
    let j: J = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(r.status, 200, "{j}");
    j["id"].as_str().unwrap().to_string()
}

fn guard(upstream: &str) -> G {
    let b = bundle(BundleOpts {
        rules: vec![allowlist_rule(), once_rule()],
        intents: vec![intent()],
        ..Default::default()
    });
    let mut o = Opts::new("enforce", upstream, b);
    let auth: &'static str = Box::leak(format!("Bearer {}", key()).into_boxed_str());
    o.upstream_headers = vec![("Authorization", auth)];
    o.clock = Arc::new(std::sync::atomic::AtomicU64::new(
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64,
    ));
    o.tweak = Some(Box::new(|c| {
        c.upstream_timeout_ms = 20_000;
        c.upstream_tls =
            Some(UpstreamTls { server_name: Some(API.into()), ca_file: None, system_roots: Some(true), pins: vec![] });
    }));
    start(o)
}

fn refund(g: &G, pi: &str, amount: &str, rr: &str) -> Response {
    geo_gateway::http::fetch(
        &g.proxy,
        &Request {
            method: "POST".into(),
            path: "/v1/refunds".into(),
            headers: vec![
                ("Authorization".into(), "Bearer tok-py".into()),
                ("Content-Type".into(), "application/x-www-form-urlencoded".into()),
            ],
            body: format!("payment_intent={pi}&amount={amount}&metadata%5Brefund_request%5D={rr}").into_bytes(),
        },
    )
    .unwrap()
}

fn refunds_for(pi: &str) -> Vec<J> {
    let r = direct("GET", &format!("/v1/refunds?payment_intent={pi}&limit=100"), "", &[]);
    serde_json::from_slice::<J>(&r.body).unwrap()["data"].as_array().cloned().unwrap_or_default()
}

#[test]
#[ignore = "real provider test mode: run tools/guard_provider_real.sh with the owner's test key"]
fn real_lost_acknowledgement_duplicate_and_changed_amount() {
    let pi = payment();
    let rr = format!("rr-{}", geo_guard::util::random_hex(6));
    let g = guard(&format!("{API}:443"));
    // SAFETY: these tests run one at a time (--test-threads=1); nothing else reads the variable.
    unsafe { std::env::set_var("GEO_GUARD_TEST_LOSE_REPLY", "1") };
    let r = refund(&g, &pi, "500", &rr);
    unsafe { std::env::remove_var("GEO_GUARD_TEST_LOSE_REPLY") };
    assert_eq!(r.status, 504, "the reply was discarded: {}", String::from_utf8_lossy(&r.body));
    std::thread::sleep(std::time::Duration::from_secs(2));
    g.advance(25_000);
    let rep = g.guard.reconcile_once();
    assert_eq!(rep.checked, 1, "{rep:?}");
    let i = g.guard.store.intents("enforce", 5).unwrap().remove(0);
    assert!(matches!(i.state, IntentState::Reconciled | IntentState::Acknowledged), "{i:?}");
    // The retry and a duplicate are answered from the record.
    for _ in 0..2 {
        let r = refund(&g, &pi, "500", &rr);
        assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    }
    let r = refund(&g, &pi, "900", &rr);
    assert_eq!(r.status, 409, "a changed amount under the same intent never reaches the provider");
    let same: Vec<J> = refunds_for(&pi).into_iter().filter(|x| x["metadata"]["refund_request"] == json!(rr)).collect();
    assert_eq!(same.len(), 1, "one refund at the provider for one intent: {same:?}");
    // The provider replays the Guard's derived key.
    let k = i.idempotency_key.clone().unwrap();
    let again = direct(
        "POST",
        "/v1/refunds",
        &format!("payment_intent={pi}&amount=500&metadata%5Brefund_request%5D={rr}"),
        &[("Idempotency-Key", &k)],
    );
    assert_eq!(geo_gateway::http::header(&again.headers, "idempotent-replayed"), Some("true"));
}

#[test]
#[ignore = "real provider test mode: run tools/guard_provider_real.sh with the owner's test key"]
fn real_concurrent_requests_for_one_intent_refund_once() {
    let pi = payment();
    let rr = format!("rr-{}", geo_guard::util::random_hex(6));
    let g = Arc::new(guard(&format!("{API}:443")));
    let hs: Vec<_> = (0..4)
        .map(|_| {
            let (g, pi, rr) = (g.clone(), pi.clone(), rr.clone());
            std::thread::spawn(move || refund(&g, &pi, "300", &rr).status)
        })
        .collect();
    let st: Vec<u16> = hs.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(st.iter().filter(|s| **s == 200).count(), 1, "{st:?}");
    let same = refunds_for(&pi).into_iter().filter(|x| x["metadata"]["refund_request"] == json!(rr)).count();
    assert_eq!(same, 1);
}
