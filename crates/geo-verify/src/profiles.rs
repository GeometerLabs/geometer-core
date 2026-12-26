//! Multi-profile offline verification for `geometer.envelope/1` artifacts across
//! all six Geometer product profiles.
//!
//! # Six Supported Verification Profiles
//!
//! | Profile | Envelope `product` | Primary Schema / Format |
//! | --- | --- | --- |
//! | `core` | `agents` (or `core`) | `geometer.evidence-pack` (v1), `SystemAssessment` |
//! | `commerce` | `commerce` | `geometer-commerce-attest/1` (`DisputePack`, chain records) |
//! | `markets` | `markets` | `geometer-markets-attest/1` (signed-record chains & checkpoints) |
//! | `memory` | `memory`, `geometerdb` | `geometer-memory-attest/1`, `geometerdb-attest/1` (receipts, manifests, chains) |
//! | `privacy` | `trust` (or `privacy`) | `gtv1.`, `geometer.trust.receipt`, `geometer.trust-receipts` |
//! | `quantum` | `quantum` | `quantum:v1:`, `quantum-pack/v1` (dual `ed25519+ml-dsa-65` + 7-type honesty) |
//!
//! # Core Epistemic Invariants
//!
//! 1. **Unknown never promotes to pass**: any unknown or unsupported product,
//!    envelope version, or schema version returns [`VerificationDepth::Unsupported`]
//!    (never exit code `0`).
//! 2. **Verification depth is always explicit**:
//!    - [`VerificationDepth::CryptographicVerified`]: outer envelope digest (if
//!      wrapped) AND inner cryptographic signatures / hash chains verified cleanly.
//!    - [`VerificationDepth::StructuralEnvelopeVerified`]: outer envelope digest
//!      (if wrapped) AND profile-specific schema, digest formats, and invariants
//!      verified, while full offline signature/hardware verification requires
//!      pinned keys or external collateral via the standalone product verifier.
//!    - [`VerificationDepth::Invalid`]: tampered digest, broken hash chain, bad
//!      signature, anti-downgrade violation, mode-mixing violation, or malformed
//!      payload.
//!    - [`VerificationDepth::Unsupported`]: unrecognized product, envelope
//!      version, or schema version.
//!
//! This module uses zero network, zero database, zero async runtime, and zero
//! extra crate dependencies beyond `geo-contracts`, `sha2`, `hex`,
//! `ed25519-dalek`, `ml-dsa`, and `serde_json`.

use crate::envelope::{
    ENVELOPE_VERSION, Product, SignatureSuite, canonical_json_bytes, detect_artifact_for_path,
    payload_digest,
};
use crate::suite::{self, SigCheck};
use geo_contracts::{Canon, EvidencePack};
use serde_json::{Map, Value};
use sha2::Digest as _;
use std::collections::BTreeMap;
use std::fmt;

/// The 7 canonical Quantum honesty classification values (`catalogue.Status` /
/// `result_type`), preserving explicit `unknown` without promoting it to safe.
pub const QUANTUM_RESULT_TYPES: [&str; 7] = [
    "vulnerable",
    "hybrid",
    "safe", // FORBIDDEN: wire enum literal defined by Quantum CBOM schema
    "reduced",
    "pending",
    "weak-now",
    "unknown",
];

/// How deeply an artifact was verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerificationDepth {
    /// Outer envelope digest (if wrapped) and inner cryptographic signatures /
    /// hash-chain commitments verified offline.
    CryptographicVerified,
    /// Outer envelope digest (if wrapped) and profile-specific schema, digest
    /// formatting, and structural invariants verified; full cryptographic or
    /// hardware-attestation proof requires pinned keys or collateral via the
    /// standalone verifier.
    StructuralEnvelopeVerified,
    /// Tampered digest, malformed payload, broken chain, invalid signature,
    /// dual-signature downgrade, or violated profile invariant.
    Invalid,
    /// Unknown or unsupported product, envelope version, or schema version.
    /// Never promoted to pass.
    Unsupported,
}

impl VerificationDepth {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CryptographicVerified => "cryptographic_verified",
            Self::StructuralEnvelopeVerified => "structural_envelope_verified",
            Self::Invalid => "invalid",
            Self::Unsupported => "unsupported",
        }
    }

    /// Whether this verification succeeded (either cryptographically or structurally).
    pub fn is_ok(self) -> bool {
        matches!(self, Self::CryptographicVerified | Self::StructuralEnvelopeVerified)
    }

    /// Exit code aligned with `geo-verify`:
    /// - `0`: verified (`cryptographic_verified` or `structural_envelope_verified`)
    /// - `1`: invalid (tampering, malformed payload, broken invariant, bad signature)
    /// - `3`: unsupported / unverifiable (unknown product, envelope, or schema)
    pub fn exit_code(self) -> i32 {
        match self {
            Self::CryptographicVerified | Self::StructuralEnvelopeVerified => 0,
            Self::Invalid => 1,
            Self::Unsupported => 3,
        }
    }
}

impl fmt::Display for VerificationDepth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Canonical profile identifier across the 6 Geometer verification domains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileKind {
    Core,
    Commerce,
    Markets,
    Memory,
    Privacy,
    Quantum,
}

impl ProfileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Commerce => "commerce",
            Self::Markets => "markets",
            Self::Memory => "memory",
            Self::Privacy => "privacy",
            Self::Quantum => "quantum",
        }
    }

    pub fn parse_product(product: &str) -> Option<(Self, Product)> {
        match product {
            "agents" | "core" => Some((Self::Core, Product::Agents)),
            "commerce" => Some((Self::Commerce, Product::Commerce)),
            "markets" => Some((Self::Markets, Product::Markets)),
            "memory" => Some((Self::Memory, Product::Memory)),
            "geometerdb" => Some((Self::Memory, Product::GeometerDb)),
            "trust" | "privacy" => Some((Self::Privacy, Product::Trust)),
            "quantum" => Some((Self::Quantum, Product::Quantum)),
            _ => None,
        }
    }

    pub fn from_product(p: Product) -> Self {
        match p {
            Product::Agents => Self::Core,
            Product::Commerce => Self::Commerce,
            Product::Markets => Self::Markets,
            Product::Memory | Product::GeometerDb => Self::Memory,
            Product::Trust => Self::Privacy,
            Product::Quantum => Self::Quantum,
        }
    }
}

/// Complete structured outcome of multi-profile envelope verification.
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileVerificationReport {
    pub profile: String,
    pub product: String,
    pub format: String,
    pub schema_version: String,
    pub wrapped: bool,
    pub envelope_digest_verified: Option<bool>,
    pub signature_suite: Option<String>,
    pub depth: VerificationDepth,
    pub checks_passed: Vec<String>,
    pub errors: Vec<String>,
    pub notes: Vec<String>,
    pub verifier_bin: Option<&'static str>,
    pub command_hint: Option<String>,
}

impl ProfileVerificationReport {
    fn new(
        profile: impl Into<String>,
        product: impl Into<String>,
        format: impl Into<String>,
        schema_version: impl Into<String>,
        wrapped: bool,
    ) -> Self {
        Self {
            profile: profile.into(),
            product: product.into(),
            format: format.into(),
            schema_version: schema_version.into(),
            wrapped,
            envelope_digest_verified: None,
            signature_suite: None,
            depth: VerificationDepth::StructuralEnvelopeVerified,
            checks_passed: Vec::new(),
            errors: Vec::new(),
            notes: Vec::new(),
            verifier_bin: None,
            command_hint: None,
        }
    }

    pub fn exit_code(&self) -> i32 {
        self.depth.exit_code()
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("valid".into(), Value::Bool(self.depth.is_ok()));
        obj.insert("verification_depth".into(), Value::String(self.depth.as_str().into()));
        obj.insert("profile".into(), Value::String(self.profile.clone()));
        obj.insert("product".into(), Value::String(self.product.clone()));
        obj.insert("format".into(), Value::String(self.format.clone()));
        obj.insert("schema_version".into(), Value::String(self.schema_version.clone()));
        obj.insert("wrapped".into(), Value::Bool(self.wrapped));
        if let Some(dv) = self.envelope_digest_verified {
            obj.insert("envelope_digest_verified".into(), Value::Bool(dv));
        }
        obj.insert(
            "signature_suite".into(),
            match &self.signature_suite {
                Some(s) => Value::String(s.clone()),
                None => Value::Null,
            },
        );
        obj.insert(
            "checks_passed".into(),
            Value::Array(self.checks_passed.iter().cloned().map(Value::String).collect()),
        );
        obj.insert(
            "errors".into(),
            Value::Array(self.errors.iter().cloned().map(Value::String).collect()),
        );
        obj.insert(
            "notes".into(),
            Value::Array(self.notes.iter().cloned().map(Value::String).collect()),
        );
        if let Some(bin) = self.verifier_bin {
            obj.insert("verifier_bin".into(), Value::String(bin.into()));
        }
        if let Some(hint) = &self.command_hint {
            obj.insert("command_hint".into(), Value::String(hint.clone()));
        }
        Value::Object(obj)
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        let banner = match self.depth {
            VerificationDepth::CryptographicVerified => "VERIFIED (cryptographic_verified)",
            VerificationDepth::StructuralEnvelopeVerified => "VERIFIED (structural_envelope_verified)",
            VerificationDepth::Invalid => "INVALID (invalid)",
            VerificationDepth::Unsupported => "UNSUPPORTED (unsupported)",
        };
        out.push_str(&format!("{banner}\n"));
        out.push_str(&format!("profile: {}\n", self.profile));
        out.push_str(&format!("product: {}\n", self.product));
        if !self.format.is_empty() {
            out.push_str(&format!("format: {}\n", self.format));
        }
        if !self.schema_version.is_empty() {
            out.push_str(&format!("schema_version: {}\n", self.schema_version));
        }
        out.push_str(&format!(
            "envelope: {}\n",
            if self.wrapped { ENVELOPE_VERSION } else { "unwrapped" }
        ));
        if let Some(dv) = self.envelope_digest_verified {
            out.push_str(&format!("envelope_digest: {}\n", if dv { "verified" } else { "MISMATCH" }));
        }
        if let Some(suite) = &self.signature_suite {
            out.push_str(&format!("signature_suite: {suite}\n"));
        }
        if let Some(bin) = self.verifier_bin {
            out.push_str(&format!("verifier_bin: {bin}\n"));
        }
        if let Some(hint) = &self.command_hint {
            out.push_str(&format!("command_hint: {hint}\n"));
        }
        for c in &self.checks_passed {
            out.push_str(&format!("check_ok: {c}\n"));
        }
        for e in &self.errors {
            out.push_str(&format!("error: {e}\n"));
        }
        for n in &self.notes {
            out.push_str(&format!("note: {n}\n"));
        }
        out
    }
}

