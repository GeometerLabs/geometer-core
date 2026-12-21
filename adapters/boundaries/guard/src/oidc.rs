//! OIDC JWT verification for approvers (ADR-0052 slice 19).
//!
//! Verifies signed JWTs (`RS256` via `webpki::ring` and `EdDSA` via `ed25519-dalek`) against configured JWKS or PEM
//! public keys with zero new dependencies. Extracts the configured claim (`email` or `sub`) so Guard maps it to an
//! approver in its directory and applies all existing role, scope, amount, and separation-of-duties checks.
//!
//! Security properties:
//! - Only `RS256` and `EdDSA` are accepted (`none`, `HS256`, etc. are always rejected).
//! - Signature is verified before claims are trusted.
//! - `iss`, `aud`, and `exp` are required and strictly checked (`nbf` checked when present).
//! - When `claim = "email"` and `email_verified` is explicitly `false`, the token is refused.

use crate::config::Oidc;
use base64::Engine as _;
use serde_json::Value as J;
use x509_parser::prelude::FromDer as _;

const MAX_JWT_BYTES: usize = 32 * 1024;
const OID_RSA: &str = "1.2.840.113549.1.1.1";
const OID_ED25519: &str = "1.3.101.112";

#[derive(Debug, Clone)]
pub enum OidcKey {
    Ed25519 { kid: Option<String>, pubkey: [u8; 32] },
    Rsa { kid: Option<String>, pkcs1_der: Vec<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JwtAlg {
    Rs256,
    EdDsa,
}

fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    if !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') || s.len() % 4 == 1 {
        return None;
    }
    let e = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let bytes = e.decode(s).ok()?;
    (e.encode(&bytes) == s).then_some(bytes)
}

fn der_len(len: usize, out: &mut Vec<u8>) {
    if len < 128 {
        out.push(len as u8);
    } else if len < 256 {
        out.push(0x81);
        out.push(len as u8);
    } else {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xff) as u8);
    }
}

fn der_unsigned_int(raw: &[u8]) -> Vec<u8> {
    let mut s = raw;
    while s.len() > 1 && s[0] == 0 {
        s = &s[1..];
    }
    let pad = usize::from(!s.is_empty() && (s[0] & 0x80) != 0);
    let mut out = Vec::with_capacity(2 + pad + s.len());
    out.push(0x02);
    der_len(pad + s.len(), &mut out);
    if pad == 1 {
        out.push(0x00);
    }
    out.extend_from_slice(s);
    out
}

/// Encode RSA `(n, e)` big-endian unsigned bytes into PKCS#1 `RSAPublicKey` DER.
pub fn rsa_jwk_to_pkcs1_der(n: &[u8], e: &[u8]) -> Option<Vec<u8>> {
    if n.is_empty() || e.is_empty() {
        return None;
    }
    let n_der = der_unsigned_int(n);
    let e_der = der_unsigned_int(e);
    let body_len = n_der.len() + e_der.len();
    let mut out = Vec::with_capacity(4 + body_len);
    out.push(0x30);
    der_len(body_len, &mut out);
    out.extend_from_slice(&n_der);
    out.extend_from_slice(&e_der);
    Some(out)
}

/// Parse public keys from a JWKS JSON string (`{"keys": [...]}`).
pub fn parse_jwks(text: &str) -> Result<Vec<OidcKey>, String> {
    let v: J = serde_json::from_str(text).map_err(|e| format!("invalid JWKS JSON: {e}"))?;
    let arr = v.get("keys").and_then(J::as_array).ok_or_else(|| "JWKS missing \"keys\" array".to_string())?;
    let mut keys = Vec::new();
    for item in arr {
        let Some(obj) = item.as_object() else { continue };
        // Skip encryption-only keys (`use: "enc"`).
        if obj.get("use").and_then(J::as_str).is_some_and(|u| u != "sig") {
            continue;
        }
        let kid = obj.get("kid").and_then(J::as_str).map(str::to_string);
        match obj.get("kty").and_then(J::as_str) {
            Some("OKP") if obj.get("crv").and_then(J::as_str) == Some("Ed25519") => {
                if let Some(x) = obj.get("x").and_then(J::as_str).and_then(b64url_decode)
                    && let Ok(pubkey) = <[u8; 32]>::try_from(x.as_slice())
                {
                    keys.push(OidcKey::Ed25519 { kid, pubkey });
                }
            }
            Some("RSA") => {
                if let (Some(n), Some(e)) = (
                    obj.get("n").and_then(J::as_str).and_then(b64url_decode),
                    obj.get("e").and_then(J::as_str).and_then(b64url_decode),
                ) && let Some(pkcs1_der) = rsa_jwk_to_pkcs1_der(&n, &e)
                {
                    keys.push(OidcKey::Rsa { kid, pkcs1_der });
                }
            }
            _ => {}
        }
    }
    Ok(keys)
}

