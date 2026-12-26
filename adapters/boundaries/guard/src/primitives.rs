//! Guard runtime bridge for ADR-0072 hardware-inspired authority primitives.
//!
//! Wraps Layer-0 [`geo_rules::primitives::AuthorityKernel`] for live HTTP/MCP proxy
//! enforcement and adds production cryptographic verification for call-bound hardware
//! approval assertions (`WebAuthn ES256` P-256 via `webpki::ring`, plus `Ed25519Key`
//! and `WebAuthn Ed25519` via `ed25519-dalek`) with zero new crate dependencies.

use crate::config::PrimitivesConfig;
use geo_contracts::{
    Canon, Digest, FallbackMode, FallbackTrigger, FreshnessRule, HardwareApprovalAssertion,
    HardwareAuthSuite, Id, ProvenanceRule, ProvenanceTier, SequenceRule, SimplexFallback, Value,
    VerifiedRead,
};
use geo_rules::calls::lookup_arg;
use geo_rules::primitives::{
    AuthorityKernel, KernelPolicy, approval_challenge_digest, base64url_no_pad, decode_digest_hex,
    scalar_key_text, validate_assertion_structure,
};
use serde_json::{Value as J, json};
use std::collections::BTreeMap;

/// Parse a `ProvenanceTier` string from `guard.toml`.
pub fn parse_provenance_tier(s: &str) -> Result<ProvenanceTier, String> {
    match s {
        "untrusted_external" => Ok(ProvenanceTier::UntrustedExternal),
        "deterministic_rule" => Ok(ProvenanceTier::DeterministicRule),
        "human_approved" => Ok(ProvenanceTier::HumanApproved),
        "verified_sensor" => Ok(ProvenanceTier::VerifiedSensor),
        "system_of_record" => Ok(ProvenanceTier::SystemOfRecord),
        other => Err(format!("unknown provenance tier {other:?}")),
    }
}

/// Parse a `FallbackMode` string from `guard.toml`.
pub fn parse_fallback_mode(s: &str) -> Result<FallbackMode, String> {
    match s {
        "deterministic_handler" => Ok(FallbackMode::DeterministicHandler),
        "reduce_only" => Ok(FallbackMode::ReduceOnly),
        "read_only_fallback" => Ok(FallbackMode::ReadOnlyFallback),
        "reconcile_lookup" => Ok(FallbackMode::ReconcileLookup),
        other => Err(format!("unknown simplex fallback mode {other:?}")),
    }
}

/// Parse a `FallbackTrigger` string from `guard.toml`.
pub fn parse_fallback_trigger(s: &str) -> Result<FallbackTrigger, String> {
    match s {
        "unknown_outcome" => Ok(FallbackTrigger::UnknownOutcome),
        "boundary_breach" => Ok(FallbackTrigger::BoundaryBreach),
        "stale_context" => Ok(FallbackTrigger::StaleContext),
        "budget_exhausted" => Ok(FallbackTrigger::BudgetExhausted),
        "model_timeout" => Ok(FallbackTrigger::ModelTimeout),
        "category_revoked" => Ok(FallbackTrigger::CategoryRevoked),
        other => Err(format!("unknown simplex fallback trigger {other:?}")),
    }
}

