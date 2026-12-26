//! Input-freshness watchdogs and bounded `VerifiedReadCache` (ADR-0072 §6.2).
//!
//! # Hardware Analogy (`FreshnessMonitor`)
//!
//! Hardware sensor buses attach monotonic freshness timers to incoming values so an aged
//! or disconnected sensor decays automatically from valid (`⊤`) to Kleene `Unknown` (`?`)
//! rather than silently passing stale data into an actuator register.
//!
//! In software agents, long-running workflows routinely read authoritative state (order
//! status, inventory, market quote, policy snapshot), pause for a `202 Held` human approval
//! or context compaction, and later dispatch a write against stale facts.
//! [`VerifiedReadCache`] and [`check_freshness`] enforce exact staleness ceilings and
//! optional snapshot-digest pinning, decaying expired or clock-skewed reads to `Unknown`.

use crate::calls::lookup_arg;
use crate::primitives::{PrimitiveVerdict, scalar_key_text, tier_rank};
use geo_contracts::{Digest, FreshnessRule, Id, Value, VerifiedRead};
use std::collections::{BTreeMap, VecDeque};

/// Default static ring capacity for [`VerifiedReadCache`].
pub const DEFAULT_READ_CACHE_CAPACITY: usize = 512;

/// Key indexing the latest [`VerifiedRead`] for one `(source, operation, entity_key)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ReadSlotKey {
    source: String,
    operation: String,
    entity_key: String,
}

/// Statically bounded cache of authoritative [`VerifiedRead`] observations.
///
/// Reused by both [`check_freshness`] (staleness watchdogs) and
/// [`crate::primitives::provenance::check_argument_provenance`] (wire-level noninterference
/// argument pinning). Evicts oldest inserted keys deterministically when `capacity` is
/// reached, guaranteeing `O(capacity)` memory across arbitrarily long sessions.
#[derive(Debug, Clone)]
pub struct VerifiedReadCache {
    capacity: usize,
    order: VecDeque<ReadSlotKey>,
    entries: BTreeMap<ReadSlotKey, VerifiedRead>,
}

impl Default for VerifiedReadCache {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_READ_CACHE_CAPACITY)
    }
}

impl VerifiedReadCache {
    /// Construct a bounded cache holding at most `capacity.max(1)` distinct entity slots.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            order: VecDeque::new(),
            entries: BTreeMap::new(),
        }
    }

    /// Record an authoritative read observation. If the same `(source, operation, entity_key)`
    /// already exists, updates it only if `read.observed_ms >= existing.observed_ms` so an
    /// out-of-order older packet never overwrites fresher state.
    pub fn record(&mut self, read: VerifiedRead) {
        let key = ReadSlotKey {
            source: read.source.to_string(),
            operation: read.operation.clone(),
            entity_key: read.entity_key.clone(),
        };
        if let Some(existing) = self.entries.get(&key) {
            if read.observed_ms < existing.observed_ms {
                return;
            }
            self.entries.insert(key, read);
            return;
        }
        if self.entries.len() >= self.capacity
            && let Some(evicted) = self.order.pop_front()
        {
            self.entries.remove(&evicted);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, read);
    }

    /// Retrieve the freshest recorded read for `(source, operation, entity_key)`.
    pub fn get(&self, source: &Id, operation: &str, entity_key: &str) -> Option<&VerifiedRead> {
        let key = ReadSlotKey {
            source: source.to_string(),
            operation: operation.to_string(),
            entity_key: entity_key.to_string(),
        };
        self.entries.get(&key)
    }

    /// Retrieve the most recent recorded read for `(source, operation)` across any entity key.
    /// Used when a provenance rule omits `key_field` and checks session-scoped authoritative reads.
    pub fn latest_for_operation(&self, source: &Id, operation: &str) -> Option<&VerifiedRead> {
        self.entries
            .values()
            .filter(|r| &r.source == source && r.operation == operation)
            .max_by_key(|r| r.observed_ms)
    }

    /// Number of currently cached distinct entity slots.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True if no reads are cached.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Detailed result of evaluating one [`FreshnessRule`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreshnessCheck {
    pub verdict: PrimitiveVerdict,
    /// Measured age (`now_ms - observed_ms`) when a matching read existed and the clock
    /// did not roll back.
    pub observed_age_ms: Option<u64>,
    /// Snapshot digest carried by the matched read, if any.
    pub snapshot_digest: Option<Digest>,
}

