//! Review and policy lifecycle (M4, ADR-0040): who may approve what, escalation, a recheck of the
//! approver's authority when an approval is used, policy exceptions, per-agent credentials and the
//! per-agent stop, and policy versions that take effect from a time. The implementer's own tests
//! against the payments double.

mod harness;
use geo_contracts::*;
use geo_guard::config::{ApproverDecl, RoleDecl};
use harness::*;
use serde_json::{Value as J, json};

const DESK: &str = "desk-token";
const LEAD: &str = "lead-token";
const OTHER: &str = "other-token";

fn role(id: &str, max: Option<&str>, after: Option<u64>, to: Option<&str>) -> RoleDecl {
    RoleDecl {
        id: id.into(),
        tools: vec!["payments".into()],
        operations: vec!["refund".into()],
        rules: vec!["large-refund-approval".into()],
        tenants: vec![TENANT.into()],
        max_amount: max.map(str::to_string),
        amount_unit: Some("usd".into()),
        escalate_after_seconds: after,
        escalates_to: to.map(str::to_string),
        approvals_needed: None,
    }
}

fn approver(id: &str, token: &str, roles: &[&str]) -> ApproverDecl {
    ApproverDecl {
        id: id.into(),
        token_sha256: Some(geo_guard::util::sha256_hex(token)),
        roles: roles.iter().map(|r| r.to_string()).collect(),
    }
}

/// A refunds desk (up to 200.00, escalates after 10 minutes to the lead), a lead (no ceiling), and
/// an approver for another tenant's refunds. The owner is an admin only.
fn guard(mode: &'static str) -> (G, String) {
    let d = double();
    let mut o = Opts::new(mode, &d, bundle(BundleOpts { ttl: 3600, ..Default::default() }));
    o.tweak = Some(Box::new(|c| {
        c.roles = vec![
            role("lead", None, None, None),
            role("desk", Some("200.00"), Some(600), Some("lead")),
            RoleDecl { tenants: vec!["globex".into()], ..role("globex-desk", None, None, None) },
        ];
        c.approvers = vec![
            approver("dana", DESK, &["desk"]),
            approver("lin", LEAD, &["lead"]),
            approver("gus", OTHER, &["globex-desk"]),
        ];
    }));
    (start(o), d)
}

fn as_(g: &G, token: &str, method: &str, path: &str, b: &J) -> (u16, J) {
    let r = send(&g.admin, method, path, &[("Authorization", &format!("Bearer {token}"))], Some(b)).unwrap();
    (r.status, body(&r))
}

fn held(g: &G, order: &str, amount: &str, rr: &str) -> String {
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund(order, amount, rr));
    assert_eq!(r.status, 202, "{}", String::from_utf8_lossy(&r.body));
    http_header(&r, "guard-held").unwrap()
}

#[test]
fn an_admin_alone_never_approves_and_nobody_can_when_there_is_no_approver() {
    let (g, d) = guard("enforce");
    let ap = held(&g, "o-1", "60.00", "rr-1");
    let (st, b) = as_(&g, ADMIN, "POST", &format!("/admin/approvals/{ap}/approve"), &json!({}));
    assert_eq!(st, 403, "{b}");
    assert!(b["error"].as_str().unwrap().contains("an admin credential alone never approves"));
    // An agent credential is not an approver either.
    assert_eq!(as_(&g, "tok-py", "POST", &format!("/admin/approvals/{ap}/approve"), &json!({})).0, 401);
    // With an empty directory, nobody can approve, and the status says so.
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    o.tweak = Some(Box::new(|c| {
        c.roles = vec![];
        c.approvers = vec![];
    }));
    let bare = start(o);
    let st = admin_get(&bare, "/admin/status");
    assert!(st["approvals_warnings"][0].as_str().unwrap().contains("Nobody can approve held calls"), "{st}");
    let ap = held(&bare, "o-1", "60.00", "rr-9");
    let (code, _) = as_(&bare, ADMIN, "POST", &format!("/admin/approvals/{ap}/approve"), &json!({}));
    assert_eq!(code, 403);
    let q = admin_get(&bare, "/admin/reviews");
    assert!(q["reviews"][0]["stuck"].as_str().unwrap().contains("nobody can approve it"), "{q}");
}

