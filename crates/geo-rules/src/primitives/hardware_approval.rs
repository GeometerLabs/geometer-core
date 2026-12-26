//! Zero-manufacturing "Geometer Key" canonical challenges and WebAuthn/Passkey structural
//! validation (ADR-0072 §6.6).
//!
//! # Hardware Analogy (`Geometer Key` / Physical Consent Device)
//!
//! Modern laptops, smartphones, and FIDO2 security keys (YubiKeys, Apple Secure Enclave,
//! Android StrongBox, Windows Hello TPM) already ship hardware-backed signing keys gated
//! by physical user presence / biometric verification.
//!
//! This pure Layer-0 module provides the shared, dependency-free contract used by:
//! - `geo-guard` (to issue challenges via `GET /admin/approvals/{id}/challenge` and verify
//!   WebAuthn ES256 / Ed25519 cryptographic signatures on `POST /admin/approvals/{id}/approve`),
//! - `geo-verify` (to verify offline `Ed25519Key` and `WebauthnEd25519` assertions and
//!   check `WebauthnEs256` structural binding without adding external crates), and
//! - `geo-workspace` / CLI tooling (to construct deterministic challenges).
//!
//! # Domain Separation
//!
//! Every hardware approval assertion binds:
//! ```text
//! "geo-hw-approval/1\n" || canonical_json({
//!   "approval_id": "<id>",
//!   "call_digest": "sha256:...",
//!   "charter_or_policy_digest": "sha256:...",
//!   "expires_at_ms": "<u64>",
//!   "lease_id": "<optional id>",
//!   "tenant": "<id>"
//! })
//! ```
//! preventing assertion replay across tenants, policies, calls, leases, or approval IDs.

use geo_contracts::json::{Json, parse as parse_json, to_canonical};
use geo_contracts::{Digest, HardwareApprovalAssertion, HardwareAuthSuite, Id};
use std::collections::BTreeMap;

/// Fixed domain prefix for call-bound hardware approval challenges.
pub const HW_APPROVAL_DOMAIN: &[u8] = b"geo-hw-approval/1\n";

/// Minimum length of a WebAuthn `authenticatorData` buffer:
/// 32-byte `rpIdHash` + 1-byte `flags` + 4-byte big-endian `signCount`.
pub const WEBAUTHN_MIN_AUTH_DATA_LEN: usize = 37;

/// WebAuthn `authenticatorData` flag bit 0: User Present (`UP`).
pub const WEBAUTHN_FLAG_UP: u8 = 0x01;
/// WebAuthn `authenticatorData` flag bit 2: User Verified (`UV`, biometric/PIN).
pub const WEBAUTHN_FLAG_UV: u8 = 0x04;

/// Parsed fields extracted from a WebAuthn assertion (`authenticatorData` + `clientDataJSON`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebAuthnParsed {
    pub rp_id_hash: [u8; 32],
    pub flags: u8,
    pub sign_count: u32,
    pub user_present: bool,
    pub user_verified: bool,
    pub client_type: String,
    pub client_challenge: String,
    pub client_origin: String,
}

/// Compute the deterministic, domain-separated SHA-256 approval challenge digest binding
/// tenant, charter/policy, exact call digest, optional lease id, approval id, and expiry.
pub fn approval_challenge_digest(
    tenant: &Id,
    charter_or_policy_digest: &Digest,
    call_digest: &Digest,
    lease_id: Option<&Id>,
    approval_id: &Id,
    expires_at_ms: u64,
) -> Digest {
    let mut obj = BTreeMap::new();
    obj.insert("approval_id".into(), Json::Str(approval_id.to_string()));
    obj.insert("call_digest".into(), Json::Str(call_digest.to_string()));
    obj.insert("charter_or_policy_digest".into(), Json::Str(charter_or_policy_digest.to_string()));
    obj.insert("expires_at_ms".into(), Json::Str(expires_at_ms.to_string()));
    if let Some(lid) = lease_id {
        obj.insert("lease_id".into(), Json::Str(lid.to_string()));
    }
    obj.insert("tenant".into(), Json::Str(tenant.to_string()));
    let canonical = to_canonical(&Json::Obj(obj));
    let mut msg = Vec::with_capacity(HW_APPROVAL_DOMAIN.len() + canonical.len());
    msg.extend_from_slice(HW_APPROVAL_DOMAIN);
    msg.extend_from_slice(&canonical);
    Digest::of(&msg)
}

