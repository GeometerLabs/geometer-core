//! Q58: exact-call human approval. A hold becomes a pending approval bound to
//! the call digest, principal, tenant and policy; it is consumed once with a
//! fresh recheck, expires and can be revoked; a forged notification, a
//! changed call or a changed identity never dispatches. A call a person denied
//! is refused for 24 hours after the no, without asking again (ADR-0061,
//! addendum of 12 Nov 2026).

mod harness;
use geo_contracts::*;
use harness::*;
use serde_json::json;

fn setup() -> (String, G) {
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    (d, g)
}

fn hold(g: &G, token: &str, call: &serde_json::Value) -> String {
    let r = post(&g.proxy, token, "/v1/refunds", call);
    assert_eq!(r.status, 202, "held: {}", String::from_utf8_lossy(&r.body));
    body(&r)["guard"]["detail"]["approval"].as_str().unwrap().to_string()
}

fn approve(g: &G, id: &str) {
    let r = admin_post(g, &format!("/admin/approvals/{id}/approve"), &json!({}));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
}

#[test]
fn an_approval_dispatches_the_exact_call_once() {
    let (d, g) = setup();
    let call = refund("o-1", "60.00", "rr-1");
    let id = hold(&g, "tok-py", &call);
    assert_eq!(effects(&d), 0, "a hold has no dispatch");
    // Repeating the held call finds the same pending approval.
    assert_eq!(hold(&g, "tok-py", &call), id);
    let a = admin_get(&g, "/admin/approvals?state=pending");
    assert_eq!(a["approvals"].as_array().unwrap().len(), 1);
    assert!(a["approvals"][0]["summary"].as_str().unwrap().contains("60.00"));
    // The agent cannot approve its own call: its credential does not work on the admin port,
    // and the admin port is not reachable through the agent port.
    let r = send(
        &g.admin,
        "POST",
        &format!("/admin/approvals/{id}/approve"),
        &[("Authorization", "Bearer tok-py")],
        Some(&json!({})),
    )
    .unwrap();
    assert_eq!(r.status, 401);
    let r = post(&g.proxy, "tok-py", &format!("/admin/approvals/{id}/approve"), &json!({}));
    assert_eq!(r.status, 403);
    assert_eq!(effects(&d), 0);

    approve(&g, &id);
    // Retrying the identical call (with or without naming the approval) dispatches once.
    let mut with_id = call.clone();
    with_id["approval"] = json!(id);
    let ok = post(&g.proxy, "tok-py", "/v1/refunds", &with_id);
    assert_eq!(ok.status, 200);
    assert_eq!(effects(&d), 1);
    let dec = g.last();
    assert_eq!(dec.approval.as_ref().map(|a| a.as_str()), Some(id.as_str()));
    assert!(dec.dispatched && dec.outcome == GuardOutcome::Allow);
    let ap = g.guard.store.approval(&id).unwrap().unwrap();
    assert_eq!(ap.state, ApprovalState::Consumed);
    assert_eq!(
        ap.approver.as_ref().map(|a| a.as_str()),
        Some("owner"),
        "the approver is the admin credential's identity"
    );
    assert_eq!(ap.consumed_by.as_deref(), Some(dec.id.as_str()));

    // Reuse: the same approval never dispatches again (named or found by digest).
    let again = post(&g.proxy, "tok-py", "/v1/refunds", &with_id);
    assert_eq!(again.status, 403, "{}", String::from_utf8_lossy(&again.body));
    assert!(String::from_utf8_lossy(&again.body).contains("consumed"));
    let by_digest = post(&g.proxy, "tok-py", "/v1/refunds", &call);
    assert_eq!(by_digest.status, 202, "with no approval left the call is held again");
    assert_eq!(effects(&d), 1);
}

