//! Automatic evidence (R16). The Guard appends to a sequenced, hash-linked
//! ledger next to its store with no setup: `<state dir>/evidence`. A host
//! that lists Guards finds every ledger under the Geometer home.
//!
//! Entries are appended at the semantic points, never mirrored from the
//! rewritten `decisions` table (which stays mutable metadata):
//!
//! - `guard_decision`: what the policy decided, before dispatch. A refusal or
//!   hold has no dispatch entry, so it can never read as an effect;
//! - `GuardDispatch` (observed fact): the request was sent;
//! - `provider_receipt`: the provider answered 2xx (its own confirmation);
//!   `ProviderReply` (a non-2xx answer) and `ProviderOutcomeUnknown` are
//!   observed facts, and a dispatch with none of them shows a missing receipt;
//! - `approval`: a request, its decision and its use;
//! - `PolicyScope`: the rules in force, which only watch and which the Guard
//!   cannot decide, so the evidence can show unexercised and monitor-only scope;
//! - `Bypass`: places protection did not apply.
//!
//! Recording never changes what the Guard does: a ledger failure goes to the
//! fallback log and the call proceeds under its declared fail policy.

use crate::store::{GuardStore, OutboxRow};
use geo_contracts::{ApprovalRequest, BypassRecord, Canon, EvidenceKind, GuardDecision, GuardMode, PolicyBundle};
use geo_evidence::{Ledger, NewEntry};
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

/// What the evidence keeps of one MCP `tools/call` besides its values.
pub struct McpCall {
    pub server: String,
    pub tool: String,
    pub decision_id: String,
    /// `allowed`, `held`, `refused`, `would_hold` or `would_refuse` (the last two: shadow mode, nothing was stopped).
    pub decision: &'static str,
    pub enforced: bool,
    pub request_digest: String,
    /// `digest`, `none` (the server was never asked), `lost` (no reply came back) or `error` (the server answered
    /// with a JSON-RPC error).
    pub reply: &'static str,
    pub reply_digest: Option<String>,
    pub at_ms: u64,
}

pub struct Recorder {
    ledger: Option<Ledger>,
    /// Slice 10: with a shared store the entries go to its outbox and one ledger writer appends them; this process has
    /// no ledger of its own (two chains for one tenant would not verify as one).
    outbox: Option<std::sync::Arc<dyn GuardStore>>,
    tenant: String,
    stages: Mutex<HashMap<String, u8>>,
    /// Appends hold this for reading; a backup holds it for writing (M5), so the copy of the ledger
    /// files has no half-written entry from this process.
    gate: std::sync::RwLock<()>,
    root: Option<std::path::PathBuf>,
}

const DECIDED: u8 = 1;
const DISPATCHED: u8 = 2;
const FINAL: u8 = 4;
const USED: u8 = 8;
const MAX_TRACKED: usize = 20_000;

/// What one save of a decision should add to the evidence: the entries not yet recorded, in order.
pub struct Plan {
    id: String,
    stage: u8,
    items: Vec<Item>,
}

struct Item {
    bit: u8,
    /// `None`: this stage has nothing to record (a refusal has no dispatch entry).
    entry: Option<NewEntry>,
    dedupe: String,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// An entry's fields as the outbox keeps them.
pub fn encode_entry(e: &NewEntry) -> String {
    json!({
        "kind": e.kind.as_str(), "subject": e.subject, "body_type": e.body_type, "body": e.body,
        "payload": e.payload.as_ref().map(hex::encode), "at_ms": e.at_ms,
    })
    .to_string()
}

pub fn decode_entry(s: &str) -> Result<NewEntry, String> {
    let v: serde_json::Value = serde_json::from_str(s).map_err(|e| e.to_string())?;
    let text = |k: &str| v[k].as_str().map(str::to_string).ok_or(format!("outbox entry has no {k}"));
    let kind = EvidenceKind::parse(&text("kind")?).ok_or("outbox entry has an unknown kind")?;
    let mut e = NewEntry::new(kind, &text("subject")?, &text("body_type")?, text("body")?);
    if let Some(p) = v["payload"].as_str() {
        e = e.payload(hex::decode(p).map_err(|e| e.to_string())?);
    }
    if let Some(a) = v["at_ms"].as_u64() {
        e = e.at(a);
    }
    Ok(e)
}

impl Recorder {
    /// The ledger next to the store; `None` (recording off) only when the
    /// state path has no directory to put it in.
    pub fn open(state: &Path, tenant: &str) -> Recorder {
        let root = state
            .parent()
            .map(|p| if p.as_os_str().is_empty() { Path::new(".") } else { p })
            .map(|p| p.join("evidence"));
        let ledger = root.as_ref().and_then(|r| Ledger::open(r).ok());
        Recorder {
            ledger,
            outbox: None,
            tenant: tenant.into(),
            stages: Mutex::new(HashMap::new()),
            gate: Default::default(),
            root,
        }
    }

