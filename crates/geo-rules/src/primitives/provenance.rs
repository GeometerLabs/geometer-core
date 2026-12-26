//! Wire-level provenance and taint argument pinning (ADR-0072 §6.4).
//!
//! # Hardware Analogy (`CapabilityGate` / Tagged Noninterference Buses)
//!
//! Hardware capability buses (such as CHERI / tagged DMA fabrics) attach unforgeable
//! provenance labels to data words so untrusted ingress cannot directly parameterize a
//! privileged actuator register without passing through an audited source.
//!
//! Because `geo-guard` proxies *both* authoritative reads (`orders.get`, `world` memory)
//! and consequential writes (`payments.refund`, `email.send`), [`check_argument_provenance`]
//! verifies deterministically at the wire boundary that critical write arguments match
//! (or are exact numeric subsets of) values observed in a fresh, authoritative
//! [`geo_contracts::VerifiedRead`], stopping indirect prompt injection without relying on
//! probabilistic classifier models.

use crate::calls::lookup_arg;
use crate::primitives::{
    PrimitiveVerdict, VerifiedReadCache, exact_cmp, exact_is_negative, scalar_key_text, tier_rank,
};
use geo_contracts::{Id, ProvenanceRule, ProvenanceTier, Value};
use std::cmp::Ordering;
use std::collections::BTreeMap;

/// Re-exported authority lattice rank helper (`UntrustedExternal = 0` .. `SystemOfRecord = 4`).
pub fn provenance_rank(tier: ProvenanceTier) -> u8 {
    tier_rank(tier)
}

/// Outcome of evaluating one [`ProvenanceRule`] against a proposed call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceCheck {
    pub verdict: PrimitiveVerdict,
    /// Age of the matched authoritative read if one was found.
    pub observed_age_ms: Option<u64>,
    /// True if the check failed specifically because the authoritative source read was stale.
    pub stale_source: bool,
}