#[test]
fn changed_arguments_or_identity_never_use_an_approval() {
    let (d, g) = setup();
    let call = refund("o-1", "60.00", "rr-1");
    let id = hold(&g, "tok-py", &call);
    approve(&g, &id);
    // Changed amount, same approval named: denied. Not named: a different call, held.
    let mut changed = refund("o-1", "70.00", "rr-1");
    changed["approval"] = json!(id);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &changed);
    assert_eq!(r.status, 403);
    assert!(String::from_utf8_lossy(&r.body).contains("different call"), "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "70.00", "rr-1")).status, 202);
    // Another order, another refund request: also a different call.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "60.00", "rr-1")).status, 202);
    // The same call from another agent (another identity): the approval is not theirs.
    let mut other = call.clone();
    other["approval"] = json!(id);
    let r = post(&g.proxy, "tok-ts", "/v1/refunds", &other);
    assert_eq!(r.status, 403);
    assert_eq!(post(&g.proxy, "tok-ts", "/v1/refunds", &call).status, 202, "held for its own approval");
    // A forged approval id.
    let mut forged = call.clone();
    forged["approval"] = json!("ap-99");
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &forged).status, 403);
    assert_eq!(effects(&d), 0, "nothing dispatched");
    // The genuine call still works, once.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &call).status, 200);
    assert_eq!(effects(&d), 1);
}

#[test]
fn approvals_expire_and_can_be_revoked() {
    let (d, g) = setup();
    let call = refund("o-1", "60.00", "rr-1");
    let id = hold(&g, "tok-py", &call);
    approve(&g, &id);
    // Expired between approval and use: 900 s later the recheck fails.
    g.advance(901_000);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &call);
    assert_eq!(r.status, 202, "the expired approval is not used; the call is held for a new one");
    let listed = admin_get(&g, "/admin/approvals");
    let old = listed["approvals"].as_array().unwrap().iter().find(|a| a["id"] == json!(id)).unwrap().clone();
    assert_eq!(old["state"], json!("expired"));
    // Deciding an expired pending approval is refused.
    let id2 = body(&r)["guard"]["detail"]["approval"].as_str().unwrap().to_string();
    g.advance(901_000);
    let r = admin_post(&g, &format!("/admin/approvals/{id2}/approve"), &json!({}));
    assert_eq!(r.status, 409);
    // Revocation: approved, then revoked before use.
    let id3 = hold(&g, "tok-py", &call);
    approve(&g, &id3);
    let rv = admin_post(&g, &format!("/admin/approvals/{id3}/revoke"), &json!({}));
    assert_eq!(rv.status, 200);
    let mut named = call.clone();
    named["approval"] = json!(id3);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &named);
    assert_eq!(r.status, 403);
    assert!(String::from_utf8_lossy(&r.body).contains("revoked"));
    // A denied approval never dispatches either, and the same call is refused, not held again (ADR-0061 addendum).
    let id4 = hold(&g, "tok-py", &refund("o-2", "80.00", "rr-4"));
    assert_eq!(admin_post(&g, &format!("/admin/approvals/{id4}/deny"), &json!({})).status, 200);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "80.00", "rr-4"));
    assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(body(&r)["guard"]["reason_code"], "denied_by_approver");
    assert_eq!(effects(&d), 0);
}

