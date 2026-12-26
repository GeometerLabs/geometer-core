//! Offline verification of ADR-0072 hardware-inspired authority primitives:
//!
//! 1. **Call-bound hardware approval assertions ([`verify_hardware_approval_offline`]):**
//!    Verifies `HardwareApprovalAssertion` records (`Ed25519Key` and `WebauthnEd25519`
//!    cryptographically via `ed25519-dalek`; `WebauthnEs256` structurally with explicit
//!    `StructuralOnly` depth because `geo-verify` intentionally keeps zero extra crypto
//!    dependencies beyond `ed25519-dalek` and `ml-dsa`).
//! 2. **Three-stage decision receipts ([`verify_stage_receipt`] &
//!    [`verify_envelope_decision_stages`]):**
//!    Enforces strict epistemic separation across Stage 1 (`observed_inputs` & freshness),
//!    Stage 2 (`authorized_decision` & charter/fallback binding), and Stage 3
//!    (`confirmed_effect` against the authoritative `system_of_record`).
//!
//! Zero network, zero database, zero async runtime, zero extra crate dependencies.

use crate::verify_sig;
use geo_contracts::{Digest, HardwareApprovalAssertion, HardwareAuthSuite, KernelVerdict, StageReceipt};
use serde_json::Value;
use sha2::Digest as _;

/// Fixed domain prefix matching `geo-rules::primitives::hardware_approval::HW_APPROVAL_DOMAIN`.
pub const HW_APPROVAL_DOMAIN: &[u8] = b"geo-hw-approval/1\n";

/// Offline verification depth for a [`HardwareApprovalAssertion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareApprovalStatus {
    /// Structure, challenge binding, RP-ID/flags (if WebAuthn), and cryptographic signature
    /// all verified offline.
    CryptographicVerified,
    /// Structure, key_id, challenge binding, and WebAuthn UP/UV/RP-ID flags verified offline,
    /// but the signature suite (e.g. `webauthn_es256` P-256) requires a P-256 verifier
    /// (`geo-guard` / HSM) for cryptographic signature check. Never promoted to verified.
    StructuralOnly,
    /// Tampered challenge, mismatched key_id, missing UP/UV bit, bad RP-ID, or invalid signature.
    Invalid,
}

/// Detailed offline verification outcome for a [`HardwareApprovalAssertion`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardwareApprovalCheck {
    pub status: HardwareApprovalStatus,
    pub checks_passed: Vec<String>,
    pub errors: Vec<String>,
    pub notes: Vec<String>,
}

