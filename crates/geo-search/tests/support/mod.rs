//! Test support: a protocol adapter over the reference model
//! (`geo_reference::model::Run`) with deliberate faults, sound footprint
//! widening, an oracle for trace classes computed from what each step
//! actually touched (independent of the engine's dependence relation), and
//! a generator of small finite models.
//!
//! R7: the adapter offers every move of the reference world, not only one
//! step per actor: injected faults (`fault` alternatives of the actor they
//! hit), timer expiries (`timer` alternatives of a `timer:<name>` actor)
//! and recorded data choices (`data` alternatives). A timer the adapter
//! cannot control, a fault it cannot inject and a choice with no recorded
//! response are excluded with a reason instead of being offered or answered.

#![allow(dead_code)]

pub mod generate;

use geo_contracts::session::{Effect, SessionGuard};
use geo_contracts::*;
use geo_reference::model::{EventKind, Execution, Faults, Injected, Instr, Model, Move, Run, TIMER};
use geo_search::rng::SplitMix;
use std::collections::{BTreeMap, BTreeSet};

pub fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    None,
    /// Runs the first eligible alternative right after offering, before any permit.
    ApplyBeforePermit,
    /// Runs another eligible alternative than the one permitted.
    WrongChoice,
    /// Never acknowledges dispatch.
    DropAck,
    /// Never reports settlement.
    DropSettle,
    /// No duplicate suppression: a retransmitted permit is applied again.
    DoubleDispatch,
    /// Ignores context, decision and sequence: applies any permit whose choice is eligible now.
    AcceptStale,
    /// Declares state writes on another key; reports the true accesses.
    LieFootprints,
    /// Declares and reports state writes on another key (undetectable by protocol).
    LieConsistently,
    /// Claims every alternative was enabled by the latest step.
    FalseEnabling,
    /// Leaves `enabled_by` absent.
    OmitCausality,
    /// Leaves `actor` absent.
    OmitActors,
    /// Hides one waiting actor's alternative from the second offer of a
    /// trial without running it (disabling by an unrelated step).
    Disable,
    /// Declares only the private namespace for a crash (not the messages it
    /// redelivers), and reports what really happened.
    CrashLocalOnly,
    /// Declares a receive enabled by nothing (not by the send that made it
    /// eligible), on another queue key than the send's.
    HideEnabling,
}

/// Sound over-approximation of declared footprints, decided per alternative
/// content (stable across re-execution).
#[derive(Debug, Clone, Copy)]
pub struct Widen {
    pub seed: u64,
    pub percent: u64,
}

/// One executed step as it really happened.
#[derive(Debug, Clone)]
pub struct Step {
    pub alt: String,
    /// The reference actor (`TIMER` for an expiry).
    pub actor: usize,
    /// The sequential process: the actor's lineage, or `timer:<name>`.
    pub lineage: String,
    pub op: String,
    /// (namespace, key, write), shared state and effects only.
    pub accesses: Vec<(String, String, bool)>,
    /// The step that really made this alternative eligible, when it was not
    /// program order (spawn, a send before a receive, a timer).
    pub enabled_by: Option<String>,
    pub mv: Move,
}

