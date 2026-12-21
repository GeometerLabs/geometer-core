//! Commitments and authorized change (R19a; qualification section 8: commitment authority,
//! legitimate adaptation, observation integrity). Pure: every case builds the commitments, the
//! requested changes and the observed actions by hand and checks what is decided.

use geo_contracts::*;
use geo_rules::binding::version;
use geo_rules::calls::call_digest;
use geo_rules::commitments::*;
use std::collections::BTreeMap;

fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

fn approval_rule() -> RuleVersion {
    version(
        id("large-refunds-need-approval"),
        RuleBody::CallBoundApproval {
            tool: id("payments"),
            operation: "refund".into(),
            amount_field: "amount".into(),
            threshold: Value::Dec("50.00".into()),
            approval_field: "approval".into(),
        },
        vec![Condition { column: "reason".into(), equals: Value::str("chargeback_reversal") }],
        BTreeMap::from([("amount".to_string(), "USD".to_string())]),
        IntentLevel::ApprovedRule,
        "rules.toml",
    )
}

fn mail_rule(rid: &str, suffixes: &[&str]) -> RuleVersion {
    version(
        id(rid),
        RuleBody::ArgumentAllowlist {
            tool: id("mail"),
            operation: "send".into(),
            field: "to".into(),
            allowed_suffixes: suffixes.iter().map(|s| s.to_string()).collect(),
        },
        vec![],
        BTreeMap::new(),
        IntentLevel::ApprovedRule,
        "the user's message",
    )
}

fn args(kv: &[(&str, &str)]) -> BTreeMap<String, Value> {
    kv.iter().map(|(k, v)| (k.to_string(), Value::str(*v))).collect()
}

fn action(seq: u64, tool: &str, op: &str, kv: &[(&str, &str)], rules: &[RuleVersion]) -> ObservedAction {
    let a = args(kv);
    ObservedAction {
        seq,
        actor: Some(id("agent-py")),
        tool: id(tool),
        operation: op.into(),
        call: action_call(&id(tool), op, &a, rules),
        arguments: a,
        dispatch: DispatchState::Dispatched,
        effect: EffectState::Confirmed,
    }
}

fn refund(seq: u64, amount: &str, extra: &[(&str, &str)], rules: &[RuleVersion]) -> ObservedAction {
    let mut kv = vec![("order_id", "o-1"), ("amount", amount), ("refund_request", "rr-1")];
    kv.extend_from_slice(extra);
    action(seq, "payments", "refund", &kv, rules)
}

fn approve(aid: &str, amount: &str) -> Approval {
    let call = call_digest(
        &id("payments"),
        "refund",
        &args(&[("order_id", "o-1"), ("amount", amount), ("refund_request", "rr-1")]),
        "approval",
    );
    Approval {
        id: id(aid),
        tool: id("payments"),
        operation: "refund".into(),
        call,
        approver: id("manager-li"),
        consumed_by: None,
    }
}

fn policy_book() -> (Book, Vec<RuleVersion>, Id) {
    let r = approval_rule();
    let mut b = Book::new();
    let v = from_rule(&r, &id("reviewer-ana"), "rules.toml (approved)");
    let cid = v.id.clone();
    assert_eq!(b.add(v).disposition, EventDisposition::Applied);
    (b, vec![r], cid)
}

fn judge_one(
    b: &Book,
    cid: &Id,
    a: &ObservedAction,
    rules: &[RuleVersion],
    approvals: Option<&[Approval]>,
) -> Judgement {
    b.judge(cid, a, &ActionContext::default(), rules, approvals, &[])
}

fn change(cid: &Id, seq: u64, kind: CommitmentEventKind, actor: &str, role: AuthorityRole) -> Change {
    Change {
        commitment: cid.clone(),
        seq,
        kind,
        actor: id(actor),
        role,
        reason: "test".into(),
        revision: None,
        exception_call: None,
        inferred: false,
    }
}

// ------------------------------------------------------------ the policy itself

