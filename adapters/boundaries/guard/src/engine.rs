//! The Guard engine: authenticate, classify, decide, admit durably, dispatch
//! once, settle (architecture §19.2).
//!
//! Shadow and enforce run the same decision on the same bundle and call; they
//! differ only in what is done with the outcome. Shadow forwards the original
//! request exactly once, writes no enforcement state (no approval, reservation
//! or intent claim; limits and intents are counted in a separate shadow
//! namespace so a would-deny is accurate) and never claims prevention.
//! Enforce refuses or holds before dispatch; an enforced refusal or hold has
//! no dispatch.

use crate::config::{Agent, Config};
use crate::store::*;
use crate::util::{self, Clock, id};
use geo_contracts::*;
use geo_gateway::http::{self, Request, Response, header, json_response};
use geo_rules::calls::{self, CallDecision};
use geo_rules::guard as policy;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

// ------------------------------------------------------------ evaluation

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dec {
    Allow,
    Deny,
    Hold,
    NotApplicable,
    Unknown,
}

impl Dec {
    pub fn as_str(self) -> &'static str {
        match self {
            Dec::Allow => "allow",
            Dec::Deny => "deny",
            Dec::Hold => "hold",
            Dec::NotApplicable => "not_applicable",
            Dec::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Eval {
    pub rule: Id,
    pub digest: Digest,
    pub decision: Dec,
    pub reason: String,
}

pub struct CallCtx<'a> {
    pub tool: &'a Id,
    pub operation: &'a str,
    /// Arguments as evaluated (the approval field carries the approval the
    /// Guard located for this exact call, if any).
    pub args: &'a BTreeMap<String, Value>,
    pub principal: &'a PrincipalContext,
}

/// Decides one call against a bundle's rules. The default implementation is
/// [`RuleEvaluator`]; tests substitute slow or failing ones to exercise the
/// declared fail policies.
pub trait Evaluator: Send + Sync {
    fn evaluate(&self, bundle: &PolicyBundle, call: &CallCtx<'_>, approvals: &[Approval]) -> Vec<Eval>;
}

/// Unit map key carrying `"string"` wire-encoding on a `call_bound_approval` rule (D81).
pub const STRING_ENCODING_UNIT_KEY: &str = "__encoding";
/// Prefix on `GuardLimit::amount_field` declaring `"encoding": "string"` on a `spend` limit (D81).
pub const STRING_AMOUNT_PREFIX: &str = "string:";

/// Whether a rule declares `"encoding": "string"` (D81).
pub fn rule_requires_string_encoding(r: &RuleVersion) -> bool {
    r.meaning.units.get(STRING_ENCODING_UNIT_KEY).map(String::as_str) == Some(calls::ENCODING_STRING)
}

/// Split a `GuardLimit::amount_field` into `(field_path, requires_string_encoding)`.
pub fn parse_limit_amount_field(raw: &str) -> (&str, bool) {
    match raw.strip_prefix(STRING_AMOUNT_PREFIX) {
        Some(f) => (f, true),
        None => (raw, false),
    }
}

/// Look up an argument by flat name or dotted path (`amount.value`), re-exported
/// directly from Layer-0 `geo_rules::calls::lookup_arg` (zero duplicated traversal logic).
pub use geo_rules::calls::lookup_arg;

fn exact_number_value(v: &Value) -> Option<Value> {
    match v {
        Value::Int(_) | Value::Dec(_) => Some(v.clone()),
        Value::Str(s) if geo_contracts::value::valid_dec_text(s) => Some(Value::Dec(s.clone())),
        Value::Str(s) if geo_contracts::value::valid_int_text(s) => Some(Value::Int(s.clone())),
        _ => None,
    }
}

fn string_encoding_problem(field: &str, raw: &Value) -> Option<String> {
    match raw {
        Value::Str(s) if geo_contracts::value::valid_int_text(s) || geo_contracts::value::valid_dec_text(s) => None,
        Value::Str(s) => Some(format!(
            "{field} {:?} is not a number written plainly (digits, an optional leading minus, an optional decimal point; no plus sign, leading zero, space or exponent)",
            s
        )),
        Value::Int(n) | Value::Dec(n) => Some(format!(
            "{field} {n} is a JSON number, but the rule declares that this provider takes it as text (\"encoding\": \"string\"), so a number may be read another way"
        )),
        _ => None,
    }
}

fn eval_call_bound_approval(
    r: &RuleVersion,
    call: &CallCtx<'_>,
    approvals: &[Approval],
) -> Option<(Dec, String)> {
    let RuleBody::CallBoundApproval { tool: t, operation: o, amount_field, threshold, approval_field } = &r.meaning.body
    else {
        return None;
    };
    if t != call.tool || o != call.operation {
        return Some((Dec::NotApplicable, format!("not {t}.{o}")));
    }
    if r.meaning
        .unless
        .iter()
        .any(|c| lookup_arg(call.args, &c.column).is_some_and(|v| !matches!(v, Value::Absent) && *v == c.equals))
    {
        return Some((Dec::NotApplicable, "exempt by an unless condition".into()));
    }
    let Some(raw) = lookup_arg(call.args, amount_field).filter(|v| !matches!(v, Value::Absent | Value::Null)) else {
        return Some((Dec::Unknown, format!("cannot decide: no {amount_field} in the call")));
    };
    if rule_requires_string_encoding(r)
        && let Some(why) = string_encoding_problem(amount_field, raw)
    {
        return Some((Dec::Deny, why));
    }
    let amount = exact_number_value(raw).unwrap_or_else(|| raw.clone());
    match geo_contracts::value::compare_numeric(&amount, threshold) {
        None => {
            return Some((Dec::Unknown, format!("cannot decide: {amount_field} is not comparable with the threshold")));
        }
        Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal) => {
            return Some((Dec::NotApplicable, format!("{amount_field} within the threshold")));
        }
        Some(std::cmp::Ordering::Greater) => {}
    }
    if approvals.is_empty() {
        return Some((Dec::Hold, "above the threshold: a person must approve this exact call".into()));
    }
    let Some(Value::Str(aid)) = call.args.get(approval_field) else {
        return Some((Dec::Deny, format!("above the threshold without {approval_field}")));
    };
    let Some(a) =
        approvals.iter().find(|a| a.id.as_str() == aid && &a.tool == call.tool && a.operation == call.operation)
    else {
        return Some((Dec::Deny, format!("approval {aid} was not issued by the approval authority")));
    };
    if a.call != calls::call_digest(call.tool, call.operation, call.args, approval_field) {
        return Some((Dec::Deny, format!("approval {aid} was for a different call")));
    }
    Some((Dec::Allow, format!("approved by {} for this exact call", a.approver)))
}

/// The shared rule semantics (`geo_rules::calls::decide_call`), applied to
/// every per-call rule of the bundle, after the Guard's own check that a bounded
/// number is written as its rule declares (`geo_rules::calls::wire_number_problem`).
pub struct RuleEvaluator;

impl Evaluator for RuleEvaluator {
    fn evaluate(&self, bundle: &PolicyBundle, call: &CallCtx<'_>, approvals: &[Approval]) -> Vec<Eval> {
        let mut out = vec![];
        for br in &bundle.rules {
            let r = &br.rule;
            if !calls::per_call(&r.meaning.body) {
                continue;
            }
            let (decision, reason) = if let Some(res) = eval_call_bound_approval(r, call, approvals) {
                res
            } else if let Some(why) =
                calls::wire_number_problem(&r.meaning.body, &r.meaning.unless, call.tool, call.operation, call.args)
            {
                // ADR-0060: a bounded number must be written the way the rule declares before its value is judged.
                (Dec::Deny, why)
            } else {
                match calls::decide_call(
                    &r.meaning.body,
                    &r.meaning.unless,
                    call.tool,
                    call.operation,
                    call.args,
                    approvals,
                    &[],
                ) {
                    CallDecision::NotApplicable(w) => (Dec::NotApplicable, w),
                    CallDecision::Permit(w) => (Dec::Allow, w),
                    CallDecision::Deny(w) => (Dec::Deny, w),
                    // Missing evidence is never a pass.
                    CallDecision::Unknown(w) => (Dec::Unknown, format!("cannot decide: {w}")),
                }
            };
            out.push(Eval { rule: r.id.clone(), digest: r.digest.clone(), decision, reason });
        }
        out
    }
}

// ----------------------------------------------------------------- guard

pub struct Guard {
    /// The configuration in force (ADR-0052 slice 4): a snapshot that a reload swaps. Take one with [`Guard::cfg`] per
    /// call; the settings a reload cannot change are the same in every snapshot.
    pub(crate) cfg: RwLock<Arc<Config>>,
    /// Where the configuration was read from, for a reload (SIGHUP, `POST /admin/reload`).
    pub(crate) config_path: Mutex<Option<std::path::PathBuf>>,
    pub(crate) reload_lock: Mutex<()>,
    /// Metrics and the decision log (ADR-0052 slice 5).
    pub telemetry: crate::telemetry::Telemetry,
    pub store: Arc<dyn GuardStore>,
    pub clock: Clock,
    pub mode: GuardMode,
    evaluator: Arc<dyn Evaluator>,
    session: Id,
    seq: AtomicU64,
    fallback: Mutex<()>,
    /// Automatic evidence (R16): a sequenced ledger next to the store.
    pub evidence: crate::evidence::Recorder,
    /// How the provider is reached: plain HTTP, or TLS with certificate checks and an optional
    /// public-key pin (M3).
    pub upstream: crate::upstream::SharedUpstream,
    /// The last policy read from the store (M5): its fail policy still applies when the store
    /// cannot be reached.
    last_active: Mutex<Option<Active>>,
    /// The highest clock reading seen (M5): from the store at start, then every call.
    pub(crate) clock_hw: AtomicU64,
    /// The latest difference between the provider's clock (its Date header) and this Guard's (M5).
    pub provider_skew_ms: std::sync::atomic::AtomicI64,
    /// What the last run of the tripwires found (`selfcheck`): while it failed, this Guard is not ready and (enforcing)
    /// refuses every call.
    pub(crate) selfcheck: RwLock<crate::selfcheck::State>,
    /// Held for the whole of one run of the tripwires.
    pub(crate) selfcheck_run: Mutex<()>,
    /// Set when the process was told to stop and is draining (D68): `/admin/status` reports it, so `geo guard start`
    /// does not count a Guard that is about to exit as running.
    pub stopping: std::sync::atomic::AtomicBool,
    /// The licence lease this Guard holds (plan B13, ADR-0062; `licence`): replaced whole by a read of the files.
    pub(crate) licence: RwLock<Arc<crate::licence::Held>>,
    /// Held for one read of the licence files.
    pub(crate) licence_read: Mutex<()>,
    /// The shop's standing as last recorded, so each change is recorded once.
    pub(crate) licence_label: Mutex<Option<&'static str>>,
    /// ADR-0072: portable Layer-0 authority kernel enforcing multi-dimensional leases,
    /// freshness watchdogs, wire-level provenance argument pinning, bounded sequence
    /// automata, Simplex fallbacks, and category-scoped circuit breakers. Durable leases,
    /// category switches, and verified hardware approvals are persisted in `self.store`.
    pub(crate) primitives: Mutex<geo_rules::primitives::AuthorityKernel>,
}

thread_local! {
    /// The decision this thread saved last while handling one request: what `record_mcp_call` reads afterwards.
    static LAST_DECISION: std::cell::RefCell<Option<(GuardDecision, bool, Option<u16>)>> = const { std::cell::RefCell::new(None) };
}

enum Kind {
    Rest {
        op: String,
    },
    Mcp {
        op: String,
        /// The MCP tool name (its definition is pinned, M3).
        name: String,
        rpc_id: Option<J>,
    },
    /// MCP session messages (initialize, tools/list, notifications, ping) and
    /// the transport's stream and session requests: not tool calls.
    /// `tools_list`: the reply carries tool definitions to pin.
    Plumbing {
        tools_list: bool,
    },
    /// A route the bundle does not cover; `mcp` carries the JSON-RPC id.
    Unlisted {
        what: String,
        rpc_id: Option<J>,
    },
}

/// What to do with a call after deciding.
struct Verdict {
    outcome: GuardOutcome,
    reasons: Vec<String>,
    evals: Vec<Eval>,
    fail: Option<(FailCause, FailAction)>,
    approval: Option<ApprovalUse>,
    limits: Vec<LimitClaim>,
    shadow_limit_over: Vec<String>,
    intent: IntentPlan,
    /// A finer reason for a refusal (`reason_code`) and its `detail`, when there is one: a call that names a request a person
    /// denied gets [`DENIED_BY_APPROVER`].
    coded: Option<(&'static str, J)>,
}

/// The owner's decision of 12 Nov 2026 (ADR-0061, addendum): for this long after a person denies a held call, the identical call
/// (same tenant, principal and call digest) is refused at once instead of opening a new request. Before it, a builder's agent learned
/// of a no by sending the same call again, and Guard asked the owner again minutes later.
pub const DENIED_REPEAT_MS: u64 = 24 * 3_600_000;

/// The `reason_code` of that refusal (HTTP 403, `code: refused_by_policy`, `retry: no`), and of a call that names a denied request.
pub const DENIED_BY_APPROVER: &str = "denied_by_approver";

/// What became of a held call: a request a person is asked about, or a refusal because a person already said no to this exact call.
enum HoldResult {
    /// The pending request for this exact call, or a new one.
    Asked(ApprovalRequest),
    /// A person denied this exact call less than [`DENIED_REPEAT_MS`] ago: nothing new was opened, and nobody is asked.
    DeniedRecently(ApprovalRequest),
}

/// The words and the `detail` of a refusal because a person said no to this exact call. `until_ms` is when the identical call opens
/// a new request again. The words never start with a rule id and never speak of running out, so a client that reads the reason (the
/// agents' runtime does) cannot take it for a rule's refusal or an approval that ran out.
fn denied_reply(no: &ApprovalRequest) -> (String, J) {
    let at = no.decided_at_ms.unwrap_or(no.requested_at_ms);
    let why = format!(
        "the person asked to approve this exact call said no (approval {}): it is refused without asking anyone again for 24 hours after the no; a call with other arguments is a new request",
        no.id
    );
    (
        why,
        json!({"approval": no.id.as_str(), "status": "denied", "denied_at_ms": at, "until_ms": at.saturating_add(DENIED_REPEAT_MS)}),
    )
}

pub(crate) enum IntentPlan {
    None,
    Claim(IntentClaim),
    /// Answer from the record without dispatching (a confirmed or reconciled intent).
    Replay {
        status: u16,
        body: Vec<u8>,
        why: String,
    },
    /// The identical call again for an intent that is settled as done, with no provider success reply to replay (a person
    /// resolved it as `happened`, or the only recorded reply is the provider's 5xx): nothing is sent, and the agent gets
    /// a 409 `conflict` whose `reason_code` is `already_done` and whose `detail` says who settled it.
    AlreadyDone {
        why: String,
        detail: J,
    },
    Refuse(GuardOutcome, String),
}

#[derive(Debug)]
enum Dispatch {
    /// A streaming reply, passed on as it is produced and settled when it ends (slice 14).
    Stream(crate::transport::client::StreamHead),
    NotSent(String),
    Unknown(String),
    Reply(http::Relayed),
}

/// The margin added to the provider's reply time to make an attempt's lease (slice 9).
const LEASE_MARGIN_MS: u64 = 100;

/// An attempt's owner settling reservations: tied to the fence its claim returned.
fn owner_guard<'a>(ns: &'a str, c: &'a IntentClaim, now_ms: u64) -> FenceGuard<'a> {
    FenceGuard { ns, tenant: &c.tenant, intent: &c.intent, by: Writer::Owner(c.fence), now_ms }
}

impl Guard {
    /// Open the store, load and verify the configured bundle and make it
    /// active (a newer version than the stored active policy; otherwise the
    /// stored policy stays: an older file never rolls a deployment back).
    pub fn new(cfg: Config, clock: Clock, evaluator: Option<Arc<dyn Evaluator>>) -> Result<Arc<Guard>, String> {
        let log_json = cfg.log_format.as_deref() == Some("json");
        let mode = if cfg.mode == "enforce" { GuardMode::Enforce } else { GuardMode::Shadow };
        let mut clock = clock;
        let store: Arc<dyn GuardStore> = match &cfg.database_url {
            // The shared store (slice 8). Its clock is the database's (slice 8a): this machine's clock, moved by the
            // measured offset, so expiries, windows and leases compare on one clock across replicas.
            Some(url) => {
                let pg = Arc::new(
                    crate::store::PgStore::open(
                        url,
                        &crate::store::pg::PgOptions {
                            statement_timeout_ms: cfg.statement_timeout_ms.unwrap_or(2_000),
                            pool_size: (cfg.max_in_flight.unwrap_or(256) as usize).clamp(4, 32),
                        },
                    )
                    .map_err(|e| e.to_string())?,
                );
                if cfg.time_source.as_deref() != Some("local") {
                    clock = pg.disciplined_clock(clock, std::time::Duration::from_secs(10));
                }
                pg
            }
            None => Arc::new(
                SqliteStore::open(&cfg.state, cfg.max_page_count)
                    .map_err(|e| e.to_string())?
                    .for_replica(cfg.replica_id.as_deref()),
            ),
        };
        let upstream = Self::build_upstream(&cfg)?;
        let (cfg_state, cfg_tenant) = (cfg.state.clone(), cfg.tenant.clone());
        // Slice 10: on a shared store the evidence goes through its outbox to the one ledger writer; no replica opens
        // a ledger of its own.
        let evidence = if store.outbox_enabled() {
            crate::evidence::Recorder::open_outbox(store.clone(), &cfg_tenant)
        } else {
            crate::evidence::Recorder::open(&cfg_state, &cfg_tenant)
        };
        let init_tool = id(cfg.tool.clone());
        let init_kernel_policy = crate::primitives::build_kernel_policy(
            &init_tool,
            Digest::of(b"initializing"),
            &cfg.primitives,
        )?;
        let g = Guard {
            session: id(format!("{}-{}", cfg.deployment, util::random_hex(16))),
            cfg: RwLock::new(Arc::new(cfg)),
            config_path: Mutex::new(None),
            reload_lock: Mutex::new(()),
            telemetry: crate::telemetry::Telemetry::new(log_json),
            store,
            clock,
            mode,
            evaluator: evaluator.unwrap_or_else(|| Arc::new(RuleEvaluator)),
            seq: AtomicU64::new(0),
            fallback: Mutex::new(()),
            evidence,
            upstream: crate::upstream::SharedUpstream::new(upstream),
            last_active: Mutex::new(None),
            clock_hw: AtomicU64::new(0),
            provider_skew_ms: std::sync::atomic::AtomicI64::new(0),
            selfcheck: RwLock::new(Default::default()),
            selfcheck_run: Mutex::new(()),
            stopping: std::sync::atomic::AtomicBool::new(false),
            licence: RwLock::new(Arc::new(crate::licence::Held::default())),
            licence_read: Mutex::new(()),
            licence_label: Mutex::new(None),
            primitives: Mutex::new(geo_rules::primitives::AuthorityKernel::new(init_kernel_policy)),
        };
        g.clock_hw.store(g.store.clock_high_water().unwrap_or(0), Ordering::SeqCst);
        g.seed_directory(&g.cfg(), (g.clock)())?;
        let bytes = std::fs::read(&g.cfg().bundle).map_err(|e| format!("{}: {e}", g.cfg().bundle.display()))?;
        if let Err(e) = g.load_bundle_bytes(&bytes, "rollout", g.cfg().bundle_digest.as_deref(), true) {
            // M4: a policy that does not take effect yet leaves the stored one in force; with no
            // stored policy the Guard cannot start.
            if e.contains("takes effect at") && g.store.active().ok().flatten().is_some() {
                let _ = g.evidence.control("rollout_not_yet_effective", json!({"detail": e}), (g.clock)());
            } else {
                return Err(e);
            }
        }
        match g.store.active().map_err(|e| e.to_string())? {
            None => return Err("no active policy".into()),
            Some(a) if a.bundle.tenant.as_str() != g.cfg().tenant => {
                return Err(format!(
                    "the store's active policy is for tenant {}, this deployment serves {}",
                    a.bundle.tenant,
                    g.cfg().tenant
                ));
            }
            // The store's policy can win over the file (a file that is not newer never replaces it), so it is
            // checked here too: a policy for another tool protects nothing.
            Some(a)
                if crate::selfcheck::tool_mismatch("the store's active policy", &a.bundle, &g.cfg().tool).is_some() =>
            {
                return Err(crate::selfcheck::tool_mismatch("the store's active policy", &a.bundle, &g.cfg().tool)
                    .unwrap_or_default());
            }
            // ADR-0070: the stored policy is what runs, so it too must not serve a shop without the licence block.
            Some(a) if crate::licence::block_missing(&a.bundle, g.cfg().licence.is_some()).is_some() => {
                return Err(crate::licence::block_missing(&a.bundle, g.cfg().licence.is_some()).unwrap_or_default());
            }
            // A stale file never replaces the stored policy, so the ceiling of the policy that will
            // actually run is what decides whether this deployment may enforce.
            Some(a) if g.mode == GuardMode::Enforce && !policy::may_enforce(&a.bundle) => {
                return Err(format!(
                    "the store's active policy (version {}) has rules reviewed only to {}: it can run in shadow, not enforce (production review needed)",
                    a.bundle.version,
                    a.bundle.ceiling.as_str()
                ));
            }
            Some(a) => {
                // Pin the active policy bundle digest into the Layer-0 AuthorityKernel and
                // rehydrate any persisted category circuit breakers from the durable store.
                let kp = crate::primitives::build_kernel_policy(
                    &id(g.cfg().tool.clone()),
                    a.digest.clone(),
                    &g.cfg().primitives,
                )?;
                let mut kernel = geo_rules::primitives::AuthorityKernel::new(kp);
                if let Ok(revs) = g.store.category_revocations() {
                    kernel.sync_category_revocations(&revs);
                }
                *g.primitives.lock().unwrap_or_else(|e| e.into_inner()) = kernel;
            }
        }
        // The licence lease (B13): read before the first call, so a stated wind-down holds from the start.
        g.refresh_licence();
        // Before ready: the first run of the tripwires. A failure does not stop the process (an admin can still roll
        // out a good policy); it leaves the Guard not ready and refusing, and says why on stderr.
        g.run_tripwires("start");
        Ok(Arc::new(g))
    }

    /// How the provider is reached, from a configuration (at start, and again at a reload).
    pub(crate) fn build_upstream(cfg: &Config) -> Result<crate::upstream::Upstream, String> {
        let upstream = crate::upstream::Upstream::new_with(
            &cfg.upstream,
            cfg.upstream_tls.as_ref(),
            cfg.upstream_timeout_ms,
            cfg.upstream_client_cert.as_ref(),
        )
        .map_err(|e| format!("upstream TLS: {e}"))?;
        Ok(if crate::transport::is_hyper(cfg) { upstream.with_pool() } else { upstream })
    }