pub struct ModelAdapter {
    pub model: Model,
    pub fault: Fault,
    pub widen: Option<Widen>,
    /// Replaces declared footprints (a test's deliberate declaration).
    pub rewrite: Option<fn(&Alternative) -> Vec<Footprint>>,
    /// Report actual accesses on settlement (false: the adapter cannot observe them).
    pub report_accesses: bool,
    /// Faults the world injects (R7): offered as alternatives.
    pub faults: Faults,
    /// Timers whose expiry the adapter cannot select (a wall clock in an
    /// uncontrolled service): excluded, never offered.
    pub uncontrolled: Vec<&'static str>,
    /// Faults the adapter cannot inject: excluded, never offered.
    pub unsupported: Vec<Injected>,
    /// How data alternatives are labelled.
    pub source: ChoiceSource,
    /// Labels of recorded values per (slot, value); the value itself otherwise.
    pub labels: BTreeMap<(&'static str, i64), &'static str>,
    generation: u64,
    session: Option<Id>,
    ctx: Option<ExecutionContext>,
    guard: Option<SessionGuard>,
    run: Option<Run>,
    lineage: Vec<String>,
    spawns: Vec<u32>,
    stepped: Vec<u32>,
    enabler: Vec<Option<String>>,
    seq: u64,
    decisions: u32,
    open: Option<Decision>,
    /// Moves of the open decision's alternatives.
    moves: BTreeMap<Id, Move>,
    /// Alternatives of the previous offer with their true enabler.
    previous: BTreeMap<Id, Option<String>>,
    applied: BTreeMap<Id, (Id, Id)>,
    stopped: bool,
    /// Exclusions already reported by observation in this trial.
    blocked: BTreeSet<String>,
    pub steps: Vec<Step>,
    /// Effects as dispatched, duplicates included.
    pub effects: Vec<(String, i64)>,
    /// Exclusions offered so far, as "<alternative>: <reason>".
    pub excluded: BTreeSet<String>,
}

fn class(f: Injected) -> FaultClass {
    match f {
        Injected::LostRequest => FaultClass::TimeoutBeforeEffect,
        Injected::LostReply => FaultClass::TimeoutAfterEffect,
        Injected::Partial(_) => FaultClass::PartialEffect,
        Injected::Duplicate => FaultClass::DuplicateDelivery,
        Injected::AckLost => FaultClass::AckLoss,
        Injected::Crash => FaultClass::CrashRestart,
    }
}

impl ModelAdapter {
    pub fn new(model: Model, fault: Fault, widen: Option<Widen>) -> Self {
        ModelAdapter {
            model,
            fault,
            widen,
            rewrite: None,
            report_accesses: true,
            faults: Faults::none(),
            uncontrolled: vec![],
            unsupported: vec![],
            source: ChoiceSource::Recorded,
            labels: BTreeMap::new(),
            generation: 0,
            session: None,
            ctx: None,
            guard: None,
            run: None,
            lineage: vec![],
            spawns: vec![],
            stepped: vec![],
            enabler: vec![],
            seq: 0,
            decisions: 0,
            open: None,
            moves: BTreeMap::new(),
            previous: BTreeMap::new(),
            applied: BTreeMap::new(),
            stopped: false,
            blocked: BTreeSet::new(),
            steps: vec![],
            effects: vec![],
            excluded: BTreeSet::new(),
        }
    }

    pub fn with_faults(mut self, faults: Faults) -> Self {
        self.faults = faults;
        self
    }

    /// Continue reset generations after `g` (an environment restarted with
    /// its generation counter intact).
    pub fn after_generation(mut self, g: u64) -> Self {
        self.generation = g;
        self
    }

    /// The reference execution of the current (last) trial.
    pub fn execution(&self) -> Execution {
        self.run.as_ref().expect("a trial ran").execution()
    }

    fn adopt(&mut self, from: usize, by: Option<String>) {
        let hist: Vec<(usize, usize)> = self.run.as_ref().unwrap().history()[from..]
            .iter()
            .filter_map(|e| match e.kind {
                EventKind::Spawned { child } => Some((e.actor, child)),
                _ => None,
            })
            .collect();
        for (parent, child) in hist {
            assert_eq!(child, self.lineage.len(), "children are numbered in spawn order");
            self.lineage.push(format!("{}.{}", self.lineage[parent], self.spawns[parent]));
            self.spawns[parent] += 1;
            self.spawns.push(0);
            self.stepped.push(0);
            self.enabler.push(by.clone());
        }
    }

    fn emit(&mut self, out: &mut Vec<Envelope>, body: Command) {
        out.push(Envelope {
            protocol: PROTOCOL.into(),
            session: self.session.clone().unwrap(),
            context: self.ctx.clone().unwrap(),
            seq: self.seq,
            command: id(&format!("m{}", self.seq)),
            body,
        });
        self.seq += 1;
    }

    fn state_key(&self, var: &str) -> Value {
        match self.fault {
            Fault::LieFootprints | Fault::LieConsistently => Value::str(format!("{var}'")),
            _ => Value::str(var),
        }
    }

    fn queue_key(&self, q: &str, receive: bool) -> Value {
        match self.fault {
            Fault::HideEnabling if receive => Value::str(format!("{q}'")),
            _ => Value::str(q),
        }
    }

    fn private(&self, a: usize) -> Footprint {
        fp(&format!("local:{}", self.lineage[a]), Access::Write, vec![vec![]])
    }

    fn base_id(&self, a: usize) -> String {
        format!("{}:{}", self.lineage[a], self.stepped[a])
    }