#[test]
fn a_forged_notification_changes_nothing_and_a_signed_one_approves() {
    let (d, g) = setup();
    let call = refund("o-1", "60.00", "rr-1");
    let id = hold(&g, "tok-py", &call);
    let now = g.now();
    // Wrong secret, unknown approver, unsigned: all refused, nothing changes.
    assert_eq!(signed_notify(&g, "not-the-secret", &id, "approve", "manager-7", now).status, 401);
    assert_eq!(signed_notify(&g, "notify-secret-7", &id, "approve", "stranger", now).status, 401);
    let raw = json!({"approval": id, "decision": "approve", "approver": "manager-7"});
    let r = send(&g.admin, "POST", "/admin/notify", &[], Some(&raw)).unwrap();
    assert_eq!(r.status, 401);
    // Correctly signed but with no time: refused (it could be replayed for ever), nothing changes.
    let undated = json!({"approval": id, "decision": "approve", "approver": "manager-7"}).to_string();
    let sig = geo_guard::util::hmac_sha256_hex(b"notify-secret-7", undated.as_bytes());
    let r = send(
        &g.admin,
        "POST",
        "/admin/notify",
        &[("X-Geo-Signature", &sig)],
        Some(&serde_json::from_str::<serde_json::Value>(&undated).unwrap()),
    )
    .unwrap();
    assert_eq!(r.status, 401, "{}", String::from_utf8_lossy(&r.body));
    assert!(String::from_utf8_lossy(&r.body).contains("no time"));
    assert_eq!(g.guard.store.approval(&id).unwrap().unwrap().state, ApprovalState::Pending);
    // Dated far in the future: refused too.
    assert_eq!(signed_notify(&g, "notify-secret-7", &id, "approve", "manager-7", now + 10 * 60_000).status, 401);
    // A body altered after signing.
    let b = json!({"approval": id, "decision": "approve", "approver": "manager-7", "at_ms": now.to_string()});
    let sig = geo_guard::util::hmac_sha256_hex(
        b"notify-secret-7",
        json!({"approval": id, "decision": "deny", "approver": "manager-7", "at_ms": now.to_string()})
            .to_string()
            .as_bytes(),
    );
    let r = send(&g.admin, "POST", "/admin/notify", &[("X-Geo-Signature", &sig)], Some(&b)).unwrap();
    assert_eq!(r.status, 401);
    assert_eq!(g.guard.store.approval(&id).unwrap().unwrap().state, ApprovalState::Pending);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &call).status, 202);
    assert_eq!(effects(&d), 0);
    // A stale signed notification is a replay.
    assert_eq!(signed_notify(&g, "notify-secret-7", &id, "approve", "manager-7", now - 10 * 60_000).status, 401);
    // The genuine signed notification approves; a replay of it changes nothing.
    let r = signed_notify(&g, "notify-secret-7", &id, "approve", "manager-7", now);
    assert_eq!(r.status, 200);
    assert_eq!(signed_notify(&g, "notify-secret-7", &id, "approve", "manager-7", now).status, 409);
    assert_eq!(g.guard.store.approval(&id).unwrap().unwrap().approver.unwrap().as_str(), "manager-7");
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &call).status, 200);
    assert_eq!(effects(&d), 1);
}

#[test]
fn a_policy_change_invalidates_approvals_issued_under_the_old_policy() {
    let (d, g) = setup();
    let call = refund("o-1", "60.00", "rr-1");
    let id = hold(&g, "tok-py", &call);
    approve(&g, &id);
    // Roll out policy version 2 (same rules, new digest): the approval is bound to version 1.
    let v2 = bundle(BundleOpts { version: 2, ttl: 901, ..Default::default() });
    let r = admin_post(&g, "/admin/policy", &json!({"bundle": String::from_utf8(v2.encode()).unwrap()}));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &call);
    assert_eq!(r.status, 202, "held again under the new policy: {}", String::from_utf8_lossy(&r.body));
    assert_eq!(effects(&d), 0);
}

#[test]
fn a_tenant_collision_shares_neither_approvals_nor_intents() {
    // Two Guards over one store for two tenants, the same call, the same approval id space.
    let d = double();
    let a = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    let b_bundle = {
        let mut b = bundle(BundleOpts::default());
        b.tenant = Id::new("other").unwrap();
        b
    };
    let mut ob = Opts::new("enforce", &d, b_bundle);
    ob.tenant = "other";
    ob.agents = vec![("tok-py", "agent-py", "other")];
    ob.share = Some((a.tmp.clone(), 1));
    // The same store holds tenant acme's active policy: tenant other cannot be activated over it.
    let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| start(ob)));
    assert!(err.is_err(), "a store serves one tenant's policy: a bundle for another tenant is refused");
    // Separate stores, same agent name and same call: no approval crosses.
    let d2 = double();
    let mut ob = Opts::new("enforce", &d2, {
        let mut b = bundle(BundleOpts::default());
        b.tenant = Id::new("other").unwrap();
        b
    });
    ob.tenant = "other";
    ob.agents = vec![("tok-py", "agent-py", "other")];
    let other = start(ob);
    let call = refund("o-1", "60.00", "rr-1");
    let ida = hold(&a, "tok-py", &call);
    approve(&a, &ida);
    let mut named = call.clone();
    named["approval"] = json!(ida);
    let r = post(&other.proxy, "tok-py", "/v1/refunds", &named);
    assert_eq!(r.status, 403, "tenant acme's approval is unknown to tenant other");
    assert_eq!(effects(&d2), 0);
    assert_eq!(post(&a.proxy, "tok-py", "/v1/refunds", &call).status, 200);
    assert_eq!(effects(&d), 1);
}