/// Verify raw bytes containing either a wrapped `geometer.envelope/1` document
/// or an unwrapped Geometer product artifact across all 6 profiles.
pub fn verify_envelope_bytes(bytes: &[u8]) -> ProfileVerificationReport {
    verify_envelope_bytes_for_path(bytes, "<artifact>")
}

/// Same as [`verify_envelope_bytes`], supplying `path_hint` for `command_hint`.
pub fn verify_envelope_bytes_for_path(bytes: &[u8], path_hint: &str) -> ProfileVerificationReport {
    // Raw unwrapped Trust Vault token (`gtv1.<base64url>...`).
    if let Ok(text) = std::str::from_utf8(bytes) {
        let trimmed = text.trim();
        if trimmed.starts_with("gtv1.") {
            let mut r = ProfileVerificationReport::new(
                "privacy",
                "trust",
                "geometer.trust.vault-record",
                "gtv1",
                false,
            );
            r.verifier_bin = Some(Product::Trust.verifier_bin());
            r.command_hint = Some(Product::Trust.command_hint("geometer.trust.vault-record", path_hint));
            verify_gtv1_token(trimmed, &mut r);
            return r;
        }
    }

    let value: Value = match serde_json::from_slice(bytes) {
        Ok(v) => v,
        Err(e) => {
            let mut r = ProfileVerificationReport::new("unknown", "unknown", "", "", false);
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!("invalid JSON: {e}"));
            return r;
        }
    };

    verify_envelope_value(&value, path_hint)
}

/// Verify a parsed JSON `Value` containing either a wrapped `geometer.envelope/1`
/// document or an unwrapped Geometer artifact.
pub fn verify_envelope_value(value: &Value, path_hint: &str) -> ProfileVerificationReport {
    if let Some(obj) = value.as_object()
        && obj.contains_key("envelope")
    {
        return verify_wrapped_envelope(obj, path_hint);
    }

    // Unwrapped artifact: detect product via `envelope::detect_artifact_for_path`.
    let raw = serde_json::to_vec(value).unwrap_or_default();
    match detect_artifact_for_path(&raw, path_hint) {
        Ok(route) => {
            let kind = ProfileKind::from_product(route.product);
            let mut r = ProfileVerificationReport::new(
                kind.as_str(),
                route.product.as_str(),
                route.format.clone(),
                route.schema_version.clone(),
                false,
            );
            r.signature_suite = route.signature_suite.map(|s| s.as_str().to_string());
            r.verifier_bin = Some(route.verifier_bin);
            r.command_hint = Some(route.command_hint);
            dispatch_profile(kind, route.product, value, &mut r);
            r
        }
        Err(_) => {
            let mut r = ProfileVerificationReport::new("unsupported", "unknown", "", "", false);
            r.depth = VerificationDepth::Unsupported;
            r.errors.push(
                "unrecognized Geometer artifact: no supported profile matched (unknown never promotes to pass)".into(),
            );
            r
        }
    }
}

fn verify_wrapped_envelope(obj: &Map<String, Value>, path_hint: &str) -> ProfileVerificationReport {
    let env_raw = match obj.get("envelope") {
        Some(Value::String(s)) => s.as_str(),
        _ => {
            let mut r = ProfileVerificationReport::new("unknown", "unknown", "", "", true);
            r.depth = VerificationDepth::Invalid;
            r.errors.push("envelope field must be a string".into());
            return r;
        }
    };

    if env_raw != ENVELOPE_VERSION {
        let mut r = ProfileVerificationReport::new("unsupported", "unknown", "", env_raw, true);
        r.depth = VerificationDepth::Unsupported;
        r.errors.push(format!(
            "unsupported envelope version {env_raw:?}; expected {ENVELOPE_VERSION:?}"
        ));
        return r;
    }

    let product_raw = match obj.get("product").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => s,
        _ => {
            let mut r = ProfileVerificationReport::new("unknown", "unknown", "", "", true);
            r.depth = VerificationDepth::Invalid;
            r.errors.push("missing or invalid required envelope field \"product\"".into());
            return r;
        }
    };

    let format = match obj.get("format").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => s.to_string(),
        _ => {
            let mut r = ProfileVerificationReport::new("unknown", product_raw, "", "", true);
            r.depth = VerificationDepth::Invalid;
            r.errors.push("missing or invalid required envelope field \"format\"".into());
            return r;
        }
    };

    let schema_version = match obj.get("schema_version").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => s.to_string(),
        _ => {
            let mut r = ProfileVerificationReport::new("unknown", product_raw, &format, "", true);
            r.depth = VerificationDepth::Invalid;
            r.errors.push("missing or invalid required envelope field \"schema_version\"".into());
            return r;
        }
    };

    let digest = match obj.get("digest").and_then(Value::as_str) {
        Some(s) if geo_contracts::Digest::parse(s).is_some() => s.to_string(),
        _ => {
            let mut r = ProfileVerificationReport::new("unknown", product_raw, &format, &schema_version, true);
            r.depth = VerificationDepth::Invalid;
            r.envelope_digest_verified = Some(false);
            r.errors.push("missing or malformed envelope field \"digest\" (expected sha256:<64 lowercase hex>)".into());
            return r;
        }
    };

    let suite_raw = match obj.get("signature_suite").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => s,
        _ => {
            let mut r = ProfileVerificationReport::new("unknown", product_raw, &format, &schema_version, true);
            r.depth = VerificationDepth::Invalid;
            r.errors.push("missing or invalid required envelope field \"signature_suite\"".into());
            return r;
        }
    };

    let Some(sig_suite) = SignatureSuite::parse(suite_raw) else {
        let mut r = ProfileVerificationReport::new("unknown", product_raw, &format, &schema_version, true);
        r.depth = VerificationDepth::Invalid;
        r.signature_suite = Some(suite_raw.to_string());
        r.errors.push(format!(
            "invalid envelope signature_suite {suite_raw:?}; expected ed25519, ml-dsa-65, or ed25519+ml-dsa-65"
        ));
        return r;
    };

    let Some(payload) = obj.get("payload").filter(|v| !v.is_null()) else {
        let mut r = ProfileVerificationReport::new("unknown", product_raw, &format, &schema_version, true);
        r.depth = VerificationDepth::Invalid;
        r.signature_suite = Some(sig_suite.as_str().to_string());
        r.errors.push("missing required envelope field \"payload\"".into());
        return r;
    };

    // Always check canonical sorted-key SHA-256 digest before profile dispatch so
    // payload tampering is caught immediately regardless of profile.
    let actual_digest = payload_digest(payload);
    if actual_digest != digest {
        let profile_name = ProfileKind::parse_product(product_raw)
            .map(|(k, _)| k.as_str())
            .unwrap_or("unsupported");
        let mut r = ProfileVerificationReport::new(profile_name, product_raw, &format, &schema_version, true);
        r.signature_suite = Some(sig_suite.as_str().to_string());
        r.envelope_digest_verified = Some(false);
        r.depth = VerificationDepth::Invalid;
        r.errors.push(format!(
            "envelope payload digest mismatch: header declares {digest}, computed {actual_digest}"
        ));
        return r;
    }

    // Dispatch by product: unknown product MUST explicitly return Unsupported.
    let Some((kind, product)) = ProfileKind::parse_product(product_raw) else {
        let mut r = ProfileVerificationReport::new("unsupported", product_raw, &format, &schema_version, true);
        r.signature_suite = Some(sig_suite.as_str().to_string());
        r.envelope_digest_verified = Some(true);
        r.checks_passed.push("outer_envelope_geometer_v1_valid".into());
        r.checks_passed.push("outer_envelope_canonical_sha256_digest_matched".into());
        r.depth = VerificationDepth::Unsupported;
        r.errors.push(format!(
            "unsupported product profile {product_raw:?}; unknown profiles never promote to pass"
        ));
        return r;
    };

    let mut r = ProfileVerificationReport::new(kind.as_str(), product.as_str(), &format, &schema_version, true);
    r.signature_suite = Some(sig_suite.as_str().to_string());
    r.envelope_digest_verified = Some(true);
    r.verifier_bin = Some(product.verifier_bin());
    r.command_hint = Some(product.command_hint(&format, path_hint));
    r.checks_passed.push("outer_envelope_geometer_v1_valid".into());
    r.checks_passed.push("outer_envelope_canonical_sha256_digest_matched".into());

    dispatch_profile(kind, product, payload, &mut r);
    r
}

fn dispatch_profile(
    kind: ProfileKind,
    product: Product,
    payload: &Value,
    r: &mut ProfileVerificationReport,
) {
    match kind {
        ProfileKind::Core => verify_agents_profile(payload, r),
        ProfileKind::Commerce => verify_commerce_profile(payload, r),
        ProfileKind::Markets => verify_markets_profile(payload, r),
        ProfileKind::Memory => verify_memory_profile(product, payload, r),
        ProfileKind::Privacy => verify_trust_profile(payload, r),
        ProfileKind::Quantum => verify_quantum_profile(payload, r),
    }

    // ADR-0072: when a payload carries optional three-stage `decision_stages`,
    // enforce Stage 1 (observed inputs/freshness) -> Stage 2 (authorized decision)
    // -> Stage 3 (independent system-of-record confirmation) invariants offline.
    if let Some(check) = crate::primitives::verify_envelope_decision_stages(payload) {
        r.checks_passed.extend(check.checks_passed);
        if !check.valid {
            r.depth = VerificationDepth::Invalid;
            r.errors.extend(check.errors);
        }
    }
}