/// Parse one or more public keys from PEM (`-----BEGIN PUBLIC KEY-----` SPKI or `-----BEGIN RSA PUBLIC KEY-----`).
pub fn parse_pem_public_keys(pem_text: &str) -> Result<Vec<OidcKey>, String> {
    let mut keys = Vec::new();
    let mut label: Option<String> = None;
    let mut b64 = String::new();
    for raw_line in pem_text.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("-----BEGIN ").and_then(|s| s.strip_suffix("-----")) {
            label = Some(rest.to_string());
            b64.clear();
        } else if line.starts_with("-----END ") {
            if let Some(kind) = label.take() {
                let der = base64::engine::general_purpose::STANDARD
                    .decode(&b64)
                    .map_err(|e| format!("invalid PEM base64: {e}"))?;
                match kind.as_str() {
                    "RSA PUBLIC KEY" => {
                        keys.push(OidcKey::Rsa { kid: None, pkcs1_der: der });
                    }
                    "PUBLIC KEY" => {
                        let (_, spki) = x509_parser::x509::SubjectPublicKeyInfo::from_der(&der)
                            .map_err(|e| format!("invalid SPKI public key: {e}"))?;
                        let oid = spki.algorithm.algorithm.to_id_string();
                        let bits = spki.subject_public_key.as_ref();
                        if oid == OID_ED25519 {
                            let pubkey: [u8; 32] =
                                bits.try_into().map_err(|_| "Ed25519 SPKI key is not 32 bytes".to_string())?;
                            keys.push(OidcKey::Ed25519 { kid: None, pubkey });
                        } else if oid == OID_RSA {
                            keys.push(OidcKey::Rsa { kid: None, pkcs1_der: bits.to_vec() });
                        } else {
                            return Err(format!("unsupported public key algorithm OID {oid}"));
                        }
                    }
                    _ => {}
                }
            }
            b64.clear();
        } else if label.is_some() {
            b64.push_str(line);
        }
    }
    if keys.is_empty() {
        return Err("no supported RSA or Ed25519 public key found in PEM".into());
    }
    Ok(keys)
}

/// Load all configured verification keys from `[oidc]`.
pub fn load_keys(cfg: &Oidc) -> Result<Vec<OidcKey>, String> {
    let mut keys = Vec::new();
    if let Some(p) = &cfg.jwks_file {
        let text = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
        keys.extend(parse_jwks(&text)?);
    }
    if let Some(text) = &cfg.jwks_json {
        keys.extend(parse_jwks(text)?);
    }
    if let Some(p) = &cfg.public_key_file {
        let text = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
        keys.extend(parse_pem_public_keys(&text)?);
    }
    if let Some(text) = &cfg.public_key_pem {
        keys.extend(parse_pem_public_keys(text)?);
    }
    Ok(keys)
}

/// Verify an OIDC JWT against `cfg` at `now_s` (Unix seconds) and return the mapped approver identifier (`email` or `sub`).
pub fn verify_jwt(cfg: &Oidc, token: &str, now_s: u64) -> Result<String, String> {
    let keys = load_keys(cfg)?;
    verify_jwt_with_keys(cfg, &keys, token, now_s)
}

