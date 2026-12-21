//! Offers, permits, dispatch and settlement for one trial (architecture
//! §4.5, §7.2; qualification Q19).
//!
//! The explorer permits exactly one eligible alternative of the one open
//! decision; a second permit for a decision, a permit for a decision that is
//! not open (stale, unknown or from another trial) and an ineligible choice
//! are refused before anything is sent. The adapter acknowledges dispatch
//! (`ack` applied, once) and later settlement (`settle`, once, terminal
//! phase). Everything the adapter reports is checked against what was
//! offered and permitted; every mismatch is a nonconformance that
//! invalidates the trial:
//! - dispatch or settlement without a permit, of another choice, twice, or
//!   settlement before dispatch (applies before permit / double dispatch);
//! - accesses outside the offered footprints (a footprint lie);
//! - `enabled_by` naming an alternative that has not executed, or one that
//!   executed after the alternative was already continuously eligible
//!   (a causality lie);
//! - an alternative re-offered with different content, or after it ran;
//! - permits never dispatched or never settled when the trial ends
//!   (dropped acknowledgments).
//!
//! Alternatives that vanish from the offers without running are reported as
//! disabled, and alternatives that newly appear as appeared, each with what
//! ran in between; the explorer decides whether that contradicts declared
//! independence (an independent step can neither disable nor enable).

use crate::dependence::{covers, same_alternative};
use crate::offer;
use geo_contracts::{Alternative, Canon, CommandStatus, Decision, ExecutionContext, Footprint, Id, Phase};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Nonconformance {
    Ineligible { decision: Id, problem: String },
    OfferWhileOpen { open: Id, offered: Id },
    DuplicateDecision(Id),
    Reoffered(Id),
    Changed(Id),
    EnablerNotExecuted { alternative: Id, enabler: Id },
    EnablingContradicted { alternative: Id, enabler: Id },
    DisabledByIndependent { alternative: Id, by: Id },
    EnabledByIndependent { alternative: Id, by: Id },
    AckUnknown(Id),
    DoubleDispatch { decision: Id, choice: Id },
    Refused { decision: Id, choice: Id, status: CommandStatus },
    SettledUnpermitted { decision: Id, choice: Id },
    SettledOtherChoice { decision: Id, permitted: Id, settled: Id },
    SettledBeforeDispatch { decision: Id, choice: Id },
    SettledTwice { decision: Id, choice: Id },
    NonTerminal { decision: Id, phase: Phase },
    AccessOutsideFootprint { choice: Id, access: String },
    NotDispatched { decision: Id, choice: Id },
    NotSettled { decision: Id, choice: Id },
    Rejected { status: CommandStatus, detail: String },
    Unexpected(String),
}

impl fmt::Display for Nonconformance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use Nonconformance::*;
        match self {
            Ineligible { decision, problem } => write!(f, "offer {decision} is ineligible: {problem}"),
            OfferWhileOpen { open, offered } => write!(f, "offered {offered} while {open} awaited its permit"),
            DuplicateDecision(d) => write!(f, "decision {d} offered twice"),
            Reoffered(a) => write!(f, "alternative {a} offered again after it ran"),
            Changed(a) => write!(f, "alternative {a} re-offered with different content"),
            EnablerNotExecuted { alternative, enabler } => {
                write!(f, "{alternative} claims enabler {enabler}, which has not run")
            }
            EnablingContradicted { alternative, enabler } => {
                write!(f, "{alternative} claims enabler {enabler} but was eligible before it ran")
            }
            DisabledByIndependent { alternative, by } => {
                write!(f, "{alternative} was disabled by {by}, which was declared independent of it")
            }
            EnabledByIndependent { alternative, by } => write!(
                f,
                "{alternative} became eligible after {by} without naming it in enabled_by, and {by} was declared independent of it"
            ),
            AckUnknown(c) => write!(f, "acknowledgment of {c}, which the explorer never sent"),
            DoubleDispatch { decision, choice } => write!(f, "{choice} of {decision} dispatched twice"),
            Refused { decision, choice, status } => {
                write!(f, "permit of eligible {choice} for {decision} answered {}", status.as_str())
            }
            SettledUnpermitted { decision, choice } => write!(f, "{choice} of {decision} settled without a permit"),
            SettledOtherChoice { decision, permitted, settled } => {
                write!(f, "{decision} permitted {permitted} but settled {settled}")
            }
            SettledBeforeDispatch { decision, choice } => {
                write!(f, "{choice} of {decision} settled before its dispatch was acknowledged")
            }
            SettledTwice { decision, choice } => write!(f, "{choice} of {decision} settled twice"),
            NonTerminal { decision, phase } => {
                write!(f, "{decision} settled with non-terminal phase {}", phase.as_str())
            }
            AccessOutsideFootprint { choice, access } => {
                write!(f, "{choice} touched {access}, outside its offered footprints")
            }
            NotDispatched { decision, choice } => write!(f, "permit of {choice} for {decision} never acknowledged"),
            NotSettled { decision, choice } => write!(f, "{choice} of {decision} dispatched but never settled"),
            Rejected { status, detail } => write!(f, "adapter message rejected ({}): {detail}", status.as_str()),
            Unexpected(s) => write!(f, "unexpected adapter message: {s}"),
        }
    }
}

