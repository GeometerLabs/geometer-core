//! Statically bounded `O(1)` temporal sequence monitors (ADR-0072 §6.5).
//!
//! # Hardware Analogy (`StateMonitor` / Static-Memory Stream Monitors)
//!
//! Hardware temporal monitors (such as RTL finite-state sequence checkers and static-memory
//! stream languages like RTLola) evaluate call-ordering invariants in bounded memory without
//! unbounded trace scans:
//! - **`required_prior`:** e.g. `infra.apply` requires a preceding `infra.plan` (optionally
//!   sharing a `match_key_field` such as `plan_digest` within `window_ms`).
//! - **`forbidden_after`:** e.g. once an agent calls `web.fetch` or reads an untrusted
//!   `opinion` block, outbound `email.send` or `webhook.post` is locked for the remainder
//!   of the session/window (deterministic prompt-injection exfiltration barrier).
//!
//! # Epistemic Honesty on Bounded History
//!
//! If the fixed-capacity ring buffer has evicted older events (`oldest_retained_ms > window_start`),
//! a `forbidden_after` rule cannot safely assume no tainting call occurred before eviction:
//! it reports `Unknown` rather than silently permitting on truncated history.

use crate::calls::lookup_arg;
use crate::primitives::{PrimitiveVerdict, scalar_key_text};
use geo_contracts::{Id, SequenceRule, Value};
use std::collections::{BTreeMap, VecDeque};

/// Default static ring buffer capacity for [`SequenceMonitor`].
pub const DEFAULT_SEQUENCE_CAPACITY: usize = 512;

/// One recorded call event stored inside [`SequenceMonitor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallEvent {
    pub tool: Id,
    pub operation: String,
    /// Optional correlation key value (e.g. `plan_digest`, `order_id`, `session_id`).
    pub match_key: Option<String>,
    pub at_ms: u64,
}

/// Evaluation result for a single [`SequenceRule`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceStatus {
    pub verdict: PrimitiveVerdict,
}

/// Fixed-capacity temporal event monitor tracking recent call history in bounded memory.
#[derive(Debug, Clone)]
pub struct SequenceMonitor {
    capacity: usize,
    events: VecDeque<CallEvent>,
    /// True once at least one historical event has been evicted due to ring saturation.
    truncated: bool,
    /// Timestamp of the last evicted event, used to detect whether an eviction could fall
    /// inside a rule's lookback window.
    last_evicted_ms: Option<u64>,
}

impl Default for SequenceMonitor {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_SEQUENCE_CAPACITY)
    }
}

impl SequenceMonitor {
    /// Construct a bounded monitor retaining at most `capacity.max(1)` call events.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            events: VecDeque::new(),
            truncated: false,
            last_evicted_ms: None,
        }
    }

    /// Append one observed call event, evicting the oldest entry if full.
    pub fn record(&mut self, event: CallEvent) {
        if self.events.len() >= self.capacity
            && let Some(old) = self.events.pop_front()
        {
            self.truncated = true;
            self.last_evicted_ms = Some(old.at_ms);
        }
        self.events.push_back(event);
    }

    /// Number of retained events.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// True if no events have been recorded.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// True if the ring has evicted at least one earlier event.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// Evaluate one [`SequenceRule`] for a proposed `(tool, operation, args)` at `now_ms`.
    pub fn check(
        &self,
        rule: &SequenceRule,
        tool: &Id,
        operation: &str,
        args: &BTreeMap<String, Value>,
        now_ms: u64,
    ) -> SequenceStatus {
        if &rule.tool != tool || rule.operation != operation {
            return SequenceStatus {
                verdict: PrimitiveVerdict::Allow(format!(
                    "sequence rule {} not applicable to {tool}.{operation}",
                    rule.id
                )),
            };
        }

        let match_key = match &rule.match_key_field {
            Some(field) => match lookup_arg(args, field).and_then(scalar_key_text) {
                Some(k) => Some(k),
                None => {
                    return SequenceStatus {
                        verdict: PrimitiveVerdict::Unknown(format!(
                            "sequence rule {}: missing scalar correlation field {field:?}",
                            rule.id
                        )),
                    };
                }
            },
            None => None,
        };

        let in_window = |ev_ms: u64| -> Option<bool> {
            let age = now_ms.checked_sub(ev_ms)?;
            Some(match rule.window_ms {
                Some(w) => age <= w,
                None => true,
            })
        };

        // 1. Check forbidden_after first (taint lockout takes strict precedence).
        for ev in self.events.iter().rev() {
            if !rule.forbidden_after.iter().any(|op| op == &ev.operation) {
                continue;
            }
            if let Some(ref mk) = match_key
                && ev.match_key.as_deref() != Some(mk.as_str())
            {
                continue;
            }
            match in_window(ev.at_ms) {
                None => {
                    return SequenceStatus {
                        verdict: PrimitiveVerdict::Unknown(format!(
                            "sequence rule {}: clock ({now_ms} ms) precedes recorded event {} ({} ms)",
                            rule.id, ev.operation, ev.at_ms
                        )),
                    };
                }
                Some(true) => {
                    return SequenceStatus {
                        verdict: PrimitiveVerdict::Deny(format!(
                            "sequence rule {}: {} is forbidden after prior {} at {} ms",
                            rule.id, operation, ev.operation, ev.at_ms
                        )),
                    };
                }
                Some(false) => {}
            }
        }

        // If forbidden_after is active and the ring evicted an event that could fall inside
        // the window (or window is unbounded), we cannot prove no forbidden call happened.
        if !rule.forbidden_after.is_empty() && self.truncated {
            let eviction_in_scope = match (rule.window_ms, self.last_evicted_ms) {
                (None, _) => true,
                (Some(w), Some(ev_ms)) => now_ms.saturating_sub(ev_ms) <= w,
                (Some(_), None) => true,
            };
            if eviction_in_scope {
                return SequenceStatus {
                    verdict: PrimitiveVerdict::Unknown(format!(
                        "sequence rule {}: event ring truncated within lookback window; cannot confirm absence of forbidden_after",
                        rule.id
                    )),
                };
            }
        }

        // 2. Check required_prior: every listed operation must appear inside the window.
        for req_op in &rule.required_prior {
            let mut found = false;
            for ev in self.events.iter().rev() {
                if ev.operation != *req_op {
                    continue;
                }
                if let Some(ref mk) = match_key
                    && ev.match_key.as_deref() != Some(mk.as_str())
                {
                    continue;
                }
                match in_window(ev.at_ms) {
                    None => {
                        return SequenceStatus {
                            verdict: PrimitiveVerdict::Unknown(format!(
                                "sequence rule {}: clock ({now_ms} ms) precedes prior event {req_op} ({} ms)",
                                rule.id, ev.at_ms
                            )),
                        };
                    }
                    Some(true) => {
                        found = true;
                        break;
                    }
                    Some(false) => {}
                }
            }
            if !found {
                return SequenceStatus {
                    verdict: PrimitiveVerdict::Deny(format!(
                        "sequence rule {}: {operation} requires prior {req_op}{}",
                        rule.id,
                        rule.window_ms.map(|w| format!(" within {w} ms")).unwrap_or_default()
                    )),
                };
            }
        }

        SequenceStatus {
            verdict: PrimitiveVerdict::Allow(format!("sequence rule {} satisfied for {operation}", rule.id)),
        }
    }
}