#[test]
fn only_a_role_covering_the_call_approves_and_the_limit_is_in_the_rules_units() {
    let (g, d) = guard("enforce");
    // Within the desk's limit: the desk approves; the approval is recorded with its approver.
    let ap = held(&g, "o-1", "60.00", "rr-1");
    let (st, b) = as_(&g, DESK, "POST", &format!("/admin/approvals/{ap}/approve"), &json!({}));
    assert_eq!(st, 200, "{b}");
    assert_eq!(b["approver"], json!("dana"));
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "60.00", "rr-1")).status, 200);
    // Above the desk's limit: the request goes to the lead (the lowest covering ceiling), and the desk
    // may not decide it.
    let big = held(&g, "o-2", "250.00", "rr-2");
    let (st, b) = as_(&g, DESK, "POST", &format!("/admin/approvals/{big}/approve"), &json!({}));
    assert_eq!(st, 403, "{b}");
    assert!(b["error"].as_str().unwrap().contains("above role desk's limit of 200.00 usd"), "{b}");
    // Another tenant's approver may not decide this tenant's call.
    let (st, b) = as_(&g, OTHER, "POST", &format!("/admin/approvals/{big}/approve"), &json!({}));
    assert_eq!(st, 403);
    assert!(b["error"].as_str().unwrap().contains("tenant"), "{b}");
    assert_eq!(as_(&g, LEAD, "POST", &format!("/admin/approvals/{big}/approve"), &json!({})).0, 200);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "250.00", "rr-2")).status, 200);
    assert_eq!(effects(&d), 2);
    // A signed notification is checked the same way: the signer needs a covering role.
    let small = held(&g, "o-3", "70.00", "rr-3");
    let mut o2 = Opts::new("enforce", &d, bundle(BundleOpts { ttl: 3600, ..Default::default() }));
    o2.share = Some((g.tmp.clone(), 1));
    o2.tweak = Some(Box::new(|c| {
        c.roles = vec![RoleDecl { tenants: vec!["globex".into()], ..role("globex-desk", None, None, None) }];
        c.approvers =
            vec![ApproverDecl { id: "manager-7".into(), token_sha256: None, roles: vec!["globex-desk".into()] }];
    }));
    let replica = start(o2);
    let r = signed_notify(&replica, "notify-secret-7", &small, "approve", "manager-7", g.now());
    assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
}

#[test]
fn escalation_opens_a_request_to_the_next_role_only_after_its_time() {
    let (g, _d) = guard("enforce");
    let ap = held(&g, "o-1", "60.00", "rr-1");
    let q = admin_get(&g, "/admin/reviews");
    assert_eq!(q["reviews"][0]["waiting_for"], json!("desk"));
    assert_eq!(q["reviews"][0]["chain"], json!(["desk", "lead"]));
    // The lead may not jump the queue.
    let (st, b) = as_(&g, LEAD, "POST", &format!("/admin/approvals/{ap}/approve"), &json!({}));
    assert_eq!(st, 403);
    assert!(b["error"].as_str().unwrap().contains("may act once it escalates"), "{b}");
    g.advance(599_000);
    assert_eq!(g.guard.review_tick(), 0);
    g.advance(2_000);
    assert_eq!(g.guard.review_tick(), 1, "ten minutes without a decision: escalated");
    let (st, q) = as_(&g, LEAD, "GET", "/admin/reviews", &json!({}));
    assert_eq!(st, 200);
    let it = &q["reviews"][0];
    assert_eq!(it["waiting_for"], json!("lead"));
    assert!(it["escalated_ms"].is_string());
    assert_eq!(it["you_may_decide"], json!(true));
    // What a reviewer sees: who, the exact arguments, the rule and its version, freshness, expiry.
    assert_eq!(it["agent"], json!("agent-py"));
    assert!(it["plain_arguments"].as_array().unwrap().iter().any(|a| a == "amount: 60.00"), "{it}");
    assert_eq!(it["rule"], json!("large-refund-approval"));
    assert!(it["rule_digest"].as_str().unwrap().starts_with("sha256:"));
    assert_eq!(it["policy_version"], json!("1"));
    assert!(it["policy_age_ms"].is_string() && it["expires_at_ms"].is_string());
    assert_eq!(as_(&g, LEAD, "POST", &format!("/admin/approvals/{ap}/approve"), &json!({})).0, 200);
}