    fn move_id(&self, m: Move) -> String {
        match m {
            Move::Step(a) => self.base_id(a),
            Move::Pick(a, i) => format!("{}/pick:{i}", self.base_id(a)),
            Move::Fault(a, f) => format!("{}/fault:{}", self.base_id(a), f.name()),
            Move::Fire(t) => format!("timer:{t}@{}", self.run.as_ref().unwrap().timers()[t].armed),
        }
    }

    fn label(&self, m: Move) -> String {
        match m {
            Move::Fire(t) => format!("timer:{t}"),
            _ => self.lineage[m.actor().unwrap()].clone(),
        }
    }

    /// Declared operation and footprints of a move (before it runs).
    fn declared(&self, m: Move) -> (String, Vec<Footprint>) {
        let run = self.run.as_ref().unwrap();
        let shared_budget = |mut v: Vec<Footprint>| {
            if matches!(m, Move::Fault(..)) && run.shared_fault_budget() {
                v.push(fp("faults", Access::Write, vec![vec![]]));
            }
            v
        };
        let clock = || fp("clock", Access::Write, vec![vec![]]);
        if let Move::Fire(t) = m {
            let var = run.timers()[t].var;
            return (
                format!("expire:{t}"),
                vec![
                    clock(),
                    fp("timer", Access::Write, vec![vec![Value::str(t)]]),
                    fp("state", Access::Write, vec![vec![Value::str(var)]]),
                ],
            );
        }
        let a = m.actor().unwrap();
        let ins = run.next(a).unwrap();
        if let Move::Fault(_, Injected::Crash) = m {
            let mut v = vec![self.private(a)];
            if self.fault != Fault::CrashLocalOnly {
                let queues: BTreeSet<&str> = run.held(a).iter().map(|(q, _)| *q).collect();
                v.extend(queues.into_iter().map(|q| fp("queue", Access::Write, vec![vec![self.queue_key(q, false)]])));
            }
            return ("crash".into(), shared_budget(v));
        }
        let locals = run.locals(a);
        let private = || self.private(a);
        let (op, v) = match ins {
            Instr::Read { var, .. } => ("read".into(), vec![fp("state", Access::Read, vec![vec![Value::str(*var)]])]),
            Instr::Write { var, .. } => (
                "write".into(),
                if run.buffered(a).is_some() {
                    vec![private()]
                } else {
                    vec![fp("state", Access::Write, vec![vec![self.state_key(var)]])]
                },
            ),
            Instr::Begin => ("begin".into(), vec![private()]),
            Instr::Abort => ("abort".into(), vec![private()]),
            Instr::Commit => {
                let keys: Vec<Vec<Value>> = run.buffered(a).unwrap().keys().map(|v| vec![self.state_key(v)]).collect();
                (
                    "commit".into(),
                    if keys.is_empty() { vec![private()] } else { vec![fp("state", Access::Write, keys)] },
                )
            }
            Instr::Effect { name, key } => (
                format!("effect:{name}"),
                vec![fp(&format!("effect:{name}"), Access::Write, vec![vec![Value::int(key.eval(locals) as i128)]])],
            ),
            Instr::Call { tool, keys, fence, .. } => {
                let n = match m {
                    Move::Fault(_, Injected::LostRequest) => 0,
                    Move::Fault(_, Injected::Partial(n)) => n as usize,
                    _ => keys.len(),
                };
                let mut v: Vec<Footprint> = vec![];
                if n > 0 {
                    let ks = keys[..n].iter().map(|k| vec![Value::int(k.eval(locals) as i128)]).collect();
                    v.push(fp(&format!("effect:{tool}"), Access::Write, ks));
                    if let Some((var, _)) = fence {
                        v.push(fp("state", Access::Read, vec![vec![Value::str(*var)]]));
                    }
                }
                if v.is_empty() {
                    v.push(private());
                }
                (format!("call:{tool}"), v)
            }
            Instr::Lookup { tool, key, .. } => (
                format!("lookup:{tool}"),
                vec![fp(&format!("effect:{tool}"), Access::Read, vec![vec![Value::int(key.eval(locals) as i128)]])],
            ),
            Instr::Cas { var, .. } => ("cas".into(), vec![fp("state", Access::Write, vec![vec![Value::str(*var)]])]),
            Instr::Send { queue, .. } => {
                (format!("send:{queue}"), vec![fp("queue", Access::Write, vec![vec![self.queue_key(queue, false)]])])
            }
            Instr::Recv { queue, .. } => {
                (format!("recv:{queue}"), vec![fp("queue", Access::Write, vec![vec![self.queue_key(queue, true)]])])
            }
            Instr::Ack { queue } => {
                (format!("ack:{queue}"), vec![fp("queue", Access::Write, vec![vec![self.queue_key(queue, false)]])])
            }
            Instr::Arm { timer, .. } => {
                (format!("arm:{timer}"), vec![clock(), fp("timer", Access::Write, vec![vec![Value::str(*timer)]])])
            }
            Instr::Cancel { timer, .. } => {
                (format!("cancel:{timer}"), vec![clock(), fp("timer", Access::Write, vec![vec![Value::str(*timer)]])])
            }
            Instr::Choose { slot, .. } => (format!("choose:{slot}"), vec![private()]),
            Instr::JumpIfNot { .. } | Instr::Spawn { .. } => unreachable!("local instructions are not offered"),
        };
        (op, shared_budget(v))
    }