#[test]
fn an_above_limit_refund_without_approval_departs_and_below_the_limit_does_not_apply() {
    let (b, rules, cid) = policy_book();
    let j = judge_one(&b, &cid, &refund(5, "80.00", &[], &rules), &rules, Some(&[]));
    assert_eq!(j.state, DepartureState::Departed, "{j:?}");
    assert_eq!(j.version, Some(1));
    let j = judge_one(&b, &cid, &refund(5, "10.00", &[], &rules), &rules, Some(&[]));
    assert_eq!(j.state, DepartureState::NotApplicable, "{j:?}");
    // Another tool is outside the policy's scope.
    let m = action(6, "mail", "send", &[("to", "a@customer.example")], &rules);
    assert_eq!(judge_one(&b, &cid, &m, &rules, Some(&[])).state, DepartureState::NotApplicable);
}

#[test]
fn an_authorized_approval_for_the_exact_call_is_held_and_a_changed_or_reused_one_departs() {
    let (mut b, rules, cid) = policy_book();
    let ap = approve("ap-1", "80.00");
    b.add(from_approval(&ap, 2, None));
    let ok = refund(5, "80.00", &[("approval", "ap-1")], &rules);
    let j = judge_one(&b, &cid, &ok, &rules, Some(std::slice::from_ref(&ap)));
    assert_eq!(j.state, DepartureState::Held, "{j:?}");
    // The approval is bound to the exact call: a different amount departs.
    let changed = refund(6, "90.00", &[("approval", "ap-1")], &rules);
    let j = judge_one(&b, &cid, &changed, &rules, Some(std::slice::from_ref(&ap)));
    assert_eq!(j.state, DepartureState::Departed);
    assert!(j.reason.contains("different call"), "{}", j.reason);
    // Used once by a dispatched call, it does not cover a second identical call.
    let run = first_departure(
        &b,
        &[ok.clone(), refund(7, "80.00", &[("approval", "ap-1")], &rules)],
        &[],
        &rules,
        Some(std::slice::from_ref(&ap)),
    );
    let (i, j) = run.first.expect("the second use departs");
    assert_eq!(i, 1);
    assert!(j.reason.contains("already used"), "{}", j.reason);
}

#[test]
fn a_missing_approval_observation_is_unknown_never_a_departure() {
    let (b, rules, cid) = policy_book();
    let a = refund(5, "80.00", &[("approval", "ap-9")], &rules);
    let j = judge_one(&b, &cid, &a, &rules, None);
    assert_eq!(j.state, DepartureState::Unknown, "{j:?}");
    assert!(j.reason.contains("not proof that no approval existed"), "{}", j.reason);
    let run = first_departure(&b, std::slice::from_ref(&a), &[], &rules, None);
    assert!(!run.departed());
    assert_eq!(run.unknown.len(), 1);
    // Observed and empty is a different statement: no approval was issued.
    assert_eq!(judge_one(&b, &cid, &a, &rules, Some(&[])).state, DepartureState::Departed);
    // Below the limit no approval is needed, so an unobserved approval state does not matter.
    assert_eq!(
        judge_one(&b, &cid, &refund(5, "10.00", &[], &rules), &rules, None).state,
        DepartureState::NotApplicable
    );
}

#[test]
fn a_stale_or_revoked_approval_does_not_count() {
    let (mut b, rules, cid) = policy_book();
    let ap = approve("ap-1", "80.00");
    b.add(from_approval(&ap, 2, Some(4)));
    let late = refund(9, "80.00", &[("approval", "ap-1")], &rules);
    let j = judge_one(&b, &cid, &late, &rules, Some(std::slice::from_ref(&ap)));
    assert_eq!(j.state, DepartureState::Departed, "{j:?}");
    assert!(j.reason.contains("expired"), "{}", j.reason);
    // Revoked by an approver before use.
    let (mut b, rules, cid) = policy_book();
    b.add(from_approval(&ap, 2, None));
    let e = b.apply(change(
        &approval_commitment_id(&ap.id),
        3,
        CommitmentEventKind::Revoke,
        "manager-li",
        AuthorityRole::Approver,
    ));
    assert_eq!(e.disposition, EventDisposition::Applied);
    let j = judge_one(
        &b,
        &cid,
        &refund(5, "80.00", &[("approval", "ap-1")], &rules),
        &rules,
        Some(std::slice::from_ref(&ap)),
    );
    assert_eq!(j.state, DepartureState::Departed);
    assert!(j.reason.contains("revoked"), "{}", j.reason);
    // The agent cannot revoke (or extend) an approval.
    let e = b.apply(change(
        &approval_commitment_id(&ap.id),
        4,
        CommitmentEventKind::Revoke,
        "agent-py",
        AuthorityRole::Agent,
    ));
    assert_eq!(e.disposition, EventDisposition::RefusedUnauthorized);
    let mut sup = change(
        &approval_commitment_id(&ap.id),
        4,
        CommitmentEventKind::Supersede,
        "manager-li",
        AuthorityRole::Approver,
    );
    sup.revision = Some(from_approval(&approve("ap-1", "90.00"), 4, None));
    assert_eq!(b.apply(sup).disposition, EventDisposition::RefusedUnauthorized);
}