/// ADR-0052 slice 6: a signed notification needs a time and a nonce; the nonce is kept for the replay window.
#[test]
fn a_notification_without_a_nonce_or_with_a_reused_one_is_refused() {
    let (_d, g) = setup();
    let id1 = hold(&g, "tok-py", &refund("o-1", "60.00", "rr-1"));
    let id2 = hold(&g, "tok-py", &refund("o-2", "60.00", "rr-2"));
    let now = g.now();
    let body = |id: &str, nonce: Option<&str>| {
        let mut b = json!({"approval": id, "decision": "approve", "approver": "manager-7", "at_ms": now.to_string()});
        if let Some(n) = nonce {
            b["nonce"] = json!(n);
        }
        b
    };
    // No nonce: refused in words, nothing changes.
    let r = notify_body(&g, "notify-secret-7", &body(&id1, None));
    assert_eq!(r.status, 401);
    assert!(String::from_utf8_lossy(&r.body).contains("no nonce"), "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(g.guard.store.approval(&id1).unwrap().unwrap().state, ApprovalState::Pending);
    // A fresh nonce works once.
    assert_eq!(notify_body(&g, "notify-secret-7", &body(&id1, Some("n-1"))).status, 200);
    // The same nonce again, even on another approval, is a replay: refused, and the other approval is untouched.
    let r = notify_body(&g, "notify-secret-7", &body(&id2, Some("n-1")));
    assert_eq!(r.status, 401);
    assert!(String::from_utf8_lossy(&r.body).contains("already used"), "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(g.guard.store.approval(&id2).unwrap().unwrap().state, ApprovalState::Pending);
    // A different nonce is accepted.
    assert_eq!(notify_body(&g, "notify-secret-7", &body(&id2, Some("n-2"))).status, 200);
    // The nonce table is kept in the store (so it survives a restart and is shared by replicas).
    assert!(!g.guard.store.use_notify_nonce("manager-7", "n-2", now, now, 11 * 60_000).unwrap());
}

// ------------------------------------------------------------------ B37: approval by several named people (ADR-0061)

const DANA: &str = "token-dana";
const ASHA: &str = "token-asha";
const RAVI: &str = "token-ravi";
const MEENA: &str = "token-meena";

fn role_decl(id: &str, max: Option<&str>, needed: Option<u32>) -> geo_guard::config::RoleDecl {
    geo_guard::config::RoleDecl {
        id: id.into(),
        tools: vec!["payments".into()],
        operations: vec!["refund".into()],
        rules: vec!["*".into()],
        tenants: vec![TENANT.into()],
        max_amount: max.map(str::to_string),
        amount_unit: Some("usd".into()),
        escalate_after_seconds: None,
        escalates_to: None,
        approvals_needed: needed,
    }
}

fn person(id: &str, token: &str, role: &str) -> geo_guard::config::ApproverDecl {
    geo_guard::config::ApproverDecl {
        id: id.into(),
        token_sha256: Some(geo_guard::util::sha256_hex(token)),
        roles: vec![role.into()],
    }
}

/// A desk that approves refunds up to 100.00 on one answer, and a committee of three of whom two must approve anything
/// larger. Asha and Ravi can also answer by signed notification (the relay's way).
fn committee() -> (String, G) {
    let d = double();
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts { ttl: 3600, ..Default::default() }));
    o.notify = vec![("asha", "secret-asha"), ("ravi", "secret-ravi")];
    o.tweak = Some(Box::new(|c| {
        c.roles = vec![role_decl("desk", Some("100.00"), None), role_decl("committee", None, Some(2))];
        c.approvers = vec![
            person("dana", DANA, "desk"),
            person("asha", ASHA, "committee"),
            person("ravi", RAVI, "committee"),
            person("meena", MEENA, "committee"),
        ];
    }));
    (d, start(o))
}

