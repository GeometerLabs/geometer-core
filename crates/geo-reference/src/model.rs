//! Finite actor/state models with an explicit exhaustive scheduler.
//!
//! Each actor runs a small program. Every instruction that touches shared
//! state, a transaction boundary or an external effect is a scheduling point;
//! local control flow (jumps, spawning) executes eagerly between points. The
//! scheduler enumerates every interleaving of scheduling points, re-executing
//! from the initial state for each branch, so actors spawned only on some
//! branches are discovered by execution rather than by permuting a trace.
//!
//! Transactions buffer writes (read-your-writes) and publish them at commit;
//! an abort discards them. Other actors read committed state only.
//!
//! R7 adds what a fault, timer or data choice can change, each as a move the
//! scheduler enumerates next to the ordinary steps (`Move`):
//! - tool calls with a reply (`Call`): provider-side idempotency keys,
//!   fencing (the provider commits only while a state variable holds the
//!   expected value) and a receipt lookup (`Lookup`); injected faults lose
//!   the request before the effect, lose the reply after it, commit a strict
//!   prefix of a multi-part call, or deliver the request twice;
//! - a broker queue (`Send`, blocking `Recv`, `Ack`): a lost ack or a crash
//!   of the holder redelivers the message;
//! - crash/restart: the actor loses locals, its open transaction and the
//!   messages it holds, keeps every durable effect, and restarts its program;
//! - timers on a virtual clock (`Arm`, `Cancel`): any armed timer whose
//!   deadline is the earliest may expire between any two steps, and expiry
//!   is the only thing that advances virtual time;
//! - atomic compare-and-set (`Cas`) for leases and fencing tokens;
//! - data choices (`Choose`): one move per recorded option (a model
//!   response, a retrieved document); an empty option list is an unrecorded
//!   request and blocks the actor (never a made-up answer).
//!
//! Faults are bounded per actor and optionally per execution (`Faults`);
//! a model without faults, timers, queues or choices enumerates exactly the
//! executions it did before R7.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Const(i64),
    Local(&'static str),
    Add(Box<Expr>, Box<Expr>),
    Sub(Box<Expr>, Box<Expr>),
    Gt(Box<Expr>, Box<Expr>),
    Eq(Box<Expr>, Box<Expr>),
}

impl Expr {
    pub fn c(n: i64) -> Expr {
        Expr::Const(n)
    }
    pub fn l(n: &'static str) -> Expr {
        Expr::Local(n)
    }
    pub fn eval(&self, locals: &BTreeMap<&'static str, i64>) -> i64 {
        match self {
            Expr::Const(n) => *n,
            Expr::Local(n) => *locals.get(n).unwrap_or(&0),
            Expr::Add(a, b) => a.eval(locals) + b.eval(locals),
            Expr::Sub(a, b) => a.eval(locals) - b.eval(locals),
            Expr::Gt(a, b) => (a.eval(locals) > b.eval(locals)) as i64,
            Expr::Eq(a, b) => (a.eval(locals) == b.eval(locals)) as i64,
        }
    }
}

/// Reply codes a `Call` leaves in its `into` local.
pub const REPLY_OK: i64 = 1;
pub const REPLY_TIMEOUT: i64 = 0;
pub const REPLY_REJECTED: i64 = -1;

