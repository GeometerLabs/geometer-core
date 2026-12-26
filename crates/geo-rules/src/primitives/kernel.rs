//! Unified portable `AuthorityKernel` & three-stage `StageReceipt` assembler (ADR-0072 §6.7).
//!
//! # Architecture: One Deterministic Core Across Software, WASM, SDKs, and Future Silicon
//!
//! [`AuthorityKernel`] composes all seven hardware-inspired primitives into a single
//! zero-I/O, zero-async, bounded-memory state machine evaluated in strict priority order:
//!
//! 1. **Category-scoped circuit breaker** ([`CategorySwitchboard`])
//! 2. **Multi-dimensional `AuthorityLease` & vector saturating budgets** ([`lease`])
//! 3. **Input-freshness watchdogs** ([`freshness`])
//! 4. **Wire-level provenance argument pinning** ([`provenance`])
//! 5. **Statically bounded temporal sequence automaton** ([`SequenceMonitor`])
//! 6. **Simplex fallback routing** ([`simplex`]) when a trigger fires
//! 7. **Three-stage `StageReceipt`** separating Stage 1 (`observed_inputs_digest` + freshness),
//!    Stage 2 (`authorized_outcome` + lease/fallback/hardware-approval status), and Stage 3
//!    (`confirmed_effect_status`, explicitly `"not_dispatched"` or `"unconfirmed"` until
//!    reconciled independently via [`reconcile_stage_receipt`]).
//!
//! [`eval_canonical_json`] exposes a pure `bytes -> bytes` canonical JSON boundary (using
//! `geo_contracts::json`, zero external crates) so WebAssembly, Python/TS/Go SDK wrappers,
//! `geo studio`, and CLI runners execute the exact same decision semantics.

use crate::calls::lookup_arg;
use crate::primitives::automaton::{CallEvent, SequenceMonitor};
use crate::primitives::freshness::{VerifiedReadCache, check_freshness};
use crate::primitives::lease::{
    LeaseCheck, LeaseRequest, check_and_charge_lease, check_attenuation, validate_lease,
};
use crate::primitives::provenance::check_argument_provenance;
use crate::primitives::revocation::CategorySwitchboard;
use crate::primitives::simplex::select_fallback;
use crate::primitives::{PrimitiveVerdict, scalar_key_text};
use geo_contracts::json::{Json, parse as parse_json, to_canonical};
use geo_contracts::{
    AuthorityLease, Canon, CategoryRevocation, Digest, FallbackTrigger, FreshnessRule, Id,
    KernelDecision, KernelVerdict, ProvenanceRule, SequenceRule, SimplexFallback, StageReceipt,
    Value, VerifiedRead,
};
use std::collections::BTreeMap;

/// Static policy bundle loaded into an [`AuthorityKernel`].
#[derive(Debug, Clone)]
pub struct KernelPolicy {
    /// Canonical digest of the governing Charter or PolicyBundle.
    pub charter_or_policy_digest: Digest,
    pub freshness_rules: Vec<FreshnessRule>,
    pub provenance_rules: Vec<ProvenanceRule>,
    pub sequence_rules: Vec<SequenceRule>,
    pub simplex_fallbacks: Vec<SimplexFallback>,
    /// Operation -> category tags declared statically.
    pub categories: BTreeMap<String, Vec<String>>,
    /// Capacity bound for the read cache and sequence ring buffer.
    pub ring_capacity: usize,
}

impl KernelPolicy {
    pub fn new(charter_or_policy_digest: Digest) -> Self {
        Self {
            charter_or_policy_digest,
            freshness_rules: Vec::new(),
            provenance_rules: Vec::new(),
            sequence_rules: Vec::new(),
            simplex_fallbacks: Vec::new(),
            categories: BTreeMap::new(),
            ring_capacity: 512,
        }
    }
}