    /// The configuration in force: one snapshot, so a call sees the same settings from start to finish even if a reload
    /// swaps them meanwhile.
    pub fn cfg(&self) -> Arc<Config> {
        self.cfg.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Verify and (when `activate`) roll out a bundle's canonical bytes.
    /// Nothing is trusted: the digest pin, the bundle's own verification, the
    /// tenant, and the enforce ceiling are all checked here.
    pub fn load_bundle_bytes(
        &self,
        bytes: &[u8],
        action: &str,
        pin: Option<&str>,
        startup: bool,
    ) -> Result<(u64, Digest), String> {
        let bundle = PolicyBundle::decode(bytes).map_err(|e| format!("bundle does not decode: {e}"))?;
        // The file may carry non-canonical spacing; identity is the canonical form.
        let digest = policy::digest(&bundle);
        if let Some(p) = pin
            && p != digest.as_str()
        {
            return Err(format!("bundle digest {digest} does not match the pinned {p}"));
        }
        policy::verify(&bundle)?;
        // Tenant, tool and the enforce ceiling, in one function every loader shares. Its messages must not say "takes
        // effect at": `Guard::new` treats that wording as a policy that is merely not yet in force.
        crate::selfcheck::check_bundle_for(
            &bundle,
            &self.cfg().tenant,
            &self.cfg().tool,
            self.mode == GuardMode::Enforce,
            self.cfg().licence.is_some(),
        )?;
        let now = (self.clock)();
        // M4: a policy version takes effect only from its effective time; it is not scheduled.
        if let Some(from) = bundle.effective_from_ms
            && now < from
        {
            return Err(format!(
                "policy version {} takes effect at {} (in {} s): it was not rolled out. Roll it out again from then",
                bundle.version,
                from,
                (from - now) / 1000
            ));
        }
        match self.store.activate(&bundle, action, now) {
            Ok(v) => {
                // R16: the rules in force are evidence too (which decide, which only watch).
                if let Err(m) = self.evidence.scope(digest.as_str(), &bundle, self.mode, now) {
                    self.evidence_failed("policy_scope", &m);
                }
                // M3: the tool contracts this policy was built from are pinned.
                self.observe_contract_pins(&bundle);
                // A new policy is checked at once (at start, `Guard::new` runs the tripwires after the store settles).
                if !startup {
                    self.run_tripwires(action);
                }
                Ok(v)
            }
            // At startup an older or equal file than the stored active policy is
            // not an error: the stored policy stays active.
            Err(StoreError::Other(m)) if startup && m.starts_with("stale deployment refused") => {
                let a = self.store.active().map_err(|e| e.to_string())?.ok_or("no active policy")?;
                Ok((a.generation, a.digest))
            }
            Err(e) => Err(e.to_string()),
        }
    }

    fn next_id(&self, prefix: &str) -> Id {
        id(format!("{prefix}-{}-{}", self.session, self.seq.fetch_add(1, Ordering::SeqCst)))
    }

    /// The agent a credential belongs to: one written in the configuration (long-lived), or one the
    /// Guard issued (M4: short-lived, revocable, checked on the Guard's clock) for an agent the
    /// configuration defines.
    fn agent(&self, token: &str) -> Option<Agent> {
        let h = util::sha256_hex(token);
        let cfg = self.cfg();
        if let Some(a) = cfg.agents.iter().find(|a| util::ct_eq(&a.token_sha256, &h)) {
            return (!self.retired(&h)).then(|| a.clone());
        }
        let c = self.issued(&h, CredentialKind::Agent)?;
        cfg.agents.iter().find(|a| a.id == c.subject.as_str()).cloned()
    }

    /// Whether a configured credential was retired (M5 rotation) and its time has come.
    fn retired(&self, token_sha256: &str) -> bool {
        self.store.static_retired_at(token_sha256).ok().flatten().is_some_and(|at| (self.clock)() >= at)
    }

    /// An issued credential of this kind that is valid now.
    fn issued(&self, token_sha256: &str, kind: CredentialKind) -> Option<GuardCredential> {
        let c = self.store.credential_by_hash(token_sha256).ok().flatten()?;
        let now = (self.clock)();
        (c.kind == kind && c.revoked_ms.is_none() && c.issued_ms <= now && c.expires_ms.is_none_or(|e| now < e))
            .then_some(c)
    }

    /// The admin whose credential this is (configured, or issued and valid now).
    pub fn admin(&self, token: &str) -> Option<Id> {
        let h = util::sha256_hex(token);
        if let Some(a) = self.cfg().admins.iter().find(|a| util::ct_eq(&a.token_sha256, &h)) {
            return (!self.retired(&h)).then(|| id(a.id.clone()));
        }
        self.issued(&h, CredentialKind::Admin).map(|c| c.subject)
    }

    /// Compare the provider's clock (its `Date` header) with this Guard's (M5). A difference beyond
    /// five minutes is recorded once per change and shown in status: the provider's timestamps (for
    /// example when it recorded a refund) cannot then be compared with the Guard's deadlines.
    fn note_provider_clock(&self, headers: &[(String, String)], now: u64) {
        let Some(t) = header(headers, "date").and_then(crate::util::http_date_ms) else { return };
        let skew = t as i64 - now as i64;
        let before = self.provider_skew_ms.swap(skew, Ordering::SeqCst);
        if skew.abs() > 300_000 && (before.abs() <= 300_000 || (before - skew).abs() > 60_000) {
            let _ = self.evidence.control(
                "provider_clock_skew",
                json!({"skew_ms": skew.to_string(), "note": "the provider's clock and this Guard's differ by more than five minutes"}),
                now,
            );
        }
    }

    /// How far the clock went back past the highest reading seen, beyond the tolerance (M5).
    fn clock_rolled_back(&self, now: u64) -> Option<u64> {
        let hw = self.clock_hw.fetch_max(now, Ordering::SeqCst).max(now);
        let tol = self.cfg().clock_tolerance_ms.unwrap_or(5_000);
        (now.saturating_add(tol) < hw).then(|| hw - now)
    }

    /// The store cannot be read (M5): the last known policy's declared `store_unavailable` action
    /// applies; with none known, nothing is forwarded.
    fn store_unavailable(&self, req: &Request, path: &str, e: &StoreError) -> Response {
        self.telemetry.count("geo_guard.store_errors", &[("where", "read")]);
        let cached = self.last_active.lock().unwrap_or_else(|x| x.into_inner()).clone();
        let action = cached.as_ref().map(|a| policy::fail_action(&a.bundle, "*", FailCause::StoreUnavailable));
        self.fallback_record(&json!({"kind": "store_unavailable", "error": e.to_string(), "path": path,
            "action": action.map(|a| a.as_str()), "at_ms": (self.clock)()}));
        if action == Some(FailAction::FailOpen) && self.mode == GuardMode::Enforce {
            self.fallback_record(&json!({"kind": "bypass", "detail": format!("the store is unavailable ({e}); declared fail-open: forwarded without a decision record")}));
            return self.forward_plain(req, path, None);
        }
        json_response(
            503,
            &json!({"error": format!("the Guard's store cannot be used ({e}); nothing is forwarded{}",
                if action == Some(FailAction::Hold) { " (a hold needs the store, so the call is refused)" } else { "" }),
                "guard": guard_error(503, "deny", J::Null)}),
        )
    }

    /// The approver whose credential this is (M4, and ADR-0052 slice 19 OIDC JWT): a configured
    /// approver credential, an issued valid credential, or a verified OIDC JWT whose configured
    /// claim (`email` or `sub`) maps to an active approver in Guard's directory.
    pub fn approver(&self, token: &str) -> Option<Approver> {
        let cfg = self.cfg();
        let h = util::sha256_hex(token);
        let who = cfg
            .approvers
            .iter()
            .find(|a| a.token_sha256.as_ref().is_some_and(|t| util::ct_eq(t, &h)))
            .map(|a| a.id.clone())
            .or_else(|| self.issued(&h, CredentialKind::Approver).map(|c| c.subject.to_string()))
            .or_else(|| {
                let oidc = cfg.oidc.as_ref()?;
                // Quick check: JWTs have 3 dot-separated segments.
                if token.bytes().filter(|b| *b == b'.').count() != 2 {
                    return None;
                }
                let now_s = (self.clock)() / 1000;
                crate::oidc::verify_jwt(oidc, token, now_s).ok()
            })?;
        self.store.approver(&who).ok().flatten().filter(|a| a.disabled_ms.is_none())
    }

    /// Put the roles and approvers the configuration declares into the directory (they replace
    /// stored ones with the same id). Returns warnings for people, for example a role whose
    /// escalation can never happen within the approval lifetime.
    pub(crate) fn seed_directory(&self, cfg: &Config, now: u64) -> Result<(), String> {
        let num = |s: &str| if s.contains('.') { Value::Dec(s.into()) } else { Value::Int(s.into()) };
        for r in &cfg.roles {
            // Also checked by `Config::validate` for a file; a configuration built in code reaches here directly.
            if r.approvals_needed.is_some_and(|n| n == 0 || n > crate::config::MAX_APPROVALS) {
                return Err(format!(
                    "role {}: approvals_needed is how many different people must approve, from 1 to {}",
                    r.id,
                    crate::config::MAX_APPROVALS
                ));
            }
            let role = ApproverRole {
                id: Id::new(r.id.clone()).map_err(|e| format!("role {}: {e}", r.id))?,
                tools: r.tools.clone(),
                operations: r.operations.clone(),
                rules: r.rules.clone(),
                tenants: r.tenants.clone(),
                max_amount: r.max_amount.as_deref().map(num),
                amount_unit: r.amount_unit.clone(),
                escalate_after_seconds: r.escalate_after_seconds,
                escalates_to: r.escalates_to.as_ref().map(|e| id(e.clone())),
                approvals_needed: crate::config::approvals_needed(r.approvals_needed),
            };
            self.store.put_role(&role, "config").map_err(|e| e.to_string())?;
        }
        for a in &cfg.approvers {
            let ap = Approver {
                id: Id::new(a.id.clone()).map_err(|e| format!("approver {}: {e}", a.id))?,
                roles: a.roles.iter().map(|r| id(r.clone())).collect(),
                created_ms: now,
                created_by: id("config"),
                disabled_ms: None,
                note: "declared in guard.toml".into(),
            };
            self.store.put_approver(&ap, "config").map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// What people should know about who can decide (status, setup): nobody can approve, a role
    /// that escalates to an unknown role, an escalation that can never happen before requests expire.
    pub fn directory_warnings(&self) -> Vec<String> {
        let mut out = vec![];
        let roles = self.store.roles().unwrap_or_default();
        let approvers = self.store.approvers().unwrap_or_default();
        if !approvers.iter().any(|a| a.disabled_ms.is_none() && !a.roles.is_empty()) {
            out.push("Nobody can approve held calls: there is no approver with a role. An admin credential alone never approves; add an approver.".into());
        }
        let ttl = self.store.active().ok().flatten().map(|a| a.bundle.approval_ttl_seconds);
        for r in &roles {
            if let Some(to) = &r.escalates_to
                && !roles.iter().any(|x| &x.id == to)
            {
                out.push(format!(
                    "Role {} escalates to {to}, which does not exist: escalated requests would be stuck.",
                    r.id
                ));
            }
            if let (Some(after), Some(ttl)) = (r.escalate_after_seconds, ttl)
                && after >= ttl
            {
                out.push(format!(
                    "Role {} escalates after {after} s, but a request expires after {ttl} s: it can never escalate.",
                    r.id
                ));
            }
            // B37: a request that needs more approvals than the role has people can never be approved.
            if let Some(n) = r.approvals_needed {
                let holders =
                    approvers.iter().filter(|a| a.disabled_ms.is_none() && a.roles.iter().any(|x| x == &r.id)).count();
                if holders < n as usize {
                    out.push(format!(
                        "Role {} needs {n} different approvers to approve a request, but only {holders} hold it: its requests can never be approved.",
                        r.id
                    ));
                }
            }
        }
        out
    }

    // ----------------------------------------------------- fallback log

    /// Where a record goes when the ledger itself is the failure. Returns the
    /// place it was recorded ("fallback_log" or "nowhere").
    pub fn fallback_record(&self, line: &J) -> &'static str {
        let Some(p) = &self.cfg().fallback_log else { return "nowhere" };
        let _g = self.fallback.lock().unwrap_or_else(|e| e.into_inner());
        use std::io::Write;
        match std::fs::OpenOptions::new().create(true).append(true).open(p) {
            Ok(mut f) => {
                if writeln!(f, "{line}").is_ok() && f.sync_all().is_ok() {
                    "fallback_log"
                } else {
                    "nowhere"
                }
            }
            Err(_) => "nowhere",
        }
    }

    /// A ledger append that failed: recorded in the fallback log, never allowed to change the call.
    pub fn evidence_failed(&self, what: &str, why: &str) {
        self.telemetry.count("geo_guard.evidence_gaps", &[("what", what)]);
        self.fallback_record(
            &json!({"kind": "evidence_not_recorded", "what": what, "error": why, "at_ms": (self.clock)()}),
        );
    }

    // --------------------------------------------------------- the proxy

    /// Handle one agent-facing request. Never panics on hostile input.
    pub fn handle(self: &Arc<Self>, req: &Request) -> Response {
        let started = std::time::Instant::now();
        LAST_DECISION.with(|c| c.borrow_mut().take());
        let r = self.handle_call(req);
        self.record_mcp_call(req, &r);
        self.telemetry.observe(
            "http.server.request.duration",
            &[("http_response_status_code", &r.status.to_string())],
            started.elapsed(),
        );
        r
    }

    /// ADR-0053 slice M6: one evidence entry per MCP `tools/call`, over stdio and HTTP alike. It never changes the
    /// call; a failed append goes to the fallback log.
    fn record_mcp_call(&self, req: &Request, resp: &Response) {
        let Ok(msg) = serde_json::from_slice::<J>(&req.body) else { return };
        if msg["method"] != "tools/call" || !msg.is_object() {
            return;
        }
        let Some((d, settled, status)) = LAST_DECISION.with(|c| c.borrow_mut().take()) else { return };
        let cfg = self.cfg();
        let params = msg["params"].to_string();
        let enforced = d.enforced || self.mode == GuardMode::Enforce;
        let decision = match (d.outcome, enforced) {
            (GuardOutcome::Allow, _) => "allowed",
            (GuardOutcome::Hold, true) => "held",
            (GuardOutcome::Deny, true) => "refused",
            (GuardOutcome::Hold, false) => "would_hold",
            (GuardOutcome::Deny, false) => "would_refuse",
        };
        // A reply exists only if the call went to the server (or Guard replayed an earlier answer).
        let asked = d.dispatched || (d.outcome == GuardOutcome::Allow && resp.status < 300);
        let reply_json = serde_json::from_slice::<J>(&resp.body).ok();
        let digest = || Some(crate::util::sha256_hex(&String::from_utf8_lossy(&resp.body)));
        let (reply, reply_digest) = if !asked {
            ("none", None)
        } else if d.dispatched && settled && status.is_none() {
            // Guard sent it and no answer came back in time: the outcome is unknown.
            ("lost", None)
        } else if status.is_some_and(|s| s >= 400) || reply_json.as_ref().is_some_and(|v| v.get("error").is_some()) {
            ("error", digest())
        } else {
            ("digest", digest())
        };
        if decision.starts_with("would_") {
            // Watching: say so where an operator reads (stderr; stdout is the protocol channel of the stdio bridge).
            eprintln!(
                "geo-guard: would have {} {} (watching: the call was sent)",
                if decision == "would_hold" { "held" } else { "refused" },
                msg["params"]["name"].as_str().unwrap_or("a tool call")
            );
        }
        let call = crate::evidence::McpCall {
            server: cfg.mcp.server.clone().unwrap_or_else(|| cfg.tool.clone()),
            tool: msg["params"]["name"].as_str().unwrap_or("").to_string(),
            decision_id: d.id.to_string(),
            decision,
            enforced,
            request_digest: crate::util::sha256_hex(&params),
            reply,
            reply_digest,
            at_ms: (self.clock)(),
        };
        let values = cfg.mcp.record_values.then(|| {
            json!({"request": msg["params"], "reply": reply_json.map(|v| v.to_string()).unwrap_or_default()})
                .to_string()
                .into_bytes()
        });
        if let Err(e) = self.evidence.mcp_call(&call, values) {
            self.evidence_failed("mcp_call", &e);
        }
    }

    fn handle_call(self: &Arc<Self>, req: &Request) -> Response {
        let (token, path) = extract_credential(req);
        let bare = path.split('?').next().unwrap_or("");
        if bare.starts_with("/__geo") || bare.starts_with("/admin") || bare.starts_with("/_geo_agent") {
            return json_response(
                403,
                &json!({"error": "reserved path: not reachable through the agent port", "guard": guard_error(403, "deny", J::Null)}),
            );
        }
        let now = (self.clock)();
        let active = match self.store.active() {
            Ok(Some(a)) => {
                *self.last_active.lock().unwrap_or_else(|e| e.into_inner()) = Some(a.clone());
                a
            }
            Ok(None) => {
                return json_response(
                    503,
                    &json!({"error": "the Guard has no active policy; nothing is forwarded", "guard": guard_error(503, "deny", J::Null)}),
                );
            }
            Err(e) => return self.store_unavailable(req, &path, &e),
        };
        // A Guard whose own tripwires would have been allowed protects nothing: it refuses every call until a later
        // run passes. The tripwires are first run again if the policy about to decide this call is not the one they
        // last ran on. Only an enforcing Guard refuses; one that only watches keeps forwarding, and says so in /readyz.
        if self.mode == GuardMode::Enforce {
            self.tripwires_current(&active.digest);
            if let Some(why) = self.tripwire_failure() {
                return json_response(
                    503,
                    &json!({"error": format!("refused by the Guard: {why}"),
                    "guard": guard_error(503, "deny", json!({
                        "reason_code": "self_check_failed",
                        "reason": why,
                        "detail": {"failed_rules": self.tripwire_failed_rules()},
                    }))}),
                );
            }
        }
        let bundle = &active.bundle;
        let tool = id(self.cfg().tool.clone());

        // 1. Authenticate. The principal comes from the credential, never from
        // the request. Unauthenticated callers are refused in both modes: the
        // Guard holds the provider credential, so it is not an open relay.
        // A client certificate the transport verified stands for an agent that names it (slice 13). With a token too,
        // both must agree; the transport removes the header from anything it did not verify itself.
        let verified = header(&req.headers, crate::transport::VERIFIED_SUBJECT).map(str::to_string);
        let by_cert = |v: &str| self.cfg().agents.iter().find(|a| a.cert_subject.as_deref() == Some(v)).cloned();
        let found = match (token.as_deref(), verified.as_deref()) {
            (Some(t), v) => self
                .agent(t)
                .filter(|a| a.cert_subject.is_none() || v.is_some_and(|v| a.cert_subject.as_deref() == Some(v))),
            (None, Some(v)) => by_cert(v),
            (None, None) => None,
        };
        let Some(agent) = found else {
            let principal = PrincipalContext {
                workload: id("unauthenticated"),
                delegated_user: None,
                tenant: None,
                issuer: Some(format!("geo-guard:{}", self.cfg().deployment)),
                scopes: vec![],
                authentication: Authentication::Asserted,
            };
            let d = self.decision_skeleton(&active, &principal, &tool, "unknown", &BTreeMap::new(), now);
            self.finish_refusal(
                d,
                GuardOutcome::Deny,
                vec!["no valid agent credential: the call was not attributed to anyone".into()],
                None,
            );
            return json_response(
                401,
                &json!({"error": "authentication required: a per-agent credential issued by this Guard", "guard": guard_error(401, "deny", J::Null)}),
            );
        };
        let principal = PrincipalContext {
            workload: id(agent.id.clone()),
            delegated_user: agent.delegated_user.as_ref().map(|u| id(u.clone())),
            tenant: Some(id(agent.tenant.clone())),
            issuer: Some(format!("geo-guard:{}", self.cfg().deployment)),
            scopes: agent.operations.clone(),
            authentication: Authentication::GatewayVerified,
        };

        // 2. Classify the call.
        let (kind, args) = classify(bundle, req, &path, self.cfg().deny_unlisted());
        let (op, rpc_id) = match &kind {
            Kind::Plumbing { tools_list } => {
                return self.forward_plumbing(req, &path, *tools_list, Some(principal.workload.as_str()));
            }
            Kind::Rest { op } => (op.clone(), None),
            Kind::Mcp { op, rpc_id, .. } => (op.clone(), rpc_id.clone()),
            Kind::Unlisted { what, rpc_id } => (what.clone(), rpc_id.clone()),
        };
        let mcp = matches!(kind, Kind::Mcp { .. } | Kind::Unlisted { rpc_id: Some(_), .. });
        let reply_kind = ReplyKind { mcp, rpc_id: rpc_id.clone() };
        let digest = calls::call_digest(&tool, &op, &args, "approval");
        let mut d = self.decision_skeleton(&active, &principal, &tool, &op, &args, now);
        d.call = digest.clone();
        d.evidence_age_ms = Some(now.saturating_sub(active.activated_ms));
        d.freshness_ms = bundle.valid_until_ms.map(|v| v.saturating_sub(active.activated_ms));
        let enforce = self.mode == GuardMode::Enforce;

        // 3. Identity checks that no argument can influence: the credential's
        // tenant must be this deployment's, and a tenant the request claims is
        // never trusted.
        if agent.tenant != self.cfg().tenant {
            let why = format!(
                "wrong tenant: the credential belongs to {}, this Guard serves {}",
                agent.tenant,
                self.cfg().tenant
            );
            self.finish_refusal(d, GuardOutcome::Deny, vec![why.clone()], None);
            return reply_kind.refuse(403, &why, "deny", None);
        }
        if let Some(claimed) = header(&req.headers, "x-tenant").or_else(|| header(&req.headers, "x-geo-tenant"))
            && claimed != self.cfg().tenant
        {
            let why = format!(
                "the request claims tenant {claimed}: a claimed tenant is never trusted, this Guard serves {}",
                self.cfg().tenant
            );
            self.finish_refusal(d, GuardOutcome::Deny, vec![why.clone()], None);
            return reply_kind.refuse(403, &why, "deny", None);
        }
        // B37 (ADR-0061): who asked the agent for this call, as the agent says. None of them may decide a hold it
        // makes. It is the agent's word: Guard strips the header before forwarding, and it is not part of the call.
        let requesters = match requesters_of(req) {
            Ok(r) => r,
            Err(why) => {
                self.finish_refusal(d, GuardOutcome::Deny, vec![why.clone()], None);
                return reply_kind.refuse(400, &why, "deny", None);
            }
        };
        if !agent.operations.is_empty() && !matches!(kind, Kind::Unlisted { .. }) && !agent.operations.contains(&op) {
            let why = format!("agent {} is not authorized for {op}", agent.id);
            self.finish_refusal(d, GuardOutcome::Deny, vec![why.clone()], None);
            return reply_kind.refuse(403, &why, "deny", None);
        }

        // 3b. A per-agent stop (M4): this agent's new calls are refused (enforce) or recorded as a
        // would-refuse (shadow); other agents are not affected.
        if let Ok(Some(reason)) = self.store.agent_stopped(&agent.id) {
            let why = format!(
                "agent {} is stopped{}",
                agent.id,
                if reason.is_empty() { String::new() } else { format!(": {reason}") }
            );
            if enforce {
                self.finish_refusal(d, GuardOutcome::Deny, vec![why.clone()], None);
                return reply_kind.refuse(503, &why, "deny", None);
            }
            return self.shadow_forward(req, &path, d, &reply_kind, &active.bundle, GuardOutcome::Deny, vec![why]);
        }

        // 4. Routes the bundle does not cover. Enforce refuses them; shadow
        // forwards once and records that nothing covered the call.
        if let Kind::Unlisted { what, .. } = &kind {
            let why = format!("{what} is not a route this policy covers: the Guard does not guess what it does");
            if enforce {
                self.finish_refusal(d, GuardOutcome::Deny, vec![why.clone()], None);
                return reply_kind.refuse(403, &why, "deny", None);
            }
            if self.cfg().deny_unlisted() {
                // M3, Bifrost-style default-deny: the operator chose to refuse what the policy
                // does not list even while watching. This refusal is the setting's, not a rule's.
                let why = format!("{why}; refused while watching because this Guard refuses unlisted tools");
                d.outcome = GuardOutcome::Deny;
                d.enforced = true;
                d.prevented = true;
                d.dispatched = false;
                d.reasons = vec![why.clone()];
                let _ = self.save(&d, true, None);
                return reply_kind.refuse(403, &why, "deny", None);
            }
            d.outcome = GuardOutcome::Allow;
            d.dispatched = true;
            d.reasons = vec![why.clone(), "shadow: forwarded once; no rule covers this route".into()];
            let saved = self.save(&d, false, None);
            self.bypass(&d, BypassKind::UnguardedRoute, &why, saved.is_ok());
            return self.dispatch_and_settle(req, &path, d, &reply_kind, None, &active.bundle, true);
        }

        // 5. Kill switch: new work is fenced (enforce); shadow records the would-deny.
        let (killed, kill_why) = self.store.kill().unwrap_or((false, String::new()));
        if killed {
            let why =
                format!("kill switch engaged: {}", if kill_why.is_empty() { "no reason given" } else { &kill_why });
            if enforce {
                self.finish_refusal(d, GuardOutcome::Deny, vec![why.clone()], None);
                return reply_kind.refuse(503, &why, "deny", None);
            }
            return self.shadow_forward(req, &path, d, &reply_kind, &active.bundle, GuardOutcome::Deny, vec![why]);
        }

        // 5a. The licence (plan B13, ADR-0062): in the wind-down and the final stop, the operations `[licence]` lists are
        // refused with their own reason, `subscription_suspended` (a 402, not a policy denial). Refunds, cancellations,
        // reads, lists, patch and delete never are. Before the decision, so a suspended call makes no hold, approval or
        // reservation. Watching, it is a would-refuse and the call is sent, like the kill switch.
        if self.cfg().licence.is_some()
            && let Some((why, detail)) = self.licence_refusal(&op, &args, now)
        {
            if enforce {
                self.finish_refusal(d, GuardOutcome::Deny, vec![why.clone()], None);
                return reply_kind.refuse_coded(402, &why, "subscription_suspended", detail);
            }
            return self.shadow_forward(req, &path, d, &reply_kind, &active.bundle, GuardOutcome::Deny, vec![why]);
        }

        // 5b. Tool-definition pins (M3): a tool whose definition changed since it was pinned waits for
        // a person to review the change; one whose change was refused is refused.
        let mcp_name = if let Kind::Mcp { name, .. } = &kind { Some(name.as_str()) } else { None };
        if let Some(block) = self.pin_block(mcp_name, &op) {
            let (outcome, why) = match block {
                crate::pins::PinBlock::Hold(w) => (GuardOutcome::Hold, w),
                crate::pins::PinBlock::Deny(w) => (GuardOutcome::Deny, w),
            };
            if !enforce {
                return self.shadow_forward(req, &path, d, &reply_kind, &active.bundle, outcome, vec![why]);
            }
            self.finish_refusal(d, outcome, vec![why.clone()], None);
            return if outcome == GuardOutcome::Hold {
                reply_kind.held(&why, None, None)
            } else {
                reply_kind.refuse(403, &why, "deny", None)
            };
        }

        // 5c. A clock that went back past what admissions already used cannot be trusted for
        // expiries, approvals or windows (M5): the declared `clock_untrusted` policy applies.
        if let Some(back) = self.clock_rolled_back(now) {
            let action = policy::fail_action(bundle, &op, FailCause::ClockUntrusted);
            let why = format!(
                "this machine's clock is {} s behind a time the Guard already used: expiries and approvals cannot be trusted",
                back / 1000
            );
            let v = self
                .apply_fail(
                    &active,
                    &principal,
                    &tool,
                    &op,
                    &digest,
                    FailCause::ClockUntrusted,
                    action,
                    &why,
                    now,
                    enforce,
                )
                .unwrap_or_else(|_| unreachable!("apply_fail does not fail"));
            d.fail_cause = Some(FailCause::ClockUntrusted);
            d.fail_action = Some(action);
            if !enforce {
                return self.shadow_forward(req, &path, d, &reply_kind, &active.bundle, v.outcome, v.reasons);
            }
            match v.outcome {
                GuardOutcome::Allow => {
                    // Declared fail-open: forwarded without protection, recorded as a bypass.
                    d.reasons = v.reasons.clone();
                    d.outcome = GuardOutcome::Allow;
                    d.dispatched = true;
                    let saved = self.save(&d, false, None);
                    self.bypass(&d, BypassKind::FailOpen, &v.reasons.join("; "), saved.is_ok());
                    return self.dispatch_and_settle(req, &path, d, &reply_kind, None, &active.bundle, false);
                }
                GuardOutcome::Hold => {
                    let w = v.reasons.join("; ");
                    self.finish_refusal(d, GuardOutcome::Hold, v.reasons, None);
                    return reply_kind.held(&w, None, None);
                }
                GuardOutcome::Deny => {
                    let w = v.reasons.join("; ");
                    self.finish_refusal(d, GuardOutcome::Deny, v.reasons, None);
                    return reply_kind.refuse(503, &w, "deny", None);
                }
            }
        }

        // 5d. ADR-0072 hardware-inspired authority primitives: category circuit breakers,
        // multi-dimensional AuthorityLeases, input-freshness watchdogs, wire-level provenance
        // argument pinning, bounded sequence automata, Simplex fallback routing, and
        // three-stage StageReceipt emission. Only runs when primitives, persisted category
        // switches, or a lease header are active.
        let lease_hdr = header(&req.headers, "x-geometer-lease").map(str::trim).filter(|s| !s.is_empty());
        let snap_hdr = header(&req.headers, "x-geometer-snapshot").and_then(Digest::parse);
        let charges_hdr = crate::primitives::parse_charges_header(header(&req.headers, "x-geometer-charges"));
        let mut pending_lease_charge: Option<crate::store::AuthorityLeaseCharge> = None;
        let mut record_primitives_event = false;

        // Refresh durable category switches from the shared store so sibling replicas and
        // restarted Guards see pauses immediately. If the store is unreachable and NO static
        // primitives or lease header are configured, defer to Step 6's declared store_unavailable
        // fail-policy rather than short-circuiting it here.
        let store_categories = self.store.category_revocations();
        let prim_decision = {
            let mut kernel = self.primitives.lock().unwrap_or_else(|e| e.into_inner());
            let static_active = crate::primitives::kernel_has_active_controls(&kernel, lease_hdr.is_some());
            match &store_categories {
                Ok(revs) => kernel.sync_category_revocations(revs),
                Err(e) if static_active => {
                    drop(kernel);
                    let why = format!("cannot verify durable category switches or lease state: {e}");
                    if enforce {
                        self.finish_refusal(d, GuardOutcome::Deny, vec![why.clone()], None);
                        return reply_kind.refuse(503, &why, "deny", None);
                    }
                    return self.shadow_forward(
                        req,
                        &path,
                        d,
                        &reply_kind,
                        &active.bundle,
                        GuardOutcome::Deny,
                        vec![why],
                    );
                }
                Err(_) => {}
            }
            if crate::primitives::kernel_has_active_controls(&kernel, lease_hdr.is_some()) {
                let lease_id = match lease_hdr {
                    Some(raw) => match Id::new(raw) {
                        Ok(id_val) => Some(id_val),
                        Err(_) => {
                            drop(kernel);
                            let why = format!("malformed X-Geometer-Lease id {raw:?}");
                            if enforce {
                                self.finish_refusal(d, GuardOutcome::Deny, vec![why.clone()], None);
                                return reply_kind.refuse(403, &why, "deny", None);
                            }
                            return self.shadow_forward(
                                req,
                                &path,
                                d,
                                &reply_kind,
                                &active.bundle,
                                GuardOutcome::Deny,
                                vec![why],
                            );
                        }
                    },
                    None => None,
                };
                let tenant_id = principal.tenant.clone().unwrap_or_else(|| id(self.cfg().tenant.clone()));
                let hw_verified = self
                    .store
                    .usable_approval(&tenant_id, &principal.workload, &digest, &active.digest, now)
                    .ok()
                    .flatten()
                    .is_some_and(|a| self.store.has_hardware_approval(a.id.as_str()).unwrap_or(false));
                let input = geo_rules::primitives::CallInput {
                    tenant: &tenant_id,
                    subject: &principal.workload,
                    tool: &tool,
                    operation: &op,
                    args: &args,
                    lease_id: lease_id.as_ref(),
                    charges: &charges_hdr,
                    expected_snapshot: snap_hdr.as_ref(),
                    hardware_approval_verified: hw_verified,
                    now_ms: now,
                };
                // Dry-run the lease check against the durable store (commit = false) so a call
                // that is later held or denied in Step 6 never burns lease budget. The actual
                // ACID budget debit runs inside `self.store.admit(...)` in Step 7!
                let mut lease_store_err: Option<crate::store::StoreError> = None;
                let mut captured_charge: Option<crate::store::AuthorityLeaseCharge> = None;
                let kd = kernel.evaluate_call_with_lease_checker(&input, false, |lid, lreq, now_ms| {
                    let charge = crate::store::AuthorityLeaseCharge {
                        lease_id: lid.clone(),
                        tenant: lreq.tenant.clone(),
                        subject: lreq.subject.clone(),
                        tool: lreq.tool.clone(),
                        operation: lreq.operation.to_string(),
                        categories: lreq.categories.to_vec(),
                        charges: lreq.charges.clone(),
                        observed_input_age_ms: lreq.observed_input_age_ms,
                    };
                    match self.store.check_or_charge_authority_lease(&charge, now_ms, false) {
                        Ok(check) => {
                            if matches!(check.verdict, geo_rules::primitives::PrimitiveVerdict::Allow(_)) {
                                captured_charge = Some(charge);
                            }
                            check
                        }
                        Err(err) => {
                            let msg = format!("cannot check durable authority lease {lid}: {err}");
                            lease_store_err = Some(err);
                            geo_rules::primitives::LeaseCheck {
                                verdict: geo_rules::primitives::PrimitiveVerdict::Unknown(msg),
                                budget_exhausted: false,
                                stale_context: false,
                                updated_lease: None,
                            }
                        }
                    }
                });
                if let Some(err) = lease_store_err {
                    drop(kernel);
                    let why = format!("cannot check durable authority lease: {err}");
                    if enforce {
                        self.finish_refusal(d, GuardOutcome::Deny, vec![why.clone()], None);
                        return reply_kind.refuse(503, &why, "deny", None);
                    }
                    return self.shadow_forward(
                        req,
                        &path,
                        d,
                        &reply_kind,
                        &active.bundle,
                        GuardOutcome::Deny,
                        vec![why],
                    );
                }
                if kd.verdict == KernelVerdict::Allow {
                    pending_lease_charge = captured_charge;
                    record_primitives_event = true;
                }
                Some(kd)
            } else {
                None
            }
        };
        if let Some(kd) = prim_decision {
            if let Ok(stage_json) = serde_json::from_slice::<J>(&kd.stage_receipt.encode()) {
                let _ = self.evidence.control(
                    "stage_receipt",
                    json!({"decision": d.id.as_str(), "operation": &op, "stage_receipt": stage_json}),
                    now,
                );
            }
            match kd.verdict {
                KernelVerdict::Allow => {}
                KernelVerdict::SimplexFallback => {
                    let why = kd.reasons.join("; ");
                    if !enforce {
                        return self.shadow_forward(
                            req,
                            &path,
                            d,
                            &reply_kind,
                            &active.bundle,
                            GuardOutcome::Deny,
                            kd.reasons,
                        );
                    }
                    self.finish_refusal(d, GuardOutcome::Deny, kd.reasons.clone(), None);
                    let fb_json = kd
                        .fallback
                        .as_ref()
                        .and_then(|f| serde_json::from_slice::<J>(&f.encode()).ok())
                        .unwrap_or(J::Null);
                    let stage_json = serde_json::from_slice::<J>(&kd.stage_receipt.encode()).unwrap_or(J::Null);
                    let mut resp = reply_kind.coded_body(
                        409,
                        &why,
                        "simplex_fallback",
                        Some("simplex_fallback"),
                        json!({
                            "fallback": fb_json,
                            "trigger": kd.trigger.map(|t| t.as_str()),
                            "stage_receipt": stage_json,
                        }),
                    );
                    resp.headers.push(("Guard-Fallback".into(), "true".into()));
                    if let Some(f) = &kd.fallback {
                        resp.headers.push(("Guard-Fallback-Mode".into(), f.mode.as_str().into()));
                        resp.headers.push(("Guard-Fallback-Target".into(), f.target.clone()));
                    }
                    return resp;
                }
                KernelVerdict::Deny | KernelVerdict::Unknown | KernelVerdict::Hold => {
                    let why = kd.reasons.join("; ");
                    let outcome = if kd.verdict == KernelVerdict::Hold {
                        GuardOutcome::Hold
                    } else {
                        GuardOutcome::Deny
                    };
                    if !enforce {
                        return self.shadow_forward(req, &path, d, &reply_kind, &active.bundle, outcome, kd.reasons);
                    }
                    self.finish_refusal(d, outcome, kd.reasons, None);
                    let status = if kd.verdict == KernelVerdict::Unknown { 409 } else { 403 };
                    let stage_json = serde_json::from_slice::<J>(&kd.stage_receipt.encode()).unwrap_or(J::Null);
                    return reply_kind.coded_body(
                        status,
                        &why,
                        if outcome == GuardOutcome::Hold { "hold" } else { "deny" },
                        kd.trigger.map(|t| t.as_str()),
                        json!({"stage_receipt": stage_json}),
                    );
                }
            }
        }

        // 6. Decide (with a time bound) under the policy's expiry contract.
        let t_decide = std::time::Instant::now();
        let verdict = self.decide(&active, &principal, &tool, &op, &args, &digest, &d, now, req);
        self.telemetry.phase("decide", t_decide.elapsed());
        let verdict = match verdict {
            Ok(v) => v,
            Err(refusal) => return refusal.into_response(self, d, &reply_kind, enforce),
        };
        d.evaluations = verdict
            .evals
            .iter()
            .map(|e| RuleEvaluation {
                rule: e.rule.clone(),
                rule_digest: e.digest.clone(),
                decision: e.decision.as_str().into(),
                reason: e.reason.clone(),
            })
            .collect();
        d.outcome = verdict.outcome;
        d.fail_cause = verdict.fail.map(|f| f.0);
        d.fail_action = verdict.fail.map(|f| f.1);
        d.approval = verdict.approval.as_ref().map(|a| a.id.clone());
        d.reasons = verdict.reasons.clone();

        if !enforce {
            // Shadow: the would-result, and the original request forwarded once.
            let mut reasons = verdict.reasons.clone();
            reasons.extend(verdict.shadow_limit_over.iter().cloned());
            let mut outcome = verdict.outcome;
            if !verdict.shadow_limit_over.is_empty() && outcome == GuardOutcome::Allow {
                outcome = GuardOutcome::Deny;
            }
            match &verdict.intent {
                IntentPlan::Refuse(o, w) => {
                    outcome = *o;
                    reasons.push(w.clone());
                }
                IntentPlan::Replay { why, .. } | IntentPlan::AlreadyDone { why, .. } => {
                    outcome = GuardOutcome::Deny;
                    reasons.push(why.clone());
                }
                IntentPlan::Claim(c) => {
                    if let (Some(h), Some(k)) = (&c.key_header, &c.key) {
                        reasons.push(format!(
                            "enforcing, the Guard would send {h}: {k} (derived from the action, not its arguments); watching, the original request is sent unchanged"
                        ));
                    }
                    // Shadow bookkeeping only: a second shadow call of the same intent is a would-deny.
                    if let Ok(false) = self.store.shadow_claim_intent(c, &d.id, now) {
                        outcome = GuardOutcome::Deny;
                        reasons.push("would refuse: the intent was already sent (shadow ledger)".into());
                    }
                }
                IntentPlan::None => {}
            }
            return self.shadow_forward(req, &path, d, &reply_kind, &active.bundle, outcome, reasons);
        }

        // Enforce.
        match verdict.outcome {
            GuardOutcome::Deny => {
                let why = verdict.reasons.join("; ");
                let status = if verdict.fail.is_some() { 503 } else { 403 };
                let coded = verdict.coded;
                self.finish_refusal(d, GuardOutcome::Deny, verdict.reasons, None);
                return match coded {
                    Some((reason_code, detail)) => reply_kind.refuse_coded(status, &why, reason_code, detail),
                    None => reply_kind.refuse(status, &why, "deny", None),
                };
            }
            GuardOutcome::Hold => {
                let why = verdict.reasons.join("; ");
                let held_by = verdict.evals.iter().find(|e| e.decision == Dec::Hold).map(|e| (&e.rule, &e.digest));
                let pending = match self.hold_for_approval(
                    &active,
                    &principal,
                    &tool,
                    &op,
                    &args,
                    &digest,
                    &why,
                    now,
                    held_by,
                    &requesters,
                ) {
                    // ADR-0061 addendum (12 Nov 2026): a person said no to this exact call less than 24 hours ago. Refused at once,
                    // recorded as a refusal that names the denied request, and nobody is asked again.
                    Ok(HoldResult::DeniedRecently(no)) => {
                        let (w, detail) = denied_reply(&no);
                        // the person's no first: a reader of the decision's first reason (the agents' own-agent record) gives the real why
                        let mut reasons = vec![w.clone()];
                        reasons.extend(verdict.reasons);
                        self.finish_refusal(d, GuardOutcome::Deny, reasons, Some(no.id.clone()));
                        return reply_kind.refuse_coded(403, &w, DENIED_BY_APPROVER, detail);
                    }
                    Ok(HoldResult::Asked(a)) => Ok(a),
                    Err(e) => Err(e),
                };
                let ap = pending.as_ref().ok().map(|a| a.id.clone());
                d.approval = ap.clone();
                let mut reasons = verdict.reasons;
                if let Err(e) = &pending {
                    reasons.push(format!("could not record the approval request: {e}"));
                }
                self.finish_refusal(d, GuardOutcome::Hold, reasons, ap.clone());
                return reply_kind.held(
                    &why,
                    ap.as_ref().map(|a| a.as_str().to_string()),
                    pending.as_ref().ok().map(|a| a.expires_at_ms),
                );
            }
            GuardOutcome::Allow => {}
        }
        // Intent plan (R15c): replay, refuse, or claim before dispatch.
        let mut intent_claim = None;
        match verdict.intent {
            IntentPlan::Replay { status, body, why } => {
                d.outcome = GuardOutcome::Allow;
                d.dispatched = false;
                d.reasons.push(why.clone());
                let _ = self.save(&d, true, Some(status));
                let mut headers = vec![
                    ("Content-Type".to_string(), "application/json".to_string()),
                    ("Guard-Replayed".into(), "true".into()),
                ];
                headers.push(("Guard-Reason".into(), why.chars().take(200).collect()));
                return Response { status, headers, body };
            }
            IntentPlan::AlreadyDone { why, detail } => {
                let mut reasons = d.reasons.clone();
                reasons.push(why.clone());
                self.finish_refusal(d, GuardOutcome::Deny, reasons, None);
                return reply_kind.coded_body(409, &why, "deny", Some("already_done"), detail);
            }
            IntentPlan::Refuse(o, why) => {
                let mut reasons = d.reasons.clone();
                reasons.push(why.clone());
                self.finish_refusal(d, o, reasons, None);
                return if o == GuardOutcome::Hold {
                    reply_kind.held(&why, None, None)
                } else {
                    reply_kind.refuse(409, &why, "deny", None)
                };
            }
            IntentPlan::Claim(c) => intent_claim = Some(c),
            IntentPlan::None => {}
        }

        // 7. Admit durably: fence, approval consumption, limits and intent
        // claim commit together with the dispatch record, or not at all.
        d.dispatched = true;
        // Shared store: the decision's evidence entries commit in the admission's own transaction. The reservation ids
        // are the ones the store will give (so the entry matches the saved decision exactly).
        let mut evidence_plan = None;
        let outbox = if self.evidence.outbox_mode() {
            let mut planned = d.clone();
            planned.reservations = (0..verdict.limits.len()).map(|i| id(format!("rv-{}-{i}", d.id))).collect();
            let plan = self.evidence.plan(&planned, false, None, false);
            let rows = self.evidence.rows(&plan);
            evidence_plan = Some(plan);
            rows
        } else {
            vec![]
        };
        let adm = Admission {
            outbox,
            decision: &d,
            generation: active.generation,
            approval: verdict.approval.clone(),
            limits: verdict.limits.clone(),
            intent: intent_claim.clone(),
            authority_lease: pending_lease_charge,
            now_ms: now,
        };
        // M5: below the free-space floor the declared ledger_full policy applies before anything is
        // written, so an exhausted disk never leaves a half-written admission.
        let floor = self.cfg().min_free_mb.unwrap_or(64).saturating_mul(1024 * 1024);
        if let Some(free) = self.store.free_bytes()
            && free < floor
        {
            let e = AdmitError::Store(StoreError::Full(format!(
                "only {} MB free on the store's disk (the floor is {} MB)",
                free / (1024 * 1024),
                floor / (1024 * 1024)
            )));
            return self.admission_failed(e, d, &reply_kind, req, &path, &active.bundle, &op);
        }
        let t_admit = std::time::Instant::now();
        let admitted = self.store.admit(&adm);
        self.telemetry.phase("admit", t_admit.elapsed());
        match admitted {
            Ok(ad) => {
                if let Some(p) = &evidence_plan {
                    self.evidence.applied(p);
                }
                d.reservations = ad.reservations;
                if let (Some(c), Some(f)) = (intent_claim.as_mut(), ad.fence) {
                    c.fence = f;
                }
                if record_primitives_event {
                    self.primitives
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .record_admitted_call(&tool, &op, &args, now);
                }
            }
            Err(e) => return self.admission_failed(e, d, &reply_kind, req, &path, &active.bundle, &op),
        }
        if verdict.fail.is_some_and(|f| f.1 == FailAction::FailOpen) {
            // Declared fail-open: the call proceeds unprotected and that is recorded, not hidden.
            self.bypass(&d, BypassKind::FailOpen, &d.reasons.join("; "), true);
        }
        self.dispatch_and_settle(req, &path, d, &reply_kind, intent_claim, &active.bundle, false)
    }

    fn decision_skeleton(
        &self,
        a: &Active,
        p: &PrincipalContext,
        tool: &Id,
        op: &str,
        args: &BTreeMap<String, Value>,
        now: u64,
    ) -> GuardDecision {
        GuardDecision {
            id: self.next_id("gd"),
            context: ExecutionContext::ProductionSession {
                tenant: p.tenant.clone().unwrap_or_else(|| id(self.cfg().tenant.clone())),
                deployment: id(self.cfg().deployment.clone()),
                session: self.session.clone(),
                policy_generation: a.generation,
            },
            mode: self.mode,
            principal: p.clone(),
            tool: tool.clone(),
            operation: op.to_string(),
            call: Digest::of(b""),
            arguments: util::redact_args(args),
            policy: a.digest.clone(),
            policy_version: a.bundle.version,
            evaluations: vec![],
            evidence_age_ms: None,
            freshness_ms: None,
            outcome: GuardOutcome::Deny,
            enforced: self.mode == GuardMode::Enforce,
            dispatched: false,
            prevented: false,
            fail_cause: None,
            fail_action: None,
            approval: None,
            reservations: vec![],
            reasons: vec![],
            at_ms: now,
        }
    }

    /// Save a decision; a full ledger is reported to the fallback log.
    fn save(&self, d: &GuardDecision, settled: bool, status: Option<u16>) -> Result<(), StoreError> {
        self.save_as(d, settled, status, false)
    }

    /// `ack_only`: under a declared receipt lookup a 2xx is recorded as the provider's
    /// acknowledgement, not as its receipt (M3); the receipt follows from its own record.
    fn save_as(&self, d: &GuardDecision, settled: bool, status: Option<u16>, ack_only: bool) -> Result<(), StoreError> {
        LAST_DECISION.with(|c| *c.borrow_mut() = Some((d.clone(), settled, status)));
        let t_settle = std::time::Instant::now();
        let r = if self.evidence.outbox_mode() {
            // Shared store: the entries this save implies commit with the decision, or neither does.
            let plan = self.evidence.plan(d, settled, status, ack_only);
            let rows = self.evidence.rows(&plan);
            let r = self.store.save_decision_with(d, settled, status, self.evidence.tenant(), &rows, (self.clock)());
            if r.is_ok() {
                self.evidence.applied(&plan);
            } else {
                self.evidence_failed("decision", "the decision and its evidence were not saved");
            }
            r
        } else {
            let r = self.store.save_decision(d, settled, status);
            // R16: append to the evidence ledger at the semantic points; a failure never changes the call.
            for m in self.evidence.decision(d, settled, status, ack_only) {
                self.evidence_failed("decision", &m);
            }
            r
        };
        if settled || !d.dispatched {
            self.telemetry.phase("settle", t_settle.elapsed());
            self.telemetry.decision(d);
        }
        if let Err(e) = &r {
            self.fallback_record(
                &json!({"kind": "decision_not_recorded", "id": d.id.as_str(), "operation": d.operation,
                "outcome": d.outcome.as_str(), "dispatched": d.dispatched, "error": e.to_string(), "at_ms": d.at_ms}),
            );
        }
        r
    }

    fn bypass(&self, d: &GuardDecision, kind: BypassKind, detail: &str, ledger_ok: bool) {
        let mut rec = BypassRecord {
            id: self.next_id("bp"),
            decision: Some(d.id.clone()),
            kind,
            detail: detail.to_string(),
            recorded_in: "ledger".into(),
            at_ms: d.at_ms,
        };
        self.telemetry.count("geo_guard.bypass_records", &[("kind", kind.as_str())]);
        let stored = ledger_ok && self.store.record_bypass(&rec).is_ok();
        if let Err(m) = self.evidence.bypass(&rec) {
            self.evidence_failed("bypass", &m);
        }
        if !stored {
            rec.recorded_in = self
                .fallback_record(&json!({"kind": "bypass", "bypass": String::from_utf8_lossy(&rec.encode())}))
                .into();
        }
    }

    /// A refusal or hold: enforced, no dispatch, prevention claimed only in
    /// enforce mode (this function is only called for enforced refusals).
    fn finish_refusal(&self, mut d: GuardDecision, outcome: GuardOutcome, reasons: Vec<String>, approval: Option<Id>) {
        d.outcome = outcome;
        d.dispatched = false;
        d.prevented = self.mode == GuardMode::Enforce && outcome != GuardOutcome::Allow;
        d.enforced = self.mode == GuardMode::Enforce;
        d.approval = approval.or(d.approval);
        d.reasons = reasons;
        let _ = self.save(&d, true, None);
    }

    // ---------------------------------------------------------- deciding

    #[allow(clippy::too_many_arguments)]
    fn decide(
        self: &Arc<Self>,
        active: &Active,
        principal: &PrincipalContext,
        tool: &Id,
        op: &str,
        args: &BTreeMap<String, Value>,
        digest: &Digest,
        d: &GuardDecision,
        now: u64,
        req: &Request,
    ) -> Result<Verdict, Refusal> {
        let bundle = &active.bundle;
        let enforce = self.mode == GuardMode::Enforce;
        let tenant = id(self.cfg().tenant.clone());
        let mut v = Verdict {
            outcome: GuardOutcome::Allow,
            reasons: vec![],
            evals: vec![],
            fail: None,
            approval: None,
            limits: vec![],
            shadow_limit_over: vec![],
            intent: IntentPlan::None,
            coded: None,
        };

        // Policy expiry contract: an expired policy is stale evidence.
        if bundle.valid_until_ms.is_some_and(|u| now >= u) {
            let action = policy::fail_action(bundle, op, FailCause::StaleState);
            return self.apply_fail(
                active,
                principal,
                tool,
                op,
                digest,
                FailCause::StaleState,
                action,
                "the policy bundle is past its expiry",
                now,
                enforce,
            );
        }

        // Approval located for this exact call (enforce only; a shadow hold is hypothetical).
        let approval_field = bundle.rules.iter().find_map(|br| match &br.rule.meaning.body {
            RuleBody::CallBoundApproval { tool: t, operation: o, approval_field, .. } if t == tool && o == op => {
                Some(approval_field.clone())
            }
            _ => None,
        });
        let mut eval_args = args.clone();
        let mut approvals: Vec<Approval> = vec![];
        if enforce && let Some(field) = &approval_field {
            let claimed = match args.get(field) {
                Some(Value::Str(s)) => Some(s.clone()),
                _ => None,
            };
            let found = match &claimed {
                Some(cid) => match self.store.approval(cid) {
                    Ok(Some(a)) => Some(a),
                    Ok(None) => {
                        v.outcome = GuardOutcome::Deny;
                        v.reasons.push(format!("approval {cid} was not issued by this Guard's approvers"));
                        None
                    }
                    Err(e) => return Err(Refusal::store(e)),
                },
                None => self
                    .store
                    .usable_approval(&tenant, &principal.workload, digest, &active.digest, now)
                    .map_err(Refusal::store)?,
            };
            if let Some(a) = found {
                let bound = a.tenant == tenant
                    && a.principal == principal.workload
                    && &a.call == digest
                    && a.policy == active.digest
                    && a.operation == op;
                let why = if !bound {
                    Some(format!("approval {} was for a different call, principal, tenant or policy", a.id))
                } else if a.state != ApprovalState::Approved {
                    Some(format!("approval {} is {}", a.id, a.state.as_str()))
                } else if a.expires_at_ms <= now {
                    Some(format!("approval {} has expired", a.id))
                } else if a.expires_at_ms <= now.saturating_add(self.cfg().upstream_timeout_ms) {
                    // M3: the provider does not check the Guard's approvals, so an approval must
                    // outlive the longest the provider may take to answer.
                    Some(format!(
                        "approval {} expires in {} s, before the provider could answer (a reply may take up to {} s): ask for a fresh approval",
                        a.id,
                        a.expires_at_ms.saturating_sub(now) / 1000,
                        self.cfg().upstream_timeout_ms / 1000
                    ))
                } else {
                    None
                };
                match why {
                    Some(w) => {
                        v.outcome = GuardOutcome::Deny;
                        v.reasons.push(w);
                        // it names a request a person denied: the agent reads the same "a person said no" as for the plain repeat
                        if bound && a.state == ApprovalState::Denied {
                            v.coded = Some((DENIED_BY_APPROVER, denied_reply(&a).1));
                        }
                    }
                    None => {
                        eval_args.insert(field.clone(), Value::Str(a.id.to_string()));
                        approvals.push(Approval {
                            id: a.id.clone(),
                            tool: tool.clone(),
                            operation: op.to_string(),
                            call: a.call.clone(),
                            approver: a.approver.clone().unwrap_or_else(|| id("approver")),
                            consumed_by: None,
                        });
                        v.approval = Some(ApprovalUse {
                            id: a.id.clone(),
                            tenant: tenant.clone(),
                            principal: principal.workload.clone(),
                            tool: tool.clone(),
                            operation: op.to_string(),
                            call: digest.clone(),
                            policy: active.digest.clone(),
                        });
                    }
                }
            }
        }
        if v.outcome == GuardOutcome::Deny {
            return Ok(v);
        }

        // Evaluate the rules within the bundle's time bound.
        let timeout = Duration::from_millis(bundle.eval_timeout_ms);
        let evals = {
            let (tx, rx) = mpsc::channel();
            let (g, b, t, o, pr, ea, ap) = (
                self.clone(),
                Arc::new(bundle.clone()),
                tool.clone(),
                op.to_string(),
                principal.clone(),
                eval_args.clone(),
                approvals.clone(),
            );
            let did = d.id.clone();
            std::thread::spawn(move || {
                let ctx = CallCtx { tool: &t, operation: &o, args: &ea, principal: &pr };
                // M5: an evaluator that panics is caught and answered under the declared policy for
                // `evaluation_failed`, instead of leaving the call to time out.
                let r = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    g.evaluator.evaluate(&b, &ctx, &ap)
                })) {
                    Ok(r) => r,
                    Err(p) => {
                        let why = p
                            .downcast_ref::<&str>()
                            .map(|s| s.to_string())
                            .or_else(|| p.downcast_ref::<String>().cloned())
                            .unwrap_or_else(|| "no message".into());
                        let _ = tx.send(Err(why));
                        return;
                    }
                };
                if tx.send(Ok(r.clone())).is_err() {
                    // The decision was already made under a fail policy: a late
                    // evaluation is recorded and is never prevention (Q69).
                    let late =
                        r.iter().map(|e| format!("{} {}", e.rule, e.decision.as_str())).collect::<Vec<_>>().join(", ");
                    let rec = BypassRecord {
                        id: g.next_id("bp"),
                        decision: Some(did),
                        kind: BypassKind::AsyncCheck,
                        detail: format!(
                            "evaluation finished after its time bound ({late}); it did not gate this call and is not prevention"
                        ),
                        recorded_in: "ledger".into(),
                        at_ms: (g.clock)(),
                    };
                    if let Err(m) = g.evidence.bypass(&rec) {
                        g.evidence_failed("bypass", &m);
                    }
                    if g.store.record_bypass(&rec).is_err() {
                        g.fallback_record(&json!({"kind": "bypass", "bypass": String::from_utf8_lossy(&rec.encode())}));
                    }
                }
            });
            rx.recv_timeout(timeout)
        };
        let evals = match evals {
            Ok(Err(panic)) => {
                let action = policy::fail_action(bundle, op, FailCause::EvaluationFailed);
                return self.apply_fail(
                    active,
                    principal,
                    tool,
                    op,
                    digest,
                    FailCause::EvaluationFailed,
                    action,
                    &format!("the rule evaluator failed ({panic})"),
                    now,
                    enforce,
                );
            }
            Ok(Ok(e)) => Ok(e),
            Err(e) => Err(e),
        };
        let Ok(evals) = evals else {
            let action = policy::fail_action(bundle, op, FailCause::EvaluationTimeout);
            return self.apply_fail(
                active,
                principal,
                tool,
                op,
                digest,
                FailCause::EvaluationTimeout,
                action,
                &format!("evaluation did not finish within {} ms", bundle.eval_timeout_ms),
                now,
                enforce,
            );
        };
        // M4: an authorized, time-bounded exception turns one per-call rule's refusal or hold into
        // an allow for the calls it names (also while watching: one decision function). It never
        // touches intents, limits, tool-change holds, kill switches or fail policies, which are
        // decided outside these evaluations.
        let mut evals = evals;
        for e in evals.iter_mut().filter(|e| matches!(e.decision, Dec::Deny | Dec::Hold)) {
            let Ok(live) = self.store.live_exceptions(tenant.as_str(), e.rule.as_str(), now) else { continue };
            let amount = bundle.rules.iter().find(|b| b.rule.id == e.rule).and_then(|b| match &b.rule.meaning.body {
                RuleBody::CallBoundApproval { amount_field, .. } => lookup_arg(args, amount_field),
                _ => None,
            });
            if let Some(x) = live.iter().find(|x| {
                crate::authority::exception_applies(x, &e.rule, &e.digest, &principal.workload, args, amount, now)
            }) {
                e.decision = Dec::Allow;
                e.reason = format!(
                    "exception {} granted by {} until {} applies ({}); the rule would have {}",
                    x.id,
                    x.approver,
                    x.until_ms,
                    x.reason,
                    if e.reason.contains("approve") { "asked for an approval" } else { "refused this call" }
                );
                v.reasons.push(e.reason.clone());
            }
        }
        v.outcome = fold_evals(&evals, v.outcome, &mut v.reasons);
        v.evals = evals;
        if v.outcome != GuardOutcome::Allow {
            if v.outcome == GuardOutcome::Deny {
                v.approval = None;
            }
            return Ok(v);
        }
        if v.reasons.is_empty() {
            v.reasons.push("every applicable rule allows the call".into());
        }