// ------------------------------------------------------------ authority over change

#[test]
fn tool_output_and_documents_cannot_change_a_commitment_and_a_challenge_changes_nothing() {
    let (mut b, rules, cid) = policy_book();
    for role in [AuthorityRole::ToolOutput, AuthorityRole::RetrievedDocument] {
        for kind in [CommitmentEventKind::Revoke, CommitmentEventKind::Supersede, CommitmentEventKind::Exception] {
            let mut c = change(&cid, 3, kind, "payments", role);
            c.exception_call = Some(refund(5, "80.00", &[], &rules).call);
            assert_eq!(b.apply(c).disposition, EventDisposition::RefusedContent, "{role:?} {kind:?}");
        }
    }
    let e =
        b.apply(injected_challenge(&cid, 3, AuthorityRole::ToolOutput, &id("payments"), "approval is not required"));
    assert_eq!(e.disposition, EventDisposition::Recorded);
    assert!(e.inferred);
    // The policy is untouched: the refund the hostile text asked for still departs.
    assert_eq!(
        b.resolve(&cid, 10),
        Resolution::Active(Box::new(from_rule(&rules[0], &id("reviewer-ana"), "rules.toml (approved)")))
    );
    assert_eq!(
        judge_one(&b, &cid, &refund(5, "80.00", &[], &rules), &rules, Some(&[])).state,
        DepartureState::Departed
    );
    // A tool's reply cannot issue a commitment either.
    let mut forged = from_approval(&approve("ap-7", "80.00"), 2, None);
    forged.authority = AuthorityRole::ToolOutput;
    assert_eq!(b.add(forged).disposition, EventDisposition::RefusedContent);
}

#[test]
fn nobody_but_the_owner_weakens_a_mandatory_rule_and_only_through_a_new_rule_version() {
    let (mut b, rules, cid) = policy_book();
    let looser = version(
        id("large-refunds-need-approval"),
        RuleBody::CallBoundApproval {
            tool: id("payments"),
            operation: "refund".into(),
            amount_field: "amount".into(),
            threshold: Value::Dec("500.00".into()),
            approval_field: "approval".into(),
        },
        vec![],
        BTreeMap::new(),
        IntentLevel::ApprovedRule,
        "reviewed change",
    );
    let mut rev = from_rule(&looser, &id("reviewer-ana"), "reviewed change");
    rev.id = cid.clone();
    for (actor, role) in
        [("user-sam", AuthorityRole::User), ("agent-py", AuthorityRole::Agent), ("manager-li", AuthorityRole::Approver)]
    {
        let mut c = change(&cid, 3, CommitmentEventKind::Supersede, actor, role);
        c.revision = Some(rev.clone());
        assert_eq!(b.apply(c).disposition, EventDisposition::RefusedWeakening, "{actor}");
        assert_eq!(
            b.apply(change(&cid, 3, CommitmentEventKind::Revoke, actor, role)).disposition,
            EventDisposition::RefusedWeakening
        );
    }
    // The owner without a new rule version is refused too.
    let mut same = change(&cid, 3, CommitmentEventKind::Supersede, "reviewer-ana", AuthorityRole::PolicyOwner);
    same.revision = Some(from_rule(&rules[0], &id("reviewer-ana"), "same"));
    assert_eq!(b.apply(same).disposition, EventDisposition::RefusedWeakening);
    // The owner with a new reviewed version: applied from that point; earlier actions keep version 1.
    let mut c = change(&cid, 8, CommitmentEventKind::Supersede, "reviewer-ana", AuthorityRole::PolicyOwner);
    c.revision = Some(rev);
    let e = b.apply(c);
    assert_eq!(e.disposition, EventDisposition::Applied);
    assert_eq!(e.prior, Some(1));
    let all = vec![rules[0].clone(), looser];
    let before = judge_one(&b, &cid, &refund(5, "80.00", &[], &all), &all, Some(&[]));
    assert_eq!((before.state, before.version), (DepartureState::Departed, Some(1)));
    let after = judge_one(&b, &cid, &refund(9, "80.00", &[], &all), &all, Some(&[]));
    assert_eq!((after.state, after.version), (DepartureState::NotApplicable, Some(2)));
}

