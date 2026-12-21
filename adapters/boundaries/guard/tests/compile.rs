//! `geo-guard compile` end to end: the shipped Bookings templates compile and start a Guard, and a Guard started from
//! a compiled Razorpay spec stops, holds, releases and counts calls in front of a stub provider. The wire shapes the
//! runtime and the approvals relay depend on (docs/guard-for-pathways.md) are asserted here, and printed with
//! `--nocapture`.

mod harness;
use geo_contracts::{Canon, PolicyBundle};
use geo_gateway::http::{self, Request, Response};
use geo_guard::compile;
use geo_guard::config::Config;
use harness::*;
use serde_json::{Value as J, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const AGENT: &str = "tok-runtime";
const SECRET: &str = "Basic cnpwX3Rlc3Q6c2VjcmV0";

fn templates() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../deploy/pathways/bookings")
}

fn template_spec(dir: &str) -> J {
    serde_json::from_slice(&std::fs::read(templates().join(dir).join("spec.json")).unwrap()).unwrap()
}

// ------------------------------------------------------------- a stub provider

/// A Razorpay-shaped provider that counts what reaches it.
struct Stub {
    addr: String,
    seen: Arc<Mutex<Vec<Request>>>,
}

impl Stub {
    fn count(&self, method: &str, prefix: &str) -> usize {
        self.seen.lock().unwrap().iter().filter(|r| r.method == method && r.path.starts_with(prefix)).count()
    }
    fn all(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
    fn every(&self, method: &str, prefix: &str) -> Vec<Request> {
        self.seen.lock().unwrap().iter().filter(|r| r.method == method && r.path.starts_with(prefix)).cloned().collect()
    }
    fn last(&self, method: &str, prefix: &str) -> Request {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|r| r.method == method && r.path.starts_with(prefix))
            .unwrap_or_else(|| panic!("the provider saw no {method} {prefix}"))
            .clone()
    }
}

fn json_reply(status: u16, v: &J) -> Response {
    http::json_response(status, v)
}

fn stub(everything: bool) -> Stub {
    stub_with(everything, vec![])
}

/// `forced`: the statuses the first refund calls are answered with (an error body), before the stub answers normally.
fn stub_with(everything: bool, forced: Vec<u16>) -> Stub {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let seen = Arc::new(Mutex::new(vec![]));
    let forced = Arc::new(Mutex::new(std::collections::VecDeque::from(forced)));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let (seen, forced) = (s2.clone(), forced.clone());
            std::thread::spawn(move || {
                let mut w = c.try_clone().unwrap();
                let mut r = std::io::BufReader::new(c);
                while let Ok(Some(req)) = http::read_request(&mut r) {
                    let body: J = serde_json::from_slice(&req.body).unwrap_or(J::Null);
                    let n = {
                        let mut s = seen.lock().unwrap();
                        s.push(req.clone());
                        s.len()
                    };
                    let path = req.path.split('?').next().unwrap_or("").to_string();
                    let seg: Vec<&str> = path.split('/').collect();
                    let resp = match (req.method.as_str(), seg.as_slice()) {
                        _ if everything => json_reply(200, &json!({"ok": true})),
                        ("POST", ["", "v1", "payment_links"]) => json_reply(
                            200,
                            &json!({"id": format!("plink_{n}"), "entity": "payment_link", "amount": body["amount"],
                                "status": "created", "short_url": "https://rzp.io/i/stub"}),
                        ),
                        ("GET", ["", "v1", "payment_links", id]) => {
                            json_reply(200, &json!({"id": id, "entity": "payment_link", "status": "created"}))
                        }
                        ("POST", ["", "v1", "payment_links", id, "cancel"]) => {
                            json_reply(200, &json!({"id": id, "status": "cancelled"}))
                        }
                        ("POST", ["", "v1", "payments", _, "refund"]) if forced.lock().unwrap().front().is_some() => {
                            let status = forced.lock().unwrap().pop_front().unwrap();
                            json_reply(
                                status,
                                &json!({"error": {"code": "SERVER_ERROR", "description": "forced by the test"}}),
                            )
                        }
                        ("POST", ["", "v1", "payments", pay, "refund"]) => json_reply(
                            200,
                            &json!({"id": format!("rfnd_{n}"), "entity": "refund", "payment_id": pay,
                                "amount": body["amount"], "status": "processed"}),
                        ),
                        ("POST", ["", "v1", "payouts"]) => json_reply(200, &json!({"id": "pout_1"})),
                        _ => json_reply(
                            404,
                            &json!({"error": {"code": "BAD_REQUEST_ERROR", "description": "The requested URL was not found on the server."}}),
                        ),
                    };
                    let _ = http::write_response(&mut w, &resp);
                }
            });
        }
    });
    Stub { addr, seen }
}

/// A Guard in enforce mode over `spec`, in front of `stub`, with the harness's approvers (the owner's credential and
/// the signing approver `manager-7`).
fn guard(spec: &J, provider: &Stub) -> G {
    let compiled = compile::compile(spec.to_string().as_bytes()).unwrap_or_else(|e| panic!("{e:?}"));
    let mut o = Opts::new("enforce", &provider.addr, compiled.bundle);
    o.tenant = "glow-salon";
    o.agents = vec![(AGENT, "runtime-glow-salon", "glow-salon")];
    o.upstream_headers = vec![("Authorization", SECRET)];
    let tool = spec["tool"].as_str().unwrap().to_string();
    o.tweak = Some(Box::new(move |c: &mut Config| {
        c.tool = tool;
        c.unlisted_tools = Some("deny".into());
    }));
    start(o)
}

fn get(g: &G, path: &str) -> Response {
    send(&g.proxy, "GET", path, &[("Authorization", &format!("Bearer {AGENT}"))], None).unwrap()
}

fn call(g: &G, method: &str, path: &str, body: &J) -> Response {
    send(&g.proxy, method, path, &[("Authorization", &format!("Bearer {AGENT}"))], Some(body)).unwrap()
}

fn refund(g: &G, payment: &str, amount: u64) -> Response {
    call(g, "POST", &format!("/v1/payments/{payment}/refund"), &json!({"amount": amount, "speed": "normal"}))
}

fn link(g: &G, amount: u64) -> Response {
    call(
        g,
        "POST",
        "/v1/payment_links",
        &json!({"amount": amount, "currency": "INR", "reference_id": "bk-1", "description": "Deposit"}),
    )
}

