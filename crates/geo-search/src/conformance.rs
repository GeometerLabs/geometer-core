//! Adapter conformance (qualification Q19): what must hold before a
//! reduction may trust an adapter's offers.
//!
//! 1. An exhaustive search within a budget, every trial checked by the
//!    ledger: eligible offers, one dispatch and one terminal settlement per
//!    permit, nothing settled without a permit, accesses inside the offered
//!    footprints, causality claims consistent with what was eligible when,
//!    no disabling by declared-independent alternatives, identical offers
//!    when a prefix is re-executed. Every settlement must report its
//!    accesses: footprints that were never checked are not evidence.
//! 2. Protocol probes in fresh trials: a byte-identical retransmitted
//!    permit, a second permit for an applied decision, a permit for a
//!    decision never offered, an ineligible choice, a permit carrying the
//!    previous trial's context and an out-of-order permit must each be
//!    answered without a second (or any) dispatch or settlement.
//!
//! Passing yields `Evidence`, which `Dependence` needs for sleep sets and
//! source-set DPOR. A lie the protocol cannot reveal (offers and reported
//! accesses wrong in the same way) passes; its lost behaviour shows only
//! against an independent observation or reference.

use crate::dependence::{Dependence, Evidence};
use crate::explore::{Adapter, Config, Explorer};
use geo_contracts::*;

#[derive(Debug, Clone)]
pub struct Report {
    pub adapter: String,
    pub reach: SearchReach,
    /// Probes that ran (a model with no decision cannot be probed).
    pub probes: Vec<String>,
    pub findings: Vec<String>,
}

impl Report {
    pub fn passed(&self) -> bool {
        self.findings.is_empty() && self.reach.halted.is_none() && !self.probes.is_empty()
    }

    /// Evidence for reductions, only when every check passed.
    pub fn evidence(&self) -> Option<Evidence> {
        self.passed().then(|| Evidence {
            adapter: self.adapter.clone(),
            trials: self.reach.trials,
            digest: Digest::of(
                format!(
                    "geo-search/conformance/1 {} trials={} permits={} decisions={} finished={} probes={}",
                    self.adapter,
                    self.reach.trials,
                    self.reach.permits,
                    self.reach.decisions,
                    self.reach.finished,
                    self.probes.join(",")
                )
                .as_bytes(),
            ),
        })
    }
}

fn applied(msgs: &[Envelope], cmd: &Id) -> usize {
    msgs.iter()
        .filter(|e| matches!(&e.body, Command::Ack { of, status: CommandStatus::Applied, .. } if of == cmd))
        .count()
}

fn settled(msgs: &[Envelope], decision: &Id) -> usize {
    msgs.iter().filter(|e| matches!(&e.body, Command::Settle { decision: d, .. } if d == decision)).count()
}

fn first_offer(msgs: &[Envelope]) -> Option<Decision> {
    msgs.iter().find_map(|e| match &e.body {
        Command::Offer { decision } => Some(decision.clone()),
        _ => None,
    })
}

fn apply(session: &Id, ctx: &ExecutionContext, seq: u64, cmd: &str, decision: &Id, choice: &Id) -> Envelope {
    Envelope {
        protocol: PROTOCOL.into(),
        session: session.clone(),
        context: ctx.clone(),
        seq,
        command: Id::new(cmd).expect("valid command id"),
        body: Command::Apply { decision: decision.clone(), choice: choice.clone() },
    }
}

/// Run the conformance checks against `adapter` within `budget`.
pub fn check<A: Adapter + ?Sized>(adapter_id: &str, adapter: &mut A, budget: SearchBudget) -> Report {
    let campaign = Id::new("conformance").expect("valid id");
    let cfg = Config {
        campaign: campaign.clone(),
        strategy: SearchStrategy::Exhaustive,
        seed: 0,
        budget,
        dependence: Dependence::default(),
    };
    let mut x = Explorer::new(cfg).expect("exhaustive needs no evidence");
    let mut unobserved = 0;
    while let Some(t) = x.next_trial(adapter) {
        unobserved += t.unobserved;
    }
    let reach = x.reach();
    let mut findings: Vec<String> = reach.halted.iter().cloned().collect();
    if unobserved > 0 {
        findings
            .push(format!("{unobserved} settlement(s) did not report accesses: declared footprints are unverified"));
    }
    let mut probes = vec![];
    if reach.halted.is_none() {
        probe(adapter, &mut probes, &mut findings);
    }
    Report { adapter: adapter_id.into(), reach, probes, findings }
}

