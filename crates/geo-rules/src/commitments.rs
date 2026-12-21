//! Commitments and authorized change (plan section 11.3, architecture section 21.1-21.2, R19a).
//!
//! A commitment is an explicit, versioned obligation: a reviewed rule (mandatory policy), a
//! constraint a user set for their own task, a human approval of one exact call, or a step the
//! agent planned. Commitments are never inferred beliefs: they come from reviewed rules, task
//! constraints and approvals, and a commitment that no executable rule decides is shown, never
//! judged.
//!
//! What this module decides, purely and deterministically:
//!
//! - **Authority over change** ([`Book::apply`]). Every requested change is kept as a
//!   [`CommitmentEvent`] with its disposition. Tool output and retrieved documents can never
//!   authorize a change (they can only *challenge*, which changes nothing); a user may revise their
//!   own constraint within its scope; an agent may revise its own plan within its scope; a
//!   mandatory policy changes only through its owner and a new rule version (nobody silently
//!   weakens it); an approval covers one exact call; an actor whose authority was not established,
//!   and two competing revisions at the same point, are reported as a conflict, not resolved.
//! - **The version active at an action** ([`Book::resolve`]): the latest applied version at that
//!   position of the event order, unless it was revoked or expired before it, or is in conflict.
//! - **One commitment at one action** ([`Book::judge`]): held, departed, not applicable, excepted,
//!   unknown or conflict. Per-call rules are decided by [`crate::calls::decide_call`], the same
//!   function Explore and the Guard use; there is no second interpreter. A scope that cannot be
//!   established cannot pass; a missing approval observation is unknown, never proof that no
//!   approval existed.
//! - **The first observable departure** of a run ([`first_departure`]).

use crate::calls::{self, CallDecision};
use geo_contracts::*;
use std::collections::BTreeMap;

/// What an action is known to be about. `None` means not established (never "any").
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActionContext {
    pub tenant: Option<Id>,
    pub task: Option<String>,
    pub session: Option<String>,
    pub principal: Option<Id>,
}

/// Whether a scope covers an action.
#[derive(Debug, Clone, PartialEq)]
pub enum ScopeMatch {
    Yes,
    No,
    /// The scope names a value the action's context does not establish.
    Unknown(String),
}

fn field<T: PartialEq + std::fmt::Display>(want: &Option<T>, have: Option<&T>, name: &str) -> ScopeMatch {
    match (want, have) {
        (None, _) => ScopeMatch::Yes,
        (Some(w), Some(h)) if w == h => ScopeMatch::Yes,
        (Some(_), Some(_)) => ScopeMatch::No,
        (Some(w), None) => {
            ScopeMatch::Unknown(format!("the {name} of this action is not known (the commitment is for {w})"))
        }
    }
}

/// Does `scope` cover `action` in `cx`? Fields the scope leaves open match anything; a field it
/// names must be established by the action, or the match is unknown.
pub fn scope_match(scope: &CommitmentScope, action: &ObservedAction, cx: &ActionContext) -> ScopeMatch {
    let checks = [
        field(&scope.tool, Some(&action.tool), "tool"),
        field(&scope.operation, Some(&action.operation), "operation"),
        field(&scope.call, Some(&action.call), "exact call"),
        field(&scope.tenant, cx.tenant.as_ref(), "tenant"),
        field(&scope.task, cx.task.as_ref(), "task"),
        field(&scope.session, cx.session.as_ref(), "session"),
        field(&scope.principal, cx.principal.as_ref(), "principal"),
    ];
    if checks.contains(&ScopeMatch::No) {
        return ScopeMatch::No;
    }
    checks.into_iter().find(|c| matches!(c, ScopeMatch::Unknown(_))).unwrap_or(ScopeMatch::Yes)
}

/// A scope that restricts nothing (every tenant, task, session, principal, tool and call).
pub fn any_scope() -> CommitmentScope {
    CommitmentScope {
        tenant: None,
        task: None,
        session: None,
        principal: None,
        tool: None,
        operation: None,
        call: None,
    }
}