// ============================================================================
// Profile 1: `agents` / `core`
// ============================================================================

fn verify_agents_profile(payload: &Value, r: &mut ProfileVerificationReport) {
    let valid_sv = matches!(
        r.schema_version.as_str(),
        "1" | "geometer.evidence-pack/1" | "geometer.assessment-bundle/1" | "SystemAssessment/1"
    );
    if !valid_sv {
        r.depth = VerificationDepth::Unsupported;
        r.errors.push(format!(
            "unsupported agents/core schema_version {:?}",
            r.schema_version
        ));
        return;
    }

    let Some(obj) = payload.as_object() else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("agents/core payload must be a JSON object".into());
        return;
    };

    let fmt = obj
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or(r.format.as_str());

    if fmt == "geometer.evidence-pack" {
        verify_agents_evidence_pack(obj, payload, r);
    } else if fmt == "SystemAssessment"
        || fmt == "geometer.assessment-bundle"
        || obj.get("kind").and_then(Value::as_str) == Some("SystemAssessment")
        || obj.contains_key("assessment")
    {
        verify_agents_assessment(obj, r);
    } else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push(format!(
            "unrecognized agents/core payload format {fmt:?}: expected geometer.evidence-pack or SystemAssessment"
        ));
    }
}

fn verify_agents_evidence_pack(
    obj: &Map<String, Value>,
    payload: &Value,
    r: &mut ProfileVerificationReport,
) {
    if obj.get("format").and_then(Value::as_str) != Some("geometer.evidence-pack") {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("evidence pack payload missing format == \"geometer.evidence-pack\"".into());
        return;
    }
    if obj.get("v").and_then(Value::as_u64) != Some(1) {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("evidence pack payload requires v == 1".into());
        return;
    }
    if obj.get("tenant").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty()) {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("evidence pack payload requires non-empty tenant".into());
        return;
    }
    let Some(entries) = obj.get("entries").and_then(Value::as_array) else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("evidence pack payload requires entries array".into());
        return;
    };
    let Some(checkpoints) = obj.get("checkpoints").and_then(Value::as_array) else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("evidence pack payload requires checkpoints array".into());
        return;
    };
    r.checks_passed.push("agents_evidence_pack_schema_v1_valid".into());

    // If the payload decodes as a full contract EvidencePack, verify its real
    // domain-separated hash chain and checkpoint signatures.
    let encoded = serde_json::to_vec(payload).unwrap_or_default();
    if let Ok(pack) = EvidencePack::decode(&encoded) {
        let mut prev_seq = 0u64;
        let mut prev_hash: Option<String> = None;
        for entry in &pack.entries {
            if entry.seq <= prev_seq {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("evidence pack entry sequence out of order at seq {}", entry.seq));
                return;
            }
            if let Some(ph) = &prev_hash
                && entry.prev.as_ref().map(|d| d.as_str()) != Some(ph.as_str())
            {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("evidence pack broken prev hash link at seq {}", entry.seq));
                return;
            }
            let computed = crate::entry_hash(entry);
            if computed != entry.hash {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "evidence pack entry {} hash mismatch (expected {}, computed {})",
                    entry.seq,
                    entry.hash.as_str(),
                    computed.as_str()
                ));
                return;
            }
            prev_seq = entry.seq;
            prev_hash = Some(entry.hash.as_str().to_string());
        }
        r.checks_passed.push(format!(
            "agents_evidence_pack_hash_chain_verified({} entries)",
            pack.entries.len()
        ));

        // Build key lookup from pack.key_log (for cryptographic self-check).
        let mut pubkeys: BTreeMap<String, String> = BTreeMap::new();
        for ev in &pack.key_log {
            if !ev.key.as_str().is_empty()
                && let Some(pk) = ev.public_key.as_deref().filter(|s| !s.is_empty())
            {
                pubkeys.insert(ev.key.as_str().to_string(), pk.to_string());
            }
        }
        let mut sigs_verified = 0usize;
        for cp in &pack.checkpoints {
            if let Some(pk_hex) = pubkeys.get(cp.key.as_str())
                && !cp.sig.is_empty()
            {
                let msg = crate::checkpoint_message(cp);
                if crate::verify_sig(pk_hex, &msg, &cp.sig) {
                    sigs_verified += 1;
                } else {
                    r.depth = VerificationDepth::Invalid;
                    r.errors.push(format!(
                        "evidence pack checkpoint at seq {} has invalid Ed25519 signature",
                        cp.seq
                    ));
                    return;
                }
            }
        }
        if sigs_verified > 0 {
            r.checks_passed.push(format!(
                "agents_evidence_pack_checkpoint_ed25519_verified({sigs_verified})"
            ));
            r.depth = VerificationDepth::CryptographicVerified;
            r.notes.push(
                "Verified against embedded key_log; supply --anchor to `geo-verify` to prove history was not rewritten."
                    .into(),
            );
            return;
        }
    } else {
        // Lightweight structural check on entry sequence numbers if present.
        for (i, e) in entries.iter().enumerate() {
            if !e.is_object() {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("evidence pack entries[{i}] must be an object"));
                return;
            }
        }
    }

    r.checks_passed.push(format!(
        "agents_evidence_pack_structure_valid({} entries, {} checkpoints)",
        entries.len(),
        checkpoints.len()
    ));
    r.depth = VerificationDepth::StructuralEnvelopeVerified;
    r.notes.push(
        "No external anchor verified; run `geo-verify <pack.json> --anchor <anchor.json>` for full anchored proof."
            .into(),
    );
}

fn verify_agents_assessment(obj: &Map<String, Value>, r: &mut ProfileVerificationReport) {
    let target = obj
        .get("assessment")
        .and_then(Value::as_object)
        .unwrap_or(obj);

    if let Some(v) = target.get("v").or_else(|| obj.get("v"))
        && v.as_u64() != Some(1)
    {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("assessment payload requires v == 1".into());
        return;
    }

    let has_kind = target.get("kind").and_then(Value::as_str) == Some("SystemAssessment")
        || obj.get("format").and_then(Value::as_str) == Some("geometer.assessment-bundle");
    let has_subject = target.contains_key("subject");
    let has_verdict = target.contains_key("verdict");
    if !has_kind && !(has_subject && has_verdict) {
        r.depth = VerificationDepth::Invalid;
        r.errors.push(
            "assessment payload missing SystemAssessment kind or required subject/verdict fields".into(),
        );
        return;
    }
    if has_kind && (!has_subject || !has_verdict) {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("SystemAssessment payload requires both subject and verdict fields".into());
        return;
    }

    // Validate signature metadata hygiene (no empty key_id, valid suites).
    for sigs_val in [obj.get("signatures"), target.get("signatures")].into_iter().flatten() {
        let Some(sigs) = sigs_val.as_array() else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("assessment signatures field must be an array".into());
            return;
        };
        for (i, sig) in sigs.iter().enumerate() {
            let Some(so) = sig.as_object() else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("assessment signatures[{i}] must be an object"));
                return;
            };
            if let Some(kid) = so.get("key_id")
                && kid.as_str().is_none_or(|s| s.trim().is_empty())
            {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("assessment signatures[{i}] has empty key_id"));
                return;
            }
            if let Some(s) = so.get("suite").and_then(Value::as_str)
                && !matches!(s, "geo-ed25519/1" | "geo-ml-dsa-65/1" | "ed25519" | "ml-dsa-65")
            {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("assessment signatures[{i}] has unknown suite {s:?}"));
                return;
            }
        }
    }

    r.checks_passed.push("agents_assessment_structure_v1_valid".into());
    r.depth = VerificationDepth::StructuralEnvelopeVerified;
    r.notes.push(
        "Issuer trust key verification requires `geo-verify assessment <bundle> --trust-key <key.json>`."
            .into(),
    );
}

// ============================================================================
// Profile 2: `commerce` (`geometer-commerce-attest/1`)
// ============================================================================

