//! TLS termination in the HTTP gateway (R11, ADR-0022), in process: the same
//! observation, faults and doubles behind an `https://` name, and every client
//! the gateway cannot serve is reported, never worked around.

use geo_contracts::*;
use geo_gateway::control::{Faults, channel};
use geo_gateway::hgw::{Gateway, Mode, Route};
use geo_gateway::http::{self, Request};
use geo_gateway::tls::{self, Acceptor};
use geo_tls::{Ca, Validity};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde_json::{Value as J, json};
use std::io::BufReader;
use std::net::TcpStream;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const HOST: &str = "api.github.com";

fn port() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("127.0.0.1:{}", l.local_addr().unwrap().port())
}

fn wait(addr: &str) {
    for _ in 0..100 {
        if TcpStream::connect(addr).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("{addr} never listened");
}

struct Tls {
    addr: String,
    admin: String,
    double: String,
    ca: Ca,
    rx: Receiver<Observation>,
    faults: Arc<Faults>,
}

fn setup() -> Tls {
    let d = port();
    let cfg = geo_gateway::double::Config {
        listen: d.clone(),
        account: "acct-1".into(),
        orders: [("o-1".to_string(), "100.00".to_string())].into(),
    };
    std::thread::spawn(move || geo_gateway::double::run(cfg));
    wait(&d);
    let ca = Ca::create("gw-test", &[HOST.into()], Validity::default()).unwrap();
    let leaf = ca.issue(&[HOST.into()]).unwrap();
    let acceptor = Acceptor::from_pem(leaf.cert_pem.as_bytes(), leaf.key_pem.as_bytes(), vec![HOST.into()]).unwrap();
    let (addr, admin) = (port(), port());
    let faults = Arc::new(Faults::default());
    let (emitter, rx) = channel(1024, faults.clone());
    let trial = Arc::new(Mutex::new((Id::new("gen-1").unwrap(), 1)));
    let cfg = geo_gateway::hgw::Config {
        listen: addr.clone(),
        admin: admin.clone(),
        upstream: Some(d.clone()),
        service: "payments".into(),
        mode: Mode::Tool,
        routes: vec![Route { method: "POST".into(), path: "/v1/refunds".into(), operation: "refund".into() }],
        guard: vec![],
        guard_mode: "shadow".into(),
    };
    let g = Gateway::new(cfg, Arc::new(emitter), trial, faults.clone());
    g.set_tls(Arc::new(acceptor));
    std::thread::spawn(move || g.run());
    wait(&addr);
    wait(&admin);
    Tls { addr, admin, double: d, ca, rx, faults }
}

fn client_cfg(ca_pem: &str, alpn: &[&str], identity: Option<(&str, &str)>) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    for c in CertificateDer::pem_slice_iter(ca_pem.as_bytes()) {
        roots.add(c.unwrap()).unwrap();
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let b = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots);
    let mut c = match identity {
        None => b.with_no_client_auth(),
        Some((cert, key)) => b
            .with_client_auth_cert(
                CertificateDer::pem_slice_iter(cert.as_bytes()).map(|c| c.unwrap()).collect(),
                PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap(),
            )
            .unwrap(),
    };
    c.alpn_protocols = alpn.iter().map(|a| a.as_bytes().to_vec()).collect();
    Arc::new(c)
}

/// One HTTPS request as `name` (the server name the client asks for).
fn https(addr: &str, cfg: Arc<ClientConfig>, name: &str, req: &Request) -> std::io::Result<http::Response> {
    let sock = TcpStream::connect(addr)?;
    sock.set_read_timeout(Some(Duration::from_secs(10)))?;
    let conn =
        ClientConnection::new(cfg, ServerName::try_from(name.to_string()).unwrap()).map_err(std::io::Error::other)?;
    let mut s = StreamOwned::new(conn, sock);
    http::write_request(&mut s, req)?;
    http::read_response(&mut BufReader::new(s))
}

