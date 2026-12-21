//! Comprehensive unit and CLI integration tests for multi-profile
//! `geometer.envelope/1` verification across all 6 Geometer product profiles:
//!
//! 1. `agents` / `core` (`geometer.evidence-pack`, `SystemAssessment`)
//! 2. `commerce` (`geometer-commerce-attest/1`)
//! 3. `markets` (`geometer-markets-attest/1`)
//! 4. `memory` / `geometerdb` (`geometer-memory-attest/1`)
//! 5. `trust` / `privacy` (`gtv1.`, `vault` | `masked-ai` | `sealed-ai` receipts)
//! 6. `quantum` (`quantum:v1:`, dual `ed25519+ml-dsa-65`, 7 honesty result types)
//!
//! Covers valid verification (both `cryptographic_verified` and
//! `structural_envelope_verified`), tampered digests, malformed payloads,
//! broken chains, bad signatures, anti-downgrade rules, non-mixing invariants,
//! and strict unknown-profile rejection (`unsupported` never promotes to pass).

use ed25519_dalek::{Signer, SigningKey};
use geo_verify::envelope::{ENVELOPE_VERSION, Product, SignatureSuite, canonical_json_bytes, payload_digest, wrap_envelope};
use geo_verify::profiles::{
    QUANTUM_RESULT_TYPES, VerificationDepth, commerce_domain_digest, markets_chain_id,
    markets_display_key_id, memory_signing_preimage, verify_envelope_bytes, verify_envelope_value,
};
use serde_json::{Value, json};
use sha2::Digest as _;
use std::path::PathBuf;
use std::process::Command;

fn signing_key(seed: u8) -> (SigningKey, String, Vec<u8>) {
    let sk = SigningKey::from_bytes(&[seed; 32]);
    let pk_bytes = sk.verifying_key().to_bytes().to_vec();
    let pk_hex = hex::encode(&pk_bytes);
    (sk, pk_hex, pk_bytes)
}

fn sha256_hex_str(s: &str) -> String {
    hex::encode(sha2::Sha256::digest(s.as_bytes()))
}