/// Build a [`KernelPolicy`] from `guard.toml` `[primitives]` configuration and active bundle digest.
pub fn build_kernel_policy(
    tool: &Id,
    policy_digest: Digest,
    cfg: &PrimitivesConfig,
) -> Result<KernelPolicy, String> {
    let mut kp = KernelPolicy::new(policy_digest);
    if let Some(cap) = cfg.ring_capacity {
        kp.ring_capacity = cap.max(1);
    }
    kp.categories = cfg.categories.clone();

    for f in &cfg.freshness_rules {
        kp.freshness_rules.push(FreshnessRule {
            id: Id::new(f.id.clone()).map_err(|e| format!("freshness_rule {}: {e}", f.id))?,
            tool: tool.clone(),
            operation: f.operation.clone(),
            source_operation: f.source_operation.clone(),
            key_field: f.key_field.clone(),
            max_staleness_ms: f.max_staleness_ms,
            require_snapshot_match: f.require_snapshot_match,
            min_provenance: parse_provenance_tier(
                f.min_provenance.as_deref().unwrap_or("system_of_record"),
            )?,
        });
    }

    for p in &cfg.provenance_rules {
        kp.provenance_rules.push(ProvenanceRule {
            id: Id::new(p.id.clone()).map_err(|e| format!("provenance_rule {}: {e}", p.id))?,
            tool: tool.clone(),
            operation: p.operation.clone(),
            field: p.field.clone(),
            source_operation: p.source_operation.clone(),
            source_field: p.source_field.clone(),
            key_field: p.key_field.clone(),
            min_provenance: parse_provenance_tier(
                p.min_provenance.as_deref().unwrap_or("system_of_record"),
            )?,
            max_staleness_ms: p.max_staleness_ms,
            allow_numeric_le: p.allow_numeric_le,
        });
    }

    for s in &cfg.sequence_rules {
        kp.sequence_rules.push(SequenceRule {
            id: Id::new(s.id.clone()).map_err(|e| format!("sequence_rule {}: {e}", s.id))?,
            tool: tool.clone(),
            operation: s.operation.clone(),
            required_prior: s.required_prior.clone(),
            forbidden_after: s.forbidden_after.clone(),
            window_ms: s.window_ms,
            match_key_field: s.match_key_field.clone(),
        });
    }

    for fb in &cfg.simplex_fallbacks {
        let mut triggers = Vec::with_capacity(fb.triggers.len());
        for t in &fb.triggers {
            triggers.push(parse_fallback_trigger(t)?);
        }
        kp.simplex_fallbacks.push(SimplexFallback {
            operation: fb.operation.clone(),
            mode: parse_fallback_mode(&fb.mode)?,
            target: fb.target.clone(),
            triggers,
            description: fb.description.clone(),
        });
    }

    Ok(kp)
}

/// Whether the kernel has any active primitive configuration or dynamic state (leases,
/// category revocations, or rules) requiring evaluation on calls.
pub fn kernel_has_active_controls(kernel: &AuthorityKernel, lease_header_present: bool) -> bool {
    let p = kernel.policy();
    lease_header_present
        || !p.freshness_rules.is_empty()
        || !p.provenance_rules.is_empty()
        || !p.sequence_rules.is_empty()
        || !p.simplex_fallbacks.is_empty()
        || !kernel.leases().is_empty()
        || !kernel.category_statuses().is_empty()
}

/// Construct a [`VerifiedRead`] from a `2xx` upstream JSON response when `operation` is listed
/// in `cfg.read_operations`.
pub fn capture_verified_read(
    cfg: &PrimitivesConfig,
    tool: &Id,
    operation: &str,
    req_args: &BTreeMap<String, Value>,
    resp_headers: &[(String, String)],
    resp_body: &[u8],
    now_ms: u64,
) -> Option<VerifiedRead> {
    let decl = cfg.read_operations.iter().find(|r| r.operation == operation)?;
    let parsed_json = geo_contracts::json::parse(resp_body).ok()?;
    let Value::Map(fields) = Value::from_plain_json(&parsed_json) else {
        return None;
    };
    let entity_key = lookup_arg(&fields, &decl.key_field)
        .or_else(|| lookup_arg(req_args, &decl.key_field))
        .and_then(scalar_key_text)?;
    let etag_or_body = resp_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("etag"))
        .map(|(_, v)| Digest::of(v.as_bytes()))
        .unwrap_or_else(|| Digest::of(&Value::Map(fields.clone()).encode()));
    let provenance = parse_provenance_tier(
        decl.provenance.as_deref().unwrap_or("system_of_record"),
    )
    .unwrap_or(ProvenanceTier::SystemOfRecord);

    Some(VerifiedRead {
        source: tool.clone(),
        operation: operation.to_string(),
        entity_key,
        fields,
        snapshot_digest: Some(etag_or_body),
        observed_ms: now_ms,
        provenance,
    })
}