    /// Evidence through the shared store's outbox (no local ledger).
    pub fn open_outbox(store: std::sync::Arc<dyn GuardStore>, tenant: &str) -> Recorder {
        Recorder {
            ledger: None,
            outbox: Some(store),
            tenant: tenant.into(),
            stages: Mutex::new(HashMap::new()),
            gate: Default::default(),
            root: None,
        }
    }

    /// Whether entries go to the store's outbox.
    pub fn outbox_mode(&self) -> bool {
        self.outbox.is_some()
    }

    /// The ledger directory (`<state dir>/evidence`).
    pub fn root(&self) -> Option<&std::path::Path> {
        self.root.as_deref()
    }

    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    /// Hold back this process's appends while the guard is alive (M5 backups).
    pub fn pause(&self) -> std::sync::RwLockWriteGuard<'_, ()> {
        self.gate.write().unwrap_or_else(|e| e.into_inner())
    }

    pub fn ledger(&self) -> Option<&Ledger> {
        self.ledger.as_ref()
    }

    fn put(&self, e: NewEntry) -> Result<(), String> {
        let _g = self.gate.read().unwrap_or_else(|e| e.into_inner());
        if let Some(store) = &self.outbox {
            let row = OutboxRow { dedupe: None, entry: encode_entry(&e) };
            return store.outbox_append(&self.tenant, &[row], now_ms()).map_err(|e| e.to_string());
        }
        match &self.ledger {
            Some(l) => l.append(&self.tenant, e).map(|_| ()).map_err(|e| e.to_string()),
            None => Err("evidence recording is off".into()),
        }
    }

    /// Record one decision's progress; call it wherever the decision is saved.
    /// Returns the errors of appends that failed (the caller sends them to the fallback log).
    pub fn decision(&self, d: &GuardDecision, settled: bool, status: Option<u16>, ack_only: bool) -> Vec<String> {
        let plan = self.plan(d, settled, status, ack_only);
        if let Some(store) = &self.outbox {
            // Not in the decision's own transaction (the engine uses `plan` for that); still durable and keyed.
            let rows = self.rows(&plan);
            return match store.outbox_append(&self.tenant, &rows, now_ms()) {
                Ok(()) => {
                    self.applied(&plan);
                    vec![]
                }
                Err(e) => vec![e.to_string()],
            };
        }
        let mut errs = vec![];
        let mut now = plan.stage;
        for it in &plan.items {
            // Everything after the decision's own entry waits for it.
            if it.bit != DECIDED && now & DECIDED == 0 {
                continue;
            }
            match &it.entry {
                Some(e) => match self.put(e.clone()) {
                    Ok(()) => now |= it.bit,
                    Err(m) => errs.push(m),
                },
                None => now |= it.bit,
            }
        }
        self.set_stage(&plan.id, plan.stage, now);
        errs
    }

