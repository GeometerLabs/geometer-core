//! Comprehensive unit and integration tests for Layer-0 hardware-inspired
//! authority primitives (ADR-0072).

use geo_contracts::*;
use geo_rules::primitives::*;
use std::collections::BTreeMap;

fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

fn digest(label: &str) -> Digest {
    Digest::of(label.as_bytes())
}

fn budget(dim: &str, cap: &str, used: &str) -> ResourceBudget {
    let val = |s: &str| if s.contains('.') { Value::Dec(s.into()) } else { Value::Int(s.into()) };
    ResourceBudget {
        dimension: dim.into(),
        cap: val(cap),
        used: val(used),
        unit: None,
    }
}

fn sample_lease(lease_id: &str, parent: Option<&str>, expires_ms: u64) -> AuthorityLease {
    AuthorityLease {
        id: id(lease_id),
        parent_lease: parent.map(id),
        charter_digest: digest("charter-v1"),
        tenant: id("acme"),
        subject: id("worker-1"),
        allowed_tools: vec![id("payments"), id("orders")],
        allowed_operations: vec!["refund".into(), "order.get".into()],
        allowed_categories: vec!["money_movement".into(), "read_only".into()],
        issued_ms: 1_000,
        expires_ms,
        max_staleness_ms: Some(30_000),
        budgets: vec![
            budget("currency_minor_units", "10000", "0"),
            budget("effect_count", "3", "0"),
            budget("llm_tokens", "50000", "0"),
        ],
        revoked_ms: None,
        note: None,
    }
}

#[test]
fn lease_attenuation_enforces_strict_narrowing_across_all_dimensions() {
    let parent = sample_lease("lease-parent", None, 10_000);

    // Valid strictly narrower child lease.
    let mut child = sample_lease("lease-child", Some("lease-parent"), 8_000);
    child.allowed_tools = vec![id("payments")];
    child.allowed_operations = vec!["refund".into()];
    child.allowed_categories = vec!["money_movement".into()];
    child.max_staleness_ms = Some(15_000);
    child.budgets = vec![
        budget("currency_minor_units", "4000", "0"),
        budget("effect_count", "2", "0"),
        budget("llm_tokens", "20000", "0"),
    ];
    assert!(check_attenuation(&parent, &child, 2_000).is_ok());

    // Widening expiry is refused.
    let mut bad_expiry = child.clone();
    bad_expiry.expires_ms = 12_000;
    assert!(check_attenuation(&parent, &bad_expiry, 2_000).is_err());

    // Widening tools is refused.
    let mut bad_tool = child.clone();
    bad_tool.allowed_tools.push(id("infra"));
    assert!(check_attenuation(&parent, &bad_tool, 2_000).is_err());

    // Widening freshness ceiling is refused.
    let mut bad_stale = child.clone();
    bad_stale.max_staleness_ms = Some(60_000);
    assert!(check_attenuation(&parent, &bad_stale, 2_000).is_err());

    // Dropping a parent budget dimension is refused.
    let mut dropped_budget = child.clone();
    dropped_budget.budgets.pop();
    assert!(check_attenuation(&parent, &dropped_budget, 2_000).is_err());

    // Exceeding remaining parent budget is refused.
    let mut over_budget = child.clone();
    over_budget.budgets[0].cap = Value::Int("10001".into());
    assert!(check_attenuation(&parent, &over_budget, 2_000).is_err());
}