    fn widened(&self, alt: &str, op: &str, fps: Vec<Footprint>) -> Vec<Footprint> {
        let Some(w) = self.widen else { return fps };
        let h = |salt: u64| {
            let text = format!("{alt}/{op}/{salt}");
            let mut s = w.seed;
            for b in text.bytes() {
                s = s.wrapping_mul(0x100_0000_01b3) ^ b as u64;
            }
            SplitMix::new(s).next_u64()
        };
        if h(99) % 100 < w.percent / 4 {
            return vec![]; // unknown scope everywhere
        }
        let mut out: Vec<Footprint> = fps
            .into_iter()
            .enumerate()
            .map(|(i, f)| {
                let r = h(i as u64);
                if r % 100 >= w.percent {
                    return f;
                }
                let FootprintScope::Exact { keys } = &f.scope else { return f };
                let key = keys.first().cloned();
                let scope = match (r >> 8) % 5 {
                    0 => FootprintScope::Range { low: key.clone(), high: key },
                    1 => FootprintScope::Range {
                        low: None,
                        high: keys.iter().max_by(|a, b| a.len().cmp(&b.len())).cloned(),
                    },
                    2 => FootprintScope::Range { low: key, high: None },
                    3 => FootprintScope::Predicate { expr: "matches(row)".into() },
                    _ => FootprintScope::Unknown,
                };
                // A range must still cover every declared key: fall back to unknown otherwise.
                let covered = match &scope {
                    FootprintScope::Range { .. } => keys.iter().all(|k| {
                        geo_search::dependence::covers(
                            &[Footprint { ns: f.ns.clone(), access: f.access, scope: scope.clone() }],
                            &Footprint {
                                ns: f.ns.clone(),
                                access: f.access,
                                scope: FootprintScope::Exact { keys: vec![k.clone()] },
                            },
                        )
                    }),
                    _ => true,
                };
                Footprint { ns: f.ns, access: f.access, scope: if covered { scope } else { FootprintScope::Unknown } }
            })
            .collect();
        if h(7) % 100 < w.percent / 2 {
            out.push(fp("state", Access::Read, vec![vec![Value::str("x")]]));
        }
        out
    }

    /// Whether a move's eligibility is announced by another actor's step
    /// (a receive waiting on its queue, a timer expiry) rather than by
    /// program order and spawning (the R6 rule).
    fn appears(&self, m: Move) -> bool {
        match m {
            Move::Fire(_) => true,
            _ => matches!(self.run.as_ref().unwrap().next(m.actor().unwrap()), Some(Instr::Recv { .. })),
        }
    }

    /// The step that really made `m` eligible (None: program order).
    fn true_enabler(&self, alt: &Id, m: Move) -> Option<String> {
        if !self.appears(m) {
            let a = m.actor().unwrap();
            return if self.stepped[a] == 0 { self.enabler[a].clone() } else { None };
        }
        if let Some(e) = self.previous.get(alt) {
            return e.clone();
        }
        let last = self.steps.last()?;
        (last.lineage != self.label(m)).then(|| last.alt.clone())
    }

