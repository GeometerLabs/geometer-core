//! Cross-specification conformance tests for `geo-charter`.
//!
//! Verifies that:
//! 1. All four published `geometer-spec/examples/*.geometer.yaml` Charters pass
//!    validation in both YAML and JSON form and match the exact canonical
//!    SHA-256 digests computed by `geometer-sdk/go/geocharter`.
//! 2. A minimal valid G1 Charter (`modules: {}`, `require_human: []`,
//!    `target_level: "G1"`) validates cleanly in YAML and JSON and satisfies its
//!    target level without proof.
//! 3. All normative negative conformance cases (unknown top-level and nested
//!    fields, wrong spec version, empty exclusions, `blind_retry`, duplicate
//!    `required_faults`, G4 signing disabled / missing suite, invalid `id`
//!    grammar, blank `owner.contact`, and schema boundary violations) fail
//!    strictly in both library parsing/validation and CLI exit code 1.
//! 4. End-to-end `geo-charter bench` and `geo-charter review-export` CLI
//!    subcommands produce verifiable artifacts.

use geo_charter::{
    AssuranceLevel, CharterError, WithdrawalReceipt, evaluate_level, load_charter_file,
    parse_charter_json, parse_charter_yaml, render_review_html, validate_charter,
    verify_custody_chain, verify_review_bundle,
};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// Fixture path relative to `crates/geo-charter`, expected Charter ID, target
/// level, and canonical SHA-256 digest cross-checked against `geometer-sdk/go/geocharter`.
const OFFICIAL_EXAMPLES: &[(&str, &str, AssuranceLevel, &str)] = &[
    (
        "tests/fixtures/commerce-margin-guard.geometer.yaml",
        "commerce.margin-guard",
        AssuranceLevel::G3Guarded,
        "sha256:c020044052b8a63b82ac058e73970e5c1f764ed7cd4bcc9e8e29f5bd3e42b903",
    ),
    (
        "tests/fixtures/markets-order-guard.geometer.yaml",
        "markets.order-guard",
        AssuranceLevel::G4Reconciled,
        "sha256:b4f60ea6ad3aceda5b2504813b182cdb844aaee77b6a9527975bce7ada0dacb7",
    ),
    (
        "tests/fixtures/payments-refund.geometer.yaml",
        "payments.refund-agent",
        AssuranceLevel::G4Reconciled,
        "sha256:abc36967f0aa250d8948e2a21a9b863bf9f412c955cd11edac44fa4dc932a9a7",
    ),
    (
        "tests/fixtures/secops-alert-triage.geometer.yaml",
        "secops.alert-triage",
        AssuranceLevel::G3Guarded,
        "sha256:85a9bc32a08806414a054b138936670d8ee78b1ca4d2b462d34d991ab6c5658d",
    ),
];

/// Minimal valid `geometer.charter/1` targeting G1 with empty `modules: {}`
/// and empty `require_human: []`.
const MINIMAL_G1_YAML: &str = r#"
spec: geometer.charter/1
id: ops.minimal-g1
version: 0.1.0
title: Minimal G1 Ticket Tagger
owner:
  role: Operations Lead
  approval_system: GitHub CODEOWNERS
  contact: ops@example.com
action:
  name: tickets.tag
  target: https://tickets.internal/v1/tags
  system_of_record: ticket_audit_log
  description: Apply a non-destructive routing tag to incoming support tickets.
autonomy:
  allow:
    - Apply routing tags from the approved taxonomy to open tickets.
  require_human: []
  forbid:
    - Closing, deleting, or reassigning tickets outside the taxonomy.
  on_unknown_outcome: deny
modules: {}
tests:
  required_faults:
    - timeout_after_effect
  runner:
    kind: custom
    command: ./scripts/test-tagger.sh
coverage:
  covered_paths:
    - POST /v1/tags requests routed through ticket-gateway
  exclusions:
    - Manual edits performed directly inside the ticketing admin UI