#[test]
fn an_approval_is_not_used_once_its_approver_may_no_longer_give_it() {
    let (g, d) = guard("enforce");
    // The desk approves; then an admin lowers the desk's limit below the amount: the approval is
    // not used (checked again when it is used).
    let ap = held(&g, "o-1", "150.00", "rr-1");
    assert_eq!(as_(&g, DESK, "POST", &format!("/admin/approvals/{ap}/approve"), &json!({})).0, 200);
    let narrowed = json!({"id": "desk", "tools": ["payments"], "operations": ["refund"], "rules": ["large-refund-approval"],
        "tenants": [TENANT], "max_amount": "100.00", "amount_unit": "usd", "escalate_after_seconds": 600, "escalates_to": "lead"});
    assert_eq!(admin_post(&g, "/admin/roles", &narrowed).status, 200);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "150.00", "rr-1"));
    assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
    assert!(String::from_utf8_lossy(&r.body).contains("whose roles no longer cover this call"));
    // An approver who is removed after approving: their approval is not used either.
    let ap2 = held(&g, "o-2", "60.00", "rr-2");
    assert_eq!(as_(&g, DESK, "POST", &format!("/admin/approvals/{ap2}/approve"), &json!({})).0, 200);
    assert_eq!(admin_post(&g, "/admin/approvers/dana/disable", &json!({})).status, 200);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "60.00", "rr-2"));
    assert_eq!(r.status, 403);
    assert!(
        String::from_utf8_lossy(&r.body).contains("removed as an approver"),
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // And their credential stopped working.
    assert_eq!(as_(&g, DESK, "GET", "/admin/reviews", &json!({})).0, 401);
    assert_eq!(effects(&d), 0);
}

#[test]
fn an_exception_is_narrow_bounded_authorized_and_revocable() {
    let (g, d) = guard("enforce");
    let grant = |token: &str, b: J| as_(&g, token, "POST", "/admin/exceptions", &b);
    let ok = json!({"rule": "large-refund-approval", "matches": {"order_id": "o-1"}, "max_amount": "150.00",
        "seconds": 3600, "reason": "goodwill refund agreed by phone"});
    // An admin alone cannot grant one; a blanket, an unbounded or an over-limit one is refused.
    assert_eq!(grant(ADMIN, ok.clone()).0, 403);
    let mut blanket = ok.clone();
    blanket["matches"] = json!({});
    assert!(grant(DESK, blanket).1["error"].as_str().unwrap().contains("blanket waiver"));
    let mut long = ok.clone();
    long["seconds"] = json!(30 * 24 * 3600);
    assert!(grant(DESK, long).1["error"].as_str().unwrap().contains("at most"));
    let mut over = ok.clone();
    over["max_amount"] = json!("900.00");
    assert!(grant(DESK, over).1["error"].as_str().unwrap().contains("limit"));
    // An at-most-once rule (or a limit, a kill switch, a fail policy) is never waived.
    let (st, b) =
        grant(LEAD, json!({"rule": "refund-once", "matches": {"order_id": "o-1"}, "seconds": 60, "reason": "x"}));
    assert!(st == 404 || st == 409, "{b}");
    // A valid one: that order, up to its limit, needs no approval while it lasts.
    let (st, ex) = grant(DESK, ok.clone());
    assert_eq!(st, 200, "{ex}");
    assert_eq!(ex["approver"], json!("dana"));
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "120.00", "rr-1"));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert!(g.last().reasons.iter().any(|x| x.contains("exception") && x.contains("dana")), "{:?}", g.last().reasons);
    // Not for another order, not above its limit, not after it ends, not after it is revoked.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "120.00", "rr-2")).status, 202);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "180.00", "rr-3")).status, 202);
    let eid = ex["id"].as_str().unwrap().to_string();
    assert_eq!(as_(&g, LEAD, "POST", &format!("/admin/exceptions/{eid}/revoke"), &json!({})).0, 200);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "110.00", "rr-4")).status, 202);
    let (_, ex2) = grant(DESK, ok);
    g.advance(3_601_000);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "100.00", "rr-5")).status, 202, "ended");
    let _ = ex2;
    // The kill switch is not waived by an exception.
    let (_, _ex3) = grant(
        DESK,
        json!({"rule": "large-refund-approval", "matches": {"order_id": "o-3"}, "max_amount": "150.00", "seconds": 600, "reason": "y"}),
    );
    admin_post(&g, "/admin/kill", &json!({"on": true, "reason": "incident"}));
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-3", "120.00", "rr-6")).status, 503);
    assert_eq!(effects(&d), 1);
}

