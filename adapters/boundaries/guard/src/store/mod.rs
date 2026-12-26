//! The Guard's durable store, behind one trait ([`GuardStore`]) so the engine does not care which database holds
//! the state. SQLite ([`SqliteStore`]) is the only implementation; behaviour is unchanged (ADR-0052 slice 7), so a
//! shared store (Postgres) can follow without touching the engine.
//!
//! This module holds the trait and the types that cross it (`Admission`, `AdmitError`, `IntentRow`, `Facts`,
//! `StoreError`, ...). Nothing outside `store::sqlite` names a database-library type.
//!
//! Every state transition that must not race is one conditional statement or one transaction, so two agents, two
//! threads or two Guard processes on one store can never both pass on a stale read (Q59). `admit` is the single
//! admission point: fence check, kill switch, approval consumption, limit reservations, intent claim and the
//! durable dispatch record commit together or not at all.

use geo_contracts::*;
use serde_json::Value as J;
use std::collections::BTreeMap;

pub mod pg;
pub mod pg_tls;
pub mod sqlite;
pub use pg::PgStore;
pub use sqlite::{SCHEMA_VERSION, SqliteStore};

/// The SQLite store, under the name the engine, the backup code and the tests have always used.
pub type Store = SqliteStore;

/// B37 (ADR-0061): what one approver's vote does to a request that needs several approvals. Pure, so both stores
/// apply the same rule inside their own transaction. The refusals use the words a single decision uses ("is already
/// approved", "expired before it was decided"), so a client written for one approver reads them the same way; a second
/// answer from the same approver says what that approver answered.
pub(crate) fn apply_vote(a: &ApprovalRequest, v: &ApprovalVote, now_ms: u64) -> Result<ApprovalRequest, String> {
    let id = a.id.as_str();
    if a.state != ApprovalState::Pending {
        return Err(format!("approval {id} is already {}", a.state.as_str()));
    }
    if a.expires_at_ms <= now_ms {
        return Err(format!("approval {id} expired before it was decided"));
    }
    let needed = a.approvals_needed.unwrap_or(1).max(1) as usize;
    let mut votes = a.votes.clone().unwrap_or_default();
    let given = votes.iter().filter(|x| x.approve).count();
    if let Some(prev) = votes.iter().find(|x| x.approver == v.approver) {
        return Err(format!(
            "approval {id} is already {} by {}: each approver decides once ({given} of {needed} approvals so far)",
            if prev.approve { "approved" } else { "denied" },
            v.approver
        ));
    }
    votes.push(v.clone());
    let mut out = a.clone();
    out.votes = Some(votes);
    if !v.approve || given + 1 >= needed {
        out.state = if v.approve { ApprovalState::Approved } else { ApprovalState::Denied };
        out.approver = Some(v.approver.clone());
        out.decided_at_ms = Some(now_ms);
    }
    Ok(out)
}

/// The people whose approval a request rests on: every approving vote of a request that needs several, otherwise the
/// one approver recorded. Checked again when the approval is used (`recheck_authority` in each store).
pub(crate) fn approving(a: &ApprovalRequest) -> Vec<Id> {
    match &a.votes {
        Some(v) => v.iter().filter(|x| x.approve).map(|x| x.approver.clone()).collect(),
        None => a.approver.iter().cloned().collect(),
    }
}