#[test]
fn lease_vector_budgets_saturate_and_never_allow_overspend_or_clock_skew() {
    let lease = sample_lease("lease-1", None, 10_000);
    let mut charges = BTreeMap::new();
    charges.insert("currency_minor_units".into(), Value::Int("6000".into()));
    charges.insert("llm_tokens".into(), Value::Int("12000".into()));

    let req = LeaseRequest {
        tenant: &id("acme"),
        subject: &id("worker-1"),
        tool: &id("payments"),
        operation: "refund",
        categories: &["money_movement".into()],
        charges: &charges,
        observed_input_age_ms: Some(1_000),
    };

    // Clock rollback before issued_ms -> Kleene Unknown (never Allow).
    let skew = check_and_charge_lease(&lease, &req, 500);
    assert!(matches!(skew.verdict, PrimitiveVerdict::Unknown(_)));

    // First call succeeds and updates both currency and default effect_count=1.
    let r1 = check_and_charge_lease(&lease, &req, 2_000);
    assert!(r1.verdict.is_allow());
    let lease_after = r1.updated_lease.expect("updated lease");
    assert_eq!(lease_after.budgets[0].used, Value::Int("6000".into()));
    assert_eq!(lease_after.budgets[1].used, Value::Int("1".into()));

    // Second identical call would exceed currency cap (6000 + 6000 > 10000) -> Deny + budget_exhausted.
    let r2 = check_and_charge_lease(&lease_after, &req, 2_500);
    assert!(matches!(r2.verdict, PrimitiveVerdict::Deny(_)));
    assert!(r2.budget_exhausted);

    // Call after expiry -> Deny.
    let r3 = check_and_charge_lease(&lease_after, &req, 10_000);
    assert!(matches!(r3.verdict, PrimitiveVerdict::Deny(_)));
}

#[test]
fn freshness_watchdog_decays_stale_or_drifted_reads_to_unknown_or_deny() {
    let mut cache = VerifiedReadCache::with_capacity(4);
    let snap = digest("erp-snap-1");
    let mut fields = BTreeMap::new();
    fields.insert("amount".into(), Value::Dec("100.00".into()));
    cache.record(VerifiedRead {
        source: id("payments"),
        operation: "orders.get".into(),
        entity_key: "ord-42".into(),
        fields,
        snapshot_digest: Some(snap.clone()),
        observed_ms: 10_000,
        provenance: ProvenanceTier::SystemOfRecord,
    });

    let rule = FreshnessRule {
        id: id("fresh-order"),
        tool: id("payments"),
        operation: "refund".into(),
        source_operation: "orders.get".into(),
        key_field: "order_id".into(),
        max_staleness_ms: 5_000,
        require_snapshot_match: true,
        min_provenance: ProvenanceTier::SystemOfRecord,
    };

    let mut args = BTreeMap::new();
    args.insert("order_id".into(), Value::Str("ord-42".into()));

    // Within 5s and matching snapshot -> Allow.
    let ok = check_freshness(&rule, &id("payments"), "refund", &args, &cache, 14_000, Some(&snap));
    assert!(ok.verdict.is_allow());
    assert_eq!(ok.observed_age_ms, Some(4_000));

    // Past 5s -> decays to Kleene Unknown.
    let stale = check_freshness(&rule, &id("payments"), "refund", &args, &cache, 16_000, Some(&snap));
    assert!(matches!(stale.verdict, PrimitiveVerdict::Unknown(_)));

    // Snapshot drifted -> Deny.
    let drifted = check_freshness(
        &rule,
        &id("payments"),
        "refund",
        &args,
        &cache,
        12_000,
        Some(&digest("erp-snap-2")),
    );
    assert!(matches!(drifted.verdict, PrimitiveVerdict::Deny(_)));

    // Clock rollback -> Kleene Unknown.
    let rolled = check_freshness(&rule, &id("payments"), "refund", &args, &cache, 9_000, Some(&snap));
    assert!(matches!(rolled.verdict, PrimitiveVerdict::Unknown(_)));
}