/// Domain-separated SHA-256 digest used by `commerce/core/attest/attest.go`:
/// `SHA-256("geometer-commerce-attest/1\0" || label || len_be64(part) || part ...)`
pub fn commerce_domain_digest(label: &str, parts: &[&[u8]]) -> [u8; 32] {
    let mut h = sha2::Sha256::new();
    h.update(b"geometer-commerce-attest/1");
    h.update([0u8]);
    h.update(label.as_bytes());
    for p in parts {
        h.update((p.len() as u64).to_be_bytes());
        h.update(p);
    }
    let out = h.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

fn verify_commerce_profile(payload: &Value, r: &mut ProfileVerificationReport) {
    if r.schema_version != "geometer-commerce-attest/1" {
        r.depth = VerificationDepth::Unsupported;
        r.errors.push(format!(
            "unsupported commerce schema_version {:?}; expected \"geometer-commerce-attest/1\"",
            r.schema_version
        ));
        return;
    }

    let Some(obj) = payload.as_object() else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("commerce payload must be a JSON object".into());
        return;
    };

    if let Some(fv) = obj.get("format_version").and_then(Value::as_str)
        && fv != "geometer-commerce-attest/1"
    {
        r.depth = VerificationDepth::Unsupported;
        r.errors.push(format!(
            "unsupported commerce format_version {fv:?}; expected \"geometer-commerce-attest/1\""
        ));
        return;
    }

    // Validate chain identity & mode (`live` | `shadow`).
    let Some(chain) = obj.get("chain").and_then(Value::as_object) else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("commerce payload missing required \"chain\" object".into());
        return;
    };
    let chain_id = chain
        .get("id")
        .or_else(|| chain.get("chain_id"))
        .and_then(Value::as_str);
    if chain_id.is_none_or(|s| s.trim().is_empty()) {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("commerce chain requires non-empty \"id\" or \"chain_id\"".into());
        return;
    }
    if let Some(mode_val) = chain.get("mode") {
        match mode_val.as_str() {
            Some("live" | "shadow") => {
                r.checks_passed.push(format!("commerce_chain_mode_valid({})", mode_val.as_str().unwrap()));
            }
            _ => {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "invalid commerce chain mode {mode_val}; expected \"live\" or \"shadow\""
                ));
                return;
            }
        }
    } else {
        r.notes.push("commerce chain omits optional \"mode\" field (expected \"live\" or \"shadow\" on full records)".into());
    }
    for opt_str in ["store_id", "merchant"] {
        if let Some(v) = chain.get(opt_str)
            && v.as_str().is_none_or(|s| s.trim().is_empty())
        {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!("commerce chain.{opt_str} must be a non-empty string"));
            return;
        }
    }
    r.checks_passed.push("commerce_chain_identity_valid".into());

    // Validate entries hash chain.
    let Some(entries) = obj.get("entries").and_then(Value::as_array) else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("commerce payload missing required \"entries\" array".into());
        return;
    };
    let mut seq_to_hash: BTreeMap<u64, String> = BTreeMap::new();
    let mut prev_hash: Option<String> = None;
    for (i, entry) in entries.iter().enumerate() {
        let Some(eo) = entry.as_object() else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!("commerce entries[{i}] must be an object"));
            return;
        };
        let expected_seq = (i as u64) + 1;
        let seq = eo.get("seq").and_then(Value::as_u64);
        if seq != Some(expected_seq) {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!(
                "commerce entries[{i}] expected seq {expected_seq}, got {seq:?}"
            ));
            return;
        }
        let prev = eo.get("prev").and_then(Value::as_str).unwrap_or("");
        let hash = eo.get("hash").and_then(Value::as_str).unwrap_or("");
        if !is_hex_lower(prev, 32) || !is_hex_lower(hash, 32) {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!(
                "commerce entries[{i}] requires 64-char lowercase hex prev and hash"
            ));
            return;
        }
        if let Some(ph) = &prev_hash
            && prev != ph
        {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!(
                "commerce broken hash chain at seq {expected_seq}: prev {prev} != prior hash {ph}"
            ));
            return;
        }
        prev_hash = Some(hash.to_string());
        seq_to_hash.insert(expected_seq, hash.to_string());
    }
    r.checks_passed.push(format!("commerce_hash_chain_links_valid({} entries)", entries.len()));

    // Parse & validate public_keys (key_id == hex(SHA-256(ed25519_pubkey))).
    let mut pubkeys: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    if let Some(pk_val) = obj.get("public_keys") {
        let Some(pk_map) = pk_val.as_object() else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("commerce public_keys must be an object".into());
            return;
        };
        for (kid, hex_val) in pk_map {
            let Some(hex_pk) = hex_val.as_str() else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("commerce public_keys[{kid}] must be a hex string"));
                return;
            };
            let Ok(raw) = hex::decode(hex_pk) else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("commerce public_keys[{kid}] is not valid hex"));
                return;
            };
            if raw.len() != 32 {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("commerce public_keys[{kid}] must be 32 bytes"));
                return;
            }
            let expected_kid = hex::encode(sha2::Sha256::digest(&raw));
            if expected_kid != *kid {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "commerce key_id {kid} does not match SHA-256 of public key ({expected_kid})"
                ));
                return;
            }
            pubkeys.insert(kid.clone(), raw);
        }
        if !pubkeys.is_empty() {
            r.checks_passed.push(format!("commerce_public_key_ids_bound({})", pubkeys.len()));
        }
    }

    // Validate checkpoints and verify Ed25519 signatures where present.
    let Some(checkpoints) = obj.get("checkpoints").and_then(Value::as_array) else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("commerce payload missing required \"checkpoints\" array".into());
        return;
    };

    let mut verified_sigs = 0usize;
    for (i, cp) in checkpoints.iter().enumerate() {
        let Some(cpo) = cp.as_object() else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!("commerce checkpoints[{i}] must be an object"));
            return;
        };
        let Some(stmt_val) = cpo.get("statement") else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!("commerce checkpoints[{i}] missing statement"));
            return;
        };
        let Some(stmt) = stmt_val.as_object() else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!("commerce checkpoints[{i}].statement must be an object"));
            return;
        };
        if stmt.get("version").and_then(Value::as_str) != Some("geometer-commerce-attest/1") {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!(
                "commerce checkpoints[{i}].statement.version must be \"geometer-commerce-attest/1\""
            ));
            return;
        }
        let first_seq = stmt.get("first_seq").and_then(Value::as_u64);
        let last_seq = stmt.get("last_seq").and_then(Value::as_u64);
        if let (Some(f), Some(l)) = (first_seq, last_seq) {
            if l + 1 < f {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("commerce checkpoints[{i}] invalid seq range {f}..={l}"));
                return;
            }
            if let Some(head) = stmt.get("head").and_then(Value::as_str) {
                if !is_hex_lower(head, 32) {
                    r.depth = VerificationDepth::Invalid;
                    r.errors.push(format!("commerce checkpoints[{i}].statement.head must be 64-hex"));
                    return;
                }
                if let Some(entry_hash) = seq_to_hash.get(&l)
                    && entry_hash != head
                {
                    r.depth = VerificationDepth::Invalid;
                    r.errors.push(format!(
                        "commerce checkpoints[{i}] head {head} does not match entry {l} hash {entry_hash}"
                    ));
                    return;
                }
            }
        }
        let Some(kid) = cpo.get("key_id").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!("commerce checkpoints[{i}] missing non-empty key_id"));
            return;
        };
        let Some(sig_str) = cpo.get("signature").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!("commerce checkpoints[{i}] missing signature"));
            return;
        };
        let Some(sig_bytes) = decode_sig_bytes(sig_str, 64) else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!(
                "commerce checkpoints[{i}].signature must be 64-byte base64 or 128-char hex"
            ));
            return;
        };

        if let Some(pk_bytes) = pubkeys.get(kid) {
            // Try canonical JSON statement digest, and also Go struct field order if all fields exist.
            let canon_stmt = canonical_json_bytes(stmt_val);
            let digest_canon = commerce_domain_digest("statement", &[&canon_stmt]);
            let mut ok = matches!(
                suite::verify(suite::ED25519, pk_bytes, &digest_canon, &sig_bytes),
                SigCheck::Valid
            );
            if !ok && let Some(go_bytes) = commerce_go_statement_bytes(stmt) {
                let digest_go = commerce_domain_digest("statement", &[&go_bytes]);
                ok = matches!(
                    suite::verify(suite::ED25519, pk_bytes, &digest_go, &sig_bytes),
                    SigCheck::Valid
                );
            }
            if ok {
                verified_sigs += 1;
            } else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "commerce checkpoints[{i}] Ed25519 signature verification failed for key_id {kid}"
                ));
                return;
            }
        }
    }

    if verified_sigs > 0 {
        r.checks_passed.push(format!(
            "commerce_checkpoint_ed25519_verified({verified_sigs})"
        ));
        r.depth = VerificationDepth::CryptographicVerified;
        r.notes.push(
            "Verified against embedded public_keys; pin the merchant key with `commerce-verify -pubkey <hex>` for full dispute audit."
                .into(),
        );
    } else {
        r.checks_passed.push(format!(
            "commerce_checkpoints_structure_valid({})",
            checkpoints.len()
        ));
        r.depth = VerificationDepth::StructuralEnvelopeVerified;
        r.notes.push(
            "No Ed25519 checkpoint signatures verified; run `commerce-verify` for full dispute pack verification."
                .into(),
        );
    }
}

/// Reconstructs Go `encoding/json` field order for `attest.Statement` so
/// checkpoints signed by the Go `commerce` producer verify seamlessly in Rust.
fn commerce_go_statement_bytes(stmt: &Map<String, Value>) -> Option<Vec<u8>> {
    let version = stmt.get("version")?;
    let chain = stmt.get("chain")?.as_object()?;
    let from = stmt.get("from")?;
    let to = stmt.get("to")?;
    let first_seq = stmt.get("first_seq")?;
    let last_seq = stmt.get("last_seq")?;
    let head = stmt.get("head")?;
    let previous = stmt.get("previous")?;

    let c_id = chain.get("id")?;
    let c_store = chain.get("store_id")?;
    let c_merchant = chain.get("merchant")?;
    let c_mode = chain.get("mode")?;

    let s = format!(
        "{{\"version\":{},\"chain\":{{\"id\":{},\"store_id\":{},\"merchant\":{},\"mode\":{}}},\"from\":{},\"to\":{},\"first_seq\":{},\"last_seq\":{},\"head\":{},\"previous\":{}}}",
        serde_json::to_string(version).ok()?,
        serde_json::to_string(c_id).ok()?,
        serde_json::to_string(c_store).ok()?,
        serde_json::to_string(c_merchant).ok()?,
        serde_json::to_string(c_mode).ok()?,
        serde_json::to_string(from).ok()?,
        serde_json::to_string(to).ok()?,
        serde_json::to_string(first_seq).ok()?,
        serde_json::to_string(last_seq).ok()?,
        serde_json::to_string(head).ok()?,
        serde_json::to_string(previous).ok()?,
    );
    Some(s.into_bytes())
}

// ============================================================================
// Profile 3: `markets` (`geometer-markets-attest/1`)
// ============================================================================

/// Computes the deterministic Markets chain ID:
/// `hex(SHA-256("geometer-markets-chain/1\0" || account_id || "\0" || mode))`.
pub fn markets_chain_id(account_id: &str, mode: &str) -> String {
    let mut h = sha2::Sha256::new();
    h.update(b"geometer-markets-chain/1");
    h.update([0u8]);
    h.update(account_id.as_bytes());
    h.update([0u8]);
    h.update(mode.as_bytes());
    hex::encode(h.finalize())
}

/// Computes the 16-hex display key ID for a Markets 32-byte Ed25519 public key:
/// `hex(SHA-256("geometer-markets-key/1\0" || pubkey_bytes)[..8])`.
pub fn markets_display_key_id(pubkey_bytes: &[u8]) -> String {
    let mut h = sha2::Sha256::new();
    h.update(b"geometer-markets-key/1");
    h.update([0u8]);
    h.update(pubkey_bytes);
    hex::encode(&h.finalize()[..8])
}

