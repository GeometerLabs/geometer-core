//! Scheduled upkeep of a ledger (plan 9.3 M6): the signing-key rotation
//! schedule, re-sealing payloads written before encryption, payload retention
//! by age and size (with tombstones), archival of old segments and removal of
//! archived history past its age (with a recorded gap), and copies of the
//! record's state to the second location a person chose.
//!
//! It runs on its own at most once an hour per tenant, after an append that
//! signed a checkpoint, and never makes that append fail: a step that fails is
//! skipped and reported the next time it is run explicitly
//! ([`crate::Ledger::maintain`], `geo prove maintain`).

use crate::ledger::Ledger;
use crate::policy::{DAY_MS, Policy};
use crate::{EvidenceError, Result, write_atomic};
use serde_json::{Value as J, json};

/// What one round of upkeep did.
#[derive(Debug, Clone, Default)]
pub struct Maintenance {
    /// A scheduled rotation made this key current.
    pub rotated: Option<String>,
    /// Payloads re-sealed from the clear.
    pub sealed: usize,
    /// Payloads removed by the retention policy (their entries stay).
    pub payloads_removed: Vec<u64>,
    /// Data keys destroyed because every payload under them was removed.
    pub keys_destroyed: Vec<String>,
    /// Segments moved to the archive: (first seq, last seq).
    pub archived: Vec<(u64, u64)>,
    /// Archived ranges removed past their age: (first seq, last seq).
    pub removed: Vec<(u64, u64)>,
    /// Copies written to the second location.
    pub anchors_copied: Vec<String>,
    /// Steps that could not run, in words.
    pub problems: Vec<String>,
}

impl Maintenance {
    pub fn to_json(&self) -> J {
        json!({
            "rotated_to": self.rotated, "sealed": self.sealed, "payloads_removed": self.payloads_removed,
            "keys_destroyed": self.keys_destroyed,
            "archived": self.archived.iter().map(|(a, b)| json!({"from": a, "to": b})).collect::<Vec<_>>(),
            "removed": self.removed.iter().map(|(a, b)| json!({"from": a, "to": b})).collect::<Vec<_>>(),
            "anchors_copied": self.anchors_copied, "problems": self.problems,
        })
    }
}

const EVERY_MS: u64 = 60 * 60 * 1000;

impl Ledger {
    fn maintenance_file(&self, tenant: &str) -> Result<std::path::PathBuf> {
        Ok(self.tenant_path(tenant)?.join("maintenance.json"))
    }

    /// When upkeep last ran for a tenant.
    pub fn last_maintained(&self, tenant: &str) -> Option<u64> {
        let b = std::fs::read(self.maintenance_file(tenant).ok()?).ok()?;
        serde_json::from_slice::<J>(&b).ok()?["last_ms"].as_u64()
    }

    /// Upkeep after an append, when due. Never fails the append.
    pub(crate) fn maintain_if_due(&self, tenant: &str) {
        use std::sync::atomic::Ordering::SeqCst;
        let now = self.now();
        if self.last_maintained(tenant).is_some_and(|t| now.saturating_sub(t) < EVERY_MS) {
            return;
        }
        if self.maintaining.compare_exchange(false, true, SeqCst, SeqCst).is_err() {
            return;
        }
        let _ = self.maintain(tenant);
        self.maintaining.store(false, SeqCst);
    }

    /// Run every upkeep step for a tenant now, under the ledger root's current
    /// policy (read again from `policy.json`).
    pub fn maintain(&self, tenant: &str) -> Result<Maintenance> {
        let dir = self.tenant_path(tenant)?;
        if !dir.exists() {
            return Err(EvidenceError::Invalid(format!("nothing is recorded for tenant {tenant}")));
        }
        let policy = Policy::load(self.root());
        let mut m = Maintenance::default();
        let now = self.now();
        let state: J = std::fs::read(self.maintenance_file(tenant)?)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| json!({}));
        let mut next = state.clone();
        next["last_ms"] = json!(now);
        write_atomic(&self.maintenance_file(tenant)?, next.to_string().as_bytes(), false)?;

        if let Some(days) = policy.signing_rotate_days {
            match self.keys().rotations_due(days * DAY_MS) {
                Ok(due) => {
                    for (suite, _old, age) in due {
                        match self.keys().rotate_suite(
                            &suite,
                            &format!(
                                "scheduled rotation: the key was {} days old (policy: every {days} days)",
                                age / DAY_MS
                            ),
                        ) {
                            Ok(new) => {
                                if m.rotated.is_none() {
                                    m.rotated = Some(new.to_string());
                                }
                            }
                            Err(e) => m.problems.push(format!("the scheduled key rotation could not run: {e}")),
                        }
                    }
                }
                Err(e) => m.problems.push(format!("the key schedule could not be read: {e}")),
            }
        }
        // Payloads written before encryption: sealed once (every newer payload is sealed when written).
        if state["legacy_sealed"] != true {
            match self.seal_legacy_payloads(tenant) {
                Ok(n) => {
                    m.sealed = n;
                    next["legacy_sealed"] = json!(true);
                    let _ = write_atomic(&self.maintenance_file(tenant)?, next.to_string().as_bytes(), false);
                }
                Err(e) => m.problems.push(format!("older call details could not be encrypted: {e}")),
            }
        }
        self.retain(tenant, &policy, now, &mut m);
        Ok(m)
    }
}