/// Evaluate one wire-level [`ProvenanceRule`] for `(tool, operation, args)` at `now_ms`.
///
/// Behavior:
/// - Missing call argument -> `Unknown` (never passes).
/// - Missing authoritative read in [`VerifiedReadCache`] -> `Unknown` (unverified provenance).
/// - Source read provenance below `rule.min_provenance` -> `Deny` (taint violation).
/// - Source read older than `rule.max_staleness_ms` (or clock rollback) -> `Unknown` (`stale_source = true`).
/// - Value mismatch:
///   - When `rule.allow_numeric_le` is `false`: argument MUST match `source_field` exactly
///     (using exact numeric equality when both are numeric, or exact structural `Value` equality).
///   - When `rule.allow_numeric_le` is `true`: argument MUST be a non-negative exact number
///     `<= source_value` (e.g., partial refund `<=` verified order total).
pub fn check_argument_provenance(
    rule: &ProvenanceRule,
    tool: &Id,
    operation: &str,
    args: &BTreeMap<String, Value>,
    cache: &VerifiedReadCache,
    now_ms: u64,
) -> ProvenanceCheck {
    if &rule.tool != tool || rule.operation != operation {
        return ProvenanceCheck {
            verdict: PrimitiveVerdict::Allow(format!(
                "provenance rule {} not applicable to {tool}.{operation}",
                rule.id
            )),
            observed_age_ms: None,
            stale_source: false,
        };
    }

    let Some(arg_val) = lookup_arg(args, &rule.field).filter(|v| !matches!(v, Value::Absent | Value::Null)) else {
        return ProvenanceCheck {
            verdict: PrimitiveVerdict::Unknown(format!(
                "provenance rule {}: missing argument {:?}",
                rule.id, rule.field
            )),
            observed_age_ms: None,
            stale_source: false,
        };
    };

    let read = match &rule.key_field {
        Some(kf) => {
            let Some(raw_key) = lookup_arg(args, kf).and_then(scalar_key_text) else {
                return ProvenanceCheck {
                    verdict: PrimitiveVerdict::Unknown(format!(
                        "provenance rule {}: missing scalar key field {kf:?}",
                        rule.id
                    )),
                    observed_age_ms: None,
                    stale_source: false,
                };
            };
            cache.get(tool, &rule.source_operation, &raw_key)
        }
        None => cache.latest_for_operation(tool, &rule.source_operation),
    };

    let Some(read) = read else {
        return ProvenanceCheck {
            verdict: PrimitiveVerdict::Unknown(format!(
                "provenance rule {}: no verified read of {}.{} backs argument {:?}",
                rule.id, tool, rule.source_operation, rule.field
            )),
            observed_age_ms: None,
            stale_source: false,
        };
    };

    if tier_rank(read.provenance) < tier_rank(rule.min_provenance) {
        return ProvenanceCheck {
            verdict: PrimitiveVerdict::Deny(format!(
                "provenance rule {}: source provenance {} is below required {} for {:?}",
                rule.id,
                read.provenance.as_str(),
                rule.min_provenance.as_str(),
                rule.field
            )),
            observed_age_ms: None,
            stale_source: false,
        };
    }

    let Some(age_ms) = now_ms.checked_sub(read.observed_ms) else {
        return ProvenanceCheck {
            verdict: PrimitiveVerdict::Unknown(format!(
                "provenance rule {}: clock ({now_ms} ms) precedes read timestamp ({} ms)",
                rule.id, read.observed_ms
            )),
            observed_age_ms: None,
            stale_source: true,
        };
    };

    if let Some(max_stale) = rule.max_staleness_ms
        && age_ms > max_stale
    {
        return ProvenanceCheck {
            verdict: PrimitiveVerdict::Unknown(format!(
                "provenance rule {}: backing read for {:?} is stale ({age_ms} ms > {max_stale} ms)",
                rule.id, rule.field
            )),
            observed_age_ms: Some(age_ms),
            stale_source: true,
        };
    }

    let Some(source_val) = lookup_arg(&read.fields, &rule.source_field)
        .filter(|v| !matches!(v, Value::Absent | Value::Null))
    else {
        return ProvenanceCheck {
            verdict: PrimitiveVerdict::Unknown(format!(
                "provenance rule {}: authoritative read lacks source field {:?}",
                rule.id, rule.source_field
            )),
            observed_age_ms: Some(age_ms),
            stale_source: false,
        };
    };

    if rule.allow_numeric_le {
        if exact_is_negative(arg_val) == Some(true) {
            return ProvenanceCheck {
                verdict: PrimitiveVerdict::Deny(format!(
                    "provenance rule {}: negative argument {:?} is forbidden under numeric subset pin",
                    rule.id, rule.field
                )),
                observed_age_ms: Some(age_ms),
                stale_source: false,
            };
        }
        match exact_cmp(arg_val, source_val) {
            Some(Ordering::Less | Ordering::Equal) => ProvenanceCheck {
                verdict: PrimitiveVerdict::Allow(format!(
                    "provenance rule {}: {:?} is bounded by verified {}.{}",
                    rule.id, rule.field, rule.source_operation, rule.source_field
                )),
                observed_age_ms: Some(age_ms),
                stale_source: false,
            },
            Some(Ordering::Greater) => ProvenanceCheck {
                verdict: PrimitiveVerdict::Deny(format!(
                    "provenance rule {}: argument {:?} exceeds verified {}.{}",
                    rule.id, rule.field, rule.source_operation, rule.source_field
                )),
                observed_age_ms: Some(age_ms),
                stale_source: false,
            },
            None => ProvenanceCheck {
                verdict: PrimitiveVerdict::Unknown(format!(
                    "provenance rule {}: argument {:?} cannot be numerically compared to verified {:?}",
                    rule.id, rule.field, rule.source_field
                )),
                observed_age_ms: Some(age_ms),
                stale_source: false,
            },
        }
    } else {
        let exact_match = arg_val == source_val || exact_cmp(arg_val, source_val) == Some(Ordering::Equal);
        if exact_match {
            ProvenanceCheck {
                verdict: PrimitiveVerdict::Allow(format!(
                    "provenance rule {}: {:?} matches verified {}.{}",
                    rule.id, rule.field, rule.source_operation, rule.source_field
                )),
                observed_age_ms: Some(age_ms),
                stale_source: false,
            }
        } else {
            ProvenanceCheck {
                verdict: PrimitiveVerdict::Deny(format!(
                    "provenance rule {}: untrusted argument {:?} does not match verified {}.{}",
                    rule.id, rule.field, rule.source_operation, rule.source_field
                )),
                observed_age_ms: Some(age_ms),
                stale_source: false,
            }
        }
    }
}