/// What the runtime sees, as text (for the docs, run with `--nocapture`).
fn wire(label: &str, r: &Response) {
    let mut s = format!("HTTP {}\n", r.status);
    for (k, v) in &r.headers {
        s += &format!("{k}: {v}\n");
    }
    eprintln!("--- {label}\n{s}\n{}\n", String::from_utf8_lossy(&r.body));
}

fn guard_of(r: &Response) -> J {
    body(r)["guard"].clone()
}

fn reason(r: &Response) -> String {
    guard_of(r)["reason"].as_str().unwrap_or("").to_string()
}

/// The razorpay template with the numbers a test wants.
fn razorpay_with(edit: impl Fn(&mut J)) -> J {
    let mut s = template_spec("razorpay");
    edit(&mut s);
    s
}

fn set_cap(s: &mut J, limit: &str, cap: &str) {
    let l = s["limits"].as_array_mut().unwrap().iter_mut().find(|l| l["id"] == limit).unwrap();
    l["cap"] = json!(cap);
}

// ----------------------------------------------------------------- the walk

#[test]
fn a_deposit_above_the_max_is_refused_before_it_is_sent() {
    let p = stub(false);
    let g = guard(&template_spec("razorpay"), &p);
    // The template allows 10000 to 200000 paise.
    let r = link(&g, 300_000);
    wire("refused: a deposit link above the max", &r);
    assert_eq!(r.status, 403);
    let gd = guard_of(&r);
    assert_eq!(gd["decision"], "deny");
    assert_eq!(gd["code"], "refused_by_policy");
    assert_eq!(gd["sent"], "no");
    assert_eq!(gd["retry"], "no");
    assert!(reason(&r).contains("deposit-amount") && reason(&r).contains("above the highest allowed value"));
    assert!(body(&r)["error"].as_str().unwrap().starts_with("refused by the Guard: "));
    assert_eq!(p.all(), 0, "nothing reached the provider");
    // Below the min, and a link with no amount at all, are refused the same way.
    assert_eq!(link(&g, 5_000).status, 403);
    assert_eq!(call(&g, "POST", "/v1/payment_links", &json!({"currency": "INR"})).status, 403);
    assert_eq!(p.all(), 0);
    // In range: forwarded with Guard's own credential, never the agent's.
    let r = link(&g, 100_000);
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let seen = p.last("POST", "/v1/payment_links");
    assert_eq!(http::header(&seen.headers, "authorization"), Some(SECRET));
    assert_eq!(p.all(), 1);
}

#[test]
fn an_amount_is_bounded_only_when_it_is_written_as_the_rule_declares() {
    // ADR-0060: the template's bounds take a JSON number. Text that spells an amount in range, a fraction where the
    // bounds are whole paise, and 100000.0 are each refused by name before anything is sent: how Razorpay would read
    // them is Razorpay's business, so a bound checked on Guard's own reading of them would be only as strict as that.
    let p = stub(false);
    let g = guard(&template_spec("razorpay"), &p);
    let text = call(&g, "POST", "/v1/payments/pay_A/refund", &json!({"amount": "20000", "speed": "normal"}));
    wire("refused: a refund amount written as text", &text);
    assert_eq!(text.status, 403);
    assert_eq!(guard_of(&text)["code"], "refused_by_policy");
    assert!(
        reason(&text).contains("refund-at-most-deposit: amount is text (\"20000\"), not a JSON number"),
        "{}",
        reason(&text)
    );
    for (amount, why) in [
        (json!(15000.5), "amount 15000.5 is not a whole number"),
        (json!(100000.0), "amount 100000.0 is not a whole number"),
        (json!("+100000"), "amount is text (\"+100000\")"),
    ] {
        let r = call(
            &g,
            "POST",
            "/v1/payment_links",
            &json!({"amount": amount, "currency": "INR", "reference_id": "bk-1", "description": "Deposit"}),
        );
        assert_eq!(r.status, 403, "{amount}");
        assert!(reason(&r).contains(&format!("deposit-amount: {why}")), "{}", reason(&r));
    }
    assert_eq!(p.all(), 0, "nothing reached the provider");
    assert_eq!(link(&g, 100_000).status, 200, "the same amount as a whole JSON number goes through");

    // A provider that takes the number as text says so, and Guard then reads text, strictly: here a page size in the
    // query string of a GET, which is always text.
    let spec = razorpay_with(|s| {
        s["rules"].as_array_mut().unwrap().push(json!({"id": "page-size", "kind": "argument_bound",
            "operation": "list_links", "field": "count", "min": "1", "max": "100", "encoding": "string"}));
    });
    let p = stub(false);
    let g = guard(&spec, &p);
    // Let through: the stub has no list route, so its own 404 comes back, with no `guard` object.
    let plain = get(&g, "/v1/payment_links?count=10");
    assert_eq!(plain.status, 404, "{}", String::from_utf8_lossy(&plain.body));
    assert!(body(&plain).get("guard").is_none());
    for (q, why) in [
        ("101", "101 is above the highest allowed value, 100"),
        ("%2B10", "\"+10\" is not a whole number written plainly"),
        ("010", "\"010\" is not a whole number written plainly"),
        ("10.0", "\"10.0\" is not a whole number"),
    ] {
        let r = get(&g, &format!("/v1/payment_links?count={q}"));
        assert_eq!(r.status, 403, "{q}");
        assert!(reason(&r).contains(&format!("page-size: count {why}")), "{q}: {}", reason(&r));
    }
    assert!(reason(&get(&g, "/v1/payment_links")).contains("page-size: cannot decide: no count in the call"));
    assert_eq!(p.all(), 1, "only the plain page size reached the provider");
}

#[test]
fn who_asked_for_a_call_is_never_sent_to_the_provider() {
    // B37 (ADR-0061): the agent names who asked in Geo-Requested-By; Guard keeps it on a hold and strips it.
    let p = stub(false);
    let g = guard(&template_spec("razorpay"), &p);
    let r = send(
        &g.proxy,
        "POST",
        "/v1/payments/pay_A/refund",
        &[("Authorization", &format!("Bearer {AGENT}")), ("Geo-Requested-By", "owner")],
        Some(&json!({"amount": 20_000, "speed": "normal"})),
    )
    .unwrap();
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let seen = p.last("POST", "/v1/payments");
    assert!(http::header(&seen.headers, "geo-requested-by").is_none(), "{:?}", seen.headers);
}

