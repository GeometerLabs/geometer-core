//! Category-scoped circuit breakers (`RevocationController`; ADR-0072 §6.6).
//!
//! # Hardware Analogy (`RevocationController`)
//!
//! Physical authority switches allow an operator to sever one category of actuation
//! (e.g., motor power or spending relays) out-of-band without shutting down benign sensing,
//! telemetry, or read-only Q&A.
//!
//! [`CategorySwitchboard`] maps tool operations to named capability categories
//! (`money_movement`, `external_comms`, `infra_mutation`, etc.) and applies signed/audited
//! [`CategoryRevocation`] transitions immediately without requiring a full policy rollout
//! or killing unrelated read-only operations.

use crate::primitives::PrimitiveVerdict;
use geo_contracts::CategoryRevocation;
use std::collections::{BTreeMap, BTreeSet};

/// Pure, deterministic category circuit-breaker registry.
#[derive(Debug, Clone, Default)]
pub struct CategorySwitchboard {
    /// Category name -> set of operations belonging to this category (`"*"` covers all).
    category_ops: BTreeMap<String, BTreeSet<String>>,
    /// Category name -> latest revocation record (`revoked == true` means halted).
    states: BTreeMap<String, CategoryRevocation>,
}

impl CategorySwitchboard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Declare which operations belong to a category (additive across calls).
    pub fn register_category(&mut self, category: impl Into<String>, operations: &[String]) {
        let entry = self.category_ops.entry(category.into()).or_default();
        for op in operations {
            entry.insert(op.clone());
        }
    }

    /// Apply a [`CategoryRevocation`] event (either revoking `revoked = true` or restoring
    /// `revoked = false`). Any operations listed on the event are also registered under that
    /// category so ad-hoc emergency revocations take effect immediately.
    pub fn apply(&mut self, event: CategoryRevocation) {
        if !event.operations.is_empty() {
            self.register_category(event.category.clone(), &event.operations);
        }
        self.states.insert(event.category.clone(), event);
    }

    /// Replace all runtime revocation states from an authoritative snapshot (such as Guard's
    /// durable SQLite or PostgreSQL store), rebuilding category-to-operation mappings from the
    /// static `baseline_categories` plus any operations listed on persisted revocation records.
    pub fn replace_states(
        &mut self,
        baseline_categories: &BTreeMap<String, Vec<String>>,
        events: &[CategoryRevocation],
    ) {
        self.category_ops.clear();
        self.states.clear();
        for (cat, ops) in baseline_categories {
            self.register_category(cat.clone(), ops);
        }
        for ev in events {
            self.apply(ev.clone());
        }
    }

    /// Return all declared categories covering `operation` (sorted deterministically).
    pub fn categories_for_operation(&self, operation: &str) -> Vec<String> {
        self.category_ops
            .iter()
            .filter_map(|(cat, ops)| {
                (ops.contains("*") || ops.contains(operation)).then(|| cat.clone())
            })
            .collect()
    }

    /// Snapshot of all current category revocation records.
    pub fn status(&self) -> Vec<CategoryRevocation> {
        self.states.values().cloned().collect()
    }

    /// Check whether `operation` (or any explicitly supplied `extra_categories`) is blocked
    /// by an active category circuit breaker.
    pub fn check(&self, operation: &str, extra_categories: &[String]) -> PrimitiveVerdict {
        let mut cats = self.categories_for_operation(operation);
        for c in extra_categories {
            if !cats.contains(c) {
                cats.push(c.clone());
            }
        }
        cats.sort();
        for cat in &cats {
            if let Some(rec) = self.states.get(cat)
                && rec.revoked
            {
                return PrimitiveVerdict::Deny(format!(
                    "category {:?} is revoked by {} at {} ms ({})",
                    rec.category, rec.by, rec.at_ms, rec.reason
                ));
            }
        }
        PrimitiveVerdict::Allow(format!("no active category revocation blocks {operation}"))
    }
}