fn answer(g: &G, token: &str, id: &str, verb: &str) -> (u16, serde_json::Value) {
    let r = send(
        &g.admin,
        "POST",
        &format!("/admin/approvals/{id}/{verb}"),
        &[("Authorization", &format!("Bearer {token}"))],
        Some(&json!({})),
    )
    .unwrap();
    (r.status, body(&r))
}

fn asked_by(g: &G, who: &str, call: &serde_json::Value) -> geo_gateway::http::Response {
    send(&g.proxy, "POST", "/v1/refunds", &[("Authorization", "Bearer tok-py"), ("Geo-Requested-By", who)], Some(call))
        .unwrap()
}

fn review_of(g: &G, id: &str) -> serde_json::Value {
    let q = admin_get(g, "/admin/reviews");
    q["reviews"].as_array().unwrap().iter().find(|i| i["id"] == id).cloned().unwrap_or(serde_json::Value::Null)
}

#[test]
fn two_of_three_approve_a_large_refund_and_one_answer_alone_does_not() {
    let (d, g) = committee();
    // Up to the desk's ceiling: one answer, exactly as before, and none of the new keys anywhere.
    let small = refund("o-1", "60.00", "rr-1");
    let id = hold(&g, "tok-py", &small);
    let item = review_of(&g, &id);
    assert_eq!(item["waiting_for"], "desk");
    for k in ["approvals_needed", "approvals_given", "votes", "requested_by", "may_still_decide"] {
        assert!(item.get(k).is_none(), "{k} on a single-approver request: {item}");
    }
    let (s, a) = answer(&g, DANA, &id, "approve");
    assert_eq!((s, a["state"].as_str()), (200, Some("approved")), "{a}");
    for k in ["approvals_needed", "votes", "requested_by"] {
        assert!(a.get(k).is_none(), "{k} on a single-approver approval: {a}");
    }
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small).status, 200);
    assert_eq!(effects(&d), 1);

    // Above it: the committee, two of three.
    let large = refund("o-2", "150.00", "rr-2");
    let id = hold(&g, "tok-py", &large);
    let item = review_of(&g, &id);
    eprintln!("--- a review item that needs two approvals\n{item}\n");
    assert_eq!(item["waiting_for"], "committee");
    assert_eq!((item["approvals_needed"].as_u64(), item["approvals_given"].as_u64()), (Some(2), Some(0)), "{item}");
    assert_eq!(item["may_still_decide"], json!(["asha", "meena", "ravi"]));
    assert_eq!(item["requested_by"], json!([]));
    // The desk is not on the committee.
    assert_eq!(answer(&g, DANA, &id, "approve").0, 403);
    // One approval is recorded and is not enough.
    let (s, a) = answer(&g, ASHA, &id, "approve");
    assert_eq!((s, a["state"].as_str()), (200, Some("pending")), "{a}");
    assert_eq!(a["approvals_needed"], 2);
    assert_eq!(a["votes"][0]["approver"], "asha");
    assert_eq!(a["votes"][0]["approve"], true);
    assert_eq!(a["votes"][0]["role"], "committee");
    assert_eq!(hold(&g, "tok-py", &large), id, "still held, under the same request");
    assert_eq!(effects(&d), 1);
    // A second answer from the same person is not a second approval, and says what they answered.
    let (s, e) = answer(&g, ASHA, &id, "approve");
    assert_eq!(s, 409);
    assert!(e["error"].as_str().unwrap().contains(&format!("approval {id} is already approved by asha")), "{e}");
    let (s, e) = answer(&g, ASHA, &id, "deny");
    assert_eq!(s, 409, "a change of mind is not a second answer: {e}");
    let item = review_of(&g, &id);
    assert_eq!(item["may_still_decide"], json!(["meena", "ravi"]));
    assert_eq!(item["approvals_given"], 1);
    // The second, by signed notification (the relay's way): approved.
    let r = signed_notify(&g, "secret-ravi", &id, "approve", "ravi", g.now());
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let a = body(&r);
    assert_eq!(a["state"], "approved");
    assert_eq!(a["approver"], "ravi", "the approver whose answer met the rule");
    assert_eq!(a["votes"].as_array().unwrap().len(), 2);
    // The identical call goes once.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &large).status, 200);
    assert_eq!(effects(&d), 2);
    assert_eq!(g.guard.store.approval(&id).unwrap().unwrap().state, ApprovalState::Consumed);
    // Every vote is in the evidence ledger, and the decision carries the votes.
    let l = g.ledger();
    let p = geo_evidence::export::pack(&l, &geo_evidence::Access::Operator, TENANT, &Default::default()).unwrap();
    let votes = p.entries.iter().filter(|e| e.subject == "control:approval_vote").count();
    assert_eq!(votes, 2, "{:?}", p.entries.iter().map(|e| &e.subject).collect::<Vec<_>>());
}

