//! Hardware-inspired software authority primitives (ADR-0072).
//!
//! This subsystem brings seven silicon/bus enforcement primitives into Geometer's
//! pure Layer-0 Rust crate (`geo-rules`, zero runtime, zero database, zero network,
//! zero async dependencies) so that `geo-guard`, `geo-charter`, `geo-verify`,
//! `geo studio`, `geo` CLI, and future `no_std` / WebAssembly / FPGA targets share
//! **one single deterministic implementation**:
//!
//! 1. [`lease`] — Multi-dimensional [`AuthorityLease`] tokens with strict child
//!    attenuation (`child ⊑ parent`) and vector saturating [`ResourceBudget`] counters.
//! 2. [`freshness`] — Bounded [`VerifiedReadCache`] and input-freshness watchdogs
//!    that decay aged or clock-skewed readings to Kleene `Unknown`.
//! 3. [`provenance`] — Wire-level [`ProvenanceTier`] lattice and noninterference
//!    argument pinning (`ArgumentFromVerifiedSource`) reusing [`VerifiedReadCache`].
//! 4. [`automaton`] — Statically bounded `O(1)` temporal call-ordering monitors
//!    (`required_prior` and `forbidden_after`).
//! 5. [`simplex`] — Deterministic [`SimplexFallback`] multiplexer routing around
//!    breaches, stale context, budget exhaustion, or category revocations without
//!    failing open.
//! 6. [`revocation`] — Out-of-band category-scoped circuit breakers
//!    ([`CategorySwitchboard`]) allowing partial revocation without halting
//!    unrelated or read-only capabilities.
//! 7. [`hardware_approval`] — Domain-separated call-bound approval challenges
//!    (`geo-hw-approval/1`) and WebAuthn/Passkey structural validation.
//! 8. [`kernel`] — Unified portable [`AuthorityKernel`] composing primitives 1–7,
//!    emitting three-stage [`StageReceipt`] records, and exposing a canonical JSON
//!    boundary for cross-target (`Rust ↔ WASM ↔ SDK`) equivalence.
//!
//! # Core Honesty Invariants
//!
//! - **Unknown is never allow:** clock rollback, missing required readings, numeric
//!   overflow, or truncated history always resolve to [`PrimitiveVerdict::Unknown`]
//!   (or trigger a declared [`SimplexFallback`]), never silent permission.
//! - **Exact arithmetic only:** all budgets and numeric comparisons use exact decimal
//!   or integer [`Value`] representations — never binary floating point.
//! - **Statically bounded memory:** caches and sequence monitors enforce explicit
//!   ring capacities so evaluation stays bounded across long-running sessions.

pub mod automaton;
pub mod freshness;
pub mod hardware_approval;
pub mod kernel;
pub mod lease;
pub mod provenance;
pub mod revocation;
pub mod simplex;

use geo_contracts::value::{compare_numeric, valid_dec_text, valid_int_text};
use geo_contracts::{ProvenanceTier, Value};
use std::cmp::Ordering;

pub use automaton::{CallEvent, SequenceMonitor, SequenceStatus};
pub use freshness::{FreshnessCheck, VerifiedReadCache, check_freshness};
pub use hardware_approval::{
    HW_APPROVAL_DOMAIN, WebAuthnParsed, approval_challenge_digest, base64url_no_pad,
    decode_digest_hex, parse_and_check_webauthn_binding, validate_assertion_structure,
    webauthn_signing_message,
};
pub use kernel::{
    AuthorityKernel, CallInput, KernelPolicy, eval_canonical_json, reconcile_stage_receipt,
};
pub use lease::{LeaseCheck, LeaseRequest, check_attenuation, check_and_charge_lease, validate_lease};
pub use provenance::{ProvenanceCheck, check_argument_provenance, provenance_rank};
pub use revocation::CategorySwitchboard;
pub use simplex::{FallbackMatch, select_fallback};

/// Three-valued Kleene verdict returned by individual hardware-inspired primitives.
///
/// Crucially, [`PrimitiveVerdict::Unknown`] is distinct from both `Allow` and `Deny`
/// and never promotes to `Allow`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrimitiveVerdict {
    /// Checked and permitted within the primitive's declared bounds.
    Allow(String),
    /// Explicitly violated a declared boundary, revocation, or noninterference rule.
    Deny(String),
    /// Missing evidence, stale reading, clock rollback, or uncomparable input.
    Unknown(String),
}

impl PrimitiveVerdict {
    pub fn is_allow(&self) -> bool {
        matches!(self, Self::Allow(_))
    }

    pub fn reason(&self) -> &str {
        match self {
            Self::Allow(r) | Self::Deny(r) | Self::Unknown(r) => r,
        }
    }
}