/// URL-safe base64 without padding (RFC 4648 §5) for matching `clientDataJSON.challenge`.
fn b64url_no_pad(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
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

fn check_webauthn_fields(
    auth_data: &[u8],
    client_data: &[u8],
    expected_challenge: &Digest,
    expected_rp_id: Option<&str>,
    require_uv: bool,
    checks_passed: &mut Vec<String>,
) -> Result<Vec<u8>, String> {
    if auth_data.len() < 37 {
        return Err(format!("authenticatorData too short ({} bytes < 37)", auth_data.len()));
    }
    let flags = auth_data[32];
    if (flags & 0x01) == 0 {
        return Err("WebAuthn User Present (UP) bit is not set".into());
    }
    if require_uv && (flags & 0x04) == 0 {
        return Err("WebAuthn User Verified (UV) bit is required but not set".into());
    }
    if let Some(rp_id) = expected_rp_id {
        let expected_hash = sha2::Sha256::digest(rp_id.as_bytes());
        if &auth_data[0..32] != expected_hash.as_slice() {
            return Err(format!("WebAuthn rpIdHash does not match rp_id {rp_id:?}"));
        }
        checks_passed.push("webauthn_rpid_hash_matched".into());
    }

    let client: Value = serde_json::from_slice(client_data)
        .map_err(|e| format!("invalid clientDataJSON: {e}"))?;
    if client.get("type").and_then(Value::as_str) != Some("webauthn.get") {
        return Err("clientDataJSON.type must be \"webauthn.get\"".into());
    }
    let raw_challenge = hex::decode(
        expected_challenge
            .as_str()
            .strip_prefix("sha256:")
            .ok_or_else(|| "expected_challenge missing sha256: prefix".to_string())?,
    )
    .map_err(|_| "invalid hex in expected_challenge".to_string())?;
    if client.get("challenge").and_then(Value::as_str) != Some(b64url_no_pad(&raw_challenge).as_str()) {
        return Err("clientDataJSON.challenge does not match expected call challenge".into());
    }
    checks_passed.push("webauthn_client_data_challenge_matched".into());

    let client_hash = sha2::Sha256::digest(client_data);
    let mut signed = Vec::with_capacity(auth_data.len() + 32);
    signed.extend_from_slice(auth_data);
    signed.extend_from_slice(&client_hash);
    Ok(signed)
}

/// Verify a call-bound [`HardwareApprovalAssertion`] offline against `expected_challenge`.
pub fn verify_hardware_approval_offline(
    assertion: &HardwareApprovalAssertion,
    expected_challenge: &Digest,
    expected_rp_id: Option<&str>,
    require_uv: bool,
) -> HardwareApprovalCheck {
    let mut checks_passed = Vec::new();
    let mut errors = Vec::new();
    let mut notes = Vec::new();

    if &assertion.challenge_digest != expected_challenge {
        errors.push(format!(
            "challenge_digest mismatch: assertion carries {}, expected {}",
            assertion.challenge_digest, expected_challenge
        ));
        return HardwareApprovalCheck { status: HardwareApprovalStatus::Invalid, checks_passed, errors, notes };
    }
    checks_passed.push("challenge_digest_matched".into());

    let computed_kid = format!("key:{}", hex::encode(sha2::Sha256::digest(&assertion.public_key.0)));
    if assertion.key_id.as_str() != computed_kid {
        errors.push(format!(
            "key_id mismatch: declared {}, computed {computed_kid}",
            assertion.key_id
        ));
        return HardwareApprovalCheck { status: HardwareApprovalStatus::Invalid, checks_passed, errors, notes };
    }
    checks_passed.push("key_id_matches_public_key".into());

    match assertion.suite {
        HardwareAuthSuite::Ed25519Key => {
            if assertion.public_key.0.len() != 32 || assertion.signature.0.len() != 64 {
                errors.push("ed25519_key requires 32-byte public_key and 64-byte signature".into());
                return HardwareApprovalCheck { status: HardwareApprovalStatus::Invalid, checks_passed, errors, notes };
            }
            if require_uv && !assertion.user_verified {
                errors.push("ed25519_key assertion requires user_verified == true".into());
                return HardwareApprovalCheck { status: HardwareApprovalStatus::Invalid, checks_passed, errors, notes };
            }
            let Ok(raw_challenge) = hex::decode(expected_challenge.as_str().trim_start_matches("sha256:")) else {
                errors.push("malformed expected_challenge hex".into());
                return HardwareApprovalCheck { status: HardwareApprovalStatus::Invalid, checks_passed, errors, notes };
            };
            let mut msg = Vec::with_capacity(HW_APPROVAL_DOMAIN.len() + raw_challenge.len());
            msg.extend_from_slice(HW_APPROVAL_DOMAIN);
            msg.extend_from_slice(&raw_challenge);
            if verify_sig(&hex::encode(&assertion.public_key.0), &msg, &hex::encode(&assertion.signature.0)) {
                checks_passed.push("ed25519_signature_verified".into());
                HardwareApprovalCheck {
                    status: HardwareApprovalStatus::CryptographicVerified,
                    checks_passed,
                    errors,
                    notes,
                }
            } else {
                errors.push("ed25519 hardware approval signature did not verify".into());
                HardwareApprovalCheck { status: HardwareApprovalStatus::Invalid, checks_passed, errors, notes }
            }
        }
        HardwareAuthSuite::WebauthnEd25519 => {
            let (Some(ad), Some(cd)) = (&assertion.authenticator_data, &assertion.client_data_json) else {
                errors.push("webauthn_ed25519 requires authenticator_data and client_data_json".into());
                return HardwareApprovalCheck { status: HardwareApprovalStatus::Invalid, checks_passed, errors, notes };
            };
            if assertion.public_key.0.len() != 32 || assertion.signature.0.len() != 64 {
                errors.push("webauthn_ed25519 requires 32-byte public_key and 64-byte signature".into());
                return HardwareApprovalCheck { status: HardwareApprovalStatus::Invalid, checks_passed, errors, notes };
            }
            let rp = expected_rp_id.or(assertion.rp_id.as_deref());
            match check_webauthn_fields(&ad.0, &cd.0, expected_challenge, rp, require_uv, &mut checks_passed) {
                Ok(msg) => {
                    if verify_sig(&hex::encode(&assertion.public_key.0), &msg, &hex::encode(&assertion.signature.0)) {
                        checks_passed.push("webauthn_ed25519_signature_verified".into());
                        HardwareApprovalCheck {
                            status: HardwareApprovalStatus::CryptographicVerified,
                            checks_passed,
                            errors,
                            notes,
                        }
                    } else {
                        errors.push("webauthn_ed25519 signature did not verify".into());
                        HardwareApprovalCheck { status: HardwareApprovalStatus::Invalid, checks_passed, errors, notes }
                    }
                }
                Err(e) => {
                    errors.push(e);
                    HardwareApprovalCheck { status: HardwareApprovalStatus::Invalid, checks_passed, errors, notes }
                }
            }
        }
        HardwareAuthSuite::WebauthnEs256 => {
            let (Some(ad), Some(cd)) = (&assertion.authenticator_data, &assertion.client_data_json) else {
                errors.push("webauthn_es256 requires authenticator_data and client_data_json".into());
                return HardwareApprovalCheck { status: HardwareApprovalStatus::Invalid, checks_passed, errors, notes };
            };
            if assertion.public_key.0.len() != 65 || assertion.public_key.0[0] != 0x04 {
                errors.push("webauthn_es256 public_key must be a 65-byte uncompressed SEC1 P-256 point".into());
                return HardwareApprovalCheck { status: HardwareApprovalStatus::Invalid, checks_passed, errors, notes };
            }
            if assertion.signature.0.len() < 8 || assertion.signature.0.len() > 72 {
                errors.push("webauthn_es256 DER signature length is out of ASN.1 range".into());
                return HardwareApprovalCheck { status: HardwareApprovalStatus::Invalid, checks_passed, errors, notes };
            }
            let rp = expected_rp_id.or(assertion.rp_id.as_deref());
            match check_webauthn_fields(&ad.0, &cd.0, expected_challenge, rp, require_uv, &mut checks_passed) {
                Ok(_) => {
                    notes.push(
                        "webauthn_es256 structural, challenge, and RP-ID bindings verified; cryptographic P-256 verification runs in geo-guard (ring) and is not promoted to cryptographic_verified in minimal geo-verify".into(),
                    );
                    HardwareApprovalCheck {
                        status: HardwareApprovalStatus::StructuralOnly,
                        checks_passed,
                        errors,
                        notes,
                    }
                }
                Err(e) => {
                    errors.push(e);
                    HardwareApprovalCheck { status: HardwareApprovalStatus::Invalid, checks_passed, errors, notes }
                }
            }
        }
    }
}

/// Offline validation result for a three-stage [`StageReceipt`] or `decision_stages` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageReceiptCheck {
    pub valid: bool,
    pub checks_passed: Vec<String>,
    pub errors: Vec<String>,
}