fn refund(id: &str) -> Request {
    Request {
        method: "POST".into(),
        path: "/v1/refunds".into(),
        headers: vec![("Content-Type".into(), "application/json".into()), ("Host".into(), HOST.into())],
        body: json!({"order_id": "o-1", "amount": "10.00", "refund_request": id}).to_string().into_bytes(),
    }
}

fn ledger(d: &str) -> usize {
    let r =
        http::fetch(d, &Request { method: "GET".into(), path: "/__geo/ledger".into(), headers: vec![], body: vec![] })
            .unwrap();
    serde_json::from_slice::<J>(&r.body).unwrap()["effects"].as_array().unwrap().len()
}

fn report(admin: &str) -> J {
    let r =
        http::fetch(admin, &Request { method: "GET".into(), path: "/__geo/tls".into(), headers: vec![], body: vec![] })
            .unwrap();
    assert_eq!(r.status, 200);
    serde_json::from_slice(&r.body).unwrap()
}

/// The gateway's TLS findings once one matches `want`, or the list as it stands after 10 s. The gateway records a refused
/// connection after the client has already seen the failure, so a fixed short sleep raced it on a busy machine (the GCP
/// runner, 14 Nov 2026: an empty list after 200 ms). Waiting for the finding keeps the check as strict and only removes the race.
fn kinds_once(admin: &str, want: impl Fn(&[(String, Option<String>)]) -> bool) -> Vec<(String, Option<String>)> {
    let end = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let k = kinds(admin);
        if want(&k) || std::time::Instant::now() >= end {
            return k;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn kinds(admin: &str) -> Vec<(String, Option<String>)> {
    report(admin)["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["kind"].as_str().unwrap().to_string(), e["sni"].as_str().map(String::from)))
        .collect()
}

fn drain(rx: &Receiver<Observation>) -> Vec<Observation> {
    std::thread::sleep(Duration::from_millis(150));
    rx.try_iter().collect()
}

#[test]
fn a_tls_call_reaches_the_double_and_is_observed_like_a_plain_one() {
    let t = setup();
    let cfg = client_cfg(t.ca.cert_pem(), &["http/1.1"], None);
    let r = https(&t.addr, cfg, HOST, &refund("rr-1")).unwrap();
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(ledger(&t.double), 1);
    let obs = drain(&t.rx);
    let names: Vec<_> = obs.iter().map(|o| (o.op.name.as_str(), o.phase)).collect();
    assert!(names.contains(&("payments.refund", Phase::Dispatched)), "{names:?}");
    assert!(names.contains(&("payments.refund", Phase::Completed)), "{names:?}");
    let rep = report(&t.admin);
    assert_eq!(rep["handshakes_completed"], 1);
    assert!(rep["events"].as_array().unwrap().is_empty(), "{rep}");
}

#[test]
fn a_lost_reply_over_tls_is_unknown_and_the_effect_is_committed() {
    let t = setup();
    *t.faults.drop_response.lock().unwrap() = Some("refund".into());
    let cfg = client_cfg(t.ca.cert_pem(), &["http/1.1"], None);
    assert!(https(&t.addr, cfg, HOST, &refund("rr-2")).is_err(), "the caller must not see a reply");
    assert_eq!(ledger(&t.double), 1, "the provider committed the refund");
    let obs = drain(&t.rx);
    let names: Vec<_> = obs.iter().map(|o| (o.op.name.as_str(), o.phase)).collect();
    assert!(names.contains(&("payments.refund", Phase::UnknownOutcome)), "{names:?}");
}

#[test]
fn a_client_that_pins_another_certificate_is_reported_and_reaches_nothing() {
    let t = setup();
    // The client trusts a different CA (as a pinned or private-trust client does).
    let other = Ca::create("pinned", &[HOST.into()], Validity::default()).unwrap();
    let cfg = client_cfg(other.cert_pem(), &["http/1.1"], None);
    assert!(https(&t.addr, cfg, HOST, &refund("rr-3")).is_err());
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(ledger(&t.double), 0);
    let want = (tls::REJECTED_CERTIFICATE.to_string(), Some(HOST.to_string()));
    let k = kinds_once(&t.admin, |k| k.contains(&want));
    assert!(k.contains(&want), "{k:?}");
    assert!(drain(&t.rx).iter().all(|o| o.phase != Phase::Dispatched));
}

#[test]
fn an_http2_only_client_is_reported_not_downgraded() {
    let t = setup();
    let cfg = client_cfg(t.ca.cert_pem(), &["h2"], None);
    assert!(https(&t.addr, cfg, HOST, &refund("rr-4")).is_err());
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(ledger(&t.double), 0);
    let k = kinds_once(&t.admin, |k| k.iter().any(|(kind, _)| kind == tls::H2_ONLY));
    assert!(k.iter().any(|(kind, _)| kind == tls::H2_ONLY), "{k:?}");
    // A client offering both is served over http/1.1.
    let both = client_cfg(t.ca.cert_pem(), &["h2", "http/1.1"], None);
    assert_eq!(https(&t.addr, both, HOST, &refund("rr-5")).unwrap().status, 200);
}

#[test]
fn a_client_with_its_own_certificate_is_refused_and_reported() {
    let t = setup();
    let id = rcgen::generate_simple_self_signed(vec!["client.example".to_string()]).unwrap();
    let cfg = client_cfg(t.ca.cert_pem(), &["http/1.1"], Some((&id.cert.pem(), &id.signing_key.serialize_pem())));
    assert!(https(&t.addr, cfg, HOST, &refund("rr-6")).is_err());
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(ledger(&t.double), 0);
    let want = (tls::MUTUAL_TLS.to_string(), Some(HOST.to_string()));
    let k = kinds_once(&t.admin, |k| k.contains(&want));
    assert!(k.contains(&want), "{k:?}");
}

#[test]
fn a_name_the_gateway_has_no_certificate_for_is_refused_and_no_certificate_is_offered() {
    let t = setup();
    let cfg = client_cfg(t.ca.cert_pem(), &["http/1.1"], None);
    assert!(https(&t.addr, cfg, "evil.example", &refund("rr-7")).is_err());
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(ledger(&t.double), 0);
    let want = (tls::UNKNOWN_NAME.to_string(), Some("evil.example".to_string()));
    let k = kinds_once(&t.admin, |k| k.contains(&want));
    assert!(k.contains(&want), "{k:?}");
}

#[test]
fn a_bare_tcp_probe_is_not_a_finding_but_a_silent_close_after_handshake_is() {
    let t = setup();
    drop(TcpStream::connect(&t.addr).unwrap());
    std::thread::sleep(Duration::from_millis(200));
    assert!(kinds(&t.admin).is_empty(), "a health probe is not a TLS finding");
    // Handshake completes, then the client leaves without a request (a post-connect pin check).
    let cfg = client_cfg(t.ca.cert_pem(), &["http/1.1"], None);
    let sock = TcpStream::connect(&t.addr).unwrap();
    let conn = ClientConnection::new(cfg, ServerName::try_from(HOST.to_string()).unwrap()).unwrap();
    let mut s = StreamOwned::new(conn, sock);
    while s.conn.is_handshaking() {
        s.conn.complete_io(&mut s.sock).unwrap();
    }
    drop(s);
    std::thread::sleep(Duration::from_millis(300));
    let want = (tls::CLOSED_AFTER_HANDSHAKE.to_string(), Some(HOST.to_string()));
    let k = kinds_once(&t.admin, |k| k.contains(&want));
    assert!(k.contains(&want), "{k:?}");
}

#[test]
fn reserved_paths_are_not_reachable_over_tls() {
    let t = setup();
    let cfg = client_cfg(t.ca.cert_pem(), &["http/1.1"], None);
    let mut req = refund("x");
    req.method = "GET".into();
    req.path = "/__geo/tape".into();
    req.body = vec![];
    assert_eq!(https(&t.addr, cfg, HOST, &req).unwrap().status, 403);
}