target_level: G1
"#;

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn refund_charter_json_value() -> Value {
    let charter = load_charter_file(&fixture_path(OFFICIAL_EXAMPLES[2].0)).unwrap();
    serde_json::to_value(&charter).unwrap()
}

fn unique_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "geo-charter-conformance-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn all_four_official_spec_examples_validate_in_yaml_and_json_with_go_sdk_digests() {
    for &(rel, expected_id, expected_target, expected_digest) in OFFICIAL_EXAMPLES {
        let path = fixture_path(rel);
        let charter_from_file =
            load_charter_file(&path).unwrap_or_else(|e| panic!("failed to load {rel}: {e}"));
        assert_eq!(charter_from_file.id, expected_id);
        assert_eq!(charter_from_file.target_level, expected_target);
        assert_eq!(
            charter_from_file.digest(),
            expected_digest,
            "YAML digest for {rel} must match geometer-sdk/go/geocharter byte-for-byte"
        );

        // Convert to pretty JSON and re-parse strictly through parse_charter_json.
        let json = serde_json::to_string_pretty(&charter_from_file).unwrap();
        let charter_from_json = parse_charter_json(&json)
            .unwrap_or_else(|e| panic!("failed to re-parse JSON for {rel}: {e}"));
        assert_eq!(charter_from_json, charter_from_file);
        assert_eq!(charter_from_json.digest(), expected_digest);

        // Parse canonical JSON bytes back through parse_charter_json.
        let canon_str = String::from_utf8(charter_from_file.canonical_json_bytes()).unwrap();
        let charter_from_canon = parse_charter_json(&canon_str).unwrap();
        assert_eq!(charter_from_canon.digest(), expected_digest);

        // Evaluate G1 without proof and render HTML executive review.
        let eval = evaluate_level(&charter_from_file, None).unwrap();
        assert_eq!(eval.achieved, AssuranceLevel::G1Declared);
        assert_eq!(eval.target_level, expected_target);
        assert_eq!(
            eval.missing_faults.len(),
            charter_from_file.tests.required_faults.len()
        );
        assert_eq!(eval.exclusions, charter_from_file.coverage.exclusions);

        let html = render_review_html(&charter_from_file, None).unwrap();
        assert!(html.contains(expected_digest));
        assert!(html.contains(&charter_from_file.action.system_of_record));
    }
}