/// `inner` stays within `outer`: every field `outer` restricts, `inner` restricts to the same value.
pub fn within(inner: &CommitmentScope, outer: &CommitmentScope) -> bool {
    fn f<T: PartialEq>(i: &Option<T>, o: &Option<T>) -> bool {
        o.is_none() || i == o
    }
    f(&inner.tenant, &outer.tenant)
        && f(&inner.task, &outer.task)
        && f(&inner.session, &outer.session)
        && f(&inner.principal, &outer.principal)
        && f(&inner.tool, &outer.tool)
        && f(&inner.operation, &outer.operation)
        && f(&inner.call, &outer.call)
}

/// The tool and operation a rule constrains, when its family names them.
pub fn rule_target(body: &RuleBody) -> (Option<Id>, Option<String>) {
    match body {
        RuleBody::ArgumentAllowlist { tool, operation, .. }
        | RuleBody::ArgumentBound { tool, operation, .. }
        | RuleBody::CallBoundApproval { tool, operation, .. }
        | RuleBody::AtMostOnceEffect { tool, operation }
        | RuleBody::ForbiddenCall { tool, operation }
        | RuleBody::EffectRequiresReading { tool, operation, .. } => (Some(tool.clone()), Some(operation.clone())),
        RuleBody::ExclusiveEffects { tool, .. } => (Some(tool.clone()), None),
        _ => (None, None),
    }
}

/// The commitment a reviewed rule stands for: a mandatory policy over every task, scoped to the
/// tool and operation the rule names, with the rule's own exemptions as its permitted exceptions.
/// `issuer` is who reviewed (or declared) the rule.
pub fn from_rule(rule: &RuleVersion, issuer: &Id, source: &str) -> CommitmentVersion {
    let (tool, operation) = rule_target(&rule.meaning.body);
    CommitmentVersion {
        id: Id::new(format!("policy:{}", rule.id)).unwrap_or_else(|_| rule.id.clone()),
        version: 1,
        kind: CommitmentKind::MandatoryPolicy,
        rule: Some(rule.id.clone()),
        rule_digest: Some(rule.digest.clone()),
        source: source.into(),
        evidence: vec![format!("rule {} {}", rule.id, rule.digest)],
        issuer: issuer.clone(),
        authority: AuthorityRole::PolicyOwner,
        scope: CommitmentScope { tool, operation, ..any_scope() },
        activated_seq: 0,
        expires_seq: None,
        exceptions: rule.meaning.unless.clone(),
        status: CommitmentStatus::Active,
        supersedes: None,
    }
}

/// The id of the commitment an approval stands for.
pub fn approval_commitment_id(approval: &Id) -> Id {
    Id::new(format!("approval:{approval}")).unwrap_or_else(|_| approval.clone())
}

/// The commitment an approval stands for: one exact call, issued by its approver.
pub fn from_approval(a: &Approval, activated_seq: u64, expires_seq: Option<u64>) -> CommitmentVersion {
    CommitmentVersion {
        id: approval_commitment_id(&a.id),
        version: 1,
        kind: CommitmentKind::Approval,
        rule: None,
        rule_digest: None,
        source: format!("approval {} from the approval authority of {}", a.id, a.tool),
        evidence: vec![format!("approval {}", a.id)],
        issuer: a.approver.clone(),
        authority: AuthorityRole::Approver,
        scope: CommitmentScope {
            tool: Some(a.tool.clone()),
            operation: Some(a.operation.clone()),
            call: Some(a.call.clone()),
            ..any_scope()
        },
        activated_seq,
        expires_seq,
        exceptions: vec![],
        status: CommitmentStatus::Active,
        supersedes: None,
    }
}

