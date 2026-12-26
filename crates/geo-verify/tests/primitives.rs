//! Offline verification tests for ADR-0072 hardware approval assertions and
//! three-stage `StageReceipt` / `decision_stages` invariants in `geo-verify`.

use ed25519_dalek::{Signer, SigningKey};
use geo_contracts::{Bytes, Digest, HardwareApprovalAssertion, HardwareAuthSuite, Id, KernelVerdict, StageReceipt};
use geo_verify::primitives::{
    HW_APPROVAL_DOMAIN, HardwareApprovalStatus, verify_envelope_decision_stages,
    verify_hardware_approval_offline, verify_stage_receipt,
};
use serde_json::json;
use sha2::Digest as _;

fn b64url(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
    }
    out
}

#[test]
fn ed25519_and_webauthn_ed25519_hardware_approvals_verify_cryptographically_offline() {
    let sk = SigningKey::from_bytes(&[42u8; 32]);
    let pk = sk.verifying_key().to_bytes();
    let key_id = Id::new(format!("key:{}", hex::encode(sha2::Sha256::digest(pk)))).unwrap();
    let challenge = Digest::of(b"canonical-approval-challenge-1");
    let raw_challenge = hex::decode(challenge.as_str().strip_prefix("sha256:").unwrap()).unwrap();

    // 1. Raw Ed25519Key hardware approval
    let mut raw_msg = Vec::from(HW_APPROVAL_DOMAIN);
    raw_msg.extend_from_slice(&raw_challenge);
    let raw_sig = sk.sign(&raw_msg).to_bytes();
    let raw_assertion = HardwareApprovalAssertion {
        suite: HardwareAuthSuite::Ed25519Key,
        key_id: key_id.clone(),
        public_key: Bytes(pk.to_vec()),
        challenge_digest: challenge.clone(),
        authenticator_data: None,
        client_data_json: None,
        signature: Bytes(raw_sig.to_vec()),
        rp_id: None,
        user_verified: true,
        signed_at_ms: 100_000,
    };
    let res = verify_hardware_approval_offline(&raw_assertion, &challenge, None, true);
    assert_eq!(res.status, HardwareApprovalStatus::CryptographicVerified);

    // Tampered signature must fail.
    let mut bad = raw_assertion.clone();
    bad.signature.0[0] ^= 0xff;
    let res_bad = verify_hardware_approval_offline(&bad, &challenge, None, true);
    assert_eq!(res_bad.status, HardwareApprovalStatus::Invalid);

    // 2. WebAuthn Ed25519 assertion (authenticatorData || SHA-256(clientDataJSON))
    let rp_id = "approvals.geometer.dev";
    let mut auth_data = sha2::Sha256::digest(rp_id.as_bytes()).to_vec();
    auth_data.push(0x05); // UP | UV
    auth_data.extend_from_slice(&7u32.to_be_bytes());
    let client_data = format!(
        r#"{{"type":"webauthn.get","challenge":"{}","origin":"https://approvals.geometer.dev"}}"#,
        b64url(&raw_challenge)
    )
    .into_bytes();
    let mut wa_msg = auth_data.clone();
    wa_msg.extend_from_slice(&sha2::Sha256::digest(&client_data));
    let wa_sig = sk.sign(&wa_msg).to_bytes();

    let wa_assertion = HardwareApprovalAssertion {
        suite: HardwareAuthSuite::WebauthnEd25519,
        key_id,
        public_key: Bytes(pk.to_vec()),
        challenge_digest: challenge.clone(),
        authenticator_data: Some(Bytes(auth_data)),
        client_data_json: Some(Bytes(client_data)),
        signature: Bytes(wa_sig.to_vec()),
        rp_id: Some(rp_id.into()),
        user_verified: true,
        signed_at_ms: 101_000,
    };
    let wa_res = verify_hardware_approval_offline(&wa_assertion, &challenge, Some(rp_id), true);
    assert_eq!(wa_res.status, HardwareApprovalStatus::CryptographicVerified);
}

