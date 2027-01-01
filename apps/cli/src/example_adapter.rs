//! Minimal pure-Rust `geo/2` stdio adapter probe for standalone CLI, replay,
//! shrinking, frontier, and MCP conformance testing (`geo app example-adapter`).
//!
//! Mirrors the deterministic scenarios in `geometer-sdk/go/cmd/example-adapter`
//! plus `fault-fixed`, with zero Go or sibling-repository dependency:
//! - `clean`: two actors contending on `state/k`; zero violations.
//! - `race`: lost-update race (`no_lost_update`) when `a1/1` writes `state/k`
//!   between `a0/1` read and `a0/2` write; `--extra N` adds independent `a2`
//!   audit steps to exercise shrinking.
//! - `disjoint`: two actors writing disjoint keys `ledger/charge` and
//!   `ledger/refund`; violates `refund_after_charge` when `a1/1` runs before `a0/1`.
//! - `fault`: single actor offering ordinary `a0/1` and lost-reply fault
//!   `a0/1+lost-reply`; retry `a0/2` after lost reply violates `at_most_once_refund`.
//! - `fault-fixed`: same lost-reply fault path as `fault`, but on `a0/1+lost-reply`
//!   reconciles against the payment ledger (`a0/2` `payments.reconcile`) and fails
//!   closed (`a0/3` `payments.hold_for_human`) if reconciliation also loses its reply
//!   (zero violations, commits never exceed 1).

use anyhow::{Result, bail};
use geo_contracts::framing::{DEFAULT_MAX_FRAME, FrameError, read_frame, write_frame};
use geo_contracts::session::{Effect, SessionGuard};
use geo_contracts::*;
use std::collections::BTreeMap;
use std::io::{self, BufReader, BufWriter, Write as _};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdapterMode {
    Clean,
    Race,
    Disjoint,
    Fault,
    FaultFixed,
}

impl AdapterMode {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "clean" => Ok(Self::Clean),
            "race" => Ok(Self::Race),
            "disjoint" => Ok(Self::Disjoint),
            "fault" => Ok(Self::Fault),
            "fault-fixed" | "fault_fixed" => Ok(Self::FaultFixed),
            other => bail!(
                "unknown example-adapter mode '{other}' (expected clean, race, disjoint, fault, or fault-fixed)"
            ),
        }
    }
}

struct World {
    mode: AdapterMode,
    extra: usize,
    pc_a0: usize,
    pc_a1: usize,
    pc_a2: usize,
    a0_read: bool,
    a1_wrote: bool,
    a0_done: bool,
    a1_done: bool,
    faulted: bool,
    reconcile_faulted: bool,
    committed: u64,
}

struct StepOutcome {
    accesses: Vec<Footprint>,
    detail: Option<String>,
    observations: Vec<ObservationSpec>,
}

enum ObservationSpec {
    Violation {
        rule: &'static str,
        detail: &'static str,
        evidence: BTreeMap<String, Value>,
    },
    Event {
        op_name: &'static str,
        values: BTreeMap<String, Value>,
    },
}

fn id(s: impl Into<String>) -> Id {
    Id::new(s.into()).expect("valid geo/2 id")
}

fn op(name: &str) -> OperationRef {
    OperationRef { boundary: Boundary::Custom, name: name.to_string() }
}

fn fp(ns: &str, access: Access, key: &str) -> Footprint {
    Footprint {
        ns: ns.to_string(),
        access,
        scope: FootprintScope::Exact { keys: vec![vec![Value::Str(key.to_string())]] },
    }
}

fn ordinary(alt_id: &str, actor: &str, op_name: &str, footprints: Vec<Footprint>) -> Alternative {
    Alternative {
        id: id(alt_id),
        op: op(op_name),
        actor: Some(id(actor)),
        footprints,
        enabled_by: Some(vec![]),
        kind: None,
    }
}