#[test]
fn per_agent_credentials_expire_and_are_revoked_one_at_a_time_and_one_agent_can_be_stopped() {
    let (g, d) = guard("enforce");
    // A short-lived credential for agent-py (one hour), issued by an admin, shown once.
    let r = admin_post(
        &g,
        "/admin/credentials",
        &json!({"kind": "agent", "subject": "agent-py", "ttl_seconds": 3600, "note": "rotation"}),
    );
    assert_eq!(r.status, 200);
    let b = body(&r);
    let (tok, cid) = (b["token"].as_str().unwrap().to_string(), b["credential"]["id"].as_str().unwrap().to_string());
    let small = || refund("o-1", "5.00", &format!("rr-{}", geo_guard::util::random_hex(3)));
    assert_eq!(post(&g.proxy, &tok, "/v1/refunds", &small()).status, 200);
    assert_eq!(g.last().principal.workload.as_str(), "agent-py");
    // A second one for agent-ts; revoking agent-py's leaves agent-ts's working.
    let b2 = body(&admin_post(
        &g,
        "/admin/credentials",
        &json!({"kind": "agent", "subject": "agent-ts", "ttl_seconds": 7200}),
    ));
    let tok2 = b2["token"].as_str().unwrap().to_string();
    assert_eq!(admin_post(&g, &format!("/admin/credentials/{cid}/revoke"), &json!({})).status, 200);
    assert_eq!(post(&g.proxy, &tok, "/v1/refunds", &small()).status, 401);
    assert_eq!(post(&g.proxy, &tok2, "/v1/refunds", &small()).status, 200);
    // Expiry is on the Guard's clock.
    g.advance(7_201_000);
    assert_eq!(post(&g.proxy, &tok2, "/v1/refunds", &small()).status, 401, "expired");
    // A credential for an agent the configuration does not define is refused.
    assert_eq!(admin_post(&g, "/admin/credentials", &json!({"kind": "agent", "subject": "ghost"})).status, 400);
    // Stop one agent: its new calls are refused; the other agent is not affected; allow again.
    assert_eq!(admin_post(&g, "/admin/agents/agent-py/stop", &json!({"on": true, "reason": "looping"})).status, 200);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &small());
    assert_eq!(r.status, 503);
    assert!(String::from_utf8_lossy(&r.body).contains("agent agent-py is stopped: looping"));
    assert_eq!(post(&g.proxy, "tok-ts", "/v1/refunds", &small()).status, 200);
    let gen_before = admin_get(&g, "/admin/status")["policy"]["generation"].clone();
    assert_eq!(admin_post(&g, "/admin/agents/agent-py/stop", &json!({"on": false})).status, 200);
    assert_eq!(
        admin_get(&g, "/admin/status")["policy"]["generation"],
        gen_before,
        "a per-agent stop fences no one else"
    );
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small()).status, 200);
    assert_eq!(effects(&d), 4);
}

#[test]
fn a_per_agent_stop_is_also_checked_at_admission() {
    // A stop that lands between the decision and the admission is still honoured (the admission
    // re-reads it in the same transaction as everything else).
    let (g, _d) = guard("enforce");
    let st = &g.guard.store;
    st.set_agent_kill("agent-py", true, "now", "owner", g.now()).unwrap();
    let mut d = g.guard.store.decisions(1).unwrap_or_default().pop().unwrap_or_else(|| {
        post(&g.proxy, "tok-ts", "/v1/refunds", &refund("o-1", "1.00", "rr-x"));
        g.last()
    });
    d.principal.workload = Id::new("agent-py").unwrap();
    d.id = Id::new("gd-admission-test").unwrap();
    let generation = st.generation().unwrap();
    let adm = geo_guard::store::Admission {
        outbox: vec![],
        decision: &d,
        generation,
        approval: None,
        limits: vec![],
        intent: None,
        authority_lease: None,
        now_ms: g.now(),
    };
    match st.admit(&adm) {
        Err(geo_guard::store::AdmitError::KillSwitch(w)) => assert!(w.contains("agent agent-py is stopped"), "{w}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn watching_applies_exceptions_and_agent_stops_as_would_results() {
    let (g, d) = guard("shadow");
    // Watching creates no approval, so there is nothing to decide; an exception still changes the
    // would-result (one decision function in both modes).
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "60.00", "rr-1"));
    assert_eq!(r.status, 200);
    assert_eq!(g.last().outcome, GuardOutcome::Hold);
    let (st, _) = as_(
        &g,
        DESK,
        "POST",
        "/admin/exceptions",
        &json!({"rule": "large-refund-approval", "matches": {"order_id": "o-1"},
        "max_amount": "100.00", "seconds": 600, "reason": "watch test"}),
    );
    assert_eq!(st, 200);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "60.00", "rr-2")).status, 200);
    assert_eq!(g.last().outcome, GuardOutcome::Allow);
    admin_post(&g, "/admin/agents/agent-py/stop", &json!({"on": true}));
    assert_eq!(
        post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "1.00", "rr-3")).status,
        200,
        "watching forwards"
    );
    let last = g.last();
    assert_eq!((last.outcome, last.prevented), (GuardOutcome::Deny, false));
    assert_eq!(effects(&d), 3);
}