#[test]
fn provenance_pinning_blocks_prompt_injected_arguments_and_allows_exact_numeric_subsets() {
    let mut cache = VerifiedReadCache::with_capacity(8);
    let mut fields = BTreeMap::new();
    fields.insert("customer_iban".into(), Value::Str("IBAN-REAL-999".into()));
    fields.insert("paid_amount".into(), Value::Dec("250.00".into()));
    cache.record(VerifiedRead {
        source: id("payments"),
        operation: "orders.get".into(),
        entity_key: "ord-7".into(),
        fields,
        snapshot_digest: None,
        observed_ms: 5_000,
        provenance: ProvenanceTier::SystemOfRecord,
    });

    let iban_rule = ProvenanceRule {
        id: id("pin-iban"),
        tool: id("payments"),
        operation: "refund".into(),
        field: "destination".into(),
        source_operation: "orders.get".into(),
        source_field: "customer_iban".into(),
        key_field: Some("order_id".into()),
        min_provenance: ProvenanceTier::SystemOfRecord,
        max_staleness_ms: Some(10_000),
        allow_numeric_le: false,
    };
    let amt_rule = ProvenanceRule {
        id: id("pin-amount"),
        tool: id("payments"),
        operation: "refund".into(),
        field: "amount".into(),
        source_operation: "orders.get".into(),
        source_field: "paid_amount".into(),
        key_field: Some("order_id".into()),
        min_provenance: ProvenanceTier::SystemOfRecord,
        max_staleness_ms: Some(10_000),
        allow_numeric_le: true,
    };

    // Prompt-injected attacker IBAN -> Deny.
    let mut injected = BTreeMap::new();
    injected.insert("order_id".into(), Value::Str("ord-7".into()));
    injected.insert("destination".into(), Value::Str("IBAN-ATTACKER-000".into()));
    injected.insert("amount".into(), Value::Dec("100.00".into()));
    let c_bad = check_argument_provenance(&iban_rule, &id("payments"), "refund", &injected, &cache, 6_000);
    assert!(matches!(c_bad.verdict, PrimitiveVerdict::Deny(_)));

    // Legitimate IBAN + partial refund (100.00 <= 250.00) -> Allow.
    injected.insert("destination".into(), Value::Str("IBAN-REAL-999".into()));
    assert!(check_argument_provenance(&iban_rule, &id("payments"), "refund", &injected, &cache, 6_000).verdict.is_allow());
    assert!(check_argument_provenance(&amt_rule, &id("payments"), "refund", &injected, &cache, 6_000).verdict.is_allow());

    // Over-refund (300.00 > 250.00) -> Deny.
    injected.insert("amount".into(), Value::Dec("300.00".into()));
    assert!(matches!(
        check_argument_provenance(&amt_rule, &id("payments"), "refund", &injected, &cache, 6_000).verdict,
        PrimitiveVerdict::Deny(_)
    ));
}

#[test]
fn sequence_monitor_enforces_prior_and_forbidden_after_with_honest_ring_truncation() {
    let mut mon = SequenceMonitor::with_capacity(2);
    let rule_apply = SequenceRule {
        id: id("plan-before-apply"),
        tool: id("infra"),
        operation: "apply".into(),
        required_prior: vec!["plan".into()],
        forbidden_after: vec!["web.fetch".into()],
        window_ms: Some(60_000),
        match_key_field: Some("plan_id".into()),
    };

    let mut args = BTreeMap::new();
    args.insert("plan_id".into(), Value::Str("p-1".into()));

    // Without prior plan -> Deny.
    assert!(matches!(
        mon.check(&rule_apply, &id("infra"), "apply", &args, 1_000).verdict,
        PrimitiveVerdict::Deny(_)
    ));

    // Record plan for p-1 -> Allow.
    mon.record(CallEvent {
        tool: id("infra"),
        operation: "plan".into(),
        match_key: Some("p-1".into()),
        at_ms: 1_000,
    });
    assert!(mon.check(&rule_apply, &id("infra"), "apply", &args, 5_000).verdict.is_allow());

    // Record untrusted web.fetch -> Deny (taint lockout).
    mon.record(CallEvent {
        tool: id("infra"),
        operation: "web.fetch".into(),
        match_key: Some("p-1".into()),
        at_ms: 6_000,
    });
    assert!(matches!(
        mon.check(&rule_apply, &id("infra"), "apply", &args, 7_000).verdict,
        PrimitiveVerdict::Deny(_)
    ));

    // Evicting earlier events inside the window makes forbidden_after check honestly Unknown.
    let mut tiny = SequenceMonitor::with_capacity(1);
    tiny.record(CallEvent {
        tool: id("infra"),
        operation: "noop".into(),
        match_key: Some("p-1".into()),
        at_ms: 1_000,
    });
    tiny.record(CallEvent {
        tool: id("infra"),
        operation: "plan".into(),
        match_key: Some("p-1".into()),
        at_ms: 2_000,
    });
    assert!(tiny.is_truncated());
    assert!(matches!(
        tiny.check(&rule_apply, &id("infra"), "apply", &args, 5_000).verdict,
        PrimitiveVerdict::Unknown(_)
    ));
}