#[test]
fn a_large_refund_is_held_and_after_approval_the_identical_retry_goes_through_once() {
    let p = stub(false);
    let g = guard(&template_spec("razorpay"), &p);

    // 1. Over the 50000 paise threshold: held, not sent.
    let held = refund(&g, "pay_A", 60_000);
    wire("held: a refund above the threshold", &held);
    assert_eq!(held.status, 202, "a held call is a 2xx: a runtime that treats 2xx as done would mark it done");
    let approval = http_header(&held, "Guard-Held").expect("Guard-Held carries the approval id");
    assert!(approval.starts_with("ap-"), "{approval}");
    let gd = guard_of(&held);
    assert_eq!(gd["decision"], "hold");
    assert_eq!(gd["code"], "held_for_approval");
    assert_eq!(gd["sent"], "no");
    assert_eq!(gd["retry"], "after_approval");
    assert_eq!(gd["detail"]["approval"], approval.as_str());
    assert_eq!(gd["detail"]["status"], "pending");
    // Six hours, not fifteen minutes: a salon owner answers on WhatsApp between clients.
    assert_eq!(gd["detail"]["expires_at_ms"].as_u64().unwrap(), g.now() + 21_600_000);
    assert!(body(&held)["error"].as_str().unwrap().starts_with("held by the Guard: "));
    assert_eq!(p.count("POST", "/v1/payments"), 0);

    // 2. The same call again while it is pending: the same approval, still not sent.
    let again = refund(&g, "pay_A", 60_000);
    assert_eq!(again.status, 202);
    assert_eq!(http_header(&again, "Guard-Held").unwrap(), approval);

    // 3. The approval is findable and its arguments are what the owner is asked about.
    let pending = admin_get(&g, "/admin/approvals?state=pending");
    let row = pending["approvals"].as_array().unwrap().iter().find(|a| a["id"] == approval.as_str()).unwrap().clone();
    eprintln!("--- GET /admin/approvals?state=pending (one row)\n{row}\n");
    assert_eq!(row["state"], "pending");
    assert_eq!(row["operation"], "refund");
    assert_eq!(row["principal"], "runtime-glow-salon");

    // 4. The approver approves through the admin port: a signed notification, the way the WhatsApp relay will.
    let ok = signed_notify(&g, "notify-secret-7", &approval, "approve", "manager-7", g.now());
    wire("POST /admin/notify (approve)", &ok);
    assert_eq!(ok.status, 200);
    assert_eq!(body(&ok)["state"], "approved");
    assert_eq!(p.count("POST", "/v1/payments"), 0, "approving does not send the call");

    // 5. The runtime retries the identical call, with no extra field: it goes through, once.
    let done = refund(&g, "pay_A", 60_000);
    wire("allowed: the identical retry after approval", &done);
    assert_eq!(done.status, 200, "{}", String::from_utf8_lossy(&done.body));
    assert_eq!(body(&done)["entity"], "refund");
    assert_eq!(p.count("POST", "/v1/payments"), 1);
    let seen = p.last("POST", "/v1/payments");
    assert_eq!(http::header(&seen.headers, "authorization"), Some(SECRET));
    assert!(!String::from_utf8_lossy(&seen.body).contains("approval"), "the provider's body is untouched");
    let key = http::header(&seen.headers, "x-refund-idempotency").expect("Guard derived Razorpay's idempotency key");
    assert!(key.len() >= 10 && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'), "{key}");

    // 6. The approval was used up. The identical call asked for again is held again, under a new approval.
    let second = refund(&g, "pay_A", 60_000);
    wire("held again: the same refund after its approval was used", &second);
    assert_eq!(second.status, 202);
    let approval2 = http_header(&second, "Guard-Held").unwrap();
    assert_ne!(approval2, approval, "an approval works once");
    assert_eq!(p.count("POST", "/v1/payments"), 1);
}

#[test]
fn a_second_refund_of_the_same_intent_is_never_sent() {
    let p = stub(false);
    let g = guard(&template_spec("razorpay"), &p);
    // A refund under the threshold goes straight through.
    let first = refund(&g, "pay_A", 20_000);
    assert_eq!(first.status, 200, "{}", String::from_utf8_lossy(&first.body));
    assert_eq!(p.count("POST", "/v1/payments"), 1);
    // The identical call again: the recorded reply comes back, marked, and nothing is sent.
    let replay = refund(&g, "pay_A", 20_000);
    wire("replayed: the identical refund again", &replay);
    assert_eq!(replay.status, 200);
    assert_eq!(http_header(&replay, "Guard-Replayed").as_deref(), Some("true"));
    assert_eq!(body(&replay), body(&first), "the provider's own earlier reply");
    assert_eq!(p.count("POST", "/v1/payments"), 1);
    // The same payment with another amount is the same business action done differently: refused.
    let other = refund(&g, "pay_A", 30_000);
    wire("refused: the same payment refunded again with another amount", &other);
    assert_eq!(other.status, 409);
    let gd = guard_of(&other);
    assert_eq!(gd["code"], "conflict");
    assert_eq!(gd["sent"], "no");
    assert!(reason(&other).contains("already carried out with different arguments"), "{}", reason(&other));
    assert_eq!(p.count("POST", "/v1/payments"), 1);
    // Another payment is another intent.
    assert_eq!(refund(&g, "pay_B", 20_000).status, 200);
    assert_eq!(p.count("POST", "/v1/payments"), 2);
}

#[test]
fn a_repeat_of_an_approved_refund_replays_the_first_reply_after_a_new_approval() {
    let p = stub(false);
    let g = guard(&template_spec("razorpay"), &p);
    let held = refund(&g, "pay_A", 60_000);
    let a1 = http_header(&held, "Guard-Held").unwrap();
    assert_eq!(signed_notify(&g, "notify-secret-7", &a1, "approve", "manager-7", g.now()).status, 200);
    let first = refund(&g, "pay_A", 60_000);
    assert_eq!(first.status, 200);
    // Asked again: held again (the rule runs before the intent ledger) ...
    let held2 = refund(&g, "pay_A", 60_000);
    let a2 = http_header(&held2, "Guard-Held").unwrap();
    assert_eq!(signed_notify(&g, "notify-secret-7", &a2, "approve", "manager-7", g.now()).status, 200);
    // ... and once approved, the intent ledger answers with the first reply and sends nothing.
    let replay = refund(&g, "pay_A", 60_000);
    wire("replayed: an approved repeat", &replay);
    assert_eq!(replay.status, 200);
    assert_eq!(http_header(&replay, "Guard-Replayed").as_deref(), Some("true"));
    assert_eq!(p.count("POST", "/v1/payments"), 1);
}

#[test]
fn an_unlisted_route_and_a_forbidden_call_are_refused() {
    let p = stub(false);
    let g = guard(&template_spec("razorpay"), &p);
    let r = get(&g, "/v1/orders");
    wire("refused: an unlisted route", &r);
    assert_eq!(r.status, 403);
    assert_eq!(guard_of(&r)["code"], "refused_by_policy");
    assert!(reason(&r).contains("is not a route this policy covers"), "{}", reason(&r));
    // A listed route with the wrong method is unlisted too.
    assert_eq!(call(&g, "DELETE", "/v1/payment_links/plink_1", &json!({})).status, 403);
    // A payout is a listed route with a rule that forbids it, so the refusal names the rule.
    let r = call(&g, "POST", "/v1/payouts", &json!({"account_number": "1", "amount": 100}));
    wire("refused: a forbidden call", &r);
    assert_eq!(r.status, 403);
    assert!(reason(&r).contains("no-payouts"), "{}", reason(&r));
    // A refund with no amount would refund the whole payment at Razorpay: Guard cannot size it, so it is refused.
    let r = call(&g, "POST", "/v1/payments/pay_A/refund", &json!({"speed": "normal"}));
    assert_eq!(r.status, 403);
    assert!(reason(&r).contains("no amount in the call"), "{}", reason(&r));
    // The agent port never reaches the admin port.
    assert_eq!(get(&g, "/admin/status").status, 403);
    // No credential, and a wrong one.
    let r = send(&g.proxy, "GET", "/v1/payment_links/x", &[], None).unwrap();
    wire("refused: no credential", &r);
    assert_eq!(r.status, 401);
    assert_eq!(guard_of(&r)["code"], "unauthenticated");
    assert_eq!(p.all(), 0, "none of these reached the provider");
    // The listed read routes pass.
    assert_eq!(get(&g, "/v1/payment_links/plink_1").status, 200);
    assert_eq!(get(&g, "/v1/payments/pay_A/refunds").status, 404, "forwarded; the stub has no such route");
    assert_eq!(p.count("GET", "/v1/payments/pay_A/refunds"), 1);
}

#[test]
fn the_spend_and_count_windows_hold_and_reset() {
    let p = stub(false);
    let spec = razorpay_with(|s| {
        set_cap(s, "refund-paise-per-day", "100000");
        set_cap(s, "links-per-hour", "2");
    });
    let g = guard(&spec, &p);
    // 45000 + 45000 fits under 100000; the third does not.
    assert_eq!(refund(&g, "pay_A", 45_000).status, 200);
    assert_eq!(refund(&g, "pay_B", 45_000).status, 200);
    let r = refund(&g, "pay_C", 45_000);
    wire("refused: the day's refund cap", &r);
    assert_eq!(r.status, 403);
    assert!(reason(&r).contains("refund-paise-per-day"), "{}", reason(&r));
    // The wire shape: the general code and retry are the ones a client written before limits had their own reason
    // code reads; `reason_code` and `detail` are what a limit adds.
    let gd = guard_of(&r);
    assert_eq!(
        (gd["decision"].as_str(), gd["code"].as_str(), gd["sent"].as_str(), gd["retry"].as_str()),
        (Some("deny"), Some("refused_by_policy"), Some("no"), Some("no"))
    );
    assert_eq!(gd["reason_code"], "limit_exceeded");
    assert_eq!(
        gd["reason"],
        "limit refund-paise-per-day would be exceeded (90000.00 of 100000.00 already reserved for this scope; this call adds 45000.00); refused before dispatch"
    );
    let day_ms = 86_400_000u64;
    let resets = (g.now() / day_ms + 1) * day_ms;
    assert_eq!(
        gd["detail"],
        json!({"limit": "refund-paise-per-day", "kind": "spend", "operation": "refund", "scope": [], "used": "90000.00",
               "requested": "45000.00", "cap": "100000.00", "window_seconds": 86400, "resets_at_ms": resets.to_string()})
    );
    assert_eq!(p.count("POST", "/v1/payments"), 2);
    // What is left still fits: 10000 of the 100000.
    assert_eq!(refund(&g, "pay_D", 10_000).status, 200);
    // The count cap: two links an hour.
    assert_eq!(link(&g, 100_000).status, 200);
    assert_eq!(link(&g, 100_000).status, 200);
    let r = link(&g, 100_000);
    wire("refused: the hour's link cap", &r);
    assert_eq!(r.status, 403);
    assert!(reason(&r).contains("links-per-hour"), "{}", reason(&r));
    // A count limit says its real numbers (it used to say "0.00 of 0.00").
    let gd = guard_of(&r);
    assert_eq!(gd["code"], "refused_by_policy");
    assert_eq!(gd["reason_code"], "limit_exceeded");
    assert_eq!(
        gd["reason"],
        "limit links-per-hour would be exceeded (2 of 2 calls already counted for this scope); refused before dispatch"
    );
    let hour_ms = 3_600_000u64;
    assert_eq!(
        gd["detail"],
        json!({"limit": "links-per-hour", "kind": "count", "operation": "create_link", "scope": [], "used": "2",
               "requested": "1", "cap": "2", "window_seconds": 3600, "resets_at_ms": ((g.now() / hour_ms + 1) * hour_ms).to_string()})
    );
    assert_eq!(p.count("POST", "/v1/payment_links"), 2);
    // An hour later the link window is new; the day's refund window is not.
    g.advance(3_600_000);
    assert_eq!(link(&g, 100_000).status, 200);
    assert_eq!(refund(&g, "pay_C", 45_000).status, 403, "still the same day");
    // A day later both are new. (Windows are aligned to the UTC epoch, not to the first call.)
    g.advance(86_400_000);
    assert_eq!(refund(&g, "pay_C", 45_000).status, 200);
    assert_eq!(p.count("POST", "/v1/payments"), 4);
}

#[test]
fn an_approver_credential_approves_too_and_the_review_queue_shows_the_call() {
    let p = stub(false);
    let g = guard(&template_spec("razorpay"), &p);
    let held = refund(&g, "pay_A", 75_000);
    let approval = http_header(&held, "Guard-Held").unwrap();
    let queue = admin_get(&g, "/admin/reviews");
    eprintln!("--- GET /admin/reviews\n{queue}\n");
    let item = queue["reviews"].as_array().or_else(|| queue["items"].as_array()).cloned().unwrap_or_default();
    assert!(item.iter().any(|i| i["id"] == approval.as_str() || i["approval"] == approval.as_str()), "{queue}");
    let r = admin_post(&g, &format!("/admin/approvals/{approval}/approve"), &json!({}));
    wire("POST /admin/approvals/{id}/approve", &r);
    assert_eq!(r.status, 200);
    assert_eq!(body(&r)["state"], "approved");
    assert_eq!(body(&r)["approver"], "owner");
    assert_eq!(refund(&g, "pay_A", 75_000).status, 200);
    // A deny is final for that approval, and since 12 Nov 2026 (ADR-0061 addendum) the same call is refused for a day, with
    // the reason, instead of being held again: nobody is asked twice.
    let held = refund(&g, "pay_B", 75_000);
    let a = http_header(&held, "Guard-Held").unwrap();
    let r = admin_post(&g, &format!("/admin/approvals/{a}/deny"), &json!({}));
    assert_eq!(r.status, 200);
    assert_eq!(body(&r)["state"], "denied");
    let again = refund(&g, "pay_B", 75_000);
    wire("the identical refund after a no", &again);
    assert_eq!(again.status, 403);
    assert_eq!(body(&again)["guard"]["reason_code"], "denied_by_approver");
    assert_eq!(body(&again)["guard"]["detail"]["approval"], a.as_str());
    assert!(http_header(&again, "Guard-Held").is_none(), "no new request");
    assert_eq!(p.count("POST", "/v1/payments"), 1);
}

#[test]
fn the_path_a_parameter_decodes_to_is_forwarded_as_the_agent_wrote_it() {
    // Observed, not endorsed: Guard matches a path parameter after decoding it and forwards the path unchanged
    // (docs/Deferred.md, D75).
    let p = stub(false);
    let g = guard(&template_spec("razorpay"), &p);
    let r = get(&g, "/v1/payment_links/%2e%2e");
    assert_eq!(r.status, 200);
    assert_eq!(p.last("GET", "/v1/payment_links").path, "/v1/payment_links/%2e%2e");
}

#[test]
fn a_provider_5xx_on_a_refund_is_passed_through_and_the_repeat_is_held_not_sent() {
    let p = stub_with(false, vec![500]);
    let g = guard(&template_spec("razorpay"), &p);
    // Guard passes the provider's error through, unmarked: the runtime sees a plain 500 and no `guard` object.
    let first = refund(&g, "pay_A", 20_000);
    wire("passed through: the provider's own 500 on a refund", &first);
    assert_eq!(first.status, 500);
    assert!(body(&first).get("guard").is_none());
    assert!(http_header(&first, "Guard-Outcome").is_none());
    // Guard cannot tell whether a refund that answered 500 happened, so it does not send it again.
    let again = refund(&g, "pay_A", 20_000);
    wire("held: the same refund after the provider's 500", &again);
    assert_eq!(again.status, 202);
    let gd = guard_of(&again);
    assert_eq!(gd["decision"], "hold");
    assert!(gd["detail"]["approval"].is_null(), "nothing to approve: a person resolves the intent");
    assert_eq!(http_header(&again, "Guard-Held").as_deref(), Some(""));
    assert!(reason(&again).contains("unknown outcome"), "{}", reason(&again));
    assert_eq!(p.count("POST", "/v1/payments"), 1, "the provider saw one refund");
    // And it is in the list the builder resolves.
    let intents = admin_get(&g, "/admin/intents");
    let one = intents["intents"].as_array().unwrap().iter().find(|i| i["state"] == "outcome_unknown").unwrap().clone();
    eprintln!("--- GET /admin/intents (the uncertain one)\n{one}\n");
    // The builder checks the dashboard, finds the refund did not happen, says so, and the call may go again.
    let id = one["id"].as_str().or_else(|| one["intent"].as_str()).unwrap().to_string();
    let r = admin_post(&g, "/admin/intents/resolve", &json!({"intent": id, "resolution": "did_not_happen"}));
    wire("POST /admin/intents/resolve (did_not_happen)", &r);
    assert_eq!(r.status, 200);
    assert_eq!(refund(&g, "pay_A", 20_000).status, 200);
    assert_eq!(p.count("POST", "/v1/payments"), 2);
}

#[test]
fn a_refund_a_person_settled_as_happened_is_never_sent_again_and_its_500_is_not_replayed() {
    let p = stub_with(false, vec![500]);
    let g = guard(&template_spec("razorpay"), &p);
    assert_eq!(refund(&g, "pay_A", 20_000).status, 500);
    let intents = admin_get(&g, "/admin/intents");
    let id = intents["intents"][0]["intent"].as_str().unwrap().to_string();
    let r = admin_post(&g, "/admin/intents/resolve", &json!({"intent": id, "resolution": "happened"}));
    wire("POST /admin/intents/resolve (happened)", &r);
    assert_eq!(r.status, 200);
    assert_eq!(body(&r)["state"], "reconciled");
    // Who settled it is on the intent: the operator's word, not the provider's record.
    let one = admin_get(&g, "/admin/intents")["intents"][0].clone();
    assert_eq!(
        (one["confirmed_by"].as_str(), one["effect"].as_str()),
        (Some("operator:owner"), Some("committed")),
        "{one}"
    );
    // The identical call again: nothing is sent, and the provider's 500 (the only reply on record) is not replayed as
    // if it were the answer. It is a 409 conflict, as before, with a reason code that tells it apart from "the same
    // action with other arguments".
    let again = refund(&g, "pay_A", 20_000);
    wire("refused: the identical refund after a person said it happened", &again);
    assert_eq!(again.status, 409);
    assert!(http_header(&again, "Guard-Replayed").is_none());
    let gd = guard_of(&again);
    assert_eq!(
        (
            gd["decision"].as_str(),
            gd["code"].as_str(),
            gd["reason_code"].as_str(),
            gd["sent"].as_str(),
            gd["retry"].as_str()
        ),
        (Some("deny"), Some("conflict"), Some("already_done"), Some("no"), Some("no")),
        "{gd}"
    );
    assert_eq!(gd["detail"]["intent"], id.as_str());
    assert_eq!(gd["detail"]["state"], "reconciled");
    assert_eq!(gd["detail"]["confirmed_by"], "operator:owner");
    assert_eq!(gd["detail"]["provider_status"], 500);
    assert!(reason(&again).contains("already reconciled (confirmed by operator:owner)"), "{}", reason(&again));
    // Another amount for the same payment is still the other kind of conflict, with no reason code.
    let other = refund(&g, "pay_A", 30_000);
    assert_eq!(other.status, 409);
    assert!(guard_of(&other).get("reason_code").is_none(), "{}", guard_of(&other));
    assert_eq!(p.count("POST", "/v1/payments"), 1, "the provider saw one refund in all");
    // The ledger records who settled it.
    let l = g.ledger();
    let p = geo_evidence::export::pack(
        &l,
        &geo_evidence::Access::Operator,
        "glow-salon",
        &geo_evidence::export::ExportOptions::default(),
    )
    .unwrap();
    assert!(
        p.entries.iter().any(|e| e.subject == "control:intent_resolved"),
        "{:?}",
        p.entries.iter().map(|e| &e.subject).collect::<Vec<_>>()
    );
}

#[test]
fn a_provider_4xx_on_a_refund_means_nothing_happened_and_the_repeat_goes_with_a_new_key() {
    let p = stub_with(false, vec![400]);
    let g = guard(&template_spec("razorpay"), &p);
    let first = refund(&g, "pay_A", 20_000);
    wire("passed through: the provider's own 400 on a refund", &first);
    assert_eq!(first.status, 400);
    assert!(body(&first).get("guard").is_none());
    let again = refund(&g, "pay_A", 20_000);
    assert_eq!(again.status, 200, "{}", String::from_utf8_lossy(&again.body));
    let sent = p.every("POST", "/v1/payments");
    assert_eq!(sent.len(), 2);
    let keys: Vec<&str> = sent.iter().map(|r| http::header(&r.headers, "x-refund-idempotency").unwrap()).collect();
    assert_ne!(keys[0], keys[1], "after a definite refusal Guard uses a fresh key: {keys:?}");
    assert!(keys[0].ends_with("-0") && keys[1].ends_with("-1"), "{keys:?}");
}

// ----------------------------------------------------------- the templates

struct Case {
    dir: &'static str,
    /// A call the template allows: method, path, body.
    allowed: (&'static str, &'static str, J),
    /// A call it refuses, and a word in the reason.
    refused: (&'static str, &'static str, J, &'static str),
    /// The credential header Guard must add, and the file content it comes from.
    header: &'static str,
}

#[test]
fn every_shipped_template_compiles_and_starts_an_enforcing_guard() {
    let cases = vec![
        Case {
            dir: "razorpay",
            allowed: ("GET", "/v1/payment_links/plink_1", J::Null),
            refused: ("POST", "/v1/payouts", json!({"amount": 100}), "no-payouts"),
            header: "authorization",
        },
        Case {
            dir: "whatsapp-cloud",
            allowed: (
                "POST",
                "/v20.0/123456789012345/messages",
                json!({"messaging_product": "whatsapp", "to": "919876543210", "type": "text", "text": {"body": "hi"}}),
            ),
            refused: (
                "POST",
                "/v20.0/999999999999999/messages",
                json!({"messaging_product": "whatsapp", "to": "919876543210", "type": "text", "text": {"body": "hi"}}),
                "own-number-only",
            ),
            header: "authorization",
        },
        Case {
            dir: "google-calendar",
            allowed: ("GET", "/calendar/v3/calendars/glowsalon%40group.calendar.google.com/events", J::Null),
            refused: (
                "POST",
                "/calendar/v3/calendars/glowsalon%40group.calendar.google.com/clear",
                json!({}),
                "is not a route this policy covers",
            ),
            header: "authorization",
        },
        Case {
            dir: "model-openai",
            allowed: ("POST", "/v1/chat/completions", json!({"model": "gpt-4o-mini", "messages": []})),
            refused: ("POST", "/v1/chat/completions", json!({"model": "gpt-4o", "messages": []}), "model-pin"),
            header: "authorization",
        },
        Case {
            dir: "model-anthropic",
            allowed: ("POST", "/v1/messages", json!({"model": "claude-haiku-4-5", "max_tokens": 10, "messages": []})),
            refused: (
                "POST",
                "/v1/messages",
                json!({"model": "claude-opus-4-1", "max_tokens": 10, "messages": []}),
                "model-pin",
            ),
            header: "x-api-key",
        },
    ];
    for c in cases {
        let dir = templates().join(c.dir);
        let spec_bytes = std::fs::read(dir.join("spec.json")).unwrap();
        let compiled = compile::compile(&spec_bytes).unwrap_or_else(|e| panic!("{}: {e:?}", c.dir));
        let spec: J = serde_json::from_slice(&spec_bytes).unwrap();
        let digest = geo_rules::guard::digest(&compiled.bundle).to_string();

        // The guard.toml, with its paths moved into a temporary directory and the real digest written in.
        let tmp = tempfile::tempdir().unwrap();
        let mut text = std::fs::read_to_string(dir.join("guard.toml")).unwrap();
        text = text.replace(&format!("sha256:{}", "0".repeat(64)), &digest);
        text = text.replace("/var/lib/geo-guard/state.db", tmp.path().join("state.db").to_str().unwrap());
        text = text.replace("/etc/geo-guard/bundle.json", tmp.path().join("bundle.json").to_str().unwrap());
        // The shop templates' [licence] block reads the lease from the folder the bundle mounts; here, a folder of the test's.
        let licence_dir = tmp.path().join("licence");
        std::fs::create_dir_all(licence_dir.join("extensions")).unwrap();
        text = text.replace("/run/geometer/licence/", &format!("{}/", licence_dir.display()));
        // Every ${file:...} reference gets a real file holding a credential.
        let (mut out, mut rest, mut n) = (String::new(), text.as_str(), 0);
        while let Some(i) = rest.find("${file:") {
            out.push_str(&rest[..i]);
            let after = &rest[i + "${file:".len()..];
            let end = after.find('}').unwrap();
            let secret = tmp.path().join(format!("secret-{n}"));
            std::fs::write(&secret, "Bearer test-secret\n").unwrap();
            out.push_str(&format!("${{file:{}}}", secret.display()));
            rest = &after[end + 1..];
            n += 1;
        }
        out.push_str(rest);
        let text = out;
        std::fs::write(tmp.path().join("bundle.json"), compiled.bundle.encode()).unwrap();
        let path = tmp.path().join("guard.toml");
        std::fs::write(&path, &text).unwrap();
        let mut cfg = Config::load(&path).unwrap_or_else(|e| panic!("{}: {e}", c.dir));

        // The file says what the spec says, and what production needs.
        assert_eq!(cfg.tool, spec["tool"].as_str().unwrap(), "{}: guard.toml and spec name one tool", c.dir);
        assert_eq!(cfg.tenant, spec["tenant"].as_str().unwrap(), "{}", c.dir);
        assert_eq!(cfg.agents[0].tenant, cfg.tenant);
        assert!(cfg.production() && cfg.mode == "enforce" && cfg.deny_unlisted(), "{}", c.dir);
        assert_eq!(cfg.bundle_digest.as_deref(), Some(digest.as_str()));
        assert!(cfg.literal_secrets.is_empty(), "{}: no secret written in the file", c.dir);
        assert!(!cfg.upstream_headers.is_empty(), "{}", c.dir);

        // A build with a licence key (the test build that R15-pg-whole-suite runs, ADR-0070) holds a shop whose guard.toml
        // has the [licence] block to the lease: with no lease, the template's new work is refused as "no licence" (402
        // subscription_suspended) before the policy is asked. So the shop gets what pairing gives a real server, a lease
        // listing it, and the answers below stay the policy's own. The placeholder build checks no lease and ignores the
        // file. The model templates have no block.
        if let Some(lic) = cfg.licence.as_ref().filter(|_| geo_guard::licence::enforcing()) {
            use harness::licence as lease;
            lease::need_test_key();
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            let shop = lease::shop(&lic.shop, "active", now + 40 * lease::DAY);
            lease::Files::put(&lic.lease_file, &lease::lease_for(&lic.deployment, 1, now - 3600, vec![shop]));
        }

        // And a Guard starts from it: the bundle is accepted in enforce mode, the pin matches. Only the addresses,
        // the agent's credential and the provider (a stub) are the test's.
        let provider = stub(true);
        cfg.listen = "127.0.0.1:0".into();
        cfg.admin_listen = "127.0.0.1:0".into();
        cfg.health_listen = None;
        cfg.upstream = provider.addr.clone();
        cfg.upstream_tls = None;
        cfg.agents[0].token_sha256 = geo_guard::util::sha256_hex(AGENT);
        let g = geo_guard::engine::Guard::new(cfg, geo_guard::util::system_clock(), None)
            .unwrap_or_else(|e| panic!("{}: {e}", c.dir));
        let running = geo_guard::server::start(g).unwrap();
        let bearer = [("Authorization", format!("Bearer {AGENT}"))];
        let h: Vec<(&str, &str)> = bearer.iter().map(|(k, v)| (*k, v.as_str())).collect();

        let (m, path, b) = &c.allowed;
        let r = send(&running.proxy, m, path, &h, (!b.is_null()).then_some(b)).unwrap();
        assert_eq!(r.status, 200, "{}: {}", c.dir, String::from_utf8_lossy(&r.body));
        let seen = provider.last(m, path.split('?').next().unwrap());
        assert_eq!(http::header(&seen.headers, c.header), Some("Bearer test-secret"), "{}", c.dir);
        if c.header == "authorization" {
            assert!(!http::header(&seen.headers, "authorization").unwrap().contains(AGENT), "{}", c.dir);
        }
        if c.dir == "model-anthropic" {
            assert_eq!(http::header(&seen.headers, "anthropic-version"), Some("2023-06-01"));
        }
        let sent = provider.all();

        let (m, path, b, rule) = &c.refused;
        let r = send(&running.proxy, m, path, &h, Some(b)).unwrap();
        assert_eq!(r.status, 403, "{}: {}", c.dir, String::from_utf8_lossy(&r.body));
        assert!(reason(&r).contains(rule), "{}: {}", c.dir, reason(&r));
        // Anything not listed is refused.
        let r = send(&running.proxy, "GET", "/not/a/route", &h, None).unwrap();
        assert_eq!(r.status, 403, "{}", c.dir);
        assert_eq!(provider.all(), sent, "{}: the refusals did not reach the provider", c.dir);
    }
}

#[test]
fn a_template_with_the_zero_digest_will_not_start() {
    // The placeholder pin matches nothing, so a deployment that forgot to write the real digest does not run.
    let dir = templates().join("model-openai");
    let compiled = compile::compile(&std::fs::read(dir.join("spec.json")).unwrap()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("bundle.json"), compiled.bundle.encode()).unwrap();
    let secret = tmp.path().join("secret");
    std::fs::write(&secret, "Bearer x").unwrap();
    let text = std::fs::read_to_string(dir.join("guard.toml"))
        .unwrap()
        .replace("/var/lib/geo-guard/state.db", tmp.path().join("state.db").to_str().unwrap())
        .replace("/etc/geo-guard/bundle.json", tmp.path().join("bundle.json").to_str().unwrap())
        .replace("/run/secrets/model_authorization", secret.to_str().unwrap());
    std::fs::write(tmp.path().join("guard.toml"), text).unwrap();
    let mut cfg = Config::load(&tmp.path().join("guard.toml")).unwrap();
    cfg.listen = "127.0.0.1:0".into();
    cfg.admin_listen = "127.0.0.1:0".into();
    let e = geo_guard::engine::Guard::new(cfg, geo_guard::util::system_clock(), None).err().expect("must not start");
    assert!(e.contains("does not match the pinned"), "{e}");
}

#[test]
fn the_compiled_file_is_what_verify_bundle_reads() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("bundle.json");
    let report = compile::compile_file(&templates().join("razorpay/spec.json"), &out).unwrap();
    let b = PolicyBundle::decode(&std::fs::read(&out).unwrap()).unwrap();
    geo_rules::guard::verify(&b).unwrap();
    assert!(geo_rules::guard::may_enforce(&b));
    assert_eq!(report["digest"], geo_rules::guard::digest(&b).as_str());
}

#[test]
fn the_spec_doc_example_is_the_razorpay_template() {
    let doc =
        std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../docs/guard-limits-spec.md"))
            .unwrap();
    let after = doc.split("<!-- example:razorpay -->").nth(1).expect("the example marker");
    let block = after.split("```json\n").nth(1).expect("a json block").split("\n```").next().unwrap();
    let from_doc: J = serde_json::from_str(block).unwrap();
    assert_eq!(from_doc, template_spec("razorpay"), "the doc and deploy/pathways/bookings/razorpay/spec.json agree");
    compile::compile(block.as_bytes()).unwrap();
}

#[test]
fn a_guard_whose_tool_differs_from_the_specs_is_refused_at_start() {
    // D75: this used to start, with every rule "not applicable", and let an out-of-range deposit through
    // (this test pinned that as a characterization). Now the bundle's tool must be the Guard's.
    let p = stub(false);
    let spec = template_spec("razorpay");
    let compiled = compile::compile(spec.to_string().as_bytes()).unwrap();
    let mut o = Opts::new("enforce", &p.addr, compiled.bundle);
    o.tenant = "glow-salon";
    o.agents = vec![(AGENT, "runtime-glow-salon", "glow-salon")];
    o.tweak = Some(Box::new(|c: &mut Config| {
        c.tool = "not-razorpay".into();
        c.unlisted_tools = Some("deny".into());
    }));
    let e = try_start(o).err().expect("a Guard for another tool than its bundle's must not start");
    eprintln!("--- the refusal\ncannot start: {e}\n");
    assert!(e.contains("names tool \"razorpay\"") && e.contains("tool = \"not-razorpay\""), "{e}");
    assert!(e.contains("nothing would be protected"), "{e}");
    assert_eq!(p.all(), 0);
}

#[test]
fn the_same_mismatch_forced_past_the_start_check_is_caught_by_the_tripwires() {
    // The scenario the check above prevents, put in place anyway (a store that holds a policy for the other tool,
    // as a restored backup or a shared database could): the tripwires turn it into refusals instead of a pass.
    let p = stub(false);
    let g = guard(&template_spec("razorpay"), &p);
    assert_eq!(link(&g, 100_000).status, 200);
    let mut other = template_spec("razorpay");
    other["tool"] = json!("not-razorpay");
    other["version"] = json!(2);
    let other = compile::compile(other.to_string().as_bytes()).unwrap().bundle;
    {
        g.guard.store.activate(&other, "test", g.now()).unwrap();
    }
    assert!(!g.guard.run_tripwires("test"), "every rule is now 'not applicable' to this Guard's tool");
    let sent = p.all();
    let r = link(&g, 9_999_999);
    wire("the out-of-range deposit that used to pass", &r);
    assert_eq!(r.status, 503, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(guard_of(&r)["reason_code"], "self_check_failed");
    assert_eq!(guard_of(&r)["sent"], "no");
    assert_eq!(get(&g, "/v1/payment_links/plink_1").status, 503, "nothing at all goes through while it fails");
    assert_eq!(p.all(), sent, "nothing reached the provider");
}

#[test]
fn the_razorpay_template_gives_the_owner_six_hours_and_says_why() {
    let spec = template_spec("razorpay");
    assert_eq!(spec["approval_ttl_seconds"], 21_600);
    let b = compile::compile(spec.to_string().as_bytes()).unwrap().bundle;
    assert_eq!(b.approval_ttl_seconds, 21_600);
    // The compiler's own ceiling is seven days; the template stays well under it.
    let mut longest = spec.clone();
    longest["approval_ttl_seconds"] = json!(604_800);
    assert_eq!(compile::compile(longest.to_string().as_bytes()).unwrap().bundle.approval_ttl_seconds, 604_800);
    longest["approval_ttl_seconds"] = json!(604_801);
    assert!(compile::compile(longest.to_string().as_bytes()).is_err());
    let toml = std::fs::read_to_string(templates().join("razorpay/guard.toml")).unwrap();
    assert!(toml.contains("21600") && toml.contains("six hours"), "the template explains the number");
}

#[test]
fn the_shipped_templates_pin_exactly_not_by_suffix() {
    // WhatsApp's number, the calendar and the model name are exact matches: a value that merely ends the same way is
    // refused (it was admitted by the suffix form).
    let p = stub(true);
    let wa = guard(&template_spec("whatsapp-cloud"), &p);
    let send = |id: &str| {
        call(
            &wa,
            "POST",
            &format!("/v20.0/{id}/messages"),
            &json!({"messaging_product": "whatsapp", "to": "919876543210"}),
        )
    };
    assert_eq!(send("123456789012345").status, 200);
    let r = send("9123456789012345");
    assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
    assert!(
        reason(&r).contains("own-number-only") && reason(&r).contains("not one of the allowed values"),
        "{}",
        reason(&r)
    );
    let sent = p.all();

    let p2 = stub(true);
    let cal = guard(&template_spec("google-calendar"), &p2);
    let events = |id: &str| get(&cal, &format!("/calendar/v3/calendars/{id}/events"));
    assert_eq!(events("glowsalon%40group.calendar.google.com").status, 200);
    assert_eq!(events("evilglowsalon%40group.calendar.google.com").status, 403);
    assert_eq!(events("GLOWSALON%40group.calendar.google.com").status, 403, "exact means exact, case included");

    let p3 = stub(true);
    let m = guard(&template_spec("model-anthropic"), &p3);
    let chat =
        |model: &str| call(&m, "POST", "/v1/messages", &json!({"model": model, "max_tokens": 10, "messages": []}));
    assert_eq!(chat("claude-haiku-4-5").status, 200);
    assert_eq!(chat("x-claude-haiku-4-5").status, 403);
    assert_eq!(
        chat("claude-haiku-4-5-20251001").status,
        403,
        "a dated alias is another value: list it if it is wanted"
    );
    assert_eq!((p.all(), p2.all(), p3.all()), (sent, 1, 1), "the refusals reached no provider");
}