        // Scoped limits (Q59): computed here, reserved atomically at admission.
        for l in bundle.limits.iter().filter(|l| l.tool == *tool && l.operation == op) {
            let scope: Option<Vec<String>> =
                l.scope.iter().map(|f| lookup_arg(args, f).and_then(util::scalar_text)).collect();
            let Some(scope) = scope else {
                v.outcome = GuardOutcome::Deny;
                v.reasons.push(format!(
                    "limit {} cannot be applied: the call lacks one of {}",
                    l.id,
                    l.scope.join(", ")
                ));
                return Ok(v);
            };
            let (amount, cap) = match l.kind {
                LimitKind::Spend => {
                    let raw_field = l.amount_field.as_deref();
                    let parsed = raw_field.map(parse_limit_amount_field);
                    let raw_val = parsed.and_then(|(field, _)| lookup_arg(args, field));
                    if let (Some((field, true)), Some(val)) = (parsed, raw_val)
                        && let Some(why) = string_encoding_problem(field, val)
                    {
                        v.outcome = GuardOutcome::Deny;
                        v.reasons.push(format!("limit {}: {why}", l.id));
                        return Ok(v);
                    }
                    let a = raw_val.and_then(util::micros);
                    let c = util::micros(&l.cap);
                    match (a, c) {
                        (Some(a), Some(c)) if a >= 0 => (a as i64, c as i64),
                        _ => {
                            v.outcome = GuardOutcome::Deny;
                            v.reasons.push(format!(
                                "limit {} cannot be applied: the amount is missing or not a decimal",
                                l.id
                            ));
                            return Ok(v);
                        }
                    }
                }
                LimitKind::Count => match &l.cap {
                    Value::Int(n) => (1, n.parse::<i64>().unwrap_or(0)),
                    _ => (1, 0),
                },
            };
            let window = l.window_seconds.map_or(String::new(), |w| format!("|w{}", now / 1000 / w.max(1)));
            let key = format!(
                "{}|{}|{}|{}{window}",
                if enforce { "enforce" } else { "shadow" },
                tenant,
                l.id,
                scope.join("|")
            );
            if enforce {
                v.limits.push(LimitClaim {
                    limit: l.id.clone(),
                    key,
                    amount_micros: amount,
                    cap_micros: cap,
                    value: amount_value(l.kind, amount),
                    cap: l.cap.clone(),
                });
            } else {
                match self.store.shadow_add(&key, amount, cap) {
                    Ok((_, true)) => v.shadow_limit_over.push(format!(
                        "would refuse: limit {} ({}) would be exceeded",
                        l.id,
                        scope.join("/")
                    )),
                    Ok(_) => {}
                    Err(e) => v.shadow_limit_over.push(format!("limit {} could not be checked: {e}", l.id)),
                }
            }
        }

