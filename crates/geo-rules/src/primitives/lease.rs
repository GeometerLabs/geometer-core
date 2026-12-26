//! Multi-dimensional `AuthorityLease` tokens and vector saturating budgets (ADR-0072 §6.1).
//!
//! # Hardware Analogy (`LeaseTimer` + `BudgetCounter` + `CapabilityGate`)
//!
//! In hardware interconnect controllers, temporary authority is bounded simultaneously across:
//! - **Space:** which tools, operations, and capability categories are reachable;
//! - **Time:** a monotonic expiry deadline (`issued_ms < expires_ms`);
//! - **Quantity (Vector Budgets):** multiple saturating counters checked atomically
//!   (`currency_minor_units`, `effect_count`, `llm_tokens`, `compute_ms`, `records_read`);
//! - **Conditions:** optional maximum input staleness (`max_staleness_ms`) and revocation state.
//!
//! # Attenuation Invariant (`child ⊑ parent`)
//!
//! When an orchestrator or parent agent delegates a sub-task to a worker agent,
//! [`check_attenuation`] enforces strictly monotonic narrowing: a child lease can NEVER
//! widen a parent's expiry, tool/operation/category allowlists, freshness ceiling, or
//! remaining budget capacity.

use crate::primitives::{PrimitiveVerdict, exact_add, exact_cmp, exact_is_negative, exact_sub};
use geo_contracts::{AuthorityLease, Id, ResourceBudget, Value};
use std::cmp::Ordering;
use std::collections::BTreeMap;

/// Resource costs and target coordinates for one proposed call checked against a lease.
#[derive(Debug, Clone)]
pub struct LeaseRequest<'a> {
    pub tenant: &'a Id,
    pub subject: &'a Id,
    pub tool: &'a Id,
    pub operation: &'a str,
    /// Optional operational categories associated with this call (e.g. `"money_movement"`).
    pub categories: &'a [String],
    /// Exact resource deltas consumed by this call (e.g. `("currency_minor_units", Int("500"))`,
    /// `("effect_count", Int("1"))`, `("llm_tokens", Int("1200"))`).
    pub charges: &'a BTreeMap<String, Value>,
    /// Optional observed age of the freshest authoritative context supporting this call.
    pub observed_input_age_ms: Option<u64>,
}

/// Outcome of evaluating (and optionally charging) an [`AuthorityLease`].
#[derive(Debug, Clone, PartialEq)]
pub struct LeaseCheck {
    pub verdict: PrimitiveVerdict,
    /// True specifically when a vector resource budget saturated (so Simplex fallback can
    /// match `FallbackTrigger::BudgetExhausted`).
    pub budget_exhausted: bool,
    /// True specifically when the lease's freshness ceiling was exceeded.
    pub stale_context: bool,
    /// Updated lease state with incremented `used` counters when `verdict` is `Allow`.
    pub updated_lease: Option<AuthorityLease>,
}

/// Check whether an allowlist permits `target`. An entry `"*"` matches everything;
/// an empty list permits nothing (fail-closed default-deny).
fn allows_str(list: &[String], target: &str) -> bool {
    list.iter().any(|x| x == "*" || x == target)
}

fn allows_id(list: &[Id], target: &Id) -> bool {
    list.iter().any(|x| x.as_str() == "*" || x == target)
}

/// Validate structural and arithmetic well-formedness of an [`AuthorityLease`].
///
/// Rejects:
/// - inverted time bounds (`expires_ms <= issued_ms`),
/// - duplicate budget dimension names,
/// - negative or non-numeric budget `cap` / `used`,
/// - `used > cap` on initial load,
/// - zero `max_staleness_ms`.
pub fn validate_lease(lease: &AuthorityLease) -> Result<(), String> {
    if lease.expires_ms <= lease.issued_ms {
        return Err(format!(
            "lease {} has invalid lifetime: expires_ms ({}) <= issued_ms ({})",
            lease.id, lease.expires_ms, lease.issued_ms
        ));
    }
    if lease.max_staleness_ms == Some(0) {
        return Err(format!("lease {} max_staleness_ms must be positive when declared", lease.id));
    }
    if lease.allowed_tools.is_empty() {
        return Err(format!("lease {} allowed_tools must be non-empty", lease.id));
    }
    if lease.allowed_operations.is_empty() {
        return Err(format!("lease {} allowed_operations must be non-empty", lease.id));
    }
    let mut seen_dims = std::collections::BTreeSet::new();
    for b in &lease.budgets {
        if b.dimension.trim().is_empty() {
            return Err(format!("lease {} contains an empty budget dimension", lease.id));
        }
        if !seen_dims.insert(b.dimension.as_str()) {
            return Err(format!("lease {} declares duplicate budget dimension {:?}", lease.id, b.dimension));
        }
        if exact_is_negative(&b.cap) != Some(false) {
            return Err(format!(
                "lease {} budget {:?} cap must be a non-negative exact number",
                lease.id, b.dimension
            ));
        }
        if exact_is_negative(&b.used) != Some(false) {
            return Err(format!(
                "lease {} budget {:?} used must be a non-negative exact number",
                lease.id, b.dimension
            ));
        }
        if matches!(exact_cmp(&b.used, &b.cap), None | Some(Ordering::Greater)) {
            return Err(format!("lease {} budget {:?} starts with used > cap", lease.id, b.dimension));
        }
    }
    Ok(())
}

