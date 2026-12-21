//! A STAND-IN payments provider for the Guard's provider tests (M3, ADR-0039). It is NOT Stripe and
//! is never presented as Stripe: every reply carries `X-Standin: not-stripe`, its fidelity is
//! `simulated`, and the documents say which behaviour is modelled on what.
//!
//! It is stateful and models the refund and idempotency behaviour Stripe documents publicly
//! (docs.stripe.com/api/idempotent_requests, /error-low-level, /webhooks, /api/refunds, read
//! 17 October 2026); the open-source `stripe-mock` was not used because it is stateless and only
//! echoes the Idempotency-Key header (server.go: "We don't do anything with the idempotency key").
//!
//! Modelled:
//! - `POST /v1/refunds` (form-encoded like Stripe, or JSON): `payment_intent`, `amount` in minor
//!   units (cents), `metadata[...]`. A refund starts `pending`; `settle` makes it `succeeded`, or
//!   `failed` for the payment intent `pi_fail`.
//! - `Idempotency-Key`: the first result is saved once execution begins and replayed with
//!   `Idempotent-Replayed: true`; the same key with different parameters is a 400
//!   `idempotency_error`; a key whose request is still executing is a 409 `idempotency_key_in_use`;
//!   validation failures are not saved; a key at least 24 hours old (on the injectable clock) is
//!   pruned and a reuse executes a new request.
//! - `GET /v1/refunds/{id}`; `GET /v1/refunds?payment_intent=&limit=&starting_after=` (newest first,
//!   `has_more` pagination). There is no lookup by metadata (Stripe has none for refunds): a client
//!   lists by payment intent and matches metadata itself.
//! - Signed events (`Stripe-Signature: t=..,v1=HMAC-SHA256(secret, "t.payload")`) delivered late,
//!   twice or out of order, on request.
//! - Faults: a lost request (the connection closes before the endpoint runs), a lost
//!   acknowledgement (the refund commits, the reply is dropped), and a clock jump at commit.
//!
//! Not modelled: approvals (Stripe has none; a refund committed after a Guard approval expired is
//! not refused by the provider), rate limits, card-network failures beyond `pi_fail`, disputes,
//! API versions, Connect accounts.

#![allow(dead_code)]

use geo_gateway::http::{Request, Response, header, read_request, write_response};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::BufReader;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const HOST: &str = "payments.standin.test";
pub const SECRET_KEY: &str = "sk_test_standin_0123456789";
pub const WEBHOOK_SECRET: &str = "whsec_standin_0123456789";
pub const KEY_RETENTION_MS: u64 = 24 * 3600 * 1000;

#[derive(Default, Clone)]
pub struct Faults {
    /// Close the next N refund requests before the endpoint runs (lost request).
    pub drop_request: usize,
    /// Commit the next N refunds and drop their replies (lost acknowledgement).
    pub drop_reply: usize,
    /// Commit this share (per thousand) of refunds and drop their replies, chosen by a fixed pseudo-random sequence
    /// (the production-shaped tests: "10% of replies are lost").
    pub drop_reply_permille: u32,
    /// Advance the shared clock by this much while committing (a slow commit).
    pub advance_at_commit_ms: u64,
    /// Sleep this long (wall clock) while committing: lets a concurrent request see the key in use.
    pub delay_ms: u64,
}

struct Idem {
    fingerprint: String,
    status: u16,
    body: Vec<u8>,
    created_ms: u64,
}

#[derive(Default)]
struct State {
    /// payment intent -> (amount, refunded) in minor units.
    intents: BTreeMap<String, (i64, i64)>,
    refunds: Vec<J>,
    idem: HashMap<String, Idem>,
    in_progress: HashSet<String>,
    events: Vec<J>,
    delivered: usize,
    faults: Faults,
    /// Refund requests whose execution began (a replay or a refused key does not count).
    executed: usize,
    /// Requests answered from a saved idempotent result.
    replayed: usize,
    seq: u64,
}

pub struct StandIn {
    pub addr: String,
    pub host: String,
    pub ca_file: PathBuf,
    /// The SPKI pin of the stand-in's certificate (`sha256:<hex>`).
    pub pin: String,
    pub clock: Arc<AtomicU64>,
    state: Arc<Mutex<State>>,
    _dir: Arc<tempfile::TempDir>,
}