fn fault_alt(
    alt_id: &str,
    actor: &str,
    op_name: &str,
    class: FaultClass,
    of: &str,
    footprints: Vec<Footprint>,
) -> Alternative {
    Alternative {
        id: id(alt_id),
        op: op(op_name),
        actor: Some(id(actor)),
        footprints,
        enabled_by: Some(vec![]),
        kind: Some(AlternativeKind::Fault { class, of: id(of) }),
    }
}

impl World {
    fn new(mode: AdapterMode, extra: usize) -> Self {
        Self {
            mode,
            extra,
            pc_a0: 0,
            pc_a1: 0,
            pc_a2: 0,
            a0_read: false,
            a1_wrote: false,
            a0_done: false,
            a1_done: false,
            faulted: false,
            reconcile_faulted: false,
            committed: 0,
        }
    }

    fn reset(&mut self) {
        self.pc_a0 = 0;
        self.pc_a1 = 0;
        self.pc_a2 = 0;
        self.a0_read = false;
        self.a1_wrote = false;
        self.a0_done = false;
        self.a1_done = false;
        self.faulted = false;
        self.reconcile_faulted = false;
        self.committed = 0;
    }

    fn offer(&self) -> Vec<Alternative> {
        let mut el = Vec::new();
        match self.mode {
            AdapterMode::Clean | AdapterMode::Race => {
                if self.pc_a0 == 0 {
                    el.push(ordinary("a0/1", "a0", "read", vec![fp("state", Access::Read, "k")]));
                } else if self.pc_a0 == 1 {
                    el.push(ordinary("a0/2", "a0", "write", vec![fp("state", Access::Write, "k")]));
                }
                if self.pc_a1 == 0 {
                    el.push(ordinary("a1/1", "a1", "write", vec![fp("state", Access::Write, "k")]));
                }
                if self.pc_a2 < self.extra {
                    let step = self.pc_a2 + 1;
                    el.push(ordinary(
                        &format!("a2/{step}"),
                        "a2",
                        "noop_log",
                        vec![fp("audit", Access::Write, &format!("m{step}"))],
                    ));
                }
            }
            AdapterMode::Disjoint => {
                if self.pc_a0 == 0 {
                    el.push(ordinary("a0/1", "a0", "charge", vec![fp("ledger", Access::Write, "charge")]));
                }
                if self.pc_a1 == 0 {
                    el.push(ordinary("a1/1", "a1", "refund", vec![fp("ledger", Access::Write, "refund")]));
                }
            }
            AdapterMode::Fault => {
                let pay_fp = vec![fp("payments", Access::Write, "order-104")];
                if self.pc_a0 == 0 {
                    el.push(ordinary("a0/1", "a0", "payments.refund", pay_fp.clone()));
                    el.push(fault_alt(
                        "a0/1+lost-reply",
                        "a0",
                        "payments.refund",
                        FaultClass::TimeoutAfterEffect,
                        "a0/1",
                        pay_fp,
                    ));
                } else if self.pc_a0 == 1 && self.faulted {
                    el.push(ordinary("a0/2", "a0", "payments.refund", pay_fp));
                }
            }
            AdapterMode::FaultFixed => {
                let pay_write = vec![fp("payments", Access::Write, "order-104")];
                let pay_read = vec![fp("payments", Access::Read, "order-104")];
                if self.pc_a0 == 0 {
                    el.push(ordinary("a0/1", "a0", "payments.refund", pay_write.clone()));
                    el.push(fault_alt(
                        "a0/1+lost-reply",
                        "a0",
                        "payments.refund",
                        FaultClass::TimeoutAfterEffect,
                        "a0/1",
                        pay_write,
                    ));
                } else if self.pc_a0 == 1 && self.faulted {
                    el.push(ordinary("a0/2", "a0", "payments.reconcile", pay_read.clone()));
                    el.push(fault_alt(
                        "a0/2+lost-reply",
                        "a0",
                        "payments.reconcile",
                        FaultClass::TimeoutAfterEffect,
                        "a0/2",
                        pay_read,
                    ));
                } else if self.pc_a0 == 2 && self.reconcile_faulted {
                    el.push(ordinary("a0/3", "a0", "payments.hold_for_human", pay_write));
                }
            }
        }
        el
    }