fn verify_markets_profile(payload: &Value, r: &mut ProfileVerificationReport) {
    if r.schema_version != "geometer-markets-attest/1" {
        r.depth = VerificationDepth::Unsupported;
        r.errors.push(format!(
            "unsupported markets schema_version {:?}; expected \"geometer-markets-attest/1\"",
            r.schema_version
        ));
        return;
    }

    let Some(obj) = payload.as_object() else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("markets payload must be a JSON object".into());
        return;
    };

    let manifest = obj.get("manifest").and_then(Value::as_object).unwrap_or(obj);

    // Check embedded version marker if present.
    if let Some(ver) = manifest
        .get("v")
        .or_else(|| manifest.get("format_version"))
        .or_else(|| obj.get("format_version"))
        .and_then(Value::as_str)
        && ver != "geometer-markets-attest/1"
    {
        r.depth = VerificationDepth::Unsupported;
        r.errors.push(format!(
            "unsupported markets manifest version {ver:?}; expected \"geometer-markets-attest/1\""
        ));
        return;
    }

    let Some(chain_id) = manifest
        .get("chain_id")
        .or_else(|| obj.get("chain_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("markets payload missing required non-empty \"chain_id\"".into());
        return;
    };

    // Validate mode and deterministic chain_id derivation when account_id + mode are present.
    if let Some(mode_val) = manifest.get("mode") {
        let Some(mode) = mode_val.as_str() else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("markets manifest.mode must be a string".into());
            return;
        };
        if !matches!(mode, "live" | "paper" | "backtest") {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!(
                "invalid markets mode {mode:?}; expected \"live\", \"paper\", or \"backtest\""
            ));
            return;
        }
        r.checks_passed.push(format!("markets_mode_valid({mode})"));

        if let Some(account_id) = manifest.get("account_id").and_then(Value::as_str) {
            let expected = markets_chain_id(account_id, mode);
            if chain_id != expected {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "markets chain_id mismatch: declared {chain_id}, computed {expected} for ({account_id}, {mode})"
                ));
                return;
            }
            r.checks_passed.push("markets_chain_id_derivation_verified".into());
        }
    }

    // Validate signer_pub_key & signer_key_id binding if present.
    let mut manifest_pubkey: Option<Vec<u8>> = None;
    if let Some(pk_hex) = manifest.get("signer_pub_key").and_then(Value::as_str) {
        if !is_hex_lower(pk_hex, 32) {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("markets signer_pub_key must be 64 lowercase hex chars (32 bytes)".into());
            return;
        }
        let raw = hex::decode(pk_hex).expect("validated 64-hex");
        if let Some(kid) = manifest.get("signer_key_id").and_then(Value::as_str) {
            let expected_kid = markets_display_key_id(&raw);
            if kid != expected_kid {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "markets signer_key_id {kid} does not match derived key id {expected_kid}"
                ));
                return;
            }
            r.checks_passed.push("markets_signer_key_id_bound".into());
        }
        manifest_pubkey = Some(raw);
    }

    // Validate entries hash chain if present.
    let mut seq_to_hash: BTreeMap<u64, String> = BTreeMap::new();
    if let Some(entries_val) = obj.get("entries") {
        let Some(entries) = entries_val.as_array() else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("markets entries must be an array".into());
            return;
        };
        let mut prev_hash: Option<String> = None;
        for (i, entry) in entries.iter().enumerate() {
            let Some(eo) = entry.as_object() else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("markets entries[{i}] must be an object"));
                return;
            };
            let expected_seq = (i as u64) + 1;
            if eo.get("seq").and_then(Value::as_u64) != Some(expected_seq) {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("markets entries[{i}] expected seq {expected_seq}"));
                return;
            }
            let prev = eo
                .get("prev_hash")
                .or_else(|| eo.get("prev"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let hash = eo
                .get("entry_hash")
                .or_else(|| eo.get("hash"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !is_hex_lower(prev, 32) || !is_hex_lower(hash, 32) {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("markets entries[{i}] requires 64-hex prev_hash and entry_hash"));
                return;
            }
            if let Some(ph) = &prev_hash
                && prev != ph
            {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "markets broken hash chain at seq {expected_seq}: prev {prev} != prior hash {ph}"
                ));
                return;
            }
            prev_hash = Some(hash.to_string());
            seq_to_hash.insert(expected_seq, hash.to_string());
        }
        r.checks_passed.push(format!("markets_hash_chain_links_valid({} entries)", entries.len()));
    }

    // Validate checkpoints & verify Ed25519 checkpoint signatures where present.
    let mut verified_sigs = 0usize;
    if let Some(cps_val) = obj.get("checkpoints") {
        let Some(cps) = cps_val.as_array() else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("markets checkpoints must be an array".into());
            return;
        };
        for (i, cp) in cps.iter().enumerate() {
            let Some(cpo) = cp.as_object() else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("markets checkpoints[{i}] must be an object"));
                return;
            };
            let seq = cpo
                .get("seq")
                .or_else(|| cpo.get("last_seq"))
                .and_then(Value::as_u64);
            let head = cpo
                .get("head_hash")
                .or_else(|| cpo.get("head"))
                .and_then(Value::as_str);
            if seq.is_none() || head.is_none_or(|h| !is_hex_lower(h, 32)) {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "markets checkpoints[{i}] requires numeric seq and 64-hex head_hash"
                ));
                return;
            }
            if let (Some(s), Some(h)) = (seq, head)
                && let Some(eh) = seq_to_hash.get(&s)
                && eh != h
            {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "markets checkpoints[{i}] head_hash {h} mismatches entry {s} hash {eh}"
                ));
                return;
            }

            let sig_str = cpo
                .get("signature")
                .or_else(|| cpo.get("sig"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty());
            let Some(sig_str) = sig_str else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("markets checkpoints[{i}] missing Ed25519 signature"));
                return;
            };
            let Some(sig_bytes) = decode_sig_bytes(sig_str, 64) else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "markets checkpoints[{i}] signature must be 64-byte hex or base64"
                ));
                return;
            };

            let cp_pk = cpo
                .get("signer_pub_key")
                .and_then(Value::as_str)
                .and_then(|s| is_hex_lower(s, 32).then(|| hex::decode(s).ok()).flatten())
                .or_else(|| manifest_pubkey.clone());

            if let Some(pk_bytes) = cp_pk {
                // Verify canonical checkpoint message (`geometer-markets-attest/1/checkpoint\0` || canonical_json(cp_without_sig)).
                let mut unsigned = cpo.clone();
                unsigned.remove("signature");
                unsigned.remove("sig");
                let mut msg = Vec::from(b"geometer-markets-attest/1/checkpoint\0".as_slice());
                msg.extend_from_slice(&canonical_json_bytes(&Value::Object(unsigned)));
                if matches!(
                    suite::verify(suite::ED25519, &pk_bytes, &msg, &sig_bytes),
                    SigCheck::Valid
                ) {
                    verified_sigs += 1;
                } else {
                    r.depth = VerificationDepth::Invalid;
                    r.errors.push(format!(
                        "markets checkpoints[{i}] Ed25519 signature verification failed"
                    ));
                    return;
                }
            }
        }
        if verified_sigs == 0 {
            r.checks_passed.push(format!("markets_checkpoints_structure_valid({})", cps.len()));
        }
    }

    r.checks_passed.push("markets_manifest_structure_valid".into());
    if verified_sigs > 0 {
        r.checks_passed.push(format!("markets_checkpoint_ed25519_verified({verified_sigs})"));
        r.depth = VerificationDepth::CryptographicVerified;
        r.notes.push(
            "Pin signing keys and verify OpenTimestamps anchors with `geometer-markets-verify --expect-key <key>`."
                .into(),
        );
    } else {
        r.depth = VerificationDepth::StructuralEnvelopeVerified;
        r.notes.push(
            "Full .tar.gz bundle, key-rotation, and OpenTimestamps anchor checks require `geometer-markets-verify`."
                .into(),
        );
    }
}

// ============================================================================
// Profile 4: `memory` / `geometerdb` (`geometer-memory-attest/1`)
// ============================================================================

/// Domain-separated signing preimage for Geometer Memory / GeometerDB receipts:
/// `b"geometer-memory-attest/1\0" || canonical_json_bytes(payload)`.
pub fn memory_signing_preimage(inner_payload: &Value) -> Vec<u8> {
    let jcs = canonical_json_bytes(inner_payload);
    let mut preimage = Vec::with_capacity(25 + jcs.len());
    preimage.extend_from_slice(b"geometer-memory-attest/1\0");
    preimage.extend_from_slice(&jcs);
    preimage
}

fn verify_memory_profile(_product: Product, payload: &Value, r: &mut ProfileVerificationReport) {
    if !matches!(
        r.schema_version.as_str(),
        "geometer-memory-attest/1" | "geometerdb-attest/1"
    ) {
        r.depth = VerificationDepth::Unsupported;
        r.errors.push(format!(
            "unsupported memory/geometerdb schema_version {:?}",
            r.schema_version
        ));
        return;
    }

    // Handle receipt chain (JSON array of signed receipts).
    if let Some(arr) = payload.as_array() {
        if arr.is_empty() {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("memory receipt chain must not be empty".into());
            return;
        }
        let mut all_signed = true;
        let mut prev_chain_hash: Option<String> = None;
        for (i, item) in arr.iter().enumerate() {
            let signed = verify_single_memory_receipt(item, r, Some(i));
            if !r.errors.is_empty() {
                return;
            }
            all_signed &= signed;
            let inner = item.get("payload").unwrap_or(item);
            if let Some(expected_prev) = &prev_chain_hash {
                let got_prev = inner.get("prev_receipt_hash").and_then(Value::as_str);
                if got_prev != Some(expected_prev.as_str()) {
                    r.depth = VerificationDepth::Invalid;
                    r.errors.push(format!(
                        "memory receipt chain link mismatch at index {i}: expected prev_receipt_hash {expected_prev}, got {got_prev:?}"
                    ));
                    return;
                }
            }
            let item_hash = hex::encode(sha2::Sha256::digest(&canonical_json_bytes(item)));
            prev_chain_hash = Some(item_hash);
        }
        r.checks_passed.push(format!("memory_receipt_chain_links_valid({} receipts)", arr.len()));
        r.depth = if all_signed {
            VerificationDepth::CryptographicVerified
        } else {
            VerificationDepth::StructuralEnvelopeVerified
        };
        return;
    }

    let signed = verify_single_memory_receipt(payload, r, None);
    if !r.errors.is_empty() {
        return;
    }
    if signed {
        r.depth = VerificationDepth::CryptographicVerified;
        r.notes.push(
            "Verified Ed25519 signature over domain-separated canonical payload; pin signer key with `memory-verify auto --pubkey <hex>`."
                .into(),
        );
    } else {
        r.depth = VerificationDepth::StructuralEnvelopeVerified;
        r.notes.push(
            "Receipt has no verifiable Ed25519 signature pair; run `memory-verify` or `geometerdb-verify` with signed receipts."
                .into(),
        );
    }
}