/// Verify three-stage invariants on a typed `geo/2` [`StageReceipt`].
///
/// Enforces:
/// 1. Stage 1 (`freshness_ok == false`) MUST NEVER coexist with `authorized_outcome == Allow`.
/// 2. Stage 2 (`authorized_outcome == SimplexFallback`) MUST name a non-empty `fallback_target`.
/// 3. Stage 3 (`confirmed_effect_status`):
///    - Must be one of `"confirmed"`, `"unconfirmed"`, `"discrepancy"`, `"not_dispatched"`.
///    - Non-`Allow` decisions MUST NOT claim `"confirmed"`.
///    - `"confirmed"` MUST carry a `confirmed_receipt_digest`.
///    - If `require_g4_confirmed` is true, `confirmed_effect_status` MUST be `"confirmed"`.
pub fn verify_stage_receipt(receipt: &StageReceipt, require_g4_confirmed: bool) -> StageReceiptCheck {
    let mut checks_passed = Vec::new();
    let mut errors = Vec::new();

    if !receipt.freshness_ok && receipt.authorized_outcome == KernelVerdict::Allow {
        errors.push("stage invariant violated: authorized_outcome is allow while freshness_ok is false".into());
    } else {
        checks_passed.push("stage1_freshness_consistent_with_decision".into());
    }

    if receipt.authorized_outcome == KernelVerdict::SimplexFallback
        && receipt.fallback_target.as_deref().is_none_or(|t| t.trim().is_empty())
    {
        errors.push("stage invariant violated: simplex_fallback decision missing fallback_target".into());
    } else {
        checks_passed.push("stage2_decision_binding_valid".into());
    }

    let status = receipt.confirmed_effect_status.as_str();
    if !matches!(status, "confirmed" | "unconfirmed" | "discrepancy" | "not_dispatched") {
        errors.push(format!("invalid confirmed_effect_status {status:?}"));
    } else {
        if receipt.authorized_outcome != KernelVerdict::Allow && status == "confirmed" {
            errors.push("stage invariant violated: non-allowed decision cannot claim confirmed effect".into());
        }
        if status == "confirmed" && receipt.confirmed_receipt_digest.is_none() {
            errors.push("stage invariant violated: confirmed effect missing confirmed_receipt_digest".into());
        }
        if require_g4_confirmed && status != "confirmed" {
            errors.push(format!(
                "G4 reconciliation invariant violated: confirmed_effect_status is {status:?}, expected \"confirmed\""
            ));
        }
        if errors.is_empty() {
            checks_passed.push("stage3_confirmation_consistent".into());
        }
    }

    StageReceiptCheck {
        valid: errors.is_empty(),
        checks_passed,
        errors,
    }
}