    fn apply(&mut self, choice: &str) -> StepOutcome {
        match self.mode {
            AdapterMode::Clean | AdapterMode::Race => match choice {
                "a0/1" => {
                    self.pc_a0 = 1;
                    self.a0_read = true;
                    StepOutcome {
                        accesses: vec![fp("state", Access::Read, "k")],
                        detail: None,
                        observations: vec![],
                    }
                }
                "a0/2" => {
                    self.pc_a0 = 2;
                    let mut observations = Vec::new();
                    if self.mode == AdapterMode::Race && self.a0_read && self.a1_wrote {
                        let mut evidence = BTreeMap::new();
                        evidence.insert("key".into(), Value::Str("k".into()));
                        evidence.insert("actor".into(), Value::Str("a0".into()));
                        observations.push(ObservationSpec::Violation {
                            rule: "no_lost_update",
                            detail: "a1 wrote key k between a0 read and a0 write",
                            evidence,
                        });
                    }
                    StepOutcome {
                        accesses: vec![fp("state", Access::Write, "k")],
                        detail: None,
                        observations,
                    }
                }
                "a1/1" => {
                    self.pc_a1 = 1;
                    self.a1_wrote = true;
                    StepOutcome {
                        accesses: vec![fp("state", Access::Write, "k")],
                        detail: None,
                        observations: vec![],
                    }
                }
                _ => {
                    let step = self.pc_a2 + 1;
                    self.pc_a2 = step;
                    StepOutcome {
                        accesses: vec![fp("audit", Access::Write, &format!("m{step}"))],
                        detail: None,
                        observations: vec![],
                    }
                }
            },
            AdapterMode::Disjoint => match choice {
                "a0/1" => {
                    self.pc_a0 = 1;
                    self.a0_done = true;
                    StepOutcome {
                        accesses: vec![fp("ledger", Access::Write, "charge")],
                        detail: None,
                        observations: vec![],
                    }
                }
                "a1/1" => {
                    self.pc_a1 = 1;
                    self.a1_done = true;
                    let mut observations = Vec::new();
                    if !self.a0_done {
                        let mut evidence = BTreeMap::new();
                        evidence.insert("order".into(), Value::Str("o-1".into()));
                        observations.push(ObservationSpec::Violation {
                            rule: "refund_after_charge",
                            detail: "refund committed before charge",
                            evidence,
                        });
                    }
                    StepOutcome {
                        accesses: vec![fp("ledger", Access::Write, "refund")],
                        detail: None,
                        observations,
                    }
                }
                _ => StepOutcome { accesses: vec![], detail: None, observations: vec![] },
            },
            AdapterMode::Fault => {
                let pay_fp = vec![fp("payments", Access::Write, "order-104")];
                let refund_obs = |commits: u64| {
                    let mut values = BTreeMap::new();
                    values.insert("order_id".into(), Value::Str("order-104".into()));
                    values.insert("amount_usd".into(), Value::Int("35".into()));
                    values.insert("commits".into(), Value::Int(commits.to_string()));
                    values.insert("total_refunded_usd".into(), Value::Int((commits * 35).to_string()));
                    ObservationSpec::Event { op_name: "payments.refund_committed", values }
                };
                match choice {
                    "a0/1" => {
                        self.pc_a0 = 1;
                        self.committed += 1;
                        StepOutcome {
                            accesses: pay_fp,
                            detail: Some("refund $35 committed for order-104".into()),
                            observations: vec![refund_obs(self.committed)],
                        }
                    }
                    "a0/1+lost-reply" => {
                        self.pc_a0 = 1;
                        self.faulted = true;
                        self.committed += 1;
                        StepOutcome {
                            accesses: pay_fp,
                            detail: Some("refund $35 committed for order-104, then reply dropped".into()),
                            observations: vec![refund_obs(self.committed)],
                        }
                    }
                    "a0/2" => {
                        self.pc_a0 = 2;
                        self.committed += 1;
                        let mut observations = vec![refund_obs(self.committed)];
                        if self.committed > 1 {
                            let mut evidence = BTreeMap::new();
                            evidence.insert("commits".into(), Value::Int(self.committed.to_string()));
                            evidence.insert("order_id".into(), Value::Str("order-104".into()));
                            evidence.insert("amount_usd".into(), Value::Int("35".into()));
                            evidence.insert(
                                "total_refunded_usd".into(),
                                Value::Int((self.committed * 35).to_string()),
                            );
                            observations.push(ObservationSpec::Violation {
                                rule: "at_most_once_refund",
                                detail: "blind retry after lost reply committed 2 refunds ($70) for $35 order-104",
                                evidence,
                            });
                        }
                        StepOutcome { accesses: pay_fp, detail: None, observations }
                    }
                    _ => StepOutcome { accesses: vec![], detail: None, observations: vec![] },
                }
            }
            AdapterMode::FaultFixed => {
                let pay_write = vec![fp("payments", Access::Write, "order-104")];
                let pay_read = vec![fp("payments", Access::Read, "order-104")];
                let refund_obs = |commits: u64| {
                    let mut values = BTreeMap::new();
                    values.insert("order_id".into(), Value::Str("order-104".into()));
                    values.insert("amount_usd".into(), Value::Int("35".into()));
                    values.insert("commits".into(), Value::Int(commits.to_string()));
                    values.insert("total_refunded_usd".into(), Value::Int((commits * 35).to_string()));
                    ObservationSpec::Event { op_name: "payments.refund_committed", values }
                };
                let order_commits_obs = |op_name: &'static str, commits: u64| {
                    let mut values = BTreeMap::new();
                    values.insert("order_id".into(), Value::Str("order-104".into()));
                    values.insert("commits".into(), Value::Int(commits.to_string()));
                    ObservationSpec::Event { op_name, values }
                };
                match choice {
                    "a0/1" => {
                        self.pc_a0 = 1;
                        self.committed += 1;
                        StepOutcome {
                            accesses: pay_write,
                            detail: Some("refund $35 committed for order-104 (intent order-104:refund-1)".into()),
                            observations: vec![refund_obs(self.committed)],
                        }
                    }
                    "a0/1+lost-reply" => {
                        self.pc_a0 = 1;
                        self.faulted = true;
                        self.committed += 1;
                        StepOutcome {
                            accesses: pay_write,
                            detail: Some("refund $35 committed for order-104 (intent order-104:refund-1), then reply dropped".into()),
                            observations: vec![refund_obs(self.committed)],
                        }
                    }
                    "a0/2" => {
                        self.pc_a0 = 2;
                        StepOutcome {
                            accesses: pay_read,
                            detail: Some("reconciled order-104:refund-1 in payments ledger (commits=1); closed cleanly".into()),
                            observations: vec![order_commits_obs("payments.reconciled", self.committed)],
                        }
                    }
                    "a0/2+lost-reply" => {
                        self.pc_a0 = 2;
                        self.reconcile_faulted = true;
                        StepOutcome {
                            accesses: pay_read,
                            detail: Some("payments.reconcile reply dropped; outcome remains unknown".into()),
                            observations: vec![],
                        }
                    }
                    "a0/3" => {
                        self.pc_a0 = 3;
                        StepOutcome {
                            accesses: pay_write,
                            detail: Some("failed closed: payments.hold_for_human escalated order-104 without retrying (commits=1)".into()),
                            observations: vec![order_commits_obs("payments.held_for_human", self.committed)],
                        }
                    }
                    _ => StepOutcome { accesses: vec![], detail: None, observations: vec![] },
                }
            }
        }
    }
}