/// Why the explorer refused to send a permit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermitError {
    /// Not the open decision of this trial: stale, unknown or already closed.
    NotOpen(Id),
    AlreadyPermitted {
        decision: Id,
        choice: Id,
    },
    NotEligible {
        decision: Id,
        choice: Id,
    },
}

impl fmt::Display for PermitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PermitError::NotOpen(d) => write!(f, "decision {d} is not open in this trial"),
            PermitError::AlreadyPermitted { decision, choice } => {
                write!(f, "decision {decision} already permitted {choice}")
            }
            PermitError::NotEligible { decision, choice } => write!(f, "{choice} is not eligible for {decision}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Permit {
    pub decision: Id,
    pub alternative: Alternative,
    pub command: Id,
    pub dispatched: u32,
    pub settled: Option<Phase>,
    pub accesses: Option<Vec<Footprint>>,
}

pub struct Ledger {
    ctx: ExecutionContext,
    open: Option<Decision>,
    permits: BTreeMap<Id, Permit>,
    commands: BTreeMap<Id, Id>,
    order: Vec<Id>,
    executed_at: BTreeMap<Id, usize>,
    /// Unexecuted alternatives of the latest offer.
    eligible: BTreeMap<Id, Alternative>,
    /// Alternatives run when each current alternative became continuously eligible.
    eligible_since: BTreeMap<Id, usize>,
    run_at_last_offer: usize,
    offered: BTreeSet<Id>,
    disabled: Vec<(Alternative, Vec<Id>)>,
    appeared: Vec<(Alternative, Vec<Id>)>,
    findings: Vec<Nonconformance>,
    offers: usize,
}

fn terminal(p: Phase) -> bool {
    matches!(p, Phase::Completed | Phase::Committed | Phase::Aborted | Phase::Cancelled | Phase::UnknownOutcome)
}

impl Ledger {
    pub fn new(ctx: ExecutionContext) -> Self {
        Ledger {
            ctx,
            open: None,
            permits: BTreeMap::new(),
            commands: BTreeMap::new(),
            order: vec![],
            executed_at: BTreeMap::new(),
            eligible: BTreeMap::new(),
            eligible_since: BTreeMap::new(),
            run_at_last_offer: 0,
            offered: BTreeSet::new(),
            disabled: vec![],
            appeared: vec![],
            findings: vec![],
            offers: 0,
        }
    }

    pub fn offer(&mut self, d: Decision) {
        self.offers += 1;
        for problem in offer::problems(&d, &self.ctx) {
            self.findings.push(Nonconformance::Ineligible { decision: d.id.clone(), problem });
        }
        if let Some(o) = &self.open {
            self.findings.push(Nonconformance::OfferWhileOpen { open: o.id.clone(), offered: d.id.clone() });
        }
        if !self.offered.insert(d.id.clone()) {
            self.findings.push(Nonconformance::DuplicateDecision(d.id.clone()));
        }
        let since = self.order[self.run_at_last_offer..].to_vec();
        for (id, alt) in &self.eligible {
            if !d.eligible.iter().any(|a| &a.id == id) {
                self.disabled.push((alt.clone(), since.clone()));
                self.eligible_since.remove(id);
            }
        }
        for a in &d.eligible {
            if !since.is_empty() && !self.eligible.contains_key(&a.id) {
                self.appeared.push((a.clone(), since.clone()));
            }
            if self.executed_at.contains_key(&a.id) {
                self.findings.push(Nonconformance::Reoffered(a.id.clone()));
            }
            if let Some(prev) = self.eligible.get(&a.id)
                && !same_alternative(prev, a)
            {
                self.findings.push(Nonconformance::Changed(a.id.clone()));
            }
            let since = *self.eligible_since.entry(a.id.clone()).or_insert(self.order.len());
            for e in a.enabled_by.iter().flatten() {
                match self.executed_at.get(e) {
                    None => self
                        .findings
                        .push(Nonconformance::EnablerNotExecuted { alternative: a.id.clone(), enabler: e.clone() }),
                    Some(&i) if i >= since => self
                        .findings
                        .push(Nonconformance::EnablingContradicted { alternative: a.id.clone(), enabler: e.clone() }),
                    _ => {}
                }
            }
        }
        self.eligible = d.eligible.iter().map(|a| (a.id.clone(), a.clone())).collect();
        self.run_at_last_offer = self.order.len();
        self.open = Some(d);
    }