/// One outgoing tool/action call submitted to [`AuthorityKernel::evaluate_call`].
#[derive(Debug, Clone)]
pub struct CallInput<'a> {
    pub tenant: &'a Id,
    pub subject: &'a Id,
    pub tool: &'a Id,
    pub operation: &'a str,
    pub args: &'a BTreeMap<String, Value>,
    /// Optional lease id (e.g. from `X-Geometer-Lease`) to enforce and charge.
    pub lease_id: Option<&'a Id>,
    /// Optional resource charges for vector lease budgets (e.g. `currency_minor_units`, `llm_tokens`).
    pub charges: &'a BTreeMap<String, Value>,
    /// Optional caller/approval-pinned snapshot digest checked by `require_snapshot_match` rules.
    pub expected_snapshot: Option<&'a Digest>,
    /// Whether this call carries a verified call-bound hardware approval assertion.
    pub hardware_approval_verified: bool,
    /// Caller-supplied monotonic timestamp (`ms`).
    pub now_ms: u64,
}

/// Stateful, bounded-memory, zero-I/O portable authority kernel.
#[derive(Debug, Clone)]
pub struct AuthorityKernel {
    policy: KernelPolicy,
    leases: BTreeMap<String, AuthorityLease>,
    reads: VerifiedReadCache,
    sequence: SequenceMonitor,
    switchboard: CategorySwitchboard,
}

impl AuthorityKernel {
    /// Construct a new kernel with the given [`KernelPolicy`].
    pub fn new(policy: KernelPolicy) -> Self {
        let cap = policy.ring_capacity.max(1);
        let mut switchboard = CategorySwitchboard::new();
        for (cat, ops) in &policy.categories {
            switchboard.register_category(cat.clone(), ops);
        }
        Self {
            policy,
            leases: BTreeMap::new(),
            reads: VerifiedReadCache::with_capacity(cap),
            sequence: SequenceMonitor::with_capacity(cap),
            switchboard,
        }
    }

    /// Borrow the active policy configuration.
    pub fn policy(&self) -> &KernelPolicy {
        &self.policy
    }

    /// Register a root or attenuated child [`AuthorityLease`].
    ///
    /// When `lease.parent_lease` is `Some(parent_id)`, strictly verifies `child ⊑ parent`
    /// via [`check_attenuation`] at `now_ms` before admitting the lease.
    pub fn register_lease(&mut self, lease: AuthorityLease, now_ms: u64) -> Result<(), String> {
        validate_lease(&lease)?;
        if let Some(parent_id) = &lease.parent_lease {
            let parent = self
                .leases
                .get(parent_id.as_str())
                .ok_or_else(|| format!("parent lease {parent_id} is not registered"))?;
            check_attenuation(parent, &lease, now_ms)?;
        }
        self.leases.insert(lease.id.to_string(), lease);
        Ok(())
    }

    /// Revoke an active lease immediately at `now_ms`.
    pub fn revoke_lease(&mut self, lease_id: &str, now_ms: u64) -> Result<AuthorityLease, String> {
        let lease = self
            .leases
            .get_mut(lease_id)
            .ok_or_else(|| format!("no such lease {lease_id}"))?;
        if lease.revoked_ms.is_none() {
            lease.revoked_ms = Some(now_ms);
        }
        Ok(lease.clone())
    }

    /// Inspect a registered lease by id.
    pub fn lease(&self, lease_id: &str) -> Option<&AuthorityLease> {
        self.leases.get(lease_id)
    }

    /// Snapshot of all registered leases.
    pub fn leases(&self) -> Vec<AuthorityLease> {
        self.leases.values().cloned().collect()
    }

    /// Record an authoritative read observation (e.g. from a `2xx` read tool reply or
    /// `geometer-memory` `world` plane snapshot).
    pub fn record_verified_read(&mut self, read: VerifiedRead) {
        self.reads.record(read);
    }

    /// Record a completed call event into the bounded sequence monitor.
    pub fn record_call_event(&mut self, event: CallEvent) {
        self.sequence.record(event);
    }

    /// Apply an out-of-band category circuit-breaker transition.
    pub fn apply_category_revocation(&mut self, rev: CategoryRevocation) {
        self.switchboard.apply(rev);
    }

    /// Snapshot of current category circuit-breaker states.
    pub fn category_statuses(&self) -> Vec<CategoryRevocation> {
        self.switchboard.status()
    }

    /// Synchronize category circuit-breaker states from an authoritative durable store
    /// (SQLite / PostgreSQL) so multi-replica Guard deployments observe changes made on
    /// sibling replicas immediately.
    pub fn sync_category_revocations(&mut self, events: &[CategoryRevocation]) {
        self.switchboard.replace_states(&self.policy.categories, events);
    }