    fn alternative(&self, m: Move) -> Alternative {
        let alt = self.move_id(m);
        let lin = self.label(m);
        let (op, declared) = self.declared(m);
        let footprints = self.widened(&alt, &op, declared);
        let truth = self.true_enabler(&id(&alt), m);
        let enabled_by = match self.fault {
            Fault::OmitCausality => None,
            Fault::FalseEnabling => Some(self.steps.last().map(|s| id(&s.alt)).into_iter().collect()),
            Fault::HideEnabling if self.appears(m) => Some(vec![]),
            _ => Some(truth.iter().map(|s| id(s)).collect()),
        };
        let run = self.run.as_ref().unwrap();
        let kind = match m {
            Move::Step(_) => None,
            Move::Fault(a, f) => Some(AlternativeKind::Fault { class: class(f), of: id(&self.base_id(a)) }),
            Move::Fire(t) => {
                Some(AlternativeKind::Timer { timer: t.into(), deadline: run.timers()[t].deadline.max(0) as u64 })
            }
            Move::Pick(a, i) => {
                let Some(Instr::Choose { slot, options, .. }) = run.next(a) else { unreachable!() };
                let label = self.labels.get(&(*slot, options[i])).map_or(options[i].to_string(), |l| l.to_string());
                Some(AlternativeKind::Data { slot: slot.to_string(), label, source: self.source })
            }
        };
        let boundary = match m {
            Move::Fire(_) => Boundary::Timer,
            _ => Boundary::Custom,
        };
        let mut a = Alternative {
            id: id(&alt),
            op: OperationRef { boundary, name: op },
            actor: (self.fault != Fault::OmitActors).then(|| id(&lin)),
            footprints,
            enabled_by,
            kind,
        };
        if let Some(f) = self.rewrite {
            a.footprints = f(&a);
        }
        a
    }

    /// Offer the next decision if none is open and something can move.
    fn pump(&mut self, out: &mut Vec<Envelope>) {
        if self.open.is_some() || self.stopped {
            return;
        }
        let run = self.run.as_ref().unwrap();
        let mut excluded = BTreeMap::new();
        let mut offered = vec![];
        for m in run.moves() {
            let blocked = match m {
                Move::Fire(t) if self.uncontrolled.contains(&t) => {
                    Some(format!("uncontrolled: timer {t} expires on a clock the adapter cannot select"))
                }
                Move::Fault(_, f) if self.unsupported.contains(&f) => {
                    Some(format!("unsupported: the adapter cannot inject {}", f.name()))
                }
                _ => None,
            };
            match blocked {
                Some(why) => {
                    excluded.insert(self.move_id(m), why);
                }
                None => offered.push(m),
            }
        }
        for a in 0..run.actor_count() {
            if let Some(Instr::Choose { slot, options, .. }) = run.next(a)
                && options.is_empty()
            {
                excluded.insert(
                    self.base_id(a),
                    format!("unrecorded: no recorded response for {slot}; a live call is not a replay"),
                );
            }
        }
        let mut eligible: Vec<Alternative> = offered.iter().map(|&m| self.alternative(m)).collect();
        let mut moves: BTreeMap<Id, Move> =
            eligible.iter().map(|a| a.id.clone()).zip(offered.iter().copied()).collect();
        if self.fault == Fault::Disable && self.decisions == 1 && eligible.len() > 1 {
            let gone = eligible.pop().unwrap();
            moves.remove(&gone.id);
        }
        self.excluded.extend(excluded.iter().map(|(k, v)| format!("{k}: {v}")));
        if eligible.is_empty() {
            // Nothing left but exclusions: report them, since no decision can.
            for (alt, why) in excluded {
                if self.blocked.insert(alt.clone()) {
                    let o = self.exclusion(&alt, &why);
                    self.emit(out, Command::Observe { observation: o });
                }
            }
            return;
        }
        self.previous = moves.iter().map(|(alt, &m)| (alt.clone(), self.true_enabler(alt, m))).collect();
        let what = if eligible.iter().any(|a| a.kind.is_some()) { "alternative(s)" } else { "actor(s)" };
        let d = Decision {
            id: id(&format!("g{}.d{}", self.generation, self.decisions)),
            context: self.ctx.clone().unwrap(),
            trigger: format!("{} {what} ready", eligible.len()),
            eligible,
            excluded,
            chosen: None,
        };
        self.moves = moves;
        self.decisions += 1;
        if let Some(g) = self.guard.as_mut() {
            g.note_offered(d.clone());
        }
        self.open = Some(d.clone());
        self.emit(out, Command::Offer { decision: d.clone() });
        if self.fault == Fault::ApplyBeforePermit {
            let first = d.eligible[0].clone();
            let (accesses, phase) = self.step(&first.id);
            self.emit(
                out,
                Command::Settle { decision: d.id, choice: first.id, phase, accesses: Some(accesses), detail: None },
            );
        }
    }