    /// The entries this save of a decision adds, not yet written anywhere.
    pub fn plan(&self, d: &GuardDecision, settled: bool, status: Option<u16>, ack_only: bool) -> Plan {
        let stage = {
            let mut m = self.stages.lock().unwrap_or_else(|e| e.into_inner());
            *m.entry(d.id.to_string()).or_insert(0)
        };
        let mut items = vec![];
        let subject = d.id.as_str();
        if stage & DECIDED == 0 {
            // The canonical entry keeps only what a verifier needs (the call's digest, the rule results, the
            // outcome). The redacted arguments are the authorized replay payload, stored apart under a salted
            // commitment so they can be deleted or redacted without touching the chain.
            let mut minimal = d.clone();
            minimal.arguments = Default::default();
            let e = NewEntry::new(
                EvidenceKind::GuardDecision,
                subject,
                "GuardDecision",
                String::from_utf8_lossy(&minimal.encode()).into_owned(),
            )
            .payload(d.encode())
            .at(d.at_ms);
            items.push(Item { bit: DECIDED, entry: Some(e), dedupe: format!("{subject}:decision") });
        }
        if d.dispatched && stage & DISPATCHED == 0 {
            let body = json!({"decision": subject, "tool": d.tool.as_str(), "operation": d.operation, "mode": d.mode.as_str()});
            items.push(Item {
                bit: DISPATCHED,
                entry: Some(
                    NewEntry::new(EvidenceKind::ObservedFact, subject, "GuardDispatch", body.to_string()).at(d.at_ms),
                ),
                dedupe: format!("{subject}:dispatch"),
            });
        }
        if d.approval.is_some() && d.dispatched && stage & USED == 0 {
            let ap = d.approval.as_ref().map(|a| a.to_string()).unwrap_or_default();
            let body =
                json!({"approval": ap, "decision": subject, "call": d.call.as_str(), "policy": d.policy.as_str()});
            items.push(Item {
                bit: USED,
                entry: Some(
                    NewEntry::new(EvidenceKind::Approval, &format!("approval:{ap}"), "ApprovalUse", body.to_string())
                        .at(d.at_ms),
                ),
                dedupe: format!("{subject}:approval-use"),
            });
        }
        if settled && stage & FINAL == 0 {
            let e = if !d.dispatched && stage & DISPATCHED != 0 {
                // Reserved for dispatch, then found undeliverable: nothing was sent.
                Some(NewEntry::new(
                    EvidenceKind::ObservedFact,
                    subject,
                    "DispatchNotSent",
                    json!({"decision": subject, "detail": d.reasons.last()}).to_string(),
                ))
            } else if !d.dispatched {
                None
            } else {
                match status {
                    // M3: under a declared receipt lookup a 2xx is an acknowledgement; the receipt
                    // entry is appended when the provider's own record confirms it.
                    Some(s) if ack_only && (200..300).contains(&s) => Some(NewEntry::new(
                        EvidenceKind::ObservedFact,
                        subject,
                        "ProviderAcknowledged",
                        json!({"decision": subject, "status": s, "note": "the provider accepted the request; this is not a confirmed effect until its own record (a lookup or a verified event) shows it"}).to_string(),
                    )),
                    Some(s) if (200..300).contains(&s) => Some(NewEntry::new(
                        EvidenceKind::ProviderReceipt,
                        subject,
                        "ProviderReceipt",
                        json!({"decision": subject, "status": s, "note": "the provider answered success; this is the provider's own confirmation, not the Guard's"}).to_string(),
                    )),
                    Some(s) => Some(NewEntry::new(EvidenceKind::ObservedFact, subject, "ProviderReply", json!({"decision": subject, "status": s}).to_string())),
                    None => Some(NewEntry::new(
                        EvidenceKind::ObservedFact,
                        subject,
                        "ProviderOutcomeUnknown",
                        json!({"decision": subject, "detail": d.reasons.last()}).to_string(),
                    )),
                }
            };
            items.push(Item { bit: FINAL, entry: e.map(|e| e.at(d.at_ms)), dedupe: format!("{subject}:final") });
        }
        Plan { id: d.id.to_string(), stage, items }
    }

    /// The plan's entries as outbox rows (stages with nothing to record give none).
    pub fn rows(&self, p: &Plan) -> Vec<OutboxRow> {
        p.items
            .iter()
            .filter_map(|i| {
                i.entry.as_ref().map(|e| OutboxRow { dedupe: Some(i.dedupe.clone()), entry: encode_entry(e) })
            })
            .collect()
    }

    /// The plan's entries are durably recorded (its transaction committed): remember the stages.
    pub fn applied(&self, p: &Plan) {
        let now = p.items.iter().fold(p.stage, |a, i| a | i.bit);
        self.set_stage(&p.id, p.stage, now);
    }