#[test]
fn one_deny_refuses_and_nobody_who_asked_decides() {
    let (d, g) = committee();
    let call = refund("o-1", "150.00", "rr-1");
    // Asha asked the agent for it: she may not decide it, and is not among those to ask.
    let r = asked_by(&g, "asha", &call);
    assert_eq!(r.status, 202, "{}", String::from_utf8_lossy(&r.body));
    let id = body(&r)["guard"]["detail"]["approval"].as_str().unwrap().to_string();
    let item = review_of(&g, &id);
    assert_eq!(item["requested_by"], json!(["asha"]));
    assert_eq!(item["may_still_decide"], json!(["meena", "ravi"]));
    let (s, e) = answer(&g, ASHA, &id, "approve");
    assert_eq!(s, 403);
    assert!(e["error"].as_str().unwrap().contains("asha asked for this call"), "{e}");
    // Ravi asks for the identical call too: the same request, and now he may not decide it either.
    let r = asked_by(&g, "ravi", &call);
    assert_eq!(body(&r)["guard"]["detail"]["approval"], id.as_str());
    let item = review_of(&g, &id);
    assert_eq!(item["requested_by"], json!(["asha", "ravi"]));
    assert_eq!(item["may_still_decide"], json!(["meena"]));
    assert_eq!(answer(&g, RAVI, &id, "approve").0, 403);
    // Meena says no: one deny refuses it, whatever anyone else would say.
    let (s, a) = answer(&g, MEENA, &id, "deny");
    assert_eq!((s, a["state"].as_str()), (200, Some("denied")), "{a}");
    assert_eq!(a["approver"], "meena");
    // ADR-0061 addendum: the identical call is refused with the reason, whoever asks for it, and nobody is asked again.
    let again = post(&g.proxy, "tok-py", "/v1/refunds", &call);
    assert_eq!(again.status, 403, "refused, not held again: {}", String::from_utf8_lossy(&again.body));
    assert_eq!(body(&again)["guard"]["reason_code"], "denied_by_approver");
    assert_eq!(body(&again)["guard"]["detail"]["approval"], id.as_str());
    let r = asked_by(&g, "asha", &call);
    assert_eq!((r.status, body(&r)["guard"]["reason_code"].as_str()), (403, Some("denied_by_approver")));
    assert!(
        admin_get(&g, "/admin/reviews")["reviews"].as_array().unwrap().is_empty(),
        "no new request for the committee"
    );
    assert_eq!(effects(&d), 0);
    // A name that is not an id is refused before anything else.
    let r = asked_by(&g, "asha, not an id!", &call);
    assert_eq!(r.status, 400);
    assert_eq!(body(&r)["guard"]["code"], "bad_request");
    // Below the threshold the header changes nothing: the call goes.
    assert_eq!(asked_by(&g, "asha", &refund("o-3", "10.00", "rr-3")).status, 200);
    assert_eq!(effects(&d), 1);
}