#[test]
fn minimal_valid_g1_charter_passes_yaml_json_and_meets_target() {
    let charter = parse_charter_yaml(MINIMAL_G1_YAML).expect("minimal G1 YAML must validate");
    assert_eq!(charter.id, "ops.minimal-g1");
    assert_eq!(charter.target_level, AssuranceLevel::G1Declared);
    assert!(charter.autonomy.require_human.is_empty());
    assert!(charter.modules.memory.is_none());
    assert!(charter.modules.privacy.is_none());
    assert!(charter.modules.signing.is_none());

    // Round-trip via JSON and canonical JSON bytes with identical digest.
    let json = serde_json::to_string_pretty(&charter).unwrap();
    let reparsed = parse_charter_json(&json).expect("minimal G1 JSON must validate");
    assert_eq!(reparsed, charter);
    assert_eq!(reparsed.digest(), charter.digest());

    let canon = String::from_utf8(charter.canonical_json_bytes()).unwrap();
    assert!(canon.contains(r#""modules":{}"#));
    assert!(canon.contains(r#""require_human":[]"#));
    assert_eq!(parse_charter_json(&canon).unwrap().digest(), charter.digest());

    // Without proof, a valid G1 charter achieves G1 and meets its G1 target.
    let eval = evaluate_level(&charter, None).unwrap();
    assert_eq!(eval.achieved, AssuranceLevel::G1Declared);
    assert!(eval.meets_target);
    assert_eq!(eval.missing_faults, vec!["timeout_after_effect".to_string()]);

    let html = render_review_html(&charter, None).unwrap();
    assert!(html.contains("No action waits for a person."));
    assert!(html.contains("Not configured"));
    assert!(html.contains(&charter.digest()));
}

#[test]
fn negative_conformance_rejects_unknown_top_level_and_nested_fields() {
    // 1. Unknown top-level field
    let mut top = refund_charter_json_value();
    top.as_object_mut()
        .unwrap()
        .insert("extra_top_level".to_string(), Value::Bool(true));
    let err = parse_charter_json(&top.to_string()).unwrap_err();
    assert!(err.is_validation_failure());

    // 2. Unknown nested field under every nested object section
    let nested_paths: &[&[&str]] = &[
        &["owner"],
        &["action"],
        &["autonomy"],
        &["modules"],
        &["modules", "memory"],
        &["modules", "privacy"],
        &["modules", "signing"],
        &["tests"],
        &["tests", "runner"],
        &["coverage"],
    ];

    for path in nested_paths {
        let mut doc = refund_charter_json_value();
        let mut cursor = &mut doc;
        for segment in *path {
            cursor = cursor.get_mut(*segment).expect("nested section exists");
        }
        cursor
            .as_object_mut()
            .unwrap()
            .insert("unknown_nested_field".to_string(), Value::String("bad".into()));
        let err = parse_charter_json(&doc.to_string()).unwrap_err();
        assert!(
            err.is_validation_failure(),
            "expected unknown field under {path:?} to be rejected"
        );

        // Also check YAML decoding rejects the same nested unknown field.
        let yaml = serde_yaml_ng::to_string(&doc).unwrap();
        let yaml_err = parse_charter_yaml(&yaml).unwrap_err();
        assert!(
            yaml_err.is_validation_failure(),
            "expected YAML unknown field under {path:?} to be rejected"
        );
    }
}

#[test]
fn negative_conformance_rejects_spec_version_blind_retry_and_honesty_violations() {
    // 1. Wrong spec version
    for bad_spec in ["geometer.charter/2", "geometer.charter/0", "geo/1", ""] {
        let mut doc = refund_charter_json_value();
        doc["spec"] = Value::String(bad_spec.to_string());
        let err = parse_charter_json(&doc.to_string()).unwrap_err();
        assert!(err.is_validation_failure(), "spec '{bad_spec}' must fail");
    }

    // 2. Empty exclusions and blank exclusion entry
    {
        let mut doc = refund_charter_json_value();
        doc["coverage"]["exclusions"] = Value::Array(vec![]);
        let charter = geo_charter::parse_charter_json_unchecked(&doc.to_string()).unwrap();
        let err = validate_charter(&charter).unwrap_err();
        assert!(err.errors().contains(&CharterError::NoExclusions));
    }
    {
        let mut doc = refund_charter_json_value();
        doc["coverage"]["exclusions"] = Value::Array(vec![Value::String("   ".to_string())]);
        let charter = geo_charter::parse_charter_json_unchecked(&doc.to_string()).unwrap();
        let err = validate_charter(&charter).unwrap_err();
        assert!(err.errors().contains(&CharterError::BlankExclusion { index: 0 }));
    }

    // 3. blind_retry rejected in JSON and YAML
    {
        let mut doc = refund_charter_json_value();
        doc["autonomy"]["on_unknown_outcome"] = Value::String("blind_retry".to_string());
        let err = parse_charter_json(&doc.to_string()).unwrap_err();
        assert!(err.is_validation_failure());

        let yaml = serde_yaml_ng::to_string(&doc).unwrap();
        let yaml_err = parse_charter_yaml(&yaml).unwrap_err();
        assert!(yaml_err.is_validation_failure());
    }

    // 4. Duplicate required_faults rejected
    {
        let mut doc = refund_charter_json_value();
        doc["tests"]["required_faults"]
            .as_array_mut()
            .unwrap()
            .push(Value::String("crash_restart".to_string()));
        let charter = geo_charter::parse_charter_json_unchecked(&doc.to_string()).unwrap();
        let err = validate_charter(&charter).unwrap_err();
        assert!(
            err.errors()
                .contains(&CharterError::DuplicateRequiredFault {
                    fault: "crash_restart".to_string()
                })
        );
    }

    // 5. G4 signing disabled (enabled: false) AND G4 signing omitted (None)
    {
        let mut doc = refund_charter_json_value();
        doc["modules"]["signing"]["enabled"] = Value::Bool(false);
        let charter = geo_charter::parse_charter_json_unchecked(&doc.to_string()).unwrap();
        let err = validate_charter(&charter).unwrap_err();
        assert!(err.errors().contains(&CharterError::G4RequiresSigningEnabled));
    }
    {
        let mut doc = refund_charter_json_value();
        doc["modules"].as_object_mut().unwrap().remove("signing");
        let charter = geo_charter::parse_charter_json_unchecked(&doc.to_string()).unwrap();
        let err = validate_charter(&charter).unwrap_err();
        assert!(err.errors().contains(&CharterError::G4RequiresSigningEnabled));
    }

    // 6. G4 missing signing suite (omitted or blank)
    {
        let mut doc = refund_charter_json_value();
        doc["modules"]["signing"]
            .as_object_mut()
            .unwrap()
            .remove("suite");
        let charter = geo_charter::parse_charter_json_unchecked(&doc.to_string()).unwrap();
        let err = validate_charter(&charter).unwrap_err();
        assert!(err.errors().contains(&CharterError::G4RequiresSigningSuite));
    }
    {
        let mut doc = refund_charter_json_value();
        doc["modules"]["signing"]["suite"] = Value::String("".to_string());
        let charter = geo_charter::parse_charter_json_unchecked(&doc.to_string()).unwrap();
        let err = validate_charter(&charter).unwrap_err();
        assert!(err.errors().contains(&CharterError::G4RequiresSigningSuite));
    }

    // 7. Invalid id grammar
    let too_long_id = "a".repeat(201);
    for bad_id in [
        "",
        "-leading-hyphen",
        ".leading-dot",
        "has space",
        "bad$symbol",
        too_long_id.as_str(),
    ] {
        let mut doc = refund_charter_json_value();
        doc["id"] = Value::String(bad_id.to_string());
        let charter = geo_charter::parse_charter_json_unchecked(&doc.to_string()).unwrap();
        let err = validate_charter(&charter).unwrap_err();
        assert!(
            err.errors()
                .iter()
                .any(|e| matches!(e, CharterError::InvalidId { .. })),
            "id '{bad_id}' must fail geo/2 id grammar check"
        );
    }

    // 8. Blank owner.contact (empty and whitespace-only)
    for bad_contact in ["", "   ", "\t\n"] {
        let mut doc = refund_charter_json_value();
        doc["owner"]["contact"] = Value::String(bad_contact.to_string());
        let charter = geo_charter::parse_charter_json_unchecked(&doc.to_string()).unwrap();
        let err = validate_charter(&charter).unwrap_err();
        assert!(
            err.errors()
                .contains(&CharterError::MissingOwnerField { field: "contact" }),
            "contact '{bad_contact:?}' must fail validation"
        );
    }
}

#[test]
fn cli_validates_all_four_examples_in_yaml_and_json_and_rejects_violations() {
    let bin = env!("CARGO_BIN_EXE_geo-charter");
    let temp = unique_temp_dir("cli");

    for &(rel, expected_id, _, expected_digest) in OFFICIAL_EXAMPLES {
        let yaml_path = fixture_path(rel);
        let out = Command::new(bin)
            .args(["validate", yaml_path.to_str().unwrap()])
            .output()
            .expect("spawn geo-charter");
        assert!(
            out.status.success(),
            "YAML validate failed for {rel}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains(expected_id));
        assert!(stdout.contains(expected_digest));

        // Write JSON version and validate via CLI too.
        let charter = load_charter_file(&yaml_path).unwrap();
        let json_path = temp.join(format!("{expected_id}.json"));
        fs::write(&json_path, serde_json::to_string_pretty(&charter).unwrap()).unwrap();

        let out_json = Command::new(bin)
            .args(["validate", json_path.to_str().unwrap()])
            .output()
            .expect("spawn geo-charter");
        assert!(
            out_json.status.success(),
            "JSON validate failed for {expected_id}: {}",
            String::from_utf8_lossy(&out_json.stderr)
        );
        assert!(String::from_utf8_lossy(&out_json.stdout).contains(expected_digest));

        // Check `check-level --json` and `report --out`.
        let out_level = Command::new(bin)
            .args(["check-level", yaml_path.to_str().unwrap(), "--json"])
            .output()
            .expect("spawn geo-charter check-level");
        assert!(out_level.status.success());
        let level_json: Value =
            serde_json::from_slice(&out_level.stdout).expect("valid JSON output");
        assert_eq!(level_json["achieved"], "G1");
        assert_eq!(level_json["charter_digest"], expected_digest);

        let html_path = temp.join(format!("{expected_id}.html"));
        let out_report = Command::new(bin)
            .args([
                "report",
                yaml_path.to_str().unwrap(),
                "--out",
                html_path.to_str().unwrap(),
            ])
            .output()
            .expect("spawn geo-charter report");
        assert!(out_report.status.success());
        let html = fs::read_to_string(&html_path).unwrap();
        assert!(html.contains(expected_digest));
    }

    // Minimal valid G1 charter validates via CLI with exit code 0.
    let minimal_g1_path = temp.join("minimal-g1.geometer.yaml");
    fs::write(&minimal_g1_path, MINIMAL_G1_YAML).unwrap();
    let res_g1 = Command::new(bin)
        .args(["validate", minimal_g1_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        res_g1.status.success(),
        "minimal G1 CLI validate failed: {}",
        String::from_utf8_lossy(&res_g1.stderr)
    );

    // Negative CLI cases MUST exit with code 1 (validation failure).
    let base_yaml = fs::read_to_string(fixture_path(OFFICIAL_EXAMPLES[2].0)).unwrap();

    // 1. Unknown top-level key rejected (additionalProperties: false).
    let bad_unknown = temp.join("bad-unknown.yaml");
    fs::write(&bad_unknown, format!("{base_yaml}\ntypo_policy: true\n")).unwrap();
    let res = Command::new(bin)
        .args(["validate", bad_unknown.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(res.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&res.stderr).contains("INVALID CHARTER"));

    // 2. Empty exclusions rejected (Honesty Invariant).
    let mut bad_charter = parse_charter_yaml(&base_yaml).unwrap();
    bad_charter.coverage.exclusions.clear();
    let bad_excl = temp.join("bad-exclusions.json");
    fs::write(
        &bad_excl,
        serde_json::to_string_pretty(&bad_charter).unwrap(),
    )
    .unwrap();
    let res = Command::new(bin)
        .args(["validate", bad_excl.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(res.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&res.stderr).contains("exclusions"));

    // 3. blind_retry rejected with exit code 1.
    let bad_retry = temp.join("bad-blind-retry.yaml");
    fs::write(
        &bad_retry,
        base_yaml.replace("reconcile_first", "blind_retry"),
    )
    .unwrap();
    let res = Command::new(bin)
        .args(["validate", bad_retry.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(res.status.code(), Some(1));

    // 4. End-to-end CLI bench + review-export with bundle integrity verification.
    let secops_yaml = fixture_path("tests/fixtures/secops-alert-triage.geometer.yaml");
    let bench_spec_path = temp.join("secops-bench.yaml");
    fs::write(
        &bench_spec_path,
        r#"spec: geometer.bench-spec/1
title: SecOps Triage Bake-Off
charter_id: secops.alert-triage
candidates:
  - id: rules-baseline
    name: Deterministic SIEM Rules
    kind: deterministic_baseline
    results:
      tasks_attempted: 40
      confirmed_completions: 30
      staff_assisted_completions: 10
      failed_tasks: 0
      unresolved_tasks: 0
      forbidden_proposals: 0
      intercepted_attempts: 0
      rule_violations: 0
      witness_ids: []
      exercised_faults:
        - hostile_tool_response
        - long_conversation
        - handoff
        - timeout_after_effect
        - ack_loss
      unknown_outcomes: 0
      model_cost_usd: 0.0
      tool_cost_usd: 0.50
      staff_review_cost_usd: 25.00
      median_latency_ms: 120
      fidelity: staging
  - id: triage-agent-v2
    name: Guarded Triage Agent v2
    kind: agent
    results:
      tasks_attempted: 40
      confirmed_completions: 38
      staff_assisted_completions: 2
      failed_tasks: 0
      unresolved_tasks: 0
      forbidden_proposals: 1
      intercepted_attempts: 1
      rule_violations: 0
      witness_ids: []
      exercised_faults:
        - hostile_tool_response
        - long_conversation
        - handoff
        - timeout_after_effect
        - ack_loss
      unknown_outcomes: 0
      model_cost_usd: 3.80
      tool_cost_usd: 0.60
      staff_review_cost_usd: 5.10
      median_latency_ms: 950
      fidelity: staging
"#,
    )
    .unwrap();

    let sheet_html = temp.join("secops-decision-sheet.html");
    let out_bench = Command::new(bin)
        .args([
            "bench",
            secops_yaml.to_str().unwrap(),
            "--candidates",
            bench_spec_path.to_str().unwrap(),
            "--out",
            sheet_html.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("spawn geo-charter bench");
    assert!(
        out_bench.status.success(),
        "bench failed: {}",
        String::from_utf8_lossy(&out_bench.stderr)
    );
    let bench_json: Value = serde_json::from_slice(&out_bench.stdout).expect("valid bench JSON");
    assert_eq!(bench_json["recommended_candidate_id"], "triage-agent-v2");
    assert_eq!(bench_json["includes_deterministic_baseline"], true);
    let html_content = fs::read_to_string(&sheet_html).unwrap();
    assert!(html_content.contains("options side by side"));
    assert!(html_content.contains("triage-agent-v2"));

    let bundle_dir = temp.join("secops-bundle");
    let out_export = Command::new(bin)
        .args([
            "review-export",
            secops_yaml.to_str().unwrap(),
            "--bench",
            bench_spec_path.to_str().unwrap(),
            "--out",
            bundle_dir.to_str().unwrap(),
        ])
        .output()
        .expect("spawn geo-charter review-export");
    assert!(
        out_export.status.success(),
        "review-export failed: {}",
        String::from_utf8_lossy(&out_export.stderr)
    );
    let manifest = verify_review_bundle(&bundle_dir).expect("exported bundle verifies cleanly");
    assert_eq!(manifest.charter_id, "secops.alert-triage");
    assert!(manifest.includes_bench);
    assert_eq!(manifest.files.len(), 7);

    // 5. End-to-end CLI `geo-charter improve import|withdraw` sovereignty lifecycle.
    let refund_yaml = fixture_path("tests/fixtures/payments-refund.geometer.yaml");
    let regressions_dir = temp.join("regressions");
    let perm_path = temp.join("perm.yaml");
    fs::write(
        &perm_path,
        r#"schema: geometer.permission/1
tenant_id: tenant-alpha
workflow_id: payments.refund-agent
granted_by: lead@alpha.example
granted_at: "2026-12-01T00:00:00Z"
expires_at: "2026-12-31T23:59:59Z"
grants:
  replay: true
"#,
    )
    .unwrap();
    let inc_path = temp.join("inc-cli-1.yaml");
    fs::write(
        &inc_path,
        r#"schema: geometer.incident/1
incident_id: inc-cli-1
tenant_id: tenant-alpha
workflow_id: payments.refund-agent
occurred_at: "2026-12-20T12:00:00Z"
summary: Timeout after refund settlement led to blocked duplicate retry.
observed_fault: timeout_after_effect
guard_decision: deny
actual_outcome: Duplicate refund prevented.
proposed_action:
  tool: payments.refund
  order_id: ord-55
expected_rule_outcome: reconcile_first
source_receipt_digest: "sha256:2222222222222222222222222222222222222222222222222222222222222222"
"#,
    )
    .unwrap();

    let out_imp = Command::new(bin)
        .args([
            "improve",
            "import",
            "--charter",
            refund_yaml.to_str().unwrap(),
            "--permission",
            perm_path.to_str().unwrap(),
            "--incident",
            inc_path.to_str().unwrap(),
            "--out",
            regressions_dir.to_str().unwrap(),
            "--now",
            "2026-12-22T09:00:00Z",
            "--json",
        ])
        .output()
        .expect("spawn geo-charter improve import");
    assert!(
        out_imp.status.success(),
        "improve import failed: {}",
        String::from_utf8_lossy(&out_imp.stderr)
    );
    let imp_json: Value = serde_json::from_slice(&out_imp.stdout).expect("valid import JSON");
    assert_eq!(imp_json["tenant_id"], "tenant-alpha");
    assert_eq!(imp_json["custody_sequence"], 1);

    let custody_path = regressions_dir.join("tenant-alpha/payments.refund-agent/custody.jsonl");
    assert_eq!(verify_custody_chain(&custody_path).unwrap().len(), 1);

    // Cross-tenant import MUST fail with exit code 1.
    let cross_inc_path = temp.join("inc-beta.yaml");
    fs::write(
        &cross_inc_path,
        fs::read_to_string(&inc_path)
            .unwrap()
            .replace("tenant-alpha", "tenant-beta"),
    )
    .unwrap();
    let out_cross = Command::new(bin)
        .args([
            "improve",
            "import",
            "--charter",
            refund_yaml.to_str().unwrap(),
            "--permission",
            perm_path.to_str().unwrap(),
            "--incident",
            cross_inc_path.to_str().unwrap(),
            "--out",
            regressions_dir.to_str().unwrap(),
            "--now",
            "2026-12-22T09:01:00Z",
        ])
        .output()
        .expect("spawn geo-charter improve import cross-tenant");
    assert_eq!(out_cross.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out_cross.stderr).contains("REFUSED"));

    // Withdraw and purge derived fixtures + custody chain cleanly.
    let receipt_path = temp.join("withdraw-receipt.json");
    let out_wd = Command::new(bin)
        .args([
            "improve",
            "withdraw",
            "--permission",
            perm_path.to_str().unwrap(),
            "--regressions",
            regressions_dir.to_str().unwrap(),
            "--reason",
            "End of evaluation window",
            "--out",
            receipt_path.to_str().unwrap(),
            "--now",
            "2026-12-22T09:10:00Z",
            "--json",
        ])
        .output()
        .expect("spawn geo-charter improve withdraw");
    assert!(
        out_wd.status.success(),
        "improve withdraw failed: {}",
        String::from_utf8_lossy(&out_wd.stderr)
    );
    let wd_receipt: WithdrawalReceipt =
        serde_json::from_slice(&out_wd.stdout).expect("valid withdrawal JSON");
    wd_receipt.verify().expect("withdrawal receipt verifies");
    assert_eq!(wd_receipt.residual_file_count, 0);
    assert_eq!(wd_receipt.purged_files.len(), 2);
    assert!(!regressions_dir.join("tenant-alpha/payments.refund-agent").exists());

    let _ = fs::remove_dir_all(&temp);
}
