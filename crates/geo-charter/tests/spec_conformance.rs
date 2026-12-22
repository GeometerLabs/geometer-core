//! Cross-specification conformance tests for `geo-charter`.
//!
//! Verifies that all four published `geometer-spec/examples/*.geometer.yaml`
//! Charters pass validation in both YAML and JSON form, match the exact
//! canonical SHA-256 digests computed by `geometer-sdk/go/geocharter`, and
//! behave identically through the `geo-charter` CLI.

use geo_charter::{
    AssuranceLevel, evaluate_level, load_charter_file, parse_charter_json, parse_charter_yaml,
    render_review_html,
};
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

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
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
fn cli_validates_all_four_examples_in_yaml_and_json_and_rejects_violations() {
    let bin = env!("CARGO_BIN_EXE_geo-charter");
    let temp = std::env::temp_dir().join(format!(
        "geo-charter-conformance-{}",
        std::process::id()
    ));
    fs::create_dir_all(&temp).unwrap();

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
        let level_json: serde_json::Value =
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

    let _ = fs::remove_dir_all(&temp);
}