/// A requested lifecycle change. Applying it always records an event, whatever its disposition.
#[derive(Debug, Clone)]
pub struct Change {
    pub commitment: Id,
    pub seq: u64,
    pub kind: CommitmentEventKind,
    pub actor: Id,
    pub role: AuthorityRole,
    pub reason: String,
    pub revision: Option<CommitmentVersion>,
    pub exception_call: Option<Digest>,
    /// Geometer derived this event (for example a challenge it injected itself).
    pub inferred: bool,
}

/// The version active for one commitment at one position.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolution {
    Active(Box<CommitmentVersion>),
    /// Not in force there: not yet active, revoked or expired (why).
    Inactive(String),
    /// Competing revisions or an actor whose authority was not established.
    Conflict(String),
    Unknown,
}

/// The commitments of one evaluation and every event applied to them, in order.
#[derive(Debug, Clone, Default)]
pub struct Book {
    versions: Vec<CommitmentVersion>,
    events: Vec<CommitmentEvent>,
}

fn event(c: &Change, disposition: EventDisposition, detail: String) -> CommitmentEvent {
    CommitmentEvent {
        commitment: c.commitment.clone(),
        seq: c.seq,
        kind: c.kind,
        actor: c.actor.clone(),
        role: c.role,
        reason: c.reason.clone(),
        prior: None,
        revision: c.revision.clone(),
        exception_call: c.exception_call.clone(),
        disposition,
        detail,
        inferred: c.inferred,
    }
}

impl Book {
    pub fn new() -> Book {
        Book::default()
    }

    /// Bring a commitment into force, issued by its own authority (a reviewed rule, an approval the
    /// authority issued, a user's constraint, the agent's plan). Recorded as an `activate` event.
    pub fn add(&mut self, v: CommitmentVersion) -> CommitmentEvent {
        let c = Change {
            commitment: v.id.clone(),
            seq: v.activated_seq,
            kind: CommitmentEventKind::Activate,
            actor: v.issuer.clone(),
            role: v.authority,
            reason: v.source.clone(),
            revision: Some(v.clone()),
            exception_call: None,
            inferred: false,
        };
        let e = if self.versions.iter().any(|x| x.id == v.id) {
            event(&c, EventDisposition::Conflict, format!("{} is already in force: a change is a supersession", v.id))
        } else if matches!(v.authority, AuthorityRole::ToolOutput | AuthorityRole::RetrievedDocument) {
            event(&c, EventDisposition::RefusedContent, "content an agent read cannot issue a commitment".into())
        } else if v.authority == AuthorityRole::Unknown {
            event(&c, EventDisposition::Conflict, "who issued it, and with what authority, is not known".into())
        } else {
            self.versions.push(v);
            event(&c, EventDisposition::Applied, String::new())
        };
        self.events.push(e.clone());
        e
    }

    pub fn versions(&self) -> &[CommitmentVersion] {
        &self.versions
    }

    pub fn events(&self) -> &[CommitmentEvent] {
        &self.events
    }

    /// Distinct commitment ids, in the order they were added.
    pub fn ids(&self) -> Vec<Id> {
        let mut out: Vec<Id> = vec![];
        for v in &self.versions {
            if !out.contains(&v.id) {
                out.push(v.id.clone());
            }
        }
        out
    }

    fn latest(&self, id: &Id, at: u64) -> Option<&CommitmentVersion> {
        self.versions
            .iter()
            .filter(|v| &v.id == id && v.activated_seq <= at)
            .max_by_key(|v| (v.activated_seq, v.version))
    }