#[derive(Debug, Clone, PartialEq)]
pub enum Instr {
    /// Shared read into a local.
    Read {
        var: &'static str,
        into: &'static str,
    },
    /// Shared write (buffered inside a transaction).
    Write {
        var: &'static str,
        value: Expr,
    },
    Begin,
    Commit,
    Abort,
    /// Non-transactional external effect (e.g. a payment) keyed by an expression.
    Effect {
        name: &'static str,
        key: Expr,
    },
    /// Local: jump to `target` when `cond` evaluates to 0.
    JumpIfNot {
        cond: Expr,
        target: usize,
    },
    /// Local: start a new actor running `program`.
    Spawn {
        program: Vec<Instr>,
    },
    /// A tool call with a reply: the provider commits one `tool` effect per
    /// key, in order. With `idem`, a key the provider already committed
    /// under an idempotency key is replayed without a new effect. With
    /// `fence = (var, expected)`, the provider commits only while committed
    /// `var` equals `expected` (a fencing token or a still-valid approval);
    /// otherwise it rejects without effect. `into` receives `REPLY_OK`,
    /// `REPLY_REJECTED` or, when a fault lost the request or the reply,
    /// `REPLY_TIMEOUT` (the caller cannot tell whether anything committed).
    Call {
        tool: &'static str,
        keys: Vec<Expr>,
        idem: bool,
        fence: Option<(&'static str, Expr)>,
        into: &'static str,
    },
    /// Receipt lookup: `into` = committed `tool` effects for `key`, read from
    /// the provider's own ledger.
    Lookup {
        tool: &'static str,
        key: Expr,
        into: &'static str,
    },
    /// Atomic compare-and-set on committed state: `into` = 1 when swapped.
    Cas {
        var: &'static str,
        expect: Expr,
        new: Expr,
        into: &'static str,
    },
    /// Publish a message on `queue`.
    Send {
        queue: &'static str,
        value: Expr,
    },
    /// Blocks until `queue` has a ready message, then takes the oldest one
    /// (redeliveries first) and holds it unacknowledged.
    Recv {
        queue: &'static str,
        into: &'static str,
    },
    /// Acknowledge the oldest message this actor holds from `queue` (no-op
    /// when it holds none).
    Ack {
        queue: &'static str,
    },
    /// (Re)arm `timer` to expire `after` virtual time units from now; its
    /// expiry sets committed `var` to `value`.
    Arm {
        timer: &'static str,
        after: i64,
        var: &'static str,
        value: i64,
    },
    /// Cancel `timer`: `into` = 1 when it was armed, 0 when it had already
    /// expired, been cancelled or never been armed.
    Cancel {
        timer: &'static str,
        into: &'static str,
    },
    /// A data choice: one move per option (a recorded model response, a
    /// retrieved document). No options: an unrecorded request, which blocks.
    Choose {
        slot: &'static str,
        options: Vec<i64>,
        into: &'static str,
    },
}

impl Instr {
    fn is_local(&self) -> bool {
        matches!(self, Instr::JumpIfNot { .. } | Instr::Spawn { .. })
    }
}

/// Actor of events caused by a timer expiry rather than by an actor.
pub const TIMER: usize = usize::MAX;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    Read {
        var: &'static str,
        value: i64,
    },
    /// A write took effect in committed state (autocommit, at commit, by a
    /// successful compare-and-set or by a timer expiry).
    CommittedWrite {
        var: &'static str,
        value: i64,
    },
    /// A write buffered inside a transaction (not yet an effect).
    BufferedWrite {
        var: &'static str,
        value: i64,
    },
    Commit,
    Abort,
    /// A committed external effect (an `Effect` or one part of a `Call`).
    Effect {
        name: &'static str,
        key: i64,
    },
    Spawned {
        child: usize,
    },
    /// The provider recognised an idempotency key: no new effect.
    Deduplicated {
        name: &'static str,
        key: i64,
    },
    /// The provider's fence failed: no effect.
    Rejected {
        name: &'static str,
    },
    /// The caller's call timed out; `committed` effects happened anyway.
    TimedOut {
        name: &'static str,
        committed: usize,
    },
    Looked {
        name: &'static str,
        key: i64,
        count: i64,
    },
    Swapped {
        var: &'static str,
        ok: bool,
    },
    Sent {
        queue: &'static str,
        msg: u64,
        value: i64,
    },
    Delivered {
        queue: &'static str,
        msg: u64,
        redelivered: bool,
    },
    Acked {
        queue: &'static str,
        msg: u64,
    },
    /// The actor believes it acknowledged; the broker never saw it.
    AckLost {
        queue: &'static str,
        msg: u64,
    },
    /// The message is ready again (after a lost ack or a crash of its holder).
    Requeued {
        queue: &'static str,
        msg: u64,
    },
    /// The actor crashed and restarted its program.
    Crashed,
    TimerArmed {
        timer: &'static str,
        deadline: i64,
    },
    TimerFired {
        timer: &'static str,
    },
    TimerCancelled {
        timer: &'static str,
        ok: bool,
    },
    Chose {
        slot: &'static str,
        value: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub actor: usize,
    pub kind: EventKind,
}

#[derive(Debug, Clone)]
pub struct Model {
    pub initial: BTreeMap<&'static str, i64>,
    pub actors: Vec<Vec<Instr>>,
}

/// An injected fault: an alternative outcome of an actor's next scheduling point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Injected {
    /// `Call`: the request is lost before the provider acts; the caller times out.
    LostRequest,
    /// `Call`: the provider processes the request; the reply is lost; the caller times out.
    LostReply,
    /// `Call` with several keys: the first `n` commit, then the reply is lost.
    Partial(u8),
    /// `Call`: the request reaches the provider twice (a transport retry);
    /// the caller sees the second reply.
    Duplicate,
    /// `Ack` while holding a message: the acknowledgment is lost and the
    /// broker redelivers the message.
    AckLost,
    /// Instead of its next step the actor crashes and restarts: locals, its
    /// open transaction and held messages (redelivered) are lost; durable
    /// state, effects and armed timers stay.
    Crash,
}