/// Parse an optional `X-Geometer-Charges` JSON object header into exact portable `Value` charges.
pub fn parse_charges_header(raw: Option<&str>) -> BTreeMap<String, Value> {
    let Some(text) = raw else { return BTreeMap::new() };
    let Ok(geo_contracts::json::Json::Obj(m)) = geo_contracts::json::parse(text.as_bytes()) else {
        return BTreeMap::new();
    };
    m.into_iter()
        .map(|(k, v)| (k, Value::from_plain_json(&v)))
        .collect()
}

/// Build the JSON payload returned by `GET /admin/approvals/{id}/challenge` so WebAuthn /
/// Passkey browsers or YubiKey CLI tools can sign the exact held call.
pub fn approval_challenge_json(
    a: &geo_contracts::ApprovalRequest,
    rp_id: Option<&str>,
    lease_id: Option<&Id>,
) -> J {
    let digest = approval_challenge_digest(
        &a.tenant,
        &a.policy,
        &a.call,
        lease_id,
        &a.id,
        a.expires_at_ms,
    );
    let raw = decode_digest_hex(&digest).expect("valid sha256 digest");
    json!({
        "approval_id": a.id.as_str(),
        "tenant": a.tenant.as_str(),
        "policy": a.policy.as_str(),
        "call_digest": a.call.as_str(),
        "expires_at_ms": a.expires_at_ms.to_string(),
        "challenge_digest": digest.as_str(),
        "challenge_base64url": base64url_no_pad(&raw),
        "rp_id": rp_id,
    })
}

/// Cryptographically verify a [`HardwareApprovalAssertion`] inside `geo-guard` using:
/// - Shared Layer-0 structural & WebAuthn binding checks (`validate_assertion_structure`),
/// - `ed25519_dalek` strict verification for `Ed25519Key` and `WebauthnEd25519`,
/// - `webpki::ring::ECDSA_P256_SHA256` verification for `WebauthnEs256` (Passkeys / FIDO2 / TouchID / YubiKey).
pub fn verify_hardware_approval_crypto(
    assertion: &HardwareApprovalAssertion,
    expected_challenge: &Digest,
    cfg: Option<&crate::config::HardwareApprovalPolicy>,
) -> Result<(), String> {
    let expected_rp = cfg.and_then(|c| c.rp_id.as_deref());
    let require_uv = cfg.is_some_and(|c| c.require_uv);

    if let Some(c) = cfg {
        if !c.allowed_suites.is_empty() && !c.allowed_suites.iter().any(|s| s == assertion.suite.as_str()) {
            return Err(format!(
                "hardware approval suite {} is not allowed by policy",
                assertion.suite.as_str()
            ));
        }
        if !c.trusted_key_ids.is_empty()
            && !c.trusted_key_ids.iter().any(|k| k == assertion.key_id.as_str())
        {
            return Err(format!(
                "hardware approval key {} is not in the trusted_key_ids allowlist",
                assertion.key_id
            ));
        }
    }

    let signed_msg = validate_assertion_structure(assertion, expected_challenge, expected_rp, require_uv)?;

    match assertion.suite {
        HardwareAuthSuite::Ed25519Key | HardwareAuthSuite::WebauthnEd25519 => {
            let pk: [u8; 32] = assertion
                .public_key
                .0
                .as_slice()
                .try_into()
                .map_err(|_| "Ed25519 public key must be 32 bytes".to_string())?;
            let sig: [u8; 64] = assertion
                .signature
                .0
                .as_slice()
                .try_into()
                .map_err(|_| "Ed25519 signature must be 64 bytes".to_string())?;
            let vk = ed25519_dalek::VerifyingKey::from_bytes(&pk)
                .map_err(|e| format!("invalid Ed25519 public key: {e}"))?;
            vk.verify_strict(&signed_msg, &ed25519_dalek::Signature::from_bytes(&sig))
                .map_err(|_| "Ed25519 hardware approval signature verification failed".to_string())
        }
        HardwareAuthSuite::WebauthnEs256 => {
            webpki::ring::ECDSA_P256_SHA256
                .verify_signature(&assertion.public_key.0, &signed_msg, &assertion.signature.0)
                .map_err(|_| "WebAuthn ES256 (P-256) hardware approval signature verification failed".to_string())
        }
    }
}
