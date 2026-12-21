//! Common outer envelope (`geometer.envelope/1`) and cross-product artifact
//! inspection/routing for every Geometer verifier.
//!
//! This module is pure offline verification and inspection code: zero network,
//! zero database, zero async runtime, and zero extra crate dependencies beyond
//! `sha2`, `hex`, and `serde_json`.

use serde_json::{Map, Value};
use sha2::Digest as _;
use std::fmt;

/// Canonical outer envelope version string.
pub const ENVELOPE_VERSION: &str = "geometer.envelope/1";

/// Geometer product identifier carried in `geometer.envelope/1` headers and
/// returned by [`detect_artifact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Product {
    Agents,
    Commerce,
    Markets,
    Memory,
    GeometerDb,
    Quantum,
    Trust,
}

impl Product {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::Commerce => "commerce",
            Self::Markets => "markets",
            Self::Memory => "memory",
            Self::GeometerDb => "geometerdb",
            Self::Quantum => "quantum",
            Self::Trust => "trust",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "agents" => Some(Self::Agents),
            "commerce" => Some(Self::Commerce),
            "markets" => Some(Self::Markets),
            "memory" => Some(Self::Memory),
            "geometerdb" => Some(Self::GeometerDb),
            "quantum" => Some(Self::Quantum),
            "trust" => Some(Self::Trust),
            _ => None,
        }
    }

    /// Standalone verifier binary name for this product.
    pub fn verifier_bin(self) -> &'static str {
        match self {
            Self::Agents => "geo-verify",
            Self::Commerce => "commerce-verify",
            Self::Markets => "geometer-markets-verify",
            Self::Memory => "memory-verify",
            Self::GeometerDb => "geometerdb-verify",
            Self::Quantum => "quantum-verify",
            Self::Trust => "trust-verify",
        }
    }

    /// Suggested standalone verification command for the given format and path.
    pub fn command_hint(self, format: &str, path: &str) -> String {
        match self {
            Self::Agents => {
                if format.eq_ignore_ascii_case("SystemAssessment")
                    || format.contains("assessment")
                    || format.contains("Assessment")
                {
                    format!("geo-verify assessment {path} --trust-key <key.json>")
                } else {
                    format!("geo-verify {path} --anchor <anchor.json>")
                }
            }
            Self::Commerce => format!("commerce-verify {path}"),
            Self::Markets => format!("geometer-markets-verify {path}"),
            Self::Memory => format!("memory-verify auto {path}"),
            Self::GeometerDb => format!("geometerdb-verify auto {path}"),
            Self::Quantum => format!("quantum-verify verify {path}"),
            Self::Trust => format!("trust-verify {path}"),
        }
    }
}