    /// Synchronize the in-memory lease snapshot from an authoritative durable store.
    pub fn replace_leases(&mut self, leases: &[AuthorityLease]) {
        self.leases.clear();
        for l in leases {
            self.leases.insert(l.id.to_string(), l.clone());
        }
    }

    /// Return all capability categories mapped to `operation` (static config + persisted switches).
    pub fn categories_for_operation(&self, operation: &str) -> Vec<String> {
        self.switchboard.categories_for_operation(operation)
    }

    /// Record a completed call into the bounded temporal sequence monitor using any configured
    /// `match_key_field` correlation key.
    pub fn record_admitted_call(
        &mut self,
        tool: &Id,
        operation: &str,
        args: &BTreeMap<String, Value>,
        now_ms: u64,
    ) {
        let corr_key = self
            .policy
            .sequence_rules
            .iter()
            .filter_map(|r| r.match_key_field.as_deref())
            .find_map(|field| lookup_arg(args, field).and_then(scalar_key_text));
        self.sequence.record(CallEvent {
            tool: tool.clone(),
            operation: operation.to_string(),
            match_key: corr_key,
            at_ms: now_ms,
        });
    }

    /// Compute the deterministic Stage-1 digest over call arguments, observed reads used,
    /// and timestamp bucket so `StageReceipt.observed_inputs_digest` is tamper-evident.
    fn observed_inputs_digest(input: &CallInput<'_>, observed_snapshots: &[Digest]) -> Digest {
        let mut m = BTreeMap::new();
        m.insert("$tool".into(), Value::Str(input.tool.to_string()));
        m.insert("$operation".into(), Value::Str(input.operation.to_string()));
        m.insert("$args".into(), Value::Map(input.args.clone()));
        if !observed_snapshots.is_empty() {
            m.insert(
                "$snapshots".into(),
                Value::List(observed_snapshots.iter().map(|d| Value::Str(d.to_string())).collect()),
            );
        }
        Digest::of(&Value::Map(m).encode())
    }

    /// Evaluate one outgoing call across all active primitives and update saturating
    /// lease budgets + sequence history when permitted.
    pub fn evaluate_call(&mut self, input: &CallInput<'_>) -> KernelDecision {
        // Clone the targeted lease (if any) up front so the closure does not borrow `self`.
        let mem_lease = input.lease_id.and_then(|lid| self.leases.get(lid.as_str()).cloned());
        let mut updated_lease_to_commit: Option<(String, AuthorityLease)> = None;
        let decision = self.evaluate_call_with_lease_checker(input, true, |lid, lreq, now_ms| {
            let Some(lease) = mem_lease.as_ref() else {
                return LeaseCheck {
                    verdict: PrimitiveVerdict::Deny(format!("unknown authority lease {lid}")),
                    budget_exhausted: false,
                    stale_context: false,
                    updated_lease: None,
                };
            };
            let check = check_and_charge_lease(lease, lreq, now_ms);
            if let Some(next) = check.updated_lease.clone() {
                updated_lease_to_commit = Some((lid.to_string(), next));
            }
            check
        });
        if decision.verdict == KernelVerdict::Allow
            && let Some((lid, next)) = updated_lease_to_commit
        {
            self.leases.insert(lid, next);
        }
        decision
    }