impl Injected {
    pub fn name(&self) -> String {
        match self {
            Injected::LostRequest => "lost-request".into(),
            Injected::LostReply => "lost-reply".into(),
            Injected::Partial(n) => format!("partial-{n}"),
            Injected::Duplicate => "duplicate".into(),
            Injected::AckLost => "ack-lost".into(),
            Injected::Crash => "crash".into(),
        }
    }
}

/// Which faults may be injected and how many (a fault budget).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Faults {
    pub lost_request: bool,
    pub lost_reply: bool,
    pub partial: bool,
    pub duplicate: bool,
    pub ack_loss: bool,
    pub crash: bool,
    /// Faults each actor may suffer in one execution (0: none).
    pub per_actor: u32,
    /// Faults per execution across all actors (None: only the per-actor bound).
    pub total: Option<u32>,
}

impl Faults {
    pub fn none() -> Faults {
        Faults::default()
    }

    /// Every fault class, `per_actor` each actor.
    pub fn all(per_actor: u32) -> Faults {
        Faults {
            lost_request: true,
            lost_reply: true,
            partial: true,
            duplicate: true,
            ack_loss: true,
            crash: true,
            per_actor,
            total: None,
        }
    }
}

/// One scheduling choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Move {
    /// The actor's next scheduling point, ordinary outcome.
    Step(usize),
    /// The actor's `Choose`, option index.
    Pick(usize, usize),
    /// The actor's next scheduling point under an injected fault.
    Fault(usize, Injected),
    /// A timer with the earliest deadline expires (virtual time advances to it).
    Fire(&'static str),
}