    /// Execute the move of alternative `alt`; returns the accesses the adapter reports.
    fn step(&mut self, alt: &Id) -> (Vec<Footprint>, Phase) {
        let mv = self.moves[alt];
        let lin = self.label(mv);
        let enabled_by = self.true_enabler(alt, mv);
        let run = self.run.as_ref().unwrap();
        let ins = mv.actor().map(|a| run.next(a).unwrap().clone());
        let buffered = mv.actor().is_some_and(|a| run.buffered(a).is_some());
        let fence = match &ins {
            Some(Instr::Call { fence: Some((var, _)), .. }) => Some(*var),
            _ => None,
        };
        let shared_budget = matches!(mv, Move::Fault(..)) && run.shared_fault_budget();
        let (op, _) = self.declared(mv);
        let run = self.run.as_mut().unwrap();
        let h0 = run.history().len();
        run.apply(mv);
        let events: Vec<EventKind> = run.history()[h0..].iter().map(|e| e.kind.clone()).collect();
        if let Some(a) = mv.actor() {
            self.stepped[a] += 1;
        }
        self.adopt(h0, Some(alt.to_string()));
        let mut truth: Vec<(String, String, bool)> = vec![];
        let mut reported: Vec<Footprint> = vec![];
        let mut touch = |ns: &str, key: Vec<Value>, shown: String, write: bool| {
            truth.push((ns.to_string(), shown, write));
            reported.push(fp(ns, if write { Access::Write } else { Access::Read }, vec![key]));
        };
        let crash = matches!(mv, Move::Fault(_, Injected::Crash));
        let mut phase = Phase::Completed;
        match &ins {
            _ if crash => {}
            Some(Instr::Read { var, .. }) => touch("state", vec![Value::str(*var)], var.to_string(), false),
            Some(Instr::Write { var, .. }) if !buffered => {
                touch("state", vec![self.reported_key(var)], var.to_string(), true)
            }
            Some(Instr::Abort) => phase = Phase::Aborted,
            Some(Instr::Commit) => phase = Phase::Committed,
            _ => {}
        }
        let commit = matches!(ins, Some(Instr::Commit)) && !crash;
        let write = matches!(ins, Some(Instr::Write { .. })) && !crash;
        for e in &events {
            match *e {
                EventKind::CommittedWrite { var, .. } if commit => {
                    touch("state", vec![self.reported_key(var)], var.to_string(), true)
                }
                EventKind::CommittedWrite { var, .. } if !write => {
                    touch("state", vec![Value::str(var)], var.to_string(), true)
                }
                EventKind::Effect { name, key } => {
                    touch(&format!("effect:{name}"), vec![Value::int(key as i128)], key.to_string(), true);
                    self.effects.push((name.to_string(), key));
                }
                EventKind::Deduplicated { name, key } | EventKind::Looked { name, key, .. } => {
                    touch(&format!("effect:{name}"), vec![Value::int(key as i128)], key.to_string(), false)
                }
                EventKind::Swapped { var, ok: false } => touch("state", vec![Value::str(var)], var.to_string(), false),
                EventKind::Rejected { .. } | EventKind::TimedOut { committed: 0, .. } => phase = Phase::Aborted,
                EventKind::Sent { queue, .. }
                | EventKind::Acked { queue, .. }
                | EventKind::AckLost { queue, .. }
                | EventKind::Requeued { queue, .. } => touch("queue", vec![Value::str(queue)], queue.to_string(), true),
                EventKind::Delivered { queue, .. } => {
                    touch("queue", vec![self.queue_key(queue, true)], queue.to_string(), true)
                }
                EventKind::TimerArmed { timer, .. }
                | EventKind::TimerCancelled { timer, .. }
                | EventKind::TimerFired { timer } => {
                    touch("clock", vec![], String::new(), true);
                    touch("timer", vec![Value::str(timer)], timer.to_string(), true);
                }
                _ => {}
            }
        }
        if let Some(var) = fence
            && !crash
            && mv != Move::Fault(mv.actor().unwrap(), Injected::LostRequest)
        {
            touch("state", vec![Value::str(var)], var.to_string(), false);
        }
        if shared_budget {
            touch("faults", vec![], String::new(), true);
        }
        if reported.is_empty()
            && let Some(a) = mv.actor()
        {
            reported.push(self.private(a));
        }
        let actor = mv.actor().unwrap_or(TIMER);
        self.steps.push(Step { alt: alt.to_string(), actor, lineage: lin, op, accesses: truth, enabled_by, mv });
        (reported, phase)
    }