/// Evaluate a single [`FreshnessRule`] for an outgoing call `(tool, operation, args)` at `now_ms`.
///
/// `expected_snapshot`: optional caller-supplied or prior-approval pinned snapshot digest
/// verified when `rule.require_snapshot_match` is `true`.
pub fn check_freshness(
    rule: &FreshnessRule,
    tool: &Id,
    operation: &str,
    args: &BTreeMap<String, Value>,
    cache: &VerifiedReadCache,
    now_ms: u64,
    expected_snapshot: Option<&Digest>,
) -> FreshnessCheck {
    if &rule.tool != tool || rule.operation != operation {
        return FreshnessCheck {
            verdict: PrimitiveVerdict::Allow(format!("freshness rule {} not applicable to {tool}.{operation}", rule.id)),
            observed_age_ms: None,
            snapshot_digest: None,
        };
    }
    let Some(raw_key) = lookup_arg(args, &rule.key_field) else {
        return FreshnessCheck {
            verdict: PrimitiveVerdict::Unknown(format!(
                "freshness rule {}: missing key field {:?} in call arguments",
                rule.id, rule.key_field
            )),
            observed_age_ms: None,
            snapshot_digest: None,
        };
    };
    let Some(entity_key) = scalar_key_text(raw_key) else {
        return FreshnessCheck {
            verdict: PrimitiveVerdict::Unknown(format!(
                "freshness rule {}: key field {:?} is not a scalar",
                rule.id, rule.key_field
            )),
            observed_age_ms: None,
            snapshot_digest: None,
        };
    };
    let Some(read) = cache.get(tool, &rule.source_operation, &entity_key) else {
        return FreshnessCheck {
            verdict: PrimitiveVerdict::Unknown(format!(
                "freshness rule {}: no authoritative read of {}.{} for key {:?}",
                rule.id, tool, rule.source_operation, entity_key
            )),
            observed_age_ms: None,
            snapshot_digest: None,
        };
    };

    if tier_rank(read.provenance) < tier_rank(rule.min_provenance) {
        return FreshnessCheck {
            verdict: PrimitiveVerdict::Deny(format!(
                "freshness rule {}: read provenance {} is below required {}",
                rule.id,
                read.provenance.as_str(),
                rule.min_provenance.as_str()
            )),
            observed_age_ms: None,
            snapshot_digest: read.snapshot_digest.clone(),
        };
    }

    // Clock rollback must never compute a wrapped or zero age: decay immediately to Unknown.
    let Some(age_ms) = now_ms.checked_sub(read.observed_ms) else {
        return FreshnessCheck {
            verdict: PrimitiveVerdict::Unknown(format!(
                "freshness rule {}: clock ({now_ms} ms) precedes read timestamp ({} ms)",
                rule.id, read.observed_ms
            )),
            observed_age_ms: None,
            snapshot_digest: read.snapshot_digest.clone(),
        };
    };

    if age_ms > rule.max_staleness_ms {
        return FreshnessCheck {
            verdict: PrimitiveVerdict::Unknown(format!(
                "freshness rule {}: authoritative read for {:?} is stale ({age_ms} ms > max {} ms)",
                rule.id, entity_key, rule.max_staleness_ms
            )),
            observed_age_ms: Some(age_ms),
            snapshot_digest: read.snapshot_digest.clone(),
        };
    }

    if rule.require_snapshot_match {
        match (&read.snapshot_digest, expected_snapshot) {
            (None, _) => {
                return FreshnessCheck {
                    verdict: PrimitiveVerdict::Unknown(format!(
                        "freshness rule {}: read for {:?} has no snapshot_digest to pin",
                        rule.id, entity_key
                    )),
                    observed_age_ms: Some(age_ms),
                    snapshot_digest: None,
                };
            }
            (Some(actual), Some(expected)) if actual != expected => {
                return FreshnessCheck {
                    verdict: PrimitiveVerdict::Deny(format!(
                        "freshness rule {}: snapshot digest drifted (expected {}, observed {})",
                        rule.id, expected, actual
                    )),
                    observed_age_ms: Some(age_ms),
                    snapshot_digest: Some(actual.clone()),
                };
            }
            (Some(actual), None) => {
                // Present and fresh snapshot digest recorded when no prior pin was supplied.
                return FreshnessCheck {
                    verdict: PrimitiveVerdict::Allow(format!(
                        "freshness rule {}: read for {:?} is fresh ({age_ms} ms <= {} ms) with snapshot {}",
                        rule.id, entity_key, rule.max_staleness_ms, actual
                    )),
                    observed_age_ms: Some(age_ms),
                    snapshot_digest: Some(actual.clone()),
                };
            }
            (Some(actual), Some(_)) => {
                return FreshnessCheck {
                    verdict: PrimitiveVerdict::Allow(format!(
                        "freshness rule {}: read for {:?} is fresh ({age_ms} ms) and matches pinned snapshot {}",
                        rule.id, entity_key, actual
                    )),
                    observed_age_ms: Some(age_ms),
                    snapshot_digest: Some(actual.clone()),
                };
            }
        }
    }

    FreshnessCheck {
        verdict: PrimitiveVerdict::Allow(format!(
            "freshness rule {}: read for {:?} is fresh ({age_ms} ms <= {} ms)",
            rule.id, entity_key, rule.max_staleness_ms
        )),
        observed_age_ms: Some(age_ms),
        snapshot_digest: read.snapshot_digest.clone(),
    }
}
