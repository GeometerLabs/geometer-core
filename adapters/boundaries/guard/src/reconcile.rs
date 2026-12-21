//! Background reconciliation (M3, ADR-0039): uncertain and acknowledged effects are settled from
//! the provider's own record without waiting for the agent to call again. The pass only asks the
//! provider (a receipt lookup); it never sends the call again. An effect it cannot settle stays
//! uncertain, keeps its reserved capacity and is reported, for the next call, the next pass, a
//! verified provider event or a person.

use crate::engine::Guard;
use crate::store::{Facts, IntentRow, Writer};
use geo_contracts::*;
use serde_json::{Value as J, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// What one pass did.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Report {
    pub checked: usize,
    pub confirmed: usize,
    pub still_pending: usize,
    pub failed: usize,
    pub not_found: usize,
    pub errors: Vec<String>,
}

impl Report {
    pub fn to_json(&self) -> J {
        json!({"checked": self.checked, "confirmed": self.confirmed, "still_pending": self.still_pending,
            "failed": self.failed, "not_found": self.not_found, "errors": self.errors})
    }
}

/// How long a replica holds an intent while it asks the provider about it, so that another does not ask too.
const RECONCILE_LEASE_MS: u64 = 2_000;

impl Guard {
    /// One reconciliation pass over the enforced intents that are dispatched, uncertain or only
    /// acknowledged and have not changed for longer than the provider's reply timeout.
    pub fn reconcile_once(&self) -> Report {
        let now = (self.clock)();
        let mut rep = Report::default();
        let Ok(Some(active)) = self.store.active() else {
            rep.errors.push("no active policy".into());
            return rep;
        };
        let cutoff = now.saturating_sub(self.cfg().upstream_timeout_ms);
        let rows = match self.store.claim_for_reconcile(now, cutoff, 200, RECONCILE_LEASE_MS) {
            Ok(r) => r,
            Err(e) => {
                rep.errors.push(e.to_string());
                return rep;
            }
        };
        self.telemetry.set_gauge("geo_guard.reconcile.backlog", rows.len() as f64);
        for row in rows {
            rep.checked += 1;
            if let Err(e) = self.reconcile_row(&active.bundle, &row, now, "receipt_lookup", &mut rep) {
                rep.errors.push(format!("{}: {e}", short(&row.record.intent)));
            }
        }
        rep
    }

    /// Settle one intent from the provider's record (also used when a provider event names it).
    pub(crate) fn reconcile_row(
        &self,
        bundle: &PolicyBundle,
        row: &IntentRow,
        now: u64,
        via: &str,
        rep: &mut Report,
    ) -> Result<(), String> {
        let r = &row.record;
        let Some(contract) = Self::contract_for(bundle, &r.tool, &r.operation) else {
            return Err("the active policy has no intent contract for it".into());
        };
        let Some(rl) = &contract.receipt else {
            return Err(
                "no structured receipt lookup is declared, so only the next call or a person can settle it".into()
            );
        };
        if r.state == IntentState::Dispatched {
            let _ = self.store.intent_settle(
                "enforce",
                &r.tenant,
                &r.intent,
                &[IntentState::Dispatched],
                IntentState::OutcomeUnknown,
                Facts::default(),
                "no outcome was recorded for the attempt (the Guard may have stopped while it was in flight)",
                None,
                Writer::Takeover(row.fence),
                now,
            );
        }
        // The lookup needs the call's arguments: the decision's copy (redaction only replaces
        // credential-shaped values, never an identity or an amount).
        let args = self
            .store
            .decision(r.decision.as_str())
            .map_err(|e| e.to_string())?
            .map(|d| d.arguments)
            .ok_or("the decision that dispatched it is not recorded")?;
        match self.lookup_declared(rl, &args, r.provider_effect.as_deref())? {
            Some(f) => {
                use crate::receipt::Class;
                match f.class {
                    Class::Confirmed => rep.confirmed += 1,
                    Class::Pending => rep.still_pending += 1,
                    Class::Failed => rep.failed += 1,
                }
                let row_now = self.store.intent("enforce", &r.tenant, &r.intent).map_err(|e| e.to_string())?;
                if let Some(cur) = row_now {
                    let _ = self.apply_found("enforce", &cur, &f, now, via, false);
                }
                Ok(())
            }
            None => {
                rep.not_found += 1;
                let _ = self.store.intent_settle(
                    "enforce",
                    &r.tenant,
                    &r.intent,
                    &[IntentState::OutcomeUnknown, IntentState::Dispatched],
                    IntentState::OutcomeUnknown,
                    Facts::default(),
                    "background check: the provider shows no record of it yet; it is not sent again",
                    None,
                    Writer::Takeover(row.fence),
                    now,
                );
                Ok(())
            }
        }
    }
}

fn short(i: &Id) -> String {
    i.as_str().chars().take(19).collect()
}

/// Run [`Guard::reconcile_once`] every `interval_ms` until `stop` is set.
pub fn spawn(g: Arc<Guard>, interval_ms: u64, stop: Arc<AtomicBool>) {
    if interval_ms == 0 {
        return;
    }
    std::thread::spawn(move || {
        loop {
            // Sleep in short steps so a stopped Guard ends the thread promptly.
            let mut slept = 0;
            while slept < interval_ms {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                let step = (interval_ms - slept).min(200);
                std::thread::sleep(Duration::from_millis(step));
                slept += step;
            }
            // M4: time-based escalation of held calls rides on the same pass.
            g.review_tick();
            let rep = g.reconcile_once();
            if !rep.errors.is_empty() || rep.confirmed + rep.failed > 0 {
                let _ = g.evidence.control("background_reconciliation", rep.to_json(), (g.clock)());
            }
        }
    });
}