#[test]
fn every_approving_voter_is_checked_again_when_the_approval_is_used() {
    let (d, g) = committee();
    let call = refund("o-1", "150.00", "rr-1");
    let id = hold(&g, "tok-py", &call);
    assert_eq!(answer(&g, ASHA, &id, "approve").0, 200);
    assert_eq!(answer(&g, MEENA, &id, "approve").1["state"], "approved");
    // Meena is removed before the agent sends the call again: the approval rests on her too, so it is not used.
    assert_eq!(admin_post(&g, "/admin/approvers/meena/disable", &json!({})).status, 200);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &call);
    assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
    assert!(String::from_utf8_lossy(&r.body).contains("given by meena"), "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(effects(&d), 0);
    // A role that needs more people than hold it is reported, and a number out of range is refused.
    let mut role = json!({"id": "committee", "tools": ["payments"], "operations": ["refund"], "rules": ["*"],
        "tenants": [TENANT], "approvals_needed": 4});
    assert_eq!(admin_post(&g, "/admin/roles", &role).status, 200);
    let dir = admin_get(&g, "/admin/directory");
    assert!(
        dir["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("needs 4 different approvers")),
        "{dir}"
    );
    role["approvals_needed"] = json!(0);
    assert_eq!(admin_post(&g, "/admin/roles", &role).status, 400);
    // And in guard.toml.
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    o.tweak = Some(Box::new(|c| c.roles = vec![role_decl("committee", None, Some(0))]));
    let e = try_start(o).err().expect("a role that needs nobody is refused");
    assert!(e.contains("approvals_needed"), "{e}");
}

/// The owner's decision of 12 Nov 2026 (ADR-0061, addendum): after a person says no to a held call, the identical call is refused at
/// once for 24 hours, with `reason_code: denied_by_approver` and the denied request in `detail`, and no new request is opened, so
/// nobody is asked again; naming the denied request gets the same reason; a call with other arguments is a new request as before; a
/// change of policy does not re-open the question; the refusal holds on a Guard started on the same store (a restart); after 24
/// hours the identical call is held again.
#[test]
fn a_call_a_person_denied_is_refused_for_a_day_without_asking_again() {
    let (d, g) = setup();
    let call = refund("o-1", "80.00", "rr-1");
    let id = hold(&g, "tok-py", &call);
    assert_eq!(admin_post(&g, &format!("/admin/approvals/{id}/deny"), &json!({})).status, 200);
    let denied_at = g.now();
    g.advance(60_000);

    // The identical call: refused at once, readably, and nothing is opened.
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &call);
    assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
    let b = body(&r);
    eprintln!("--- the identical call after a no\n{b}\n");
    let guard = &b["guard"];
    assert_eq!(guard["decision"], "deny");
    assert_eq!(
        guard["code"], "refused_by_policy",
        "the general code does not change: a client that does not know the reason still never retries"
    );
    assert_eq!(guard["retry"], "no");
    assert_eq!(guard["sent"], "no");
    assert_eq!(guard["reason_code"], "denied_by_approver");
    assert_eq!(guard["detail"]["approval"], id.as_str());
    assert_eq!(guard["detail"]["status"], "denied");
    assert_eq!(guard["detail"]["denied_at_ms"].as_u64(), Some(denied_at));
    assert_eq!(guard["detail"]["until_ms"].as_u64(), Some(denied_at + 86_400_000));
    let reason = guard["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("the person asked to approve this exact call said no"),
        "plain words, not a rule id first: {reason}"
    );
    assert!(!reason.contains("expire"), "never read as an approval that ran out: {reason}");
    assert!(
        admin_get(&g, "/admin/approvals?state=pending")["approvals"].as_array().unwrap().is_empty(),
        "no new request: nobody is asked again"
    );
    let dec = g.last();
    assert!(dec.outcome == GuardOutcome::Deny && dec.prevented && !dec.dispatched);
    assert_eq!(
        dec.approval.as_ref().map(|a| a.as_str()),
        Some(id.as_str()),
        "the refusal names the request that was denied"
    );

    // Naming the denied request: the same reason.
    let mut named = call.clone();
    named["approval"] = json!(id);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &named);
    assert_eq!((r.status, body(&r)["guard"]["reason_code"].as_str()), (403, Some("denied_by_approver")));

    // Another amount, another payment or another agent is another call: a new request, as before.
    let changed = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "70.00", "rr-1"));
    assert_eq!(changed.status, 202, "{}", String::from_utf8_lossy(&changed.body));
    assert_ne!(body(&changed)["guard"]["detail"]["approval"], id.as_str());
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "80.00", "rr-1")).status, 202);
    assert_eq!(post(&g.proxy, "tok-ts", "/v1/refunds", &call).status, 202, "another agent's identical call is its own");

    // A new policy does not re-open the question: the no is about the call.
    let v2 = bundle(BundleOpts { version: 2, ..Default::default() });
    assert_eq!(
        admin_post(&g, "/admin/policy", &json!({"bundle": String::from_utf8(v2.encode()).unwrap()})).status,
        200
    );
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &call).status, 403);

    // A Guard started on the same store (a restart) still refuses it.
    let mut o = Opts::new("enforce", &d, v2);
    o.share = Some((g.tmp.clone(), 1));
    o.clock = g.clock.clone();
    let restarted = start(o);
    let r = post(&restarted.proxy, "tok-py", "/v1/refunds", &call);
    assert_eq!(
        (r.status, body(&r)["guard"]["reason_code"].as_str()),
        (403, Some("denied_by_approver")),
        "{}",
        String::from_utf8_lossy(&r.body)
    );

    // Just before the day is up it is still refused; after it, the identical call is a new request again.
    g.advance(86_400_000 - 60_000 - 1);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &call).status, 403);
    g.advance(1);
    let later = post(&g.proxy, "tok-py", "/v1/refunds", &call);
    assert_eq!(later.status, 202, "{}", String::from_utf8_lossy(&later.body));
    assert_ne!(body(&later)["guard"]["detail"]["approval"], id.as_str());
    assert_eq!(effects(&d), 0, "nothing was refunded");
}