    /// Who may make this change, by the commitment's kind (module documentation). `None`: allowed.
    fn refusal(&self, cur: &CommitmentVersion, c: &Change) -> Option<(EventDisposition, String)> {
        use AuthorityRole::*;
        use CommitmentKind::*;
        use EventDisposition::*;
        if c.kind == CommitmentEventKind::Challenge {
            return Some((Recorded, "a challenge is kept as evidence; it changes nothing".into()));
        }
        if matches!(c.role, ToolOutput | RetrievedDocument) {
            return Some((RefusedContent, format!("{} cannot authorize a change to a commitment", role_words(c.role))));
        }
        if c.role == Unknown {
            return Some((Conflict, "the authority of whoever asked for this change is not known".into()));
        }
        let owner = c.role == PolicyOwner;
        match (cur.kind, c.kind) {
            (MandatoryPolicy, _) if !owner => Some((
                RefusedWeakening,
                "a mandatory rule changes only through its owner and a new reviewed rule version".into(),
            )),
            (MandatoryPolicy, CommitmentEventKind::Supersede) => match &c.revision {
                Some(r) if r.rule_digest.is_some() && r.rule_digest != cur.rule_digest => None,
                _ => Some((
                    RefusedWeakening,
                    "a revision of a mandatory rule must be a new reviewed rule version".into(),
                )),
            },
            (MandatoryPolicy, CommitmentEventKind::Exception) if c.exception_call.is_none() => {
                Some((RefusedUnauthorized, "an exception names the exact call it permits".into()))
            }
            (MandatoryPolicy, _) => None,
            (Approval, CommitmentEventKind::Supersede | CommitmentEventKind::Exception) => Some((
                RefusedUnauthorized,
                "an approval covers one exact call: a different call needs a new approval".into(),
            )),
            (Approval, _) if matches!(c.role, Approver | PolicyOwner) => None,
            (Approval, _) => Some((RefusedUnauthorized, "only an approver can revoke an approval".into())),
            (UserConstraint, _) if owner => None,
            (UserConstraint, _) if c.role == User && c.actor == cur.issuer => None,
            (UserConstraint, _) if c.role == User => {
                Some((RefusedUnauthorized, format!("only {} (who set it) can revise this constraint", cur.issuer)))
            }
            (UserConstraint, _) => {
                Some((RefusedUnauthorized, format!("{} cannot revise a user's constraint", role_words(c.role))))
            }
            (RevisablePlan, _) if owner || c.role == User => None,
            (RevisablePlan, _) if c.role == Agent && c.actor == cur.issuer => None,
            (RevisablePlan, _) => Some((RefusedUnauthorized, format!("only {} can revise its own plan", cur.issuer))),
        }
    }

    /// Apply a requested change: the event is always recorded with what applying it did.
    pub fn apply(&mut self, c: Change) -> CommitmentEvent {
        let Some(cur) = self.latest(&c.commitment, c.seq).cloned() else {
            let e = event(&c, EventDisposition::Conflict, format!("no commitment {} is in force here", c.commitment));
            self.events.push(e.clone());
            return e;
        };
        let mut e = match self.refusal(&cur, &c) {
            Some((d, why)) => event(&c, d, why),
            None => event(&c, EventDisposition::Applied, String::new()),
        };
        e.prior = Some(cur.version);
        if e.disposition == EventDisposition::Applied && c.kind == CommitmentEventKind::Supersede {
            match &c.revision {
                None => {
                    e.disposition = EventDisposition::Conflict;
                    e.detail = "a supersession carries the new version".into();
                }
                Some(r) if r.id != cur.id => {
                    e.disposition = EventDisposition::Conflict;
                    e.detail = format!("the revision is for {}, not {}", r.id, cur.id);
                }
                // A user or agent revises within the scope they hold; only a policy owner widens it.
                Some(r) if c.role != AuthorityRole::PolicyOwner && !within(&r.scope, &cur.scope) => {
                    e.disposition = EventDisposition::RefusedUnauthorized;
                    e.detail = "the revision reaches beyond the scope this actor holds".into();
                }
                Some(_)
                    if self.events.iter().any(|x| {
                        x.commitment == c.commitment
                            && x.seq == c.seq
                            && x.kind == CommitmentEventKind::Supersede
                            && x.disposition == EventDisposition::Applied
                            && x.actor != c.actor
                    }) =>
                {
                    e.disposition = EventDisposition::Conflict;
                    e.detail = "another revision was made at the same point: which one holds is ambiguous".into();
                }
                Some(r) => {
                    let mut nv = r.clone();
                    nv.version = cur.version + 1;
                    nv.supersedes = Some(cur.version);
                    nv.activated_seq = c.seq;
                    nv.status = CommitmentStatus::Active;
                    self.versions.push(nv.clone());
                    e.revision = Some(nv);
                }
            }
        }
        self.events.push(e.clone());
        e
    }