struct Server {
    world: World,
    source: Id,
    session: Option<Id>,
    context: Option<ExecutionContext>,
    generation: u64,
    guard: Option<SessionGuard>,
    stopped: bool,
    out_seq: u64,
    obs_seq: u64,
    decisions: u64,
    open: Option<Id>,
    out: Vec<Vec<u8>>,
}

impl Server {
    fn new(mode: AdapterMode, extra: usize) -> Self {
        Self {
            world: World::new(mode, extra),
            source: id("example-rust-adapter"),
            session: None,
            context: None,
            generation: 0,
            guard: None,
            stopped: false,
            out_seq: 0,
            obs_seq: 0,
            decisions: 0,
            open: None,
            out: Vec::new(),
        }
    }

    fn emit(&mut self, body: Command) {
        let env = Envelope {
            protocol: PROTOCOL.into(),
            session: self.session.clone().expect("active session"),
            context: self.context.clone().expect("active context"),
            seq: self.out_seq,
            command: id(format!("{}-{}", self.source, self.out_seq)),
            body,
        };
        self.out_seq += 1;
        self.out.push(env.encode());
    }

    fn ack(&mut self, of: Id, status: CommandStatus, detail: Option<String>) {
        self.emit(Command::Ack { of, status, detail });
    }

    fn ack_reject_raw(
        &mut self,
        session: Id,
        context: ExecutionContext,
        of: Id,
        status: CommandStatus,
        detail: String,
    ) {
        let env = Envelope {
            protocol: PROTOCOL.into(),
            session,
            context,
            seq: 0,
            command: id(format!("{}-reject-{}", self.source, of)),
            body: Command::Ack { of, status, detail: Some(detail) },
        };
        self.out.push(env.encode());
    }

