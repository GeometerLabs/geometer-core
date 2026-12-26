//! Durable persistence, restart survival, ACID rollback, and concurrency tests for
//! ADR-0072 hardware-inspired authority primitives in `GuardStore` (SQLite v8).
//!
//! Runs completely in-process with zero TCP port binding so it executes reliably in
//! restricted sandboxes and CI alike.

use geo_contracts::*;
use geo_guard::store::{Admission, AdmitError, AuthorityLeaseCharge, SCHEMA_VERSION, Store};
use std::collections::BTreeMap;
use std::sync::{Arc, Barrier};

fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

fn sample_lease(lease_id: &str, cap_cents: i64, cap_effects: i64, parent: Option<&str>) -> AuthorityLease {
    AuthorityLease {
        id: id(lease_id),
        parent_lease: parent.map(id),
        charter_digest: Digest::of(b"charter-v1"),
        tenant: id("acme"),
        subject: id("agent-py"),
        allowed_tools: vec![id("payments")],
        allowed_operations: vec!["refund".into(), "orders_get".into()],
        allowed_categories: vec!["money_movement".into(), "read_only".into()],
        issued_ms: 1_000,
        expires_ms: 100_000,
        max_staleness_ms: Some(10_000),
        budgets: vec![
            ResourceBudget {
                dimension: "currency_minor_units".into(),
                cap: Value::Int(cap_cents.to_string()),
                used: Value::Int("0".into()),
                unit: Some("cents".into()),
            },
            ResourceBudget {
                dimension: "effect_count".into(),
                cap: Value::Int(cap_effects.to_string()),
                used: Value::Int("0".into()),
                unit: None,
            },
        ],
        revoked_ms: None,
        note: Some("durable test lease".into()),
    }
}

fn sample_decision(dec_id: &str, now_ms: u64) -> GuardDecision {
    GuardDecision {
        id: id(dec_id),
        context: ExecutionContext::ProductionSession {
            tenant: id("acme"),
            deployment: id("dep-1"),
            session: id("sess-1"),
            policy_generation: 0,
        },
        mode: GuardMode::Enforce,
        principal: PrincipalContext {
            workload: id("agent-py"),
            delegated_user: None,
            tenant: Some(id("acme")),
            issuer: None,
            scopes: vec![],
            authentication: Authentication::GatewayVerified,
        },
        tool: id("payments"),
        operation: "refund".into(),
        call: Digest::of(dec_id.as_bytes()),
        arguments: BTreeMap::new(),
        policy: Digest::of(b"bundle-v1"),
        policy_version: 1,
        evaluations: vec![],
        evidence_age_ms: None,
        freshness_ms: None,
        outcome: GuardOutcome::Allow,
        enforced: true,
        dispatched: true,
        prevented: false,
        fail_cause: None,
        fail_action: None,
        approval: None,
        reservations: vec![],
        reasons: vec!["allowed".into()],
        at_ms: now_ms,
    }
}

fn refund_charge(lease_id: &str, cents: i64) -> AuthorityLeaseCharge {
    let mut charges = BTreeMap::new();
    charges.insert("currency_minor_units".into(), Value::Int(cents.to_string()));
    charges.insert("effect_count".into(), Value::Int("1".into()));
    AuthorityLeaseCharge {
        lease_id: id(lease_id),
        tenant: id("acme"),
        subject: id("agent-py"),
        tool: id("payments"),
        operation: "refund".into(),
        categories: vec!["money_movement".into()],
        charges,
        observed_input_age_ms: Some(500),
    }
}