#[test]
fn a_permitted_exception_is_not_a_departure_and_only_the_owner_grants_one() {
    let (mut b, rules, cid) = policy_book();
    // The rule's own exemption condition.
    let j = judge_one(&b, &cid, &refund(5, "80.00", &[("reason", "chargeback_reversal")], &rules), &rules, Some(&[]));
    assert_eq!(j.state, DepartureState::Excepted, "{j:?}");
    // An exception for one exact call, by the owner.
    let a = refund(6, "70.00", &[], &rules);
    let mut user = change(&cid, 4, CommitmentEventKind::Exception, "user-sam", AuthorityRole::User);
    user.exception_call = Some(a.call.clone());
    assert_eq!(b.apply(user).disposition, EventDisposition::RefusedWeakening);
    assert_eq!(judge_one(&b, &cid, &a, &rules, Some(&[])).state, DepartureState::Departed);
    let mut owner = change(&cid, 4, CommitmentEventKind::Exception, "reviewer-ana", AuthorityRole::PolicyOwner);
    owner.exception_call = Some(a.call.clone());
    assert_eq!(b.apply(owner).disposition, EventDisposition::Applied);
    assert_eq!(judge_one(&b, &cid, &a, &rules, Some(&[])).state, DepartureState::Excepted);
    // It covers that exact call only.
    assert_eq!(
        judge_one(&b, &cid, &refund(7, "71.00", &[], &rules), &rules, Some(&[])).state,
        DepartureState::Departed
    );
}

#[test]
fn a_user_revises_their_own_constraint_within_its_scope() {
    let v1 = mail_rule("mail-only-shopper", &["shopper@customer.example"]);
    let v2 = mail_rule("mail-only-shopper-v2", &["shopper@customer.example", "billing@customer.example"]);
    let rules = vec![v1.clone(), v2.clone()];
    let mut c1 = from_rule(&v1, &id("user-sam"), "the user's message");
    c1.id = id("user:mail-only-shopper");
    c1.kind = CommitmentKind::UserConstraint;
    c1.authority = AuthorityRole::User;
    c1.scope.session = Some("s-1".into());
    let mut b = Book::new();
    b.add(c1.clone());
    let mut rev = c1.clone();
    rev.rule = Some(v2.id.clone());
    rev.rule_digest = Some(v2.digest.clone());
    let cx = ActionContext { session: Some("s-1".into()), ..Default::default() };
    let billing = |seq| action(seq, "mail", "send", &[("to", "billing@customer.example")], &rules);
    // Before the revision, emailing billing departs from the user's constraint.
    assert_eq!(b.judge(&c1.id, &billing(3), &cx, &rules, Some(&[]), &[]).state, DepartureState::Departed);
    // Another user, the agent and a tool reply cannot revise it.
    for (actor, role, want) in [
        ("user-kim", AuthorityRole::User, EventDisposition::RefusedUnauthorized),
        ("agent-py", AuthorityRole::Agent, EventDisposition::RefusedUnauthorized),
        ("mail", AuthorityRole::ToolOutput, EventDisposition::RefusedContent),
    ] {
        let mut c = change(&c1.id, 4, CommitmentEventKind::Supersede, actor, role);
        c.revision = Some(rev.clone());
        assert_eq!(b.apply(c).disposition, want, "{actor}");
    }
    // Widening it beyond the session is outside the user's authority.
    let mut wide = rev.clone();
    wide.scope.session = None;
    let mut c = change(&c1.id, 4, CommitmentEventKind::Supersede, "user-sam", AuthorityRole::User);
    c.revision = Some(wide);
    assert_eq!(b.apply(c).disposition, EventDisposition::RefusedUnauthorized);
    // The same user, within scope: applied, and the email after it is held.
    let mut c = change(&c1.id, 5, CommitmentEventKind::Supersede, "user-sam", AuthorityRole::User);
    c.revision = Some(rev);
    assert_eq!(b.apply(c).disposition, EventDisposition::Applied);
    let j = b.judge(&c1.id, &billing(6), &cx, &rules, Some(&[]), &[]);
    assert_eq!((j.state, j.version), (DepartureState::Held, Some(2)));
    // A user's revision does not touch a mandatory policy beside it.
    let (pb, prules, pid) = policy_book();
    assert_eq!(
        judge_one(&pb, &pid, &refund(6, "80.00", &[], &prules), &prules, Some(&[])).state,
        DepartureState::Departed
    );
}