#[test]
fn a_policy_version_takes_effect_only_from_its_time_and_names_its_owner() {
    let (g, _d) = guard("enforce");
    let later = g.now() + 3_600_000;
    let b2 = geo_rules::guard::with_owner(
        bundle(BundleOpts { version: 2, ..Default::default() }),
        Some(Id::new("maria").unwrap()),
        Some(later),
    );
    let r = admin_post(&g, "/admin/policy", &json!({"bundle": String::from_utf8(b2.encode()).unwrap()}));
    assert_eq!(r.status, 409);
    assert!(String::from_utf8_lossy(&r.body).contains("takes effect at"), "{}", String::from_utf8_lossy(&r.body));
    g.advance(3_600_000);
    assert_eq!(
        admin_post(&g, "/admin/policy", &json!({"bundle": String::from_utf8(b2.encode()).unwrap()})).status,
        200
    );
    let st = admin_get(&g, "/admin/status");
    assert_eq!(st["policy"]["owner"], json!("maria"));
    assert_eq!(st["policy"]["effective_from_ms"], json!(later.to_string()));
    // A Guard whose only policy is not in effect yet does not start.
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = g.guard.cfg().as_ref().clone();
    cfg.state = tmp.path().join("s.db");
    cfg.bundle = tmp.path().join("b.json");
    cfg.bundle_digest = None;
    if pg::enabled() {
        cfg.database_url = Some(pg::server().new_database());
    }
    let future = geo_rules::guard::with_owner(bundle(BundleOpts::default()), None, Some(g.now() + 60_000));
    std::fs::write(&cfg.bundle, future.encode()).unwrap();
    let c = g.clock.clone();
    let clock: geo_guard::util::Clock = std::sync::Arc::new(move || c.load(std::sync::atomic::Ordering::SeqCst));
    let e = geo_guard::engine::Guard::new(cfg, clock, None).err().unwrap();
    assert!(e.contains("takes effect at"), "{e}");
}

#[test]
fn approvers_and_roles_are_managed_through_the_admin_port_with_tokens_shown_once() {
    let (g, _d) = guard("enforce");
    // A role that would escalate after its requests expire is refused; one to a missing role too.
    let bad = json!({"id": "slow", "tools": ["payments"], "operations": ["refund"], "rules": ["*"], "tenants": [TENANT], "escalate_after_seconds": 99999});
    assert_eq!(admin_post(&g, "/admin/roles", &bad).status, 400);
    let dangling = json!({"id": "x", "tools": ["payments"], "operations": ["refund"], "rules": ["*"], "tenants": [TENANT], "escalates_to": "nobody"});
    assert_eq!(admin_post(&g, "/admin/roles", &dangling).status, 400);
    // A new approver gets a credential shown once (the Guard keeps only its hash).
    let r = admin_post(&g, "/admin/approvers", &json!({"id": "maria", "roles": ["desk"], "note": "refunds"}));
    assert_eq!(r.status, 200);
    let b = body(&r);
    let tok = b["token"].as_str().unwrap().to_string();
    let dir = admin_get(&g, "/admin/directory");
    assert!(!dir.to_string().contains(&tok), "the directory never shows a token");
    assert!(dir["approvers"].as_array().unwrap().iter().any(|a| a["id"] == "maria"));
    let ap = held(&g, "o-1", "60.00", "rr-1");
    assert_eq!(as_(&g, &tok, "POST", &format!("/admin/approvals/{ap}/approve"), &json!({})).0, 200);
    // An approver credential cannot operate the Guard.
    assert_eq!(as_(&g, &tok, "POST", "/admin/kill", &json!({"on": true})).0, 403);
    // An approver with an unknown role is refused.
    assert_eq!(admin_post(&g, "/admin/approvers", &json!({"id": "x", "roles": ["nope"]})).status, 400);
}