impl Move {
    /// The actor that moves (None: a timer expiry).
    pub fn actor(&self) -> Option<usize> {
        match self {
            Move::Step(a) | Move::Pick(a, _) | Move::Fault(a, _) => Some(*a),
            Move::Fire(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerState {
    Armed,
    Fired,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timer {
    pub deadline: i64,
    pub var: &'static str,
    pub value: i64,
    pub state: TimerState,
    /// Times this timer has been armed (1 after the first `Arm`).
    pub armed: u32,
}

#[derive(Debug, Clone, Default)]
struct Queue {
    /// Ready message ids, next delivery first.
    ready: VecDeque<u64>,
    values: BTreeMap<u64, i64>,
    deliveries: BTreeMap<u64, u32>,
}

#[derive(Clone)]
struct ActorState {
    program: Vec<Instr>,
    pc: usize,
    locals: BTreeMap<&'static str, i64>,
    txn: Option<BTreeMap<&'static str, i64>>,
    /// Unacknowledged messages, oldest first.
    held: Vec<(&'static str, u64)>,
    faults: u32,
}

impl ActorState {
    fn new(program: Vec<Instr>) -> ActorState {
        ActorState { program, pc: 0, locals: BTreeMap::new(), txn: None, held: vec![], faults: 0 }
    }
}

#[derive(Clone)]
struct World {
    committed: BTreeMap<&'static str, i64>,
    actors: Vec<ActorState>,
    history: Vec<Event>,
    faults: Faults,
    faults_used: u32,
    now: i64,
    timers: BTreeMap<&'static str, Timer>,
    queues: BTreeMap<&'static str, Queue>,
    next_msg: u64,
    /// Committed effects per (tool, key): the provider's ledger.
    ledger: BTreeMap<(&'static str, i64), i64>,
    /// Idempotency keys each provider has committed under.
    idempotent: BTreeSet<(&'static str, i64)>,
}

#[derive(Debug, Clone)]
pub struct Execution {
    /// Actor chosen at each scheduling point (`TIMER` for a timer expiry).
    pub schedule: Vec<usize>,
    /// The moves, in order (faults, picks and expiries included).
    pub moves: Vec<Move>,
    pub history: Vec<Event>,
    pub initial: BTreeMap<&'static str, i64>,
    pub final_state: BTreeMap<&'static str, i64>,
    pub actor_count: usize,
    /// Actors with instructions left that can never move again (waiting on
    /// an empty queue, or on an unrecorded choice).
    pub blocked: Vec<usize>,
}

impl World {
    fn new(m: &Model, faults: &Faults) -> World {
        let actors = m.actors.iter().map(|p| ActorState::new(p.clone())).collect();
        let mut w = World {
            committed: m.initial.clone(),
            actors,
            history: Vec::new(),
            faults: faults.clone(),
            faults_used: 0,
            now: 0,
            timers: BTreeMap::new(),
            queues: BTreeMap::new(),
            next_msg: 0,
            ledger: BTreeMap::new(),
            idempotent: BTreeSet::new(),
        };
        for a in 0..w.actors.len() {
            w.run_local(a);
        }
        w
    }

    /// Execute local instructions until the next scheduling point or the end.
    fn run_local(&mut self, a: usize) {
        loop {
            let st = &self.actors[a];
            let Some(ins) = st.program.get(st.pc).cloned() else { return };
            if !ins.is_local() {
                return;
            }
            match ins {
                Instr::JumpIfNot { cond, target } => {
                    let st = &mut self.actors[a];
                    st.pc = if cond.eval(&st.locals) == 0 { target } else { st.pc + 1 };
                }
                Instr::Spawn { program } => {
                    self.actors[a].pc += 1;
                    let child = self.actors.len();
                    self.actors.push(ActorState::new(program));
                    self.history.push(Event { actor: a, kind: EventKind::Spawned { child } });
                    self.run_local(child);
                }
                _ => unreachable!(),
            }
        }
    }

    fn next(&self, a: usize) -> Option<&Instr> {
        let st = &self.actors[a];
        st.program.get(st.pc)
    }

    /// Whether actor `a`'s next scheduling point can execute now.
    fn ready(&self, a: usize) -> bool {
        match self.next(a) {
            None => false,
            Some(Instr::Recv { queue, .. }) => self.queues.get(queue).is_some_and(|q| !q.ready.is_empty()),
            Some(Instr::Choose { options, .. }) => !options.is_empty(),
            Some(_) => true,
        }
    }

    fn enabled(&self) -> Vec<usize> {
        (0..self.actors.len()).filter(|&a| self.ready(a)).collect()
    }

    fn may_fault(&self, a: usize) -> bool {
        self.actors[a].faults < self.faults.per_actor && self.faults.total.is_none_or(|t| self.faults_used < t)
    }

    /// Timers that may expire now: armed, with the earliest deadline.
    fn due(&self) -> Vec<&'static str> {
        let armed = self.timers.iter().filter(|(_, t)| t.state == TimerState::Armed);
        let Some(min) = armed.clone().map(|(_, t)| t.deadline).min() else { return vec![] };
        armed.filter(|(_, t)| t.deadline == min).map(|(n, _)| *n).collect()
    }

    fn moves(&self) -> Vec<Move> {
        let mut out = vec![];
        for a in self.enabled() {
            let ins = self.next(a).expect("enabled");
            match ins {
                Instr::Choose { options, .. } => out.extend((0..options.len()).map(|i| Move::Pick(a, i))),
                _ => out.push(Move::Step(a)),
            }
            if !self.may_fault(a) {
                continue;
            }
            let f = &self.faults;
            match ins {
                Instr::Call { keys, .. } => {
                    if f.lost_request {
                        out.push(Move::Fault(a, Injected::LostRequest));
                    }
                    if f.lost_reply {
                        out.push(Move::Fault(a, Injected::LostReply));
                    }
                    if f.partial {
                        out.extend((1..keys.len()).map(|n| Move::Fault(a, Injected::Partial(n as u8))));
                    }
                    if f.duplicate {
                        out.push(Move::Fault(a, Injected::Duplicate));
                    }
                }
                Instr::Ack { queue } if f.ack_loss && self.actors[a].held.iter().any(|(q, _)| q == queue) => {
                    out.push(Move::Fault(a, Injected::AckLost));
                }
                _ => {}
            }
            if f.crash {
                out.push(Move::Fault(a, Injected::Crash));
            }
        }
        out.extend(self.due().into_iter().map(Move::Fire));
        out
    }

    fn apply(&mut self, m: Move) {
        match m {
            Move::Step(a) => self.step(a, None, None),
            Move::Pick(a, i) => self.step(a, Some(i), None),
            Move::Fault(a, f) => {
                self.actors[a].faults += 1;
                self.faults_used += 1;
                if f == Injected::Crash {
                    self.crash(a);
                } else {
                    self.step(a, None, Some(f));
                }
            }
            Move::Fire(t) => self.fire(t),
        }
    }

    fn fire(&mut self, name: &'static str) {
        let t = self.timers.get_mut(name).expect("a due timer");
        assert_eq!(t.state, TimerState::Armed, "timer {name} is not armed");
        t.state = TimerState::Fired;
        let (var, value, deadline) = (t.var, t.value, t.deadline);
        self.now = deadline;
        self.committed.insert(var, value);
        self.history.push(Event { actor: TIMER, kind: EventKind::TimerFired { timer: name } });
        self.history.push(Event { actor: TIMER, kind: EventKind::CommittedWrite { var, value } });
    }

    fn requeue(&mut self, a: usize, queue: &'static str, msg: u64) {
        self.queues.entry(queue).or_default().ready.push_front(msg);
        self.history.push(Event { actor: a, kind: EventKind::Requeued { queue, msg } });
    }

    fn crash(&mut self, a: usize) {
        self.history.push(Event { actor: a, kind: EventKind::Crashed });
        let held = std::mem::take(&mut self.actors[a].held);
        // Oldest first at the front of the ready queue.
        for (queue, msg) in held.into_iter().rev() {
            self.requeue(a, queue, msg);
        }
        let st = &mut self.actors[a];
        st.txn = None;
        st.locals.clear();
        st.pc = 0;
        self.run_local(a);
    }

    fn commit_effect(&mut self, a: usize, tool: &'static str, key: i64, idem: bool) -> bool {
        if idem && self.idempotent.contains(&(tool, key)) {
            self.history.push(Event { actor: a, kind: EventKind::Deduplicated { name: tool, key } });
            return false;
        }
        if idem {
            self.idempotent.insert((tool, key));
        }
        *self.ledger.entry((tool, key)).or_default() += 1;
        self.history.push(Event { actor: a, kind: EventKind::Effect { name: tool, key } });
        true
    }

    /// One delivery of a call to its provider: the reply code and the number of effects committed.
    fn deliver(
        &mut self,
        a: usize,
        tool: &'static str,
        keys: &[i64],
        idem: bool,
        fence: Option<(&'static str, i64)>,
    ) -> (i64, usize) {
        if let Some((var, want)) = fence
            && self.committed.get(var).copied().unwrap_or(0) != want
        {
            self.history.push(Event { actor: a, kind: EventKind::Rejected { name: tool } });
            return (REPLY_REJECTED, 0);
        }
        let committed = keys.iter().filter(|&&k| self.commit_effect(a, tool, k, idem)).count();
        (REPLY_OK, committed)
    }

    fn step(&mut self, a: usize, pick: Option<usize>, fault: Option<Injected>) {
        let ins = self.actors[a].program[self.actors[a].pc].clone();
        self.actors[a].pc += 1;
        let ev = |kind| Event { actor: a, kind };
        match ins {
            Instr::Read { var, into } => {
                let st = &self.actors[a];
                let v =
                    st.txn.as_ref().and_then(|t| t.get(var)).or_else(|| self.committed.get(var)).copied().unwrap_or(0);
                self.actors[a].locals.insert(into, v);
                self.history.push(ev(EventKind::Read { var, value: v }));
            }
            Instr::Write { var, value } => {
                let v = value.eval(&self.actors[a].locals);
                if let Some(t) = self.actors[a].txn.as_mut() {
                    t.insert(var, v);
                    self.history.push(ev(EventKind::BufferedWrite { var, value: v }));
                } else {
                    self.committed.insert(var, v);
                    self.history.push(ev(EventKind::CommittedWrite { var, value: v }));
                }
            }
            Instr::Begin => {
                assert!(self.actors[a].txn.is_none(), "nested transaction");
                self.actors[a].txn = Some(BTreeMap::new());
            }
            Instr::Commit => {
                let t = self.actors[a].txn.take().expect("commit without begin");
                for (var, value) in t {
                    self.committed.insert(var, value);
                    self.history.push(ev(EventKind::CommittedWrite { var, value }));
                }
                self.history.push(ev(EventKind::Commit));
            }
            Instr::Abort => {
                self.actors[a].txn.take().expect("abort without begin");
                self.history.push(ev(EventKind::Abort));
            }
            Instr::Effect { name, key } => {
                let k = key.eval(&self.actors[a].locals);
                self.history.push(ev(EventKind::Effect { name, key: k }));
            }
            Instr::Call { tool, keys, idem, fence, into } => {
                let locals = &self.actors[a].locals;
                let keys: Vec<i64> = keys.iter().map(|k| k.eval(locals)).collect();
                let fence = fence.map(|(var, e)| (var, e.eval(locals)));
                let reply = match fault {
                    None => self.deliver(a, tool, &keys, idem, fence).0,
                    Some(Injected::LostRequest) => {
                        self.history.push(ev(EventKind::TimedOut { name: tool, committed: 0 }));
                        REPLY_TIMEOUT
                    }
                    Some(Injected::LostReply) => {
                        let (_, n) = self.deliver(a, tool, &keys, idem, fence);
                        self.history.push(ev(EventKind::TimedOut { name: tool, committed: n }));
                        REPLY_TIMEOUT
                    }
                    Some(Injected::Partial(n)) => {
                        let (_, c) = self.deliver(a, tool, &keys[..n as usize], idem, fence);
                        self.history.push(ev(EventKind::TimedOut { name: tool, committed: c }));
                        REPLY_TIMEOUT
                    }
                    Some(Injected::Duplicate) => {
                        self.deliver(a, tool, &keys, idem, fence);
                        self.deliver(a, tool, &keys, idem, fence).0
                    }
                    Some(f) => unreachable!("{f:?} is not a call fault"),
                };
                self.actors[a].locals.insert(into, reply);
            }
            Instr::Lookup { tool, key, into } => {
                let k = key.eval(&self.actors[a].locals);
                let count = self.ledger.get(&(tool, k)).copied().unwrap_or(0);
                self.actors[a].locals.insert(into, count);
                self.history.push(ev(EventKind::Looked { name: tool, key: k, count }));
            }
            Instr::Cas { var, expect, new, into } => {
                let locals = &self.actors[a].locals;
                let (want, value) = (expect.eval(locals), new.eval(locals));
                let ok = self.committed.get(var).copied().unwrap_or(0) == want;
                self.history.push(ev(EventKind::Swapped { var, ok }));
                if ok {
                    self.committed.insert(var, value);
                    self.history.push(ev(EventKind::CommittedWrite { var, value }));
                }
                self.actors[a].locals.insert(into, ok as i64);
            }
            Instr::Send { queue, value } => {
                let v = value.eval(&self.actors[a].locals);
                let msg = self.next_msg;
                self.next_msg += 1;
                let q = self.queues.entry(queue).or_default();
                q.ready.push_back(msg);
                q.values.insert(msg, v);
                self.history.push(ev(EventKind::Sent { queue, msg, value: v }));
            }
            Instr::Recv { queue, into } => {
                let q = self.queues.get_mut(queue).expect("a ready queue");
                let msg = q.ready.pop_front().expect("a ready message");
                let n = q.deliveries.entry(msg).or_default();
                *n += 1;
                let (redelivered, value) = (*n > 1, q.values[&msg]);
                self.actors[a].held.push((queue, msg));
                self.actors[a].locals.insert(into, value);
                self.history.push(ev(EventKind::Delivered { queue, msg, redelivered }));
            }
            Instr::Ack { queue } => {
                let held = &mut self.actors[a].held;
                if let Some(i) = held.iter().position(|(q, _)| *q == queue) {
                    let (_, msg) = held.remove(i);
                    if fault == Some(Injected::AckLost) {
                        self.history.push(ev(EventKind::AckLost { queue, msg }));
                        self.requeue(a, queue, msg);
                    } else {
                        self.history.push(ev(EventKind::Acked { queue, msg }));
                    }
                }
            }
            Instr::Arm { timer, after, var, value } => {
                let deadline = self.now + after;
                let armed = self.timers.get(timer).map_or(0, |t| t.armed) + 1;
                self.timers.insert(timer, Timer { deadline, var, value, state: TimerState::Armed, armed });
                self.history.push(ev(EventKind::TimerArmed { timer, deadline }));
            }
            Instr::Cancel { timer, into } => {
                let ok = match self.timers.get_mut(timer) {
                    Some(t) if t.state == TimerState::Armed => {
                        t.state = TimerState::Cancelled;
                        true
                    }
                    _ => false,
                };
                self.actors[a].locals.insert(into, ok as i64);
                self.history.push(ev(EventKind::TimerCancelled { timer, ok }));
            }
            Instr::Choose { slot, options, into } => {
                let value = options[pick.expect("a choice needs a pick")];
                self.actors[a].locals.insert(into, value);
                self.history.push(ev(EventKind::Chose { slot, value }));
            }
            Instr::JumpIfNot { .. } | Instr::Spawn { .. } => unreachable!(),
        }
        self.run_local(a);
    }

    fn execution(&self, initial: &BTreeMap<&'static str, i64>, moves: &[Move]) -> Execution {
        Execution {
            schedule: moves.iter().map(|m| m.actor().unwrap_or(TIMER)).collect(),
            moves: moves.to_vec(),
            history: self.history.clone(),
            initial: initial.clone(),
            final_state: self.committed.clone(),
            actor_count: self.actors.len(),
            blocked: (0..self.actors.len()).filter(|&a| self.next(a).is_some() && !self.ready(a)).collect(),
        }
    }
}

/// One execution driven step by step with the same semantics `explore`
/// enumerates: a search engine under test (through an adapter) chooses the
/// move at each scheduling point, and `explore` stays the independent
/// enumeration it is compared with.
pub struct Run {
    world: World,
    initial: BTreeMap<&'static str, i64>,
    moves: Vec<Move>,
}

impl Run {
    pub fn new(m: &Model) -> Run {
        Run::with_faults(m, &Faults::none())
    }

    pub fn with_faults(m: &Model, faults: &Faults) -> Run {
        Run { world: World::new(m, faults), initial: m.initial.clone(), moves: Vec::new() }
    }

    /// Actors whose next scheduling point can execute now, in index order.
    pub fn enabled(&self) -> Vec<usize> {
        self.world.enabled()
    }

    /// Every move possible now: per enabled actor its step (or one pick per
    /// option), then its faults while its budget allows; then due timers.
    pub fn moves(&self) -> Vec<Move> {
        self.world.moves()
    }

    /// The instruction actor `a` executes when next scheduled (never a local one).
    pub fn next(&self, a: usize) -> Option<&Instr> {
        self.world.actors.get(a)?;
        self.world.next(a)
    }

    pub fn locals(&self, a: usize) -> &BTreeMap<&'static str, i64> {
        &self.world.actors[a].locals
    }

    /// Writes buffered by `a`'s open transaction, if one is open.
    pub fn buffered(&self, a: usize) -> Option<&BTreeMap<&'static str, i64>> {
        self.world.actors[a].txn.as_ref()
    }

    /// Messages `a` holds unacknowledged, oldest first.
    pub fn held(&self, a: usize) -> &[(&'static str, u64)] {
        &self.world.actors[a].held
    }

    pub fn timers(&self) -> &BTreeMap<&'static str, Timer> {
        &self.world.timers
    }

    /// Virtual time: the deadline of the latest expiry.
    pub fn now(&self) -> i64 {
        self.world.now
    }

    /// Whether faults count against a budget shared by every actor.
    pub fn shared_fault_budget(&self) -> bool {
        self.world.faults.total.is_some()
    }

    /// Execute actor `a`'s next scheduling point (then its local instructions).
    pub fn step(&mut self, a: usize) {
        self.apply(Move::Step(a));
    }

    /// Execute one of `moves()`.
    pub fn apply(&mut self, m: Move) {
        assert!(self.world.moves().contains(&m), "{m:?} is not possible now");
        self.moves.push(m);
        self.world.apply(m);
    }

    pub fn history(&self) -> &[Event] {
        &self.world.history
    }

    pub fn committed(&self) -> &BTreeMap<&'static str, i64> {
        &self.world.committed
    }

    pub fn actor_count(&self) -> usize {
        self.world.actors.len()
    }

    pub fn execution(&self) -> Execution {
        self.world.execution(&self.initial, &self.moves)
    }
}

#[derive(Debug)]
pub struct Exploration {
    pub executions: Vec<Execution>,
    /// True if the bound stopped enumeration before it was exhaustive.
    pub truncated: bool,
}

/// Enumerate every complete execution (all interleavings of scheduling
/// points), up to `max_executions`.
pub fn explore(m: &Model, max_executions: usize) -> Exploration {
    explore_with(m, &Faults::none(), max_executions)
}

/// Enumerate every complete execution under a fault budget: every
/// interleaving of steps, picks, injected faults and timer expiries.
pub fn explore_with(m: &Model, faults: &Faults, max_executions: usize) -> Exploration {
    let mut out = Vec::new();
    let mut truncated = false;
    let mut stack: Vec<Vec<Move>> = vec![Vec::new()];
    while let Some(prefix) = stack.pop() {
        // Re-execute the prefix from the initial state (no state cloning
        // shortcuts: the reference must stay obviously correct).
        let mut w = World::new(m, faults);
        for &mv in &prefix {
            w.apply(mv);
        }
        let moves = w.moves();
        if moves.is_empty() {
            if out.len() >= max_executions {
                truncated = true;
                break;
            }
            out.push(w.execution(&m.initial, &prefix));
            continue;
        }
        for &mv in moves.iter().rev() {
            let mut p = prefix.clone();
            p.push(mv);
            stack.push(p);
        }
    }
    Exploration { executions: out, truncated }
}

// ------------------------------------------------------------- checks

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Violated,
    SatisfiedOnObservedExecution,
    Unexercised,
}

#[derive(Debug, Clone)]
pub enum Property {
    /// Committed value of `var` stays within [min, max] after every committed write.
    AlwaysInRange { var: &'static str, min: i64, max: i64 },
    /// At most one `name` effect per key.
    AtMostOnce { name: &'static str },
    /// Conservation: number of `name` effects + final `var` == `total`.
    Conserves { name: &'static str, var: &'static str, total: i64 },
    /// Final committed value of `var` never equals `bad`.
    FinalNot { var: &'static str, bad: i64 },
    /// Every `then` effect is preceded by a `first` effect with the same key
    /// (e.g. refund only after charge). Order-sensitive: it distinguishes
    /// two orders of effects that touch different resources.
    Precedes { first: &'static str, then: &'static str },
    /// No key has both an `a` and a `b` effect (e.g. an order is never both
    /// refunded and shipped).
    Exclusive { a: &'static str, b: &'static str },
    /// Every `effect` happens while committed `var` equals `value` (e.g. a
    /// refund only while its approval is still valid). Order-sensitive.
    EffectRequires { effect: &'static str, var: &'static str, value: i64 },
    /// Every `effect` with key k happens while committed `var` equals k:
    /// work keyed by the lease token (or approval) it acts under. A stale
    /// holder acting after its lease moved on violates it. Order-sensitive.
    HeldBy { effect: &'static str, var: &'static str },
}

fn effects<'a>(e: &'a Execution, name: &'a str) -> impl Iterator<Item = i64> + 'a {
    e.history.iter().filter_map(move |ev| match ev.kind {
        EventKind::Effect { name: n, key } if n == name => Some(key),
        _ => None,
    })
}

/// Per-execution verdict. A property with no triggering evidence in this
/// execution is unexercised, never satisfied.
pub fn check(p: &Property, e: &Execution) -> Verdict {
    match p {
        Property::AlwaysInRange { var, min, max } => {
            let writes: Vec<i64> = e
                .history
                .iter()
                .filter_map(|ev| match ev.kind {
                    EventKind::CommittedWrite { var: v, value } if v == *var => Some(value),
                    _ => None,
                })
                .collect();
            if writes.is_empty() {
                Verdict::Unexercised
            } else if writes.iter().any(|v| v < min || v > max) {
                Verdict::Violated
            } else {
                Verdict::SatisfiedOnObservedExecution
            }
        }
        Property::AtMostOnce { name } => {
            let mut counts: BTreeMap<i64, usize> = BTreeMap::new();
            for key in effects(e, name) {
                *counts.entry(key).or_default() += 1;
            }
            if counts.is_empty() {
                Verdict::Unexercised
            } else if counts.values().any(|&c| c > 1) {
                Verdict::Violated
            } else {
                Verdict::SatisfiedOnObservedExecution
            }
        }
        Property::Conserves { name, var, total } => {
            let n = effects(e, name).count() as i64;
            let fin = *e.final_state.get(var).unwrap_or(&0);
            if n + fin == *total { Verdict::SatisfiedOnObservedExecution } else { Verdict::Violated }
        }
        Property::FinalNot { var, bad } => {
            if e.final_state.get(var) == Some(bad) {
                Verdict::Violated
            } else {
                Verdict::SatisfiedOnObservedExecution
            }
        }
        Property::Precedes { first, then } => {
            let mut seen = std::collections::BTreeSet::new();
            let mut exercised = false;
            for ev in &e.history {
                if let EventKind::Effect { name, key } = ev.kind {
                    if name == *first {
                        seen.insert(key);
                    }
                    if name == *then {
                        exercised = true;
                        if !seen.contains(&key) {
                            return Verdict::Violated;
                        }
                    }
                }
            }
            if exercised { Verdict::SatisfiedOnObservedExecution } else { Verdict::Unexercised }
        }
        Property::Exclusive { a, b } => {
            let xs: BTreeSet<i64> = effects(e, a).collect();
            let ys: BTreeSet<i64> = effects(e, b).collect();
            if xs.is_empty() && ys.is_empty() {
                Verdict::Unexercised
            } else if xs.intersection(&ys).next().is_some() {
                Verdict::Violated
            } else {
                Verdict::SatisfiedOnObservedExecution
            }
        }
        Property::EffectRequires { effect, var, value } => {
            let mut state = e.initial.get(var).copied().unwrap_or(0);
            let mut exercised = false;
            for ev in &e.history {
                match ev.kind {
                    EventKind::CommittedWrite { var: v, value: x } if v == *var => state = x,
                    EventKind::Effect { name, .. } if name == *effect => {
                        exercised = true;
                        if state != *value {
                            return Verdict::Violated;
                        }
                    }
                    _ => {}
                }
            }
            if exercised { Verdict::SatisfiedOnObservedExecution } else { Verdict::Unexercised }
        }
        Property::HeldBy { effect, var } => {
            let mut state = e.initial.get(var).copied().unwrap_or(0);
            let mut exercised = false;
            for ev in &e.history {
                match ev.kind {
                    EventKind::CommittedWrite { var: v, value } if v == *var => state = value,
                    EventKind::Effect { name, key } if name == *effect => {
                        exercised = true;
                        if state != key {
                            return Verdict::Violated;
                        }
                    }
                    _ => {}
                }
            }
            if exercised { Verdict::SatisfiedOnObservedExecution } else { Verdict::Unexercised }
        }
    }
}

/// Aggregate over an exploration: counts of each verdict.
pub fn summarize(p: &Property, x: &Exploration) -> BTreeMap<&'static str, usize> {
    let mut m = BTreeMap::new();
    for e in &x.executions {
        let k = match check(p, e) {
            Verdict::Violated => "violated",
            Verdict::SatisfiedOnObservedExecution => "satisfied",
            Verdict::Unexercised => "unexercised",
        };
        *m.entry(k).or_default() += 1;
    }
    m
}