fn err(status: u16, kind: &str, code: Option<&str>, msg: &str) -> Response {
    let mut e = json!({"type": kind, "message": msg});
    if let Some(c) = code {
        e["code"] = json!(c);
    }
    reply(status, &json!({"error": e}))
}

fn reply(status: u16, v: &J) -> Response {
    Response {
        status,
        headers: vec![("Content-Type".into(), "application/json".into()), ("X-Standin".into(), "not-stripe".into())],
        body: serde_json::to_vec(v).unwrap(),
    }
}

fn unpct(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'+' {
            out.push(b' ');
        } else if b[i] == b'%'
            && i + 3 <= b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 2;
        } else {
            out.push(b[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Flat parameters of a form or JSON body (`metadata[x]` kept as the key).
pub fn params(req: &Request) -> Result<BTreeMap<String, String>, String> {
    let ct = header(&req.headers, "content-type").unwrap_or("");
    let mut out = BTreeMap::new();
    if ct.starts_with("application/json") {
        let j: J = serde_json::from_slice(&req.body).map_err(|e| e.to_string())?;
        let J::Object(m) = j else { return Err("body is not an object".into()) };
        for (k, v) in m {
            match v {
                J::Object(inner) => {
                    for (ik, iv) in inner {
                        out.insert(format!("{k}[{ik}]"), iv.as_str().map(str::to_string).unwrap_or(iv.to_string()));
                    }
                }
                J::String(s) => {
                    out.insert(k, s);
                }
                other => {
                    out.insert(k, other.to_string());
                }
            }
        }
        return Ok(out);
    }
    let text = String::from_utf8_lossy(&req.body);
    for kv in text.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        if out.insert(unpct(k), unpct(v)).is_some() {
            return Err(format!("duplicate parameter {k}"));
        }
    }
    Ok(out)
}

fn query(path: &str) -> BTreeMap<String, String> {
    path.split_once('?')
        .map(|(_, q)| q.split('&').filter_map(|kv| kv.split_once('=').map(|(k, v)| (unpct(k), unpct(v)))).collect())
        .unwrap_or_default()
}

pub fn sign(secret: &str, t_secs: u64, payload: &[u8]) -> String {
    let mut msg = format!("{t_secs}.").into_bytes();
    msg.extend_from_slice(payload);
    format!("t={t_secs},v1={}", geo_guard::util::hmac_sha256_hex(secret.as_bytes(), &msg))
}

impl StandIn {
    /// Start the stand-in over HTTPS with a fresh test CA (geo-tls) for `payments.standin.test`.
    pub fn start(clock: Arc<AtomicU64>) -> StandIn {
        let dir = Arc::new(tempfile::tempdir().unwrap());
        let ca = geo_tls::Ca::create("standin", &[HOST.to_string()], Default::default()).unwrap();
        let leaf = ca.issue(&[HOST.to_string()]).unwrap();
        let ca_file = dir.path().join("ca.pem");
        std::fs::write(&ca_file, ca.cert_pem()).unwrap();
        let pin = geo_guard::upstream::spki_pin_of_pem(leaf.cert_pem.as_bytes()).unwrap();
        let certs = vec![CertificateDer::from_pem_slice(leaf.cert_pem.as_bytes()).unwrap()];
        let key = PrivateKeyDer::from_pem_slice(leaf.key_pem.as_bytes()).unwrap();
        let tls = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(certs, key)
                .unwrap(),
        );
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let mut st = State::default();
        for pi in ["pi_1", "pi_2", "pi_3", "pi_4", "pi_fail"] {
            st.intents.insert(pi.into(), (10_000, 0));
        }
        let state = Arc::new(Mutex::new(st));
        let (s2, c2) = (state.clone(), clock.clone());
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (tls, state, clock) = (tls.clone(), s2.clone(), c2.clone());
                std::thread::spawn(move || {
                    let _ = c.set_read_timeout(Some(Duration::from_secs(10)));
                    let Ok(conn) = rustls::ServerConnection::new(tls) else { return };
                    let mut s = rustls::StreamOwned::new(conn, c);
                    let req = {
                        let mut r = BufReader::new(&mut s);
                        match read_request(&mut r) {
                            Ok(Some(req)) => req,
                            _ => return,
                        }
                    };
                    match handle(&req, &state, &clock) {
                        Some(resp) => {
                            let _ = write_response(&mut s, &resp);
                            s.conn.send_close_notify();
                            let _ = s.conn.complete_io(&mut s.sock);
                        }
                        None => {
                            // A dropped request or reply: the connection ends with no answer.
                            let _ = s.sock.shutdown(std::net::Shutdown::Both);
                        }
                    }
                });
            }
        });
        StandIn { addr, host: HOST.into(), ca_file, pin, clock, state, _dir: dir }
    }

    pub fn faults(&self, f: impl FnOnce(&mut Faults)) {
        f(&mut self.state.lock().unwrap().faults)
    }

    pub fn refunds(&self) -> Vec<J> {
        self.state.lock().unwrap().refunds.clone()
    }

    /// Refunds that would move money (not failed or canceled).
    pub fn effective_refunds(&self) -> usize {
        self.refunds().iter().filter(|r| !matches!(r["status"].as_str(), Some("failed" | "canceled"))).count()
    }

    pub fn executed(&self) -> usize {
        self.state.lock().unwrap().executed
    }

    pub fn replayed(&self) -> usize {
        self.state.lock().unwrap().replayed
    }

    /// Settle every pending refund: `succeeded`, or `failed` for `pi_fail`. Emits `refund.updated`
    /// (and `refund.failed`) events.
    pub fn settle(&self) {
        let now = self.clock.load(Ordering::SeqCst);
        let mut st = self.state.lock().unwrap();
        let mut events = vec![];
        for r in st.refunds.iter_mut().filter(|r| r["status"] == "pending") {
            let failed = r["payment_intent"] == "pi_fail";
            r["status"] = json!(if failed { "failed" } else { "succeeded" });
            if failed {
                r["failure_reason"] = json!("declined");
            }
            events.push(("refund.updated", r.clone()));
            if failed {
                events.push(("refund.failed", r.clone()));
            }
        }
        for (k, r) in events {
            if r["status"] == "failed" {
                let pi = r["payment_intent"].as_str().unwrap_or("").to_string();
                let amount = r["amount"].as_i64().unwrap_or(0);
                if let Some(e) = st.intents.get_mut(&pi) {
                    e.1 -= amount;
                }
            }
            push_event(&mut st, k, r, now);
        }
    }

    pub fn events(&self) -> Vec<J> {
        self.state.lock().unwrap().events.clone()
    }

    /// Deliver the not yet delivered events to `addr` (plain HTTP on loopback), signed with
    /// `secret` at the stand-in's clock. `reverse` delivers newest first; `twice` sends each
    /// delivery two times. Returns the HTTP statuses.
    pub fn deliver(&self, addr: &str, secret: &str, reverse: bool, twice: bool) -> Vec<u16> {
        let now = self.clock.load(Ordering::SeqCst);
        let mut evs = {
            let mut st = self.state.lock().unwrap();
            let evs: Vec<J> = st.events[st.delivered..].to_vec();
            st.delivered = st.events.len();
            evs
        };
        if reverse {
            evs.reverse();
        }
        let mut out = vec![];
        for e in evs {
            for _ in 0..(if twice { 2 } else { 1 }) {
                out.push(post_event(addr, secret, now / 1000, &e));
            }
        }
        out
    }

    /// Re-send one already delivered event (a late redelivery), signed now.
    pub fn redeliver(&self, addr: &str, secret: &str, event_index: usize) -> u16 {
        let now = self.clock.load(Ordering::SeqCst);
        let e = self.state.lock().unwrap().events[event_index].clone();
        post_event(addr, secret, now / 1000, &e)
    }

    /// A direct request to the stand-in (the test acting as a client, not through the Guard).
    pub fn request(&self, method: &str, path: &str, headers: &[(&str, &str)], form: &str) -> Response {
        let up = geo_guard::upstream::Upstream::new(
            &self.addr,
            Some(&geo_guard::config::UpstreamTls {
                server_name: Some(HOST.into()),
                ca_file: Some(self.ca_file.clone()),
                system_roots: Some(false),
                pins: vec![],
            }),
            5_000,
        )
        .unwrap();
        let mut h: Vec<(String, String)> = vec![
            ("Host".into(), HOST.into()),
            ("Authorization".into(), format!("Bearer {SECRET_KEY}")),
            ("Content-Type".into(), "application/x-www-form-urlencoded".into()),
        ];
        h.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let req = Request { method: method.into(), path: path.into(), headers: h, body: form.as_bytes().to_vec() };
        let mut c = up.connect().map_err(|e| e.to_string()).unwrap();
        geo_gateway::http::write_request(&mut c, &req).unwrap();
        geo_gateway::http::read_response(&mut BufReader::new(c)).unwrap()
    }
}