fn geo_verify(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_geo-verify"))
        .args(args)
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn tempdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("geo-verify-prof-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn wrap(product: Product, format: &str, sv: &str, suite: SignatureSuite, payload: Value) -> Value {
    wrap_envelope(product, format, sv, suite, None, payload)
        .unwrap()
        .to_json()
}

// ============================================================================
// 1. Agents / Core Profile
// ============================================================================

#[test]
fn profile_agents_core_valid_tampered_and_malformed() {
    // Valid evidence pack wrapped in geometer.envelope/1
    let pack = json!({
        "format": "geometer.evidence-pack",
        "v": 1,
        "tenant": "acme-payments",
        "entries": [],
        "checkpoints": []
    });
    let env = wrap(Product::Agents, "geometer.evidence-pack", "1", SignatureSuite::Ed25519, pack);
    let r = verify_envelope_value(&env, "pack.envelope.json");
    assert_eq!(r.profile, "core");
    assert_eq!(r.product, "agents");
    assert_eq!(r.envelope_digest_verified, Some(true));
    assert_eq!(r.depth, VerificationDepth::StructuralEnvelopeVerified);
    assert_eq!(r.exit_code(), 0);

    // Valid SystemAssessment wrapped in geometer.envelope/1
    let assessment = json!({
        "kind": "SystemAssessment",
        "v": 1,
        "subject": {"id": "refund-agent"},
        "verdict": "pass",
        "signatures": [{"key_id": "key:abc123", "suite": "geo-ml-dsa-65/1"}]
    });
    let env_a = wrap(
        Product::Agents,
        "SystemAssessment",
        "1",
        SignatureSuite::Ed25519MlDsa65,
        assessment,
    );
    let ra = verify_envelope_value(&env_a, "assessment.envelope.json");
    assert_eq!(ra.profile, "core");
    assert_eq!(ra.depth, VerificationDepth::StructuralEnvelopeVerified);
    assert!(ra.errors.is_empty());

    // Tampered outer envelope digest -> Invalid
    let mut tampered = env.clone();
    tampered["payload"]["tenant"] = json!("evil-tenant");
    let rt = verify_envelope_value(&tampered, "tampered.json");
    assert_eq!(rt.depth, VerificationDepth::Invalid);
    assert_eq!(rt.envelope_digest_verified, Some(false));
    assert_eq!(rt.exit_code(), 1);

    // Malformed evidence pack (missing tenant) -> Invalid
    let bad_pack = json!({
        "format": "geometer.evidence-pack",
        "v": 1,
        "entries": [],
        "checkpoints": []
    });
    let bad_env = wrap(Product::Agents, "geometer.evidence-pack", "1", SignatureSuite::Ed25519, bad_pack);
    let rb = verify_envelope_value(&bad_env, "bad.json");
    assert_eq!(rb.depth, VerificationDepth::Invalid);
    assert!(rb.errors[0].contains("tenant"));

    // Empty key_id in assessment signature -> Invalid
    let bad_assess = json!({
        "kind": "SystemAssessment",
        "v": 1,
        "subject": {"id": "a"},
        "verdict": "pass",
        "signatures": [{"key_id": "", "suite": "geo-ed25519/1"}]
    });
    let bad_env_a = wrap(Product::Agents, "SystemAssessment", "1", SignatureSuite::Ed25519, bad_assess);
    assert_eq!(verify_envelope_value(&bad_env_a, "bad-a.json").depth, VerificationDepth::Invalid);

    // Unsupported schema version -> Unsupported
    let unsup = wrap(
        Product::Agents,
        "geometer.evidence-pack",
        "99",
        SignatureSuite::Ed25519,
        json!({"format": "geometer.evidence-pack", "v": 99}),
    );
    let ru = verify_envelope_value(&unsup, "v99.json");
    assert_eq!(ru.depth, VerificationDepth::Unsupported);
    assert_eq!(ru.exit_code(), 3);
}

// ============================================================================
// 2. Commerce Profile (`geometer-commerce-attest/1`)
// ============================================================================

#[test]
fn profile_commerce_cryptographic_valid_and_failure_modes() {
    let (sk, pk_hex, pk_bytes) = signing_key(0x11);
    let key_id = hex::encode(sha2::Sha256::digest(&pk_bytes));

    let h0 = sha256_hex_str("genesis");
    let h1 = sha256_hex_str("entry-1");
    let h2 = sha256_hex_str("entry-2");

    let statement = json!({
        "version": "geometer-commerce-attest/1",
        "chain": {
            "id": "chain-store-01",
            "store_id": "store-01",
            "merchant": "acme-shop",
            "mode": "live"
        },
        "from": "2026-12-01T00:00:00Z",
        "to": "2026-12-01T01:00:00Z",
        "first_seq": 1,
        "last_seq": 2,
        "head": h2,
        "previous": h0
    });
    let stmt_digest = commerce_domain_digest("statement", &[&canonical_json_bytes(&statement)]);
    let sig_hex = hex::encode(sk.sign(&stmt_digest).to_bytes());

    let dispute = json!({
        "format_version": "geometer-commerce-attest/1",
        "order_id": "ord_42",
        "chain": {
            "id": "chain-store-01",
            "store_id": "store-01",
            "merchant": "acme-shop",
            "mode": "live"
        },
        "public_keys": {
            key_id.clone(): pk_hex
        },
        "entries": [
            {"seq": 1, "prev": h0, "hash": h1},
            {"seq": 2, "prev": h1, "hash": h2}
        ],
        "checkpoints": [
            {
                "statement": statement,
                "key_id": key_id,
                "signature": sig_hex
            }
        ]
    });

    let env = wrap(
        Product::Commerce,
        "DisputePack",
        "geometer-commerce-attest/1",
        SignatureSuite::Ed25519,
        dispute.clone(),
    );
    let r = verify_envelope_value(&env, "dispute.envelope.json");
    assert_eq!(r.profile, "commerce");
    assert_eq!(r.depth, VerificationDepth::CryptographicVerified, "errors: {:?}", r.errors);
    assert_eq!(r.envelope_digest_verified, Some(true));
    assert!(r.checks_passed.iter().any(|c| c.contains("commerce_checkpoint_ed25519_verified")));

    // Tampered envelope digest -> Invalid
    let mut tampered_env = env.clone();
    tampered_env["payload"]["order_id"] = json!("ord_999");
    assert_eq!(
        verify_envelope_value(&tampered_env, "t.json").depth,
        VerificationDepth::Invalid
    );

    // Broken hash chain -> Invalid
    let mut broken_chain = dispute.clone();
    broken_chain["entries"][1]["prev"] = json!(sha256_hex_str("wrong-prev"));
    let env_bc = wrap(
        Product::Commerce,
        "DisputePack",
        "geometer-commerce-attest/1",
        SignatureSuite::Ed25519,
        broken_chain,
    );
    let rbc = verify_envelope_value(&env_bc, "bc.json");
    assert_eq!(rbc.depth, VerificationDepth::Invalid);
    assert!(rbc.errors[0].contains("broken hash chain"));

    // Invalid chain mode -> Invalid
    let mut bad_mode = dispute.clone();
    bad_mode["chain"]["mode"] = json!("staging");
    let env_bm = wrap(
        Product::Commerce,
        "DisputePack",
        "geometer-commerce-attest/1",
        SignatureSuite::Ed25519,
        bad_mode,
    );
    assert_eq!(verify_envelope_value(&env_bm, "bm.json").depth, VerificationDepth::Invalid);

    // Tampered checkpoint signature -> Invalid
    let mut bad_sig = dispute;
    bad_sig["checkpoints"][0]["signature"] = json!("00".repeat(64));
    let env_bs = wrap(
        Product::Commerce,
        "DisputePack",
        "geometer-commerce-attest/1",
        SignatureSuite::Ed25519,
        bad_sig,
    );
    let rbs = verify_envelope_value(&env_bs, "bs.json");
    assert_eq!(rbs.depth, VerificationDepth::Invalid);
    assert!(rbs.errors[0].contains("Ed25519 signature verification failed"));
}

// ============================================================================
// 3. Markets Profile (`geometer-markets-attest/1`)
// ============================================================================

#[test]
fn profile_markets_cryptographic_valid_and_failure_modes() {
    let (sk, pk_hex, pk_bytes) = signing_key(0x22);
    let account_id = "desk_alpha_01";
    let mode = "paper";
    let chain_id = markets_chain_id(account_id, mode);
    let display_kid = markets_display_key_id(&pk_bytes);

    let zero = "0".repeat(64);
    let h1 = sha256_hex_str("mkt-1");
    let h2 = sha256_hex_str("mkt-2");

    let cp_unsigned = json!({
        "seq": 2,
        "head_hash": h2,
        "signer_pub_key": pk_hex
    });
    let mut msg = Vec::from(b"geometer-markets-attest/1/checkpoint\0".as_slice());
    msg.extend_from_slice(&canonical_json_bytes(&cp_unsigned));
    let sig_hex = hex::encode(sk.sign(&msg).to_bytes());

    let mut cp = cp_unsigned;
    cp["signature"] = json!(sig_hex);

    let payload = json!({
        "format_version": "geometer-markets-attest/1",
        "manifest": {
            "v": "geometer-markets-attest/1",
            "account_id": account_id,
            "mode": mode,
            "chain_id": chain_id,
            "signer_pub_key": pk_hex,
            "signer_key_id": display_kid
        },
        "entries": [
            {"seq": 1, "prev_hash": zero, "entry_hash": h1},
            {"seq": 2, "prev_hash": h1, "entry_hash": h2}
        ],
        "checkpoints": [cp]
    });

    let env = wrap(
        Product::Markets,
        "geometer-markets-attest/1",
        "geometer-markets-attest/1",
        SignatureSuite::Ed25519,
        payload.clone(),
    );
    let r = verify_envelope_value(&env, "markets.envelope.json");
    assert_eq!(r.profile, "markets");
    assert_eq!(r.depth, VerificationDepth::CryptographicVerified, "errors: {:?}", r.errors);
    assert!(r.checks_passed.iter().any(|c| c.contains("markets_chain_id_derivation_verified")));
    assert!(r.checks_passed.iter().any(|c| c.contains("markets_checkpoint_ed25519_verified")));

    // Tampered chain_id -> Invalid
    let mut bad_chain = payload.clone();
    bad_chain["manifest"]["chain_id"] = json!("ff".repeat(32));
    let env_bad = wrap(
        Product::Markets,
        "geometer-markets-attest/1",
        "geometer-markets-attest/1",
        SignatureSuite::Ed25519,
        bad_chain,
    );
    assert_eq!(verify_envelope_value(&env_bad, "bad-cid.json").depth, VerificationDepth::Invalid);

    // Invalid mode -> Invalid
    let mut bad_mode = payload.clone();
    bad_mode["manifest"]["mode"] = json!("simulated");
    let env_bm = wrap(
        Product::Markets,
        "geometer-markets-attest/1",
        "geometer-markets-attest/1",
        SignatureSuite::Ed25519,
        bad_mode,
    );
    assert_eq!(verify_envelope_value(&env_bm, "bad-mode.json").depth, VerificationDepth::Invalid);

    // Tampered checkpoint signature -> Invalid
    let mut bad_sig = payload;
    bad_sig["checkpoints"][0]["signature"] = json!("aa".repeat(64));
    let env_bs = wrap(
        Product::Markets,
        "geometer-markets-attest/1",
        "geometer-markets-attest/1",
        SignatureSuite::Ed25519,
        bad_sig,
    );
    assert_eq!(verify_envelope_value(&env_bs, "bad-sig.json").depth, VerificationDepth::Invalid);
}

// ============================================================================
// 4. Memory / GeometerDB Profile (`geometer-memory-attest/1`)
// ============================================================================

fn sign_memory_receipt(sk: &SigningKey, pk_hex: &str, inner: Value) -> Value {
    let preimage = memory_signing_preimage(&inner);
    let sig_hex = hex::encode(sk.sign(&preimage).to_bytes());
    json!({
        "payload": inner,
        "signer_public_key_hex": pk_hex,
        "signature_hex": sig_hex
    })
}

#[test]
fn profile_memory_and_geometerdb_cryptographic_and_chain_verification() {
    let (sk, pk_hex, _) = signing_key(0x33);
    let snap = sha256_hex_str("mem-snap-1");
    let tax = sha256_hex_str("tax-snap-1");
    let qd = sha256_hex_str("query-1");

    // 1. Signed context_receipt -> CryptographicVerified
    let ctx_inner = json!({
        "schema_version": "geometer-memory-attest/1",
        "kind": "context_receipt",
        "receipt_id": "rcpt_ctx_0001",
        "tenant_id": "tenant_acme",
        "memory_snapshot_id": snap,
        "taxonomy_snapshot_id": tax,
        "query_digest": qd,
        "facts": []
    });
    let ctx_signed = sign_memory_receipt(&sk, &pk_hex, ctx_inner);
    let env = wrap(
        Product::Memory,
        "context_receipt",
        "geometer-memory-attest/1",
        SignatureSuite::Ed25519,
        ctx_signed.clone(),
    );
    let r = verify_envelope_value(&env, "ctx.envelope.json");
    assert_eq!(r.profile, "memory");
    assert_eq!(r.depth, VerificationDepth::CryptographicVerified, "errors: {:?}", r.errors);

    // 2. Signed erasure_receipt (4-plane zero recall) linked in chain -> CryptographicVerified
    let prev_hash = hex::encode(sha2::Sha256::digest(&canonical_json_bytes(&ctx_signed)));
    let erase_inner = json!({
        "schema_version": "geometer-memory-attest/1",
        "kind": "erasure_receipt",
        "receipt_id": "rcpt_erase_0001",
        "tenant_id": "tenant_acme",
        "subject_digest_hmac": sha256_hex_str("sub-418"),
        "probe_sql_hits": 0,
        "probe_bm25_hits": 0,
        "probe_vector_hits": 0,
        "probe_ppr_hits": 0,
        "prev_receipt_hash": prev_hash
    });
    let erase_signed = sign_memory_receipt(&sk, &pk_hex, erase_inner.clone());
    let chain_env = wrap(
        Product::GeometerDb,
        "receipt_chain",
        "geometer-memory-attest/1",
        SignatureSuite::Ed25519,
        json!([ctx_signed, erase_signed]),
    );
    let rc = verify_envelope_value(&chain_env, "chain.envelope.json");
    assert_eq!(rc.profile, "memory");
    assert_eq!(rc.product, "geometerdb");
    assert_eq!(rc.verifier_bin, Some("geometerdb-verify"));
    assert_eq!(rc.depth, VerificationDepth::CryptographicVerified, "errors: {:?}", rc.errors);

    // 3. Erasure receipt with non-zero recall hit -> Invalid
    let mut leaked_erase = erase_inner;
    leaked_erase["probe_vector_hits"] = json!(1);
    let leaked_signed = sign_memory_receipt(&sk, &pk_hex, leaked_erase);
    let env_leaked = wrap(
        Product::Memory,
        "erasure_receipt",
        "geometer-memory-attest/1",
        SignatureSuite::Ed25519,
        leaked_signed,
    );
    let rl = verify_envelope_value(&env_leaked, "leaked.json");
    assert_eq!(rl.depth, VerificationDepth::Invalid);
    assert!(rl.errors[0].contains("zero-recall violation"));

    // 4. Tampered Ed25519 signature -> Invalid
    let mut tampered = ctx_signed_with_bad_sig(&sk, &pk_hex);
    tampered["payload"]["tenant_id"] = json!("tenant_tampered");
    let env_t = wrap(
        Product::Memory,
        "context_receipt",
        "geometer-memory-attest/1",
        SignatureSuite::Ed25519,
        tampered,
    );
    let rt = verify_envelope_value(&env_t, "tampered-sig.json");
    assert_eq!(rt.depth, VerificationDepth::Invalid);
    assert!(rt.errors[0].contains("Ed25519 signature verification failed"));
}

fn ctx_signed_with_bad_sig(sk: &SigningKey, pk_hex: &str) -> Value {
    sign_memory_receipt(
        sk,
        pk_hex,
        json!({
            "schema_version": "geometer-memory-attest/1",
            "kind": "context_receipt",
            "receipt_id": "rcpt_ctx_bad",
            "tenant_id": "tenant_orig",
            "memory_snapshot_id": sha256_hex_str("s1"),
            "taxonomy_snapshot_id": sha256_hex_str("t1"),
            "query_digest": sha256_hex_str("q1"),
            "facts": []
        }),
    )
}

// ============================================================================
// 5. Trust / Privacy Profile (`gtv1.` / `vault` | `masked-ai` | `sealed-ai`)
// ============================================================================

#[test]
fn profile_trust_privacy_modes_non_mixing_and_gtv1() {
    // 1. Valid sealed-ai receipt
    let sealed = json!({
        "v": 1,
        "mode": "sealed-ai",
        "outcome": "sent",
        "sdk": "@geometer/trust@0.1.0",
        "sealed_ai": {
            "tee": "amd-sev-snp",
            "measurement": "ab".repeat(48),
            "evidence": format!("sha256:{}", sha256_hex_str("ev")),
            "report": format!("sha256:{}", sha256_hex_str("rep")),
            "key_config": format!("sha256:{}", sha256_hex_str("kc"))
        }
    });
    let env_s = wrap(Product::Trust, "geometer.trust.receipt", "1", SignatureSuite::Ed25519, sealed.clone());
    let rs = verify_envelope_value(&env_s, "sealed.envelope.json");
    assert_eq!(rs.profile, "privacy");
    assert_eq!(rs.depth, VerificationDepth::StructuralEnvelopeVerified, "errors: {:?}", rs.errors);
    assert!(rs.checks_passed.iter().any(|c| c.contains("non_mixing_invariant_held")));

    // 2. Valid vault receipt & valid masked-ai receipt
    let vault = json!({
        "v": 1,
        "mode": "vault",
        "outcome": "key-event",
        "vault": {"event": "created", "kid": "k_abc123", "record_format": "gtv1"}
    });
    let env_v = wrap(Product::Trust, "geometer.trust.receipt", "1", SignatureSuite::Ed25519, vault);
    assert_eq!(
        verify_envelope_value(&env_v, "vault.json").depth,
        VerificationDepth::StructuralEnvelopeVerified
    );

    let masked = json!({
        "v": 1,
        "mode": "masked-ai",
        "outcome": "sent",
        "masked_ai": {"masked": [{"type": "EMAIL", "count": 2}]}
    });
    let env_m = wrap(Product::Trust, "geometer.trust.receipt", "1", SignatureSuite::Ed25519, masked);
    assert_eq!(
        verify_envelope_value(&env_m, "masked.json").depth,
        VerificationDepth::StructuralEnvelopeVerified
    );

    // 3. Non-mixing violation: sealed-ai receipt also carrying vault section -> Invalid!
    let mut mixed = sealed;
    mixed["vault"] = json!({"event": "created", "kid": "k1", "record_format": "gtv1"});
    let env_mix = wrap(Product::Trust, "geometer.trust.receipt", "1", SignatureSuite::Ed25519, mixed);
    let rmix = verify_envelope_value(&env_mix, "mixed.json");
    assert_eq!(rmix.depth, VerificationDepth::Invalid);
    assert!(rmix.errors[0].contains("non-mixing invariant"));

    // 4. Invalid mode -> Invalid
    let bad_mode = json!({"v": 1, "mode": "plaintext-ai", "outcome": "sent"});
    let env_bm = wrap(Product::Trust, "geometer.trust.receipt", "1", SignatureSuite::Ed25519, bad_mode);
    assert_eq!(verify_envelope_value(&env_bm, "bm.json").depth, VerificationDepth::Invalid);

    // 5. Raw gtv1. vault record token (valid + malformed)
    let r_gtv1 = verify_envelope_bytes(b"gtv1.eyJ2IjoxfQ.abcdef012345");
    assert_eq!(r_gtv1.profile, "privacy");
    assert_eq!(r_gtv1.depth, VerificationDepth::StructuralEnvelopeVerified);

    let r_bad_gtv1 = verify_envelope_bytes(b"gtv1.onlyonepart");
    assert_eq!(r_bad_gtv1.depth, VerificationDepth::Invalid);
}

// ============================================================================
// 6. Quantum Profile (`quantum:v1:` + dual `ed25519+ml-dsa-65` + 7 result types)
// ============================================================================

#[test]
fn profile_quantum_dual_sig_anti_downgrade_and_7_result_types() {
    let pack_digest = format!("quantum:v1:{}", sha256_hex_str("quantum-pack-body"));
    let file_digest = format!("quantum:v1:{}", sha256_hex_str("cbom-json"));

    // Build an assets array exercising ALL 7 canonical honesty classifications.
    let assets: Vec<Value> = QUANTUM_RESULT_TYPES
        .iter()
        .enumerate()
        .map(|(i, status)| json!({"id": format!("asset-{i}"), "quantum_status": status}))
        .collect();

    let payload = json!({
        "format_version": "quantum-pack/v1",
        "pack_id": "pack-pqc-01",
        "canonical_encoding": "jcs",
        "pack_digest": pack_digest,
        "files": [
            {"path": "cbom.json", "sha256": file_digest, "media_type": "application/vnd.cyclonedx+json"}
        ],
        "assets": assets,
        "signature": {
            "key_id": "qk-2026-01",
            "digest": pack_digest,
            "algorithm_suite": "Ed25519+ML-DSA-65"
        }
    });

    let env = wrap(
        Product::Quantum,
        "quantum-pack/v1",
        "quantum:v1:",
        SignatureSuite::Ed25519MlDsa65,
        payload.clone(),
    );
    let r = verify_envelope_value(&env, "quantum.envelope.json");
    assert_eq!(r.profile, "quantum");
    assert_eq!(r.depth, VerificationDepth::StructuralEnvelopeVerified, "errors: {:?}", r.errors);
    assert!(r.checks_passed.iter().any(|c| c.contains("quantum_7_type_honesty_classification_valid(7)")));
    assert!(
        r.notes.iter().any(|n| n.contains("unknown never promotes to quantum-safe")),
        "notes: {:?}",
        r.notes
    );

    // Anti-downgrade 1: Ed25519+ML-DSA-65 signature with Ed25519 bytes but missing ML-DSA-65 -> Invalid!
    let mut stripped = payload.clone();
    stripped["signature"]["ed25519_sig_b64"] = json!("AAAA");
    let env_stripped = wrap(
        Product::Quantum,
        "quantum-pack/v1",
        "quantum:v1:",
        SignatureSuite::Ed25519MlDsa65,
        stripped,
    );
    let rs = verify_envelope_value(&env_stripped, "stripped.json");
    assert_eq!(rs.depth, VerificationDepth::Invalid);
    assert!(rs.errors[0].contains("refusing dual-signature downgrade"));

    // Anti-downgrade 2: Outer envelope claims ed25519+ml-dsa-65, inner signature claims Ed25519 -> Invalid!
    let mut downgraded = payload.clone();
    downgraded["signature"]["algorithm_suite"] = json!("Ed25519");
    let env_down = wrap(
        Product::Quantum,
        "quantum-pack/v1",
        "quantum:v1:",
        SignatureSuite::Ed25519MlDsa65,
        downgraded,
    );
    let rd = verify_envelope_value(&env_down, "downgraded.json");
    assert_eq!(rd.depth, VerificationDepth::Invalid);
    assert!(rd.errors[0].contains("refusing dual-signature downgrade"));

    // Invalid 8th result type -> Invalid!
    let mut bad_status = payload.clone();
    bad_status["assets"] = json!([{"id": "a1", "quantum_status": "probably-safe"}]);
    let env_bs = wrap(
        Product::Quantum,
        "quantum-pack/v1",
        "quantum:v1:",
        SignatureSuite::Ed25519MlDsa65,
        bad_status,
    );
    let rbs = verify_envelope_value(&env_bs, "bad-status.json");
    assert_eq!(rbs.depth, VerificationDepth::Invalid);
    assert!(rbs.errors[0].contains("probably-safe"));

    // Path traversal in manifest files -> Invalid!
    let mut traversal = payload.clone();
    traversal["files"][0]["path"] = json!("../etc/passwd");
    let env_tr = wrap(
        Product::Quantum,
        "quantum-pack/v1",
        "quantum:v1:",
        SignatureSuite::Ed25519MlDsa65,
        traversal,
    );
    assert_eq!(verify_envelope_value(&env_tr, "tr.json").depth, VerificationDepth::Invalid);

    // Malformed digest (missing quantum:v1: prefix) -> Invalid!
    let mut bad_dig = payload;
    bad_dig["pack_digest"] = json!("sha256:0000");
    let env_bd = wrap(
        Product::Quantum,
        "quantum-pack/v1",
        "quantum:v1:",
        SignatureSuite::Ed25519MlDsa65,
        bad_dig,
    );
    assert_eq!(verify_envelope_value(&env_bd, "bd.json").depth, VerificationDepth::Invalid);
}

// ============================================================================
// 7. Unknown / Unsupported Profile Rejection (Unknown Never Promotes to Pass)
// ============================================================================

#[test]
fn unknown_profile_and_envelope_return_unsupported_never_pass() {
    let payload = json!({"hello": "mystery"});
    let unknown_product_env = json!({
        "envelope": ENVELOPE_VERSION,
        "product": "mystery-cloud-service",
        "format": "mystery/v1",
        "schema_version": "1",
        "digest": payload_digest(&payload),
        "signature_suite": "ed25519",
        "payload": payload
    });
    let r = verify_envelope_value(&unknown_product_env, "mystery.json");
    assert_eq!(r.depth, VerificationDepth::Unsupported);
    assert_eq!(r.profile, "unsupported");
    assert_eq!(r.envelope_digest_verified, Some(true));
    assert_eq!(r.exit_code(), 3);
    assert!(!r.depth.is_ok());

    // Unsupported envelope version -> Unsupported (exit 3)
    let future_env = json!({
        "envelope": "geometer.envelope/99",
        "product": "agents",
        "format": "geometer.evidence-pack",
        "schema_version": "1",
        "digest": payload_digest(&json!({})),
        "signature_suite": "ed25519",
        "payload": {}
    });
    let rf = verify_envelope_value(&future_env, "future.json");
    assert_eq!(rf.depth, VerificationDepth::Unsupported);
    assert_eq!(rf.exit_code(), 3);

    // Raw unrecognized JSON -> Unsupported (exit 3)
    let rr = verify_envelope_bytes(br#"{"arbitrary":"unrecognized"}"#);
    assert_eq!(rr.depth, VerificationDepth::Unsupported);
    assert_eq!(rr.exit_code(), 3);
}

// ============================================================================
// 8. CLI Integration: `geo-verify verify-envelope` & enriched `geo-verify inspect`
// ============================================================================

#[test]
fn cli_verify_envelope_and_inspect_report_depths_and_exit_codes() {
    let dir = tempdir("cli-profiles");

    // 1. Valid cryptographically signed Memory receipt envelope -> exit 0, cryptographic_verified
    let (sk, pk_hex, _) = signing_key(0x55);
    let receipt = sign_memory_receipt(
        &sk,
        &pk_hex,
        json!({
            "schema_version": "geometer-memory-attest/1",
            "kind": "context_receipt",
            "receipt_id": "rcpt_cli_1",
            "tenant_id": "tenant_cli",
            "memory_snapshot_id": sha256_hex_str("ms"),
            "taxonomy_snapshot_id": sha256_hex_str("ts"),
            "query_digest": sha256_hex_str("qd"),
            "facts": []
        }),
    );
    let valid_env = wrap(
        Product::Memory,
        "context_receipt",
        "geometer-memory-attest/1",
        SignatureSuite::Ed25519,
        receipt,
    );
    let valid_path = dir.join("memory.envelope.json");
    std::fs::write(&valid_path, serde_json::to_string_pretty(&valid_env).unwrap()).unwrap();

    let (code, out, err) = geo_verify(&["verify-envelope", valid_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["valid"], true);
    assert_eq!(v["profile"], "memory");
    assert_eq!(v["verification_depth"], "cryptographic_verified");
    assert_eq!(v["envelope_digest_verified"], true);

    // Enriched `geo-verify inspect` also reports profile + verification_depth
    let (code, out, err) = geo_verify(&["inspect", valid_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let vi: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(vi["profile"], "memory");
    assert_eq!(vi["verification_depth"], "cryptographic_verified");

    // 2. Tampered digest -> exit 1, invalid
    let mut tampered = valid_env;
    tampered["payload"]["payload"]["tenant_id"] = json!("tampered");
    let tampered_path = dir.join("tampered.envelope.json");
    std::fs::write(&tampered_path, serde_json::to_string_pretty(&tampered).unwrap()).unwrap();
    let (code, out, _) = geo_verify(&["verify-envelope", tampered_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 1, "{out}");
    let vt: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(vt["valid"], false);
    assert_eq!(vt["verification_depth"], "invalid");
    assert_eq!(vt["envelope_digest_verified"], false);

    // 3. Unknown profile -> exit 3, unsupported
    let unk_payload = json!({"x": 1});
    let unk_env = json!({
        "envelope": ENVELOPE_VERSION,
        "product": "unknown-product",
        "format": "x/1",
        "schema_version": "1",
        "digest": payload_digest(&unk_payload),
        "signature_suite": "ed25519",
        "payload": unk_payload
    });
    let unk_path = dir.join("unknown.envelope.json");
    std::fs::write(&unk_path, serde_json::to_string_pretty(&unk_env).unwrap()).unwrap();
    let (code, out, _) = geo_verify(&["verify-envelope", unk_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 3, "{out}");
    let vu: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(vu["valid"], false);
    assert_eq!(vu["verification_depth"], "unsupported");

    let _ = std::fs::remove_dir_all(&dir);
}
