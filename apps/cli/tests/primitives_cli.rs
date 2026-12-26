//! End-to-end CLI tests for `geo lease` and `geo kernel eval` (ADR-0072).

use geo_contracts::{
    AuthorityLease, Canon, Digest, FallbackMode, FallbackTrigger, FreshnessRule, Id, ProvenanceTier,
    ResourceBudget, SimplexFallback, Value, VerifiedRead,
};
use std::collections::BTreeMap;
use std::fs;
use std::process::Command;

fn geo_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_geo"))
}

fn sample_parent_lease() -> AuthorityLease {
    AuthorityLease {
        id: Id::new("lease-parent").unwrap(),
        parent_lease: None,
        charter_digest: Digest::of(b"charter-v1"),
        tenant: Id::new("acme").unwrap(),
        subject: Id::new("orchestrator").unwrap(),
        allowed_tools: vec![Id::new("billing").unwrap(), Id::new("crm").unwrap()],
        allowed_operations: vec!["refund".into(), "order_get".into()],
        allowed_categories: vec!["money_movement".into(), "reads".into()],
        issued_ms: 1_000,
        expires_ms: 10_000,
        max_staleness_ms: Some(5_000),
        budgets: vec![
            ResourceBudget {
                dimension: "currency_minor_units".into(),
                cap: Value::Int("10000".into()),
                used: Value::Int("2000".into()),
                unit: Some("USD_cents".into()),
            },
            ResourceBudget {
                dimension: "effect_count".into(),
                cap: Value::Int("5".into()),
                used: Value::Int("1".into()),
                unit: None,
            },
        ],
        revoked_ms: None,
        note: Some("root orchestrator lease".into()),
    }
}

