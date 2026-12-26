//! Deterministic Simplex fallback routing (ADR-0072 §6.3).
//!
//! # Hardware Analogy (`FallbackSelector` / Simplex Architecture)
//!
//! In autonomous flight and robotics, naively cutting actuator power on a controller fault
//! is often more dangerous than switching a hardware multiplexer to a pre-verified deterministic
//! backup controller (`Simplex`). Similarly, in live business systems (`Markets` open exposure,
//! `Commerce` checkout, clinic/shop customer desks), returning a hard `403` freeze during model
//! drift, stale context, or budget saturation can break SLAs or leave risk unhedged.
//!
//! [`select_fallback`] deterministically selects a pinned [`SimplexFallback`] route for
//! `(operation, trigger)` so the Guard degrades gracefully to a non-probabilistic baseline
//! (e.g., `reduce_only`, `reconcile_lookup`, `read_only_fallback`, or `deterministic_handler`)
//! and records the fallback explicitly in the three-stage [`geo_contracts::StageReceipt`].

use geo_contracts::{FallbackTrigger, SimplexFallback};

/// Matched deterministic fallback route with human-readable explanation.
#[derive(Debug, Clone, PartialEq)]
pub struct FallbackMatch {
    pub fallback: SimplexFallback,
    pub trigger: FallbackTrigger,
    pub reason: String,
}

/// Select the first declared [`SimplexFallback`] covering `operation` (exact match first,
/// then `"*"` wildcard) and listing `trigger`.
///
/// Never invents an undeclared fallback: returns `None` when no declared fallback matches,
/// preserving fail-closed `Deny` / `Hold` / `Unknown` behavior.
pub fn select_fallback(
    fallbacks: &[SimplexFallback],
    operation: &str,
    trigger: FallbackTrigger,
) -> Option<FallbackMatch> {
    let matches_trigger = |f: &&SimplexFallback| f.triggers.contains(&trigger);

    let exact = fallbacks
        .iter()
        .filter(matches_trigger)
        .find(|f| f.operation == operation);
    let chosen = exact.or_else(|| {
        fallbacks
            .iter()
            .filter(matches_trigger)
            .find(|f| f.operation == "*")
    })?;

    let reason = format!(
        "simplex fallback ({}) routed {operation} to {:?} on trigger {}",
        chosen.mode.as_str(),
        chosen.target,
        trigger.as_str()
    );
    Some(FallbackMatch {
        fallback: chosen.clone(),
        trigger,
        reason,
    })
}