/// Verify strict monotonic attenuation (`child ⊑ parent`) for sub-agent delegation.
///
/// Every dimension of `child` MUST stay equal to or strictly narrower than `parent`:
/// - Same `tenant` and `charter_digest`; `child.parent_lease == Some(parent.id)`;
/// - `parent` is not revoked and not expired at `now_ms`;
/// - `child.issued_ms >= parent.issued_ms` and `child.expires_ms <= parent.expires_ms`;
/// - `child.allowed_tools ⊆ parent.allowed_tools`, `allowed_operations ⊆ parent.allowed_operations`,
///   and `allowed_categories ⊆ parent.allowed_categories` (when parent restricts categories);
/// - If `parent` declares `max_staleness_ms`, `child` MUST declare a `max_staleness_ms <= parent`;
/// - For every budget declared on `parent`, `child` MUST also declare that dimension with
///   `child.cap <= (parent.cap - parent.used)` (remaining parent headroom).
pub fn check_attenuation(parent: &AuthorityLease, child: &AuthorityLease, now_ms: u64) -> Result<(), String> {
    validate_lease(parent)?;
    validate_lease(child)?;

    if parent.revoked_ms.is_some() {
        return Err(format!("parent lease {} is revoked and cannot delegate", parent.id));
    }
    if now_ms >= parent.expires_ms {
        return Err(format!("parent lease {} expired at {} and cannot delegate", parent.id, parent.expires_ms));
    }
    if child.parent_lease.as_ref() != Some(&parent.id) {
        return Err(format!("child lease {} must reference parent_lease {}", child.id, parent.id));
    }
    if child.tenant != parent.tenant {
        return Err(format!("child lease {} tenant {} differs from parent {}", child.id, child.tenant, parent.tenant));
    }
    if child.charter_digest != parent.charter_digest {
        return Err(format!(
            "child lease {} charter_digest differs from parent {}",
            child.id, parent.id
        ));
    }
    if child.issued_ms < parent.issued_ms {
        return Err(format!("child lease {} issued_ms precedes parent {}", child.id, parent.id));
    }
    if child.expires_ms > parent.expires_ms {
        return Err(format!(
            "child lease {} expires_ms ({}) widens parent {} ({})",
            child.id, child.expires_ms, parent.id, parent.expires_ms
        ));
    }

    // Space attenuation: tools, operations, and categories cannot widen.
    for tool in &child.allowed_tools {
        if !allows_id(&parent.allowed_tools, tool) {
            return Err(format!("child lease {} widens allowed_tools with {tool}", child.id));
        }
    }
    for op in &child.allowed_operations {
        if !allows_str(&parent.allowed_operations, op) {
            return Err(format!("child lease {} widens allowed_operations with {op:?}", child.id));
        }
    }
    if !parent.allowed_categories.is_empty() {
        if child.allowed_categories.is_empty() {
            return Err(format!(
                "child lease {} omits allowed_categories required by parent {}",
                child.id, parent.id
            ));
        }
        for cat in &child.allowed_categories {
            if !allows_str(&parent.allowed_categories, cat) {
                return Err(format!("child lease {} widens allowed_categories with {cat:?}", child.id));
            }
        }
    }

    // Condition attenuation: freshness ceiling cannot loosen.
    if let Some(p_stale) = parent.max_staleness_ms {
        match child.max_staleness_ms {
            Some(c_stale) if c_stale <= p_stale => {}
            Some(c_stale) => {
                return Err(format!(
                    "child lease {} widens max_staleness_ms ({c_stale} ms > parent {p_stale} ms)",
                    child.id
                ));
            }
            None => {
                return Err(format!(
                    "child lease {} removes max_staleness_ms ({p_stale} ms) required by parent {}",
                    child.id, parent.id
                ));
            }
        }
    }

    // Budget attenuation: child must carry every parent budget dimension and stay <= parent remaining.
    let child_by_dim: BTreeMap<&str, &ResourceBudget> =
        child.budgets.iter().map(|b| (b.dimension.as_str(), b)).collect();
    for pb in &parent.budgets {
        let Some(cb) = child_by_dim.get(pb.dimension.as_str()) else {
            return Err(format!(
                "child lease {} drops budget dimension {:?} enforced by parent {}",
                child.id, pb.dimension, parent.id
            ));
        };
        let remaining = exact_sub(&pb.cap, &pb.used).ok_or_else(|| {
            format!("parent lease {} budget {:?} arithmetic failed", parent.id, pb.dimension)
        })?;
        if matches!(exact_cmp(&cb.cap, &remaining), None | Some(Ordering::Greater)) {
            return Err(format!(
                "child lease {} budget {:?} cap exceeds parent {} remaining capacity",
                child.id, pb.dimension, parent.id
            ));
        }
    }

    Ok(())
}