impl fmt::Display for Product {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Cryptographic signature suite declared in `geometer.envelope/1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureSuite {
    Ed25519,
    MlDsa65,
    Ed25519MlDsa65,
}

impl SignatureSuite {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ed25519 => "ed25519",
            Self::MlDsa65 => "ml-dsa-65",
            Self::Ed25519MlDsa65 => "ed25519+ml-dsa-65",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ed25519" => Some(Self::Ed25519),
            "ml-dsa-65" => Some(Self::MlDsa65),
            "ed25519+ml-dsa-65" => Some(Self::Ed25519MlDsa65),
            _ => None,
        }
    }
}

impl fmt::Display for SignatureSuite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Header fields of a `geometer.envelope/1` document.
#[derive(Debug, Clone, PartialEq)]
pub struct EnvelopeHeader {
    pub envelope: String,
    pub product: Product,
    pub format: String,
    pub schema_version: String,
    pub digest: String,
    pub signature_suite: SignatureSuite,
    pub anchor: Option<Value>,
}

impl EnvelopeHeader {
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("envelope".into(), Value::String(self.envelope.clone()));
        obj.insert("product".into(), Value::String(self.product.as_str().into()));
        obj.insert("format".into(), Value::String(self.format.clone()));
        obj.insert("schema_version".into(), Value::String(self.schema_version.clone()));
        obj.insert("digest".into(), Value::String(self.digest.clone()));
        obj.insert("signature_suite".into(), Value::String(self.signature_suite.as_str().into()));
        if let Some(anchor) = &self.anchor {
            obj.insert("anchor".into(), anchor.clone());
        }
        Value::Object(obj)
    }
}

/// A full `geometer.envelope/1` wrapper holding metadata, payload digest, and
/// the verbatim product artifact JSON payload.
#[derive(Debug, Clone, PartialEq)]
pub struct CommonEnvelope {
    pub header: EnvelopeHeader,
    pub payload: Value,
}

impl CommonEnvelope {
    /// Serialize the envelope to a JSON object with deterministic field order.
    pub fn to_json(&self) -> Value {
        let mut v = self.header.to_json();
        if let Some(obj) = v.as_object_mut() {
            obj.insert("payload".into(), self.payload.clone());
        }
        v
    }

    /// Parse and validate a `geometer.envelope/1` JSON object and verify that
    /// `digest` matches the SHA-256 digest of `payload`.
    pub fn from_json(value: &Value) -> Result<Self, EnvelopeError> {
        let obj = value
            .as_object()
            .ok_or_else(|| EnvelopeError::InvalidJson("envelope must be a JSON object".into()))?;

        let envelope = required_nonempty_str(obj, "envelope")?;
        if envelope != ENVELOPE_VERSION {
            return Err(EnvelopeError::UnsupportedEnvelope(envelope.into()));
        }

        let product_raw = required_nonempty_str(obj, "product")?;
        let product = Product::parse(product_raw).ok_or_else(|| EnvelopeError::InvalidField {
            field: "product",
            detail: format!(
                "unknown product {product_raw:?}; expected one of agents, commerce, markets, memory, geometerdb, quantum, trust"
            ),
        })?;

        let format = required_nonempty_str(obj, "format")?.to_string();
        let schema_version = required_nonempty_str(obj, "schema_version")?.to_string();

        let digest = required_nonempty_str(obj, "digest")?.to_string();
        if geo_contracts::Digest::parse(&digest).is_none() {
            return Err(EnvelopeError::InvalidField {
                field: "digest",
                detail: format!("expected sha256:<64 lowercase hex>, got {digest:?}"),
            });
        }

        let suite_raw = required_nonempty_str(obj, "signature_suite")?;
        let signature_suite = SignatureSuite::parse(suite_raw).ok_or_else(|| EnvelopeError::InvalidField {
            field: "signature_suite",
            detail: format!(
                "unknown signature_suite {suite_raw:?}; expected ed25519, ml-dsa-65, or ed25519+ml-dsa-65"
            ),
        })?;

        let anchor = match obj.get("anchor") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.clone()),
        };

        let payload = match obj.get("payload") {
            None | Some(Value::Null) => return Err(EnvelopeError::MissingField("payload")),
            Some(v) => v.clone(),
        };

        let env = Self {
            header: EnvelopeHeader {
                envelope: envelope.into(),
                product,
                format,
                schema_version,
                digest,
                signature_suite,
                anchor,
            },
            payload,
        };
        env.verify_digest()?;
        Ok(env)
    }

    /// Recompute SHA-256 over the canonical JSON bytes of `payload` and confirm
    /// it equals `header.digest`.
    pub fn verify_digest(&self) -> Result<(), EnvelopeError> {
        let actual = payload_digest(&self.payload);
        if actual != self.header.digest {
            return Err(EnvelopeError::DigestMismatch {
                expected: self.header.digest.clone(),
                actual,
            });
        }
        Ok(())
    }
}

/// Routing and inspection summary for either a `geometer.envelope/1` wrapper or
/// a raw unwrapped Geometer artifact.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtifactRoute {
    pub wrapped: bool,
    pub envelope: Option<EnvelopeHeader>,
    pub digest_verified: Option<bool>,
    pub product: Product,
    pub format: String,
    pub schema_version: String,
    pub signature_suite: Option<SignatureSuite>,
    pub verifier_bin: &'static str,
    pub command_hint: String,
}

impl ArtifactRoute {
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("valid".into(), Value::Bool(true));
        obj.insert("wrapped".into(), Value::Bool(self.wrapped));
        if let Some(env) = &self.envelope {
            obj.insert("envelope".into(), Value::String(env.envelope.clone()));
            obj.insert("digest".into(), Value::String(env.digest.clone()));
            if let Some(anchor) = &env.anchor {
                obj.insert("anchor".into(), anchor.clone());
            }
        }
        if let Some(dv) = self.digest_verified {
            obj.insert("digest_verified".into(), Value::Bool(dv));
        }
        obj.insert("product".into(), Value::String(self.product.as_str().into()));
        obj.insert("format".into(), Value::String(self.format.clone()));
        obj.insert("schema_version".into(), Value::String(self.schema_version.clone()));
        obj.insert(
            "signature_suite".into(),
            match self.signature_suite {
                Some(s) => Value::String(s.as_str().into()),
                None => Value::Null,
            },
        );
        obj.insert("verifier_bin".into(), Value::String(self.verifier_bin.into()));
        obj.insert("command_hint".into(), Value::String(self.command_hint.clone()));
        Value::Object(obj)
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        if let Some(env) = &self.envelope {
            out.push_str(&format!("envelope: {}\n", env.envelope));
            out.push_str(&format!(
                "digest: {} ({})\n",
                env.digest,
                if self.digest_verified == Some(true) { "verified" } else { "unverified" }
            ));
        } else {
            out.push_str("envelope: unwrapped\n");
        }
        out.push_str(&format!("product: {}\n", self.product));
        out.push_str(&format!("format: {}\n", self.format));
        out.push_str(&format!("schema_version: {}\n", self.schema_version));
        if let Some(suite) = self.signature_suite {
            out.push_str(&format!("signature_suite: {suite}\n"));
        }
        out.push_str(&format!("verifier_bin: {}\n", self.verifier_bin));
        out.push_str(&format!("command_hint: {}\n", self.command_hint));
        out
    }
}

/// Errors produced when parsing, validating, wrapping, or detecting an artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvelopeError {
    InvalidJson(String),
    UnsupportedEnvelope(String),
    MissingField(&'static str),
    InvalidField { field: &'static str, detail: String },
    DigestMismatch { expected: String, actual: String },
    UnrecognizedArtifact(String),
}

impl EnvelopeError {
    /// CLI exit code for `geo-verify inspect`:
    /// - `1` for tampered envelope digest or invalid `geometer.envelope/1` header
    /// - `64` for malformed JSON or unrecognized artifact input
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::UnsupportedEnvelope(_)
            | Self::MissingField(_)
            | Self::InvalidField { .. }
            | Self::DigestMismatch { .. } => 1,
            Self::InvalidJson(_) | Self::UnrecognizedArtifact(_) => 64,
        }
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("valid".into(), Value::Bool(false));
        if matches!(self, Self::DigestMismatch { .. }) {
            obj.insert("digest_verified".into(), Value::Bool(false));
        }
        obj.insert("error".into(), Value::String(self.to_string()));
        Value::Object(obj)
    }
}

impl fmt::Display for EnvelopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidJson(e) => write!(f, "invalid JSON: {e}"),
            Self::UnsupportedEnvelope(v) => {
                write!(f, "unsupported envelope {v:?}; expected {ENVELOPE_VERSION:?}")
            }
            Self::MissingField(field) => write!(f, "missing required envelope field {field:?}"),
            Self::InvalidField { field, detail } => write!(f, "invalid envelope field {field:?}: {detail}"),
            Self::DigestMismatch { expected, actual } => {
                write!(f, "envelope payload digest mismatch: header declares {expected}, computed {actual}")
            }
            Self::UnrecognizedArtifact(detail) => write!(f, "unrecognized Geometer artifact: {detail}"),
        }
    }
}

impl std::error::Error for EnvelopeError {}

/// Recursively sort all JSON object keys lexicographically (by UTF-8 byte order)
/// so payload digest computation is invariant to object key insertion order and
/// insignificant whitespace.
///
/// Note: numbers and strings are preserved as represented by `serde_json::Value`;
/// cross-product envelopes use this JSON key-sorted compact serialization (rather
/// than the `geo/2` contract-type lexical AST) so arbitrary product payloads can
/// be wrapped without requiring product-specific schemas.
fn canonicalize_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by_key(|(a, _)| *a);
            let mut out = Map::with_capacity(entries.len());
            for (k, v) in entries {
                out.insert(k.clone(), canonicalize_value(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_value).collect()),
        other => other.clone(),
    }
}

/// Deterministic compact UTF-8 canonical JSON bytes for an arbitrary JSON payload
/// value (recursively sorted object keys, no extraneous whitespace).
pub fn canonical_json_bytes(value: &Value) -> Vec<u8> {
    let canonical = canonicalize_value(value);
    serde_json::to_vec(&canonical).expect("serde_json::Value serialization cannot fail")
}

/// Compute `sha256:<64 lowercase hex>` over the canonical JSON representation of
/// `payload`.
pub fn payload_digest(payload: &Value) -> String {
    let bytes = canonical_json_bytes(payload);
    format!("sha256:{}", hex::encode(sha2::Sha256::digest(&bytes)))
}

/// Wrap any JSON artifact payload into a valid `geometer.envelope/1` document
/// with a computed `sha256:` payload digest.
pub fn wrap_envelope(
    product: Product,
    format: impl Into<String>,
    schema_version: impl Into<String>,
    signature_suite: SignatureSuite,
    anchor: Option<Value>,
    payload: Value,
) -> Result<CommonEnvelope, EnvelopeError> {
    let format = format.into();
    let schema_version = schema_version.into();
    if format.trim().is_empty() {
        return Err(EnvelopeError::InvalidField { field: "format", detail: "must not be empty".into() });
    }
    if schema_version.trim().is_empty() {
        return Err(EnvelopeError::InvalidField { field: "schema_version", detail: "must not be empty".into() });
    }
    if payload.is_null() {
        return Err(EnvelopeError::MissingField("payload"));
    }
    let anchor = anchor.filter(|v| !v.is_null());
    let digest = payload_digest(&payload);
    Ok(CommonEnvelope {
        header: EnvelopeHeader {
            envelope: ENVELOPE_VERSION.to_string(),
            product,
            format,
            schema_version,
            digest,
            signature_suite,
            anchor,
        },
        payload,
    })
}

/// Detect either a wrapped `geometer.envelope/1` document (validating its
/// required header fields and payload SHA-256 digest) or an unwrapped artifact
/// from any Geometer product.
pub fn detect_artifact(bytes: &[u8]) -> Result<ArtifactRoute, EnvelopeError> {
    detect_artifact_for_path(bytes, "<artifact>")
}

/// Same as [`detect_artifact`], using `path_hint` in the returned
/// `command_hint`.
pub fn detect_artifact_for_path(bytes: &[u8], path_hint: &str) -> Result<ArtifactRoute, EnvelopeError> {
    // Raw Trust Vault record token (`gtv1.<base64url>...`).
    if let Ok(text) = std::str::from_utf8(bytes) {
        let trimmed = text.trim();
        if trimmed.starts_with("gtv1.") {
            return Ok(unwrapped_route(
                Product::Trust,
                "geometer.trust.vault-record",
                "gtv1",
                None,
                path_hint,
            ));
        }
    }

    let value: Value = serde_json::from_slice(bytes).map_err(|e| EnvelopeError::InvalidJson(e.to_string()))?;

    // JSON-encoded Trust Vault record string (`"gtv1...."`).
    if let Some(s) = value.as_str()
        && s.starts_with("gtv1.")
    {
        return Ok(unwrapped_route(
            Product::Trust,
            "geometer.trust.vault-record",
            "gtv1",
            None,
            path_hint,
        ));
    }

    // Wrapped `geometer.envelope/1` document.
    if let Some(obj) = value.as_object()
        && obj.contains_key("envelope")
    {
        let env = CommonEnvelope::from_json(&value)?;
        let command_hint = env.header.product.command_hint(&env.header.format, path_hint);
        return Ok(ArtifactRoute {
            wrapped: true,
            product: env.header.product,
            format: env.header.format.clone(),
            schema_version: env.header.schema_version.clone(),
            signature_suite: Some(env.header.signature_suite),
            verifier_bin: env.header.product.verifier_bin(),
            command_hint,
            digest_verified: Some(true),
            envelope: Some(env.header),
        });
    }

    detect_unwrapped(&value, path_hint)
}

fn detect_unwrapped(value: &Value, path_hint: &str) -> Result<ArtifactRoute, EnvelopeError> {
    // JSON array: Memory / GeometerDB receipt chain (`[SignedReceipt, ...]`).
    if let Some(arr) = value.as_array() {
        if let Some(first) = arr.first()
            && let Some(route) = detect_memory_or_db(first, true, path_hint)
        {
            return Ok(route);
        }
        return Err(EnvelopeError::UnrecognizedArtifact(
            "JSON array does not match a known Geometer receipt chain".into(),
        ));
    }

    let obj = value
        .as_object()
        .ok_or_else(|| EnvelopeError::UnrecognizedArtifact("expected JSON object, array, or gtv1 record".into()))?;

    // 1. Geometer Agents (`geometer.evidence-pack`, `SystemAssessment`, assessment bundles).
    if let Some(route) = detect_agents(obj, path_hint) {
        return Ok(route);
    }

    // 2. Geometer Commerce (`geometer-commerce-attest/1`, `DisputePack`).
    if let Some(route) = detect_commerce(obj, path_hint) {
        return Ok(route);
    }

    // 3. Geometer Markets (`geometer-markets-attest/1`).
    if let Some(route) = detect_markets(obj, path_hint) {
        return Ok(route);
    }

    // 4. Geometer Memory & GeometerDB (`geometer-memory-attest/1`, receipts, manifests).
    if let Some(route) = detect_memory_or_db(value, false, path_hint) {
        return Ok(route);
    }

    // 5. Geometer Quantum (`quantum:v1:`, `quantum-pack/v1`, `quantum_evidence`).
    if let Some(route) = detect_quantum(obj, path_hint) {
        return Ok(route);
    }

    // 6. Geometer Trust (receipts, vault key files, `gtv1.` records).
    if let Some(route) = detect_trust(obj, path_hint) {
        return Ok(route);
    }

    Err(EnvelopeError::UnrecognizedArtifact(
        "no recognized Geometer product schema markers found".into(),
    ))
}

fn detect_agents(obj: &Map<String, Value>, path_hint: &str) -> Option<ArtifactRoute> {
    let format_str = obj.get("format").and_then(Value::as_str);
    if format_str == Some("geometer.evidence-pack") {
        let ver = version_string(obj.get("v")).unwrap_or_else(|| "1".into());
        let suite = detect_agents_suite(obj);
        return Some(unwrapped_route(
            Product::Agents,
            "geometer.evidence-pack",
            &ver,
            Some(suite),
            path_hint,
        ));
    }

    if format_str == Some("geometer.assessment-bundle")
        || obj.get("kind").and_then(Value::as_str) == Some("SystemAssessment")
        || obj.get("record_type").and_then(Value::as_str) == Some("SystemAssessment")
        || obj.get("schema").and_then(Value::as_str) == Some("SystemAssessment")
    {
        let ver = version_string(obj.get("v")).unwrap_or_else(|| "1".into());
        let suite = detect_agents_suite(obj);
        return Some(unwrapped_route(
            Product::Agents,
            "SystemAssessment",
            &ver,
            Some(suite),
            path_hint,
        ));
    }

    // Assessment bundle or bare SystemAssessment object shape.
    if let Some(assessment) = obj.get("assessment").and_then(Value::as_object)
        && (assessment.contains_key("subject")
            || assessment.contains_key("verdict")
            || assessment.get("kind").and_then(Value::as_str) == Some("SystemAssessment"))
    {
        let ver = version_string(assessment.get("v").or_else(|| obj.get("v"))).unwrap_or_else(|| "1".into());
        let suite = detect_agents_suite(obj);
        return Some(unwrapped_route(
            Product::Agents,
            "SystemAssessment",
            &ver,
            Some(suite),
            path_hint,
        ));
    }
    if obj.contains_key("subject") && obj.contains_key("verdict") && obj.contains_key("claims") {
        let ver = version_string(obj.get("v")).unwrap_or_else(|| "1".into());
        let suite = detect_agents_suite(obj);
        return Some(unwrapped_route(
            Product::Agents,
            "SystemAssessment",
            &ver,
            Some(suite),
            path_hint,
        ));
    }

    None
}

fn observe_agents_profile(s: &str, has_ed: &mut bool, has_pq: &mut bool) {
    match s {
        "geo-profile/hybrid/1" => {
            *has_ed = true;
            *has_pq = true;
        }
        "geo-profile/pq/1" => *has_pq = true,
        "geo-profile/classical/1" => *has_ed = true,
        _ => {}
    }
}

fn observe_agents_suite_or_alg(s: &str, has_ed: &mut bool, has_pq: &mut bool) {
    match s {
        "geo-ml-dsa-65/1" | "ml-dsa-65" => *has_pq = true,
        "geo-ed25519/1" | "ed25519" => *has_ed = true,
        "ed25519+ml-dsa-65" => {
            *has_ed = true;
            *has_pq = true;
        }
        _ => {}
    }
}

fn inspect_agents_suite_obj(obj: &Map<String, Value>, has_ed: &mut bool, has_pq: &mut bool) {
    for key in ["profile", "signature_profile"] {
        if let Some(p) = obj.get(key).and_then(Value::as_str) {
            observe_agents_profile(p, has_ed, has_pq);
        }
    }
    for key in ["suite", "algorithm"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            observe_agents_suite_or_alg(s, has_ed, has_pq);
        }
    }
    if let Some(sigs) = obj.get("signatures").and_then(Value::as_array) {
        for sig in sigs.iter().filter_map(Value::as_object) {
            if let Some(p) = sig.get("profile").and_then(Value::as_str) {
                observe_agents_profile(p, has_ed, has_pq);
            }
            for key in ["suite", "algorithm"] {
                if let Some(s) = sig.get(key).and_then(Value::as_str) {
                    observe_agents_suite_or_alg(s, has_ed, has_pq);
                }
            }
        }
    }
    if let Some(key_log) = obj.get("key_log").and_then(Value::as_array) {
        for ev in key_log.iter().filter_map(Value::as_object) {
            if let Some(p) = ev.get("profile").and_then(Value::as_str) {
                observe_agents_profile(p, has_ed, has_pq);
            }
            if let Some(s) = ev.get("suite").and_then(Value::as_str) {
                observe_agents_suite_or_alg(s, has_ed, has_pq);
            }
        }
    }
    if let Some(checkpoints) = obj.get("checkpoints").and_then(Value::as_array) {
        for cp in checkpoints.iter().filter_map(Value::as_object) {
            if let Some(p) = cp.get("profile").and_then(Value::as_str) {
                observe_agents_profile(p, has_ed, has_pq);
            }
            if cp.get("sig").and_then(Value::as_str).is_some_and(|s| !s.is_empty()) {
                *has_ed = true;
            }
            if let Some(sigs) = cp.get("sigs").and_then(Value::as_array) {
                for sig in sigs.iter().filter_map(Value::as_object) {
                    for key in ["suite", "algorithm"] {
                        if let Some(s) = sig.get(key).and_then(Value::as_str) {
                            observe_agents_suite_or_alg(s, has_ed, has_pq);
                        }
                    }
                }
            }
        }
    }
}

fn detect_agents_suite(obj: &Map<String, Value>) -> SignatureSuite {
    let mut has_ed = false;
    let mut has_pq = false;
    inspect_agents_suite_obj(obj, &mut has_ed, &mut has_pq);
    if let Some(assessment) = obj.get("assessment").and_then(Value::as_object) {
        inspect_agents_suite_obj(assessment, &mut has_ed, &mut has_pq);
    }
    match (has_ed, has_pq) {
        (true, true) => SignatureSuite::Ed25519MlDsa65,
        (false, true) => SignatureSuite::MlDsa65,
        _ => SignatureSuite::Ed25519,
    }
}

fn detect_commerce(obj: &Map<String, Value>, path_hint: &str) -> Option<ArtifactRoute> {
    let fv = obj.get("format_version").and_then(Value::as_str);
    let sv = obj.get("schema_version").and_then(Value::as_str);
    let kind = obj.get("kind").and_then(Value::as_str);

    let is_commerce = fv == Some("geometer-commerce-attest/1")
        || sv == Some("geometer-commerce-attest/1")
        || fv.is_some_and(|s| s.starts_with("geometer-commerce-attest/"))
        || sv.is_some_and(|s| s.starts_with("geometer-commerce-attest/"))
        || kind == Some("DisputePack")
        || (obj.contains_key("order_id") && obj.contains_key("entries") && obj.contains_key("checkpoints") && obj.contains_key("chain"));

    if !is_commerce {
        return None;
    }

    let schema_version = fv
        .or(sv)
        .unwrap_or("geometer-commerce-attest/1");
    let format = if kind == Some("DisputePack") || obj.contains_key("order_id") {
        "DisputePack"
    } else {
        schema_version
    };
    Some(unwrapped_route(
        Product::Commerce,
        format,
        schema_version,
        Some(SignatureSuite::Ed25519),
        path_hint,
    ))
}

fn detect_markets(obj: &Map<String, Value>, path_hint: &str) -> Option<ArtifactRoute> {
    let fv = obj.get("format_version").and_then(Value::as_str);
    let sv = obj.get("schema_version").and_then(Value::as_str);
    let fmt = obj.get("format").and_then(Value::as_str);

    let matched = fv
        .filter(|s| s.starts_with("geometer-markets-attest/"))
        .or_else(|| sv.filter(|s| s.starts_with("geometer-markets-attest/")))
        .or_else(|| fmt.filter(|s| s.starts_with("geometer-markets-attest/")));

    matched.map(|ver| {
        unwrapped_route(
            Product::Markets,
            ver,
            ver,
            Some(SignatureSuite::Ed25519),
            path_hint,
        )
    })
}

fn detect_memory_or_db(value: &Value, is_chain: bool, path_hint: &str) -> Option<ArtifactRoute> {
    let obj = value.as_object()?;
    let inner = obj.get("payload").and_then(Value::as_object).unwrap_or(obj);

    let sv = inner
        .get("schema_version")
        .and_then(Value::as_str)
        .or_else(|| obj.get("schema_version").and_then(Value::as_str));
    let kind = inner
        .get("kind")
        .and_then(Value::as_str)
        .or_else(|| obj.get("kind").and_then(Value::as_str));

    let is_db = sv.is_some_and(|s| s.starts_with("geometerdb-attest/"));
    let is_mem_sv = sv.is_some_and(|s| s.starts_with("geometer-memory-attest/"));
    let is_mem_kind = matches!(
        kind,
        Some(
            "context_receipt"
                | "action_receipt"
                | "erasure_receipt"
                | "snapshot_manifest"
                | "terms_acceptance"
                | "ContextReceipt"
                | "ActionReceipt"
                | "ErasureReceipt"
                | "SnapshotManifest"
        )
    );

    if !is_db && !is_mem_sv && !is_mem_kind {
        return None;
    }

    let product = if is_db { Product::GeometerDb } else { Product::Memory };
    let schema_version = sv.unwrap_or("geometer-memory-attest/1");
    let format = if is_chain {
        "receipt_chain"
    } else {
        kind.unwrap_or(schema_version)
    };
    Some(unwrapped_route(
        product,
        format,
        schema_version,
        Some(SignatureSuite::Ed25519),
        path_hint,
    ))
}

fn detect_quantum(obj: &Map<String, Value>, path_hint: &str) -> Option<ArtifactRoute> {
    let fv = obj.get("format_version").and_then(Value::as_str);
    let fmt = obj.get("format").and_then(Value::as_str);
    let kind = obj.get("kind").and_then(Value::as_str);
    let sv = obj.get("schema_version").and_then(Value::as_str);

    let has_quantum_digest = ["pack_digest", "digest", "entry_hash", "payload_digest", "checkpoint_digest"]
        .iter()
        .any(|k| obj.get(*k).and_then(Value::as_str).is_some_and(|s| s.starts_with("quantum:v1:")));

    let is_quantum = fv.is_some_and(|s| s.starts_with("quantum-pack/") || s.starts_with("quantum:v1"))
        || fmt == Some("quantum_evidence")
        || fmt.is_some_and(|s| s.starts_with("quantum:v1") || s.starts_with("quantum-pack/"))
        || kind == Some("quantum_evidence")
        || sv.is_some_and(|s| s.starts_with("quantum:v1") || s.starts_with("quantum-pack/"))
        || has_quantum_digest;

    if !is_quantum {
        return None;
    }

    let format = fv.or(fmt).or(kind).unwrap_or("quantum_evidence");
    let schema_version = sv.or(fv).unwrap_or("quantum:v1");
    let suite = detect_quantum_suite(obj);
    Some(unwrapped_route(
        Product::Quantum,
        format,
        schema_version,
        Some(suite),
        path_hint,
    ))
}

fn detect_quantum_suite(obj: &Map<String, Value>) -> SignatureSuite {
    if let Some(sig) = obj.get("signature").and_then(Value::as_object)
        && let Some(alg) = sig.get("algorithm_suite").and_then(Value::as_str)
    {
        if alg.contains("ed25519") && alg.contains("ml-dsa-65") {
            return SignatureSuite::Ed25519MlDsa65;
        }
        if alg.contains("ml-dsa-65") {
            return SignatureSuite::MlDsa65;
        }
        if alg.contains("ed25519") {
            return SignatureSuite::Ed25519;
        }
    }
    SignatureSuite::Ed25519MlDsa65
}

fn detect_trust(obj: &Map<String, Value>, path_hint: &str) -> Option<ArtifactRoute> {
    if let Some(fmt) = obj.get("format").and_then(Value::as_str)
        && fmt.starts_with("geometer.trust.")
    {
        let ver = version_string(obj.get("v")).unwrap_or_else(|| "1".into());
        return Some(unwrapped_route(Product::Trust, fmt, &ver, None, path_hint));
    }

    if obj.get("body_type").and_then(Value::as_str) == Some("geometer.trust.receipt/1") {
        return Some(unwrapped_route(
            Product::Trust,
            "geometer.trust.receipt",
            "1",
            None,
            path_hint,
        ));
    }

    if obj.get("sdk").and_then(Value::as_str).is_some_and(|s| s.starts_with("@geometer/trust"))
        || (matches!(obj.get("mode").and_then(Value::as_str), Some("vault" | "sealed-ai"))
            && (obj.contains_key("vault") || obj.contains_key("sealed_ai")))
    {
        let ver = version_string(obj.get("v")).unwrap_or_else(|| "1".into());
        return Some(unwrapped_route(
            Product::Trust,
            "geometer.trust.receipt",
            &ver,
            None,
            path_hint,
        ));
    }

    if obj.get("record_format").and_then(Value::as_str) == Some("gtv1")
        || obj.get("record").and_then(Value::as_str).is_some_and(|s| s.starts_with("gtv1."))
    {
        return Some(unwrapped_route(
            Product::Trust,
            "geometer.trust.vault-record",
            "gtv1",
            None,
            path_hint,
        ));
    }

    None
}

fn unwrapped_route(
    product: Product,
    format: &str,
    schema_version: &str,
    signature_suite: Option<SignatureSuite>,
    path_hint: &str,
) -> ArtifactRoute {
    ArtifactRoute {
        wrapped: false,
        envelope: None,
        digest_verified: None,
        product,
        format: format.to_string(),
        schema_version: schema_version.to_string(),
        signature_suite,
        verifier_bin: product.verifier_bin(),
        command_hint: product.command_hint(format, path_hint),
    }
}

fn required_nonempty_str<'a>(obj: &'a Map<String, Value>, field: &'static str) -> Result<&'a str, EnvelopeError> {
    match obj.get(field) {
        None | Some(Value::Null) => Err(EnvelopeError::MissingField(field)),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.as_str()),
        Some(Value::String(_)) => Err(EnvelopeError::InvalidField {
            field,
            detail: "must not be empty".into(),
        }),
        Some(_) => Err(EnvelopeError::InvalidField {
            field,
            detail: "must be a string".into(),
        }),
    }
}

fn version_string(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detect_agents_suite_ignores_spoofed_body_substrings() {
        let pack = json!({
            "format": "geometer.evidence-pack",
            "v": 1,
            "tenant": "t1",
            "entries": [{"seq": 1, "body": "mentions geo-profile/hybrid/1 and ml-dsa-65 in untrusted text"}],
            "checkpoints": []
        });
        let r = detect_artifact(pack.to_string().as_bytes()).unwrap();
        assert_eq!(r.signature_suite, Some(SignatureSuite::Ed25519));

        let pq_only = json!({
            "kind": "SystemAssessment",
            "v": 1,
            "signatures": [{"suite": "geo-ml-dsa-65/1", "profile": "geo-profile/pq/1"}]
        });
        let r2 = detect_artifact(pq_only.to_string().as_bytes()).unwrap();
        assert_eq!(r2.signature_suite, Some(SignatureSuite::MlDsa65));
    }
}