/// Verifies a single Memory / GeometerDB receipt object. Returns `true` if an
/// Ed25519 signature was cryptographically verified.
fn verify_single_memory_receipt(
    item: &Value,
    r: &mut ProfileVerificationReport,
    idx: Option<usize>,
) -> bool {
    let prefix = idx.map(|i| format!("receipt[{i}]: ")).unwrap_or_default();
    let Some(obj) = item.as_object() else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push(format!("{prefix}memory receipt must be a JSON object"));
        return false;
    };

    let (inner_val, inner) = match obj.get("payload") {
        Some(v) if v.is_object() => (v, v.as_object().unwrap()),
        Some(_) => {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!("{prefix}memory receipt.payload must be an object"));
            return false;
        }
        None => (item, obj),
    };

    if let Some(sv) = inner.get("schema_version").and_then(Value::as_str)
        && !matches!(sv, "geometer-memory-attest/1" | "geometerdb-attest/1")
    {
        r.depth = VerificationDepth::Unsupported;
        r.errors.push(format!("{prefix}unsupported memory receipt schema_version {sv:?}"));
        return false;
    }

    let Some(kind) = inner.get("kind").and_then(Value::as_str) else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push(format!("{prefix}memory receipt missing required \"kind\""));
        return false;
    };

    match kind {
        "context_receipt" | "ContextReceipt" => {
            if inner.get("receipt_id").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty())
                || inner.get("tenant_id").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty())
            {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("{prefix}context_receipt requires non-empty receipt_id and tenant_id"));
                return false;
            }
            for digest_field in ["memory_snapshot_id", "taxonomy_snapshot_id", "query_digest"] {
                if inner
                    .get(digest_field)
                    .and_then(Value::as_str)
                    .is_none_or(|s| !is_hex_lower(s, 32))
                {
                    r.depth = VerificationDepth::Invalid;
                    r.errors.push(format!(
                        "{prefix}context_receipt.{digest_field} must be 64-char lowercase hex SHA-256"
                    ));
                    return false;
                }
            }
            if !inner.get("facts").is_some_and(Value::is_array) {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("{prefix}context_receipt requires \"facts\" array"));
                return false;
            }
            r.checks_passed.push(format!("{prefix}memory_context_receipt_structure_and_digests_valid"));
        }
        "action_receipt" | "ActionReceipt" => {
            if inner.get("receipt_id").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty())
                || inner.get("tenant_id").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty())
            {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("{prefix}action_receipt requires non-empty receipt_id and tenant_id"));
                return false;
            }
            let has_valid_digest = ["context_receipt_hash", "memory_snapshot_id"]
                .iter()
                .any(|k| inner.get(*k).and_then(Value::as_str).is_some_and(|s| is_hex_lower(s, 32)));
            if !has_valid_digest {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "{prefix}action_receipt requires 64-hex context_receipt_hash or memory_snapshot_id"
                ));
                return false;
            }
            r.checks_passed.push(format!("{prefix}memory_action_receipt_structure_valid"));
        }
        "erasure_receipt" | "ErasureReceipt" => {
            if inner.get("receipt_id").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty())
                || inner.get("tenant_id").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty())
            {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("{prefix}erasure_receipt requires non-empty receipt_id and tenant_id"));
                return false;
            }
            if inner
                .get("subject_digest_hmac")
                .and_then(Value::as_str)
                .is_none_or(|s| !is_hex_lower(s, 32))
            {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "{prefix}erasure_receipt.subject_digest_hmac must be 64-char lowercase hex"
                ));
                return false;
            }
            // Enforce 4-plane zero-recall erasure invariant.
            for probe in ["probe_sql_hits", "probe_bm25_hits", "probe_vector_hits", "probe_ppr_hits"] {
                if inner.get(probe).and_then(Value::as_u64) != Some(0) {
                    r.depth = VerificationDepth::Invalid;
                    r.errors.push(format!(
                        "{prefix}erasure_receipt 4-plane zero-recall violation: {probe} must be 0"
                    ));
                    return false;
                }
            }
            r.checks_passed.push(format!("{prefix}memory_erasure_receipt_zero_recall_valid"));
        }
        "snapshot_manifest" | "SnapshotManifest" => {
            if inner.get("tenant_id").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty()) {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("{prefix}snapshot_manifest requires non-empty tenant_id"));
                return false;
            }
            for digest_field in ["memory_snapshot_id", "taxonomy_snapshot_id"] {
                if inner
                    .get(digest_field)
                    .and_then(Value::as_str)
                    .is_none_or(|s| !is_hex_lower(s, 32))
                {
                    r.depth = VerificationDepth::Invalid;
                    r.errors.push(format!(
                        "{prefix}snapshot_manifest.{digest_field} must be 64-char lowercase hex"
                    ));
                    return false;
                }
            }
            let Some(digests) = inner.get("active_fact_digests").and_then(Value::as_array) else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("{prefix}snapshot_manifest requires active_fact_digests array"));
                return false;
            };
            if digests.iter().any(|d| d.as_str().is_none_or(|s| !is_hex_lower(s, 32))) {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("{prefix}snapshot_manifest active_fact_digests entries must be 64-hex"));
                return false;
            }
            if let Some(fc) = inner.get("fact_count").and_then(Value::as_u64)
                && fc as usize != digests.len()
            {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "{prefix}snapshot_manifest fact_count ({fc}) != active_fact_digests.len() ({})",
                    digests.len()
                ));
                return false;
            }
            r.checks_passed.push(format!("{prefix}memory_snapshot_manifest_valid"));
        }
        "terms_acceptance" => {
            if inner.get("receipt_id").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty())
                || inner.get("tenant_id").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty())
            {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("{prefix}terms_acceptance requires receipt_id and tenant_id"));
                return false;
            }
            r.checks_passed.push(format!("{prefix}memory_terms_acceptance_valid"));
        }
        other => {
            r.depth = VerificationDepth::Unsupported;
            r.errors.push(format!("{prefix}unsupported memory receipt kind {other:?}"));
            return false;
        }
    }

    // Verify Ed25519 signature if signer_public_key_hex & signature_hex are present.
    let pk_opt = obj.get("signer_public_key_hex").and_then(Value::as_str);
    let sig_opt = obj.get("signature_hex").and_then(Value::as_str);
    match (pk_opt, sig_opt) {
        (Some(pk_hex), Some(sig_hex)) => {
            if !is_hex_lower(pk_hex, 32) || !is_hex_lower(sig_hex, 64) {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "{prefix}memory receipt signer_public_key_hex (64-hex) / signature_hex (128-hex) malformed"
                ));
                return false;
            }
            let preimage = memory_signing_preimage(inner_val);
            if crate::verify_sig(pk_hex, &preimage, sig_hex) {
                r.checks_passed.push(format!("{prefix}memory_receipt_ed25519_verified"));
                true
            } else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("{prefix}memory receipt Ed25519 signature verification failed"));
                false
            }
        }
        (Some(_), None) | (None, Some(_)) => {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!(
                "{prefix}memory receipt must supply both signer_public_key_hex and signature_hex"
            ));
            false
        }
        (None, None) => false,
    }
}

// ============================================================================
// Profile 5: `trust` / `privacy` (`gtv1.` / trust receipt)
// ============================================================================