/// Verify a JWT using pre-loaded keys.
pub fn verify_jwt_with_keys(cfg: &Oidc, keys: &[OidcKey], token: &str, now_s: u64) -> Result<String, String> {
    if token.len() > MAX_JWT_BYTES {
        return Err("JWT is too long".into());
    }
    let parts: Vec<&str> = token.split('.').collect();
    let &[head_b64, body_b64, sig_b64] = parts.as_slice() else {
        return Err("token is not a three-part JWT".into());
    };
    let head_bytes = b64url_decode(head_b64).ok_or("JWT header is not valid base64url")?;
    let body_bytes = b64url_decode(body_b64).ok_or("JWT payload is not valid base64url")?;
    let sig_bytes = b64url_decode(sig_b64).ok_or("JWT signature is not valid base64url")?;

    let header: J = serde_json::from_slice(&head_bytes).map_err(|_| "JWT header is not JSON")?;
    let alg = match header.get("alg").and_then(J::as_str) {
        Some("RS256") => JwtAlg::Rs256,
        Some("EdDSA") => JwtAlg::EdDsa,
        Some(other) => return Err(format!("unsupported JWT alg {other:?} (only RS256 and EdDSA are accepted)")),
        None => return Err("JWT header missing alg".into()),
    };
    let kid = header.get("kid").and_then(J::as_str);

    let signing_input = format!("{head_b64}.{body_b64}");
    let verified = keys.iter().any(|k| match (&alg, k) {
        (JwtAlg::EdDsa, OidcKey::Ed25519 { kid: k_kid, pubkey }) => {
            if let (Some(want), Some(have)) = (kid, k_kid.as_deref())
                && want != have
            {
                return false;
            }
            let Ok(sig) = <[u8; 64]>::try_from(sig_bytes.as_slice()) else { return false };
            ed25519_dalek::VerifyingKey::from_bytes(pubkey)
                .is_ok_and(|vk| vk.verify_strict(signing_input.as_bytes(), &ed25519_dalek::Signature::from_bytes(&sig)).is_ok())
        }
        (JwtAlg::Rs256, OidcKey::Rsa { kid: k_kid, pkcs1_der }) => {
            if let (Some(want), Some(have)) = (kid, k_kid.as_deref())
                && want != have
            {
                return false;
            }
            webpki::ring::RSA_PKCS1_2048_8192_SHA256
                .verify_signature(pkcs1_der, signing_input.as_bytes(), &sig_bytes)
                .is_ok()
        }
        _ => false,
    });
    if !verified {
        return Err("JWT signature verification failed".into());
    }

    let claims: J = serde_json::from_slice(&body_bytes).map_err(|_| "JWT payload is not JSON")?;
    let obj = claims.as_object().ok_or("JWT payload is not a JSON object")?;

    // Issuer must match exactly.
    if obj.get("iss").and_then(J::as_str) != Some(cfg.issuer.as_str()) {
        return Err("JWT issuer does not match".into());
    }
    // Audience must match either a string or an element of an array.
    let aud_ok = match obj.get("aud") {
        Some(J::String(s)) => s == &cfg.audience,
        Some(J::Array(arr)) => arr.iter().any(|a| a.as_str() == Some(cfg.audience.as_str())),
        _ => false,
    };
    if !aud_ok {
        return Err("JWT audience does not match".into());
    }
    // `exp` is mandatory: tokens with no expiry are never accepted.
    let leeway = cfg.leeway_seconds.unwrap_or(60);
    let exp = obj.get("exp").and_then(J::as_u64).ok_or("JWT missing numeric exp claim")?;
    if now_s > exp.saturating_add(leeway) {
        return Err("JWT has expired".into());
    }
    if let Some(nbf) = obj.get("nbf") {
        let nbf = nbf.as_u64().ok_or("JWT nbf claim is not a positive integer")?;
        if now_s.saturating_add(leeway) < nbf {
            return Err("JWT is not valid yet (nbf)".into());
        }
    }

    let claim_name = cfg.claim_name();
    if claim_name == "email" && obj.get("email_verified").and_then(J::as_bool) == Some(false) {
        return Err("JWT email is not verified".into());
    }
    let subject = obj
        .get(claim_name)
        .and_then(J::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("JWT missing {claim_name:?} claim"))?;
    Ok(subject.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Signer as _;
    use serde_json::json;

    fn sign_eddsa_jwt(sk: &ed25519_dalek::SigningKey, kid: Option<&str>, claims: &J) -> String {
        let b = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let mut h = json!({"alg": "EdDSA", "typ": "JWT"});
        if let Some(k) = kid {
            h["kid"] = json!(k);
        }
        let head = b.encode(h.to_string().as_bytes());
        let body = b.encode(claims.to_string().as_bytes());
        let input = format!("{head}.{body}");
        let sig = b.encode(sk.sign(input.as_bytes()).to_bytes());
        format!("{input}.{sig}")
    }

    fn ed25519_jwks(sk: &ed25519_dalek::SigningKey, kid: &str) -> String {
        let b = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let x = b.encode(sk.verifying_key().to_bytes());
        json!({"keys": [{"kty": "OKP", "crv": "Ed25519", "use": "sig", "kid": kid, "x": x}]}).to_string()
    }

    #[test]
    fn eddsa_jwt_verifies_claims_and_rejects_bad_tokens() {
        let sk = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let other = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
        let now = 1_800_000_000u64;
        let cfg = Oidc {
            issuer: "https://idp.example.com".into(),
            audience: "geo-guard".into(),
            jwks_json: Some(ed25519_jwks(&sk, "k1")),
            claim: Some("email".into()),
            leeway_seconds: Some(30),
            ..Default::default()
        };

        let valid = sign_eddsa_jwt(
            &sk,
            Some("k1"),
            &json!({"iss": "https://idp.example.com", "aud": "geo-guard", "email": "alice@example.com", "email_verified": true, "exp": now + 300}),
        );
        assert_eq!(verify_jwt(&cfg, &valid, now).unwrap(), "alice@example.com");

        // Array audience also works.
        let arr_aud = sign_eddsa_jwt(
            &sk,
            Some("k1"),
            &json!({"iss": "https://idp.example.com", "aud": ["other", "geo-guard"], "email": "alice@example.com", "exp": now + 300}),
        );
        assert_eq!(verify_jwt(&cfg, &arr_aud, now).unwrap(), "alice@example.com");

        // Wrong key is refused.
        let wrong_key = sign_eddsa_jwt(
            &other,
            Some("k1"),
            &json!({"iss": "https://idp.example.com", "aud": "geo-guard", "email": "alice@example.com", "exp": now + 300}),
        );
        assert!(verify_jwt(&cfg, &wrong_key, now).is_err());

        // Expired token is refused.
        let expired = sign_eddsa_jwt(
            &sk,
            Some("k1"),
            &json!({"iss": "https://idp.example.com", "aud": "geo-guard", "email": "alice@example.com", "exp": now - 60}),
        );
        assert!(verify_jwt(&cfg, &expired, now).unwrap_err().contains("expired"));

        // Wrong issuer / audience refused.
        let wrong_iss = sign_eddsa_jwt(
            &sk,
            Some("k1"),
            &json!({"iss": "https://evil.example.com", "aud": "geo-guard", "email": "alice@example.com", "exp": now + 300}),
        );
        assert!(verify_jwt(&cfg, &wrong_iss, now).unwrap_err().contains("issuer"));

        let wrong_aud = sign_eddsa_jwt(
            &sk,
            Some("k1"),
            &json!({"iss": "https://idp.example.com", "aud": "other-app", "email": "alice@example.com", "exp": now + 300}),
        );
        assert!(verify_jwt(&cfg, &wrong_aud, now).unwrap_err().contains("audience"));

        // Unverified email refused.
        let unverified = sign_eddsa_jwt(
            &sk,
            Some("k1"),
            &json!({"iss": "https://idp.example.com", "aud": "geo-guard", "email": "alice@example.com", "email_verified": false, "exp": now + 300}),
        );
        assert!(verify_jwt(&cfg, &unverified, now).unwrap_err().contains("verified"));

        // alg: none refused.
        let b = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let none_jwt = format!(
            "{}.{}.",
            b.encode(br#"{"alg":"none"}"#),
            b.encode(br#"{"iss":"https://idp.example.com","aud":"geo-guard","email":"alice@example.com","exp":9999999999}"#)
        );
        assert!(verify_jwt(&cfg, &none_jwt, now).unwrap_err().contains("unsupported"));
    }

    #[test]
    fn ed25519_spki_pem_verifies_eddsa_jwt() {
        let sk = ed25519_dalek::SigningKey::from_bytes(&[11u8; 32]);
        // RFC 8410 Ed25519 SPKI DER prefix (12 bytes) + 32-byte public key.
        let mut spki = vec![0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];
        spki.extend_from_slice(&sk.verifying_key().to_bytes());
        let pem = format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
            base64::engine::general_purpose::STANDARD.encode(&spki)
        );
        let now = 1_800_000_000u64;
        let cfg = Oidc {
            issuer: "https://idp.example.com".into(),
            audience: "geo-guard".into(),
            public_key_pem: Some(pem),
            claim: Some("sub".into()),
            ..Default::default()
        };
        let tok = sign_eddsa_jwt(
            &sk,
            None,
            &json!({"iss": "https://idp.example.com", "aud": "geo-guard", "sub": "approver-42", "exp": now + 600}),
        );
        assert_eq!(verify_jwt(&cfg, &tok, now).unwrap(), "approver-42");
    }

    #[test]
    fn rs256_jwt_verifies_via_jwks_and_spki_pem_and_rejects_tamper_or_expiry() {
        // Throwaway 2048-bit RSA test vector (exp = 4_000_000_000).
        let jwt = "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCIsImtpZCI6InJzYS1rMSJ9.eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlLmNvbSIsImF1ZCI6Imdlby1ndWFyZCIsInN1YiI6InJzYS1hcHByb3ZlciIsImV4cCI6NDAwMDAwMDAwMH0.f-KUCGQ97oIzYPaGNOJMzViTFbGBFLaQeEpFX1m4_fgRtkcM399oAGmUmz2ZQqLjjd5UHwgJuClE1GO9yNDW4xzj7YY0VVDu_9kvvAYmC7Qq0UbVvMtnmkSzVg-BuLN_LqN-c63ZWPJhz6GC_HkpCAsMkZ_OjltXFtOP6j6N_F-urPsvLfJWzb0UTBTy7GGdV2R0Jw1Hk9gr3wheBX-xz-Fhn_Vod49c8gCXD4ggk-XwJRMLKXqn3rp1d4i9czTIhCZoWE5f2ca5h-DxlwzfL_HywzqAUQiJnJqCox38ScNhNWjgu0aH180AUHTaemRn-RrdvF3vKj5vOWILQ7nDAw";
        let n = "l8Ci73PGPQnvtk0ArnsgbszXfJpr4s6PVKPG_NEPGqTPg8HQOl-cN3h0Nfuzqa3NJFyKWkma36BxqQa_oumt4NoRiddCMr2hCoY3zLh2uf_r45YlbXsdnKk2XMPeJOAhOyou3GSATKF-upCx8ciXxTrtJYBCPJyL8GFvXtgZGg6bk9J5qcvdMR82I3Neeh0fxSUE4QLEBCzIw_Pl7ZYW3Pge12ZQl78yj6DUfuth1bepebBMMPHYJGlp0R066aaN9tjgJfvE2u42JTnX_SKTGMVmmr9wI2dxSe17BRih5QM7OfiquiZzppDuUFjO3oL2sMZjpLeuNjqMC1sc-CUrcw";
        let e = "AQAB";
        let pem = "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAl8Ci73PGPQnvtk0Arnsg\nbszXfJpr4s6PVKPG/NEPGqTPg8HQOl+cN3h0Nfuzqa3NJFyKWkma36BxqQa/oumt\n4NoRiddCMr2hCoY3zLh2uf/r45YlbXsdnKk2XMPeJOAhOyou3GSATKF+upCx8ciX\nxTrtJYBCPJyL8GFvXtgZGg6bk9J5qcvdMR82I3Neeh0fxSUE4QLEBCzIw/Pl7ZYW\n3Pge12ZQl78yj6DUfuth1bepebBMMPHYJGlp0R066aaN9tjgJfvE2u42JTnX/SKT\nGMVmmr9wI2dxSe17BRih5QM7OfiquiZzppDuUFjO3oL2sMZjpLeuNjqMC1sc+CUr\ncwIDAQAB\n-----END PUBLIC KEY-----\n";

        let jwks = json!({"keys": [{"kty": "RSA", "use": "sig", "alg": "RS256", "kid": "rsa-k1", "n": n, "e": e}]}).to_string();
        let cfg_jwks = Oidc {
            issuer: "https://idp.example.com".into(),
            audience: "geo-guard".into(),
            jwks_json: Some(jwks),
            claim: Some("sub".into()),
            ..Default::default()
        };
        assert_eq!(verify_jwt(&cfg_jwks, jwt, 1_800_000_000).unwrap(), "rsa-approver");
        // Expired after exp + leeway:
        assert!(verify_jwt(&cfg_jwks, jwt, 4_000_000_100).unwrap_err().contains("expired"));
        // Tampered signature:
        let mut tampered = jwt.to_string();
        tampered.pop();
        tampered.push('A');
        assert!(verify_jwt(&cfg_jwks, &tampered, 1_800_000_000).is_err());

        // Same JWT verified via SPKI PEM:
        let cfg_pem = Oidc {
            issuer: "https://idp.example.com".into(),
            audience: "geo-guard".into(),
            public_key_pem: Some(pem.into()),
            claim: Some("sub".into()),
            ..Default::default()
        };
        assert_eq!(verify_jwt(&cfg_pem, jwt, 1_800_000_000).unwrap(), "rsa-approver");
    }
}