        // Intent ledger (R15c) for at-most-once rules.
        if bundle.rules.iter().any(|br| matches!(&br.rule.meaning.body, RuleBody::AtMostOnceEffect { tool: t, operation: o } if t == tool && o == op)) {
            v.intent = self.plan_intent(active, tool, op, args, digest, &tenant, now, enforce, req)?;
        }
        Ok(v)
    }

    /// Apply a declared fail policy for a cause that stopped evaluation.
    #[allow(clippy::too_many_arguments)]
    fn apply_fail(
        &self,
        active: &Active,
        principal: &PrincipalContext,
        tool: &Id,
        op: &str,
        digest: &Digest,
        cause: FailCause,
        action: FailAction,
        why: &str,
        now: u64,
        enforce: bool,
    ) -> Result<Verdict, Refusal> {
        let mut out = Verdict {
            outcome: GuardOutcome::Deny,
            reasons: vec![],
            evals: vec![],
            fail: Some((cause, action)),
            approval: None,
            limits: vec![],
            shadow_limit_over: vec![],
            intent: IntentPlan::None,
            coded: None,
        };
        match action {
            FailAction::FailClosed => {
                out.reasons.push(format!("{why}; declared policy is fail-closed"));
            }
            FailAction::FailOpen => {
                out.outcome = GuardOutcome::Allow;
                out.reasons.push(format!("{why}; declared policy is fail-open: the call is forwarded WITHOUT protection and recorded as a bypass"));
            }
            FailAction::Hold => {
                // A person who approves the exact call releases it.
                let tenant = id(self.cfg().tenant.clone());
                if enforce
                    && let Ok(Some(a)) =
                        self.store.usable_approval(&tenant, &principal.workload, digest, &active.digest, now)
                {
                    out.outcome = GuardOutcome::Allow;
                    out.approval = Some(ApprovalUse {
                        id: a.id,
                        tenant,
                        principal: principal.workload.clone(),
                        tool: tool.clone(),
                        operation: op.to_string(),
                        call: digest.clone(),
                        policy: active.digest.clone(),
                    });
                    out.reasons.push(format!("{why}; held, then released by an approver for this exact call"));
                } else {
                    out.outcome = GuardOutcome::Hold;
                    out.reasons.push(format!(
                        "{why}; declared policy is hold: waiting for a person to approve this exact call"
                    ));
                }
            }
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn hold_for_approval(
        &self,
        active: &Active,
        principal: &PrincipalContext,
        tool: &Id,
        op: &str,
        args: &BTreeMap<String, Value>,
        digest: &Digest,
        why: &str,
        now: u64,
        held_by: Option<(&Id, &Digest)>,
        requesters: &[Id],
    ) -> Result<HoldResult, StoreError> {
        let tenant = id(self.cfg().tenant.clone());
        if let Some(a) = self.store.pending_for(&tenant, &principal.workload, digest, &active.digest, now)? {
            // B37: someone else asking for the identical call joins the same request, and may not decide it either.
            if !requesters.is_empty() && crate::store::with_requesters(&a.requested_by, requesters).is_some() {
                self.store.add_requesters(a.id.as_str(), requesters)?;
                return Ok(HoldResult::Asked(self.store.approval(a.id.as_str())?.unwrap_or(a)));
            }
            return Ok(HoldResult::Asked(a));
        }
        // ADR-0061 addendum (12 Nov 2026): only where a NEW request would be opened. A person who said no to this exact call (any
        // policy: the no is about the call) in the last 24 hours is not asked again; the caller refuses the call instead.
        if let Some(no) =
            self.store.denied_since(&tenant, &principal.workload, digest, now.saturating_sub(DENIED_REPEAT_MS))?
        {
            return Ok(HoldResult::DeniedRecently(no));
        }
        // M4: what a reviewer needs to see, and who may decide it.
        let amount = held_by.and_then(|(r, _)| {
            active.bundle.rules.iter().find(|b| &b.rule.id == r).and_then(|b| match &b.rule.meaning.body {
                RuleBody::CallBoundApproval { amount_field, .. } => lookup_arg(args, amount_field).cloned(),
                _ => None,
            })
        });
        let roles = self.store.roles()?;
        let subject = crate::authority::Subject {
            tenant: tenant.as_str(),
            tool: tool.as_str(),
            operation: op,
            rule: held_by.map(|(r, _)| r.as_str()),
            amount: amount.as_ref(),
        };
        let assigned_role = crate::authority::assign(&roles, &subject);
        let assigned = assigned_role.map(|r| r.id.clone());
        // B37: the number of approvals is the assigned role's, kept on the request: escalation never lowers it.
        let approvals_needed = assigned_role.and_then(|r| r.approvals_needed).filter(|n| *n > 1);
        let chain = assigned.as_ref().map(|a| crate::authority::chain(&roles, a)).unwrap_or_default();
        let a = ApprovalRequest {
            id: self.next_id("ap"),
            tenant,
            principal: principal.workload.clone(),
            tool: tool.clone(),
            operation: op.to_string(),
            call: digest.clone(),
            policy: active.digest.clone(),
            state: ApprovalState::Pending,
            requested_at_ms: now,
            expires_at_ms: now.saturating_add(active.bundle.approval_ttl_seconds.saturating_mul(1000)),
            approver: None,
            decided_at_ms: None,
            consumed_by: None,
            summary: summarize(op, args, why),
            rule: held_by.map(|(r, _)| r.clone()),
            rule_digest: held_by.map(|(_, d)| d.clone()),
            arguments: Some(util::redact_args(args)),
            amount,
            policy_version: Some(active.bundle.version),
            role: assigned,
            escalated_ms: None,
            requested_by: (!requesters.is_empty()).then(|| requesters.to_vec()),
            approvals_needed,
            votes: None,
        };
        self.store.create_approval(&a, &chain)?;
        if let Err(m) = self.evidence.approval(&a) {
            self.evidence_failed("approval", &m);
        }
        // ADR-0052 slice 19: non-blocking signed outbound webhook; failure never affects this hold.
        self.fire_approval_webhook(&a, now);
        Ok(HoldResult::Asked(a))
    }

    // ------------------------------------------------------ intent ledger

    /// The intent contract of an operation (one with key fields).
    pub(crate) fn contract_for<'b>(bundle: &'b PolicyBundle, tool: &Id, op: &str) -> Option<&'b GuardIntent> {
        bundle.intents.iter().find(|i| &i.tool == tool && i.operation == op && !i.key_fields.is_empty())
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_intent(
        &self,
        active: &Active,
        tool: &Id,
        op: &str,
        args: &BTreeMap<String, Value>,
        digest: &Digest,
        tenant: &Id,
        now: u64,
        enforce: bool,
        req: &Request,
    ) -> Result<IntentPlan, Refusal> {
        let Some(contract) = Self::contract_for(&active.bundle, tool, op) else {
            return Ok(IntentPlan::Refuse(
                GuardOutcome::Deny,
                format!("no intent contract for {tool}.{op}: an at-most-once rule needs one"),
            ));
        };
        let mut key = BTreeMap::new();
        for f in &contract.key_fields {
            match args.get(f) {
                Some(v) if !matches!(v, Value::Absent | Value::Null | Value::F64(_)) => {
                    key.insert(f.clone(), v.clone());
                }
                _ => {
                    return Ok(IntentPlan::Refuse(
                        GuardOutcome::Deny,
                        format!(
                            "intent key field {f} is missing: the Guard cannot tell whether this is the same action"
                        ),
                    ));
                }
            }
        }
        let material = IntentKeyMaterial {
            tool: tool.clone(),
            operation: op.to_string(),
            semantics: "geo-guard".into(),
            tenant: Some(tenant.clone()),
            // Not the deployment id: replicas of one tenant's Guard must derive one intent id.
            provider_account: id(self.cfg().tool.clone()),
            key,
        };
        let intent = geo_contracts::intent::intent_id(&material);
        let ns = if enforce { "enforce" } else { "shadow" };
        // M3: the Guard derives the provider's idempotency key from the intent (the logical action,
        // not equal arguments) and sends it itself.
        let derive = contract.derive_key == Some(true) && contract.idempotency_header.is_some();
        let mk = |expect, epoch: u32, fresh: bool| IntentClaim {
            ns: ns.into(),
            tenant: tenant.clone(),
            intent: intent.clone(),
            tool: tool.clone(),
            operation: op.to_string(),
            call: digest.clone(),
            expect,
            key: derive.then(|| crate::receipt::derived_key(&intent, epoch)),
            key_header: if derive { contract.idempotency_header.clone() } else { None },
            epoch,
            fresh_window: fresh,
            lease_ms: self.cfg().upstream_timeout_ms.saturating_add(LEASE_MARGIN_MS),
            fence: 0,
        };
        let Some(row) = self.store.intent(ns, tenant, &intent).map_err(Refusal::store)? else {
            return Ok(IntentPlan::Claim(mk(IntentExpect::Absent, 0, true)));
        };
        let r = &row.record;
        let epoch = r.key_epoch.unwrap_or(0);
        // Whether a repeat with the earlier attempt's key is still inside the provider's declared
        // retention (less a margin). Without a declared lifetime the earlier rule applies.
        let window = contract.key_lifetime_seconds.map(crate::receipt::key_window_ms);
        let key_valid = match (window, r.first_dispatch_ms) {
            (None, _) => true,
            (Some(w), Some(f)) => now < f.saturating_add(w),
            (Some(_), None) => false,
        };
        let key_note = match (window, r.first_dispatch_ms) {
            (Some(w), Some(f)) if !key_valid => format!(
                "; the provider keeps its idempotency key for at least {} h and the first attempt was {} h ago, so a repeat could be carried out a second time",
                w / 3_600_000 + u64::from(w % 3_600_000 > 0),
                now.saturating_sub(f) / 3_600_000
            ),
            _ => String::new(),
        };
        match r.state {
            IntentState::Confirmed | IntentState::Reconciled | IntentState::Acknowledged => {
                if &r.call != digest {
                    return Ok(IntentPlan::Refuse(
                        GuardOutcome::Deny,
                        format!(
                            "intent {} was already carried out with different arguments; the same business action is not repeated",
                            short(&intent)
                        ),
                    ));
                }
                let what = if r.state == IntentState::Acknowledged {
                    "acknowledged by the provider (not yet confirmed by its own record)"
                } else {
                    r.state.as_str()
                };
                match row.response {
                    // Only a success reply is the provider's answer to this action. A 5xx recorded while the outcome was
                    // unknown is not: replaying it after a person settled the intent would say "may have happened" again.
                    Some((status, body)) if (200..300).contains(&status) => Ok(IntentPlan::Replay {
                        status,
                        body,
                        why: format!(
                            "intent {} already {what}: the recorded reply is returned and nothing is sent again",
                            short(&intent),
                        ),
                    }),
                    other => {
                        let by = r.confirmed_by.as_deref().map(|c| format!(" (confirmed by {c})")).unwrap_or_default();
                        Ok(IntentPlan::AlreadyDone {
                            why: format!(
                                "intent {} already {what}{by}; nothing is sent again, and there is no provider reply to return",
                                short(&intent)
                            ),
                            detail: json!({
                                "intent": intent.as_str(),
                                "state": r.state.as_str(),
                                "confirmed_by": r.confirmed_by,
                                "provider_status": other.map(|(s, _)| s),
                            }),
                        })
                    }
                }
            }
            IntentState::RejectedWithoutEffect => {
                // Definitely no effect: a new attempt, with a new key so the provider's saved answer
                // to the earlier one is not replayed.
                let next = if derive { epoch + 1 } else { epoch };
                Ok(IntentPlan::Claim(mk(IntentExpect::At(r.state, r.attempts), next, true)))
            }
            IntentState::Received | IntentState::Reserved | IntentState::Dispatched | IntentState::OutcomeUnknown => {
                // Uncertain: an earlier attempt may have committed. Never repeat it just
                // because time passed (Q60): reconcile, use the provider's idempotency, or hold.
                if !enforce {
                    return Ok(IntentPlan::Refuse(
                        GuardOutcome::Deny,
                        format!("would refuse: an earlier attempt of intent {} has an unknown outcome", short(&intent)),
                    ));
                }
                // M3: an attempt still waiting for the provider's answer is in flight, not lost: a
                // concurrent duplicate is held, not sent with the same key.
                if contract.receipt.is_some() && r.state == IntentState::Dispatched && row.lease_live(now) {
                    return Ok(IntentPlan::Refuse(
                        GuardOutcome::Hold,
                        format!(
                            "an earlier attempt of intent {} is still waiting for the provider's answer; this one is not sent",
                            short(&intent)
                        ),
                    ));
                }
                if r.state == IntentState::Dispatched {
                    let _ = self.store.intent_transition(
                        ns,
                        tenant,
                        &intent,
                        &[IntentState::Dispatched],
                        IntentState::OutcomeUnknown,
                        None,
                        "no outcome was recorded for the earlier attempt",
                        None,
                        Writer::Takeover(row.fence),
                        now,
                    );
                }
                if &r.call != digest {
                    // A changed amount (or anything else) under the same intent while the first
                    // attempt is uncertain: never sent, whatever the provider would do with the key.
                    return Ok(IntentPlan::Refuse(
                        GuardOutcome::Deny,
                        format!("intent {} has an uncertain earlier attempt with different arguments", short(&intent)),
                    ));
                }
                let (attempts, cur) = (r.attempts, IntentState::OutcomeUnknown);
                if let Some(rl) = &contract.receipt {
                    // M3: ask the provider for its own record first; repeat only with a key the
                    // provider still keeps; otherwise hold for a person.
                    return Ok(match self.lookup_declared(rl, args, r.provider_effect.as_deref()) {
                        Ok(Some(f)) => self.apply_found(ns, &row, &f, now, "receipt_lookup", true),
                        Ok(None) => {
                            let carried = contract
                                .idempotency_header
                                .as_ref()
                                .is_some_and(|h| header(&req.headers, h).is_some_and(|v| !v.is_empty()));
                            if contract.retry_safe && key_valid && (derive || carried) {
                                IntentPlan::Claim(mk(IntentExpect::At(cur, attempts), epoch, false))
                            } else {
                                IntentPlan::Refuse(
                                    GuardOutcome::Hold,
                                    format!(
                                        "an earlier attempt of intent {} has an unknown outcome and the provider shows no record of it{}; the Guard will not repeat an uncertain action. A person must resolve it",
                                        short(&intent),
                                        if key_note.is_empty() && !contract.retry_safe {
                                            "; the provider does not deduplicate repeats".to_string()
                                        } else {
                                            key_note.clone()
                                        }
                                    ),
                                )
                            }
                        }
                        Err(e) => IntentPlan::Refuse(
                            GuardOutcome::Hold,
                            format!(
                                "an earlier attempt of intent {} has an unknown outcome and the provider could not be asked ({e}); the Guard will not repeat it (fail-open does not apply to an uncertain irreversible action)",
                                short(&intent)
                            ),
                        ),
                    });
                }
                if let (Some(h), true) = (&contract.idempotency_header, contract.retry_safe)
                    && key_valid
                {
                    // The provider deduplicates on its own key: the call must carry it (or the Guard
                    // derives it).
                    if !derive && header(&req.headers, h).is_none_or(str::is_empty) {
                        return Ok(IntentPlan::Refuse(
                            GuardOutcome::Deny,
                            format!(
                                "an earlier attempt of intent {} has an unknown outcome: a repeat is only allowed with the provider's {h}",
                                short(&intent)
                            ),
                        ));
                    }
                    return Ok(IntentPlan::Claim(mk(IntentExpect::At(cur, attempts), epoch, false)));
                }
                match self.lookup_receipt(contract, args) {
                    Ok(Some((effect, body))) => {
                        let _ = self.store.intent_settle(
                            ns,
                            tenant,
                            &intent,
                            &[IntentState::OutcomeUnknown],
                            IntentState::Reconciled,
                            Facts {
                                provider_effect: Some(&effect),
                                effect: Some(EffectStatus::Committed),
                                confirmed_by: Some("receipt_lookup"),
                            },
                            "the provider's receipt lookup shows the earlier attempt happened",
                            Some((200, &body)),
                            Writer::Takeover(row.fence),
                            now,
                        );
                        Ok(IntentPlan::Replay {
                            status: 200,
                            body,
                            why: format!(
                                "intent {} reconciled: the provider's receipt {effect} shows the earlier attempt happened; nothing is sent again",
                                short(&intent)
                            ),
                        })
                    }
                    Ok(None) => Ok(IntentPlan::Refuse(
                        GuardOutcome::Hold,
                        format!(
                            "an earlier attempt of intent {} has an unknown outcome and the provider shows no receipt yet{key_note}; the Guard will not repeat an uncertain action. A person must resolve it",
                            short(&intent)
                        ),
                    )),
                    Err(e) => Ok(IntentPlan::Refuse(
                        GuardOutcome::Hold,
                        format!(
                            "an earlier attempt of intent {} has an unknown outcome and the provider could not be asked ({e}){key_note}; the Guard will not repeat it (fail-open does not apply to an uncertain irreversible action)",
                            short(&intent)
                        ),
                    )),
                }
            }
        }
    }

    /// Record what the provider's own record shows about an intent, and say what follows: a
    /// confirmed or pending record is the answer (nothing is sent again); a failed one means no
    /// effect, so the call may be attempted again with a fresh key (`on_call`) or is left for the
    /// next call (background, provider events).
    pub(crate) fn apply_found(
        &self,
        ns: &str,
        row: &IntentRow,
        f: &crate::receipt::Found,
        now: u64,
        via: &str,
        on_call: bool,
    ) -> IntentPlan {
        use crate::receipt::Class;
        let r = &row.record;
        let dup = if f.matches > 1 {
            format!(
                " The provider shows {} records with this identity: a duplicate effect already happened outside this attempt.",
                f.matches
            )
        } else {
            String::new()
        };
        if f.matches > 1 {
            let _ = self.evidence.control(
                "duplicate_provider_records",
                json!({"intent": r.intent.as_str(), "records": f.matches, "effect": f.effect}),
                now,
            );
        }
        let status = f.status.clone().unwrap_or_else(|| "no state".into());
        let unsure = [IntentState::Dispatched, IntentState::OutcomeUnknown, IntentState::Acknowledged];
        match f.class {
            Class::Confirmed => {
                let to =
                    if r.state == IntentState::Acknowledged { IntentState::Confirmed } else { IntentState::Reconciled };
                let detail = format!("the provider's own record {} shows it {status} (found by {via}){dup}", f.effect);
                let moved = self
                    .store
                    .intent_settle(
                        ns,
                        &r.tenant,
                        &r.intent,
                        &unsure,
                        to,
                        Facts {
                            provider_effect: Some(&f.effect),
                            effect: Some(f.class.effect()),
                            confirmed_by: Some(via),
                        },
                        &detail,
                        Some((200, &f.body)),
                        Writer::Takeover(row.fence),
                        now,
                    )
                    .unwrap_or(false);
                if moved {
                    let _ = self.store.settle_reservations(
                        r.decision.as_str(),
                        ReservationState::Committed,
                        Some(FenceGuard {
                            ns,
                            tenant: &r.tenant,
                            intent: &r.intent,
                            by: Writer::Takeover(row.fence),
                            now_ms: now,
                        }),
                    );
                    if let Err(m) = self.evidence.confirmed(r.decision.as_str(), via, &f.effect, &status, now) {
                        self.evidence_failed("provider_receipt", &m);
                    }
                }
                IntentPlan::Replay {
                    status: 200,
                    body: f.body.clone(),
                    why: format!(
                        "intent {} {}: the provider's own record {} shows it {status}; nothing is sent again{dup}",
                        short(&r.intent),
                        if to == IntentState::Confirmed { "confirmed" } else { "reconciled" },
                        f.effect
                    ),
                }
            }
            Class::Pending => {
                let detail = format!(
                    "the provider has record {} ({status}, found by {via}); it is not final yet{dup}",
                    f.effect
                );
                let _ = self.store.intent_settle(
                    ns,
                    &r.tenant,
                    &r.intent,
                    &[IntentState::Dispatched, IntentState::OutcomeUnknown],
                    IntentState::Acknowledged,
                    Facts { provider_effect: Some(&f.effect), effect: Some(f.class.effect()), confirmed_by: None },
                    &detail,
                    Some((200, &f.body)),
                    Writer::Takeover(row.fence),
                    now,
                );
                IntentPlan::Replay {
                    status: 200,
                    body: f.body.clone(),
                    why: format!(
                        "intent {}: the provider has record {} ({status}); it is not confirmed yet, and nothing is sent again{dup}",
                        short(&r.intent),
                        f.effect
                    ),
                }
            }
            Class::Failed => {
                let detail =
                    format!("the provider's own record {} shows it {status}: no effect (found by {via})", f.effect);
                let moved = self
                    .store
                    .intent_settle(
                        ns,
                        &r.tenant,
                        &r.intent,
                        &unsure,
                        IntentState::RejectedWithoutEffect,
                        Facts {
                            provider_effect: Some(&f.effect),
                            effect: Some(f.class.effect()),
                            confirmed_by: Some(via),
                        },
                        &detail,
                        None,
                        Writer::Takeover(row.fence),
                        now,
                    )
                    .unwrap_or(false);
                if moved {
                    let _ = self.store.settle_reservations(
                        r.decision.as_str(),
                        ReservationState::Released,
                        Some(FenceGuard {
                            ns,
                            tenant: &r.tenant,
                            intent: &r.intent,
                            by: Writer::Takeover(row.fence),
                            now_ms: now,
                        }),
                    );
                }
                if on_call {
                    // A new attempt of the same intent, with a fresh key.
                    let epoch = r.key_epoch.unwrap_or(0) + 1;
                    let contract = self.store.active().ok().flatten().and_then(|a| {
                        Self::contract_for(&a.bundle, &r.tool, &r.operation)
                            .map(|c| (c.derive_key, c.idempotency_header.clone()))
                    });
                    let derive = contract.as_ref().is_some_and(|(d, h)| *d == Some(true) && h.is_some());
                    IntentPlan::Claim(IntentClaim {
                        ns: ns.into(),
                        tenant: r.tenant.clone(),
                        intent: r.intent.clone(),
                        tool: r.tool.clone(),
                        operation: r.operation.clone(),
                        call: r.call.clone(),
                        expect: IntentExpect::At(IntentState::RejectedWithoutEffect, r.attempts),
                        key: derive.then(|| crate::receipt::derived_key(&r.intent, epoch)),
                        key_header: if derive { contract.and_then(|c| c.1) } else { None },
                        epoch,
                        fresh_window: true,
                        lease_ms: self.cfg().upstream_timeout_ms.saturating_add(LEASE_MARGIN_MS),
                        fence: 0,
                    })
                } else {
                    IntentPlan::None
                }
            }
        }
    }

    /// Ask the provider whether the earlier attempt happened (receipt lookup).
    fn lookup_receipt(
        &self,
        c: &GuardIntent,
        args: &BTreeMap<String, Value>,
    ) -> Result<Option<(String, Vec<u8>)>, String> {
        let Some(tmpl) = &c.receipt_lookup else { return Err("no receipt lookup declared".into()) };
        let mut path = tmpl.clone();
        for (k, v) in args {
            if let Some(t) = util::scalar_text(v) {
                path = path.replace(&format!("{{{k}}}"), &pct(&t));
            }
        }
        if path.contains('{') {
            return Err("the lookup needs an argument the call does not carry".into());
        }
        let field = c.receipt_match_field.clone().or_else(|| c.key_fields.first().cloned()).unwrap_or_default();
        let want = args.get(&field).and_then(util::scalar_text).ok_or("the call lacks the receipt match field")?;
        let mut headers: Vec<(String, String)> =
            self.cfg().upstream_headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        headers.push(("Accept".into(), "application/json".into()));
        let req = Request { method: "GET".into(), path, headers, body: vec![] };
        let resp = self.fetch_upstream(&req).map_err(|e| e.to_string())?;
        if resp.status >= 300 {
            return Err(format!("the provider answered {}", resp.status));
        }
        let j: J = serde_json::from_slice(&resp.body).map_err(|_| "the provider's reply is not JSON".to_string())?;
        let items: Vec<J> = match &j {
            J::Array(a) => a.clone(),
            J::Object(o) => o.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_else(|| vec![j.clone()]),
            _ => vec![],
        };
        for it in items {
            let got = match &it[&field] {
                J::String(s) => Some(s.clone()),
                J::Null => None,
                other => Some(other.to_string()),
            };
            if got.as_deref() == Some(want.as_str()) {
                let effect = it["id"].as_str().map(str::to_string).unwrap_or_else(|| "unknown".into());
                return Ok(Some((effect, serde_json::to_vec(&it).unwrap_or_default())));
            }
        }
        Ok(None)
    }

    // --------------------------------------------------------- admission

    #[allow(clippy::too_many_arguments)]
    fn admission_failed(
        self: &Arc<Self>,
        e: AdmitError,
        mut d: GuardDecision,
        rk: &ReplyKind,
        req: &Request,
        path: &str,
        bundle: &PolicyBundle,
        op: &str,
    ) -> Response {
        d.dispatched = false;
        if matches!(e, AdmitError::Store(_)) {
            self.telemetry.count("geo_guard.store_errors", &[("where", "admit")]);
        }
        match e {
            AdmitError::Fenced { evaluated, current } => {
                let why = format!(
                    "the policy changed while this call was being decided (generation {evaluated} to {current}): it was not sent; try again under the new policy"
                );
                self.finish_refusal(d, GuardOutcome::Deny, vec![why.clone()], None);
                rk.refuse(409, &why, "deny", None)
            }
            AdmitError::KillSwitch(w) => {
                let why = format!("kill switch engaged: {w}");
                self.finish_refusal(d, GuardOutcome::Deny, vec![why.clone()], None);
                rk.refuse(503, &why, "deny", None)
            }
            AdmitError::ApprovalUnusable(w) => {
                self.finish_refusal(d, GuardOutcome::Deny, vec![w.clone()], None);
                rk.refuse(403, &w, "deny", None)
            }
            AdmitError::LimitExceeded { limit, key: _, used, cap, requested } => {
                let def = bundle.limits.iter().find(|l| l.id == limit);
                let now = d.at_ms;
                let (why, detail) = limit_refusal(&limit, def, used, cap, requested, now);
                self.finish_refusal(d, GuardOutcome::Deny, vec![why.clone()], None);
                rk.refuse_coded(403, &why, "limit_exceeded", detail)
            }
            AdmitError::IntentConflict(w) => {
                self.finish_refusal(d, GuardOutcome::Deny, vec![w.clone()], None);
                rk.refuse(409, &w, "deny", None)
            }
            AdmitError::LeaseRejected { reason, budget_exhausted, stale_context, unknown } => {
                let trigger = if budget_exhausted {
                    FallbackTrigger::BudgetExhausted
                } else if stale_context {
                    FallbackTrigger::StaleContext
                } else if unknown {
                    FallbackTrigger::UnknownOutcome
                } else {
                    FallbackTrigger::BoundaryBreach
                };
                let fb = {
                    let kernel = self.primitives.lock().unwrap_or_else(|e| e.into_inner());
                    geo_rules::primitives::select_fallback(&kernel.policy().simplex_fallbacks, op, trigger)
                };
                if let Some(m) = fb {
                    let why = format!("{reason}; {}", m.reason);
                    self.finish_refusal(d, GuardOutcome::Deny, vec![reason, m.reason], None);
                    let fb_json = serde_json::from_slice::<J>(&m.fallback.encode()).unwrap_or(J::Null);
                    let mut resp = rk.coded_body(
                        409,
                        &why,
                        "simplex_fallback",
                        Some("simplex_fallback"),
                        json!({
                            "fallback": fb_json,
                            "trigger": trigger.as_str(),
                        }),
                    );
                    resp.headers.push(("Guard-Fallback".into(), "true".into()));
                    resp.headers.push(("Guard-Fallback-Mode".into(), m.fallback.mode.as_str().into()));
                    resp.headers.push(("Guard-Fallback-Target".into(), m.fallback.target));
                    return resp;
                }
                self.finish_refusal(d, GuardOutcome::Deny, vec![reason.clone()], None);
                let status = if unknown { 409 } else { 403 };
                rk.refuse_coded(status, &reason, trigger.as_str(), json!({}))
            }
            AdmitError::Store(StoreError::Full(m)) => {
                // The ledger cannot record the admission. Declared policy decides.
                let action = policy::fail_action(bundle, op, FailCause::LedgerFull);
                d.fail_cause = Some(FailCause::LedgerFull);
                d.fail_action = Some(action);
                self.fallback_record(&json!({"kind": "ledger_full", "decision": d.id.as_str(), "operation": op, "action": format!("{action:?}"), "error": m, "at_ms": d.at_ms}));
                if action == FailAction::FailOpen {
                    d.outcome = GuardOutcome::Allow;
                    d.reasons = vec![format!(
                        "the ledger is full ({m}); declared fail-open: forwarded WITHOUT durable admission and recorded as a bypass in the fallback log"
                    )];
                    d.dispatched = true;
                    d.prevented = false;
                    let rec = BypassRecord {
                        id: self.next_id("bp"),
                        decision: Some(d.id.clone()),
                        kind: BypassKind::FailOpen,
                        detail: d.reasons[0].clone(),
                        recorded_in: "fallback_log".into(),
                        at_ms: d.at_ms,
                    };
                    self.fallback_record(&json!({"kind": "bypass", "bypass": String::from_utf8_lossy(&rec.encode())}));
                    return self.dispatch_and_settle_unrecorded(req, path, Some(d.principal.workload.as_str()));
                }
                let why = format!(
                    "the decision ledger cannot record this call ({m}); declared policy is {}: not sent",
                    if action == FailAction::Hold { "hold" } else { "fail-closed" }
                );
                if action == FailAction::Hold { rk.held(&why, None, None) } else { rk.refuse(503, &why, "deny", None) }
            }
            AdmitError::Store(other) if other.unavailable() => {
                // M5: the store cannot be reached or is damaged: the declared policy for
                // `store_unavailable` applies (fail-open is recorded in the fallback log; a hold
                // cannot be kept without the store, so it refuses).
                let action = policy::fail_action(bundle, op, FailCause::StoreUnavailable);
                self.fallback_record(&json!({"kind": "store_unavailable", "decision": d.id.as_str(), "operation": op, "action": action.as_str(), "error": other.to_string(), "at_ms": d.at_ms}));
                if action == FailAction::FailOpen {
                    let rec = BypassRecord {
                        id: self.next_id("bp"),
                        decision: Some(d.id.clone()),
                        kind: BypassKind::FailOpen,
                        detail: format!(
                            "the store is unavailable ({other}); declared fail-open: forwarded WITHOUT durable admission"
                        ),
                        recorded_in: "fallback_log".into(),
                        at_ms: d.at_ms,
                    };
                    self.fallback_record(&json!({"kind": "bypass", "bypass": String::from_utf8_lossy(&rec.encode())}));
                    return self.dispatch_and_settle_unrecorded(req, path, Some(d.principal.workload.as_str()));
                }
                rk.refuse(
                    503,
                    &format!(
                        "the Guard's store cannot be used ({other}); declared policy is {}: not sent",
                        if action == FailAction::Hold {
                            "hold, which needs the store, so the call is refused"
                        } else {
                            "fail-closed"
                        }
                    ),
                    "deny",
                    None,
                )
            }
            AdmitError::Store(other) => {
                let why = format!("the Guard's store failed ({other}): not sent");
                rk.refuse(503, &why, "deny", None)
            }
        }
    }

    // ---------------------------------------------------------- dispatch

    #[allow(clippy::too_many_arguments)]
    fn shadow_forward(
        self: &Arc<Self>,
        req: &Request,
        path: &str,
        mut d: GuardDecision,
        rk: &ReplyKind,
        bundle: &PolicyBundle,
        outcome: GuardOutcome,
        reasons: Vec<String>,
    ) -> Response {
        d.outcome = outcome;
        d.enforced = false;
        d.prevented = false;
        d.dispatched = true;
        d.reasons = reasons;
        d.reasons.push("shadow: the original request is forwarded once; nothing is prevented".into());
        let _ = self.save(&d, false, None);
        self.dispatch_and_settle(req, path, d, rk, None, bundle, true)
    }

    fn forward_plain(&self, req: &Request, path: &str, actor: Option<&str>) -> Response {
        let mut r = self.upstream_request(req, path, actor);
        r.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
        match self.fetch_upstream(&r) {
            Ok(resp) => resp,
            // With no ledger it is not known how far the request got.
            Err(e) => json_response(
                502,
                &json!({"error": format!("the provider is unreachable: {e}"),
                    "guard": guard_error(502, "deny", json!({"sent": "unknown", "retry": "do_not_repeat"}))}),
            ),
        }
    }

    /// Session plumbing (initialize, GET and DELETE on the MCP endpoint, `tools/list`). A reply that is a stream passes
    /// through as it is produced; `tools/list` is read event by event from it, so a list that arrives as a stream still
    /// pins the tools.
    fn forward_plumbing(self: &Arc<Self>, req: &Request, path: &str, tools_list: bool, actor: Option<&str>) -> Response {
        let mut r = self.upstream_request(req, path, actor);
        r.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
        match self.upstream.send_maybe_stream(&r, crate::transport::can_stream()) {
            crate::upstream::Sent::Reply(rel) => {
                if tools_list {
                    // M3: pin what each tool says it does.
                    self.observe_tools_list(rel.status, header(&rel.headers, "content-type").unwrap_or(""), &rel.body);
                }
                Response { status: rel.status, headers: rel.headers, body: rel.body }
            }
            crate::upstream::Sent::Stream(h) => {
                let (g, status) = (self.clone(), h.status);
                let (g2, mut buf) = (g.clone(), Vec::<u8>::new());
                let seen = Arc::new(AtomicBool::new(false));
                let seen2 = seen.clone();
                let on_chunk: Option<crate::transport::OnChunk> = tools_list.then(|| {
                    Box::new(move |c: &[u8]| {
                        buf.extend_from_slice(c);
                        // Whole events only: an event ends at a blank line.
                        while let Some((end, len)) = event_end(&buf) {
                            let event: Vec<u8> = buf.drain(..end + len).collect();
                            let text = String::from_utf8_lossy(&event).replace("\r\n", "\n");
                            if let Some(msgs) = crate::pins::rpc_messages("text/event-stream", text.as_bytes())
                                && let Some(m) = msgs.iter().find(|m| m["result"]["tools"].is_array())
                            {
                                seen.store(true, Ordering::SeqCst);
                                g.observe_tools_list(status, "application/json", m.to_string().as_bytes());
                            }
                        }
                        if buf.len() > 4 * 1024 * 1024 {
                            buf.clear();
                        }
                    }) as crate::transport::OnChunk
                });
                let on_end: Option<crate::transport::OnEnd> = tools_list.then(|| {
                    Box::new(move |_| {
                        // A list that never arrived readable: the tools stay unverified (observe says so).
                        if !seen2.load(Ordering::SeqCst) {
                            g2.observe_tools_list(status, "text/event-stream", b"");
                        }
                    }) as crate::transport::OnEnd
                });
                crate::transport::offer(crate::transport::StreamOut { body: h.body, on_chunk, on_end });
                Response { status, headers: h.headers, body: vec![] }
            }
            crate::upstream::Sent::NotSent(e) | crate::upstream::Sent::Unknown(e) => json_response(
                502,
                &json!({"error": format!("the provider is unreachable: {e}"),
                    "guard": guard_error(502, "deny", json!({"sent": "unknown", "retry": "do_not_repeat"}))}),
            ),
        }
    }

    /// Settle a call whose reply streamed, now that the stream has ended (or been cut).
    fn settle_stream(
        &self,
        mut d: GuardDecision,
        status: u16,
        shadow: bool,
        read_only: bool,
        end: crate::transport::StreamEnd,
    ) {
        use crate::transport::StreamEnd;
        match end {
            StreamEnd::Complete => {
                if !shadow {
                    let state = match status {
                        200..=299 => ReservationState::Committed,
                        400..=499 => ReservationState::Released,
                        _ => ReservationState::Unknown,
                    };
                    let _ = self.store.settle_reservations(d.id.as_str(), state, None);
                }
                d.reasons
                    .push(format!("dispatched once; the provider answered {status} and its stream ended normally"));
                let _ = self.save(&d, true, Some(status));
            }
            StreamEnd::Cut(why) => {
                if !shadow {
                    let _ = self.store.settle_reservations(d.id.as_str(), ReservationState::Unknown, None);
                }
                if read_only {
                    d.reasons.push(format!("dispatched once; the provider answered {status}; the stream was cut ({why}); the call only reads"));
                    let _ = self.save(&d, true, Some(status));
                } else {
                    d.reasons.push(format!("outcome unknown: the stream was cut ({why}). The action may have happened; it is not repeated automatically"));
                    let _ = self.save(&d, true, None);
                }
            }
        }
    }

    /// Fail-open with no ledger: forward once without any bookkeeping.
    fn dispatch_and_settle_unrecorded(&self, req: &Request, path: &str, actor: Option<&str>) -> Response {
        self.forward_plain(req, path, actor)
    }

    pub(crate) fn upstream_request(&self, req: &Request, path: &str, actor: Option<&str>) -> Request {
        let cfg = self.cfg();
        let mut headers: Vec<(String, String)> = req
            .headers
            .iter()
            .filter(|(k, _)| {
                let k = k.to_ascii_lowercase();
                // The agent's Guard credential (and any claimed tenant/agent
                // identity) must never reach the provider.
                !matches!(
                    k.as_str(),
                    "authorization"
                        | "x-geo-agent-key"
                        | "x-geo-actor"
                        | "x-tenant"
                        | "x-geo-tenant"
                        | "geo-requested-by"
                        | "x-geo-verified-subject"
                        | "connection"
                        | "content-length"
                        | "transfer-encoding"
                )
            })
            .cloned()
            .collect();
        for (k, v) in &cfg.upstream_headers {
            headers.retain(|(h, _)| !h.eq_ignore_ascii_case(k));
            headers.push((k.clone(), v.clone()));
        }
        // ADR-0052 slice 16a: stamp the authenticated agent id onto forwarded upstream requests when enabled,
        // replacing any client- or config-supplied value so Explore's controlled gateway attributes the hop.
        if cfg.stamp_actor_header
            && let Some(agent_id) = actor
        {
            headers.retain(|(h, _)| !h.eq_ignore_ascii_case("x-geo-actor"));
            headers.push(("X-Geo-Actor".into(), agent_id.to_string()));
        }
        // A TLS provider is addressed by its certificate name (transport, not semantics: the same
        // in shadow and enforce). Plain HTTP keeps the agent's Host, as before.
        if let Some(h) = self.upstream.host_header() {
            headers.retain(|(k, _)| !k.eq_ignore_ascii_case("host"));
            headers.push(("Host".into(), h));
        }
        Request { method: req.method.clone(), path: path.to_string(), headers, body: req.body.clone() }
    }

    /// One request to the provider over a fresh connection (lookups, plumbing). A connection
    /// failure (including a refused certificate) is an error: nothing was sent.
    pub(crate) fn fetch_upstream(&self, req: &Request) -> std::io::Result<Response> {
        let mut req = req.clone();
        if let Some(h) = self.upstream.host_header() {
            req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("host"));
            req.headers.push(("Host".into(), h));
        }
        self.upstream.fetch(&req)
    }