fn post_event(addr: &str, secret: &str, t: u64, e: &J) -> u16 {
    let body = serde_json::to_vec(e).unwrap();
    let req = Request {
        method: "POST".into(),
        path: "/provider/events".into(),
        headers: vec![
            ("Content-Type".into(), "application/json".into()),
            ("Stripe-Signature".into(), sign(secret, t, &body)),
        ],
        body,
    };
    geo_gateway::http::fetch(addr, &req).map(|r| r.status).unwrap_or(0)
}

fn push_event(st: &mut State, kind: &str, obj: J, now: u64) {
    st.seq += 1;
    let id = format!("evt_{}", st.seq);
    st.events.push(json!({"id": id, "object": "event", "type": kind, "created": now / 1000,
        "livemode": false, "data": {"object": obj}}));
}

fn handle(req: &Request, state: &Mutex<State>, clock: &AtomicU64) -> Option<Response> {
    let auth = header(&req.headers, "authorization").unwrap_or("");
    if auth != format!("Bearer {SECRET_KEY}") {
        return Some(err(401, "invalid_request_error", None, "Invalid API Key provided (stand-in)"));
    }
    let bare = req.path.split('?').next().unwrap_or("");
    match (req.method.as_str(), bare) {
        ("POST", "/v1/refunds") => create_refund(req, state, clock),
        ("GET", "/v1/refunds") => {
            let q = query(&req.path);
            let st = state.lock().unwrap();
            let limit: usize = q.get("limit").and_then(|l| l.parse().ok()).unwrap_or(10).clamp(1, 100);
            let mut all: Vec<&J> = st
                .refunds
                .iter()
                .rev()
                .filter(|r| q.get("payment_intent").is_none_or(|p| r["payment_intent"] == p.as_str()))
                .collect();
            if let Some(after) = q.get("starting_after") {
                let Some(i) = all.iter().position(|r| r["id"] == after.as_str()) else {
                    return Some(err(400, "invalid_request_error", Some("resource_missing"), "No such refund"));
                };
                all = all.split_off(i + 1);
            }
            let has_more = all.len() > limit;
            let data: Vec<J> = all.into_iter().take(limit).cloned().collect();
            Some(reply(200, &json!({"object": "list", "url": "/v1/refunds", "has_more": has_more, "data": data})))
        }
        ("GET", p) if p.starts_with("/v1/refunds/") => {
            let id = &p["/v1/refunds/".len()..];
            let st = state.lock().unwrap();
            Some(match st.refunds.iter().find(|r| r["id"] == id) {
                Some(r) => reply(200, r),
                None => err(404, "invalid_request_error", Some("resource_missing"), &format!("No such refund: '{id}'")),
            })
        }
        _ => Some(err(404, "invalid_request_error", None, "Unrecognized request URL (stand-in)")),
    }
}