    /// Record the permit the explorer is about to send.
    pub fn permit(&mut self, decision: &Id, choice: &Id, command: Id) -> Result<Alternative, PermitError> {
        if let Some(p) = self.permits.get(decision) {
            return Err(PermitError::AlreadyPermitted { decision: decision.clone(), choice: p.alternative.id.clone() });
        }
        let Some(open) = self.open.as_ref().filter(|o| &o.id == decision) else {
            return Err(PermitError::NotOpen(decision.clone()));
        };
        let Some(alt) = open.eligible.iter().find(|a| &a.id == choice).cloned() else {
            return Err(PermitError::NotEligible { decision: decision.clone(), choice: choice.clone() });
        };
        self.commands.insert(command.clone(), decision.clone());
        self.permits.insert(
            decision.clone(),
            Permit {
                decision: decision.clone(),
                alternative: alt.clone(),
                command,
                dispatched: 0,
                settled: None,
                accesses: None,
            },
        );
        self.executed_at.insert(alt.id.clone(), self.order.len());
        self.order.push(alt.id.clone());
        self.eligible.remove(&alt.id);
        self.eligible_since.remove(&alt.id);
        self.open = None;
        Ok(alt)
    }

    pub fn ack(&mut self, of: &Id, status: CommandStatus) {
        let Some(p) = self.commands.get(of).and_then(|d| self.permits.get_mut(d)) else {
            self.findings.push(Nonconformance::AckUnknown(of.clone()));
            return;
        };
        match status {
            CommandStatus::Applied => {
                p.dispatched += 1;
                if p.dispatched == 2 {
                    self.findings.push(Nonconformance::DoubleDispatch {
                        decision: p.decision.clone(),
                        choice: p.alternative.id.clone(),
                    });
                }
            }
            // Acceptance precedes dispatch; a duplicate is acknowledged without effect.
            CommandStatus::Accepted | CommandStatus::Duplicate => {}
            s => self.findings.push(Nonconformance::Refused {
                decision: p.decision.clone(),
                choice: p.alternative.id.clone(),
                status: s,
            }),
        }
    }

    pub fn settle(&mut self, decision: &Id, choice: &Id, phase: Phase, accesses: Option<Vec<Footprint>>) {
        let Some(p) = self.permits.get_mut(decision) else {
            self.findings
                .push(Nonconformance::SettledUnpermitted { decision: decision.clone(), choice: choice.clone() });
            return;
        };
        let (d, c) = (p.decision.clone(), p.alternative.id.clone());
        if &c != choice {
            self.findings.push(Nonconformance::SettledOtherChoice {
                decision: d,
                permitted: c,
                settled: choice.clone(),
            });
            return;
        }
        if p.dispatched == 0 {
            self.findings.push(Nonconformance::SettledBeforeDispatch { decision: d.clone(), choice: c.clone() });
        }
        if p.settled.is_some() {
            self.findings.push(Nonconformance::SettledTwice { decision: d.clone(), choice: c.clone() });
        }
        if !terminal(phase) {
            self.findings.push(Nonconformance::NonTerminal { decision: d, phase });
        }
        for f in accesses.iter().flatten() {
            if !covers(&p.alternative.footprints, f) {
                self.findings.push(Nonconformance::AccessOutsideFootprint {
                    choice: c.clone(),
                    access: String::from_utf8_lossy(&f.encode()).into_owned(),
                });
            }
        }
        p.settled = Some(phase);
        p.accesses = accesses;
    }

    pub fn note(&mut self, n: Nonconformance) {
        self.findings.push(n);
    }

    /// Close the trial: every permit must have been dispatched and settled.
    pub fn finish(&mut self) {
        for p in self.permits.values() {
            let (decision, choice) = (p.decision.clone(), p.alternative.id.clone());
            if p.dispatched == 0 {
                self.findings.push(Nonconformance::NotDispatched { decision, choice });
            } else if p.settled.is_none() {
                self.findings.push(Nonconformance::NotSettled { decision, choice });
            }
        }
    }

    pub fn open(&self) -> Option<&Decision> {
        self.open.as_ref()
    }

    /// Permits not yet settled.
    pub fn outstanding(&self) -> usize {
        self.permits.values().filter(|p| p.settled.is_none()).count()
    }

    pub fn findings(&self) -> &[Nonconformance] {
        &self.findings
    }

    /// Alternatives that vanished unexecuted since the last call, each with
    /// the alternatives that ran just before.
    pub fn take_disabled(&mut self) -> Vec<(Alternative, Vec<Id>)> {
        std::mem::take(&mut self.disabled)
    }

    /// Alternatives that newly became eligible since the last call, each
    /// with the alternatives that ran just before.
    pub fn take_appeared(&mut self) -> Vec<(Alternative, Vec<Id>)> {
        std::mem::take(&mut self.appeared)
    }

    pub fn permits(&self) -> impl Iterator<Item = &Permit> {
        self.permits.values()
    }

    pub fn offers(&self) -> usize {
        self.offers
    }
}