    /// Evaluate a proposed tool call using an external lease checker (e.g., `GuardStore` backed
    /// by SQLite or PostgreSQL for multi-replica durability).
    ///
    /// - `commit_side_effects`: when `true`, an `Allow` decision appends the call into the
    ///   bounded temporal sequence monitor immediately; pass `false` for shadow mode or
    ///   pre-admission dry runs where the durable transaction runs later.
    /// - `check_lease`: invoked ONLY if Steps 1–4 (category circuit breakers, freshness,
    ///   provenance, and sequence) all pass, guaranteeing rejected calls never inspect or
    ///   charge lease budgets.
    pub fn evaluate_call_with_lease_checker<F>(
        &mut self,
        input: &CallInput<'_>,
        commit_side_effects: bool,
        check_lease: F,
    ) -> KernelDecision
    where
        F: FnOnce(&Id, &LeaseRequest<'_>, u64) -> LeaseCheck,
    {
        let mut reasons: Vec<String> = Vec::new();
        let mut max_input_age_ms: Option<u64> = None;
        let mut freshness_ok = true;
        let mut snapshots: Vec<Digest> = Vec::new();

        let finalize = |verdict: KernelVerdict,
                        trigger: Option<FallbackTrigger>,
                        reasons: Vec<String>,
                        max_age: Option<u64>,
                        fresh_ok: bool,
                        snaps: &[Digest]|
         -> KernelDecision {
            let (final_verdict, chosen_fallback, mut final_reasons) =
                if let Some(trig) = trigger
                    && verdict != KernelVerdict::Allow
                    && let Some(m) = select_fallback(&self.policy.simplex_fallbacks, input.operation, trig)
                {
                    let mut rs = reasons;
                    rs.push(m.reason);
                    (KernelVerdict::SimplexFallback, Some(m.fallback), rs)
                } else {
                    (verdict, None, reasons)
                };
            if final_reasons.is_empty() {
                final_reasons.push(format!("permitted {}.{}: all configured primitives passed", input.tool, input.operation));
            }
            let confirmed_effect_status = match final_verdict {
                KernelVerdict::Allow => "unconfirmed".to_string(),
                _ => "not_dispatched".to_string(),
            };
            let receipt = StageReceipt {
                observed_inputs_digest: Self::observed_inputs_digest(input, snaps),
                max_input_age_ms: max_age,
                freshness_ok: fresh_ok,
                authorized_outcome: final_verdict,
                charter_or_policy_digest: self.policy.charter_or_policy_digest.clone(),
                lease_id: input.lease_id.cloned(),
                fallback_target: chosen_fallback.as_ref().map(|f| f.target.clone()),
                hardware_approval_verified: input.hardware_approval_verified,
                confirmed_effect_status,
                confirmed_receipt_digest: None,
            };
            KernelDecision {
                verdict: final_verdict,
                trigger,
                fallback: chosen_fallback,
                reasons: final_reasons,
                stage_receipt: receipt,
            }
        };

        // 1. Category-scoped circuit breaker (`RevocationController`).
        let categories = self.switchboard.categories_for_operation(input.operation);
        if let PrimitiveVerdict::Deny(why) = self.switchboard.check(input.operation, &categories) {
            reasons.push(why);
            return finalize(
                KernelVerdict::Deny,
                Some(FallbackTrigger::CategoryRevoked),
                reasons,
                max_input_age_ms,
                freshness_ok,
                &snapshots,
            );
        }

        // 2. Input-freshness watchdogs (`FreshnessMonitor`).
        for rule in &self.policy.freshness_rules {
            let check = check_freshness(
                rule,
                input.tool,
                input.operation,
                input.args,
                &self.reads,
                input.now_ms,
                input.expected_snapshot,
            );
            if let Some(age) = check.observed_age_ms {
                max_input_age_ms = Some(max_input_age_ms.map_or(age, |prev| prev.max(age)));
            }
            if let Some(snap) = check.snapshot_digest {
                snapshots.push(snap);
            }
            match check.verdict {
                PrimitiveVerdict::Allow(_) => {}
                PrimitiveVerdict::Unknown(why) => {
                    freshness_ok = false;
                    reasons.push(why);
                    return finalize(
                        KernelVerdict::Unknown,
                        Some(FallbackTrigger::StaleContext),
                        reasons,
                        max_input_age_ms,
                        freshness_ok,
                        &snapshots,
                    );
                }
                PrimitiveVerdict::Deny(why) => {
                    freshness_ok = false;
                    reasons.push(why);
                    return finalize(
                        KernelVerdict::Deny,
                        Some(FallbackTrigger::StaleContext),
                        reasons,
                        max_input_age_ms,
                        freshness_ok,
                        &snapshots,
                    );
                }
            }
        }

        // 3. Wire-level provenance & taint argument pinning (`CapabilityGate`).
        for rule in &self.policy.provenance_rules {
            let check = check_argument_provenance(
                rule,
                input.tool,
                input.operation,
                input.args,
                &self.reads,
                input.now_ms,
            );
            if let Some(age) = check.observed_age_ms {
                max_input_age_ms = Some(max_input_age_ms.map_or(age, |prev| prev.max(age)));
            }
            match check.verdict {
                PrimitiveVerdict::Allow(_) => {}
                PrimitiveVerdict::Unknown(why) => {
                    if check.stale_source {
                        freshness_ok = false;
                    }
                    let trig = if check.stale_source {
                        FallbackTrigger::StaleContext
                    } else {
                        FallbackTrigger::UnknownOutcome
                    };
                    reasons.push(why);
                    return finalize(
                        KernelVerdict::Unknown,
                        Some(trig),
                        reasons,
                        max_input_age_ms,
                        freshness_ok,
                        &snapshots,
                    );
                }
                PrimitiveVerdict::Deny(why) => {
                    reasons.push(why);
                    return finalize(
                        KernelVerdict::Deny,
                        Some(FallbackTrigger::BoundaryBreach),
                        reasons,
                        max_input_age_ms,
                        freshness_ok,
                        &snapshots,
                    );
                }
            }
        }

        // 4. Statically bounded temporal sequence monitor (`StateMonitor`).
        for rule in &self.policy.sequence_rules {
            let status = self.sequence.check(rule, input.tool, input.operation, input.args, input.now_ms);
            match status.verdict {
                PrimitiveVerdict::Allow(_) => {}
                PrimitiveVerdict::Unknown(why) => {
                    reasons.push(why);
                    return finalize(
                        KernelVerdict::Unknown,
                        Some(FallbackTrigger::UnknownOutcome),
                        reasons,
                        max_input_age_ms,
                        freshness_ok,
                        &snapshots,
                    );
                }
                PrimitiveVerdict::Deny(why) => {
                    reasons.push(why);
                    return finalize(
                        KernelVerdict::Deny,
                        Some(FallbackTrigger::BoundaryBreach),
                        reasons,
                        max_input_age_ms,
                        freshness_ok,
                        &snapshots,
                    );
                }
            }
        }

        // 5. Multi-dimensional AuthorityLease & saturating vector budgets (`LeaseTimer` + `BudgetCounter`).
        // Checked last before admission so rejected calls never consume budget capacity.
        if let Some(lid) = input.lease_id {
            let lreq = LeaseRequest {
                tenant: input.tenant,
                subject: input.subject,
                tool: input.tool,
                operation: input.operation,
                categories: &categories,
                charges: input.charges,
                observed_input_age_ms: max_input_age_ms,
            };
            let check = check_lease(lid, &lreq, input.now_ms);
            match check.verdict {
                PrimitiveVerdict::Allow(msg) => {
                    reasons.push(msg);
                }
                PrimitiveVerdict::Deny(why) => {
                    let trig = if check.budget_exhausted {
                        FallbackTrigger::BudgetExhausted
                    } else {
                        FallbackTrigger::BoundaryBreach
                    };
                    reasons.push(why);
                    return finalize(
                        KernelVerdict::Deny,
                        Some(trig),
                        reasons,
                        max_input_age_ms,
                        freshness_ok,
                        &snapshots,
                    );
                }
                PrimitiveVerdict::Unknown(why) => {
                    if check.stale_context {
                        freshness_ok = false;
                    }
                    let trig = if check.stale_context {
                        FallbackTrigger::StaleContext
                    } else {
                        FallbackTrigger::UnknownOutcome
                    };
                    reasons.push(why);
                    return finalize(
                        KernelVerdict::Unknown,
                        Some(trig),
                        reasons,
                        max_input_age_ms,
                        freshness_ok,
                        &snapshots,
                    );
                }
            }
        }

        let decision = finalize(KernelVerdict::Allow, None, reasons, max_input_age_ms, freshness_ok, &snapshots);
        if commit_side_effects {
            self.record_admitted_call(input.tool, input.operation, input.args, input.now_ms);
        }
        decision
    }
}

/// Advance Stage 3 of a [`StageReceipt`] once an independent system-of-record receipt
/// confirms (or reveals a discrepancy against) the dispatched effect.
///
/// Refuses to mark `"not_dispatched"` receipts as `"confirmed"` (a blocked call never
/// becomes a confirmed effect without a discrepancy record).
pub fn reconcile_stage_receipt(
    receipt: &StageReceipt,
    status: &str,
    confirmed_receipt_digest: Option<Digest>,
) -> Result<StageReceipt, String> {
    if !matches!(status, "confirmed" | "unconfirmed" | "discrepancy" | "not_dispatched") {
        return Err(format!("invalid confirmed_effect_status {status:?}"));
    }
    if receipt.authorized_outcome != KernelVerdict::Allow && status == "confirmed" {
        return Err("cannot mark a non-allowed decision as confirmed (record discrepancy if an out-of-band effect occurred)".into());
    }
    if status == "confirmed" && confirmed_receipt_digest.is_none() {
        return Err("status \"confirmed\" requires a confirmed_receipt_digest from the system_of_record".into());
    }
    let mut next = receipt.clone();
    next.confirmed_effect_status = status.to_string();
    next.confirmed_receipt_digest = confirmed_receipt_digest;
    Ok(next)
}

/// Portable, canonical JSON-in / JSON-out FFI/WASM entrypoint for cross-target equivalence.
///
/// Input JSON schema:
/// ```json
/// {
///   "charter_or_policy_digest": "sha256:...",
///   "freshness_rules": [...],
///   "provenance_rules": [...],
///   "sequence_rules": [...],
///   "simplex_fallbacks": [...],
///   "categories": { "money_movement": ["refund"] },
///   "category_revocations": [...],
///   "leases": [...],
///   "verified_reads": [...],
///   "prior_events": [{ "tool": "...", "operation": "...", "match_key": "...", "at_ms": "1000" }],
///   "calls": [{
///     "tenant": "...", "subject": "...", "tool": "...", "operation": "...",
///     "args": { ... }, "charges": { ... }, "lease_id": "...", "now_ms": "2000"
///   }]
/// }
/// ```
///
/// Returns canonical JSON `{"decisions": [KernelDecision, ...]}` using `geo_contracts::Canon`.
pub fn eval_canonical_json(input_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let root = parse_json(input_bytes).map_err(|e| format!("invalid kernel input JSON: {e}"))?;
    let Json::Obj(obj) = root else {
        return Err("kernel input must be a JSON object".into());
    };

    let digest = match obj.get("charter_or_policy_digest") {
        Some(j) => Digest::from_json(j, "$.charter_or_policy_digest").map_err(|e| e.to_string())?,
        None => return Err("missing charter_or_policy_digest".into()),
    };

    let mut policy = KernelPolicy::new(digest);
    if let Some(j) = obj.get("freshness_rules") {
        policy.freshness_rules = Vec::<FreshnessRule>::from_json(j, "$.freshness_rules").map_err(|e| e.to_string())?;
    }
    if let Some(j) = obj.get("provenance_rules") {
        policy.provenance_rules =
            Vec::<ProvenanceRule>::from_json(j, "$.provenance_rules").map_err(|e| e.to_string())?;
    }
    if let Some(j) = obj.get("sequence_rules") {
        policy.sequence_rules = Vec::<SequenceRule>::from_json(j, "$.sequence_rules").map_err(|e| e.to_string())?;
    }
    if let Some(j) = obj.get("simplex_fallbacks") {
        policy.simplex_fallbacks =
            Vec::<SimplexFallback>::from_json(j, "$.simplex_fallbacks").map_err(|e| e.to_string())?;
    }
    if let Some(Json::Obj(cats)) = obj.get("categories") {
        for (cat, v) in cats {
            let ops = Vec::<String>::from_json(v, &format!("$.categories.{cat}")).map_err(|e| e.to_string())?;
            policy.categories.insert(cat.clone(), ops);
        }
    }
    if let Some(j) = obj.get("ring_capacity") {
        policy.ring_capacity = u32::from_json(j, "$.ring_capacity").map_err(|e| e.to_string())? as usize;
    }

    let mut kernel = AuthorityKernel::new(policy);

    if let Some(j) = obj.get("category_revocations") {
        let revs = Vec::<CategoryRevocation>::from_json(j, "$.category_revocations").map_err(|e| e.to_string())?;
        for r in revs {
            kernel.apply_category_revocation(r);
        }
    }
    if let Some(j) = obj.get("leases") {
        let leases = Vec::<AuthorityLease>::from_json(j, "$.leases").map_err(|e| e.to_string())?;
        for l in leases {
            let ts = l.issued_ms;
            kernel.register_lease(l, ts)?;
        }
    }
    if let Some(j) = obj.get("verified_reads") {
        let reads = Vec::<VerifiedRead>::from_json(j, "$.verified_reads").map_err(|e| e.to_string())?;
        for r in reads {
            kernel.record_verified_read(r);
        }
    }
    if let Some(Json::Arr(evs)) = obj.get("prior_events") {
        for (idx, ev) in evs.iter().enumerate() {
            let Json::Obj(m) = ev else {
                return Err(format!("$.prior_events[{idx}] must be an object"));
            };
            let tool = Id::from_json(
                m.get("tool").ok_or_else(|| format!("$.prior_events[{idx}].tool missing"))?,
                &format!("$.prior_events[{idx}].tool"),
            )
            .map_err(|e| e.to_string())?;
            let operation = String::from_json(
                m.get("operation").ok_or_else(|| format!("$.prior_events[{idx}].operation missing"))?,
                &format!("$.prior_events[{idx}].operation"),
            )
            .map_err(|e| e.to_string())?;
            let match_key = match m.get("match_key") {
                Some(v) => Some(String::from_json(v, &format!("$.prior_events[{idx}].match_key")).map_err(|e| e.to_string())?),
                None => None,
            };
            let at_ms = u64::from_json(
                m.get("at_ms").ok_or_else(|| format!("$.prior_events[{idx}].at_ms missing"))?,
                &format!("$.prior_events[{idx}].at_ms"),
            )
            .map_err(|e| e.to_string())?;
            kernel.record_call_event(CallEvent { tool, operation, match_key, at_ms });
        }
    }

    let Some(Json::Arr(calls)) = obj.get("calls") else {
        return Err("missing calls array".into());
    };
    let mut decisions = Vec::with_capacity(calls.len());
    for (idx, c) in calls.iter().enumerate() {
        let Json::Obj(m) = c else {
            return Err(format!("$.calls[{idx}] must be an object"));
        };
        let p = |f: &str| format!("$.calls[{idx}].{f}");
        let tenant = Id::from_json(m.get("tenant").ok_or_else(|| format!("{} missing", p("tenant")))?, &p("tenant"))
            .map_err(|e| e.to_string())?;
        let subject =
            Id::from_json(m.get("subject").ok_or_else(|| format!("{} missing", p("subject")))?, &p("subject"))
                .map_err(|e| e.to_string())?;
        let tool = Id::from_json(m.get("tool").ok_or_else(|| format!("{} missing", p("tool")))?, &p("tool"))
            .map_err(|e| e.to_string())?;
        let operation =
            String::from_json(m.get("operation").ok_or_else(|| format!("{} missing", p("operation")))?, &p("operation"))
                .map_err(|e| e.to_string())?;
        let args = match m.get("args") {
            Some(Json::Obj(am)) => am.iter().map(|(k, v)| (k.clone(), Value::from_plain_json(v))).collect(),
            None => BTreeMap::new(),
            _ => return Err(format!("{} must be an object", p("args"))),
        };
        let charges = match m.get("charges") {
            Some(Json::Obj(cm)) => cm.iter().map(|(k, v)| (k.clone(), Value::from_plain_json(v))).collect(),
            None => BTreeMap::new(),
            _ => return Err(format!("{} must be an object", p("charges"))),
        };
        let lease_id = match m.get("lease_id") {
            Some(v) => Some(Id::from_json(v, &p("lease_id")).map_err(|e| e.to_string())?),
            None => None,
        };
        let expected_snapshot = match m.get("expected_snapshot") {
            Some(v) => Some(Digest::from_json(v, &p("expected_snapshot")).map_err(|e| e.to_string())?),
            None => None,
        };
        let hardware_approval_verified = match m.get("hardware_approval_verified") {
            Some(v) => bool::from_json(v, &p("hardware_approval_verified")).map_err(|e| e.to_string())?,
            None => false,
        };
        let now_ms = u64::from_json(m.get("now_ms").ok_or_else(|| format!("{} missing", p("now_ms")))?, &p("now_ms"))
            .map_err(|e| e.to_string())?;

        let input = CallInput {
            tenant: &tenant,
            subject: &subject,
            tool: &tool,
            operation: &operation,
            args: &args,
            lease_id: lease_id.as_ref(),
            charges: &charges,
            expected_snapshot: expected_snapshot.as_ref(),
            hardware_approval_verified,
            now_ms,
        };
        decisions.push(kernel.evaluate_call(&input).to_json());
    }

    let mut out = BTreeMap::new();
    out.insert("decisions".into(), Json::Arr(decisions));
    Ok(to_canonical(&Json::Obj(out)))
}