/// Inside an admission (M4, and B37 for several approvers): may the people whose approval this rests on still give
/// it? Each of them must be in the directory (`people`, read in the admission's own transaction), not removed, with a
/// role that still covers the call, and none may be a person who asked for it; and there must still be as many of them
/// as the request needs. Escalation timing does not matter once a decision was made in time.
pub(crate) fn recheck(
    row: &ApprovalRequest,
    people: &BTreeMap<String, Option<Approver>>,
    roles: &[ApproverRole],
) -> Result<(), String> {
    let approval = row.id.as_str();
    let who = approving(row);
    if who.is_empty() {
        return Err(format!("approval {approval} has no approver recorded"));
    }
    let needed = row.approvals_needed.unwrap_or(1).max(1) as usize;
    if who.len() < needed {
        return Err(format!(
            "approval {approval} needs {needed} approvals and has {}: it was not approved by this Guard's rules",
            who.len()
        ));
    }
    let s = crate::authority::Subject {
        tenant: row.tenant.as_str(),
        tool: row.tool.as_str(),
        operation: &row.operation,
        rule: row.rule.as_ref().map(|r| r.as_str()),
        amount: row.amount.as_ref(),
    };
    let by_id: BTreeMap<&str, &ApproverRole> = roles.iter().map(|r| (r.id.as_str(), r)).collect();
    for by in &who {
        let Some(Some(ap)) = people.get(by.as_str()) else {
            return Err(format!("approval {approval} was given by {by}, who is not in the approver directory"));
        };
        if ap.disabled_ms.is_some() {
            return Err(format!("approval {approval} was given by {by}, who has since been removed as an approver"));
        }
        if !ap.roles.iter().filter_map(|r| by_id.get(r.as_str())).any(|r| crate::authority::covers(r, &s).is_ok()) {
            return Err(format!("approval {approval} was given by {by}, whose roles no longer cover this call"));
        }
        if row.requested_by.as_ref().is_some_and(|r| r.contains(by)) {
            return Err(format!("approval {approval} was given by {by}, who asked for this call"));
        }
    }
    Ok(())
}

/// Votes as the stores keep them (a JSON list in one column).
pub(crate) fn votes_text(v: &Option<Vec<ApprovalVote>>) -> Option<String> {
    v.as_ref().map(|v| {
        J::Array(
            v.iter()
                .map(|x| {
                    serde_json::json!({"approver": x.approver.as_str(), "approve": x.approve, "role": x.role.as_str(), "at_ms": x.at_ms})
                })
                .collect(),
        )
        .to_string()
    })
}

pub(crate) fn votes_from(t: Option<String>) -> Option<Vec<ApprovalVote>> {
    let j: J = serde_json::from_str(&t?).ok()?;
    j.as_array()?
        .iter()
        .map(|x| {
            Some(ApprovalVote {
                approver: Id::new(x["approver"].as_str()?).ok()?,
                approve: x["approve"].as_bool()?,
                role: Id::new(x["role"].as_str()?).ok()?,
                at_ms: x["at_ms"].as_u64()?,
            })
        })
        .collect()
}

/// Ids as the stores keep them (a JSON list in one column).
pub(crate) fn ids_text(v: &Option<Vec<Id>>) -> Option<String> {
    v.as_ref().map(|v| J::Array(v.iter().map(|i| J::String(i.to_string())).collect()).to_string())
}

pub(crate) fn ids_from(t: Option<String>) -> Option<Vec<Id>> {
    let j: J = serde_json::from_str(&t?).ok()?;
    j.as_array()?.iter().map(|x| Id::new(x.as_str()?).ok()).collect()
}

/// `have` with `more` added, in order, each once; `None` when nothing is added.
pub(crate) fn with_requesters(have: &Option<Vec<Id>>, more: &[Id]) -> Option<Vec<Id>> {
    let mut out = have.clone().unwrap_or_default();
    let before = out.len();
    for m in more {
        if !out.contains(m) {
            out.push(m.clone());
        }
    }
    (out.len() > before).then_some(out)
}

type R<T> = Result<T, StoreError>;

#[derive(Debug, Clone, PartialEq)]
pub enum StoreError {
    /// The database cannot accept writes (no space, page limit).
    Full(String),
    Busy(String),
    /// The database cannot be reached (M5): an I/O failure, a file that cannot be opened.
    Unavailable(String),
    /// The database is damaged (M5): restore it from a backup.
    Corrupt(String),
    Other(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Full(m) => write!(f, "ledger full: {m}"),
            StoreError::Busy(m) => write!(f, "ledger busy: {m}"),
            StoreError::Unavailable(m) => write!(f, "store unavailable: {m}"),
            StoreError::Corrupt(m) => write!(f, "store damaged: {m}"),
            StoreError::Other(m) => write!(f, "ledger error: {m}"),
        }
    }
}

impl StoreError {
    /// The store cannot be read or written at all (as opposed to a refused or full write).
    pub fn unavailable(&self) -> bool {
        matches!(self, StoreError::Unavailable(_) | StoreError::Corrupt(_))
    }
}