fn verify_trust_profile(payload: &Value, r: &mut ProfileVerificationReport) {
    // 1. Raw JSON string `gtv1.` vault record token.
    if let Some(s) = payload.as_str() {
        verify_gtv1_token(s, r);
        return;
    }

    let Some(obj) = payload.as_object() else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("trust/privacy payload must be a JSON object or gtv1 token string".into());
        return;
    };

    // 2. Wrapped object holding a `gtv1.` record token.
    if obj.get("record_format").and_then(Value::as_str) == Some("gtv1")
        || obj.get("record").and_then(Value::as_str).is_some_and(|s| s.starts_with("gtv1."))
    {
        if let Some(rec) = obj.get("record").and_then(Value::as_str) {
            verify_gtv1_token(rec, r);
        } else {
            r.checks_passed.push("trust_vault_record_format_gtv1_valid".into());
            r.depth = VerificationDepth::StructuralEnvelopeVerified;
        }
        return;
    }

    // 3. `geometer.trust-receipts` exported receipt bundle (pack + anchor + blobs).
    if obj.get("format").and_then(Value::as_str) == Some("geometer.trust-receipts") {
        if obj.get("v").and_then(Value::as_u64) != Some(1) {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("geometer.trust-receipts bundle requires v == 1".into());
            return;
        }
        if !obj.contains_key("pack") || !obj.contains_key("anchor") {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("geometer.trust-receipts bundle requires pack and anchor".into());
            return;
        }
        let Some(blobs) = obj.get("blobs").and_then(Value::as_array) else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("geometer.trust-receipts bundle requires blobs array".into());
            return;
        };
        for (i, b) in blobs.iter().enumerate() {
            let Some(bo) = b.as_object() else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("trust-receipts blobs[{i}] must be an object"));
                return;
            };
            let Some(dig) = bo.get("digest").and_then(Value::as_str) else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("trust-receipts blobs[{i}] missing digest"));
                return;
            };
            let Some(data_b64) = bo.get("data").and_then(Value::as_str) else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("trust-receipts blobs[{i}] missing base64 data"));
                return;
            };
            let Some(raw) = decode_base64(data_b64) else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("trust-receipts blobs[{i}].data is not valid base64"));
                return;
            };
            let computed = format!("sha256:{}", hex::encode(sha2::Sha256::digest(&raw)));
            if computed != dig {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "trust-receipts blobs[{i}] digest mismatch: declared {dig}, computed {computed}"
                ));
                return;
            }
        }
        r.checks_passed.push(format!("trust_receipts_bundle_blobs_verified({})", blobs.len()));
        r.depth = VerificationDepth::StructuralEnvelopeVerified;
        r.notes.push(
            "Hardware TEE attestation (AMD SEV-SNP / Intel TDX) and Sigstore provenance require `trust-verify`."
                .into(),
        );
        return;
    }

    // 4. `geometer.trust.vault-key-file` metadata check.
    if obj.get("format").and_then(Value::as_str) == Some("geometer.trust.vault-key-file") {
        if obj.get("v").and_then(Value::as_u64) != Some(1) {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("vault-key-file requires v == 1".into());
            return;
        }
        r.checks_passed.push("trust_vault_key_file_v1_valid".into());
        r.depth = VerificationDepth::StructuralEnvelopeVerified;
        return;
    }

    // 5. Trust receipt (`vault` | `masked-ai` | `sealed-ai`) with strict non-mixing invariant.
    let Some(mode) = obj.get("mode").and_then(Value::as_str) else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push(
            "trust receipt missing required \"mode\" (expected \"vault\", \"masked-ai\", or \"sealed-ai\")".into(),
        );
        return;
    };

    if !matches!(mode, "vault" | "masked-ai" | "sealed-ai") {
        r.depth = VerificationDepth::Invalid;
        r.errors.push(format!(
            "invalid trust receipt mode {mode:?}; expected \"vault\", \"masked-ai\", or \"sealed-ai\""
        ));
        return;
    }
    r.checks_passed.push(format!("trust_receipt_mode_valid({mode})"));

    // Enforce the strict non-mixing invariant: a receipt for one privacy mode
    // MUST contain its own section and MUST NEVER carry another mode's section.
    let sections = [("vault", "vault"), ("sealed_ai", "sealed-ai"), ("masked_ai", "masked-ai")];
    for (field, expected_mode) in sections {
        let present = obj.contains_key(field);
        if mode == expected_mode && !present {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!(
                "trust receipt for mode {mode:?} missing required section \"{field}\""
            ));
            return;
        }
        if mode != expected_mode && present {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!(
                "trust receipt violates non-mixing invariant: mode {mode:?} must not contain \"{field}\""
            ));
            return;
        }
    }
    r.checks_passed.push("trust_receipt_non_mixing_invariant_held".into());

    // Validate outcome consistency if present.
    if let Some(outcome) = obj.get("outcome").and_then(Value::as_str) {
        let valid_outcome = match mode {
            "vault" => outcome == "key-event",
            "sealed-ai" | "masked-ai" => matches!(outcome, "sent" | "refused"),
            _ => false,
        };
        if !valid_outcome {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!(
                "trust receipt outcome {outcome:?} is invalid for mode {mode:?}"
            ));
            return;
        }
    }

    // Mode-specific attestation / envelope field checks.
    match mode {
        "sealed-ai" => {
            let Some(sealed) = obj.get("sealed_ai").and_then(Value::as_object) else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push("trust receipt sealed_ai must be an object".into());
                return;
            };
            let Some(tee) = sealed.get("tee").and_then(Value::as_str) else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push("trust sealed_ai section missing required \"tee\"".into());
                return;
            };
            if !matches!(tee, "amd-sev-snp" | "intel-tdx") {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "unsupported sealed_ai.tee {tee:?}; expected \"amd-sev-snp\" or \"intel-tdx\""
                ));
                return;
            }
            for dig_field in ["evidence", "report", "key_config"] {
                if let Some(d) = sealed.get(dig_field)
                    && d.as_str().is_none_or(|s| geo_contracts::Digest::parse(s).is_none())
                {
                    r.depth = VerificationDepth::Invalid;
                    r.errors.push(format!("sealed_ai.{dig_field} must be a valid sha256:<64-hex> digest"));
                    return;
                }
            }
            if let Some(m) = sealed.get("measurement")
                && m.as_str().is_none_or(|s| !is_hex_lower(s, 48))
            {
                r.depth = VerificationDepth::Invalid;
                r.errors.push("sealed_ai.measurement must be 96 lowercase hex chars (48-byte TEE launch measurement)".into());
                return;
            }
            r.checks_passed.push(format!("trust_sealed_ai_attestation_fields_valid({tee})"));
            r.notes.push(
                "Hardware TEE signature chain (AMD SEV-SNP / Intel TDX) and Sigstore provenance require `trust-verify`."
                    .into(),
            );
        }
        "vault" => {
            let Some(vault) = obj.get("vault").and_then(Value::as_object) else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push("trust receipt vault must be an object".into());
                return;
            };
            if let Some(rf) = vault.get("record_format")
                && rf.as_str() != Some("gtv1")
            {
                r.depth = VerificationDepth::Invalid;
                r.errors.push("vault.record_format must be \"gtv1\"".into());
                return;
            }
            if let Some(kid) = vault.get("kid")
                && kid.as_str().is_none_or(|s| s.trim().is_empty())
            {
                r.depth = VerificationDepth::Invalid;
                r.errors.push("vault.kid must be non-empty".into());
                return;
            }
            r.checks_passed.push("trust_vault_receipt_fields_valid".into());
            r.notes.push(
                "Vault receipt covers key-lifecycle metadata only; run `trust-verify` to check full receipt ledger."
                    .into(),
            );
        }
        "masked-ai" => {
            if !obj.get("masked_ai").is_some_and(Value::is_object) {
                r.depth = VerificationDepth::Invalid;
                r.errors.push("trust receipt masked_ai must be an object".into());
                return;
            }
            r.checks_passed.push("trust_masked_ai_receipt_fields_valid".into());
            r.notes.push(
                "Masked AI is pattern-based redaction, not confidential encryption; unmasked text is visible to the model provider."
                    .into(),
            );
        }
        _ => unreachable!(),
    }

    r.depth = VerificationDepth::StructuralEnvelopeVerified;
}

fn verify_gtv1_token(token: &str, r: &mut ProfileVerificationReport) {
    let Some(rest) = token.strip_prefix("gtv1.") else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("gtv1 vault record must begin with \"gtv1.\"".into());
        return;
    };
    let parts: Vec<&str> = rest.split('.').collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty() || !is_base64url(p)) {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("gtv1 vault record must have non-empty base64url dot-separated segments".into());
        return;
    }
    r.checks_passed.push("trust_gtv1_token_structure_valid".into());
    r.depth = VerificationDepth::StructuralEnvelopeVerified;
    r.notes.push("Decryption and AEAD tag verification of gtv1 records require vault key material via `trust-verify`.".into());
}

// ============================================================================
// Profile 6: `quantum` (`quantum:v1:` / `quantum-pack/v1`)
// ============================================================================