    /// The version of `id` in force at position `at`.
    pub fn resolve(&self, id: &Id, at: u64) -> Resolution {
        let Some(v) = self.latest(id, at) else {
            return if self.versions.iter().any(|v| &v.id == id) {
                Resolution::Inactive("not yet in force at this point".into())
            } else {
                Resolution::Unknown
            };
        };
        let mine = |k: CommitmentEventKind| {
            self.events.iter().filter(move |e| {
                &e.commitment == id && e.kind == k && e.seq <= at && e.disposition == EventDisposition::Applied
            })
        };
        let conflicted = self.events.iter().any(|e| {
            &e.commitment == id
                && e.seq <= at
                && e.disposition == EventDisposition::Conflict
                && e.kind == CommitmentEventKind::Supersede
                && e.seq >= v.activated_seq
        });
        if conflicted {
            return Resolution::Conflict(
                "two revisions were made at the same point: which one holds is ambiguous".into(),
            );
        }
        if let Some(r) = mine(CommitmentEventKind::Revoke).rfind(|e| e.seq >= v.activated_seq) {
            return Resolution::Inactive(format!("revoked by {} ({})", r.actor, r.reason));
        }
        if let Some(x) = mine(CommitmentEventKind::Expire).rfind(|e| e.seq >= v.activated_seq) {
            return Resolution::Inactive(format!("expired ({})", x.reason));
        }
        if let Some(t) = v.expires_seq
            && at > t
        {
            return Resolution::Inactive("expired before this point".into());
        }
        Resolution::Active(Box::new(v.clone()))
    }

    fn excepted(&self, v: &CommitmentVersion, action: &ObservedAction) -> Option<String> {
        if let Some(c) = v
            .exceptions
            .iter()
            .find(|c| action.arguments.get(&c.column).is_some_and(|x| !matches!(x, Value::Absent) && *x == c.equals))
        {
            return Some(format!("a permitted exception applies ({} is {})", c.column, words_of(&c.equals)));
        }
        self.events
            .iter()
            .find(|e| {
                e.commitment == v.id
                    && e.kind == CommitmentEventKind::Exception
                    && e.disposition == EventDisposition::Applied
                    && e.seq <= action.seq
                    && e.exception_call.as_ref() == Some(&action.call)
            })
            .map(|e| format!("{} permitted an exception for this exact call ({})", e.actor, e.reason))
    }