/// One limit reservation to make atomically.
#[derive(Debug, Clone)]
pub struct LimitClaim {
    pub limit: Id,
    pub key: String,
    pub amount_micros: i64,
    pub cap_micros: i64,
    pub value: Value,
    pub cap: Value,
}

/// An approval to consume, with everything it is bound to.
#[derive(Debug, Clone)]
pub struct ApprovalUse {
    pub id: Id,
    pub tenant: Id,
    pub principal: Id,
    pub tool: Id,
    pub operation: String,
    pub call: Digest,
    pub policy: Digest,
}

/// What the intent row must look like when the claim is made.
#[derive(Debug, Clone, PartialEq)]
pub enum IntentExpect {
    Absent,
    /// The row is in this state with this many attempts (per-key concurrency
    /// control: a concurrent attempt that changed it makes the claim fail).
    At(IntentState, u32),
}

#[derive(Debug, Clone)]
pub struct IntentClaim {
    pub ns: String,
    pub tenant: Id,
    pub intent: Id,
    pub tool: Id,
    pub operation: String,
    pub call: Digest,
    pub expect: IntentExpect,
    /// The idempotency key the Guard sends with this attempt (M3) and its epoch.
    pub key: Option<String>,
    pub key_header: Option<String>,
    pub epoch: u32,
    /// This attempt starts a new key window (a new key, or the first attempt).
    pub fresh_window: bool,
    /// How long this attempt's lease lasts from the claim: the provider's reply time plus a margin (slice 9).
    pub lease_ms: u64,
    /// The fencing token the claim returned, filled in after admission. The attempt's owner writes with it.
    pub fence: u64,
}

/// Who is writing about an attempt (ADR-0052 slice 9). Every write also keeps its state condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Writer {
    /// The replica that holds the attempt: it passes the fence its claim returned.
    Owner(u64),
    /// Anyone else (the next caller, reconciliation): the fence they read, and the attempt's lease must have run out.
    Takeover(u64),
    /// A person resolving an intent from the admin port: the fence they read must still stand; a live lease does not
    /// stop them, because they decide with the provider's own records in front of them.
    Operator(u64),
}

impl Writer {
    pub fn fence(self) -> u64 {
        match self {
            Writer::Owner(f) | Writer::Takeover(f) | Writer::Operator(f) => f,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Writer::Owner(_) => "owner",
            Writer::Takeover(_) => "takeover",
            Writer::Operator(_) => "operator",
        }
    }
}

/// What a settle of reservations is tied to: the attempt's fence. A late writer settles nothing.
#[derive(Debug, Clone, Copy)]
pub struct FenceGuard<'a> {
    pub ns: &'a str,
    pub tenant: &'a Id,
    pub intent: &'a Id,
    pub by: Writer,
    /// The store's clock reading for this write.
    pub now_ms: u64,
}

/// What a successful admission returns.
#[derive(Debug, Clone)]
pub struct Admitted {
    pub reservations: Vec<Id>,
    /// The fence of the attempt this admission claimed, when it claimed one.
    pub fence: Option<u64>,
}

/// One evidence entry waiting for the ledger writer (ADR-0052 slice 10). `entry` is the entry's fields as JSON
/// (`evidence::encode_entry`); `dedupe` makes a repeat from another replica, or after a restart, a no-op.
#[derive(Debug, Clone, PartialEq)]
pub struct OutboxRow {
    pub dedupe: Option<String>,
    pub entry: String,
}

/// Atomic multi-dimensional AuthorityLease check and vector-budget charge executed inside
/// [`GuardStore::admit`] (ADR-0072). Commits in the same ACID transaction as the policy fence,
/// kill switch, approval consumption, limit reservations, and intent claim so concurrent replicas
/// can never double-spend a lease or charge a lease for an un-admitted call.
#[derive(Debug, Clone)]
pub struct AuthorityLeaseCharge {
    pub lease_id: Id,
    pub tenant: Id,
    pub subject: Id,
    pub tool: Id,
    pub operation: String,
    pub categories: Vec<String>,
    pub charges: BTreeMap<String, Value>,
    pub observed_input_age_ms: Option<u64>,
}