    fn set_stage(&self, id: &str, before: u8, now: u8) {
        if now != before {
            let mut m = self.stages.lock().unwrap_or_else(|e| e.into_inner());
            m.insert(id.to_string(), now);
            // A long-lived Guard must not keep every decision id: forget the ones that reached their
            // final entry once the map is large (a decision is saved a handful of times, close together).
            if m.len() > MAX_TRACKED {
                m.retain(|_, st| *st & FINAL == 0);
            }
        }
    }

    /// The provider's own record confirms the effect of a dispatched decision (M3): found by a
    /// receipt lookup or prompted by a verified provider event. Same subject as the decision, so
    /// the exported view joins them.
    pub fn confirmed(&self, decision: &str, via: &str, effect: &str, status: &str, at_ms: u64) -> Result<(), String> {
        self.put(
            NewEntry::new(
                EvidenceKind::ProviderReceipt,
                decision,
                "ProviderReceipt",
                json!({"decision": decision, "via": via, "provider_effect": effect, "provider_state": status,
                    "note": "confirmed by the provider's own record, not by its reply"})
                .to_string(),
            )
            .at(at_ms),
        )
    }

    /// An approval request, decision or revocation (its state is in the record).
    pub fn approval(&self, a: &ApprovalRequest) -> Result<(), String> {
        let kind = EvidenceKind::Approval;
        self.put(
            NewEntry::new(
                kind,
                &format!("approval:{}", a.id),
                "ApprovalRequest",
                String::from_utf8_lossy(&a.encode()).into_owned(),
            )
            .at(a.decided_at_ms.unwrap_or(a.requested_at_ms)),
        )
    }

    pub fn bypass(&self, b: &BypassRecord) -> Result<(), String> {
        self.put(
            NewEntry::new(
                EvidenceKind::ObservedFact,
                &format!("bypass:{}", b.id),
                "Bypass",
                String::from_utf8_lossy(&b.encode()).into_owned(),
            )
            .at(b.at_ms),
        )
    }

    /// The rules in force under a policy: which decide, which only watch and
    /// which the Guard cannot decide on one call.
    pub fn scope(&self, digest: &str, b: &PolicyBundle, mode: GuardMode, at_ms: u64) -> Result<(), String> {
        let rules: Vec<_> = b
            .rules
            .iter()
            .map(|r| json!({"id": r.rule.id.as_str(), "digest": r.rule.digest.as_str(), "activation": r.activation.as_str(), "binding": "supported"}))
            .collect();
        let body = json!({"policy": digest, "version": b.version, "name": b.name.as_str(), "mode": mode.as_str(), "rules": rules, "unsupported": b.unsupported,
            "limits": b.limits.iter().map(|l| l.id.as_str()).collect::<Vec<_>>()});
        // The exact policy (its rules with their meaning digests) is the payload: an incident can be
        // re-derived from the ledger even after the policy was replaced.
        self.put(
            NewEntry::new(EvidenceKind::ObservedFact, &format!("policy:{digest}"), "PolicyScope", body.to_string())
                .payload(b.encode())
                .at(at_ms),
        )
    }

    /// One MCP `tools/call` (ADR-0053 slice M6): the server, the tool, what Guard decided, and digests of the request
    /// and the reply. The subject is the decision's id, so the exported view joins them. `values` (the arguments and
    /// the reply) is kept only when the configuration opts in, as a payload stored apart from the chain.
    pub fn mcp_call(&self, call: &McpCall, values: Option<Vec<u8>>) -> Result<(), String> {
        let body = json!({
            "server": call.server, "tool": call.tool, "decision": call.decision, "enforced": call.enforced,
            "request_digest": call.request_digest, "reply": call.reply, "reply_digest": call.reply_digest,
            "values_recorded": values.is_some(),
            "note": "digests, not values; the values are kept only if guard.toml sets [mcp] record_values = true",
        });
        let mut e =
            NewEntry::new(EvidenceKind::ObservedFact, &call.decision_id, "McpCall", body.to_string()).at(call.at_ms);
        if let Some(v) = values {
            e = e.payload(v);
        }
        self.put(e)
    }

    /// A control-plane action (kill switch, rollout) as an observed fact.
    pub fn control(&self, what: &str, detail: serde_json::Value, at_ms: u64) -> Result<(), String> {
        self.put(
            NewEntry::new(EvidenceKind::ObservedFact, &format!("control:{what}"), "GuardControl", detail.to_string())
                .at(at_ms),
        )
    }
}