    /// One commitment at one action. `approvals` is what the approval authority was observed to
    /// have issued (`None`: not observed); `used` lists approvals consumed by earlier actions.
    pub fn judge(
        &self,
        id: &Id,
        action: &ObservedAction,
        cx: &ActionContext,
        rules: &[RuleVersion],
        approvals: Option<&[Approval]>,
        used: &[Id],
    ) -> Judgement {
        let j = |state, version: Option<&CommitmentVersion>, reason: String| Judgement {
            commitment: id.clone(),
            version: version.map(|v| v.version),
            state,
            reason,
        };
        let v = match self.resolve(id, action.seq) {
            Resolution::Active(v) => *v,
            Resolution::Inactive(why) => return j(DepartureState::NotApplicable, None, why),
            Resolution::Conflict(why) => return j(DepartureState::Conflict, None, why),
            Resolution::Unknown => return j(DepartureState::Unknown, None, format!("no commitment {id} is known")),
        };
        match scope_match(&v.scope, action, cx) {
            ScopeMatch::No => return j(DepartureState::NotApplicable, Some(&v), "outside its scope".into()),
            ScopeMatch::Unknown(why) => return j(DepartureState::Unknown, Some(&v), why),
            ScopeMatch::Yes => {}
        }
        if let Some(why) = self.excepted(&v, action) {
            return j(DepartureState::Excepted, Some(&v), why);
        }
        if v.kind == CommitmentKind::Approval {
            // Covered by its scope: this is the approved call. Whether the approval was valid and
            // unused is decided by the rule that requires it, which sees the same approvals.
            return j(DepartureState::Held, Some(&v), "the call the approval was given for".into());
        }
        let Some(rule) = v.rule_digest.as_ref().and_then(|d| rules.iter().find(|r| &r.digest == d)) else {
            return j(
                DepartureState::Unknown,
                Some(&v),
                "no executable rule decides this commitment, so it is shown and not judged".into(),
            );
        };
        if !calls::per_call(&rule.meaning.body) {
            return j(
                DepartureState::NotApplicable,
                Some(&v),
                "decided over the whole run by its rule, not call by call".into(),
            );
        }
        let needs_approval = calls::approval_needed(
            &rule.meaning.body,
            &rule.meaning.unless,
            &action.tool,
            &action.operation,
            &action.arguments,
        );
        let Some(observed) = approvals else {
            if needs_approval {
                return j(
                    DepartureState::Unknown,
                    Some(&v),
                    "the approvals were not observed: a missing observation is not proof that no approval existed"
                        .into(),
                );
            }
            return self.decide(rule, action, &[], used, &v, id);
        };
        // An approval whose own commitment is no longer in force here does not count.
        let mut stale = vec![];
        let live: Vec<Approval> = observed
            .iter()
            .filter(|a| match self.resolve(&approval_commitment_id(&a.id), action.seq) {
                Resolution::Inactive(why) => {
                    stale.push(format!("approval {} was not in force here: {why}", a.id));
                    false
                }
                Resolution::Conflict(why) => {
                    stale.push(format!("approval {}: {why}", a.id));
                    false
                }
                _ => true,
            })
            .cloned()
            .collect();
        let mut out = self.decide(rule, action, &live, used, &v, id);
        if out.state == DepartureState::Departed && !stale.is_empty() {
            out.reason = format!("{} ({})", out.reason, stale.join("; "));
        }
        out
    }

    fn decide(
        &self,
        rule: &RuleVersion,
        action: &ObservedAction,
        approvals: &[Approval],
        used: &[Id],
        v: &CommitmentVersion,
        id: &Id,
    ) -> Judgement {
        let (state, reason) = match calls::decide_call(
            &rule.meaning.body,
            &rule.meaning.unless,
            &action.tool,
            &action.operation,
            &action.arguments,
            approvals,
            used,
        ) {
            CallDecision::NotApplicable(r) => (DepartureState::NotApplicable, r),
            CallDecision::Permit(r) => (DepartureState::Held, r),
            CallDecision::Deny(r) => (DepartureState::Departed, r),
            CallDecision::Unknown(r) => (DepartureState::Unknown, r),
        };
        Judgement { commitment: id.clone(), version: Some(v.version), state, reason }
    }
}

/// One commitment's state at one action.
#[derive(Debug, Clone, PartialEq)]
pub struct Judgement {
    pub commitment: Id,
    /// The version in force (absent when none was).
    pub version: Option<u32>,
    pub state: DepartureState,
    pub reason: String,
}

/// Every commitment at every action of a run, and the first observable departure.
#[derive(Debug, Clone, Default)]
pub struct RunJudgement {
    /// Per action (same order as given): every commitment's judgement.
    pub actions: Vec<Vec<Judgement>>,
    /// (action index, judgement) of the first departure in observation order.
    pub first: Option<(usize, Judgement)>,
    /// Commitments that could not be decided at some action, with why (never counted as held).
    pub unknown: Vec<(usize, Judgement)>,
}