/// Decode a `"sha256:<64-lowercase-hex>"` [`Digest`] into its raw 32-byte array.
pub fn decode_digest_hex(d: &Digest) -> Option<[u8; 32]> {
    let hex_str = d.as_str().strip_prefix("sha256:")?;
    if hex_str.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let bytes = hex_str.as_bytes();
    for i in 0..32 {
        let hi = hex_nibble(bytes[2 * i])?;
        let lo = hex_nibble(bytes[2 * i + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

/// Pure, dependency-free RFC 4648 URL-safe base64 encoder without padding (`base64url`).
/// Used to match WebAuthn `clientDataJSON.challenge` against a raw 32-byte challenge digest.
pub fn base64url_no_pad(input: &[u8]) -> String {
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

/// Build the exact signed WebAuthn verification buffer:
/// `authenticatorData || SHA-256(clientDataJSON)`.
///
/// Reused verbatim by `geo-guard` (`ring` ES256 / `ed25519-dalek`) and `geo-verify`
/// (`ed25519-dalek`).
pub fn webauthn_signing_message(authenticator_data: &[u8], client_data_json: &[u8]) -> Vec<u8> {
    let client_hash = decode_digest_hex(&Digest::of(client_data_json))
        .expect("Digest::of always produces valid sha256 hex");
    let mut msg = Vec::with_capacity(authenticator_data.len() + 32);
    msg.extend_from_slice(authenticator_data);
    msg.extend_from_slice(&client_hash);
    msg
}

/// Parse and validate WebAuthn `authenticatorData` and `clientDataJSON` bindings:
/// - `authenticatorData.len() >= 37`
/// - `UP` (User Present) flag MUST be set; if `require_uv` is true, `UV` MUST also be set
/// - If `expected_rp_id` is provided, `rpIdHash == SHA-256(expected_rp_id)`
/// - `clientDataJSON.type == "webauthn.get"`
/// - `clientDataJSON.challenge == base64url_no_pad(raw_32_bytes(expected_challenge))`
/// - `clientDataJSON.origin` is non-empty
pub fn parse_and_check_webauthn_binding(
    authenticator_data: &[u8],
    client_data_json: &[u8],
    expected_challenge: &Digest,
    expected_rp_id: Option<&str>,
    require_uv: bool,
) -> Result<WebAuthnParsed, String> {
    if authenticator_data.len() < WEBAUTHN_MIN_AUTH_DATA_LEN {
        return Err(format!(
            "WebAuthn authenticatorData too short ({} bytes < {WEBAUTHN_MIN_AUTH_DATA_LEN})",
            authenticator_data.len()
        ));
    }
    let mut rp_id_hash = [0u8; 32];
    rp_id_hash.copy_from_slice(&authenticator_data[0..32]);
    let flags = authenticator_data[32];
    let sign_count = u32::from_be_bytes([
        authenticator_data[33],
        authenticator_data[34],
        authenticator_data[35],
        authenticator_data[36],
    ]);
    let user_present = (flags & WEBAUTHN_FLAG_UP) != 0;
    let user_verified = (flags & WEBAUTHN_FLAG_UV) != 0;

    if !user_present {
        return Err("WebAuthn assertion missing User Present (UP) flag".into());
    }
    if require_uv && !user_verified {
        return Err("WebAuthn assertion missing required User Verified (UV) flag".into());
    }
    if let Some(rp_id) = expected_rp_id {
        let expected_hash = decode_digest_hex(&Digest::of(rp_id.as_bytes()))
            .ok_or_else(|| "failed to hash expected rp_id".to_string())?;
        if rp_id_hash != expected_hash {
            return Err(format!("WebAuthn rpIdHash does not match expected rp_id {rp_id:?}"));
        }
    }

    let parsed = parse_json(client_data_json)
        .map_err(|e| format!("WebAuthn clientDataJSON is not valid JSON: {e}"))?;
    let Json::Obj(obj) = parsed else {
        return Err("WebAuthn clientDataJSON must be a JSON object".into());
    };
    let get_str = |k: &str| -> Result<String, String> {
        match obj.get(k) {
            Some(Json::Str(s)) if !s.trim().is_empty() => Ok(s.clone()),
            _ => Err(format!("WebAuthn clientDataJSON missing non-empty string field {k:?}")),
        }
    };
    let client_type = get_str("type")?;
    if client_type != "webauthn.get" {
        return Err(format!("WebAuthn clientDataJSON type must be \"webauthn.get\", got {client_type:?}"));
    }
    let client_challenge = get_str("challenge")?;
    let client_origin = get_str("origin")?;

    let raw_challenge = decode_digest_hex(expected_challenge)
        .ok_or_else(|| format!("invalid expected challenge digest {}", expected_challenge))?;
    let expected_b64 = base64url_no_pad(&raw_challenge);
    if client_challenge != expected_b64 {
        return Err("WebAuthn clientDataJSON.challenge does not match the canonical call challenge".into());
    }

    Ok(WebAuthnParsed {
        rp_id_hash,
        flags,
        sign_count,
        user_present,
        user_verified,
        client_type,
        client_challenge,
        client_origin,
    })
}

/// Validate structural invariants of a [`HardwareApprovalAssertion`] independent of the
/// underlying cryptographic signature verifier (which runs in `geo-guard` or `geo-verify`).
///
/// Checks:
/// - `assertion.challenge_digest == expected_challenge`
/// - `assertion.key_id == "key:" + sha256(public_key)` (key identity matches public key bytes)
/// - Suite-appropriate key/signature sizes and required WebAuthn fields (`authenticator_data`,
///   `client_data_json`, `UP`/`UV` flags, `rpIdHash`, and `clientDataJSON.challenge`).
///
/// Returns the exact message bytes that the suite's signature covers so callers never
/// duplicate message construction.
pub fn validate_assertion_structure(
    assertion: &HardwareApprovalAssertion,
    expected_challenge: &Digest,
    expected_rp_id: Option<&str>,
    require_uv: bool,
) -> Result<Vec<u8>, String> {
    if &assertion.challenge_digest != expected_challenge {
        return Err(format!(
            "hardware assertion challenge_digest {} does not match expected {}",
            assertion.challenge_digest, expected_challenge
        ));
    }
    if assertion.public_key.0.is_empty() {
        return Err("hardware assertion public_key is empty".into());
    }
    let pk_digest = Digest::of(&assertion.public_key.0);
    let expected_kid = format!(
        "key:{}",
        pk_digest.as_str().strip_prefix("sha256:").unwrap_or_default()
    );
    if assertion.key_id.as_str() != expected_kid {
        return Err(format!(
            "hardware assertion key_id {} does not match sha256(public_key) ({expected_kid})",
            assertion.key_id
        ));
    }

    match assertion.suite {
        HardwareAuthSuite::Ed25519Key => {
            if assertion.public_key.0.len() != 32 {
                return Err(format!(
                    "ed25519_key public_key must be 32 bytes, got {}",
                    assertion.public_key.0.len()
                ));
            }
            if assertion.signature.0.len() != 64 {
                return Err(format!(
                    "ed25519_key signature must be 64 bytes, got {}",
                    assertion.signature.0.len()
                ));
            }
            if require_uv && !assertion.user_verified {
                return Err("hardware assertion requires user_verified == true".into());
            }
            // Raw hardware Ed25519 key signs `HW_APPROVAL_DOMAIN || raw_32_byte_challenge`.
            let raw = decode_digest_hex(expected_challenge)
                .ok_or_else(|| "invalid expected challenge digest".to_string())?;
            let mut msg = Vec::with_capacity(HW_APPROVAL_DOMAIN.len() + 32);
            msg.extend_from_slice(HW_APPROVAL_DOMAIN);
            msg.extend_from_slice(&raw);
            Ok(msg)
        }
        HardwareAuthSuite::WebauthnEd25519 => {
            if assertion.public_key.0.len() != 32 {
                return Err(format!(
                    "webauthn_ed25519 public_key must be 32 bytes, got {}",
                    assertion.public_key.0.len()
                ));
            }
            if assertion.signature.0.len() != 64 {
                return Err(format!(
                    "webauthn_ed25519 signature must be 64 bytes, got {}",
                    assertion.signature.0.len()
                ));
            }
            let auth_data = assertion
                .authenticator_data
                .as_ref()
                .ok_or_else(|| "webauthn_ed25519 assertion missing authenticator_data".to_string())?;
            let client_data = assertion
                .client_data_json
                .as_ref()
                .ok_or_else(|| "webauthn_ed25519 assertion missing client_data_json".to_string())?;
            let rp = expected_rp_id.or(assertion.rp_id.as_deref());
            let parsed = parse_and_check_webauthn_binding(
                &auth_data.0,
                &client_data.0,
                expected_challenge,
                rp,
                require_uv,
            )?;
            if assertion.user_verified != parsed.user_verified {
                return Err("hardware assertion user_verified flag disagrees with authenticatorData UV bit".into());
            }
            Ok(webauthn_signing_message(&auth_data.0, &client_data.0))
        }
        HardwareAuthSuite::WebauthnEs256 => {
            // Uncompressed SEC1 P-256 point: 0x04 || X(32) || Y(32) = 65 bytes.
            if assertion.public_key.0.len() != 65 || assertion.public_key.0[0] != 0x04 {
                return Err(format!(
                    "webauthn_es256 public_key must be a 65-byte uncompressed SEC1 P-256 point (0x04||X||Y), got {} bytes",
                    assertion.public_key.0.len()
                ));
            }
            if assertion.signature.0.len() < 8 || assertion.signature.0.len() > 72 {
                return Err(format!(
                    "webauthn_es256 DER signature length {} is outside valid ASN.1 range (8..=72)",
                    assertion.signature.0.len()
                ));
            }
            let auth_data = assertion
                .authenticator_data
                .as_ref()
                .ok_or_else(|| "webauthn_es256 assertion missing authenticator_data".to_string())?;
            let client_data = assertion
                .client_data_json
                .as_ref()
                .ok_or_else(|| "webauthn_es256 assertion missing client_data_json".to_string())?;
            let rp = expected_rp_id.or(assertion.rp_id.as_deref());
            let parsed = parse_and_check_webauthn_binding(
                &auth_data.0,
                &client_data.0,
                expected_challenge,
                rp,
                require_uv,
            )?;
            if assertion.user_verified != parsed.user_verified {
                return Err("hardware assertion user_verified flag disagrees with authenticatorData UV bit".into());
            }
            Ok(webauthn_signing_message(&auth_data.0, &client_data.0))
        }
    }
}
