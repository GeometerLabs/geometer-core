//! Provider-qualified controls for one refund operation (M3, ADR-0039), against the stateful
//! payments STAND-IN over HTTPS (tests/standin: modelled on Stripe's documented refund and
//! idempotency behaviour; it is not Stripe). One test per scenario of plan section 9.3: a lost
//! request, a lost acknowledgement, duplicate delivery, concurrent requests, a changed amount under
//! the same intent, an approval that expires before the provider commits, a crash around dispatch
//! (the real binary), and an expired idempotency key.
//!
//! These are the implementer's own tests against a stand-in the implementer wrote: they show the
//! Guard's behaviour under the modelled semantics, not that a real provider behaves this way.

mod harness;
mod standin;
use geo_contracts::*;
use geo_gateway::http::{Request, Response};
use geo_guard::config::{UpstreamTls, Webhook};
use harness::*;
use serde_json::{Value as J, json};
use standin::{HOST, SECRET_KEY, StandIn, WEBHOOK_SECRET};
use std::io::BufRead;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const T0: u64 = 1_800_000_000_000;
const HOUR: u64 = 3_600_000;

fn receipt() -> ReceiptLookup {
    ReceiptLookup {
        v: 1,
        by_identity: "/v1/refunds?payment_intent={payment_intent}&limit=2".into(),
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

/// The refund's intent contract as M3 declares it: the identity is the agent's refund request id
/// (in metadata, so the provider's records carry it), the Guard derives the key, the provider keeps
/// keys for at least 24 hours.
fn intent(lookup: bool) -> GuardIntent {
    GuardIntent {
        tool: tool(),
        operation: "refund".into(),
        key_fields: vec!["metadata[refund_request]".into()],
        idempotency_header: Some("Idempotency-Key".into()),
        receipt_lookup: None,
        receipt_match_field: None,
        retry_safe: true,
        receipt: lookup.then(receipt),
        key_lifetime_seconds: Some(86_400),
        derive_key: Some(true),
    }
}

/// Approval above 50.00 in minor units (the provider's amounts are cents: an assumption recorded
/// in the ADR).
fn approval_minor() -> RuleVersion {
    geo_rules::binding::version(
        Id::new("large-refund-approval-cents").unwrap(),
        RuleBody::CallBoundApproval {
            tool: tool(),
            operation: "refund".into(),
            amount_field: "amount".into(),
            threshold: Value::Int("5000".into()),
            approval_field: "approval".into(),
        },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    )
}

struct Setup {
    p: StandIn,
    g: G,
}

fn setup_with(lookup: bool, rules: Vec<RuleVersion>, ttl: u64) -> Setup {
    let p = StandIn::start(Arc::new(AtomicU64::new(T0)));
    let g = guard_for(&p, lookup, rules, ttl, None);
    Setup { p, g }
}

fn guard_for(
    p: &StandIn,
    lookup: bool,
    rules: Vec<RuleVersion>,
    ttl: u64,
    share: Option<(Arc<tempfile::TempDir>, u32)>,
) -> G {
    let b = bundle(BundleOpts { rules, intents: vec![intent(lookup)], ttl, ..Default::default() });
    let mut o = Opts::new("enforce", &p.addr, b);
    o.upstream_headers = vec![("Authorization", "Bearer sk_test_standin_0123456789")];
    o.clock = p.clock.clone();
    o.share = share;
    let (ca, pin) = (p.ca_file.clone(), p.pin.clone());
    o.tweak = Some(Box::new(move |c| {
        c.upstream_tls = Some(UpstreamTls {
            server_name: Some(HOST.into()),
            ca_file: Some(ca),
            system_roots: Some(false),
            pins: vec![pin],
        });
        c.webhook = Some(Webhook {
            listen: "127.0.0.1:0".into(),
            secret: Some(WEBHOOK_SECRET.into()),
            secret_file: None,
            tolerance_seconds: None,
        });
    }));
    start(o)
}

fn setup() -> Setup {
    setup_with(true, vec![allowlist_rule(), once_rule()], 900)
}

fn form(pi: &str, amount: &str, rr: &str) -> String {
    format!("payment_intent={pi}&amount={amount}&metadata%5Brefund_request%5D={rr}")
}

fn call(g: &G, token: &str, body: &str) -> Response {
    geo_gateway::http::fetch(
        &g.proxy,
        &Request {
            method: "POST".into(),
            path: "/v1/refunds".into(),
            headers: vec![
                ("Authorization".into(), format!("Bearer {token}")),
                ("Content-Type".into(), "application/x-www-form-urlencoded".into()),
            ],
            body: body.as_bytes().to_vec(),
        },
    )
    .unwrap()
}

fn refund_call(g: &G, pi: &str, amount: &str, rr: &str) -> Response {
    call(g, "tok-py", &form(pi, amount, rr))
}

fn text(r: &Response) -> String {
    String::from_utf8_lossy(&r.body).to_string()
}

fn the_intent(g: &G) -> IntentRecord {
    g.guard.store.intents("enforce", 10).unwrap().remove(0)
}

fn intent_of(g: &G, rr: &str) -> IntentRecord {
    let m = IntentKeyMaterial {
        tool: tool(),
        operation: "refund".into(),
        semantics: "geo-guard".into(),
        tenant: Some(Id::new(TENANT).unwrap()),
        provider_account: Id::new("payments").unwrap(),
        key: [("metadata[refund_request]".to_string(), Value::Str(rr.into()))].into(),
    };
    let id = geo_contracts::intent::intent_id(&m);
    g.guard.store.intent("enforce", &Id::new(TENANT).unwrap(), &id).unwrap().unwrap().record
}

fn ledger_types(g: &G) -> Vec<(EvidenceKind, String, String)> {
    let l = g.ledger();
    l.scan(TENANT).unwrap().entries.into_iter().map(|e| (e.kind, e.body_type, e.subject)).collect()
}

/// Past the Guard's reply timeout, so the background pass treats an attempt as no longer in flight.
fn later(s: &Setup, ms: u64) {
    s.p.clock.fetch_add(ms, Ordering::SeqCst);
}

#[test]
fn a_lost_request_is_sent_again_with_the_same_derived_key_and_refunds_once() {
    let s = setup();
    s.p.faults(|f| f.drop_request = 1);
    let r = refund_call(&s.g, "pi_1", "1000", "rr-1");
    assert_eq!(r.status, 504, "{}", text(&r));
    assert_eq!(s.p.executed(), 0, "the request never reached the endpoint");
    let i = the_intent(&s.g);
    assert_eq!(i.state, IntentState::OutcomeUnknown);
    let key = i.idempotency_key.clone().expect("the Guard derived a key");
    assert!(key.starts_with("geo-") && key.ends_with("-0"), "{key}");
    // The retry: the provider shows no record, the key is inside its 24-hour retention, so the
    // Guard sends again with the SAME key (the provider would replay if the first had arrived).
    later(&s, 5_000);
    let r = refund_call(&s.g, "pi_1", "1000", "rr-1");
    assert_eq!(r.status, 200, "{}", text(&r));
    assert_eq!(http_header(&r, "guard-effect"), Some("acknowledged".into()));
    assert_eq!(s.p.executed(), 1);
    assert_eq!(s.p.refunds().len(), 1);
    let i = the_intent(&s.g);
    assert_eq!(i.state, IntentState::Acknowledged, "a 2xx is an acknowledgement, not a confirmed effect");
    assert_eq!(i.idempotency_key.as_deref(), Some(key.as_str()), "same key on the repeat");
    assert_eq!(i.effect, Some(EffectStatus::Pending));
    assert_eq!(i.attempts, 2);
    // The provider settles the refund; the background pass confirms it from the provider's record.
    s.p.settle();
    later(&s, 5_000);
    let rep = s.g.guard.reconcile_once();
    assert_eq!((rep.checked, rep.confirmed), (1, 1), "{rep:?}");
    let i = the_intent(&s.g);
    assert_eq!(i.state, IntentState::Confirmed);
    assert_eq!(i.confirmed_by.as_deref(), Some("receipt_lookup"));
    assert_eq!(i.effect, Some(EffectStatus::Committed));
    // Evidence keeps acknowledgement and receipt apart.
    let t = ledger_types(&s.g);
    assert!(t.iter().any(|(_, b, _)| b == "ProviderAcknowledged"));
    assert!(t.iter().any(|(k, b, _)| *k == EvidenceKind::ProviderReceipt && b == "ProviderReceipt"));
}

#[test]
fn a_lost_acknowledgement_is_reconciled_from_the_providers_record_without_a_retry() {
    let s = setup();
    s.p.faults(|f| f.drop_reply = 1);
    let r = refund_call(&s.g, "pi_1", "1000", "rr-1");
    assert_eq!(r.status, 504, "{}", text(&r));
    assert_eq!(s.p.refunds().len(), 1, "the provider committed; the reply was lost");
    assert_eq!(intent_of(&s.g, "rr-1").state, IntentState::OutcomeUnknown);
    // Three later refunds of the same payment: the lost one is on the second page of the
    // provider's list (newest first, two per page), so the lookup follows has_more.
    for rr in ["rr-a", "rr-b", "rr-c"] {
        assert_eq!(refund_call(&s.g, "pi_1", "500", rr).status, 200);
    }
    // Too soon: an attempt younger than the reply timeout is left alone.
    assert_eq!(s.g.guard.reconcile_once().checked, 0);
    later(&s, 5_000);
    let rep = s.g.guard.reconcile_once();
    assert_eq!((rep.checked, rep.still_pending), (4, 4), "the lost one and three acknowledged ones: {rep:?}");
    let i = intent_of(&s.g, "rr-1");
    assert_eq!(i.state, IntentState::Acknowledged, "found, pending at the provider: not confirmed");
    assert_eq!(i.provider_effect.as_deref(), Some("re_standin_1"));
    s.p.settle();
    later(&s, 5_000);
    assert_eq!(s.g.guard.reconcile_once().confirmed, 4);
    assert_eq!(intent_of(&s.g, "rr-1").state, IntentState::Confirmed);
    // The agent's blind retry is answered from the record: nothing is sent.
    let r = refund_call(&s.g, "pi_1", "1000", "rr-1");
    assert_eq!(r.status, 200);
    assert_eq!(http_header(&r, "guard-replayed"), Some("true".into()));
    assert_eq!(s.p.executed(), 4);
    assert_eq!(s.p.refunds().iter().filter(|r| r["metadata"]["refund_request"] == "rr-1").count(), 1);
}

#[test]
fn a_duplicate_delivery_is_answered_from_the_record_and_provider_events_are_deduplicated() {
    let s = setup();
    let hook = s.g.webhook.clone().unwrap();
    assert_eq!(refund_call(&s.g, "pi_1", "1000", "rr-1").status, 200);
    // The agent repeats the call (a duplicate delivery of its own request): not sent again.
    let r = refund_call(&s.g, "pi_1", "1000", "rr-1");
    assert_eq!((r.status, http_header(&r, "guard-replayed")), (200, Some("true".into())));
    assert_eq!(s.p.executed(), 1);
    // The refund succeeds. Its events (refund.created, then refund.updated) are delivered newest
    // first and each twice. The Guard does not trust their order or payload: an event prompts a
    // lookup of the record by id, and a duplicate id is ignored.
    s.p.settle();
    let st = s.p.deliver(&hook, WEBHOOK_SECRET, true, true);
    assert_eq!(st, vec![200, 200, 200, 200]);
    let evs = admin_get(&s.g, "/admin/provider-events")["events"].clone();
    assert_eq!(evs.as_array().unwrap().len(), 2, "two events, each processed once: {evs}");
    let i = the_intent(&s.g);
    assert_eq!(i.state, IntentState::Confirmed);
    assert_eq!(i.confirmed_by.as_deref(), Some("webhook"));
    // A late redelivery of the first event changes nothing.
    assert_eq!(s.p.redeliver(&hook, WEBHOOK_SECRET, 0), 200);
    assert_eq!(the_intent(&s.g).state, IntentState::Confirmed);
    // A forged event and a stale one are refused and change nothing.
    let body = serde_json::to_vec(&s.p.events()[1]).unwrap();
    let forged = geo_gateway::http::fetch(
        &hook,
        &Request {
            method: "POST".into(),
            path: "/provider/events".into(),
            headers: vec![("Stripe-Signature".into(), standin::sign("whsec_wrong", T0 / 1000, &body))],
            body: body.clone(),
        },
    )
    .unwrap();
    assert_eq!(forged.status, 400);
    let now_s = s.p.clock.load(Ordering::SeqCst) / 1000;
    let stale = geo_gateway::http::fetch(
        &hook,
        &Request {
            method: "POST".into(),
            path: "/provider/events".into(),
            headers: vec![("Stripe-Signature".into(), standin::sign(WEBHOOK_SECRET, now_s - 600, &body))],
            body,
        },
    )
    .unwrap();
    assert_eq!(stale.status, 400);
    assert!(text(&stale).contains("replays are not accepted"), "{}", text(&stale));
    // A refund made at the provider directly (not through the Guard) is reported, never acted on.
    let direct = s.p.request("POST", "/v1/refunds", &[], &form("pi_2", "500", "rr-direct"));
    assert_eq!(direct.status, 200);
    s.p.deliver(&hook, WEBHOOK_SECRET, false, false);
    let t = ledger_types(&s.g);
    assert!(t.iter().any(|(_, b, s)| b == "GuardControl" && s == "control:provider_effect_not_through_guard"), "{t:?}");
}

#[test]
fn concurrent_requests_for_one_intent_dispatch_once_and_a_key_conflict_is_not_read_as_no_effect() {
    let s = setup();
    let replica = guard_for(&s.p, true, vec![allowlist_rule(), once_rule()], 900, Some((s.g.tmp.clone(), 1)));
    s.p.faults(|f| f.delay_ms = 400);
    let addrs = [s.g.proxy.clone(), replica.proxy.clone()];
    let hs: Vec<_> = (0..8)
        .map(|i| {
            let a = addrs[i % 2].clone();
            std::thread::spawn(move || {
                geo_gateway::http::fetch(
                    &a,
                    &Request {
                        method: "POST".into(),
                        path: "/v1/refunds".into(),
                        headers: vec![
                            (
                                "Authorization".into(),
                                format!("Bearer {}", if i % 2 == 0 { "tok-py" } else { "tok-ts" }),
                            ),
                            ("Content-Type".into(), "application/x-www-form-urlencoded".into()),
                        ],
                        body: form("pi_3", "700", "rr-race").into_bytes(),
                    },
                )
                .unwrap()
                .status
            })
        })
        .collect();
    let st: Vec<u16> = hs.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(st.iter().filter(|c| **c == 200).count(), 1, "{st:?}");
    assert!(st.iter().all(|c| matches!(c, 200 | 202 | 409)), "{st:?}");
    assert_eq!(s.p.executed(), 1, "one execution at the provider for one intent: {st:?}");
    // The provider's own concurrency rule: one key in use twice -> 409 for the second. The Guard
    // derives the key for rr-held; a client elsewhere is using that exact key right now.
    s.p.faults(|f| f.delay_ms = 400);
    let i_key = geo_guard::receipt::derived_key(
        &geo_contracts::intent::intent_id(&IntentKeyMaterial {
            tool: tool(),
            operation: "refund".into(),
            semantics: "geo-guard".into(),
            tenant: Some(Id::new(TENANT).unwrap()),
            provider_account: Id::new("payments").unwrap(),
            key: [("metadata[refund_request]".to_string(), Value::Str("rr-held".into()))].into(),
        }),
        0,
    );
    let pclone = std::thread::scope(|sc| {
        let other = sc.spawn(|| {
            s.p.request("POST", "/v1/refunds", &[("Idempotency-Key", &i_key)], &form("pi_4", "300", "rr-held"))
        });
        std::thread::sleep(std::time::Duration::from_millis(150));
        let mine = refund_call(&s.g, "pi_4", "300", "rr-held");
        (other.join().unwrap(), mine)
    });
    let (other, mine) = pclone;
    assert_eq!(other.status, 200);
    assert_eq!(mine.status, 409, "{}", text(&mine));
    assert!(text(&mine).contains("idempotency_key_in_use"));
    assert_eq!(http_header(&mine, "guard-outcome"), Some("unknown".into()));
    // A 409 for a key in use is not "no effect": the intent stays uncertain until the record shows.
    assert_eq!(intent_of(&s.g, "rr-held").state, IntentState::OutcomeUnknown);
    s.p.faults(|f| f.delay_ms = 0);
    later(&s, 5_000);
    s.g.guard.reconcile_once();
    assert_eq!(intent_of(&s.g, "rr-held").state, IntentState::Acknowledged, "found at the provider");
}

#[test]
fn a_changed_amount_under_the_same_intent_is_refused_before_it_reaches_the_provider() {
    let s = setup();
    assert_eq!(refund_call(&s.g, "pi_1", "1000", "rr-1").status, 200);
    let r = refund_call(&s.g, "pi_1", "9000", "rr-1");
    assert_eq!(r.status, 409);
    assert!(text(&r).contains("different arguments"), "{}", text(&r));
    // While an attempt is uncertain, a changed amount is refused too.
    s.p.faults(|f| f.drop_reply = 1);
    assert_eq!(refund_call(&s.g, "pi_2", "1000", "rr-2").status, 504);
    later(&s, 5_000);
    let r = refund_call(&s.g, "pi_2", "2000", "rr-2");
    assert_eq!(r.status, 409);
    assert!(text(&r).contains("uncertain earlier attempt with different arguments"), "{}", text(&r));
    assert_eq!(s.p.executed(), 2);
    // Two refunds with equal amounts but different refund requests are two intents.
    assert_eq!(refund_call(&s.g, "pi_3", "1000", "rr-3").status, 200);
    assert_eq!(refund_call(&s.g, "pi_3", "1000", "rr-4").status, 200);
    assert_eq!(s.p.executed(), 4);
    // The provider's own rule, directly: the same key with another amount is an idempotency error.
    assert_eq!(
        s.p.request("POST", "/v1/refunds", &[("Idempotency-Key", "k-1")], &form("pi_4", "100", "x")).status,
        200
    );
    let e = s.p.request("POST", "/v1/refunds", &[("Idempotency-Key", "k-1")], &form("pi_4", "200", "x"));
    assert_eq!(e.status, 400);
    assert!(text(&e).contains("idempotency_error"));
}

#[test]
fn an_approval_that_expires_before_the_provider_commits_is_not_used_and_a_late_commit_is_reported() {
    let s = setup_with(true, vec![allowlist_rule(), once_rule(), approval_minor()], 60);
    let held = refund_call(&s.g, "pi_1", "8000", "rr-1");
    assert_eq!(held.status, 202, "{}", text(&held));
    let ap = http_header(&held, "guard-held").unwrap();
    assert_eq!(admin_post(&s.g, &format!("/admin/approvals/{ap}/approve"), &json!({})).status, 200);
    // (a) The approval has 2 s left; a reply may take up to 3 s: not used.
    later(&s, 58_000);
    let r = refund_call(&s.g, "pi_1", "8000", "rr-1");
    assert_eq!(r.status, 403, "{}", text(&r));
    assert!(text(&r).contains("before the provider could answer"), "{}", text(&r));
    assert_eq!(s.p.executed(), 0);
    // (b) A fresh approval, then the provider is slow: it records the refund two minutes later,
    // after the approval's deadline. The provider does not check approvals, so this cannot be
    // prevented by the Guard: it is reported.
    let held = refund_call(&s.g, "pi_2", "8000", "rr-2");
    let ap2 = http_header(&held, "guard-held").unwrap();
    assert_eq!(admin_post(&s.g, &format!("/admin/approvals/{ap2}/approve"), &json!({})).status, 200);
    s.p.faults(|f| f.advance_at_commit_ms = 120_000);
    let r = refund_call(&s.g, "pi_2", "8000", "rr-2");
    assert_eq!(r.status, 200, "{}", text(&r));
    s.p.faults(|f| f.advance_at_commit_ms = 0);
    let d = s.g.last();
    assert!(d.reasons.iter().any(|x| x.contains("expired before the provider recorded")), "{:?}", d.reasons);
    let t = ledger_types(&s.g);
    assert!(t.iter().any(|(_, _, s)| s == "control:approval_lapsed_at_commit"));
    // (c) A lost request after the approval was used: the approval is spent, so the retry needs a
    // fresh one, and the Guard asks the provider before sending again.
    let held = refund_call(&s.g, "pi_3", "8000", "rr-3");
    let ap3 = http_header(&held, "guard-held").unwrap();
    assert_eq!(admin_post(&s.g, &format!("/admin/approvals/{ap3}/approve"), &json!({})).status, 200);
    s.p.faults(|f| f.drop_request = 1);
    assert_eq!(refund_call(&s.g, "pi_3", "8000", "rr-3").status, 504);
    later(&s, 5_000);
    let again = refund_call(&s.g, "pi_3", "8000", "rr-3");
    assert_eq!(again.status, 202, "a spent approval does not cover the resend: {}", text(&again));
    let ap4 = http_header(&again, "guard-held").unwrap();
    assert_ne!(ap4, ap3);
    assert_eq!(admin_post(&s.g, &format!("/admin/approvals/{ap4}/approve"), &json!({})).status, 200);
    let r = refund_call(&s.g, "pi_3", "8000", "rr-3");
    assert_eq!(r.status, 200, "{}", text(&r));
    assert_eq!(s.p.refunds().iter().filter(|x| x["metadata"]["refund_request"] == "rr-3").count(), 1);
}

#[test]
fn an_expired_key_is_never_reused_the_providers_record_is_asked_instead() {
    // The hazard, at the provider directly: a key reused after its retention executes again.
    let q = StandIn::start(Arc::new(AtomicU64::new(T0)));
    assert_eq!(
        q.request("POST", "/v1/refunds", &[("Idempotency-Key", "k-old")], &form("pi_1", "100", "a")).status,
        200
    );
    q.clock.fetch_add(25 * HOUR, Ordering::SeqCst);
    assert_eq!(
        q.request("POST", "/v1/refunds", &[("Idempotency-Key", "k-old")], &form("pi_1", "100", "a")).status,
        200
    );
    assert_eq!(q.refunds().len(), 2, "the stand-in, like the documented provider, forgets keys after 24 hours");

    // With a lookup declared: the lost acknowledgement is found, not repeated, after 25 hours.
    let s = setup();
    s.p.faults(|f| f.drop_reply = 1);
    assert_eq!(refund_call(&s.g, "pi_1", "1000", "rr-1").status, 504);
    later(&s, 25 * HOUR);
    let r = refund_call(&s.g, "pi_1", "1000", "rr-1");
    assert_eq!(r.status, 200, "{}", text(&r));
    assert_eq!(http_header(&r, "guard-replayed"), Some("true".into()));
    assert_eq!(s.p.executed(), 1, "no second refund");

    // Without a lookup: inside the window the derived key makes the repeat safe (the provider
    // replays its saved answer); after it, the Guard holds for a person.
    let s2 = setup_with(false, vec![allowlist_rule(), once_rule()], 900);
    s2.p.faults(|f| f.drop_reply = 1);
    assert_eq!(refund_call(&s2.g, "pi_1", "1000", "rr-1").status, 504);
    later(&s2, HOUR);
    let r = refund_call(&s2.g, "pi_1", "1000", "rr-1");
    assert_eq!(r.status, 200, "{}", text(&r));
    assert_eq!(http_header(&r, "idempotent-replayed"), Some("true".into()), "the provider replayed its saved answer");
    assert_eq!((s2.p.executed(), s2.p.replayed()), (1, 1));
    s2.p.faults(|f| f.drop_request = 1);
    assert_eq!(refund_call(&s2.g, "pi_2", "1000", "rr-2").status, 504);
    later(&s2, 25 * HOUR);
    let r = refund_call(&s2.g, "pi_2", "1000", "rr-2");
    assert_eq!(r.status, 202, "{}", text(&r));
    assert!(text(&r).contains("at least 23 h"), "{}", text(&r));
    assert_eq!(s2.p.executed(), 1, "the expired key was not used");
    // A person checks the provider and confirms it did not happen: the next attempt gets a NEW key
    // (epoch 1), so a provider that kept the old key longer cannot replay an old answer.
    let id = intent_of(&s2.g, "rr-2").intent.to_string();
    assert_eq!(
        admin_post(&s2.g, "/admin/intents/resolve", &json!({"intent": id, "resolution": "did_not_happen"})).status,
        200
    );
    assert_eq!(refund_call(&s2.g, "pi_2", "1000", "rr-2").status, 200);
    assert_eq!(s2.p.executed(), 2);
    let i = intent_of(&s2.g, "rr-2");
    assert!(i.idempotency_key.as_deref().unwrap().ends_with("-1"), "{:?}", i.idempotency_key);
}

// ------------------------------------------- crash around dispatch, with the real binary

struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_guard(cfg: &std::path::Path, crash: Option<&str>) -> (Proc, String, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_geo-guard"));
    c.args(["run", "--config"]).arg(cfg).stdout(Stdio::piped()).stderr(Stdio::inherit());
    if let Some(v) = crash {
        c.env(v, "1");
    }
    let mut child = c.spawn().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let field = |k: &str| {
        line.split_whitespace()
            .find_map(|w| w.strip_prefix(&format!("{k}=")))
            .unwrap_or_else(|| panic!("no {k} in {line:?}"))
            .to_string()
    };
    (Proc(child), field("proxy"), field("admin"))
}

#[test]
fn a_crash_around_dispatch_is_recovered_from_the_providers_record() {
    // The real geo-guard process on the system clock; the stand-in shares that clock.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let p = StandIn::start(Arc::new(AtomicU64::new(now)));
    let tmp = tempfile::tempdir().unwrap();
    let b = bundle(BundleOpts {
        rules: vec![allowlist_rule(), once_rule()],
        intents: vec![intent(true)],
        ..Default::default()
    });
    std::fs::write(tmp.path().join("bundle.json"), b.encode()).unwrap();
    let cfg = format!(
        "listen = \"127.0.0.1:0\"\nadmin_listen = \"127.0.0.1:0\"\ndeployment = \"guard-proc\"\ntenant = \"acme\"\ntool = \"payments\"\nmode = \"enforce\"\nupstream = \"{}\"\nupstream_timeout_ms = 1000\nreconcile_interval_ms = 0\nstate = \"state.db\"\nbundle = \"bundle.json\"\n\n[upstream_headers]\nAuthorization = \"Bearer {SECRET_KEY}\"\n\n[upstream_tls]\nserver_name = \"{HOST}\"\nca_file = \"{}\"\nsystem_roots = false\npins = [\"{}\"]\n\n[[agents]]\nid = \"agent-py\"\ntoken_sha256 = \"{}\"\ntenant = \"acme\"\n\n[[admins]]\nid = \"owner\"\ntoken_sha256 = \"{}\"\n",
        p.addr,
        p.ca_file.display(),
        p.pin,
        geo_guard::util::sha256_hex("tok-py"),
        geo_guard::util::sha256_hex(ADMIN)
    );
    let cfg_path = tmp.path().join("guard.toml");
    std::fs::write(&cfg_path, cfg).unwrap();
    let send_refund = |proxy: &str, rr: &str| {
        geo_gateway::http::fetch(
            proxy,
            &Request {
                method: "POST".into(),
                path: "/v1/refunds".into(),
                headers: vec![
                    ("Authorization".into(), "Bearer tok-py".into()),
                    ("Content-Type".into(), "application/x-www-form-urlencoded".into()),
                ],
                body: form("pi_1", "1000", rr).into_bytes(),
            },
        )
    };
    let admin = |a: &str, method: &str, path: &str| -> J {
        let r = send(a, method, path, &[("Authorization", &format!("Bearer {ADMIN}"))], Some(&json!({}))).unwrap();
        serde_json::from_slice(&r.body).unwrap_or(J::Null)
    };
    let tick = |ms: u64| {
        std::thread::sleep(std::time::Duration::from_millis(ms));
        p.clock.fetch_add(ms, Ordering::SeqCst);
    };

    // (1) Dies after the durable dispatch record and before a byte reaches the provider.
    let (p1, proxy, _) = spawn_guard(&cfg_path, Some("GEO_GUARD_TEST_CRASH_BEFORE_SEND"));
    assert!(send_refund(&proxy, "rr-1").is_err());
    drop(p1);
    assert_eq!(p.executed(), 0);
    let (p2, proxy, adm) = spawn_guard(&cfg_path, None);
    assert_eq!(admin(&adm, "GET", "/admin/status")["in_flight"].as_array().unwrap().len(), 1);
    tick(1_200);
    // The retry asks the provider (no record), then sends with the same derived key: one refund.
    let r = send_refund(&proxy, "rr-1").unwrap();
    assert_eq!(r.status, 200, "{}", text(&r));
    assert_eq!(p.executed(), 1);
    drop(p2);

    // (2) Dies after the provider committed and before the outcome was written locally.
    let (p3, proxy, _) = spawn_guard(&cfg_path, Some("GEO_GUARD_TEST_CRASH_AFTER_UPSTREAM"));
    assert!(send_refund(&proxy, "rr-2").is_err());
    drop(p3);
    assert_eq!(p.executed(), 2, "the provider committed rr-2");
    let (_p4, proxy, adm) = spawn_guard(&cfg_path, None);
    tick(1_200);
    // The background pass (run now through the admin port) finds it at the provider; no retry needed.
    let rep = admin(&adm, "POST", "/admin/reconcile");
    // rr-2 (found at the provider) and rr-1 (acknowledged earlier) are both still pending there.
    assert_eq!((rep["checked"].clone(), rep["still_pending"].clone()), (json!(2), json!(2)), "{rep}");
    let intents = admin(&adm, "GET", "/admin/intents");
    let rr2 = intents["intents"].as_array().unwrap().iter().find(|i| i["provider_effect"] == "re_standin_2").cloned();
    assert_eq!(rr2.unwrap()["state"], json!("acknowledged"), "{intents}");
    let r = send_refund(&proxy, "rr-2").unwrap();
    assert_eq!((r.status, http_header(&r, "guard-replayed")), (200, Some("true".into())));
    assert_eq!(p.executed(), 2, "exactly one refund per intent across both crashes");
}