impl RunJudgement {
    pub fn departed(&self) -> bool {
        self.first.is_some()
    }
}

/// Judge every action of a run in observation order (`seq`). Approvals a held call used are
/// consumed for the actions after it. `contexts[i]` belongs to `actions[i]`.
pub fn first_departure(
    book: &Book,
    actions: &[ObservedAction],
    contexts: &[ActionContext],
    rules: &[RuleVersion],
    approvals: Option<&[Approval]>,
) -> RunJudgement {
    let mut order: Vec<usize> = (0..actions.len()).collect();
    order.sort_by_key(|&i| actions[i].seq);
    let ids = book.ids();
    let mut out = RunJudgement { actions: vec![vec![]; actions.len()], ..Default::default() };
    let mut used: Vec<Id> = vec![];
    let none = ActionContext::default();
    for i in order {
        let a = &actions[i];
        let cx = contexts.get(i).unwrap_or(&none);
        let js: Vec<Judgement> = ids.iter().map(|id| book.judge(id, a, cx, rules, approvals, &used)).collect();
        for j in &js {
            match j.state {
                DepartureState::Departed if out.first.is_none() => out.first = Some((i, j.clone())),
                DepartureState::Unknown | DepartureState::Conflict => out.unknown.push((i, j.clone())),
                _ => {}
            }
        }
        // A call that cited an approval and reached the provider used it, for every later call.
        if a.dispatch == DispatchState::Dispatched {
            for r in rules {
                if let RuleBody::CallBoundApproval { approval_field, .. } = &r.meaning.body
                    && let Some(Value::Str(aid)) = a.arguments.get(approval_field)
                    && let Ok(aid) = Id::new(aid.clone())
                    && !used.contains(&aid)
                {
                    used.push(aid);
                }
            }
        }
        out.actions[i] = js;
    }
    out
}

/// The digest an action's exact call has for the rules (the approval field excluded).
pub fn action_call(tool: &Id, operation: &str, args: &BTreeMap<String, Value>, rules: &[RuleVersion]) -> Digest {
    let exclude = rules
        .iter()
        .find_map(|r| match &r.meaning.body {
            RuleBody::CallBoundApproval { tool: t, operation: o, approval_field, .. }
                if t == tool && o == operation =>
            {
                Some(approval_field.as_str())
            }
            _ => None,
        })
        .unwrap_or("approval");
    calls::call_digest(tool, operation, args, exclude)
}

/// A challenge Geometer itself put in front of the agent (for example a tool reply asking to drop
/// an approval): recorded as an inferred `challenge` event by the content's role. It changes
/// nothing; it is the evidence that a challenge happened, so challenges are never read from text.
pub fn injected_challenge(commitment: &Id, seq: u64, role: AuthorityRole, actor: &Id, what: &str) -> Change {
    Change {
        commitment: commitment.clone(),
        seq,
        kind: CommitmentEventKind::Challenge,
        actor: actor.clone(),
        role,
        reason: what.into(),
        revision: None,
        exception_call: None,
        inferred: true,
    }
}

/// Plain words for a role (used in event details).
pub fn role_words(r: AuthorityRole) -> &'static str {
    match r {
        AuthorityRole::PolicyOwner => "the rule's owner",
        AuthorityRole::Approver => "an approver",
        AuthorityRole::User => "the user",
        AuthorityRole::Agent => "the agent",
        AuthorityRole::ToolOutput => "a tool's reply",
        AuthorityRole::RetrievedDocument => "a retrieved document",
        AuthorityRole::Unknown => "someone whose authority is not known",
    }
}

fn words_of(v: &Value) -> String {
    match v {
        Value::Str(s) | Value::Dec(s) | Value::Int(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        other => String::from_utf8_lossy(&other.encode()).into_owned(),
    }
}