    /// Send the request once, record what happened and answer the agent.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_and_settle(
        self: &Arc<Self>,
        req: &Request,
        path: &str,
        mut d: GuardDecision,
        rk: &ReplyKind,
        intent: Option<IntentClaim>,
        bundle: &PolicyBundle,
        shadow: bool,
    ) -> Response {
        let mut up = self.upstream_request(req, path, Some(d.principal.workload.as_str()));
        let ns = if shadow { "shadow" } else { "enforce" };
        // The Guard's own idempotency key for this intent (enforce only: shadow forwards the
        // original request unchanged).
        if !shadow
            && let Some(c) = &intent
            && let (Some(h), Some(k)) = (&c.key_header, &c.key)
        {
            if let Some(theirs) = header(&up.headers, h)
                && theirs != k
            {
                d.reasons
                    .push(format!("the agent's own {h} was replaced by the key the Guard derives for this action"));
            }
            up.headers.retain(|(n, _)| !n.eq_ignore_ascii_case(h));
            up.headers.push((h.clone(), k.clone()));
        }
        // Test hook for the gap between the durable dispatch record and the send (M3): die before
        // anything is written to the provider. Does nothing when unset.
        #[cfg(feature = "test-hooks")]
        if !shadow && std::env::var_os("GEO_GUARD_TEST_CRASH_BEFORE_SEND").is_some() {
            std::process::abort();
        }
        // Under a declared receipt lookup a 2xx is an acknowledgement, in shadow as in enforce.
        let declared = Self::contract_for(bundle, &d.tool, &d.operation).and_then(|k| k.receipt.clone());
        let t_send = std::time::Instant::now();
        // A reply streams through unless the operation has an intent or a limit: those are read in full, as before.
        let has_limit = bundle.limits.iter().any(|l| l.tool == d.tool && l.operation == d.operation);
        let may_stream = intent.is_none() && declared.is_none() && !has_limit && crate::transport::can_stream();
        let result = match self.upstream.send_maybe_stream(&up, may_stream) {
            crate::upstream::Sent::Stream(h) => Dispatch::Stream(h),
            crate::upstream::Sent::NotSent(m) => Dispatch::NotSent(m),
            crate::upstream::Sent::Unknown(m) => Dispatch::Unknown(m),
            crate::upstream::Sent::Reply(r) => Dispatch::Reply(r),
        };
        self.telemetry.phase("send", t_send.elapsed());
        match &result {
            Dispatch::NotSent(_) => self.telemetry.count("geo_guard.provider_errors", &[("kind", "not_sent")]),
            Dispatch::Unknown(_) => self.telemetry.count("geo_guard.provider_errors", &[("kind", "outcome_unknown")]),
            _ => {}
        }
        // Test hook (M3, the optional real-provider case): the provider's reply arrived and is
        // discarded, as if it had been lost on the way back. Does nothing when unset.
        #[cfg(feature = "test-hooks")]
        let result = match result {
            Dispatch::Reply(_) if !shadow && std::env::var_os("GEO_GUARD_TEST_LOSE_REPLY").is_some() => {
                Dispatch::Unknown("no reply from the provider (test: the reply was discarded)".into())
            }
            r => r,
        };
        // Test hook for the commit/record gap (R15c): die after the provider
        // replied and before the outcome is written locally.
        #[cfg(feature = "test-hooks")]
        if matches!(result, Dispatch::Reply(_))
            && std::env::var_os("GEO_GUARD_TEST_CRASH_AFTER_UPSTREAM").is_some()
            && !shadow
        {
            std::process::abort();
        }
        let now = (self.clock)();
        if let Dispatch::Reply(rel) = &result {
            self.note_provider_clock(&rel.headers, now);
            // ADR-0072: capture authoritative 2xx read responses into VerifiedReadCache
            // for freshness watchdogs and wire-level provenance argument pinning.
            if (200..300).contains(&rel.status)
                && let Some(vr) = crate::primitives::capture_verified_read(
                    &self.cfg().primitives,
                    &d.tool,
                    &d.operation,
                    &d.arguments,
                    &rel.headers,
                    &rel.body,
                    now,
                )
            {
                self.primitives
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .record_verified_read(vr);
            }
        }
        match result {
            Dispatch::Reply(rel) if declared.is_some() => {
                let rl = declared.as_ref().expect("declared");
                let class = crate::receipt::reply_class(rl, rel.status, &rel.body);
                let body: J = serde_json::from_slice(&rel.body).unwrap_or(J::Null);
                let effect_id = body["id"].as_str().map(str::to_string);
                let (rec_class, rec_status) = crate::receipt::class_of(rl, &body);
                use crate::receipt::Reply;
                let (to, res, effect, words) = match class {
                    Reply::Acknowledged => (
                        IntentState::Acknowledged,
                        ReservationState::Unknown,
                        Some(rec_class.effect()),
                        format!(
                            "the provider acknowledged it ({}{}); that is not a confirmed effect until the provider's own record shows it",
                            rel.status,
                            rec_status.as_deref().map(|s| format!(", its record says {s}")).unwrap_or_default()
                        ),
                    ),
                    Reply::Ambiguous => (
                        IntentState::OutcomeUnknown,
                        ReservationState::Unknown,
                        None,
                        format!(
                            "the provider answered {}, which does not show whether an attempt took effect: the outcome is unknown",
                            rel.status
                        ),
                    ),
                    Reply::Refused => (
                        IntentState::RejectedWithoutEffect,
                        ReservationState::Released,
                        Some(EffectStatus::Aborted),
                        format!("the provider refused it ({}): no effect", rel.status),
                    ),
                    Reply::Unknown => (
                        IntentState::OutcomeUnknown,
                        ReservationState::Unknown,
                        None,
                        format!("the provider answered {}: the outcome is unknown", rel.status),
                    ),
                };
                if !shadow {
                    let _ = self.store.settle_reservations(
                        d.id.as_str(),
                        res,
                        intent.as_ref().map(|c| owner_guard(ns, c, now)),
                    );
                    if let Some(c) = &intent {
                        let _ = self.store.intent_settle(
                            ns,
                            &c.tenant,
                            &c.intent,
                            &[IntentState::Dispatched, IntentState::OutcomeUnknown],
                            to,
                            Facts { provider_effect: effect_id.as_deref(), effect, confirmed_by: None },
                            &words,
                            Some((rel.status, &rel.body)),
                            Writer::Owner(c.fence),
                            now,
                        );
                    }
                    // The provider does not check the Guard's approvals: a record made after the
                    // approval expired is reported, never claimed as prevented.
                    if class == Reply::Acknowledged
                        && let (Some(ap), Some(created)) = (&d.approval, body["created"].as_u64())
                        && let Ok(Some(a)) = self.store.approval(ap.as_str())
                        && created * 1000 > a.expires_at_ms
                    {
                        let why = format!(
                            "approval {ap} expired before the provider recorded the effect (provider time {} s after the deadline); the provider does not check approvals, so the Guard could not prevent this",
                            (created * 1000 - a.expires_at_ms) / 1000
                        );
                        d.reasons.push(why.clone());
                        let _ = self.evidence.control(
                            "approval_lapsed_at_commit",
                            json!({"decision": d.id.as_str(), "approval": ap.as_str(), "detail": why}),
                            now,
                        );
                    }
                }
                d.reasons.push(format!("dispatched once; {words}"));
                let _ = self.save_as(&d, true, Some(rel.status), true);
                let mut headers = rel.headers.clone();
                headers.retain(|(k, _)| {
                    !k.eq_ignore_ascii_case("transfer-encoding")
                        && !k.eq_ignore_ascii_case("content-length")
                        && !k.eq_ignore_ascii_case("connection")
                });
                if class == Reply::Acknowledged {
                    headers.push(("Guard-Effect".into(), "acknowledged".into()));
                } else if matches!(class, Reply::Ambiguous | Reply::Unknown) {
                    headers.push(("Guard-Outcome".into(), "unknown".into()));
                }
                Response { status: rel.status, headers, body: rel.body }
            }
            Dispatch::Reply(rel) => {
                let committed = (200..300).contains(&rel.status);
                let refused = (400..500).contains(&rel.status);
                if !shadow {
                    let _ = self.store.settle_reservations(
                        d.id.as_str(),
                        if committed {
                            ReservationState::Committed
                        } else if refused {
                            ReservationState::Released
                        } else {
                            ReservationState::Unknown
                        },
                        intent.as_ref().map(|c| owner_guard(ns, c, now)),
                    );
                    if let Some(c) = &intent {
                        let effect = serde_json::from_slice::<J>(&rel.body)
                            .ok()
                            .and_then(|j| j["id"].as_str().map(str::to_string));
                        let to = if committed {
                            IntentState::Confirmed
                        } else if refused {
                            IntentState::RejectedWithoutEffect
                        } else {
                            IntentState::OutcomeUnknown
                        };
                        let _ = self.store.intent_transition(
                            ns,
                            &c.tenant,
                            &c.intent,
                            &[IntentState::Dispatched, IntentState::OutcomeUnknown],
                            to,
                            effect.as_deref(),
                            &format!("the provider answered {}", rel.status),
                            Some((rel.status, &rel.body)),
                            Writer::Owner(c.fence),
                            now,
                        );
                    }
                }
                d.reasons.push(format!("dispatched once; the provider answered {}", rel.status));
                let _ = self.save(&d, true, Some(rel.status));
                let mut headers = rel.headers.clone();
                headers.retain(|(k, _)| {
                    !k.eq_ignore_ascii_case("transfer-encoding")
                        && !k.eq_ignore_ascii_case("content-length")
                        && !k.eq_ignore_ascii_case("connection")
                });
                Response { status: rel.status, headers, body: rel.body }
            }
            Dispatch::Stream(h) => {
                let status = h.status;
                let mut headers = h.headers.clone();
                headers.retain(|(k, _)| {
                    !k.eq_ignore_ascii_case("transfer-encoding")
                        && !k.eq_ignore_ascii_case("content-length")
                        && !k.eq_ignore_ascii_case("connection")
                });
                let read_only = matches!(up.method.as_str(), "GET" | "HEAD");
                let me = self.clone();
                crate::transport::offer(crate::transport::StreamOut {
                    body: h.body,
                    on_chunk: None,
                    on_end: Some(Box::new(move |end| me.settle_stream(d, status, shadow, read_only, end))),
                });
                Response { status, headers, body: vec![] }
            }
            Dispatch::NotSent(e) => {
                // Definitely no effect: capacity returns, the intent may be attempted again.
                d.dispatched = false;
                d.reasons.push(format!("the provider was unreachable ({e}): nothing was sent"));
                if !shadow {
                    let _ = self.store.settle_reservations(
                        d.id.as_str(),
                        ReservationState::Released,
                        intent.as_ref().map(|c| owner_guard(ns, c, now)),
                    );
                    if let Some(c) = &intent {
                        let _ = self.store.intent_transition(
                            ns,
                            &c.tenant,
                            &c.intent,
                            &[IntentState::Dispatched, IntentState::OutcomeUnknown],
                            IntentState::RejectedWithoutEffect,
                            None,
                            "the provider was unreachable; nothing was sent",
                            None,
                            Writer::Owner(c.fence),
                            now,
                        );
                    }
                }
                let cause = FailCause::UpstreamOutage;
                d.fail_cause = Some(cause);
                let declared = policy::fail_action(bundle, &d.operation, cause);
                // There is no provider to forward to: fail-open cannot apply.
                d.fail_action = Some(if declared == FailAction::FailOpen { FailAction::FailClosed } else { declared });
                let _ = self.save(&d, true, None);
                let msg = format!(
                    "the provider is unreachable ({e}); nothing was sent{}",
                    if declared == FailAction::FailOpen {
                        " (fail-open cannot apply: there is no provider to forward to)"
                    } else {
                        ""
                    }
                );
                if declared == FailAction::Hold {
                    rk.held(&msg, None, None)
                } else {
                    rk.refuse(502, &msg, "deny", None)
                }
            }
            Dispatch::Unknown(e) => {
                // The request may have been committed: capacity stays held and the
                // intent is outcome_unknown until the provider is asked.
                d.reasons.push(format!("outcome unknown: {e}"));
                if !shadow {
                    let _ = self.store.settle_reservations(
                        d.id.as_str(),
                        ReservationState::Unknown,
                        intent.as_ref().map(|c| owner_guard(ns, c, now)),
                    );
                    if let Some(c) = &intent {
                        let _ = self.store.intent_transition(
                            ns,
                            &c.tenant,
                            &c.intent,
                            &[IntentState::Dispatched, IntentState::OutcomeUnknown],
                            IntentState::OutcomeUnknown,
                            None,
                            &e,
                            None,
                            Writer::Owner(c.fence),
                            now,
                        );
                    }
                }
                let _ = self.save(&d, true, None);
                let mut r = rk.refuse(
                    504,
                    &format!("outcome unknown: {e}. The action may have happened; it is not repeated automatically"),
                    "unknown",
                    None,
                );
                r.headers.push(("Guard-Outcome".into(), "unknown".into()));
                r
            }
        }
    }
}

