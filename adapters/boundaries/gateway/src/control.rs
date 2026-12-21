//! Gateway <-> host control channel: framed `Envelope`s (R1 protocol) over a
//! Unix socket that the host reaches with `docker exec -i <gw> geo-gateway
//! relay` (no network exposure). The gateway never blocks the application:
//! observations go through a bounded buffer and overflow is counted and
//! reported as a `gateway.loss` observation, which makes the affected
//! trial's evidence incomplete.
//!
//! Controlled mode (R6/R7 live, `http --controlled`): a tool call is held
//! before dispatch and offered as a `Decision` ([`Controller`]); the host
//! permits one alternative with `apply`, the gateway acknowledges dispatch
//! (`ack` applied) and settles it with the accesses it observed once the
//! provider replied. Control messages are never dropped: they share the
//! writer and sequence with observations but not the lossy buffer.

use geo_contracts::framing::{DEFAULT_MAX_FRAME, read_frame, write_frame};
use geo_contracts::*;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TrySendError, channel as unbounded, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Emitter {
    tx: SyncSender<Observation>,
    pub lost: Arc<AtomicU64>,
    pub emitted: Arc<AtomicU64>,
    faults: Arc<Faults>,
}

impl Emitter {
    pub fn emit(&self, o: Observation) {
        // An injected drop takes the same path as buffer overflow.
        if self.faults.drop_observations.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok()
        {
            self.lost.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // Counted before the send, so a flush barrier arriving meanwhile
        // waits for this observation too.
        self.faults.emitted.fetch_add(1, Ordering::SeqCst);
        match self.tx.try_send(o) {
            Ok(()) => {
                self.emitted.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.faults.emitted.fetch_sub(1, Ordering::SeqCst);
                self.lost.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

#[derive(Clone)]
pub struct Identity {
    pub session: Id,
    pub trial: Arc<Mutex<(Id, u64)>>,
    pub faults: Arc<Faults>,
    /// Controlled mode (HTTP tool gateways started with `--controlled`).
    pub ctl: Option<Arc<Controller>>,
}

/// The gateway only runs inside test trials: (trial, reset generation).
pub fn test_context(t: &(Id, u64)) -> ExecutionContext {
    ExecutionContext::TestTrial { campaign: None, trial: t.0.clone(), generation: Some(t.1) }
}

impl Identity {
    pub fn context(&self) -> ExecutionContext {
        test_context(&self.trial.lock().unwrap())
    }
}

/// Fault decision the host applies with `Apply { decision, choice }`.
pub const FAULT_DROP_AFTER_COMMIT: &str = "fault-drop-after-commit";
/// Drop the next N observations (choice `count-N`, default 1), exercising
/// the loss report exactly as a buffer overflow would.
pub const FAULT_DROP_OBSERVATIONS: &str = "fault-drop-observations";
/// HTTP: forward the next call of an operation (choice = operation name) to
/// the provider, then drop the reply before the client sees it (lost ack).
pub const FAULT_DROP_RESPONSE: &str = "fault-drop-response";
/// HTTP: cut the next response stream after N body bytes (choice `bytes-N`).
pub const FAULT_TRUNCATE_STREAM: &str = "fault-truncate-stream";
/// HTTP: inject delay before forwarding to the provider (choice `<op>:<ms>` or `<ms>`).
pub const FAULT_PROVIDER_SLOW: &str = "fault-provider-slow";
/// HTTP: refuse a call with 503 Service Unavailable before forwarding to the provider (choice = operation name).
pub const FAULT_PROVIDER_REFUSE: &str = "fault-provider-refuse";

/// `Apply { decision: geo-flush }`: acknowledge (`applied`) once every
/// observation queued before the command arrived has been written to the
/// control stream. Nothing is dispatched or armed.
pub const FLUSH_DECISION: &str = "geo-flush";

/// One-shot faults armed by the host (Q10: the response to a COMMIT is lost
/// after the server received it).
#[derive(Default)]
pub struct Faults {
    pub drop_after_commit: std::sync::atomic::AtomicBool,
    pub drop_observations: AtomicU64,
    pub drop_response: Mutex<Option<String>>,
    /// 0 = unarmed; otherwise cut after this many body bytes (one-shot).
    pub truncate_stream: AtomicU64,
    /// One-shot delay before forwarding: `(operation or "*", delay_ms)`.
    pub provider_slow_ms: Mutex<Option<(String, u64)>>,
    /// One-shot 503 refusal before forwarding: `operation` or `"*"`.
    pub provider_refuse: Mutex<Option<String>>,
    /// Flush barrier (`geo-flush`): observations queued for the writer, and
    /// written by it. A barrier is acknowledged once every observation queued
    /// before it arrived has been written, so the host knows the evidence of a
    /// trial is complete without waiting a fixed time (Explanation 27).
    pub emitted: AtomicU64,
    pub written: AtomicU64,
    /// (host command, observations queued when it arrived) awaiting their ack.
    pub barriers: Mutex<Vec<(Id, u64)>>,
}

impl Faults {
    pub fn clear(&self) {
        self.drop_after_commit.store(false, Ordering::SeqCst);
        self.drop_observations.store(0, Ordering::SeqCst);
        *self.drop_response.lock().unwrap() = None;
        self.truncate_stream.store(0, Ordering::SeqCst);
        *self.provider_slow_ms.lock().unwrap() = None;
        *self.provider_refuse.lock().unwrap() = None;
    }
}

pub fn manifest(service: &str) -> AdapterManifest {
    let cap = |capability, status, limitations: Vec<&str>| CapabilityObservation {
        capability,
        status,
        scope: format!("postgres wire v3 ({service})"),
        attachment: AttachmentMode::ProtocolProxy,
        operations: vec!["simple query".into(), "extended query".into(), "transactions".into(), "savepoints".into()],
        limitations: limitations.into_iter().map(String::from).collect(),
        witness: None,
    };
    AdapterManifest {
        id: Id::new("pg-gateway").unwrap(),
        version: env!("CARGO_PKG_VERSION").into(),
        role: AdapterRole::Boundary,
        protocol_min: 1,
        protocol_max: 1,
        platforms: vec!["linux/amd64".into(), "linux/arm64".into()],
        privileges: vec![],
        capabilities: vec![
            cap(
                Capability::Observe,
                CapabilityStatus::Implemented,
                vec![
                    "TLS connections are refused (SSLRequest answered N): clients requiring TLS fail visibly",
                    "COPY and replication protocols are forwarded but not decoded",
                    "footprints of complex statements are unknown",
                ],
            ),
            cap(
                Capability::Schedule,
                CapabilityStatus::Unsupported,
                vec!["passive gateway: no before-effect control yet"],
            ),
        ],
    }
}

pub fn channel(capacity: usize, faults: Arc<Faults>) -> (Emitter, Receiver<Observation>) {
    let (tx, rx) = sync_channel(capacity);
    (Emitter { tx, lost: Arc::new(AtomicU64::new(0)), emitted: Arc::new(AtomicU64::new(0)), faults }, rx)
}

fn envelope(ident: &Identity, seq: u64, n: u64, body: Command) -> Vec<u8> {
    Envelope {
        protocol: PROTOCOL.into(),
        session: ident.session.clone(),
        context: ident.context(),
        seq,
        command: Id::new(format!("gw-{n}")).unwrap(),
        body,
    }
    .encode()
}

/// Serve the control socket: one host connection at a time. `ctl` carries
/// controlled-mode messages (offers, acknowledgments, settlements), each
/// tagged with the generation it belongs to; one from an earlier generation
/// is obsolete (the host fenced that trial) and is not sent.
pub fn serve(
    path: &str,
    service: String,
    ident: Identity,
    rx: Receiver<Observation>,
    lost: Arc<AtomicU64>,
    manifest: AdapterManifest,
    ctl: Option<Receiver<(u64, Command)>>,
) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    let rx = Arc::new(Mutex::new(rx));
    // Poll often when control messages may be waiting.
    // A flush barrier is acknowledged from this loop: keep the tick short.
    let tick = Duration::from_millis(if ctl.is_some() { 5 } else { 10 });
    let mut n = 0u64;
    for conn in listener.incoming() {
        let Ok(mut out) = conn else { continue };
        // Host -> gateway: Reset{generation} moves observations to a new trial.
        if let Ok(mut inp) = out.try_clone() {
            let ident2 = ident.clone();
            std::thread::spawn(move || read_commands(&mut inp, &ident2));
        }
        let mut seq = 0u64;
        n += 1;
        if write_frame(
            &mut out,
            &envelope(&ident, seq, n, Command::Hello { adapter: manifest.clone() }),
            DEFAULT_MAX_FRAME,
        )
        .is_err()
        {
            continue;
        }
        seq += 1;
        let mut reported_loss = 0u64;
        let mut generation = ident.trial.lock().unwrap().1;
        'conn: loop {
            // A new trial generation restarts the envelope sequence (the host's
            // session guard begins the new trial at 0).
            let g = ident.trial.lock().unwrap().1;
            if g != generation {
                generation = g;
                seq = 0;
            }
            if let Some(c) = &ctl {
                while let Ok((cg, body)) = c.try_recv() {
                    let g = ident.trial.lock().unwrap().1;
                    if g != generation {
                        generation = g;
                        seq = 0;
                    }
                    if cg != generation {
                        continue;
                    }
                    n += 1;
                    if write_frame(&mut out, &envelope(&ident, seq, n, body), DEFAULT_MAX_FRAME).is_err() {
                        break 'conn;
                    }
                    seq += 1;
                }
            }
            let next = rx.lock().unwrap().recv_timeout(tick);
            let g = ident.trial.lock().unwrap().1;
            if g != generation {
                generation = g;
                seq = 0;
            }
            let lost_now = lost.load(Ordering::Relaxed);
            if lost_now > reported_loss {
                // Evidence loss is itself an observation (never silent).
                let mut values = BTreeMap::new();
                values.insert("dropped_total".into(), Value::int(lost_now as i128));
                let o = Observation {
                    id: Id::new(format!("pg-gateway.{service}-loss-{lost_now}")).unwrap(),
                    context: ident.context(),
                    seq: 0,
                    phase: Phase::Completed,
                    source: Id::new(format!("pg-gateway.{service}")).unwrap(),
                    actor: None,
                    principal: None,
                    action: None,
                    intent: None,
                    attempt: None,
                    op: OperationRef { boundary: Boundary::Custom, name: "gateway.loss".into() },
                    footprints: vec![],
                    entities: vec![],
                    values,
                    txn: None,
                    causes: vec![],
                    observer: false,
                };
                n += 1;
                if write_frame(
                    &mut out,
                    &envelope(&ident, seq, n, Command::Observe { observation: o }),
                    DEFAULT_MAX_FRAME,
                )
                .is_err()
                {
                    break;
                }
                seq += 1;
                reported_loss = lost_now;
            }
            match next {
                Ok(mut o) => {
                    o.seq = seq;
                    n += 1;
                    if write_frame(
                        &mut out,
                        &envelope(&ident, seq, n, Command::Observe { observation: o }),
                        DEFAULT_MAX_FRAME,
                    )
                    .is_err()
                    {
                        break;
                    }
                    seq += 1;
                    ident.faults.written.fetch_add(1, Ordering::SeqCst);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return Ok(()),
            }
            // Flush barriers whose observations are all written: acknowledged
            // on the same stream, after them.
            let done: Vec<Id> = {
                let written = ident.faults.written.load(Ordering::SeqCst);
                let mut b = ident.faults.barriers.lock().unwrap();
                let (done, keep): (Vec<_>, Vec<_>) = b.drain(..).partition(|(_, target)| written >= *target);
                *b = keep;
                done.into_iter().map(|(c, _)| c).collect()
            };
            for c in done {
                n += 1;
                let ack = Command::Ack { of: c, status: CommandStatus::Applied, detail: Some("flushed".into()) };
                if write_frame(&mut out, &envelope(&ident, seq, n, ack), DEFAULT_MAX_FRAME).is_err() {
                    break 'conn;
                }
                seq += 1;
            }
        }
    }
    Ok(())
}

fn read_commands(inp: &mut UnixStream, ident: &Identity) {
    while let Ok(b) = read_frame(inp, DEFAULT_MAX_FRAME) {
        let Ok(e) = geo_contracts::compat::decode_envelope(&b) else { continue };
        if let Command::Apply { decision, .. } = &e.body
            && decision.as_str() == FLUSH_DECISION
        {
            let target = ident.faults.emitted.load(Ordering::SeqCst);
            ident.faults.barriers.lock().unwrap().push((e.command.clone(), target));
            continue;
        }
        if let Some(c) = &ident.ctl
            && c.command(&e)
        {
            continue;
        }
        match e.body {
            Command::Reset { generation } => {
                let mut t = ident.trial.lock().unwrap();
                if generation > t.1 {
                    *t = (Id::new(format!("gen-{generation}")).unwrap(), generation);
                    // Faults belong to a trial: an unused one never leaks into the next.
                    ident.faults.clear();
                    drop(t);
                    // Held calls of the old trial are never dispatched.
                    if let Some(c) = &ident.ctl {
                        c.reset(generation);
                    }
                }
            }
            Command::Apply { decision, .. } if decision.as_str() == FAULT_DROP_AFTER_COMMIT => {
                ident.faults.drop_after_commit.store(true, Ordering::SeqCst);
            }
            Command::Apply { decision, choice } if decision.as_str() == FAULT_DROP_RESPONSE => {
                *ident.faults.drop_response.lock().unwrap() = Some(choice.to_string());
            }
            Command::Apply { decision, choice } if decision.as_str() == FAULT_TRUNCATE_STREAM => {
                let n = choice.as_str().strip_prefix("bytes-").and_then(|n| n.parse().ok()).unwrap_or(1);
                ident.faults.truncate_stream.store(n, Ordering::SeqCst);
            }
            Command::Apply { decision, choice } if decision.as_str() == FAULT_DROP_OBSERVATIONS => {
                let n = choice.as_str().strip_prefix("count-").and_then(|n| n.parse().ok()).unwrap_or(1);
                ident.faults.drop_observations.fetch_add(n, Ordering::SeqCst);
            }
            Command::Apply { decision, choice } if decision.as_str() == FAULT_PROVIDER_SLOW => {
                let (op, ms) = match choice.as_str().rsplit_once(':') {
                    Some((op, ms)) => (op.to_string(), ms.parse().unwrap_or(PROVIDER_SLOW_DEFAULT_MS)),
                    None => match choice.as_str().parse::<u64>() {
                        Ok(ms) => ("*".to_string(), ms),
                        Err(_) => (choice.to_string(), PROVIDER_SLOW_DEFAULT_MS),
                    },
                };
                *ident.faults.provider_slow_ms.lock().unwrap() = Some((op, ms));
            }
            Command::Apply { decision, choice } if decision.as_str() == FAULT_PROVIDER_REFUSE => {
                *ident.faults.provider_refuse.lock().unwrap() = Some(choice.to_string());
            }
            _ => {}
        }
    }
}

// ------------------------------------------------------------ controlled mode

/// `Apply { decision: geo-actor, choice: <actor>@<address> }`: calls from
/// that peer address belong to `actor` until the next reset. The host sends
/// it after every reset, once it knows the recreated containers' addresses;
/// the gateway acknowledges it `accepted` (nothing is dispatched).
pub const ACTOR_DECISION: &str = "geo-actor";
/// `Apply { decision: geo-hop, choice: <hop>@<address> }`: calls from that
/// peer address traversed a pass-through hop (such as Guard, ADR-0052 Slice 16a);
/// when such a call carries `X-Geo-Actor: <agent_id>`, the gateway attributes
/// it to `<agent_id>` instead of `peer-<address>`.
pub const HOP_DECISION: &str = "geo-hop";
/// Explicit gateway fault class names (off unless enabled via `geo-faults`, ADR-0052 Slice 16).
pub const PROVIDER_SLOW_CLASS: &str = "provider_slow";
pub const PROVIDER_REFUSE_CLASS: &str = "provider_refuse";
/// Default delay injected for `provider_slow` when no `:ms` is specified.
pub const PROVIDER_SLOW_DEFAULT_MS: u64 = 2_000;
/// Suffix of the fault alternative of an effectful held call: deliver it to
/// the provider, then drop the reply before the caller sees it (lost ack).
pub const LOST_REPLY: &str = "+lost-reply";
/// The request is dropped before the provider sees it; the caller gets a
/// closed connection (R7 `timeout_before_effect`).
pub const LOST_REQUEST: &str = "+lost-request";
/// A multi-part call reaches the provider, which commits a strict prefix of
/// its parts; the reply is lost (R7 `partial_effect`).
pub const PARTIAL: &str = "+partial";
/// The acknowledgment of a message is lost: it never reaches the broker (R7
/// `ack_loss`; offered instead of a lost request on a declared ack operation).
pub const ACK_LOSS: &str = "+ack-loss";
/// Delay before forwarding to the provider (ADR-0052 Slice 16 `provider_slow`).
pub const PROVIDER_SLOW: &str = "+provider-slow";
/// Refuse the call with 503 Service Unavailable before forwarding (ADR-0052 Slice 16 `provider_refuse`).
pub const PROVIDER_REFUSE: &str = "+provider-refuse";
/// Every fault suffix an alternative id can carry.
pub const FAULT_SUFFIXES: [&str; 6] = [LOST_REPLY, LOST_REQUEST, PARTIAL, ACK_LOSS, PROVIDER_SLOW, PROVIDER_REFUSE];
/// The observation a dropped request emits (`fault.fault-drop-request`).
pub const FAULT_DROP_REQUEST: &str = "fault-drop-request";
/// `Apply { decision: geo-faults, choice: <class>[+<class>...] }`: the fault
/// classes this gateway offers for the rest of the generation (default: the
/// lost reply only; `none` offers no fault). Acknowledged `accepted`; nothing is dispatched.
pub const FAULTS_DECISION: &str = "geo-faults";
/// `Apply { decision: geo-crash, choice: <actor> }`: the host killed that
/// actor's process; its held calls are discarded (never dispatched).
pub const CRASH_DECISION: &str = "geo-crash";

/// The ordinary alternative a fault alternative perturbs (itself otherwise).
pub fn base_of(id: &str) -> &str {
    FAULT_SUFFIXES.iter().find_map(|s| id.strip_suffix(s)).unwrap_or(id)
}

/// The fault classes a gateway offers unless the host says otherwise.
fn default_classes() -> BTreeSet<String> {
    BTreeSet::from([FaultClass::TimeoutAfterEffect.as_str().to_string()])
}

/// What an operation declares that decides which fault alternatives apply.
#[derive(Debug, Clone, Copy, Default)]
pub struct Traits {
    /// The call carries at least two parts (a multi-part operation): a partial effect is possible.
    pub partial: bool,
    /// The operation acknowledges a message (its loss is an ack loss).
    pub ack: bool,
}

/// What the host permitted for a held call.
#[derive(Debug, Clone, PartialEq)]
pub struct Permit {
    pub decision: Id,
    pub choice: Id,
    /// Deliver, then drop the reply (the fault alternative).
    pub drop_reply: bool,
    /// Drop the request before it reaches the provider (lost request, ack loss).
    pub drop_request: bool,
    /// Deliver with a strict prefix of the parts committed (implies `drop_reply`).
    pub partial: bool,
    /// Delay (ms) before forwarding to the provider (`provider_slow`, ADR-0052 Slice 16).
    pub delay_ms: Option<u64>,
    /// Return 503 Service Unavailable before forwarding (`provider_refuse`, ADR-0052 Slice 16).
    pub refuse: bool,
    /// Generation the permit belongs to: a settlement after a reset is obsolete.
    pub generation: u64,
}

/// A call held before dispatch.
pub struct Hold {
    /// The ordinary (deliver) alternative offered for it.
    pub alternative: Alternative,
    rx: Receiver<Option<Permit>>,
}

impl Hold {
    /// Block until the host permits the call (Some) or the trial ends
    /// without a permit (None: never dispatch it).
    pub fn wait(self) -> Option<Permit> {
        self.rx.recv().ok().flatten()
    }
}

struct Held {
    alternatives: Vec<Alternative>,
    tx: SyncSender<Option<Permit>>,
}

#[derive(Default)]
struct CtlState {
    /// Peer address -> actor (from the host, per generation).
    actors: BTreeMap<String, String>,
    /// Peer address -> hop service name (ADR-0052 Slice 16a). Requests from a registered
    /// hop carrying `X-Geo-Actor: <agent_id>` are attributed to `<agent_id>`.
    hops: BTreeMap<String, String>,
    /// `<actor>/<operation>` -> calls held so far (the occurrence).
    occurrences: BTreeMap<String, u64>,
    /// Held calls by their ordinary alternative id.
    held: BTreeMap<Id, Held>,
    /// Fault classes offered in this generation (None: the default, the lost reply).
    classes: Option<BTreeSet<String>>,
    /// Explicit `provider_slow` delay (ms) when enabled by scenario; `None` = off.
    provider_slow_ms: Option<u64>,
    /// Explicit `provider_refuse` (503 before forwarding) when enabled by scenario; `false` = off.
    provider_refuse: bool,
    /// Decisions offered in this generation and their alternatives.
    offered: BTreeMap<Id, BTreeSet<Id>>,
    /// Ordinary alternative -> the alternative permitted for it.
    applied: BTreeMap<Id, Id>,
    /// Permits per actor (offer order).
    permits: BTreeMap<String, u64>,
    /// Host command ids seen in this generation, with their digest.
    commands: BTreeMap<Id, Digest>,
    decisions: u64,
}

/// Holds tool calls before dispatch and offers them as decisions. One per
/// controlled gateway; its state belongs to one trial generation.
///
/// Alternative ids are `<actor>/<tool>.<operation>:<k>` (the k-th such call
/// of that actor in the trial) and `<...>:<k>+lost-reply` for the fault of
/// an effectful call: stable across re-execution, never an address or a
/// connection number. The actor comes from the host's address map; a call
/// from an unmapped peer is offered as `peer-<address>` with unknown
/// causality. A call's own program order is not listed in `enabled_by`.
pub struct Controller {
    service: String,
    trial: Arc<Mutex<(Id, u64)>>,
    out: Mutex<Sender<(u64, Command)>>,
    state: Mutex<CtlState>,
}

/// Offer order: ordinary alternatives before faults, then the actor with the
/// fewest permits so far, then id. The explorer takes the first alternative
/// of a new decision, so the first execution interleaves actors and applies
/// no fault.
pub fn offer_order(eligible: &mut [Alternative], permits: &BTreeMap<String, u64>) {
    eligible.sort_by_key(|a| {
        let actor = a.actor.as_ref().map(|x| x.to_string()).unwrap_or_default();
        (a.kind.is_some(), permits.get(&actor).copied().unwrap_or(0), actor, a.id.to_string())
    });
}

impl Controller {
    pub fn new(service: &str, trial: Arc<Mutex<(Id, u64)>>) -> (Arc<Controller>, Receiver<(u64, Command)>) {
        let (tx, rx) = unbounded();
        let c =
            Controller { service: service.into(), trial, out: Mutex::new(tx), state: Mutex::new(CtlState::default()) };
        (Arc::new(c), rx)
    }

    fn send(&self, generation: u64, body: Command) {
        let _ = self.out.lock().unwrap().send((generation, body));
    }

    /// Register a pass-through hop address (such as Guard, ADR-0052 Slice 16a).
    pub fn register_hop(&self, name: &str, peer: &str) {
        self.state.lock().unwrap().hops.insert(peer.to_string(), name.to_string());
    }

    /// The registered hop service name for `peer`, if any.
    pub fn hop_of(&self, peer: &str) -> Option<String> {
        self.state.lock().unwrap().hops.get(peer).cloned()
    }

    /// Hold a call: `op` is its id-safe operation (`<tool>.<operation>`),
    /// `name` the observed operation name, `footprints` what it may touch.
    /// An effectful call also offers its lost-reply fault.
    pub fn hold(&self, peer: &str, op: &str, name: &str, footprints: Vec<Footprint>, effectful: bool) -> Hold {
        self.hold_with(peer, op, name, footprints, effectful, Traits::default())
    }

    /// `hold` with what the operation declares (multi-part, acknowledgment):
    /// the fault classes the host enabled for this generation decide which
    /// fault alternatives an effectful call carries.
    pub fn hold_with(
        &self,
        peer: &str,
        op: &str,
        name: &str,
        footprints: Vec<Footprint>,
        effectful: bool,
        traits: Traits,
    ) -> Hold {
        self.hold_with_actor(peer, None, op, name, footprints, effectful, traits)
    }

    /// `hold_with` plus an optional `X-Geo-Actor` header value stamped by a
    /// pass-through hop (ADR-0052 Slice 16a). The header is believed ONLY when
    /// `peer` is a registered hop address; callers from other addresses cannot
    /// spoof it.
    #[allow(clippy::too_many_arguments)]
    pub fn hold_with_actor(
        &self,
        peer: &str,
        header_actor: Option<&str>,
        op: &str,
        name: &str,
        footprints: Vec<Footprint>,
        effectful: bool,
        traits: Traits,
    ) -> Hold {
        let mut s = self.state.lock().unwrap();
        let via_hop = s.hops.contains_key(peer);
        let known = if via_hop {
            header_actor
                .map(str::trim)
                .filter(|a| !a.is_empty() && Id::valid(a))
                .map(String::from)
                .or_else(|| s.actors.get(peer).cloned())
        } else {
            s.actors.get(peer).cloned()
        };
        let actor = known.clone().unwrap_or_else(|| format!("peer-{peer}"));
        let lineage = format!("{actor}/{op}");
        let k = {
            let c = s.occurrences.entry(lineage.clone()).or_insert(0);
            *c += 1;
            *c
        };
        let id = Id::new(format!("{lineage}:{k}")).unwrap_or_else(|_| Id::new(format!("peer/{op}:{k}")).unwrap());
        let base = Alternative {
            id: id.clone(),
            op: OperationRef { boundary: Boundary::Http, name: name.into() },
            actor: Id::new(actor).ok(),
            footprints,
            // Program order is not an enabler; an unmapped peer's causality is unknown.
            enabled_by: known.map(|_| vec![]),
            kind: None,
        };
        let mut alternatives = vec![base.clone()];
        if effectful {
            let classes = s.classes.clone().unwrap_or_else(default_classes);
            let on = |c: FaultClass| classes.contains(c.as_str());
            let mut fault = |suffix: &str, class: FaultClass| {
                alternatives.push(Alternative {
                    id: Id::new(format!("{id}{suffix}")).unwrap(),
                    kind: Some(AlternativeKind::Fault { class, of: id.clone() }),
                    ..base.clone()
                });
            };
            if on(FaultClass::TimeoutAfterEffect) {
                fault(LOST_REPLY, FaultClass::TimeoutAfterEffect);
            }
            if traits.ack {
                if on(FaultClass::AckLoss) {
                    fault(ACK_LOSS, FaultClass::AckLoss);
                }
            } else if on(FaultClass::TimeoutBeforeEffect) {
                fault(LOST_REQUEST, FaultClass::TimeoutBeforeEffect);
            }
            if traits.partial && on(FaultClass::PartialEffect) {
                fault(PARTIAL, FaultClass::PartialEffect);
            }
            if s.provider_slow_ms.is_some() {
                fault(PROVIDER_SLOW, FaultClass::TimeoutBeforeEffect);
            }
            if s.provider_refuse {
                fault(PROVIDER_REFUSE, FaultClass::TimeoutBeforeEffect);
            }
        }
        let (tx, rx) = sync_channel(1);
        s.held.insert(id, Held { alternatives, tx });
        self.offer(&mut s);
        Hold { alternative: base, rx }
    }

    /// Offer every held call (a new decision whenever the held set changes).
    fn offer(&self, s: &mut CtlState) {
        if s.held.is_empty() {
            return;
        }
        let mut eligible: Vec<Alternative> = s.held.values().flat_map(|h| h.alternatives.clone()).collect();
        offer_order(&mut eligible, &s.permits);
        s.decisions += 1;
        let t = self.trial.lock().unwrap().clone();
        let d = Decision {
            id: Id::new(format!("{}.g{}.d{}", self.service, t.1, s.decisions)).unwrap(),
            context: test_context(&t),
            trigger: format!("{} call(s) held before dispatch", s.held.len()),
            eligible,
            excluded: BTreeMap::new(),
            chosen: None,
        };
        s.offered.insert(d.id.clone(), d.eligible.iter().map(|a| a.id.clone()).collect());
        self.send(t.1, Command::Offer { decision: d });
    }

    /// Handle a host command meant for controlled mode (an actor address or a
    /// permit); false for anything else. A permit is checked before it can
    /// dispatch: current generation, a command id not seen before (a
    /// byte-identical retransmission is a duplicate without effect), an
    /// offered alternative whose call is still held and not yet permitted.
    /// The acknowledgment precedes the release, so a settlement always
    /// follows its dispatch acknowledgment.
    pub fn command(&self, e: &Envelope) -> bool {
        let Command::Apply { decision, choice } = &e.body else { return false };
        if decision.as_str() == ACTOR_DECISION {
            // Acknowledged (accepted, no dispatch), so the host can wait for
            // the map before it starts the actors.
            let g = self.trial.lock().unwrap().1;
            let status = match choice.as_str().rsplit_once('@') {
                Some((actor, peer)) if e.context == test_context(&self.trial.lock().unwrap()) => {
                    self.state.lock().unwrap().actors.insert(peer.into(), actor.into());
                    CommandStatus::Accepted
                }
                Some(_) => CommandStatus::RejectedStale,
                None => CommandStatus::RejectedInvalid,
            };
            self.send(g, Command::Ack { of: e.command.clone(), status, detail: None });
            return true;
        }
        if decision.as_str() == HOP_DECISION {
            let g = self.trial.lock().unwrap().1;
            let status = if e.context != test_context(&self.trial.lock().unwrap()) {
                CommandStatus::RejectedStale
            } else {
                let (hop, peer) = match choice.as_str().rsplit_once('@') {
                    Some((h, p)) if !h.is_empty() && !p.is_empty() => (h, p),
                    None if !choice.as_str().is_empty() => ("hop", choice.as_str()),
                    _ => {
                        self.send(g, Command::Ack { of: e.command.clone(), status: CommandStatus::RejectedInvalid, detail: None });
                        return true;
                    }
                };
                self.state.lock().unwrap().hops.insert(peer.into(), hop.into());
                CommandStatus::Accepted
            };
            self.send(g, Command::Ack { of: e.command.clone(), status, detail: None });
            return true;
        }
        if decision.as_str() == FAULTS_DECISION || decision.as_str() == CRASH_DECISION {
            let g = self.trial.lock().unwrap().1;
            let current = e.context == test_context(&self.trial.lock().unwrap());
            let status = if !current {
                CommandStatus::RejectedStale
            } else if decision.as_str() == FAULTS_DECISION {
                let mut named = BTreeSet::new();
                let mut slow_ms: Option<u64> = None;
                let mut refuse = false;
                let mut valid = true;
                for tok in choice.as_str().split('+').filter(|c| !c.is_empty() && *c != "none") {
                    if FaultClass::parse(tok).is_some() {
                        named.insert(tok.to_string());
                    } else if tok == PROVIDER_SLOW_CLASS {
                        slow_ms = Some(PROVIDER_SLOW_DEFAULT_MS);
                    } else if let Some(ms_str) = tok.strip_prefix("provider_slow:") {
                        if let Ok(ms) = ms_str.parse::<u64>() {
                            slow_ms = Some(ms);
                        } else {
                            valid = false;
                        }
                    } else if tok == PROVIDER_REFUSE_CLASS {
                        refuse = true;
                    } else {
                        valid = false;
                    }
                }
                if valid {
                    let mut st = self.state.lock().unwrap();
                    st.classes = Some(named);
                    st.provider_slow_ms = slow_ms;
                    st.provider_refuse = refuse;
                    CommandStatus::Accepted
                } else {
                    CommandStatus::RejectedInvalid
                }
            } else {
                // The actor's process is gone: its held calls are never dispatched.
                let mut s = self.state.lock().unwrap();
                let gone: Vec<Id> = s
                    .held
                    .iter()
                    .filter(|(_, h)| {
                        h.alternatives
                            .first()
                            .and_then(|a| a.actor.as_ref())
                            .is_some_and(|a| a.as_str() == choice.as_str())
                    })
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in gone {
                    if let Some(h) = s.held.remove(&k) {
                        let _ = h.tx.send(None);
                    }
                }
                self.offer(&mut s);
                CommandStatus::Accepted
            };
            self.send(g, Command::Ack { of: e.command.clone(), status, detail: None });
            return true;
        }
        if [
            FAULT_DROP_AFTER_COMMIT,
            FAULT_DROP_OBSERVATIONS,
            FAULT_DROP_RESPONSE,
            FAULT_TRUNCATE_STREAM,
            FAULT_PROVIDER_SLOW,
            FAULT_PROVIDER_REFUSE,
        ]
        .contains(&decision.as_str())
        {
            return false;
        }
        let t = self.trial.lock().unwrap().clone();
        let ack = |status: CommandStatus, detail: String| {
            self.send(
                t.1,
                Command::Ack { of: e.command.clone(), status, detail: (!detail.is_empty()).then_some(detail) },
            )
        };
        if e.context != test_context(&t) {
            ack(CommandStatus::RejectedStale, "permit for another trial generation".into());
            return true;
        }
        let mut s = self.state.lock().unwrap();
        let digest = Digest::of(&e.encode());
        if let Some(d) = s.commands.get(&e.command) {
            if *d == digest {
                ack(CommandStatus::Duplicate, "already received".into());
            } else {
                ack(CommandStatus::RejectedInvalid, "command id reused with different content".into());
            }
            return true;
        }
        s.commands.insert(e.command.clone(), digest);
        if !s.offered.get(decision).is_some_and(|o| o.contains(choice)) {
            ack(CommandStatus::RejectedInvalid, format!("{choice} was not offered in {decision}"));
            return true;
        }
        let base = Id::new(base_of(choice.as_str())).unwrap();
        if let Some(prev) = s.applied.get(&base) {
            ack(CommandStatus::Duplicate, format!("{base} was already permitted as {prev}"));
            return true;
        }
        let Some(h) = s.held.remove(&base) else {
            ack(CommandStatus::RejectedInvalid, format!("{base} is no longer held"));
            return true;
        };
        s.applied.insert(base.clone(), choice.clone());
        if let Some(actor) = h.alternatives.iter().find(|a| &a.id == choice).and_then(|a| a.actor.clone()) {
            *s.permits.entry(actor.to_string()).or_default() += 1;
        }
        ack(CommandStatus::Applied, String::new());
        let has = |suffix: &str| choice.as_str().ends_with(suffix);
        let permit = Permit {
            decision: decision.clone(),
            choice: choice.clone(),
            drop_reply: has(LOST_REPLY) || has(PARTIAL),
            drop_request: has(LOST_REQUEST) || has(ACK_LOSS),
            partial: has(PARTIAL),
            delay_ms: has(PROVIDER_SLOW).then(|| s.provider_slow_ms.unwrap_or(PROVIDER_SLOW_DEFAULT_MS)),
            refuse: has(PROVIDER_REFUSE),
            generation: t.1,
        };
        let _ = h.tx.send(Some(permit));
        self.offer(&mut s);
        true
    }

    /// Settle a permitted call: terminal phase and the accesses observed
    /// (None: not observed).
    pub fn settle(&self, p: &Permit, phase: Phase, accesses: Option<Vec<Footprint>>, detail: Option<String>) {
        self.send(
            p.generation,
            Command::Settle { decision: p.decision.clone(), choice: p.choice.clone(), phase, accesses, detail },
        );
    }

    /// A new trial generation: held calls are released without dispatch
    /// (their callers see the connection close) and all state is dropped.
    pub fn reset(&self, _generation: u64) {
        let mut s = self.state.lock().unwrap();
        for (_, h) in std::mem::take(&mut s.held) {
            let _ = h.tx.send(None);
        }
        *s = CtlState::default();
    }

    /// Calls currently held (tests and diagnostics).
    pub fn held(&self) -> usize {
        self.state.lock().unwrap().held.len()
    }
}

/// `geo-gateway relay <socket>`: bridge the control socket to stdin/stdout.
pub fn relay(path: &str) -> std::io::Result<()> {
    let s = UnixStream::connect(path)?;
    let mut s_in = s.try_clone()?;
    let mut s_out = s;
    let t = std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 65536];
        while let Ok(n) = stdin.read(&mut buf) {
            if n == 0 || s_in.write_all(&buf[..n]).is_err() {
                break;
            }
        }
    });
    let mut stdout = std::io::stdout();
    let mut buf = [0u8; 65536];
    while let Ok(n) = s_out.read(&mut buf) {
        if n == 0 || stdout.write_all(&buf[..n]).is_err() || stdout.flush().is_err() {
            break;
        }
    }
    drop(t);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_ctl() -> (Arc<Controller>, Receiver<(u64, Command)>, ExecutionContext) {
        let trial = Arc::new(Mutex::new((Id::new("gen-1").unwrap(), 1)));
        let ctx = test_context(&trial.lock().unwrap());
        let (c, rx) = Controller::new("payments", trial);
        (c, rx, ctx)
    }

    fn apply(ctx: &ExecutionContext, seq: u64, decision: &str, choice: &str) -> Envelope {
        Envelope {
            protocol: PROTOCOL.into(),
            session: Id::new("s1").unwrap(),
            context: ctx.clone(),
            seq,
            command: Id::new(format!("cmd-{seq}")).unwrap(),
            body: Command::Apply { decision: Id::new(decision).unwrap(), choice: Id::new(choice).unwrap() },
        }
    }

    #[test]
    fn hop_peer_attributes_calls_from_x_geo_actor_and_non_hop_cannot_spoof_it() {
        let (ctl, rx, ctx) = mk_ctl();
        // Register hop address for Guard container.
        assert!(ctl.command(&apply(&ctx, 1, HOP_DECISION, "guard@172.20.0.10")));
        assert!(matches!(
            rx.recv().unwrap().1,
            Command::Ack { status: CommandStatus::Accepted, .. }
        ));
        assert_eq!(ctl.hop_of("172.20.0.10").as_deref(), Some("guard"));

        // Request arriving from the hop with X-Geo-Actor is attributed to that agent.
        let h1 = ctl.hold_with_actor(
            "172.20.0.10",
            Some("agent-1"),
            "payments.refund",
            "payments.refund",
            vec![],
            true,
            Traits::default(),
        );
        assert_eq!(h1.alternative.actor.as_ref().map(Id::as_str), Some("agent-1"));
        assert_eq!(h1.alternative.id.as_str(), "agent-1/payments.refund:1");
        assert!(h1.alternative.enabled_by.is_some());

        // Request from a non-hop peer carrying X-Geo-Actor ignores the header and falls back to peer-<ip>.
        let h2 = ctl.hold_with_actor(
            "172.20.0.99",
            Some("agent-1"),
            "payments.refund",
            "payments.refund",
            vec![],
            true,
            Traits::default(),
        );
        assert_eq!(h2.alternative.actor.as_ref().map(Id::as_str), Some("peer-172.20.0.99"));
        assert!(h2.alternative.enabled_by.is_none());

        // Request from the hop with no X-Geo-Actor falls back to peer-<hop_ip>.
        let h3 = ctl.hold_with_actor(
            "172.20.0.10",
            None,
            "payments.refund",
            "payments.refund",
            vec![],
            true,
            Traits::default(),
        );
        assert_eq!(h3.alternative.actor.as_ref().map(Id::as_str), Some("peer-172.20.0.10"));

        // Reset clears hop registrations.
        ctl.reset(2);
        assert_eq!(ctl.hop_of("172.20.0.10"), None);
    }

    #[test]
    fn provider_slow_and_provider_refuse_are_off_by_default_and_offered_when_enabled() {
        let (ctl, rx, ctx) = mk_ctl();
        assert!(ctl.command(&apply(&ctx, 1, ACTOR_DECISION, "agent-1@10.0.0.2")));
        let _ = rx.recv().unwrap();

        // Default: only lost-reply is offered; provider_slow and provider_refuse are absent.
        let _h0 = ctl.hold("10.0.0.2", "payments.refund", "payments.refund", vec![], true);
        let Command::Offer { decision: d0 } = rx.recv().unwrap().1 else { panic!("expected offer") };
        let ids0: Vec<&str> = d0.eligible.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids0, ["agent-1/payments.refund:1", "agent-1/payments.refund:1+lost-reply"]);

        // Enable provider_slow:350 and provider_refuse alongside timeout_after_effect.
        ctl.reset(2);
        let trial2 = Arc::new(Mutex::new((Id::new("gen-2").unwrap(), 2)));
        let ctx2 = test_context(&trial2.lock().unwrap());
        let (ctl2, rx2) = Controller::new("payments", trial2);
        assert!(ctl2.command(&apply(&ctx2, 1, ACTOR_DECISION, "agent-1@10.0.0.2")));
        let _ = rx2.recv().unwrap();
        assert!(ctl2.command(&apply(
            &ctx2,
            2,
            FAULTS_DECISION,
            "timeout_after_effect+provider_slow:350+provider_refuse"
        )));
        assert!(matches!(rx2.recv().unwrap().1, Command::Ack { status: CommandStatus::Accepted, .. }));

        let h1 = ctl2.hold("10.0.0.2", "payments.refund", "payments.refund", vec![], true);
        let Command::Offer { decision: d1 } = rx2.recv().unwrap().1 else { panic!("expected offer") };
        let ids1: Vec<&str> = d1.eligible.iter().map(|a| a.id.as_str()).collect();
        assert!(ids1.contains(&"agent-1/payments.refund:1+provider-slow"), "{ids1:?}");
        assert!(ids1.contains(&"agent-1/payments.refund:1+provider-refuse"), "{ids1:?}");

        // Permitting +provider-slow produces delay_ms = Some(350).
        assert!(ctl2.command(&apply(&ctx2, 3, d1.id.as_str(), "agent-1/payments.refund:1+provider-slow")));
        let p1 = h1.wait().unwrap();
        assert_eq!(p1.delay_ms, Some(350));
        assert!(!p1.refuse);
        assert!(!p1.drop_reply && !p1.drop_request);

        // Permitting +provider-refuse produces refuse = true.
        let h2 = ctl2.hold("10.0.0.2", "payments.refund", "payments.refund", vec![], true);
        // Drain prior ack + offer until we get the decision offering call :2.
        let d2 = loop {
            if let Command::Offer { decision } = rx2.recv().unwrap().1 {
                if decision.eligible.iter().any(|a| a.id.as_str() == "agent-1/payments.refund:2+provider-refuse") {
                    break decision;
                }
            }
        };
        assert!(ctl2.command(&apply(&ctx2, 4, d2.id.as_str(), "agent-1/payments.refund:2+provider-refuse")));
        let p2 = h2.wait().unwrap();
        assert!(p2.refuse);
        assert_eq!(p2.delay_ms, None);

        // Unknown fault token is rejected.
        assert!(ctl2.command(&apply(&ctx2, 5, FAULTS_DECISION, "not_a_fault")));
        let st = loop {
            if let Command::Ack { of, status, .. } = rx2.recv().unwrap().1 {
                if of.as_str() == "cmd-5" {
                    break status;
                }
            }
        };
        assert_eq!(st, CommandStatus::RejectedInvalid);
    }
}