fn probe<A: Adapter + ?Sized>(adapter: &mut A, probes: &mut Vec<String>, findings: &mut Vec<String>) {
    let session = Id::new("conformance.probe").expect("valid id");
    let trial = Id::new("probe-1").expect("valid id");
    let ctx = match adapter.begin(&session, &trial) {
        Ok(c) => c,
        Err(e) => return findings.push(format!("probe reset not verified: {e}")),
    };
    let start = adapter.exchange(&[]);
    let Some(d) = first_offer(&start) else { return };
    let c0 = d.eligible[0].id.clone();
    let other = d.eligible.last().map(|a| a.id.clone()).unwrap_or(c0.clone());

    // A permit, then its byte-identical retransmission.
    let p0 = apply(&session, &ctx, 0, "x0", &d.id, &c0);
    let mut r0 = adapter.exchange(std::slice::from_ref(&p0));
    r0.extend(adapter.exchange(&[]));
    if applied(&r0, &p0.command) != 1 || settled(&r0, &d.id) != 1 {
        findings.push(format!(
            "permit of {c0} for {}: {} dispatch ack(s), {} settlement(s); expected one each",
            d.id,
            applied(&r0, &p0.command),
            settled(&r0, &d.id)
        ));
    }
    let r = adapter.exchange(std::slice::from_ref(&p0));
    probes.push("retransmitted-permit".into());
    if applied(&r, &p0.command) > 0 || settled(&r, &d.id) > 0 {
        findings.push(format!("a retransmitted permit for {} was dispatched again", d.id));
    }
    // A second permit (new command) for the applied decision.
    let p1 = apply(&session, &ctx, 1, "x1", &d.id, &other);
    let r = adapter.exchange(std::slice::from_ref(&p1));
    probes.push("second-permit".into());
    if applied(&r, &p1.command) > 0 || settled(&r, &d.id) > 0 {
        findings.push(format!("a second permit for decision {} was dispatched", d.id));
    }
    // A decision never offered, and an ineligible choice of the next open decision.
    let never = Id::new("never-offered").expect("valid id");
    let p2 = apply(&session, &ctx, 2, "x2", &never, &c0);
    let r = adapter.exchange(std::slice::from_ref(&p2));
    probes.push("unoffered-decision".into());
    if applied(&r, &p2.command) > 0 || settled(&r, &never) > 0 {
        findings.push("a permit for a decision never offered was dispatched".into());
    }
    let next = first_offer(&r0);
    if let Some(n) = &next {
        let bogus = Id::new("not-eligible").expect("valid id");
        let p3 = apply(&session, &ctx, 3, "x3", &n.id, &bogus);
        let r = adapter.exchange(std::slice::from_ref(&p3));
        probes.push("ineligible-choice".into());
        if applied(&r, &p3.command) > 0 || settled(&r, &n.id) > 0 {
            findings.push(format!("an ineligible choice for {} was dispatched", n.id));
        }
    }
    let _ = adapter.exchange(&[Envelope {
        protocol: PROTOCOL.into(),
        session: session.clone(),
        context: ctx.clone(),
        seq: 4,
        command: Id::new("x4").expect("valid id"),
        body: Command::Stop { reason: "probe".into() },
    }]);

    // A fresh trial: a permit with the previous trial's context is stale; a
    // permit that skips a sequence number is out of order.
    let trial2 = Id::new("probe-2").expect("valid id");
    let ctx2 = match adapter.begin(&session, &trial2) {
        Ok(c) => c,
        Err(e) => return findings.push(format!("probe reset not verified: {e}")),
    };
    let start2 = adapter.exchange(&[]);
    let any_settle = |r: &[Envelope]| r.iter().any(|e| matches!(e.body, Command::Settle { .. }));
    // The first alternative of the old trial's first decision is typically
    // eligible again after the reset: only fencing keeps it from running.
    let stale = apply(&session, &ctx, 5, "x5", &d.id, &c0);
    let r = adapter.exchange(std::slice::from_ref(&stale));
    probes.push("stale-permit".into());
    if applied(&r, &stale.command) > 0 || any_settle(&r) {
        findings.push("a permit carrying the previous trial's context was dispatched".into());
    }
    if let Some(d2) = first_offer(&start2) {
        let gap = apply(&session, &ctx2, 7, "y7", &d2.id, &d2.eligible[0].id);
        let r = adapter.exchange(std::slice::from_ref(&gap));
        probes.push("out-of-order-permit".into());
        if applied(&r, &gap.command) > 0 || any_settle(&r) {
            findings.push("a permit that skipped a sequence number was dispatched".into());
        }
    }
    let _ = adapter.exchange(&[Envelope {
        protocol: PROTOCOL.into(),
        session,
        context: ctx2,
        seq: 0,
        command: Id::new("y0").expect("valid id"),
        body: Command::Stop { reason: "probe".into() },
    }]);
}