#[test]
fn authority_kernel_composes_simplex_fallback_category_breaker_and_three_stage_receipt() {
    let mut policy = KernelPolicy::new(digest("charter-payments-v1"));
    policy.categories.insert("money_movement".into(), vec!["refund".into()]);
    policy.categories.insert("read_only".into(), vec!["orders.get".into()]);
    policy.freshness_rules.push(FreshnessRule {
        id: id("f1"),
        tool: id("payments"),
        operation: "refund".into(),
        source_operation: "orders.get".into(),
        key_field: "order_id".into(),
        max_staleness_ms: 10_000,
        require_snapshot_match: false,
        min_provenance: ProvenanceTier::SystemOfRecord,
    });
    policy.simplex_fallbacks.push(SimplexFallback {
        operation: "refund".into(),
        mode: FallbackMode::ReconcileLookup,
        target: "payments.orders.reconcile_status".into(),
        triggers: vec![FallbackTrigger::StaleContext, FallbackTrigger::CategoryRevoked],
        description: Some("Re-read order status deterministically instead of writing on stale state".into()),
    });

    let mut kernel = AuthorityKernel::new(policy);
    let mut read_fields = BTreeMap::new();
    read_fields.insert("paid_amount".into(), Value::Int("5000".into()));
    kernel.record_verified_read(VerifiedRead {
        source: id("payments"),
        operation: "orders.get".into(),
        entity_key: "ord-1".into(),
        fields: read_fields,
        snapshot_digest: Some(digest("snap-1")),
        observed_ms: 1_000,
        provenance: ProvenanceTier::SystemOfRecord,
    });

    let mut args = BTreeMap::new();
    args.insert("order_id".into(), Value::Str("ord-1".into()));
    let charges = BTreeMap::new();

    // 1. Fresh read -> Allow + StageReceipt starts as "unconfirmed", then reconciles to "confirmed".
    let d1 = kernel.evaluate_call(&CallInput {
        tenant: &id("acme"),
        subject: &id("agent-1"),
        tool: &id("payments"),
        operation: "refund",
        args: &args,
        lease_id: None,
        charges: &charges,
        expected_snapshot: None,
        hardware_approval_verified: true,
        now_ms: 5_000,
    });
    assert_eq!(d1.verdict, KernelVerdict::Allow);
    assert!(d1.stage_receipt.freshness_ok);
    assert!(d1.stage_receipt.hardware_approval_verified);
    assert_eq!(d1.stage_receipt.confirmed_effect_status, "unconfirmed");
    let rec = reconcile_stage_receipt(&d1.stage_receipt, "confirmed", Some(digest("stripe-ref-1"))).unwrap();
    assert_eq!(rec.confirmed_effect_status, "confirmed");

    // 2. Stale read (age 20s > 10s) -> routes to SimplexFallback (`reconcile_lookup`)!
    let d2 = kernel.evaluate_call(&CallInput {
        tenant: &id("acme"),
        subject: &id("agent-1"),
        tool: &id("payments"),
        operation: "refund",
        args: &args,
        lease_id: None,
        charges: &charges,
        expected_snapshot: None,
        hardware_approval_verified: false,
        now_ms: 21_000,
    });
    assert_eq!(d2.verdict, KernelVerdict::SimplexFallback);
    assert_eq!(d2.trigger, Some(FallbackTrigger::StaleContext));
    assert_eq!(
        d2.stage_receipt.fallback_target.as_deref(),
        Some("payments.orders.reconcile_status")
    );
    assert_eq!(d2.stage_receipt.confirmed_effect_status, "not_dispatched");
    // A non-allowed decision can never be marked confirmed.
    assert!(reconcile_stage_receipt(&d2.stage_receipt, "confirmed", Some(digest("fake"))).is_err());

    // 3. Category circuit breaker revokes money_movement while read_only still passes!
    kernel.apply_category_revocation(CategoryRevocation {
        category: "money_movement".into(),
        revoked: true,
        reason: "incident investigation".into(),
        by: id("oncall"),
        at_ms: 22_000,
        operations: vec!["refund".into()],
    });
    let d3 = kernel.evaluate_call(&CallInput {
        tenant: &id("acme"),
        subject: &id("agent-1"),
        tool: &id("payments"),
        operation: "orders.get",
        args: &args,
        lease_id: None,
        charges: &charges,
        expected_snapshot: None,
        hardware_approval_verified: false,
        now_ms: 22_500,
    });
    assert_eq!(d3.verdict, KernelVerdict::Allow);
}