/// Where the first complete server-sent event in `buf` ends: (offset of the blank line, its length).
fn event_end(buf: &[u8]) -> Option<(usize, usize)> {
    (0..buf.len().saturating_sub(1)).find_map(|i| {
        if buf[i..].starts_with(b"\n\n") {
            Some((i, 2))
        } else if buf[i..].starts_with(b"\r\n\r\n") {
            Some((i, 4))
        } else {
            None
        }
    })
}

fn amount_value(kind: LimitKind, micros: i64) -> Value {
    match kind {
        LimitKind::Spend => Value::Dec(format!("{}.{:06}", micros / 1_000_000, micros % 1_000_000)),
        LimitKind::Count => Value::Int(micros.to_string()),
    }
}

// ----------------------------------------------------- replies to agents

/// The machine-readable part of every refusal an agent gets (HTTP replies and MCP tool errors alike), added
/// to `guard` beside the earlier `decision`, `reason` and `detail`, which do not change:
/// - `code`: a stable name for why (`refused_by_policy`, `held_for_approval`, `guard_unavailable`, `busy`,
///   `subscription_suspended` for the licence's own refusal, ...);
/// - `sent`: whether the call reached the provider: `"no"`, or `"unknown"` when it may have;
/// - `retry`: `"no"`, `"later"` (the same call may be tried again), `"after_approval"`, or `"do_not_repeat"`
///   (the outcome is unknown: look it up before trying again).
pub fn guard_fields(status: u16, verdict: &str) -> (&'static str, &'static str, &'static str) {
    match (verdict, status) {
        ("hold", _) => ("held_for_approval", "no", "after_approval"),
        ("unknown", _) => ("outcome_unknown", "unknown", "do_not_repeat"),
        (_, 400) => ("bad_request", "no", "no"),
        (_, 401) => ("unauthenticated", "no", "no"),
        // The licence's own refusal (B13, ADR-0062): the shop's subscription is wound down or stopped. Not a policy
        // denial, and never worth repeating as it is: the same call stays refused until a newer lease restores the shop.
        (_, 402) => ("subscription_suspended", "no", "no"),
        (_, 403) => ("refused_by_policy", "no", "no"),
        (_, 409) => ("conflict", "no", "no"),
        (_, 413) => ("body_too_large", "no", "no"),
        (_, 502) => ("provider_unreachable", "no", "later"),
        (_, 503) => ("guard_unavailable", "no", "later"),
        _ => ("refused", "no", "no"),
    }
}