#[test]
fn geo_lease_validate_and_attenuate_enforce_strict_narrowing() {
    let dir = tempfile::tempdir().unwrap();
    let parent = sample_parent_lease();
    let parent_path = dir.path().join("parent.json");
    fs::write(&parent_path, parent.encode()).unwrap();

    // 1. Valid parent lease passes `geo lease validate --json`.
    let out = geo_bin()
        .args(["lease", "validate", parent_path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["valid"], true);
    assert_eq!(body["lease_id"], "lease-parent");
    assert!(body["digest"].as_str().unwrap().starts_with("sha256:"));

    // 2. Strictly narrowed child lease passes `geo lease attenuate`.
    let mut good_child = parent.clone();
    good_child.id = Id::new("lease-child-ok").unwrap();
    good_child.parent_lease = Some(parent.id.clone());
    good_child.subject = Id::new("worker-1").unwrap();
    good_child.allowed_tools = vec![Id::new("billing").unwrap()];
    good_child.allowed_operations = vec!["refund".into()];
    good_child.allowed_categories = vec!["money_movement".into()];
    good_child.issued_ms = 2_000;
    good_child.expires_ms = 8_000;
    good_child.max_staleness_ms = Some(3_000);
    good_child.budgets = vec![
        ResourceBudget {
            dimension: "currency_minor_units".into(),
            cap: Value::Int("5000".into()), // <= remaining parent headroom (8000)
            used: Value::Int("0".into()),
            unit: Some("USD_cents".into()),
        },
        ResourceBudget {
            dimension: "effect_count".into(),
            cap: Value::Int("2".into()), // <= remaining parent headroom (4)
            used: Value::Int("0".into()),
            unit: None,
        },
    ];
    let good_child_path = dir.path().join("child-ok.json");
    fs::write(&good_child_path, good_child.encode()).unwrap();

    let out = geo_bin()
        .args([
            "lease",
            "attenuate",
            parent_path.to_str().unwrap(),
            good_child_path.to_str().unwrap(),
            "--now-ms",
            "2500",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["valid"], true);

    // 3. Widened child lease (exceeds remaining budget headroom) fails with exit 1.
    let mut wide_child = good_child.clone();
    wide_child.id = Id::new("lease-child-wide").unwrap();
    wide_child.budgets[0].cap = Value::Int("9000".into()); // > 8000 remaining
    let wide_child_path = dir.path().join("child-wide.json");
    fs::write(&wide_child_path, wide_child.encode()).unwrap();

    let out = geo_bin()
        .args([
            "lease",
            "attenuate",
            parent_path.to_str().unwrap(),
            wide_child_path.to_str().unwrap(),
            "--now-ms",
            "2500",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("ATTENUATION REJECTED"),
        "stderr was: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn geo_kernel_eval_matches_canonical_json_and_exit_policy() {
    let dir = tempfile::tempdir().unwrap();
    let digest = Digest::of(b"charter-kernel-cli-test");
    let freshness_rule = FreshnessRule {
        id: Id::new("fresh-order-read").unwrap(),
        tool: Id::new("billing").unwrap(),
        operation: "refund".into(),
        source_operation: "order_get".into(),
        key_field: "order_id".into(),
        max_staleness_ms: 1_000,
        require_snapshot_match: false,
        min_provenance: ProvenanceTier::SystemOfRecord,
    };
    let fallback = SimplexFallback {
        operation: "refund".into(),
        mode: FallbackMode::ReconcileLookup,
        target: "billing.order_get".into(),
        triggers: vec![FallbackTrigger::StaleContext],
        description: Some("Re-read fresh order snapshot before retrying".into()),
    };
    let mut fields = BTreeMap::new();
    fields.insert("amount".into(), Value::Int("2500".into()));
    let verified_read = VerifiedRead {
        source: Id::new("billing").unwrap(),
        operation: "order_get".into(),
        entity_key: "ord-42".into(),
        fields,
        snapshot_digest: None,
        observed_ms: 5_000,
        provenance: ProvenanceTier::SystemOfRecord,
    };

    // Case A: fresh call -> Allow (exit 0)
    let allow_input = serde_json::json!({
        "charter_or_policy_digest": digest.as_str(),
        "freshness_rules": [serde_json::from_slice::<serde_json::Value>(&freshness_rule.encode()).unwrap()],
        "simplex_fallbacks": [serde_json::from_slice::<serde_json::Value>(&fallback.encode()).unwrap()],
        "verified_reads": [serde_json::from_slice::<serde_json::Value>(&verified_read.encode()).unwrap()],
        "calls": [{
            "tenant": "acme",
            "subject": "agent-1",
            "tool": "billing",
            "operation": "refund",
            "args": { "order_id": "ord-42", "amount": 2500 },
            "now_ms": "5500"
        }]
    });
    let allow_path = dir.path().join("allow.json");
    fs::write(&allow_path, serde_json::to_vec(&allow_input).unwrap()).unwrap();

    let out = geo_bin()
        .args(["kernel", "eval", allow_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("call[0]: allow"), "stdout: {stdout}");
    assert!(stdout.contains("summary: total=1 allow=1 deny=0 hold=0 simplex_fallback=0 unknown=0"));

    // Case B: stale call -> SimplexFallback (exit 1), and --json is byte-identical to Layer-0
    let mut stale_input = allow_input.clone();
    stale_input["calls"][0]["now_ms"] = serde_json::json!("9000"); // age 4000ms > 1000ms
    let stale_bytes = serde_json::to_vec(&stale_input).unwrap();
    let stale_path = dir.path().join("stale.json");
    fs::write(&stale_path, &stale_bytes).unwrap();

    let out = geo_bin()
        .args(["kernel", "eval", stale_path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let expected = geo_rules::primitives::eval_canonical_json(&stale_bytes).unwrap();
    assert_eq!(out.stdout.trim_ascii_end(), expected.as_slice());

    // Case C: stale call WITHOUT a configured SimplexFallback -> Unknown (exit 2: unknown never passes)
    let mut unknown_input = stale_input.clone();
    unknown_input["simplex_fallbacks"] = serde_json::json!([]);
    let unknown_path = dir.path().join("unknown.json");
    fs::write(&unknown_path, serde_json::to_vec(&unknown_input).unwrap()).unwrap();

    let out = geo_bin()
        .args(["kernel", "eval", unknown_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("call[0]: unknown"), "stdout: {stdout}");
    assert!(stdout.contains("unknown=1"));
}