#[test]
fn webauthn_structural_validation_checks_challenge_rpid_and_uv_bits() {
    let challenge = approval_challenge_digest(
        &id("acme"),
        &digest("policy-1"),
        &digest("call-1"),
        Some(&id("lease-1")),
        &id("ap-1"),
        999_000,
    );
    let raw_challenge = decode_digest_hex(&challenge).unwrap();
    let b64_challenge = base64url_no_pad(&raw_challenge);

    let rp_id = "guard.example.com";
    let rp_hash = decode_digest_hex(&Digest::of(rp_id.as_bytes())).unwrap();
    let mut auth_data = Vec::new();
    auth_data.extend_from_slice(&rp_hash);
    auth_data.push(0x05); // UP (0x01) | UV (0x04)
    auth_data.extend_from_slice(&1u32.to_be_bytes());

    let client_data = format!(
        r#"{{"type":"webauthn.get","challenge":"{b64_challenge}","origin":"https://guard.example.com"}}"#
    )
    .into_bytes();

    let pubkey = [7u8; 32];
    let key_id = Id::new(format!(
        "key:{}",
        Digest::of(&pubkey).as_str().strip_prefix("sha256:").unwrap()
    ))
    .unwrap();

    let assertion = HardwareApprovalAssertion {
        suite: HardwareAuthSuite::WebauthnEd25519,
        key_id,
        public_key: Bytes(pubkey.to_vec()),
        challenge_digest: challenge.clone(),
        authenticator_data: Some(Bytes(auth_data.clone())),
        client_data_json: Some(Bytes(client_data.clone())),
        signature: Bytes(vec![9u8; 64]),
        rp_id: Some(rp_id.into()),
        user_verified: true,
        signed_at_ms: 50_000,
    };

    let msg = validate_assertion_structure(&assertion, &challenge, Some(rp_id), true).unwrap();
    assert_eq!(msg.len(), auth_data.len() + 32);

    // Wrong RP ID must fail.
    assert!(validate_assertion_structure(&assertion, &challenge, Some("evil.example.com"), true).is_err());

    // Wrong challenge must fail.
    let other_challenge = digest("different-call");
    assert!(validate_assertion_structure(&assertion, &other_challenge, Some(rp_id), true).is_err());
}

#[test]
fn canonical_json_kernel_boundary_evaluates_deterministically() {
    let charter_digest = digest("charter-json-test");
    let input = format!(
        r#"{{
            "charter_or_policy_digest": "{}",
            "categories": {{"money_movement": ["refund"]}},
            "category_revocations": [{{
                "at_ms": "1000",
                "by": "admin",
                "category": "money_movement",
                "operations": ["refund"],
                "reason": "freeze",
                "revoked": true
            }}],
            "calls": [{{
                "tenant": "acme",
                "subject": "bot-1",
                "tool": "payments",
                "operation": "refund",
                "args": {{"amount": 100}},
                "now_ms": "2000"
            }}]
        }}"#,
        charter_digest
    );
    let out1 = eval_canonical_json(input.as_bytes()).unwrap();
    let out2 = eval_canonical_json(input.as_bytes()).unwrap();
    assert_eq!(out1, out2);
    let text = String::from_utf8(out1).unwrap();
    assert!(text.contains(r#""verdict":"deny""#));
    assert!(text.contains(r#""trigger":"category_revoked""#));
}