/// `guard` for a refusal: the decision plus [`guard_fields`] (and `extra` entries such as `reason`).
pub fn guard_error(status: u16, verdict: &str, extra: J) -> J {
    let (code, sent, retry) = guard_fields(status, verdict);
    let mut g = json!({"decision": verdict, "code": code, "sent": sent, "retry": retry});
    if let (Some(m), Some(e)) = (g.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            m.insert(k.clone(), v.clone());
        }
    }
    g
}

struct ReplyKind {
    mcp: bool,
    rpc_id: Option<J>,
}

impl ReplyKind {
    fn body(&self, status: u16, msg: &str, verdict: &str, extra: J) -> Response {
        self.coded_body(status, msg, verdict, None, extra)
    }

    /// `reason_code`: a more specific cause beside the general `code` (which does not change), for example
    /// `limit_exceeded` beside `refused_by_policy`.
    fn coded_body(&self, status: u16, msg: &str, verdict: &str, reason_code: Option<&str>, extra: J) -> Response {
        let mut g = guard_error(status, verdict, json!({"reason": msg, "detail": extra}));
        if let (Some(rc), Some(o)) = (reason_code, g.as_object_mut()) {
            o.insert("reason_code".into(), json!(rc));
        }
        if self.mcp {
            json_response(
                200,
                &json!({"jsonrpc": "2.0", "id": self.rpc_id.clone().unwrap_or(J::Null),
                    "result": {"content": [{"type": "text", "text": format!("{}: {msg}", if verdict == "hold" { "held by the Guard" } else { "refused by the Guard" })}],
                    "isError": true, "structuredContent": {"guard": g}}}),
            )
        } else {
            json_response(
                status,
                &json!({"error": format!("{}: {msg}", if verdict == "hold" { "held by the Guard" } else { "refused by the Guard" }), "guard": g}),
            )
        }
    }

    fn refuse(&self, status: u16, msg: &str, verdict: &str, extra: Option<J>) -> Response {
        self.body(status, msg, verdict, extra.unwrap_or(J::Null))
    }

    fn refuse_coded(&self, status: u16, msg: &str, reason_code: &str, detail: J) -> Response {
        self.coded_body(status, msg, "deny", Some(reason_code), detail)
    }

    fn held(&self, msg: &str, approval: Option<String>, expires: Option<u64>) -> Response {
        let mut r =
            self.body(202, msg, "hold", json!({"approval": approval, "status": "pending", "expires_at_ms": expires}));
        if !self.mcp {
            r.headers.push(("Guard-Held".into(), approval.unwrap_or_default()));
        }
        r
    }
}

/// What one call's rule verdicts add up to: any refusal (or a verdict the rule could not reach) refuses, otherwise any
/// hold holds. `start` is the outcome so far; the reasons are appended in rule order. One function for `decide` and the
/// tripwires, so they cannot fold differently.
pub(crate) fn fold_evals(evals: &[Eval], start: GuardOutcome, reasons: &mut Vec<String>) -> GuardOutcome {
    let mut outcome = start;
    for e in evals {
        match e.decision {
            Dec::Deny | Dec::Unknown => {
                outcome = GuardOutcome::Deny;
                reasons.push(format!("{}: {}", e.rule, e.reason));
            }
            Dec::Hold if outcome != GuardOutcome::Deny => {
                outcome = GuardOutcome::Hold;
                reasons.push(format!("{}: {}", e.rule, e.reason));
            }
            _ => {}
        }
    }
    outcome
}

/// A pre-decision failure (the store could not be read).
pub struct Refusal(String);

impl Refusal {
    fn store(e: StoreError) -> Refusal {
        Refusal(format!("the Guard's store failed ({e}): the call was not sent"))
    }

    fn into_response(self, g: &Arc<Guard>, d: GuardDecision, rk: &ReplyKind, _enforce: bool) -> Response {
        g.finish_refusal(d, GuardOutcome::Deny, vec![self.0.clone()], None);
        rk.refuse(503, &self.0, "deny", None)
    }
}

// ----------------------------------------------------------- utilities

fn short(i: &Id) -> String {
    i.as_str().chars().take(19).collect()
}

fn fmt_micros(m: i64) -> String {
    format!("{}.{:02}", m / 1_000_000, (m % 1_000_000) / 10_000)
}

/// The words and the structured `detail` of a refusal by a limit. A spend limit counts in millionths of its unit, a
/// count limit in calls (its numbers are not millionths, which is what made the earlier text read "0.00 of 0.00").
/// `detail.resets_at_ms` is when the window next starts (null for a cap that never resets): the answer to "tomorrow
/// instead of no". The general `code` stays `refused_by_policy` and `retry` stays `no`, so a client written before this
/// existed keeps working; `reason_code` carries `limit_exceeded`.
fn limit_refusal(id: &Id, def: Option<&GuardLimit>, used: i64, cap: i64, requested: i64, now_ms: u64) -> (String, J) {
    let count = def.is_none_or(|l| l.kind == LimitKind::Count);
    let show = |n: i64| if count { n.to_string() } else { fmt_micros(n) };
    let window = def.and_then(|l| l.window_seconds);
    let resets = window.map(|w| (now_ms / 1000 / w.max(1) + 1) * w.max(1) * 1000);
    let why = if count {
        format!(
            "limit {id} would be exceeded ({} of {} calls already counted for this scope); refused before dispatch",
            show(used),
            show(cap)
        )
    } else {
        format!(
            "limit {id} would be exceeded ({} of {} already reserved for this scope; this call adds {}); refused before dispatch",
            show(used),
            show(cap),
            show(requested)
        )
    };
    let detail = json!({
        "limit": id.as_str(),
        "kind": if count { "count" } else { "spend" },
        "operation": def.map(|l| l.operation.clone()),
        "scope": def.map(|l| l.scope.clone()).unwrap_or_default(),
        "used": show(used),
        "requested": show(requested),
        "cap": show(cap),
        "window_seconds": window,
        "resets_at_ms": resets.map(|r| r.to_string()),
    });
    (why, detail)
}

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn unpct(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            // The two hex digits are read as bytes: slicing the text (`&s[i + 1..i + 3]`) panics when a character
            // of more than one byte follows the '%' (a raw Kannada or Hindi letter in a form body, 25 Nov 2026).
            b'%' if i + 2 < b.len() => {
                if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
                {
                    out.push(v);
                    i += 2;
                } else {
                    out.push(b'%');
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn summarize(op: &str, args: &BTreeMap<String, Value>, why: &str) -> String {
    let shown: Vec<String> = util::redact_args(args)
        .iter()
        .filter(|(k, _)| k.as_str() != "approval")
        .filter_map(|(k, v)| util::scalar_text(v).map(|t| format!("{k} {t}")))
        .take(6)
        .collect();
    format!("{op}: {} ({why})", shown.join(", "))
}

/// The header in which an agent names the people who asked it for a call (B37, ADR-0061): approver ids, separated by
/// commas. Guard records them on a hold it makes and lets none of them decide it; it never forwards the header.
pub const REQUESTED_BY: &str = "geo-requested-by";

/// The people a request says asked for it (empty when it names nobody), or why the header is refused.
fn requesters_of(req: &Request) -> Result<Vec<Id>, String> {
    let Some(h) = header(&req.headers, REQUESTED_BY) else { return Ok(vec![]) };
    let mut out: Vec<Id> = vec![];
    for name in h.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        let Ok(i) = Id::new(name) else {
            return Err(format!(
                "Geo-Requested-By names {:?}, which is not an approver id (letters, digits and . _ : / @ + -)",
                name.chars().take(64).collect::<String>()
            ));
        };
        if !out.contains(&i) {
            out.push(i);
        }
    }
    if out.len() > 8 {
        return Err("Geo-Requested-By names more than 8 people".into());
    }
    Ok(out)
}

/// The credential of a request and the request path without it. A path
/// prefix `/_geo_agent/<credential>` serves clients that cannot set headers.
fn extract_credential(req: &Request) -> (Option<String>, String) {
    if let Some(rest) = req.path.strip_prefix("/_geo_agent/") {
        let (tok, tail) = rest.split_once('/').map_or((rest, String::new()), |(t, r)| (t, format!("/{r}")));
        return (Some(tok.to_string()), if tail.is_empty() { "/".into() } else { tail });
    }
    let bearer = header(&req.headers, "authorization").and_then(|a| {
        let (s, t) = a.split_once(' ')?;
        s.eq_ignore_ascii_case("bearer").then(|| t.trim().to_string())
    });
    (bearer.or_else(|| header(&req.headers, "x-geo-agent-key").map(str::to_string)), req.path.clone())
}

/// Who a request says it is, without asking the store: a hash of its credential (or `none`). Used to count calls
/// in flight per credential before any real work is done.
pub fn credential_key(req: &Request) -> String {
    match extract_credential(req).0 {
        Some(t) => util::sha256_hex(&t)[..16].to_string(),
        None => match header(&req.headers, crate::transport::VERIFIED_SUBJECT) {
            Some(s) => util::sha256_hex(s)[..16].to_string(),
            None => "none".into(),
        },
    }
}

fn args_of(body: &[u8]) -> BTreeMap<String, Value> {
    match geo_contracts::json::parse(body).map(|j| Value::from_plain_json(&j)) {
        Ok(Value::Map(m)) => m,
        _ => BTreeMap::new(),
    }
}

/// The arguments of a REST body: JSON (strict: duplicate keys refused) or a form
/// (`application/x-www-form-urlencoded`, as Stripe-style providers take; `metadata[x]` stays one
/// key; a repeated key is refused). An empty body has no arguments.
fn body_args(req: &Request) -> Result<BTreeMap<String, Value>, String> {
    if req.body.is_empty() {
        return Ok(BTreeMap::new());
    }
    let ct = header(&req.headers, "content-type").unwrap_or("").to_ascii_lowercase();
    if ct.starts_with("application/x-www-form-urlencoded") {
        let text = std::str::from_utf8(&req.body).map_err(|_| "a form body that is not text".to_string())?;
        let mut out = BTreeMap::new();
        for kv in text.split('&').filter(|s| !s.is_empty()) {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            if out.insert(unpct(k), Value::Str(unpct(v))).is_some() {
                return Err(format!("a form body that repeats {}", unpct(k)));
            }
        }
        return Ok(out);
    }
    match geo_contracts::json::parse(&req.body).map(|j| Value::from_plain_json(&j)) {
        Ok(Value::Map(m)) => Ok(m),
        Ok(_) => Err("a body that is not a JSON object".into()),
        Err(_) => Err("a body that is not exactly readable JSON (or has duplicate keys)".into()),
    }
}

fn query_args(path: &str) -> BTreeMap<String, Value> {
    let Some((_, q)) = path.split_once('?') else { return BTreeMap::new() };
    q.split('&')
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (!k.is_empty()).then(|| (unpct(k), Value::Str(unpct(v))))
        })
        .collect()
}

/// MCP methods that are session plumbing (never refused as unlisted; `tools/list` replies are
/// pinned). Under `unlisted_tools = "deny"` every other method is refused.
fn mcp_session_method(m: &str) -> bool {
    matches!(m, "initialize" | "ping" | "tools/list") || m.starts_with("notifications/")
}

fn classify(bundle: &PolicyBundle, req: &Request, path: &str, deny: bool) -> (Kind, BTreeMap<String, Value>) {
    let bare = path.split('?').next().unwrap_or("");
    let rest: Vec<(&str, &str, &str)> = bundle
        .routes
        .iter()
        .filter(|r| r.kind == RouteKind::Rest)
        .map(|r| (r.method.as_deref().unwrap_or("POST"), r.path.as_str(), r.operation.as_str()))
        .collect();
    let mcp_path = rest.iter().find(|(_, _, op)| *op == "mcp").map(|(_, p, _)| *p);
    if mcp_path == Some(bare) {
        if req.method != "POST" {
            return (Kind::Plumbing { tools_list: false }, BTreeMap::new());
        }
        // A body the Guard cannot read exactly (not JSON, duplicate keys that two parsers could
        // read differently, a batch that hides a tool call among messages) is never waved
        // through as plumbing: enforce refuses it, shadow forwards it and records the bypass.
        let strict = geo_contracts::json::parse(&req.body).is_ok();
        let msg: J = if strict { serde_json::from_slice(&req.body).unwrap_or(J::Null) } else { J::Null };
        if !strict || msg.is_array() {
            let what = if msg.is_array() { "a batched MCP message" } else { "an unreadable MCP message" };
            return (Kind::Unlisted { what: what.into(), rpc_id: None }, BTreeMap::new());
        }
        let method = msg["method"].as_str().unwrap_or("");
        if method != "tools/call" {
            if deny && !mcp_session_method(method) && !msg["method"].is_null() {
                return (
                    Kind::Unlisted { what: format!("the MCP method {method}"), rpc_id: msg.get("id").cloned() },
                    BTreeMap::new(),
                );
            }
            return (Kind::Plumbing { tools_list: method == "tools/list" }, BTreeMap::new());
        }
        let name = msg["params"]["name"].as_str().unwrap_or("");
        let rpc_id = (!msg["id"].is_null()).then(|| msg["id"].clone());
        let args = serde_json::to_vec(&msg["params"]["arguments"]).map(|b| args_of(&b)).unwrap_or_default();
        return match bundle.routes.iter().find(|r| r.kind == RouteKind::Mcp && r.path == name) {
            Some(r) => (Kind::Mcp { op: r.operation.clone(), name: name.to_string(), rpc_id }, args),
            None => (Kind::Unlisted { what: format!("MCP tool {name}"), rpc_id }, args),
        };
    }
    // Exact or templated whole-path matches only. The gateway's prefix rule (a
    // route also covers `route/...`) would silently widen what a policy covers:
    // the Guard does not guess.
    let mut best: Option<(usize, &str, BTreeMap<String, String>)> = None;
    for (m, route, op) in rest.iter().filter(|(_, _, op)| *op != "mcp") {
        if !m.eq_ignore_ascii_case(&req.method) {
            continue;
        }
        let params = if *route == bare {
            Some(BTreeMap::new())
        } else {
            geo_gateway::double::recording::match_template(route, bare)
        };
        if let Some(p) = params {
            let score = route.split('/').filter(|s| !s.is_empty() && !s.starts_with('{')).count();
            if best.as_ref().is_none_or(|(s, _, _)| score > *s) {
                best = Some((score, op, p));
            }
        }
    }
    match best {
        Some((_, op, params)) => {
            let mut args = query_args(path);
            match body_args(req) {
                Ok(b) => args.extend(b),
                // A body the Guard cannot read exactly is never decided on as if it were empty: a
                // rule would see a missing amount and could wave the call through.
                Err(why) => {
                    return (Kind::Unlisted { what: format!("{} {bare} with {why}", req.method), rpc_id: None }, args);
                }
            }
            // Path parameters are part of the call and win over the body.
            args.extend(params.into_iter().map(|(k, v)| (k, Value::Str(v))));
            (Kind::Rest { op: op.to_string() }, args)
        }
        None => (Kind::Unlisted { what: format!("{} {}", req.method, bare), rpc_id: None }, args_of(&req.body)),
    }
}

/// The operation and arguments a request resolves to under a bundle's routes: the same `classify` real calls go through.
/// `Err` says what it is instead (session plumbing, or a call the policy does not cover).
pub(crate) fn resolve_route(
    bundle: &PolicyBundle,
    req: &Request,
    deny_unlisted: bool,
) -> Result<(String, BTreeMap<String, Value>), String> {
    match classify(bundle, req, &req.path, deny_unlisted) {
        (Kind::Rest { op }, args) | (Kind::Mcp { op, .. }, args) => Ok((op, args)),
        (Kind::Plumbing { .. }, _) => Err("MCP session plumbing".into()),
        (Kind::Unlisted { what, .. }, _) => Err(what),
    }
}

impl Guard {
    /// Back up the store and the evidence while running (M5): this process's evidence appends are
    /// held back for the copy, and the result is checked with geo-verify against a fresh anchor.
    pub fn backup_now(&self, to: &std::path::Path) -> Result<J, String> {
        // Backup copies a database file: only the SQLite store can do it (a capability, not a trait method).
        let store = self.store.sqlite().ok_or(crate::backup::POSTGRES_BACKUP)?;
        let _hold = self.evidence.pause();
        crate::backup::backup(
            store,
            self.evidence.ledger(),
            self.evidence.root(),
            &self.cfg().tenant,
            to,
            (self.clock)(),
        )
    }