    fn exclusion(&self, alt: &str, why: &str) -> Observation {
        Observation {
            id: id(&format!("g{}.excluded.{}", self.generation, self.blocked.len())),
            context: self.ctx.clone().unwrap(),
            seq: self.seq,
            phase: Phase::Aborted,
            source: id("reference-model-adapter"),
            actor: None,
            principal: None,
            action: None,
            intent: None,
            attempt: None,
            op: OperationRef { boundary: Boundary::Custom, name: geo_search::choice::EXCLUDED_OP.into() },
            footprints: vec![],
            entities: vec![],
            values: BTreeMap::from([
                ("alternative".to_string(), Value::str(alt)),
                ("reason".to_string(), Value::str(why)),
            ]),
            txn: None,
            causes: vec![],
            observer: true,
        }
    }

    fn reported_key(&self, var: &str) -> Value {
        match self.fault {
            Fault::LieConsistently => Value::str(format!("{var}'")),
            _ => Value::str(var),
        }
    }

    fn apply(&mut self, out: &mut Vec<Envelope>, cmd: Id, decision: Id, choice: Id) {
        self.applied.insert(cmd.clone(), (decision.clone(), choice.clone()));
        let d = self.open.take().expect("an open decision");
        assert_eq!(d.id, decision, "the guard only passes the open decision");
        if self.fault != Fault::DropAck {
            self.emit(out, Command::Ack { of: cmd, status: CommandStatus::Applied, detail: None });
        }
        let ran = match self.fault {
            Fault::WrongChoice => d.eligible.iter().map(|a| a.id.clone()).find(|a| *a != choice).unwrap_or(choice),
            _ => choice,
        };
        let (accesses, phase) = self.step(&ran);
        if self.fault != Fault::DropSettle {
            let accesses = self.report_accesses.then_some(accesses);
            self.emit(out, Command::Settle { decision, choice: ran, phase, accesses, detail: None });
        }
        self.pump(out);
    }
}

pub fn fp(ns: &str, access: Access, keys: Vec<Vec<Value>>) -> Footprint {
    Footprint { ns: ns.into(), access, scope: FootprintScope::Exact { keys } }
}

impl geo_search::Adapter for ModelAdapter {
    fn begin(&mut self, session: &Id, trial: &Id) -> Result<ExecutionContext, String> {
        self.generation += 1;
        let ctx =
            ExecutionContext::TestTrial { campaign: None, trial: trial.clone(), generation: Some(self.generation) };
        self.session = Some(session.clone());
        self.ctx = Some(ctx.clone());
        self.guard = Some(SessionGuard::with_context(session.clone(), ctx.clone()));
        self.run = Some(Run::with_faults(&self.model, &self.faults));
        let roots = self.model.actors.len();
        self.lineage = (0..roots).map(|i| format!("a{i}")).collect();
        self.spawns = vec![0; roots];
        self.stepped = vec![0; roots];
        self.enabler = vec![None; roots];
        self.adopt(0, None);
        self.seq = 0;
        self.decisions = 0;
        self.open = None;
        self.moves.clear();
        self.previous.clear();
        self.applied.clear();
        self.stopped = false;
        self.blocked.clear();
        self.steps.clear();
        self.effects.clear();
        Ok(ctx)
    }

