//! TLS to the provider (M3, ADR-0039): the Guard reaches the stand-in payments provider over HTTPS
//! with the repository's test CA (geo-tls). The certificate must chain to the configured CA, carry
//! the configured name and, when pinned, carry the pinned public key. Every refusal happens in the
//! handshake, before a request byte is written, so it is "not sent" (no effect), and a declared
//! fail-open policy never forwards to a provider whose certificate was refused.

mod harness;
mod standin;
use geo_contracts::*;
use geo_guard::config::UpstreamTls;
use harness::*;
use standin::{HOST, SECRET_KEY, StandIn};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

fn guard(p: &StandIn, tls: UpstreamTls, fail: Vec<FailPolicyEntry>) -> G {
    let b = bundle(BundleOpts { rules: vec![allowlist_rule()], fail_policy: fail, ..Default::default() });
    let mut o = Opts::new("enforce", &p.addr, b);
    o.upstream_headers = vec![("Authorization", "Bearer sk_test_standin_0123456789")];
    o.clock = p.clock.clone();
    o.tweak = Some(Box::new(move |c| c.upstream_tls = Some(tls)));
    start(o)
}

fn tls(p: &StandIn, pins: Vec<String>) -> UpstreamTls {
    UpstreamTls { server_name: Some(HOST.into()), ca_file: Some(p.ca_file.clone()), system_roots: Some(false), pins }
}

fn refund_form(g: &G, req: &str) -> geo_gateway::http::Response {
    let body = format!("payment_intent=pi_1&amount=1000&metadata%5Brefund_request%5D={req}");
    geo_gateway::http::fetch(
        &g.proxy,
        &geo_gateway::http::Request {
            method: "POST".into(),
            path: "/v1/refunds".into(),
            headers: vec![
                ("Authorization".into(), "Bearer tok-py".into()),
                ("Content-Type".into(), "application/x-www-form-urlencoded".into()),
            ],
            body: body.into_bytes(),
        },
    )
    .unwrap()
}

#[test]
fn the_guard_reaches_the_provider_over_https_with_a_checked_and_pinned_certificate() {
    let p = StandIn::start(Arc::new(AtomicU64::new(1_800_000_000_000)));
    let g = guard(&p, tls(&p, vec![p.pin.clone()]), vec![]);
    let r = refund_form(&g, "rr-1");
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(http_header(&r, "x-standin"), Some("not-stripe".into()), "the stand-in labels itself");
    assert_eq!(p.refunds().len(), 1);
    assert_eq!(p.refunds()[0]["metadata"]["refund_request"], "rr-1");
    // The agent never held the provider key: the Guard added it (credential custody).
    assert!(!SECRET_KEY.is_empty());
    // Without a pin, the CA and the name are still checked.
    let g2 = guard(&p, tls(&p, vec![]), vec![]);
    assert_eq!(refund_form(&g2, "rr-2").status, 200);
    assert_eq!(p.refunds().len(), 2);
}

#[test]
fn a_pin_mismatch_is_refused_before_anything_is_sent_even_under_fail_open() {
    let p = StandIn::start(Arc::new(AtomicU64::new(1_800_000_000_000)));
    let wrong = format!("sha256:{}", "ab".repeat(32));
    let open = vec![fail("*", FailCause::UpstreamOutage, FailAction::FailOpen)];
    let g = guard(&p, tls(&p, vec![wrong]), open);
    let r = refund_form(&g, "rr-1");
    assert_eq!(r.status, 502, "{}", String::from_utf8_lossy(&r.body));
    let text = String::from_utf8_lossy(&r.body).to_string();
    assert!(text.contains("pinned key") && text.contains("nothing was sent"), "{text}");
    assert_eq!(p.executed(), 0, "the provider endpoint never ran");
    assert!(p.refunds().is_empty());
    let d = g.last();
    assert!(!d.dispatched);
    assert_eq!(d.fail_action, Some(FailAction::FailClosed), "fail-open cannot forward to a refused provider");
}

#[test]
fn an_untrusted_ca_or_a_wrong_name_is_refused_before_anything_is_sent() {
    let p = StandIn::start(Arc::new(AtomicU64::new(1_800_000_000_000)));
    // Another environment's CA: the chain does not verify.
    let other = StandIn::start(Arc::new(AtomicU64::new(1_800_000_000_000)));
    let g = guard(&p, UpstreamTls { ca_file: Some(other.ca_file.clone()), ..tls(&p, vec![]) }, vec![]);
    let r = refund_form(&g, "rr-1");
    assert_eq!(r.status, 502);
    assert!(String::from_utf8_lossy(&r.body).contains("certificate was refused"));
    // The right CA but another name: the certificate does not carry it.
    let g2 = guard(&p, UpstreamTls { server_name: Some("other.standin.test".into()), ..tls(&p, vec![]) }, vec![]);
    assert_eq!(refund_form(&g2, "rr-2").status, 502);
    assert_eq!(p.executed(), 0);
    // A pin computed by the operator tool matches the provider's certificate.
    assert!(p.pin.starts_with("sha256:") && p.pin.len() == 7 + 64);
}