/// Rank of a [`ProvenanceTier`] in the Geometer authority lattice:
/// `UntrustedExternal (0) < DeterministicRule (1) < HumanApproved (2) < VerifiedSensor (3) < SystemOfRecord (4)`.
pub fn tier_rank(tier: ProvenanceTier) -> u8 {
    match tier {
        ProvenanceTier::UntrustedExternal => 0,
        ProvenanceTier::DeterministicRule => 1,
        ProvenanceTier::HumanApproved => 2,
        ProvenanceTier::VerifiedSensor => 3,
        ProvenanceTier::SystemOfRecord => 4,
    }
}

/// Extract a stable scalar text representation for entity keys and match values.
/// Returns `None` for non-scalar containers (`List`, `Map`, `Absent`, `Null`).
pub fn scalar_key_text(v: &Value) -> Option<String> {
    match v {
        Value::Str(s) | Value::Int(s) | Value::Dec(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Parse an exact integer or decimal [`Value`] into `(scaled_i128, scale)` without
/// using binary floats. Returns `None` for non-numeric values or values that overflow
/// `i128` / exceed `18` fractional digits.
fn parse_scaled_decimal(v: &Value) -> Option<(i128, u32)> {
    let text = match v {
        Value::Int(s) | Value::Dec(s) => s.as_str(),
        Value::Str(s) if valid_int_text(s) || valid_dec_text(s) => s.as_str(),
        _ => return None,
    };
    let (neg, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (int_part, frac_part) = body.split_once('.').unwrap_or((body, ""));
    let scale = u32::try_from(frac_part.len()).ok()?;
    if scale > 18 {
        return None;
    }
    let combined = format!("{int_part}{frac_part}");
    let mag: i128 = combined.parse().ok()?;
    let signed = if neg { mag.checked_neg()? } else { mag };
    Some((signed, scale))
}

/// Format a scaled `i128` back into a canonical `Value::Int` (when `scale == 0`) or
/// `Value::Dec` (preserving canonical text without leading zeros or `"-0"`).
fn format_scaled_decimal(val: i128, scale: u32) -> Value {
    if scale == 0 || val == 0 {
        return Value::int(if val == 0 { 0 } else { val });
    }
    let neg = val < 0;
    let abs = val.unsigned_abs();
    let pow = 10u128.pow(scale);
    let whole = abs / pow;
    let frac = abs % pow;
    if frac == 0 {
        let signed = if neg { -(whole as i128) } else { whole as i128 };
        return Value::int(signed);
    }
    let frac_padded = format!("{frac:0width$}", width = scale as usize);
    let frac_trimmed = frac_padded.trim_end_matches('0');
    let sign = if neg { "-" } else { "" };
    Value::Dec(format!("{sign}{whole}.{frac_trimmed}"))
}

/// Align two exact numeric [`Value`]s to a common decimal scale and apply `op`.
fn exact_binop(a: &Value, b: &Value, op: impl FnOnce(i128, i128) -> Option<i128>) -> Option<Value> {
    let (va, sa) = parse_scaled_decimal(a)?;
    let (vb, sb) = parse_scaled_decimal(b)?;
    let target_scale = sa.max(sb);
    let scale_a = 10i128.checked_pow(target_scale - sa)?;
    let scale_b = 10i128.checked_pow(target_scale - sb)?;
    let lhs = va.checked_mul(scale_a)?;
    let rhs = vb.checked_mul(scale_b)?;
    let res = op(lhs, rhs)?;
    Some(format_scaled_decimal(res, target_scale))
}

/// Exact decimal/integer addition over portable [`Value`]s.
/// Returns `None` on non-numeric input or `i128` overflow (fail-closed -> `Unknown`).
pub fn exact_add(a: &Value, b: &Value) -> Option<Value> {
    exact_binop(a, b, i128::checked_add)
}

/// Exact decimal/integer subtraction (`a - b`) over portable [`Value`]s.
/// Returns `None` on non-numeric input or `i128` overflow.
pub fn exact_sub(a: &Value, b: &Value) -> Option<Value> {
    exact_binop(a, b, i128::checked_sub)
}

/// Returns `Some(true)` if `v < 0`, `Some(false)` if `v >= 0`, or `None` if not exact numeric.
pub fn exact_is_negative(v: &Value) -> Option<bool> {
    let zero = Value::int(0);
    let norm = crate::calls::exact_number(v)?;
    Some(compare_numeric(&norm, &zero)? == Ordering::Less)
}

/// Returns `Some(Ordering)` comparing two exact numeric values (including numeric text).
pub fn exact_cmp(a: &Value, b: &Value) -> Option<Ordering> {
    let na = crate::calls::exact_number(a)?;
    let nb = crate::calls::exact_number(b)?;
    compare_numeric(&na, &nb)
}