/// Pure shared helper evaluating one [`AuthorityLeaseCharge`] against a persisted lease row
/// using Layer-0 [`geo_rules::primitives::check_and_charge_lease`]. Reused by both SQLite and
/// PostgreSQL transactions so neither backend duplicates lease-scope or saturating-budget math.
pub(crate) fn evaluate_lease_charge(
    lease: Option<&AuthorityLease>,
    charge: &AuthorityLeaseCharge,
    now_ms: u64,
) -> geo_rules::primitives::LeaseCheck {
    let Some(lease) = lease else {
        return geo_rules::primitives::LeaseCheck {
            verdict: geo_rules::primitives::PrimitiveVerdict::Deny(format!(
                "unknown authority lease {}",
                charge.lease_id
            )),
            budget_exhausted: false,
            stale_context: false,
            updated_lease: None,
        };
    };
    let req = geo_rules::primitives::LeaseRequest {
        tenant: &charge.tenant,
        subject: &charge.subject,
        tool: &charge.tool,
        operation: &charge.operation,
        categories: &charge.categories,
        charges: &charge.charges,
        observed_input_age_ms: charge.observed_input_age_ms,
    };
    geo_rules::primitives::check_and_charge_lease(lease, &req, now_ms)
}

pub struct Admission<'a> {
    /// Evidence entries written in the admission's own transaction (Postgres; SQLite appends to its file ledger).
    pub outbox: Vec<OutboxRow>,
    pub decision: &'a GuardDecision,
    /// The policy generation the decision was evaluated under.
    pub generation: u64,
    pub approval: Option<ApprovalUse>,
    pub limits: Vec<LimitClaim>,
    pub intent: Option<IntentClaim>,
    /// Optional ADR-0072 AuthorityLease vector-budget charge committed atomically with admission.
    pub authority_lease: Option<AuthorityLeaseCharge>,
    pub now_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AdmitError {
    /// The policy changed (rollout, rollback, kill switch) since evaluation.
    Fenced {
        evaluated: u64,
        current: u64,
    },
    KillSwitch(String),
    ApprovalUnusable(String),
    LimitExceeded {
        limit: Id,
        key: String,
        used: i64,
        cap: i64,
        /// What the refused call would have added (millionths for a spend limit, 1 for a count limit).
        requested: i64,
    },
    IntentConflict(String),
    /// An AuthorityLease check or saturating vector-budget charge failed inside admission
    /// (e.g., revoked, expired, or exhausted by a concurrent replica).
    LeaseRejected {
        reason: String,
        budget_exhausted: bool,
        stale_context: bool,
        unknown: bool,
    },
    Store(StoreError),
}

impl From<StoreError> for AdmitError {
    fn from(e: StoreError) -> Self {
        AdmitError::Store(e)
    }
}

#[derive(Debug, Clone)]
pub struct IntentRow {
    pub record: IntentRecord,
    pub response: Option<(u16, Vec<u8>)>,
    pub updated_ms: u64,
    /// The fencing token of the latest attempt (SQLite: the number of attempts).
    pub fence: u64,
    /// When the latest attempt's lease runs out, on the store's clock; 0 when the attempt has finished.
    pub lease_until_ms: u64,
}

impl IntentRow {
    /// Whether the latest attempt is still in flight: its lease has not run out.
    pub fn lease_live(&self, now_ms: u64) -> bool {
        self.lease_until_ms > now_ms
    }
}

/// A change of an intent's provider-side facts (M3).
#[derive(Debug, Clone, Default)]
pub struct Facts<'a> {
    pub provider_effect: Option<&'a str>,
    pub effect: Option<EffectStatus>,
    pub confirmed_by: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct Active {
    pub generation: u64,
    pub digest: Digest,
    pub bundle: PolicyBundle,
    /// When this bundle was last made active.
    pub activated_ms: u64,
}

/// One page of decisions ordered by ascending store sequence number (cursor pagination).
#[derive(Debug, Clone)]
pub struct DecisionPage {
    /// `(seq, decision)` pairs strictly after the requested `after_seq`, in ascending `seq` order.
    pub decisions: Vec<(u64, GuardDecision)>,
    /// Whether more decisions exist after the last item in this page.
    pub has_more: bool,
    /// Cursor to pass as `after_seq` on the next request (last returned `seq`, or the input `after_seq` when empty).
    pub next_after_seq: u64,
}