fn create_refund(req: &Request, state: &Mutex<State>, clock: &AtomicU64) -> Option<Response> {
    {
        let mut st = state.lock().unwrap();
        if st.faults.drop_request > 0 {
            st.faults.drop_request -= 1;
            return None;
        }
    }
    let p = match params(req) {
        Ok(p) => p,
        Err(e) => return Some(err(400, "invalid_request_error", Some("parameter_invalid"), &e)),
    };
    let key = header(&req.headers, "idempotency-key").map(str::to_string);
    let fingerprint = format!("{} {} {:?}", req.method, req.path, p);
    let now = clock.load(Ordering::SeqCst);
    if let Some(k) = &key {
        let mut st = state.lock().unwrap();
        // Keys are kept at least 24 hours; this stand-in prunes them exactly then.
        if st.idem.get(k).is_some_and(|r| now.saturating_sub(r.created_ms) >= KEY_RETENTION_MS) {
            st.idem.remove(k);
        }
        if st.in_progress.contains(k) {
            return Some(err(
                409,
                "idempotency_error",
                Some("idempotency_key_in_use"),
                "There is currently another in-progress request using this Idempotent Key. Please try again later.",
            ));
        }
        if let Some(r) = st.idem.get(k) {
            if r.fingerprint != fingerprint {
                return Some(err(
                    400,
                    "idempotency_error",
                    None,
                    "Keys for idempotent requests can only be used with the same parameters they were first used with.",
                ));
            }
            let (status, body) = (r.status, r.body.clone());
            st.replayed += 1;
            let mut resp = Response { status, headers: vec![], body };
            resp.headers.push(("Content-Type".into(), "application/json".into()));
            resp.headers.push(("Idempotent-Replayed".into(), "true".into()));
            resp.headers.push(("X-Standin".into(), "not-stripe".into()));
            return Some(resp);
        }
        st.in_progress.insert(k.clone());
    }
    // Validation: not saved, safe to retry with the key.
    let pi = p.get("payment_intent").cloned().unwrap_or_default();
    let amount = match p.get("amount").map(|a| a.parse::<i64>()) {
        None => None,
        Some(Ok(a)) if a > 0 => Some(a),
        Some(_) => {
            release(state, &key);
            return Some(err(
                400,
                "invalid_request_error",
                Some("parameter_invalid_integer"),
                "Invalid integer: amount",
            ));
        }
    };
    let (delay, advance) = {
        let st = state.lock().unwrap();
        if !st.intents.contains_key(&pi) {
            drop(st);
            release(state, &key);
            return Some(err(
                400,
                "invalid_request_error",
                Some("resource_missing"),
                &format!("No such payment_intent: '{pi}'"),
            ));
        }
        (st.faults.delay_ms, st.faults.advance_at_commit_ms)
    };
    // Execution begins.
    if delay > 0 {
        std::thread::sleep(Duration::from_millis(delay));
    }
    if advance > 0 {
        clock.fetch_add(advance, Ordering::SeqCst);
    }
    let now = clock.load(Ordering::SeqCst);
    let mut st = state.lock().unwrap();
    st.executed += 1;
    let (total, refunded) = st.intents[&pi];
    let amount = amount.unwrap_or(total - refunded);
    let resp = if amount + refunded > total {
        err(
            400,
            "invalid_request_error",
            Some("amount_too_large"),
            "Refund amount is greater than the unrefunded amount on the charge (stand-in)",
        )
    } else {
        st.intents.get_mut(&pi).unwrap().1 += amount;
        let n = st.refunds.len() + 1;
        let metadata: serde_json::Map<String, J> = p
            .iter()
            .filter_map(|(k, v)| {
                k.strip_prefix("metadata[").and_then(|r| r.strip_suffix(']')).map(|m| (m.to_string(), json!(v)))
            })
            .collect();
        let r = json!({"id": format!("re_standin_{n}"), "object": "refund", "amount": amount, "currency": "usd",
            "payment_intent": pi, "status": "pending", "created": now / 1000, "metadata": metadata,
            "reason": p.get("reason"), "failure_reason": null});
        st.refunds.push(r.clone());
        push_event(&mut st, "refund.created", r.clone(), now);
        reply(200, &r)
    };
    if let Some(k) = &key {
        st.in_progress.remove(k);
        st.idem.insert(k.clone(), Idem { fingerprint, status: resp.status, body: resp.body.clone(), created_ms: now });
    }
    if st.faults.drop_reply > 0 && resp.status == 200 {
        st.faults.drop_reply -= 1;
        return None;
    }
    if st.faults.drop_reply_permille > 0 && resp.status == 200 {
        // A fixed sequence (a multiplicative hash of how many requests have executed), so a run can be repeated.
        let roll = (st.executed as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 54;
        if (roll % 1000) < st.faults.drop_reply_permille as u64 {
            return None;
        }
    }
    Some(resp)
}

fn release(state: &Mutex<State>, key: &Option<String>) {
    if let Some(k) = key {
        state.lock().unwrap().in_progress.remove(k);
    }
}