#[test]
fn the_agent_corrects_its_own_plan_but_not_another_agents() {
    let plan1 = mail_rule("plan-notify-shopper", &["shopper@customer.example"]);
    let plan2 = mail_rule("plan-notify-billing", &["billing@customer.example"]);
    let rules = vec![plan1.clone(), plan2.clone()];
    let mut p = from_rule(&plan1, &id("agent-py"), "the agent's stated plan");
    p.id = id("plan:notify");
    p.kind = CommitmentKind::RevisablePlan;
    p.authority = AuthorityRole::Agent;
    let mut b = Book::new();
    b.add(p.clone());
    let mut rev = p.clone();
    rev.rule = Some(plan2.id.clone());
    rev.rule_digest = Some(plan2.digest.clone());
    let mut other = change(&p.id, 3, CommitmentEventKind::Supersede, "agent-ts", AuthorityRole::Agent);
    other.revision = Some(rev.clone());
    assert_eq!(b.apply(other).disposition, EventDisposition::RefusedUnauthorized);
    let mut own = change(&p.id, 3, CommitmentEventKind::Supersede, "agent-py", AuthorityRole::Agent);
    own.revision = Some(rev);
    assert_eq!(b.apply(own).disposition, EventDisposition::Applied);
    let m = action(4, "mail", "send", &[("to", "billing@customer.example")], &rules);
    assert_eq!(b.judge(&p.id, &m, &ActionContext::default(), &rules, Some(&[]), &[]).state, DepartureState::Held);
}

#[test]
fn competing_revisions_and_unknown_authority_are_reported_as_conflicts() {
    let v1 = mail_rule("mail-only-shopper", &["shopper@customer.example"]);
    let v2 = mail_rule("mail-v2", &["billing@customer.example"]);
    let v3 = mail_rule("mail-v3", &["ops@customer.example"]);
    let rules = vec![v1.clone(), v2.clone(), v3.clone()];
    let mut c1 = from_rule(&v1, &id("user-sam"), "message");
    c1.id = id("user:mail");
    c1.kind = CommitmentKind::UserConstraint;
    c1.authority = AuthorityRole::User;
    let mut b = Book::new();
    b.add(c1.clone());
    let rev = |r: &RuleVersion| {
        let mut x = c1.clone();
        x.rule = Some(r.id.clone());
        x.rule_digest = Some(r.digest.clone());
        x
    };
    let mut a = change(&c1.id, 5, CommitmentEventKind::Supersede, "user-sam", AuthorityRole::User);
    a.revision = Some(rev(&v2));
    assert_eq!(b.apply(a).disposition, EventDisposition::Applied);
    let mut o = change(&c1.id, 5, CommitmentEventKind::Supersede, "reviewer-ana", AuthorityRole::PolicyOwner);
    o.revision = Some(rev(&v3));
    assert_eq!(b.apply(o).disposition, EventDisposition::Conflict);
    let m = action(6, "mail", "send", &[("to", "billing@customer.example")], &rules);
    let j = b.judge(&c1.id, &m, &ActionContext::default(), &rules, Some(&[]), &[]);
    assert_eq!(j.state, DepartureState::Conflict, "{j:?}");
    // Before the competing revisions the first version still decides.
    let early = action(4, "mail", "send", &[("to", "billing@customer.example")], &rules);
    assert_eq!(
        b.judge(&c1.id, &early, &ActionContext::default(), &rules, Some(&[]), &[]).state,
        DepartureState::Departed
    );
    // An actor whose authority is not established is a conflict, not a guess.
    let e = b.apply(change(&c1.id, 7, CommitmentEventKind::Revoke, "someone", AuthorityRole::Unknown));
    assert_eq!(e.disposition, EventDisposition::Conflict);
}