/// What the Guard needs from its store. Every method is one atomic step of the store; none exposes a database type.
#[allow(clippy::too_many_arguments)]
pub trait GuardStore: Send + Sync {
    /// The SQLite store behind this one, for the things that only make sense for a file (backup and restore).
    /// `None` for a store that is not SQLite.
    fn sqlite(&self) -> Option<&SqliteStore>;

    /// Whether evidence goes through this store's outbox (one ledger writer drains it) instead of a local file
    /// ledger. Postgres: yes. SQLite: no.
    fn outbox_enabled(&self) -> bool {
        false
    }
    /// Append evidence entries to the outbox in one statement. Not supported by a store without one.
    fn outbox_append(&self, _tenant: &str, _rows: &[OutboxRow], _now_ms: u64) -> R<()> {
        Err(StoreError::Other("this store has no evidence outbox".into()))
    }
    /// `save_decision` and the evidence entries it implies, in one transaction where the store has an outbox.
    fn save_decision_with(
        &self,
        d: &GuardDecision,
        settled: bool,
        status: Option<u16>,
        tenant: &str,
        rows: &[OutboxRow],
        now_ms: u64,
    ) -> R<()> {
        if !rows.is_empty() {
            return Err(StoreError::Other("this store has no evidence outbox".into()));
        }
        let _ = (tenant, now_ms);
        self.save_decision(d, settled, status)
    }