fn verify_quantum_profile(payload: &Value, r: &mut ProfileVerificationReport) {
    let sv_ok = r.schema_version.starts_with("quantum:v1")
        || r.schema_version.starts_with("quantum-pack/v1");
    if !sv_ok {
        r.depth = VerificationDepth::Unsupported;
        r.errors.push(format!(
            "unsupported quantum schema_version {:?}; expected quantum:v1* or quantum-pack/v1",
            r.schema_version
        ));
        return;
    }

    let Some(obj) = payload.as_object() else {
        r.depth = VerificationDepth::Invalid;
        r.errors.push("quantum payload must be a JSON object".into());
        return;
    };

    if let Some(fv) = obj.get("format_version").and_then(Value::as_str)
        && !fv.starts_with("quantum-pack/v1")
        && !fv.starts_with("quantum:v1")
    {
        r.depth = VerificationDepth::Unsupported;
        r.errors.push(format!("unsupported quantum format_version {fv:?}"));
        return;
    }

    if let Some(ce) = obj.get("canonical_encoding").and_then(Value::as_str)
        && ce != "jcs"
    {
        r.depth = VerificationDepth::Invalid;
        r.errors.push(format!("quantum canonical_encoding must be \"jcs\", got {ce:?}"));
        return;
    }

    // 1. Validate canonical `quantum:v1:<64-lowercase-hex>` digest structure.
    let mut primary_digest: Option<&str> = None;
    for key in ["pack_digest", "digest", "entry_hash", "checkpoint_digest"] {
        if let Some(v) = obj.get(key) {
            let Some(s) = v.as_str() else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("quantum {key} must be a string"));
                return;
            };
            if !is_quantum_v1_digest(s) {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "quantum {key} must match quantum:v1:<64-lowercase-hex>, got {s:?}"
                ));
                return;
            }
            if primary_digest.is_none() {
                primary_digest = Some(s);
            }
        }
    }
    if primary_digest.is_none() {
        r.depth = VerificationDepth::Invalid;
        r.errors.push(
            "quantum payload missing required quantum:v1:<64-hex> digest (pack_digest, digest, entry_hash, or checkpoint_digest)".into(),
        );
        return;
    }
    r.checks_passed.push("quantum_v1_canonical_digest_format_valid".into());

    // 2. Validate file manifest path hygiene and per-file `quantum:v1:` digests if present.
    if let Some(files_val) = obj.get("files") {
        let Some(files) = files_val.as_array() else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("quantum files must be an array".into());
            return;
        };
        for (i, f) in files.iter().enumerate() {
            let Some(fo) = f.as_object() else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("quantum files[{i}] must be an object"));
                return;
            };
            let Some(path) = fo.get("path").and_then(Value::as_str) else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("quantum files[{i}] missing path"));
                return;
            };
            if !is_safe_rel_path(path) {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "quantum files[{i}] path {path:?} violates path-hygiene rules (no traversal, absolute paths, or backslashes)"
                ));
                return;
            }
            let Some(sha) = fo.get("sha256").and_then(Value::as_str) else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("quantum files[{i}] missing sha256"));
                return;
            };
            if !is_quantum_v1_digest(sha) {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("quantum files[{i}].sha256 must match quantum:v1:<64-hex>"));
                return;
            }
        }
        r.checks_passed.push(format!("quantum_manifest_files_and_path_hygiene_valid({})", files.len()));
    }

    // 3. Validate 7-result-type honesty classification across assets / results / findings.
    let mut checked_classifications = 0usize;
    let mut saw_unknown = false;
    for top_key in ["quantum_status", "result_type"] {
        if let Some(v) = obj.get(top_key) {
            let Some(s) = v.as_str() else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("quantum {top_key} must be a string"));
                return;
            };
            if !QUANTUM_RESULT_TYPES.contains(&s) {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!(
                    "invalid quantum {top_key} {s:?}; must be one of the 7 honesty types: {}",
                    QUANTUM_RESULT_TYPES.join(", ")
                ));
                return;
            }
            checked_classifications += 1;
            if s == "unknown" {
                saw_unknown = true;
            }
        }
    }
    for list_key in ["assets", "results", "findings"] {
        if let Some(list_val) = obj.get(list_key) {
            let Some(items) = list_val.as_array() else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push(format!("quantum {list_key} must be an array"));
                return;
            };
            for (i, item) in items.iter().enumerate() {
                let Some(io) = item.as_object() else {
                    r.depth = VerificationDepth::Invalid;
                    r.errors.push(format!("quantum {list_key}[{i}] must be an object"));
                    return;
                };
                for field in ["quantum_status", "result_type"] {
                    if let Some(v) = io.get(field) {
                        let Some(s) = v.as_str() else {
                            r.depth = VerificationDepth::Invalid;
                            r.errors.push(format!("quantum {list_key}[{i}].{field} must be a string"));
                            return;
                        };
                        if !QUANTUM_RESULT_TYPES.contains(&s) {
                            r.depth = VerificationDepth::Invalid;
                            r.errors.push(format!(
                                "invalid quantum {list_key}[{i}].{field} {s:?}; must be one of: {}",
                                QUANTUM_RESULT_TYPES.join(", ")
                            ));
                            return;
                        }
                        checked_classifications += 1;
                        if s == "unknown" {
                            saw_unknown = true;
                        }
                    }
                }
            }
        }
    }
    if checked_classifications > 0 {
        r.checks_passed.push(format!(
            "quantum_7_type_honesty_classification_valid({checked_classifications})"
        ));
    }
    if saw_unknown {
        r.notes.push(
            "Payload contains 'unknown' quantum classification(s); unknown never promotes to post-quantum.".into(),
        );
    }

    // 4. Validate dual-signature (`ed25519+ml-dsa-65`) metadata, anti-downgrade
    //    invariant, and verify real Ed25519 + FIPS 204 ML-DSA-65 signatures when
    //    both signature bytes and public_key material are present.
    let mut crypto_verified = false;
    if let Some(sig_val) = obj.get("signature") {
        let Some(sig) = sig_val.as_object() else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("quantum signature must be an object".into());
            return;
        };
        if let Some(kid) = sig.get("key_id")
            && kid.as_str().is_none_or(|s| s.trim().is_empty())
        {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("quantum signature.key_id must not be empty".into());
            return;
        }
        let Some(alg) = sig.get("algorithm_suite").and_then(Value::as_str) else {
            r.depth = VerificationDepth::Invalid;
            r.errors.push("quantum signature missing required algorithm_suite".into());
            return;
        };
        let is_dual = alg.eq_ignore_ascii_case("ed25519+ml-dsa-65");
        let is_classical = alg.eq_ignore_ascii_case("ed25519");
        if !is_dual && !is_classical {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!(
                "unsupported quantum signature algorithm_suite {alg:?}; expected Ed25519+ML-DSA-65 or Ed25519"
            ));
            return;
        }
        // Anti-downgrade: outer envelope declaring ed25519+ml-dsa-65 cannot wrap a classical-only signature.
        if r.signature_suite.as_deref() == Some("ed25519+ml-dsa-65") && !is_dual {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(
                "refusing dual-signature downgrade: envelope declares ed25519+ml-dsa-65 but inner signature is classical-only".into(),
            );
            return;
        }

        let sig_digest = sig.get("digest").and_then(Value::as_str);
        if let (Some(sd), Some(pd)) = (sig_digest, primary_digest)
            && sd != pd
        {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(format!(
                "quantum signature.digest ({sd}) does not match pack digest ({pd})"
            ));
            return;
        }

        let ed_sig_b64 = sig.get("ed25519_sig_b64").and_then(Value::as_str).filter(|s| !s.is_empty());
        let pq_sig_b64 = sig.get("mldsa65_sig_b64").and_then(Value::as_str).filter(|s| !s.is_empty());

        // Anti-downgrade: a dual signature carrying ed25519_sig_b64 MUST also carry mldsa65_sig_b64.
        if is_dual && ed_sig_b64.is_some() && pq_sig_b64.is_none() {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(
                "refusing dual-signature downgrade: algorithm_suite is Ed25519+ML-DSA-65 but mldsa65_sig_b64 is missing".into(),
            );
            return;
        }
        if is_classical && pq_sig_b64.is_some() {
            r.depth = VerificationDepth::Invalid;
            r.errors.push(
                "inconsistent quantum signature: algorithm_suite is Ed25519 but mldsa65_sig_b64 is present".into(),
            );
            return;
        }
        r.checks_passed.push(format!("quantum_signature_metadata_valid({alg})"));

        // Cryptographic verification when both signature bytes and public_key are embedded.
        if let (Some(ed_b64), Some(pub_obj)) = (ed_sig_b64, obj.get("public_key").and_then(Value::as_object)) {
            let signed_digest = sig_digest.or(primary_digest).unwrap();
            let payload_msg = format!("quantum:v1:sig:{signed_digest}");
            let Some(ed_pk_b64) = pub_obj.get("ed25519_pub_b64").and_then(Value::as_str) else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push("quantum public_key missing ed25519_pub_b64".into());
                return;
            };
            let (Some(ed_pk), Some(ed_sig)) = (decode_base64(ed_pk_b64), decode_base64(ed_b64)) else {
                r.depth = VerificationDepth::Invalid;
                r.errors.push("quantum Ed25519 key or signature is not valid base64".into());
                return;
            };
            if !matches!(
                suite::verify(suite::ED25519, &ed_pk, payload_msg.as_bytes(), &ed_sig),
                SigCheck::Valid
            ) {
                r.depth = VerificationDepth::Invalid;
                r.errors.push("quantum Ed25519 signature verification failed".into());
                return;
            }
            r.checks_passed.push("quantum_ed25519_signature_verified".into());

            if is_dual {
                let pq_b64 = pq_sig_b64.expect("checked above");
                let Some(pq_pk_b64) = pub_obj.get("mldsa65_pub_b64").and_then(Value::as_str) else {
                    r.depth = VerificationDepth::Invalid;
                    r.errors.push("quantum public_key missing mldsa65_pub_b64 for dual signature".into());
                    return;
                };
                let (Some(pq_pk), Some(pq_sig)) = (decode_base64(pq_pk_b64), decode_base64(pq_b64)) else {
                    r.depth = VerificationDepth::Invalid;
                    r.errors.push("quantum ML-DSA-65 key or signature is not valid base64".into());
                    return;
                };
                if !matches!(
                    suite::verify(suite::ML_DSA_65, &pq_pk, payload_msg.as_bytes(), &pq_sig),
                    SigCheck::Valid
                ) {
                    r.depth = VerificationDepth::Invalid;
                    r.errors.push("quantum ML-DSA-65 (FIPS 204) signature verification failed".into());
                    return;
                }
                r.checks_passed.push("quantum_ml_dsa_65_signature_verified".into());
                crypto_verified = true;
            } else {
                r.notes.push(
                    "pack is NOT post-quantum signed (Ed25519 only; ML-DSA-65 signature absent)".into(),
                );
                crypto_verified = true;
            }
        }
    }

    if crypto_verified {
        r.depth = VerificationDepth::CryptographicVerified;
        r.notes.push(
            "Verified against embedded public_key; pin key bundle with `quantum-verify verify --trusted-key <file>` for full directory audit."
                .into(),
        );
    } else {
        r.depth = VerificationDepth::StructuralEnvelopeVerified;
        r.notes.push(
            "Full on-disk file hashing, history hash chain, and trusted-key pinning require `quantum-verify verify`."
                .into(),
        );
    }
}

// ============================================================================
// Pure-Rust Formatting & Encoding Helpers (zero extra crate dependencies)
// ============================================================================

fn is_hex_lower(s: &str, expected_bytes: usize) -> bool {
    s.len() == expected_bytes * 2
        && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_quantum_v1_digest(s: &str) -> bool {
    s.strip_prefix("quantum:v1:").is_some_and(|h| is_hex_lower(h, 32))
}

fn is_base64url(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'=')
}

fn is_safe_rel_path(rel: &str) -> bool {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') {
        return false;
    }
    if rel.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return false;
        }
    }
    true
}

/// Decode a signature string encoded as either hex or standard base64 into an
/// exact byte length (e.g., 64 bytes for Ed25519).
fn decode_sig_bytes(s: &str, expected_len: usize) -> Option<Vec<u8>> {
    if s.len() == expected_len * 2 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        if let Ok(b) = hex::decode(s)
            && b.len() == expected_len
        {
            return Some(b);
        }
    }
    decode_base64(s).filter(|b| b.len() == expected_len)
}

/// Minimal RFC 4648 standard / base64url decoder with zero external dependencies.
fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    let val = |c: u8| -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    let mut padded = false;
    for &c in &bytes {
        if c == b'=' {
            padded = true;
            continue;
        }
        if padded {
            return None;
        }
        let v = val(c)? as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}