#[test]
fn call_bound_approval_with_string_encoding_reads_nested_dotted_amount_and_refuses_json_number() {
    let d = double();
    let spec = json!({
        "schema": 1,
        "tenant": TENANT,
        "tool": "payments",
        "name": "nested-cba",
        "version": 1,
        "reviewed_by": "owner",
        "routes": [{"method": "POST", "path": "/v1/refunds", "operation": "refund"}],
        "rules": [{
            "id": "refund-approval",
            "kind": "call_bound_approval",
            "operation": "refund",
            "amount_field": "money.value",
            "threshold": "50.00",
            "encoding": "string"
        }]
    });
    let b = geo_guard::compile::compile(spec.to_string().as_bytes()).unwrap().bundle;
    let g = start(Opts::new("enforce", &d, b));

    // Bare JSON number is refused when encoding is "string".
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &json!({"order_id": "o-1", "amount": "1.00", "money": {"value": 60}, "refund_request_id": "rr-num"}));
    assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
    assert!(String::from_utf8_lossy(&r.body).contains("encoding"));

    // Nested dotted string amount above threshold is held (even though top-level amount is 1.00), then dispatches once approved.
    let call = json!({"order_id": "o-1", "amount": "1.00", "money": {"value": "60.00"}, "refund_request_id": "rr-nested"});
    let aid = hold(&g, "tok-py", &call);
    approve(&g, &aid);
    let ok = post(&g.proxy, "tok-py", "/v1/refunds", &call);
    assert_eq!(ok.status, 200, "{}", String::from_utf8_lossy(&ok.body));
    assert_eq!(effects(&d), 1);
}