/// Evaluate one call against an [`AuthorityLease`] at `now_ms` and atomically compute
/// updated saturating budget counters if allowed.
///
/// Kleene epistemic behavior:
/// - Clock before `issued_ms` -> `Unknown` (clock skew never silently permits).
/// - Missing or unparseable charge on a constrained budget dimension -> `Unknown` (except
///   `effect_count`, which defaults to `1` per call when not explicitly supplied).
/// - Revoked, expired, out-of-scope, or over-budget -> `Deny`.
pub fn check_and_charge_lease(lease: &AuthorityLease, req: &LeaseRequest<'_>, now_ms: u64) -> LeaseCheck {
    let deny = |msg: String, budget_exhausted: bool, stale_context: bool| LeaseCheck {
        verdict: PrimitiveVerdict::Deny(msg),
        budget_exhausted,
        stale_context,
        updated_lease: None,
    };
    let unknown = |msg: String, stale_context: bool| LeaseCheck {
        verdict: PrimitiveVerdict::Unknown(msg),
        budget_exhausted: false,
        stale_context,
        updated_lease: None,
    };

    if let Err(e) = validate_lease(lease) {
        return deny(e, false, false);
    }
    if lease.revoked_ms.is_some() {
        return deny(format!("lease {} has been revoked", lease.id), false, false);
    }
    if now_ms < lease.issued_ms {
        return unknown(
            format!("clock ({now_ms} ms) precedes lease {} issued_ms ({} ms)", lease.id, lease.issued_ms),
            false,
        );
    }
    if now_ms >= lease.expires_ms {
        return deny(
            format!("lease {} expired at {} ms (now {} ms)", lease.id, lease.expires_ms, now_ms),
            false,
            false,
        );
    }
    if &lease.tenant != req.tenant {
        return deny(format!("lease {} belongs to tenant {}, not {}", lease.id, lease.tenant, req.tenant), false, false);
    }
    if &lease.subject != req.subject {
        return deny(
            format!("lease {} is bound to subject {}, not {}", lease.id, lease.subject, req.subject),
            false,
            false,
        );
    }
    if !allows_id(&lease.allowed_tools, req.tool) {
        return deny(format!("lease {} does not cover tool {}", lease.id, req.tool), false, false);
    }
    if !allows_str(&lease.allowed_operations, req.operation) {
        return deny(format!("lease {} does not cover operation {:?}", lease.id, req.operation), false, false);
    }
    if !lease.allowed_categories.is_empty() {
        for cat in req.categories {
            if !allows_str(&lease.allowed_categories, cat) {
                return deny(
                    format!("lease {} does not authorize category {cat:?}", lease.id),
                    false,
                    false,
                );
            }
        }
    }

    // Condition check: freshness ceiling on the lease.
    if let Some(max_stale) = lease.max_staleness_ms {
        match req.observed_input_age_ms {
            None => {
                return unknown(
                    format!(
                        "lease {} requires observed input age <= {max_stale} ms, but input age is unknown",
                        lease.id
                    ),
                    true,
                );
            }
            Some(age) if age > max_stale => {
                return unknown(
                    format!(
                        "input age ({age} ms) exceeds lease {} freshness ceiling ({max_stale} ms)",
                        lease.id
                    ),
                    true,
                );
            }
            Some(_) => {}
        }
    }

    // Vector saturating budgets: evaluate ALL dimensions before committing any update.
    let mut next_budgets = Vec::with_capacity(lease.budgets.len());
    for b in &lease.budgets {
        let delta = match req.charges.get(&b.dimension) {
            Some(v) => v.clone(),
            None if b.dimension == "effect_count" => Value::int(1),
            None => Value::int(0),
        };
        match exact_is_negative(&delta) {
            None => {
                return unknown(
                    format!("charge for budget {:?} on lease {} is not an exact number", b.dimension, lease.id),
                    false,
                );
            }
            Some(true) => {
                return deny(
                    format!("negative charge on budget {:?} is forbidden (budgets are monotonic)", b.dimension),
                    false,
                    false,
                );
            }
            Some(false) => {}
        }
        let Some(next_used) = exact_add(&b.used, &delta) else {
            return unknown(
                format!("budget {:?} arithmetic overflow on lease {}", b.dimension, lease.id),
                false,
            );
        };
        if matches!(exact_cmp(&next_used, &b.cap), None | Some(Ordering::Greater)) {
            return deny(
                format!("lease {} exhausted budget dimension {:?}", lease.id, b.dimension),
                true,
                false,
            );
        }
        let mut updated = b.clone();
        updated.used = next_used;
        next_budgets.push(updated);
    }

    let mut updated_lease = lease.clone();
    updated_lease.budgets = next_budgets;
    LeaseCheck {
        verdict: PrimitiveVerdict::Allow(format!("within lease {} bounds and vector budgets", lease.id)),
        budget_exhausted: false,
        stale_context: false,
        updated_lease: Some(updated_lease),
    }
}