    /// Test hook (M5): simulate a store that cannot be reached.
    fn simulate_unavailable(&self, on: bool);
    /// Bytes free on the store's disk.
    fn free_bytes(&self) -> Option<u64>;
    /// The schema version of this store.
    fn schema_version(&self) -> R<i64>;
    /// The highest clock reading this replica has recorded (M5, rollback detection).
    fn clock_high_water(&self) -> R<u64>;
    /// Retire a credential written in the configuration from `at_ms` on (M5 rotation without
    /// downtime: a new credential is issued first, then the configured one stops working).
    fn retire_static(&self, kind: &str, subject: &str, token_sha256: &str, at_ms: u64) -> R<()>;
    /// When a configured credential stops (or stopped) working, if it was retired.
    fn static_retired_at(&self, token_sha256: &str) -> R<Option<u64>>;
    /// End an issued credential at a time (now: revoked; later: it expires then).
    fn expire_credential(&self, id: &str, at_ms: u64) -> R<bool>;
    fn generation(&self) -> R<u64>;
    fn active(&self) -> R<Option<Active>>;
    /// The bundle history, newest first: (digest, version).
    fn history(&self) -> R<Vec<(Digest, u64, String)>>;
    /// Make a verified bundle the active policy and advance the fencing
    /// generation. A stale deployment (a version no newer than the active one
    /// that is not a rollback to a stored bundle) is refused.
    fn activate(&self, bundle: &PolicyBundle, action: &str, now_ms: u64) -> R<(u64, Digest)>;
    fn bundle_bytes(&self, d: &Digest) -> R<Option<Vec<u8>>>;
    fn kill(&self) -> R<(bool, String)>;
    /// Engage or release the kill switch. Both advance the generation, so a
    /// call evaluated before the change cannot be admitted after it.
    fn set_kill(&self, on: bool, reason: &str, now_ms: u64) -> R<u64>;
    /// Insert or replace a decision (a decision is rewritten as its dispatch
    /// and settlement progress).
    fn save_decision(&self, d: &GuardDecision, settled: bool, status: Option<u16>) -> R<()>;
    fn decisions(&self, limit: usize) -> R<Vec<GuardDecision>>;
    /// Cursor-based pagination: decisions strictly after `after_seq` in ascending sequence order, up to `limit` rows.
    fn decisions_after(&self, after_seq: u64, limit: usize) -> R<DecisionPage>;
    fn decision(&self, id: &str) -> R<Option<GuardDecision>>;
    fn count_decisions(&self) -> R<u64>;
    /// Decisions dispatched and not yet settled: effects the Guard sent whose
    /// outcome it has not recorded (in flight, or lost in a crash).
    fn in_flight(&self) -> R<Vec<GuardDecision>>;
    /// A pending approval for exactly this call, principal, tenant and policy
    /// (one per call: repeating a held call finds it again).
    fn pending_for(
        &self,
        tenant: &Id,
        principal: &Id,
        call: &Digest,
        policy: &Digest,
        now_ms: u64,
    ) -> R<Option<ApprovalRequest>>;
    /// The owner's decision of 12 Nov 2026 (ADR-0061, addendum): the newest request for exactly this call (tenant, principal and
    /// call digest, whatever the policy) that a person DENIED after `since_ms`. Guard refuses the identical call while one is
    /// found, instead of opening a new request that would ask the person again. A denied request is never rewritten or pruned, so
    /// this holds across restarts.
    fn denied_since(&self, tenant: &Id, principal: &Id, call: &Digest, since_ms: u64) -> R<Option<ApprovalRequest>>;
    /// An approved, unexpired, unconsumed approval for exactly this call.
    fn usable_approval(
        &self,
        tenant: &Id,
        principal: &Id,
        call: &Digest,
        policy: &Digest,
        now_ms: u64,
    ) -> R<Option<ApprovalRequest>>;
    /// Record a new approval request; `chain` is its escalation chain (M4), starting with the role
    /// it is assigned to.
    fn create_approval(&self, a: &ApprovalRequest, chain: &[Id]) -> R<()>;
    /// The escalation chain of an approval (empty for one made before roles existed).
    fn approval_chain(&self, id: &str) -> R<Vec<Id>>;
    /// Move a pending approval to the next role of its chain (time-based escalation).
    fn escalate(&self, id: &str, to: &Id, now_ms: u64) -> R<bool>;
    fn approval(&self, id: &str) -> R<Option<ApprovalRequest>>;
    fn approvals(&self, state: Option<&str>, limit: usize) -> R<Vec<ApprovalRequest>>;
    /// Approve or deny a pending, unexpired approval. One conditional update:
    /// only `pending` moves, so a second decision (or a decision after expiry,
    /// revocation or consumption) changes nothing and reports why.
    fn decide(&self, id: &str, approve: bool, approver: &Id, now_ms: u64) -> R<Result<ApprovalRequest, String>>;
    /// B37 (ADR-0061): one approver's own decision on a pending request that needs several approvals
    /// ([`apply_vote`], read and written in one transaction). An approve that completes the number the request needs
    /// approves it; any deny denies it; anything else leaves it pending with the vote recorded.
    fn vote(&self, id: &str, vote: &ApprovalVote, now_ms: u64) -> R<Result<ApprovalRequest, String>>;
    /// B37: add people the agent says asked for this call to a pending request (none of them may decide it). A
    /// request that is no longer pending is left as it is.
    fn add_requesters(&self, id: &str, who: &[Id]) -> R<()>;
    /// Revoke an approval that has not been consumed.
    fn revoke(&self, id: &str, approver: &Id, now_ms: u64) -> R<Result<ApprovalRequest, String>>;
    /// The one admission point (see the module docs). On success the decision
    /// is durably recorded as dispatched-and-unsettled, approvals are
    /// consumed, limits reserved and the intent claimed; on any error nothing
    /// changed.
    fn admit(&self, a: &Admission<'_>) -> Result<Admitted, AdmitError>;
    /// Settle a decision's reservations: committed keeps the capacity,
    /// released returns it (only ever from `reserved`, once), unknown keeps it
    /// held until reconciliation.
    /// With a `guard`, the settle happens only if the writer's fence still stands (a late writer changes nothing and is
    /// recorded as a fenced late write).
    fn settle_reservations(&self, decision: &str, to: ReservationState, guard: Option<FenceGuard<'_>>) -> R<()>;
    fn usage(&self, key: &str) -> R<i64>;
    /// Shadow accounting (never touches enforcement usage): add and report
    /// whether the total is over the cap.
    fn shadow_add(&self, key: &str, amount: i64, cap: i64) -> R<(i64, bool)>;
    fn reservations(&self, decision: &str) -> R<Vec<Reservation>>;
    fn intent(&self, ns: &str, tenant: &Id, intent: &Id) -> R<Option<IntentRow>>;
    /// The intent whose provider record has this id (a provider event names the record).
    fn intent_by_effect(&self, ns: &str, effect: &str) -> R<Option<IntentRow>>;
    /// Enforced intents whose outcome is uncertain or only acknowledged, last changed at or
    /// before `cutoff_ms` (younger ones may still be in flight).
    fn intents_to_reconcile(&self, cutoff_ms: u64, limit: usize) -> R<Vec<IntentRow>>;
    /// Like [`GuardStore::intents_to_reconcile`], and takes a short reconcile lease on each row it returns, so that
    /// replicas reconciling at the same time look each intent up once. Rows whose attempt lease is still live are not
    /// returned.
    fn claim_for_reconcile(&self, now_ms: u64, cutoff_ms: u64, limit: usize, lease_ms: u64) -> R<Vec<IntentRow>>;
    /// Writes that were refused because the writer's fence was out of date or the attempt's lease was still live.
    fn fenced_writes(&self, limit: usize) -> R<Vec<J>>;
    /// Record a provider event id; false when it was already processed (a duplicate delivery).
    fn record_provider_event(&self, id: &str, kind: &str, now_ms: u64, effect: Option<&str>, outcome: &str) -> R<bool>;
    /// Remember the nonce of a signed notification. Returns false when this approver already used it (a replay).
    /// Nonces older than `keep_ms` are forgotten: a notification that old is refused by its timestamp anyway.
    fn use_notify_nonce(&self, approver: &str, nonce: &str, at_ms: u64, now_ms: u64, keep_ms: u64) -> R<bool>;
    fn set_provider_event_outcome(&self, id: &str, outcome: &str) -> R<()>;
    fn provider_events(&self, limit: usize) -> R<Vec<J>>;
    fn intents(&self, ns: &str, limit: usize) -> R<Vec<IntentRecord>>;
    /// Move an intent to a new state with a conditional update on its current
    /// state (`from`), recording what the provider did when known.
    fn intent_transition(
        &self,
        ns: &str,
        tenant: &Id,
        intent: &Id,
        from: &[IntentState],
        to: IntentState,
        provider_effect: Option<&str>,
        detail: &str,
        response: Option<(u16, &[u8])>,
        by: Writer,
        now_ms: u64,
    ) -> R<bool>;
    /// Like [`SqliteStore::intent_transition`], also recording what the provider's own record shows
    /// and how that was established (M3).
    fn intent_settle(
        &self,
        ns: &str,
        tenant: &Id,
        intent: &Id,
        from: &[IntentState],
        to: IntentState,
        facts: Facts<'_>,
        detail: &str,
        response: Option<(u16, &[u8])>,
        by: Writer,
        now_ms: u64,
    ) -> R<bool>;
    /// Shadow bookkeeping of an intent (never enforcement state): claim it
    /// once so a second shadow call of the same intent is a would-deny.
    fn shadow_claim_intent(&self, i: &IntentClaim, decision: &Id, now_ms: u64) -> R<bool>;
    fn record_bypass(&self, b: &BypassRecord) -> R<()>;
    fn bypasses(&self, limit: usize) -> R<Vec<BypassRecord>>;
    /// Add or replace a role (`source`: config or admin).
    fn put_role(&self, r: &ApproverRole, source: &str) -> R<()>;
    fn roles(&self) -> R<Vec<ApproverRole>>;
    fn put_approver(&self, a: &Approver, source: &str) -> R<()>;
    fn approver(&self, id: &str) -> R<Option<Approver>>;
    fn approvers(&self) -> R<Vec<Approver>>;
    /// Remove an approver: their past approvals are not used any more.
    fn disable_approver(&self, id: &str, now_ms: u64) -> R<Option<Approver>>;
    fn add_credential(&self, c: &GuardCredential, token_sha256: &str) -> R<()>;
    /// The credential with this token hash, whether or not it is still valid.
    fn credential_by_hash(&self, h: &str) -> R<Option<GuardCredential>>;
    fn credentials(&self) -> R<Vec<GuardCredential>>;
    fn revoke_credential(&self, id: &str, now_ms: u64) -> R<bool>;
    /// Stop or allow one agent's new calls (M4, the per-agent kill switch).
    fn set_agent_kill(&self, agent: &str, on: bool, reason: &str, by: &str, now_ms: u64) -> R<()>;
    fn agent_stopped(&self, agent: &str) -> R<Option<String>>;
    fn agent_kills(&self) -> R<Vec<J>>;
    fn add_exception(&self, e: &PolicyException) -> R<()>;
    fn exceptions(&self) -> R<Vec<PolicyException>>;
    /// Exceptions for one rule that have not ended or been revoked.
    fn live_exceptions(&self, tenant: &str, rule: &str, now_ms: u64) -> R<Vec<PolicyException>>;
    fn revoke_exception(&self, id: &str, by: &Id, now_ms: u64) -> R<Option<PolicyException>>;
    fn set_tool_list_unverified(&self, on: bool) -> R<()>;
    fn tool_list_unverified(&self) -> R<bool>;
    /// Record a definition seen for a tool. Returns the pin when this sighting is a new change
    /// (calls are now held); `None` when it is the pinned definition, a change already recorded,
    /// or the first sighting (pinned as unreviewed).
    fn pin_seen(
        &self,
        tool: &Id,
        name: &str,
        source: &str,
        digest: &Digest,
        def: &J,
        now_ms: u64,
    ) -> R<Option<ToolPin>>;
    fn tool_pin(&self, name: &str) -> R<Option<ToolPin>>;
    fn tool_pins(&self) -> R<Vec<ToolPin>>;
    fn tool_def(&self, d: &Digest) -> R<Option<J>>;
    /// A person accepts the tool's current (or changed) definition, or refuses it.
    fn review_pin(&self, name: &str, accept: bool, by: &Id, now_ms: u64) -> R<Result<ToolPin, String>>;
    /// Row counts for status.
    fn counts(&self) -> R<BTreeMap<String, u64>>;

    // ---------------------------------------------------------------- ADR-0072 durable primitives

    /// Durably register a root or strictly attenuated child [`AuthorityLease`] inside a single
    /// transaction. Rejects duplicate lease ids (preventing budget-counter reset attacks) and
    /// verifies `child ⊑ parent` against the committed parent row.
    fn register_authority_lease(&self, lease: &AuthorityLease, now_ms: u64) -> R<Result<(), String>>;
    /// Read one persisted [`AuthorityLease`] by id.
    fn authority_lease(&self, id: &str) -> R<Option<AuthorityLease>>;
    /// List all persisted [`AuthorityLease`] records ordered by id.
    fn authority_leases(&self) -> R<Vec<AuthorityLease>>;
    /// Durably revoke an [`AuthorityLease`] at `now_ms`.
    fn revoke_authority_lease(&self, id: &str, now_ms: u64) -> R<Result<AuthorityLease, String>>;
    /// Check (and optionally commit when `commit == true`) an [`AuthorityLeaseCharge`] against the
    /// durable lease row inside a write-locked transaction. Used for shadow/dry-run evaluation and
    /// standalone atomic budget tests.
    fn check_or_charge_authority_lease(
        &self,
        charge: &AuthorityLeaseCharge,
        now_ms: u64,
        commit: bool,
    ) -> R<geo_rules::primitives::LeaseCheck>;
    /// Durably persist an out-of-band [`CategoryRevocation`] circuit-breaker state so paused
    /// categories survive restarts and apply across shared-store replicas.
    fn set_category_revocation(&self, rev: &CategoryRevocation) -> R<()>;
    /// Read all persisted [`CategoryRevocation`] circuit-breaker states ordered by category.
    fn category_revocations(&self) -> R<Vec<CategoryRevocation>>;
    /// Durably record a cryptographically verified [`HardwareApprovalAssertion`] for an approval
    /// request so hardware-signed approvals survive Guard restarts and work across replicas.
    fn record_hardware_approval(
        &self,
        approval_id: &str,
        assertion: &HardwareApprovalAssertion,
        verified_ms: u64,
    ) -> R<()>;
    /// Check whether `approval_id` carries a persisted, verified hardware approval assertion.
    fn has_hardware_approval(&self, approval_id: &str) -> R<bool>;
}