#[test]
fn webauthn_es256_reports_structural_only_and_never_promotes_to_cryptographic_verified() {
    let mut pk = vec![0x04u8];
    pk.extend_from_slice(&[1u8; 64]);
    let key_id = Id::new(format!("key:{}", hex::encode(sha2::Sha256::digest(&pk)))).unwrap();
    let challenge = Digest::of(b"es256-challenge");
    let raw_challenge = hex::decode(challenge.as_str().strip_prefix("sha256:").unwrap()).unwrap();
    let rp_id = "guard.local";
    let mut auth_data = sha2::Sha256::digest(rp_id.as_bytes()).to_vec();
    auth_data.push(0x05);
    auth_data.extend_from_slice(&1u32.to_be_bytes());
    let client_data = format!(
        r#"{{"type":"webauthn.get","challenge":"{}","origin":"https://guard.local"}}"#,
        b64url(&raw_challenge)
    )
    .into_bytes();

    let assertion = HardwareApprovalAssertion {
        suite: HardwareAuthSuite::WebauthnEs256,
        key_id,
        public_key: Bytes(pk),
        challenge_digest: challenge.clone(),
        authenticator_data: Some(Bytes(auth_data)),
        client_data_json: Some(Bytes(client_data)),
        signature: Bytes(vec![0x30, 0x06, 0x02, 0x01, 0x01, 0x02, 0x01, 0x01]),
        rp_id: Some(rp_id.into()),
        user_verified: true,
        signed_at_ms: 102_000,
    };
    let check = verify_hardware_approval_offline(&assertion, &challenge, Some(rp_id), true);
    assert_eq!(check.status, HardwareApprovalStatus::StructuralOnly);
    assert!(!check.notes.is_empty());
}

#[test]
fn stage_receipt_and_envelope_decision_stages_enforce_three_stage_invariants() {
    let valid_g4 = StageReceipt {
        observed_inputs_digest: Digest::of(b"inputs"),
        max_input_age_ms: Some(250),
        freshness_ok: true,
        authorized_outcome: KernelVerdict::Allow,
        charter_or_policy_digest: Digest::of(b"charter"),
        lease_id: Some(Id::new("lease-1").unwrap()),
        fallback_target: None,
        hardware_approval_verified: true,
        confirmed_effect_status: "confirmed".into(),
        confirmed_receipt_digest: Some(Digest::of(b"ledger-receipt")),
    };
    assert!(verify_stage_receipt(&valid_g4, true).valid);

    // Stale inputs with Allow must fail!
    let mut stale_allow = valid_g4.clone();
    stale_allow.freshness_ok = false;
    assert!(!verify_stage_receipt(&stale_allow, false).valid);

    // G4 requires confirmed status with receipt digest.
    let mut unconfirmed_g4 = valid_g4.clone();
    unconfirmed_g4.confirmed_effect_status = "unconfirmed".into();
    assert!(!verify_stage_receipt(&unconfirmed_g4, true).valid);

    // Envelope JSON decision_stages check catches charter digest mismatch & G4 gaps.
    let charter_digest = Digest::of(b"charter-a").to_string();
    let env_ok = json!({
        "assurance_level": "G4",
        "charter": { "digest": charter_digest },
        "decision_stages": {
            "observed_inputs": {
                "digest": Digest::of(b"obs").to_string(),
                "freshness_verified": true
            },
            "authorized_decision": {
                "outcome": "allow",
                "charter_digest": Digest::of(b"charter-a").to_string()
            },
            "confirmed_effect": {
                "status": "confirmed",
                "receipt_digest": Digest::of(b"rec").to_string()
            }
        }
    });
    assert!(verify_envelope_decision_stages(&env_ok).unwrap().valid);

    let env_bad = json!({
        "assurance_level": "G4",
        "charter": { "digest": Digest::of(b"charter-a").to_string() },
        "decision_stages": {
            "observed_inputs": {
                "digest": Digest::of(b"obs").to_string(),
                "freshness_verified": true
            },
            "authorized_decision": {
                "outcome": "allow",
                "charter_digest": Digest::of(b"charter-B").to_string()
            },
            "confirmed_effect": {
                "status": "unconfirmed"
            }
        }
    });
    let check_bad = verify_envelope_decision_stages(&env_bad).unwrap();
    assert!(!check_bad.valid);
    assert!(check_bad.errors.len() >= 2);
}