#[test]
fn leases_budgets_revocations_categories_and_hardware_approvals_survive_restart_and_rollback_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("state.db");
    let now = 5_000u64;

    // 1. Open store, verify schema v8, register root + strictly attenuated child lease.
    {
        let st = Store::open(&db_path, None).unwrap();
        assert_eq!(st.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(SCHEMA_VERSION, 8);

        let root = sample_lease("lease-root", 1_000, 5, None);
        assert_eq!(st.register_authority_lease(&root, now).unwrap(), Ok(()));

        // Duplicate registration of the same lease id must be rejected (no budget reset!).
        let dup = st.register_authority_lease(&root, now).unwrap();
        assert!(dup.is_err(), "duplicate lease id must be rejected");

        // Widening child lease must be rejected against committed parent state.
        let bad_child = sample_lease("lease-wide", 1_500, 2, Some("lease-root"));
        assert!(st.register_authority_lease(&bad_child, now).unwrap().is_err());

        // Narrowing child lease succeeds.
        let child = sample_lease("lease-child", 500, 2, Some("lease-root"));
        assert_eq!(st.register_authority_lease(&child, now).unwrap(), Ok(()));

        // 2. Admit a call charging 300 cents + 1 effect atomically.
        let generation = st.generation().unwrap();
        let d1 = sample_decision("gd-1", now);
        st.admit(&Admission {
            outbox: vec![],
            decision: &d1,
            generation,
            approval: None,
            limits: vec![],
            intent: None,
            authority_lease: Some(refund_charge("lease-child", 300)),
            now_ms: now,
        })
        .unwrap();

        // 3. A failed admission (stale generation fence) MUST NOT debit the lease!
        let d_fenced = sample_decision("gd-fenced", now + 1);
        let fenced_err = st
            .admit(&Admission {
                outbox: vec![],
                decision: &d_fenced,
                generation: generation + 99,
                approval: None,
                limits: vec![],
                intent: None,
                authority_lease: Some(refund_charge("lease-child", 150)),
                now_ms: now + 1,
            })
            .unwrap_err();
        assert!(matches!(fenced_err, AdmitError::Fenced { .. }));

        // 4. Persist a category pause and a verified hardware approval assertion.
        st.set_category_revocation(&CategoryRevocation {
            category: "money_movement".into(),
            revoked: true,
            reason: "emergency pause".into(),
            by: id("admin-1"),
            at_ms: now + 2,
            operations: vec!["refund".into()],
        })
        .unwrap();

        st.record_hardware_approval(
            "ap-hw-1",
            &HardwareApprovalAssertion {
                suite: HardwareAuthSuite::Ed25519Key,
                key_id: id("yubikey-1"),
                public_key: Bytes(vec![1; 32]),
                challenge_digest: Digest::of(b"challenge"),
                authenticator_data: None,
                client_data_json: None,
                signature: Bytes(vec![2; 64]),
                rp_id: None,
                user_verified: true,
                signed_at_ms: now + 2,
            },
            now + 2,
        )
        .unwrap();
    }

    // 5. Reopen store from disk (Guard restart): spent budgets, category pause, and hardware
    //    approval must all survive intact.
    {
        let st = Store::open(&db_path, None).unwrap();
        let leases = st.authority_leases().unwrap();
        assert_eq!(leases.len(), 2);

        let child = st.authority_lease("lease-child").unwrap().unwrap();
        assert_eq!(child.budgets[0].used, Value::Int("300".into()), "300 cents debit must survive restart");
        assert_eq!(child.budgets[1].used, Value::Int("1".into()), "1 effect debit must survive restart");

        // Trying to charge 300 more (300 + 300 = 600 > 500 cap) fails with budget_exhausted!
        let generation = st.generation().unwrap();
        let d2 = sample_decision("gd-2", now + 10);
        let over = st
            .admit(&Admission {
                outbox: vec![],
                decision: &d2,
                generation,
                approval: None,
                limits: vec![],
                intent: None,
                authority_lease: Some(refund_charge("lease-child", 300)),
                now_ms: now + 10,
            })
            .unwrap_err();
        assert!(
            matches!(over, AdmitError::LeaseRejected { budget_exhausted: true, .. }),
            "expected budget_exhausted, got {over:?}"
        );

        // Category revocation and hardware approval survived restart.
        let cats = st.category_revocations().unwrap();
        assert_eq!(cats.len(), 1);
        assert_eq!(cats[0].category, "money_movement");
        assert!(cats[0].revoked);
        assert!(st.has_hardware_approval("ap-hw-1").unwrap());
        assert!(!st.has_hardware_approval("ap-missing").unwrap());

        // Revoke child lease durably.
        let rev = st.revoke_authority_lease("lease-child", now + 20).unwrap().unwrap();
        assert_eq!(rev.revoked_ms, Some(now + 20));
    }

    // 6. Second restart: revoked lease stays revoked and cannot admit even a 1-cent charge.
    {
        let st = Store::open(&db_path, None).unwrap();
        let generation = st.generation().unwrap();
        let d3 = sample_decision("gd-3", now + 30);
        let err = st
            .admit(&Admission {
                outbox: vec![],
                decision: &d3,
                generation,
                approval: None,
                limits: vec![],
                intent: None,
                authority_lease: Some(refund_charge("lease-child", 1)),
                now_ms: now + 30,
            })
            .unwrap_err();
        assert!(
            matches!(err, AdmitError::LeaseRejected { budget_exhausted: false, .. }),
            "revoked lease must reject after restart, got {err:?}"
        );
    }
}

#[test]
fn concurrent_threads_sharing_one_store_cannot_double_spend_an_authority_lease() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("concurrent.db");
    let now = 5_000u64;

    {
        let st = Store::open(&db_path, None).unwrap();
        // Cap = 1000 cents, 10 effects; each thread asks for 300 cents -> at most 3 can succeed (900 <= 1000).
        let lease = sample_lease("lease-race", 1_000, 10, None);
        st.register_authority_lease(&lease, now).unwrap().unwrap();
    }

    let threads = 12usize;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);

    for idx in 0..threads {
        let p = db_path.clone();
        let b = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let st = Store::open(&p, None).unwrap();
            let generation = st.generation().unwrap();
            let dec = sample_decision(&format!("gd-race-{idx}"), now + idx as u64);
            b.wait();
            st.admit(&Admission {
                outbox: vec![],
                decision: &dec,
                generation,
                approval: None,
                limits: vec![],
                intent: None,
                authority_lease: Some(refund_charge("lease-race", 300)),
                now_ms: now + idx as u64,
            })
        }));
    }

    let mut admitted = 0usize;
    let mut exhausted = 0usize;
    for h in handles {
        match h.join().unwrap() {
            Ok(_) => admitted += 1,
            Err(AdmitError::LeaseRejected { budget_exhausted: true, .. }) => exhausted += 1,
            Err(other) => panic!("unexpected error in concurrent lease race: {other:?}"),
        }
    }

    assert_eq!(admitted, 3, "exactly 3 calls of 300 cents fit in a 1000-cent cap");
    assert_eq!(exhausted, threads - 3, "all remaining calls must deterministically saturate");

    let st = Store::open(&db_path, None).unwrap();
    let final_lease = st.authority_lease("lease-race").unwrap().unwrap();
    assert_eq!(final_lease.budgets[0].used, Value::Int("900".into()));
    assert_eq!(final_lease.budgets[1].used, Value::Int("3".into()));
}
