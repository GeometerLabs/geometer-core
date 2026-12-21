//! Tests for `geometer.envelope/1` wrapping, payload digest verification,
//! cross-product artifact detection, and the `geo-verify inspect` / `wrap` CLI.

use geo_verify::envelope::{
    CommonEnvelope, ENVELOPE_VERSION, EnvelopeError, Product, SignatureSuite, detect_artifact, payload_digest,
    wrap_envelope,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;

fn geo_verify(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_geo-verify")).args(args).output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn tempdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("geo-verify-env-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn detects_all_unwrapped_geometer_products() {
    // 1. Agents: EvidencePack and SystemAssessment
    let agents_pack = json!({
        "format": "geometer.evidence-pack",
        "v": 1,
        "tenant": "t1",
        "entries": [],
        "checkpoints": []
    });
    let r = detect_artifact(agents_pack.to_string().as_bytes()).unwrap();
    assert!(!r.wrapped);
    assert_eq!(r.product, Product::Agents);
    assert_eq!(r.format, "geometer.evidence-pack");
    assert_eq!(r.schema_version, "1");
    assert_eq!(r.verifier_bin, "geo-verify");
    assert!(r.command_hint.contains("--anchor"));

    let agents_assessment = json!({
        "kind": "SystemAssessment",
        "v": 1,
        "profile": "geo-profile/hybrid/1",
        "subject": {"id": "refund-agent"},
        "verdict": "approved"
    });
    let r = detect_artifact(agents_assessment.to_string().as_bytes()).unwrap();
    assert_eq!(r.product, Product::Agents);
    assert_eq!(r.format, "SystemAssessment");
    assert_eq!(r.signature_suite, Some(SignatureSuite::Ed25519MlDsa65));
    assert!(r.command_hint.contains("geo-verify assessment"));

    // 2. Commerce: geometer-commerce-attest/1 DisputePack
    let commerce_dispute = json!({
        "format_version": "geometer-commerce-attest/1",
        "order_id": "ord_123",
        "chain": {"chain_id": "merchant_1"},
        "entries": [],
        "checkpoints": []
    });
    let r = detect_artifact(commerce_dispute.to_string().as_bytes()).unwrap();
    assert_eq!(r.product, Product::Commerce);
    assert_eq!(r.format, "DisputePack");
    assert_eq!(r.schema_version, "geometer-commerce-attest/1");
    assert_eq!(r.signature_suite, Some(SignatureSuite::Ed25519));
    assert_eq!(r.verifier_bin, "commerce-verify");

    // 3. Markets: geometer-markets-attest/1
    let markets_manifest = json!({
        "format_version": "geometer-markets-attest/1",
        "chain_id": "desk_alpha"
    });
    let r = detect_artifact(markets_manifest.to_string().as_bytes()).unwrap();
    assert_eq!(r.product, Product::Markets);
    assert_eq!(r.format, "geometer-markets-attest/1");
    assert_eq!(r.verifier_bin, "geometer-markets-verify");

    // 4. Memory & GeometerDB: ContextReceipt, ActionReceipt, ErasureReceipt, SnapshotManifest, chain
    for (kind, payload) in [
        (
            "context_receipt",
            json!({
                "payload": {"schema_version": "geometer-memory-attest/1", "kind": "context_receipt"},
                "signature_hex": "aa"
            }),
        ),
        (
            "action_receipt",
            json!({
                "payload": {"schema_version": "geometer-memory-attest/1", "kind": "action_receipt"},
                "signature_hex": "bb"
            }),
        ),
        (
            "erasure_receipt",
            json!({
                "payload": {"schema_version": "geometer-memory-attest/1", "kind": "erasure_receipt"},
                "signature_hex": "cc"
            }),
        ),
        (
            "snapshot_manifest",
            json!({
                "payload": {"schema_version": "geometer-memory-attest/1", "kind": "snapshot_manifest"},
                "signature_hex": "dd"
            }),
        ),
        ("ContextReceipt", json!({"kind": "ContextReceipt", "receipt_id": "r1"})),
    ] {
        let r = detect_artifact(payload.to_string().as_bytes()).unwrap();
        assert_eq!(r.product, Product::Memory, "kind={kind}");
        assert_eq!(r.format, kind);
        assert_eq!(r.verifier_bin, "memory-verify");
    }

    let memory_chain = json!([
        {"payload": {"schema_version": "geometer-memory-attest/1", "kind": "context_receipt"}}
    ]);
    let r = detect_artifact(memory_chain.to_string().as_bytes()).unwrap();
    assert_eq!(r.product, Product::Memory);
    assert_eq!(r.format, "receipt_chain");

    let db_receipt = json!({
        "payload": {"schema_version": "geometerdb-attest/1", "kind": "snapshot_manifest"}
    });
    let r = detect_artifact(db_receipt.to_string().as_bytes()).unwrap();
    assert_eq!(r.product, Product::GeometerDb);
    assert_eq!(r.verifier_bin, "geometerdb-verify");

    // 5. Quantum: pack_manifest.json (`quantum:v1:` + dual signature) and `quantum_evidence`
    let quantum_pack = json!({
        "format_version": "quantum-pack/v1",
        "pack_id": "pack-1",
        "pack_digest": "quantum:v1:0123456789abcdef",
        "signature": {"algorithm_suite": "ed25519+ml-dsa-65"}
    });
    let r = detect_artifact(quantum_pack.to_string().as_bytes()).unwrap();
    assert_eq!(r.product, Product::Quantum);
    assert_eq!(r.format, "quantum-pack/v1");
    assert_eq!(r.signature_suite, Some(SignatureSuite::Ed25519MlDsa65));
    assert_eq!(r.verifier_bin, "quantum-verify");

    let quantum_ev = json!({
        "kind": "quantum_evidence",
        "digest": "quantum:v1:deadbeef"
    });
    let r = detect_artifact(quantum_ev.to_string().as_bytes()).unwrap();
    assert_eq!(r.product, Product::Quantum);
    assert_eq!(r.format, "quantum_evidence");

    // 6. Trust: receipt, vault key file, and raw/JSON gtv1. record
    let trust_receipt = json!({
        "v": 1,
        "mode": "sealed-ai",
        "sdk": "@geometer/trust@0.1.0",
        "sealed_ai": {"tee": "amd-sev-snp"}
    });
    let r = detect_artifact(trust_receipt.to_string().as_bytes()).unwrap();
    assert_eq!(r.product, Product::Trust);
    assert_eq!(r.format, "geometer.trust.receipt");
    assert_eq!(r.verifier_bin, "trust-verify");

    let trust_key_file = json!({
        "format": "geometer.trust.vault-key-file",
        "v": 1
    });
    let r = detect_artifact(trust_key_file.to_string().as_bytes()).unwrap();
    assert_eq!(r.product, Product::Trust);
    assert_eq!(r.format, "geometer.trust.vault-key-file");

    let r = detect_artifact(b"gtv1.eyJ2IjoxfQ.abcdef").unwrap();
    assert_eq!(r.product, Product::Trust);
    assert_eq!(r.format, "geometer.trust.vault-record");
    assert_eq!(r.schema_version, "gtv1");
}

#[test]
fn wrapped_envelope_roundtrip_canonical_digest_and_tamper_rejection() {
    let payload_a = json!({"z": 1, "a": {"d": true, "b": [1, 2, 3]}});
    let payload_b = json!({"a": {"b": [1, 2, 3], "d": true}, "z": 1});
    assert_eq!(payload_digest(&payload_a), payload_digest(&payload_b));

    let anchor = json!({"type": "ots", "checkpoint": 42});
    let env = wrap_envelope(
        Product::Quantum,
        "quantum-pack/v1",
        "quantum:v1",
        SignatureSuite::Ed25519MlDsa65,
        Some(anchor.clone()),
        payload_a,
    )
    .unwrap();
    assert_eq!(env.header.envelope, ENVELOPE_VERSION);
    assert!(env.header.digest.starts_with("sha256:"));
    assert_eq!(env.header.digest.len(), 7 + 64);

    let raw = serde_json::to_vec_pretty(&env.to_json()).unwrap();
    let route = detect_artifact(&raw).unwrap();
    assert!(route.wrapped);
    assert_eq!(route.digest_verified, Some(true));
    assert_eq!(route.product, Product::Quantum);
    assert_eq!(route.format, "quantum-pack/v1");
    assert_eq!(route.schema_version, "quantum:v1");
    assert_eq!(route.signature_suite, Some(SignatureSuite::Ed25519MlDsa65));
    assert_eq!(route.verifier_bin, "quantum-verify");
    assert_eq!(route.envelope.as_ref().unwrap().anchor, Some(anchor));

    // Tamper payload -> DigestMismatch!
    let mut tampered = env.to_json();
    tampered["payload"]["z"] = json!(2);
    let err = detect_artifact(tampered.to_string().as_bytes()).unwrap_err();
    assert!(matches!(err, EnvelopeError::DigestMismatch { .. }), "unexpected err: {err:?}");
    assert_eq!(err.exit_code(), 1);
}

#[test]
fn wrapped_envelope_rejects_invalid_headers() {
    let valid = wrap_envelope(
        Product::Commerce,
        "DisputePack",
        "geometer-commerce-attest/1",
        SignatureSuite::Ed25519,
        None,
        json!({"order_id": "ord_1"}),
    )
    .unwrap()
    .to_json();

    // Unsupported version
    let mut bad_ver = valid.clone();
    bad_ver["envelope"] = json!("geometer.envelope/99");
    assert!(matches!(
        CommonEnvelope::from_json(&bad_ver),
        Err(EnvelopeError::UnsupportedEnvelope(_))
    ));

    // Unknown product
    let mut bad_prod = valid.clone();
    bad_prod["product"] = json!("unknown-product");
    assert!(matches!(
        CommonEnvelope::from_json(&bad_prod),
        Err(EnvelopeError::InvalidField { field: "product", .. })
    ));

    // Unknown signature suite
    let mut bad_suite = valid.clone();
    bad_suite["signature_suite"] = json!("rsa-1024");
    assert!(matches!(
        CommonEnvelope::from_json(&bad_suite),
        Err(EnvelopeError::InvalidField { field: "signature_suite", .. })
    ));

    // Malformed digest
    let mut bad_digest = valid.clone();
    bad_digest["digest"] = json!("md5:1234");
    assert!(matches!(
        CommonEnvelope::from_json(&bad_digest),
        Err(EnvelopeError::InvalidField { field: "digest", .. })
    ));

    // Missing payload
    let mut no_payload = valid;
    no_payload.as_object_mut().unwrap().remove("payload");
    assert!(matches!(
        CommonEnvelope::from_json(&no_payload),
        Err(EnvelopeError::MissingField("payload"))
    ));

    // Unrecognized raw JSON
    let err = detect_artifact(br#"{"hello":"world"}"#).unwrap_err();
    assert!(matches!(err, EnvelopeError::UnrecognizedArtifact(_)));
    assert_eq!(err.exit_code(), 64);
}

#[test]
fn cli_wrap_and_inspect_end_to_end() {
    let dir = tempdir("cli-e2e");
    let raw_path = dir.join("dispute.json");
    let env_path = dir.join("dispute.envelope.json");
    let tampered_path = dir.join("dispute.tampered.json");
    let quantum_dir = dir.join("quantum-pack");
    std::fs::create_dir_all(&quantum_dir).unwrap();

    std::fs::write(
        &raw_path,
        serde_json::to_string_pretty(&json!({
            "format_version": "geometer-commerce-attest/1",
            "order_id": "ord_9001",
            "chain": {"chain_id": "shop-1"},
            "entries": [],
            "checkpoints": []
        }))
        .unwrap(),
    )
    .unwrap();

    std::fs::write(
        quantum_dir.join("pack_manifest.json"),
        serde_json::to_string_pretty(&json!({
            "format_version": "quantum-pack/v1",
            "pack_digest": "quantum:v1:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "signature": {"algorithm_suite": "ed25519+ml-dsa-65"}
        }))
        .unwrap(),
    )
    .unwrap();

    // 1. Inspect raw unwrapped artifact
    let (code, out, err) = geo_verify(&["inspect", raw_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["valid"], true);
    assert_eq!(v["wrapped"], false);
    assert_eq!(v["product"], "commerce");
    assert_eq!(v["format"], "DisputePack");
    assert_eq!(v["verifier_bin"], "commerce-verify");

    // 2. Inspect directory containing pack_manifest.json
    let (code, out, err) = geo_verify(&["inspect", quantum_dir.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["product"], "quantum");
    assert_eq!(v["signature_suite"], "ed25519+ml-dsa-65");
    assert_eq!(v["verifier_bin"], "quantum-verify");

    // 3. Wrap raw artifact into geometer.envelope/1
    let (code, out, err) = geo_verify(&[
        "wrap",
        raw_path.to_str().unwrap(),
        "--product",
        "commerce",
        "--format",
        "DisputePack",
        "--schema-version",
        "geometer-commerce-attest/1",
        "--suite",
        "ed25519",
        "--out",
        env_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{out}{err}");

    // 4. Inspect wrapped envelope (text + JSON)
    let (code, text_out, err) = geo_verify(&["inspect", env_path.to_str().unwrap()]);
    assert_eq!(code, 0, "{text_out}{err}");
    assert!(text_out.contains("envelope: geometer.envelope/1"), "{text_out}");
    assert!(text_out.contains("(verified)"), "{text_out}");
    assert!(text_out.contains("verifier_bin: commerce-verify"), "{text_out}");

    let (code, out, err) = geo_verify(&["inspect", env_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["valid"], true);
    assert_eq!(v["wrapped"], true);
    assert_eq!(v["envelope"], "geometer.envelope/1");
    assert_eq!(v["digest_verified"], true);
    assert_eq!(v["product"], "commerce");
    assert_eq!(v["verifier_bin"], "commerce-verify");

    // 5. Tamper payload inside wrapped envelope -> inspect exits 1 and flags digest_verified=false
    let mut env_json: Value = serde_json::from_str(&std::fs::read_to_string(&env_path).unwrap()).unwrap();
    env_json["payload"]["order_id"] = json!("ord_TAMPERED");
    std::fs::write(&tampered_path, serde_json::to_string_pretty(&env_json).unwrap()).unwrap();

    let (code, out, err) = geo_verify(&["inspect", tampered_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 1, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["valid"], false);
    assert_eq!(v["digest_verified"], false);
    assert!(v["error"].as_str().unwrap().contains("digest mismatch"));

    // 6. Bad usage exits 64
    let (code, _, _) = geo_verify(&["wrap", raw_path.to_str().unwrap(), "--product", "nope"]);
    assert_eq!(code, 64);
    let (code, _, _) = geo_verify(&["inspect"]);
    assert_eq!(code, 64);

    let _ = std::fs::remove_dir_all(&dir);
}