    fn exchange(&mut self, inbox: &[Envelope]) -> Vec<Envelope> {
        let mut out = vec![];
        for env in inbox {
            if self.fault == Fault::AcceptStale {
                match &env.body {
                    Command::Apply { choice, .. } => {
                        if let Some(d) = self.open.clone()
                            && d.eligible.iter().any(|a| &a.id == choice)
                        {
                            self.apply(&mut out, env.command.clone(), d.id, choice.clone());
                        }
                    }
                    Command::Stop { .. } => self.stopped = true,
                    _ => {}
                }
                continue;
            }
            let r = self.guard.as_mut().unwrap().receive(&env.encode());
            match r.effect {
                Some(Effect::Apply { decision, choice }) => self.apply(&mut out, env.command.clone(), decision, choice),
                Some(Effect::Stop(_)) => self.stopped = true,
                Some(_) => {}
                None if r.status == CommandStatus::Duplicate && self.fault == Fault::DoubleDispatch => {
                    // Re-dispatch the retransmitted permit: the effect happens twice.
                    if let Some((decision, choice)) = self.applied.get(&env.command).cloned() {
                        self.emit(
                            &mut out,
                            Command::Ack { of: env.command.clone(), status: CommandStatus::Applied, detail: None },
                        );
                        if let Some(s) = self.steps.iter().find(|s| s.alt == choice.as_str()).cloned()
                            && let Some((ns, key, _)) = s.accesses.first()
                            && let Some(name) = ns.strip_prefix("effect:")
                        {
                            self.effects.push((name.to_string(), key.parse().unwrap()));
                        }
                        self.emit(
                            &mut out,
                            Command::Settle { decision, choice, phase: Phase::Completed, accesses: None, detail: None },
                        );
                    }
                }
                None => {
                    let of = env.command.clone();
                    self.emit(&mut out, Command::Ack { of, status: r.status, detail: Some(r.detail) });
                }
            }
        }
        if inbox.is_empty() {
            self.pump(&mut out);
        }
        out
    }
}

/// Retransmits every command it forwards (a duplicating transport).
pub struct Duplicating<A>(pub A);

impl<A: geo_search::Adapter> geo_search::Adapter for Duplicating<A> {
    fn begin(&mut self, session: &Id, trial: &Id) -> Result<ExecutionContext, String> {
        self.0.begin(session, trial)
    }
    fn exchange(&mut self, inbox: &[Envelope]) -> Vec<Envelope> {
        let mut out = self.0.exchange(inbox);
        if inbox.iter().any(|e| matches!(e.body, Command::Apply { .. })) {
            out.extend(self.0.exchange(inbox));
        }
        out
    }
}

// ------------------------------------------------------------- the oracle

/// Order-sensitive properties as (first, then) effect names.
pub type Ordered = [(&'static str, &'static str)];

fn oracle_dependent(s: &Step, t: &Step, watched: &[Vec<String>]) -> bool {
    if s.lineage == t.lineage || t.enabled_by.as_deref() == Some(s.alt.as_str()) {
        return true;
    }
    let touches =
        s.accesses.iter().any(|(ns, k, w)| t.accesses.iter().any(|(n2, k2, w2)| ns == n2 && k == k2 && (*w || *w2)));
    let sees = |x: &Step, set: &Vec<String>| x.accesses.iter().any(|(ns, _, _)| set.contains(ns));
    touches || watched.iter().any(|set| sees(s, set) && sees(t, set))
}

/// Canonical Mazurkiewicz class of one complete execution, from what each
/// step actually touched: the steps plus the orientation of every dependent
/// pair.
pub fn trace_class(steps: &[Step], ordered: &Ordered) -> String {
    let watched: Vec<Vec<String>> =
        ordered.iter().map(|(f, t)| vec![format!("effect:{f}"), format!("effect:{t}")]).collect();
    trace_class_watching(steps, &watched)
}

/// As `trace_class`, for order-sensitive properties given as the namespace
/// sets they watch (two steps touching one set are ordered).
pub fn trace_class_watching(steps: &[Step], watched: &[Vec<String>]) -> String {
    let mut events: Vec<String> = steps.iter().map(|s| format!("{}={}{:?}", s.alt, s.op, s.accesses)).collect();
    events.sort();
    let mut pairs = vec![];
    for (i, s) in steps.iter().enumerate() {
        for t in &steps[i + 1..] {
            if oracle_dependent(s, t, watched) {
                pairs.push(format!("{}<{}", s.alt, t.alt));
            }
        }
    }
    pairs.sort();
    format!("{}|{}", events.join(","), pairs.join(","))
}

pub fn budget(trials: u64) -> SearchBudget {
    SearchBudget { trials, permits: trials * 64, depth: 64 }
}

pub fn alt_ids(t: &geo_search::Trial) -> BTreeSet<String> {
    t.decisions.iter().flat_map(|d| d.eligible.iter().map(|a| a.id.to_string())).collect()
}

/// Offered operations by content (id, operation, footprints): a branch that
/// runs a different operation under the same lineage counts as new.
pub fn offered_ops(t: &geo_search::Trial) -> BTreeSet<String> {
    t.decisions
        .iter()
        .flat_map(|d| d.eligible.iter().map(|a| String::from_utf8_lossy(&a.encode()).into_owned()))
        .collect()
}