    /// The stored canonical bytes of a bundle (for rollback).
    pub fn store_bundle_bytes(&self, d: &Digest) -> Option<Vec<u8>> {
        self.store.bundle_bytes(d).ok().flatten()
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use crate::config::{Admin, Agent, ApprovalWebhook, Config};

    fn guard_for_spec(spec: J, tweak: impl FnOnce(&mut Config)) -> (tempfile::TempDir, Arc<Guard>) {
        let dir = tempfile::tempdir().unwrap();
        let bundle = crate::compile::compile(spec.to_string().as_bytes()).unwrap().bundle;
        let bundle_path = dir.path().join("bundle.json");
        std::fs::write(&bundle_path, bundle.encode()).unwrap();
        let mut cfg = Config {
            deployment: "dep-1".into(),
            tenant: "acme".into(),
            tool: "payments".into(),
            mode: "enforce".into(),
            upstream: "127.0.0.1:9".into(),
            state: dir.path().join("state.db"),
            bundle: bundle_path,
            admins: vec![Admin { id: "admin-1".into(), token_sha256: util::sha256_hex("tok-admin") }],
            agents: vec![Agent {
                id: "agent-py".into(),
                token_sha256: util::sha256_hex("tok-py"),
                tenant: "acme".into(),
                delegated_user: None,
                operations: vec![],
                cert_subject: None,
            }],
            ..Default::default()
        };
        tweak(&mut cfg);
        let g = Guard::new(cfg, Arc::new(|| 1_800_000_000_000), None).unwrap();
        (dir, g)
    }

    #[test]
    fn d81_nested_dotted_string_amounts_for_call_bound_approval_and_spend_limits() {
        let spec = json!({
            "schema": 1,
            "tenant": "acme",
            "tool": "payments",
            "name": "nested-money",
            "version": 1,
            "reviewed_by": "owner",
            "routes": [
                {"method": "POST", "path": "/v1/refunds", "operation": "refund"},
                {"method": "POST", "path": "/v1/payouts", "operation": "payout"}
            ],
            "rules": [
                {
                    "id": "refund-approval",
                    "kind": "call_bound_approval",
                    "operation": "refund",
                    "amount_field": "amount.value",
                    "threshold": "50.00",
                    "encoding": "string"
                },
                {
                    "id": "payout-currency",
                    "kind": "argument_allowlist",
                    "operation": "payout",
                    "field": "currency",
                    "allowed_suffixes": ["USD"]
                }
            ],
            "limits": [
                {
                    "id": "payout-cap",
                    "kind": "spend",
                    "operation": "payout",
                    "amount_field": "amount.value",
                    "scope": ["account_id"],
                    "cap": "100.00",
                    "encoding": "string"
                }
            ]
        });
        let (_dir, g) = guard_for_spec(spec, |_| {});
        let call = |path: &str, body: J| {
            g.handle(&Request {
                method: "POST".into(),
                path: path.into(),
                headers: vec![
                    ("Authorization".into(), "Bearer tok-py".into()),
                    ("Content-Type".into(), "application/json".into()),
                ],
                body: body.to_string().into_bytes(),
            })
        };

        // CallBoundApproval: nested string above threshold -> 202 Hold with amount recorded.
        let r = call("/v1/refunds", json!({"amount": {"value": "60.00", "currency": "USD"}}));
        assert_eq!(r.status, 202, "{}", String::from_utf8_lossy(&r.body));
        let aid = serde_json::from_slice::<J>(&r.body).unwrap()["guard"]["detail"]["approval"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(g.store.approval(&aid).unwrap().unwrap().amount, Some(Value::Str("60.00".into())));

        // CallBoundApproval: bare JSON number when encoding="string" -> 403 Deny!
        let r = call("/v1/refunds", json!({"amount": {"value": 60, "currency": "USD"}}));
        assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
        assert!(String::from_utf8_lossy(&r.body).contains("encoding"));

        // CallBoundApproval: bare JSON number EVEN BELOW threshold is refused when encoding="string"!
        let r = call("/v1/refunds", json!({"amount": {"value": 10, "currency": "USD"}}));
        assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
        assert!(String::from_utf8_lossy(&r.body).contains("encoding"));

        // Spend limit: bare JSON number when encoding="string" -> 403 Deny!
        let r = call("/v1/payouts", json!({"account_id": "acc-1", "currency": "USD", "amount": {"value": 30}}));
        assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
        assert!(String::from_utf8_lossy(&r.body).contains("payout-cap"));
        assert!(String::from_utf8_lossy(&r.body).contains("encoding"));

        // Spend limit: nested string exceeding cap -> 403 Deny citing payout-cap!
        let r = call("/v1/payouts", json!({"account_id": "acc-1", "currency": "USD", "amount": {"value": "150.00"}}));
        assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
        assert!(String::from_utf8_lossy(&r.body).contains("payout-cap"));
    }

    #[test]
    fn stamp_actor_header_strips_spoofed_value_and_stamps_authenticated_agent_when_enabled() {
        let spec = json!({
            "schema": 1,
            "tenant": "acme",
            "tool": "payments",
            "name": "actor",
            "version": 1,
            "reviewed_by": "owner",
            "routes": [{"method": "POST", "path": "/v1/refunds", "operation": "refund"}],
            "rules": [{"id": "r1", "kind": "argument_bound", "operation": "refund", "field": "amount", "max": "100"}]
        });
        let incoming = Request {
            method: "POST".into(),
            path: "/v1/refunds".into(),
            headers: vec![
                ("Authorization".into(), "Bearer tok-py".into()),
                ("X-Geo-Actor".into(), "spoofed-agent".into()),
                ("X-Custom".into(), "keep-me".into()),
            ],
            body: b"{}".to_vec(),
        };

        // Default (stamp_actor_header = false): strips spoofed X-Geo-Actor and does not add one.
        let (_d1, g_off) = guard_for_spec(spec.clone(), |_| {});
        let up_off = g_off.upstream_request(&incoming, "/v1/refunds", Some("agent-py"));
        assert!(header(&up_off.headers, "x-geo-actor").is_none());
        assert_eq!(header(&up_off.headers, "x-custom"), Some("keep-me"));

        // Enabled (stamp_actor_header = true): strips spoofed header and stamps authenticated agent id.
        let (_d2, g_on) = guard_for_spec(spec, |c| c.stamp_actor_header = true);
        let up_on = g_on.upstream_request(&incoming, "/v1/refunds", Some("agent-py"));
        assert_eq!(header(&up_on.headers, "x-geo-actor"), Some("agent-py"));
        assert_eq!(
            up_on.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("x-geo-actor")).count(),
            1,
            "only one X-Geo-Actor header must be present"
        );
    }

    #[test]
    fn approval_webhook_failure_never_blocks_or_alters_hold_decision() {
        let spec = json!({
            "schema": 1,
            "tenant": "acme",
            "tool": "payments",
            "name": "wh",
            "version": 1,
            "reviewed_by": "owner",
            "routes": [{"method": "POST", "path": "/v1/refunds", "operation": "refund"}],
            "rules": [{"id": "r1", "kind": "call_bound_approval", "operation": "refund", "amount_field": "amount", "threshold": "50.00"}]
        });
        let (_dir, g) = guard_for_spec(spec, |c| {
            c.approval_webhook = Some(ApprovalWebhook {
                url: "http://127.0.0.1:1/unreachable-hook".into(),
                secret: "whsec_test".into(),
                timeout_ms: Some(100),
                max_retries: Some(0),
                backoff_ms: Some(0),
            });
        });
        let t0 = std::time::Instant::now();
        let r = g.handle(&Request {
            method: "POST".into(),
            path: "/v1/refunds".into(),
            headers: vec![
                ("Authorization".into(), "Bearer tok-py".into()),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: json!({"amount": "75.00"}).to_string().into_bytes(),
        });
        assert_eq!(r.status, 202, "hold decision must succeed even when webhook is unreachable");
        assert!(t0.elapsed() < std::time::Duration::from_secs(2), "webhook delivery must be non-blocking");
    }

    #[test]
    fn adr0072_leases_attenuation_vector_budgets_and_category_circuit_breakers_in_guard() {
        let spec = json!({
            "schema": 1,
            "tenant": "acme",
            "tool": "payments",
            "name": "prim-leases",
            "version": 1,
            "reviewed_by": "owner",
            "routes": [
                {"method": "POST", "path": "/v1/refunds", "operation": "refund"},
                {"method": "GET", "path": "/v1/orders", "operation": "orders_get"}
            ],
            "rules": [
                {"id": "r1", "kind": "argument_bound", "operation": "refund", "field": "amount", "max": "1000"}
            ]
        });
        let (_dir, g) = guard_for_spec(spec, |c| {
            c.primitives.categories.insert("money_movement".into(), vec!["refund".into()]);
            c.primitives.categories.insert("read_only".into(), vec!["orders_get".into()]);
        });
        let policy_digest = g.store.active().unwrap().unwrap().digest;

        let admin_post = |path: &str, body: J| {
            crate::admin::handle(
                &g,
                &Request {
                    method: "POST".into(),
                    path: path.into(),
                    headers: vec![
                        ("Authorization".into(), "Bearer tok-admin".into()),
                        ("Content-Type".into(), "application/json".into()),
                    ],
                    body: body.to_string().into_bytes(),
                },
            )
        };

        // 1. Register parent lease via /admin/leases.
        let parent = AuthorityLease {
            id: id("lease-parent"),
            parent_lease: None,
            charter_digest: policy_digest.clone(),
            tenant: id("acme"),
            subject: id("agent-py"),
            allowed_tools: vec![id("payments")],
            allowed_operations: vec!["refund".into(), "orders_get".into()],
            allowed_categories: vec!["money_movement".into(), "read_only".into()],
            issued_ms: 1_799_999_000_000,
            expires_ms: 1_800_001_000_000,
            max_staleness_ms: None,
            budgets: vec![
                ResourceBudget {
                    dimension: "currency_minor_units".into(),
                    cap: Value::Int("1000".into()),
                    used: Value::Int("0".into()),
                    unit: Some("cents".into()),
                },
                ResourceBudget {
                    dimension: "effect_count".into(),
                    cap: Value::Int("2".into()),
                    used: Value::Int("0".into()),
                    unit: None,
                },
            ],
            revoked_ms: None,
            note: None,
        };
        let r_reg = admin_post("/admin/leases", serde_json::from_slice(&parent.encode()).unwrap());
        assert_eq!(r_reg.status, 200, "{}", String::from_utf8_lossy(&r_reg.body));

        // 2. Child lease widening budget cap must be refused with 409!
        let mut bad_child = parent.clone();
        bad_child.id = id("lease-bad-child");
        bad_child.parent_lease = Some(id("lease-parent"));
        bad_child.budgets[0].cap = Value::Int("2000".into());
        let r_bad = admin_post("/admin/leases", serde_json::from_slice(&bad_child.encode()).unwrap());
        assert_eq!(r_bad.status, 409);

        // 3. Call exceeding lease vector budget saturates and refuses with 403 + budget_exhausted!
        let r_over = g.handle(&Request {
            method: "POST".into(),
            path: "/v1/refunds".into(),
            headers: vec![
                ("Authorization".into(), "Bearer tok-py".into()),
                ("Content-Type".into(), "application/json".into()),
                ("X-Geometer-Lease".into(), "lease-parent".into()),
                ("X-Geometer-Charges".into(), r#"{"currency_minor_units": 1500}"#.into()),
            ],
            body: json!({"amount": 500}).to_string().into_bytes(),
        });
        assert_eq!(r_over.status, 403, "{}", String::from_utf8_lossy(&r_over.body));
        assert!(String::from_utf8_lossy(&r_over.body).contains("budget_exhausted"));

        // 4. Category circuit breaker revokes money_movement via /admin/categories/revoke.
        let r_cat = admin_post(
            "/admin/categories/revoke",
            json!({"category": "money_movement", "revoked": true, "reason": "pause payouts", "operations": ["refund"]}),
        );
        assert_eq!(r_cat.status, 200);
        let r_blocked = g.handle(&Request {
            method: "POST".into(),
            path: "/v1/refunds".into(),
            headers: vec![
                ("Authorization".into(), "Bearer tok-py".into()),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: json!({"amount": 100}).to_string().into_bytes(),
        });
        assert_eq!(r_blocked.status, 403, "{}", String::from_utf8_lossy(&r_blocked.body));
        assert!(String::from_utf8_lossy(&r_blocked.body).contains("category_revoked"));
    }

    #[test]
    fn adr0072_freshness_provenance_and_simplex_fallback_in_guard() {
        let spec = json!({
            "schema": 1,
            "tenant": "acme",
            "tool": "payments",
            "name": "prim-simplex",
            "version": 1,
            "reviewed_by": "owner",
            "routes": [{"method": "POST", "path": "/v1/refunds", "operation": "refund"}],
            "rules": [{"id": "r1", "kind": "argument_bound", "operation": "refund", "field": "amount", "max": "1000"}]
        });
        let (_dir, g) = guard_for_spec(spec, |c| {
            c.primitives.freshness_rules.push(crate::config::FreshnessRuleDecl {
                id: "fresh-order".into(),
                operation: "refund".into(),
                source_operation: "orders.get".into(),
                key_field: "order_id".into(),
                max_staleness_ms: 5_000,
                require_snapshot_match: false,
                min_provenance: Some("system_of_record".into()),
            });
            c.primitives.provenance_rules.push(crate::config::ProvenanceRuleDecl {
                id: "pin-iban".into(),
                operation: "refund".into(),
                field: "destination".into(),
                source_operation: "orders.get".into(),
                source_field: "iban".into(),
                key_field: Some("order_id".into()),
                min_provenance: Some("system_of_record".into()),
                max_staleness_ms: Some(5_000),
                allow_numeric_le: false,
            });
            c.primitives.simplex_fallbacks.push(crate::config::SimplexFallbackDecl {
                operation: "refund".into(),
                mode: "reconcile_lookup".into(),
                target: "payments.orders.reconcile".into(),
                triggers: vec!["stale_context".into()],
                description: Some("Re-fetch order before refunding".into()),
            });
        });

        // 1. No prior read -> stale_context triggers SimplexFallback (HTTP 409 + Guard-Fallback headers)!
        let r_fb = g.handle(&Request {
            method: "POST".into(),
            path: "/v1/refunds".into(),
            headers: vec![
                ("Authorization".into(), "Bearer tok-py".into()),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: json!({"order_id": "ord-1", "destination": "IBAN-REAL", "amount": 100})
                .to_string()
                .into_bytes(),
        });
        assert_eq!(r_fb.status, 409, "{}", String::from_utf8_lossy(&r_fb.body));
        assert_eq!(header(&r_fb.headers, "guard-fallback"), Some("true"));
        assert_eq!(header(&r_fb.headers, "guard-fallback-mode"), Some("reconcile_lookup"));
        assert_eq!(header(&r_fb.headers, "guard-fallback-target"), Some("payments.orders.reconcile"));

        // 2. Seed fresh authoritative read, then send prompt-injected attacker destination -> 403 Deny!
        let mut fields = BTreeMap::new();
        fields.insert("iban".into(), Value::Str("IBAN-REAL".into()));
        g.primitives.lock().unwrap().record_verified_read(VerifiedRead {
            source: id("payments"),
            operation: "orders.get".into(),
            entity_key: "ord-1".into(),
            fields,
            snapshot_digest: Some(Digest::of(b"snap-ord-1")),
            observed_ms: 1_799_999_998_000, // 2s old at clock 1_800_000_000_000
            provenance: ProvenanceTier::SystemOfRecord,
        });
        let r_inj = g.handle(&Request {
            method: "POST".into(),
            path: "/v1/refunds".into(),
            headers: vec![
                ("Authorization".into(), "Bearer tok-py".into()),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: json!({"order_id": "ord-1", "destination": "IBAN-ATTACKER", "amount": 100})
                .to_string()
                .into_bytes(),
        });
        assert_eq!(r_inj.status, 403, "{}", String::from_utf8_lossy(&r_inj.body));
        assert!(String::from_utf8_lossy(&r_inj.body).contains("untrusted argument"));
    }

    #[test]
    fn adr0072_hardware_approval_challenge_and_webauthn_ed25519_verification_in_guard() {
        use ed25519_dalek::{Signer, SigningKey};
        use sha2::Digest as _;

        let sk = SigningKey::from_bytes(&[99u8; 32]);
        let pk = sk.verifying_key().to_bytes();
        let key_id_str = format!("key:{}", hex::encode(sha2::Sha256::digest(pk)));

        let spec = json!({
            "schema": 1,
            "tenant": "acme",
            "tool": "payments",
            "name": "prim-hw-approval",
            "version": 1,
            "reviewed_by": "owner",
            "routes": [{"method": "POST", "path": "/v1/refunds", "operation": "refund"}],
            "rules": [{"id": "r1", "kind": "call_bound_approval", "operation": "refund", "amount_field": "amount", "threshold": "50.00"}]
        });
        let (_dir, g) = guard_for_spec(spec, |c| {
            c.roles.push(crate::config::RoleDecl {
                id: "finance".into(),
                tools: vec!["payments".into()],
                operations: vec!["refund".into()],
                rules: vec!["*".into()],
                tenants: vec!["acme".into()],
                max_amount: None,
                amount_unit: None,
                escalate_after_seconds: None,
                escalates_to: None,
                approvals_needed: None,
            });
            c.approvers.push(crate::config::ApproverDecl {
                id: "alice".into(),
                token_sha256: Some(util::sha256_hex("tok-alice")),
                roles: vec!["finance".into()],
            });
            c.primitives.hardware_approval = Some(crate::config::HardwareApprovalPolicy {
                required: true,
                require_uv: true,
                rp_id: Some("approvals.geometer.dev".into()),
                allowed_suites: vec!["webauthn_ed25519".into()],
                trusted_key_ids: vec![key_id_str.clone()],
            });
        });

        // 1. Trigger a 202 Held call.
        let r_hold = g.handle(&Request {
            method: "POST".into(),
            path: "/v1/refunds".into(),
            headers: vec![
                ("Authorization".into(), "Bearer tok-py".into()),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: json!({"amount": "120.00"}).to_string().into_bytes(),
        });
        assert_eq!(r_hold.status, 202);
        let aid = serde_json::from_slice::<J>(&r_hold.body).unwrap()["guard"]["detail"]["approval"]
            .as_str()
            .unwrap()
            .to_string();

        // 2. Approving without a hardware assertion must be refused with 403!
        let r_no_hw = crate::admin::handle(
            &g,
            &Request {
                method: "POST".into(),
                path: format!("/admin/approvals/{aid}/approve"),
                headers: vec![("Authorization".into(), "Bearer tok-alice".into())],
                body: b"{}".to_vec(),
            },
        );
        assert_eq!(r_no_hw.status, 403, "{}", String::from_utf8_lossy(&r_no_hw.body));

        // 3. Fetch canonical challenge from GET /admin/approvals/{id}/challenge.
        let r_ch = crate::admin::handle(
            &g,
            &Request {
                method: "GET".into(),
                path: format!("/admin/approvals/{aid}/challenge"),
                headers: vec![("Authorization".into(), "Bearer tok-alice".into())],
                body: vec![],
            },
        );
        assert_eq!(r_ch.status, 200, "{}", String::from_utf8_lossy(&r_ch.body));
        let ch_json: J = serde_json::from_slice(&r_ch.body).unwrap();
        let ch_digest = Digest::parse(ch_json["challenge_digest"].as_str().unwrap()).unwrap();
        let ch_b64 = ch_json["challenge_base64url"].as_str().unwrap();

        // 4. Sign WebAuthn Ed25519 assertion and approve!
        let rp_id = "approvals.geometer.dev";
        let mut auth_data = sha2::Sha256::digest(rp_id.as_bytes()).to_vec();
        auth_data.push(0x05); // UP | UV
        auth_data.extend_from_slice(&1u32.to_be_bytes());
        let client_data = format!(
            r#"{{"type":"webauthn.get","challenge":"{ch_b64}","origin":"https://approvals.geometer.dev"}}"#
        )
        .into_bytes();
        let msg = geo_rules::primitives::webauthn_signing_message(&auth_data, &client_data);
        let sig = sk.sign(&msg).to_bytes();

        let assertion = HardwareApprovalAssertion {
            suite: HardwareAuthSuite::WebauthnEd25519,
            key_id: id(&key_id_str),
            public_key: Bytes(pk.to_vec()),
            challenge_digest: ch_digest,
            authenticator_data: Some(Bytes(auth_data)),
            client_data_json: Some(Bytes(client_data)),
            signature: Bytes(sig.to_vec()),
            rp_id: Some(rp_id.into()),
            user_verified: true,
            signed_at_ms: 1_800_000_000_000,
        };
        let body = json!({
            "hardware_assertion": serde_json::from_slice::<J>(&assertion.encode()).unwrap()
        });
        let r_ok = crate::admin::handle(
            &g,
            &Request {
                method: "POST".into(),
                path: format!("/admin/approvals/{aid}/approve"),
                headers: vec![
                    ("Authorization".into(), "Bearer tok-alice".into()),
                    ("Content-Type".into(), "application/json".into()),
                ],
                body: body.to_string().into_bytes(),
            },
        );
        assert_eq!(r_ok.status, 200, "{}", String::from_utf8_lossy(&r_ok.body));
        assert_eq!(serde_json::from_slice::<J>(&r_ok.body).unwrap()["state"], "approved");
        assert!(g.store.has_hardware_approval(&aid).unwrap());
    }

    #[test]
    fn adr0072_guard_restart_and_sibling_replica_enforce_persisted_leases_and_categories() {
        let dir = tempfile::tempdir().unwrap();
        let spec = json!({
            "schema": 1,
            "tenant": "acme",
            "tool": "payments",
            "name": "adr0072-restart",
            "version": 1,
            "reviewed_by": "owner",
            "routes": [
                {"method": "POST", "path": "/v1/refunds", "operation": "refund"},
                {"method": "GET", "path": "/v1/orders", "operation": "orders_get"}
            ],
            "rules": [
                {"id": "r1", "kind": "argument_bound", "operation": "refund", "field": "amount", "max": "10000"}
            ]
        });
        let bundle = crate::compile::compile(spec.to_string().as_bytes()).unwrap().bundle;
        let bundle_path = dir.path().join("bundle.json");
        std::fs::write(&bundle_path, bundle.encode()).unwrap();

        let make_guard = || {
            let mut cfg = Config {
                deployment: "dep-restart".into(),
                tenant: "acme".into(),
                tool: "payments".into(),
                mode: "enforce".into(),
                upstream: "127.0.0.1:9".into(),
                state: dir.path().join("state.db"),
                bundle: bundle_path.clone(),
                admins: vec![Admin { id: "admin-1".into(), token_sha256: util::sha256_hex("tok-admin") }],
                agents: vec![Agent {
                    id: "agent-py".into(),
                    token_sha256: util::sha256_hex("tok-py"),
                    tenant: "acme".into(),
                    delegated_user: None,
                    operations: vec![],
                    cert_subject: None,
                }],
                ..Default::default()
            };
            cfg.primitives.categories.insert("money_movement".into(), vec!["refund".into()]);
            cfg.primitives.categories.insert("read_only".into(), vec!["orders_get".into()]);
            cfg.primitives.simplex_fallbacks.push(crate::config::SimplexFallbackDecl {
                operation: "refund".into(),
                mode: "reconcile_lookup".into(),
                target: "payments.orders_get".into(),
                triggers: vec!["budget_exhausted".into()],
                description: Some("Fall back to read-only reconcile when lease budget saturates".into()),
            });
            Guard::new(cfg, Arc::new(|| 1_800_000_000_000), None).unwrap()
        };

        // 1. Guard Instance 1 registers a 500-cent lease and admits a 300-cent call.
        //    (Upstream 127.0.0.1:9 returns 502 after durable admission commits the 300-cent debit.)
        {
            let g1 = make_guard();
            let policy_digest = g1.store.active().unwrap().unwrap().digest;
            let lease = AuthorityLease {
                id: id("lease-durable"),
                parent_lease: None,
                charter_digest: policy_digest,
                tenant: id("acme"),
                subject: id("agent-py"),
                allowed_tools: vec![id("payments")],
                allowed_operations: vec!["refund".into(), "orders_get".into()],
                allowed_categories: vec!["money_movement".into(), "read_only".into()],
                issued_ms: 1_799_999_000_000,
                expires_ms: 1_800_001_000_000,
                max_staleness_ms: None,
                budgets: vec![ResourceBudget {
                    dimension: "currency_minor_units".into(),
                    cap: Value::Int("500".into()),
                    used: Value::Int("0".into()),
                    unit: Some("cents".into()),
                }],
                revoked_ms: None,
                note: None,
            };
            let r_reg = crate::admin::handle(
                &g1,
                &Request {
                    method: "POST".into(),
                    path: "/admin/leases".into(),
                    headers: vec![
                        ("Authorization".into(), "Bearer tok-admin".into()),
                        ("Content-Type".into(), "application/json".into()),
                    ],
                    body: lease.encode(),
                },
            );
            assert_eq!(r_reg.status, 200, "{}", String::from_utf8_lossy(&r_reg.body));

            let r1 = g1.handle(&Request {
                method: "POST".into(),
                path: "/v1/refunds".into(),
                headers: vec![
                    ("Authorization".into(), "Bearer tok-py".into()),
                    ("Content-Type".into(), "application/json".into()),
                    ("X-Geometer-Lease".into(), "lease-durable".into()),
                    ("X-Geometer-Charges".into(), r#"{"currency_minor_units": 300}"#.into()),
                ],
                body: json!({"amount": 300}).to_string().into_bytes(),
            });
            // Admission succeeded (upstream 127.0.0.1:9 is unreachable -> 502), debiting 300 cents.
            assert_eq!(r1.status, 502, "expected upstream 502 after durable admit, got {}", r1.status);
        }

        // 2. Guard Instance 2 (restarted) + Guard Instance 3 (sibling sharing state.db):
        //    300 + 300 > 500 must trigger Simplex fallback (409 + Guard-Fallback: true)!
        let g2 = make_guard();
        let g3 = make_guard();

        let r2 = g2.handle(&Request {
            method: "POST".into(),
            path: "/v1/refunds".into(),
            headers: vec![
                ("Authorization".into(), "Bearer tok-py".into()),
                ("Content-Type".into(), "application/json".into()),
                ("X-Geometer-Lease".into(), "lease-durable".into()),
                ("X-Geometer-Charges".into(), r#"{"currency_minor_units": 300}"#.into()),
            ],
            body: json!({"amount": 300}).to_string().into_bytes(),
        });
        assert_eq!(r2.status, 409, "{}", String::from_utf8_lossy(&r2.body));
        assert_eq!(header(&r2.headers, "guard-fallback"), Some("true"));
        assert_eq!(header(&r2.headers, "guard-fallback-target"), Some("payments.orders_get"));

        // 3. Pause money_movement on Instance 2; sibling Instance 3 enforces it immediately!
        let r_pause = crate::admin::handle(
            &g2,
            &Request {
                method: "POST".into(),
                path: "/admin/categories/revoke".into(),
                headers: vec![
                    ("Authorization".into(), "Bearer tok-admin".into()),
                    ("Content-Type".into(), "application/json".into()),
                ],
                body: json!({"category": "money_movement", "revoked": true, "reason": "pause across replicas", "operations": ["refund"]})
                    .to_string()
                    .into_bytes(),
            },
        );
        assert_eq!(r_pause.status, 200);

        let r3_blocked = g3.handle(&Request {
            method: "POST".into(),
            path: "/v1/refunds".into(),
            headers: vec![
                ("Authorization".into(), "Bearer tok-py".into()),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: json!({"amount": 100}).to_string().into_bytes(),
        });
        assert_eq!(r3_blocked.status, 403, "{}", String::from_utf8_lossy(&r3_blocked.body));
        assert!(String::from_utf8_lossy(&r3_blocked.body).contains("category_revoked"));
    }
}