/// Validate an optional `decision_stages` JSON block inside a `geometer.envelope/1` artifact.
pub fn verify_envelope_decision_stages(envelope: &Value) -> Option<StageReceiptCheck> {
    let stages = envelope.get("decision_stages")?;
    let mut checks_passed = Vec::new();
    let mut errors = Vec::new();

    let Some(obj) = stages.as_object() else {
        return Some(StageReceiptCheck {
            valid: false,
            checks_passed,
            errors: vec!["decision_stages must be a JSON object".into()],
        });
    };

    let obs = obj.get("observed_inputs").and_then(Value::as_object);
    let auth = obj.get("authorized_decision").and_then(Value::as_object);
    let conf = obj.get("confirmed_effect").and_then(Value::as_object);

    let Some(obs) = obs else {
        errors.push("decision_stages missing required object \"observed_inputs\"".into());
        return Some(StageReceiptCheck { valid: false, checks_passed, errors });
    };
    let Some(auth) = auth else {
        errors.push("decision_stages missing required object \"authorized_decision\"".into());
        return Some(StageReceiptCheck { valid: false, checks_passed, errors });
    };

    // Stage 1: observed_inputs
    match obs.get("digest").and_then(Value::as_str).and_then(Digest::parse) {
        Some(_) => checks_passed.push("decision_stages_observed_inputs_digest_format".into()),
        None => errors.push("decision_stages.observed_inputs.digest must be a valid sha256 digest".into()),
    }
    let freshness_ok = obs.get("freshness_verified").and_then(Value::as_bool);
    let Some(freshness_ok) = freshness_ok else {
        errors.push("decision_stages.observed_inputs.freshness_verified must be a boolean".into());
        return Some(StageReceiptCheck { valid: false, checks_passed, errors });
    };

    // Stage 2: authorized_decision
    let outcome = auth.get("outcome").and_then(Value::as_str).unwrap_or("");
    if !matches!(outcome, "allow" | "deny" | "hold" | "simplex_fallback" | "unknown") {
        errors.push(format!("decision_stages.authorized_decision.outcome {outcome:?} is invalid"));
    }
    if !freshness_ok && outcome == "allow" {
        errors.push("decision_stages violates honesty invariant: freshness_verified=false with outcome=\"allow\"".into());
    }
    if outcome == "simplex_fallback"
        && auth.get("fallback_target").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty())
    {
        errors.push("decision_stages.authorized_decision outcome=\"simplex_fallback\" requires fallback_target".into());
    }
    let stage_charter = auth.get("charter_digest").and_then(Value::as_str);
    if stage_charter.and_then(Digest::parse).is_none() {
        errors.push("decision_stages.authorized_decision.charter_digest must be a valid sha256 digest".into());
    } else if let Some(env_charter) = envelope.pointer("/charter/digest").and_then(Value::as_str)
        && stage_charter != Some(env_charter)
    {
        errors.push("decision_stages.authorized_decision.charter_digest does not match envelope charter.digest".into());
    } else {
        checks_passed.push("decision_stages_authorized_decision_bound".into());
    }

    // Stage 3: confirmed_effect (required for G4)
    let is_g4 = envelope.get("assurance_level").and_then(Value::as_str) == Some("G4");
    match conf {
        Some(c) => {
            let st = c.get("status").and_then(Value::as_str).unwrap_or("");
            if !matches!(st, "confirmed" | "unconfirmed" | "discrepancy" | "not_dispatched") {
                errors.push(format!("decision_stages.confirmed_effect.status {st:?} is invalid"));
            } else {
                if outcome != "allow" && st == "confirmed" {
                    errors.push("decision_stages violates invariant: non-allow outcome cannot have confirmed effect".into());
                }
                if st == "confirmed"
                    && c.get("receipt_digest").and_then(Value::as_str).and_then(Digest::parse).is_none()
                {
                    errors.push("decision_stages.confirmed_effect status=\"confirmed\" requires valid receipt_digest".into());
                }
                if is_g4 && st != "confirmed" {
                    errors.push(format!("G4 envelope requires decision_stages.confirmed_effect.status=\"confirmed\", got {st:?}"));
                }
                if errors.is_empty() {
                    checks_passed.push("decision_stages_confirmed_effect_consistent".into());
                }
            }
        }
        None if is_g4 => {
            errors.push("G4 envelope with decision_stages requires confirmed_effect".into());
        }
        None => {}
    }

    Some(StageReceiptCheck {
        valid: errors.is_empty(),
        checks_passed,
        errors,
    })
}