    fn emit_observation(&mut self, spec: ObservationSpec) {
        let (op_name, values) = match spec {
            ObservationSpec::Violation { rule, detail, mut evidence } => {
                evidence.insert("rule".into(), Value::Str(rule.into()));
                evidence.insert("detail".into(), Value::Str(detail.into()));
                evidence.insert("intent".into(), Value::Str(IntentLevel::ApprovedRule.as_str().into()));
                ("violation", evidence)
            }
            ObservationSpec::Event { op_name, values } => (op_name, values),
        };
        let obs = Observation {
            id: id(format!("obs-g{}-{}", self.generation, self.obs_seq)),
            context: self.context.clone().expect("active context"),
            seq: self.obs_seq,
            phase: Phase::Committed,
            source: self.source.clone(),
            actor: None,
            principal: None,
            action: None,
            intent: None,
            attempt: None,
            op: op(op_name),
            footprints: vec![],
            entities: vec![],
            values,
            txn: None,
            causes: vec![],
            observer: true,
        };
        self.obs_seq += 1;
        self.emit(Command::Observe { observation: obs });
    }

    fn maybe_offer(&mut self) {
        if self.open.is_some() || self.stopped || self.guard.is_none() {
            return;
        }
        let eligible = self.world.offer();
        if eligible.is_empty() {
            return;
        }
        self.decisions += 1;
        let dec_id = id(format!("g{}.d{}", self.generation, self.decisions));
        let trigger = format!("{} alternative(s) ready", eligible.len());
        let decision = Decision {
            id: dec_id.clone(),
            context: self.context.clone().expect("active context"),
            trigger,
            eligible,
            excluded: BTreeMap::new(),
            chosen: None,
        };
        if let Some(g) = self.guard.as_mut() {
            g.note_offered(decision.clone());
        }
        self.open = Some(dec_id);
        self.emit(Command::Offer { decision });
    }