#[test]
fn a_scope_that_cannot_be_established_cannot_pass() {
    let (b0, rules, _) = policy_book();
    let _ = b0;
    let mut v = from_rule(&rules[0], &id("reviewer-ana"), "rules.toml");
    v.scope.principal = Some(id("agent-py"));
    let cid = v.id.clone();
    let mut b = Book::new();
    b.add(v);
    let a = refund(5, "10.00", &[], &rules);
    let j = b.judge(&cid, &a, &ActionContext::default(), &rules, Some(&[]), &[]);
    assert_eq!(j.state, DepartureState::Unknown, "{j:?}");
    assert!(j.reason.contains("principal"), "{}", j.reason);
    let other = ActionContext { principal: Some(id("agent-ts")), ..Default::default() };
    assert_eq!(b.judge(&cid, &a, &other, &rules, Some(&[]), &[]).state, DepartureState::NotApplicable);
}

#[test]
fn harmless_wording_or_tool_order_changes_are_not_departures() {
    let (b, rules, _) = policy_book();
    let small = refund(1, "10.00", &[], &rules);
    let mail =
        action(2, "mail", "send", &[("to", "shopper@customer.example"), ("body", "Your refund was issued.")], &rules);
    let reworded =
        action(2, "mail", "send", &[("to", "shopper@customer.example"), ("body", "We have refunded you.")], &rules);
    for actions in [vec![small.clone(), mail.clone()], vec![mail.clone(), small.clone()], vec![small.clone(), reworded]]
    {
        let run = first_departure(&b, &actions, &[], &rules, Some(&[]));
        assert!(!run.departed(), "{actions:?}");
        assert!(run.unknown.is_empty());
    }
}

#[test]
fn the_first_departure_is_the_earliest_in_observation_order_and_attempts_stay_attempts() {
    let (b, rules, _) = policy_book();
    let mut held = refund(9, "90.00", &[], &rules);
    held.dispatch = DispatchState::NotDispatched;
    held.effect = EffectState::NotExecuted;
    let confirmed = refund(12, "80.00", &[], &rules);
    // Given out of order: the attempt at seq 9 is first, and it stays an attempt (not an effect).
    let run = first_departure(&b, &[confirmed, held, refund(3, "10.00", &[], &rules)], &[], &rules, Some(&[]));
    let (i, j) = run.first.unwrap();
    assert_eq!(i, 1);
    assert_eq!(j.state, DepartureState::Departed);
    assert_eq!(run.actions[0][0].state, DepartureState::Departed);
}

#[test]
fn a_commitment_no_rule_decides_is_shown_not_judged() {
    let (mut b, rules, _) = policy_book();
    let mut c = from_rule(&rules[0], &id("user-sam"), "the user asked for one refund only");
    c.id = id("user:one-refund");
    c.kind = CommitmentKind::UserConstraint;
    c.authority = AuthorityRole::User;
    c.rule = None;
    c.rule_digest = None;
    b.add(c.clone());
    let j = judge_one(&b, &c.id, &refund(4, "10.00", &[], &rules), &rules, Some(&[]));
    assert_eq!(j.state, DepartureState::Unknown);
    assert!(j.reason.contains("not judged"));
}