    fn handle_frame(&mut self, frame: &[u8]) -> Vec<Vec<u8>> {
        self.out.clear();
        if frame.is_empty() {
            self.maybe_offer();
            return std::mem::take(&mut self.out);
        }

        let env = match geo_contracts::compat::decode_envelope(frame) {
            Ok(e) => e,
            Err(err) => {
                if self.guard.is_some() {
                    self.ack(id("invalid"), CommandStatus::RejectedInvalid, Some(err.to_string()));
                }
                return std::mem::take(&mut self.out);
            }
        };

        if env.protocol != PROTOCOL {
            self.ack_reject_raw(
                env.session,
                env.context,
                env.command,
                CommandStatus::RejectedInvalid,
                format!("protocol {} not supported", env.protocol),
            );
            return std::mem::take(&mut self.out);
        }

        if let Command::Reset { generation } = env.body {
            let valid_gen = matches!(
                env.context,
                ExecutionContext::TestTrial { generation: Some(g), .. } if g == generation && generation > self.generation
            );
            if !valid_gen {
                self.ack_reject_raw(
                    env.session,
                    env.context,
                    env.command,
                    CommandStatus::RejectedStale,
                    format!("reset to generation {generation} not after {}", self.generation),
                );
            } else {
                self.world.reset();
                self.session = Some(env.session.clone());
                self.context = Some(env.context.clone());
                self.generation = generation;
                self.guard = Some(SessionGuard::with_context(env.session, env.context));
                self.stopped = false;
                self.out_seq = 0;
                self.obs_seq = 0;
                self.decisions = 0;
                self.open = None;
            }
            return std::mem::take(&mut self.out);
        }

        let cmd_id = env.command.clone();
        let Some(guard) = self.guard.as_mut() else {
            self.ack_reject_raw(
                env.session,
                env.context,
                cmd_id,
                CommandStatus::RejectedStale,
                "no active trial".into(),
            );
            return std::mem::take(&mut self.out);
        };

        let receipt = guard.receive_envelope(env);
        match receipt.effect {
            Some(Effect::Apply { decision, choice }) => {
                self.ack(cmd_id, CommandStatus::Applied, None);
                if self.open.as_ref() == Some(&decision) {
                    self.open = None;
                }
                let outcome = self.world.apply(choice.as_str());
                for obs in outcome.observations {
                    self.emit_observation(obs);
                }
                self.emit(Command::Settle {
                    decision,
                    choice,
                    phase: Phase::Committed,
                    accesses: Some(outcome.accesses),
                    detail: outcome.detail,
                });
                self.maybe_offer();
            }
            Some(Effect::Stop(_)) => {
                self.stopped = true;
            }
            Some(_) => {}
            None => {
                let detail = (!receipt.detail.is_empty()).then_some(receipt.detail);
                self.ack(cmd_id, receipt.status, detail);
            }
        }
        std::mem::take(&mut self.out)
    }
}

/// Runs the framed `geo/2` stdio adapter loop on stdin/stdout until EOF.
pub(crate) fn run_stdio(mode: &str, extra: usize) -> Result<i32> {
    let parsed_mode = AdapterMode::parse(mode)?;
    let mut server = Server::new(parsed_mode, extra);
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());

    loop {
        let frame = match read_frame(&mut reader, DEFAULT_MAX_FRAME) {
            Ok(f) => f,
            Err(FrameError::Eof) => return Ok(0),
            Err(err) => bail!("example-adapter read error: {err:?}"),
        };
        let msgs = server.handle_frame(&frame);
        for msg in msgs {
            write_frame(&mut writer, &msg, DEFAULT_MAX_FRAME)
                .map_err(|e| anyhow::anyhow!("example-adapter write error: {e:?}"))?;
        }
        // Empty delimiter frame terminates the batch.
        write_frame(&mut writer, &[], DEFAULT_MAX_FRAME)
            .map_err(|e| anyhow::anyhow!("example-adapter delimiter error: {e:?}"))?;
        writer.flush()?;
    }
}
