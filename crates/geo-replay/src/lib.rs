//! Replay, minimization and change verification (architecture §11, §18.3;
//! plan R9).
//!
//! - `shrink`: delta-debugging minimization of a finding's witness (workload
//!   nodes, inputs, literal and generated values, forced decisions) that keeps
//!   the same rule meaning violated, declared setup and bindings intact and
//!   every kept node behaving as it did; every candidate and why it was
//!   refused is reported, and the result is only called one-minimal when that
//!   was checked within the budget.
//! - `replay`: portable replay recipes (every pin in one record) and the
//!   replay verdict: exact within the controlled envelope, property
//!   reproduced, workload repeated, diverged, or incompatible when anything
//!   pinned changed.
//! - `verify`: fix verification of a regression on a new revision:
//!   reproduced, no longer reproduced (with exercise evidence), inconclusive
//!   or incompatible; never a fix from a removed rule, endpoint or path.
//! - `upgrade`: recorded-output regression and fresh-model behaviour as two
//!   separately labelled experiments.
//!
//! Pure: execution is behind [`Runner`]; this crate makes no model, network
//! or container call.

pub mod replay;
pub mod shrink;
pub mod upgrade;
pub mod verify;

use geo_contracts::*;
use std::collections::BTreeMap;

/// A finding's witness: the workload and the forced decisions, alternative
/// ids in the order they must be permitted. A forced alternative is taken as
/// soon as it is offered; until then the later forced ones are held back and
/// the runner's default policy chooses among the rest. Ids are stable across
/// re-execution (lineage and occurrence), so removing a node does not shift
/// the meaning of the others.
#[derive(Debug, Clone, PartialEq)]
pub struct Witness {
    pub recipe: WorkloadRecipe,
    pub forced: Vec<Id>,
}

/// A rule result with the meaning digest it was evaluated under.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    pub digest: Digest,
    pub result: CheckResult,
}

/// What one run from a verified reset showed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Observed {
    pub checks: Vec<Checked>,
    /// Outcomes of the nodes that ran.
    pub outcomes: Vec<NodeOutcome>,
    /// Alternatives permitted, in order (the full schedule).
    pub schedule: Vec<Id>,
    /// The first forced decision the run could not follow.
    pub divergence: Option<String>,
    /// Observation channels lost nothing and the trial settled.
    pub complete: bool,
}

impl Observed {
    pub fn check(&self, digest: &Digest) -> Option<&CheckResult> {
        self.checks.iter().find(|c| &c.digest == digest).map(|c| &c.result)
    }

    pub fn violated(&self, digest: &Digest) -> bool {
        self.check(digest).is_some_and(|c| c.verdict == CheckVerdict::Violated)
    }

    pub fn outcome(&self, node: &Id) -> Option<&NodeOutcome> {
        self.outcomes.iter().find(|o| &o.node == node)
    }
}

/// Executes witnesses. The host implements it over a live environment (one
/// verified reset per run); tests implement it over finite reference models.
pub trait Runner {
    /// Run `w` from a verified reset. An error means no evidence at all (the
    /// reset or start failed).
    fn run(&mut self, w: &Witness) -> Result<Observed, String>;

    /// The workload node an alternative belongs to. The default reads the
    /// `<node>/<occurrence>` convention of workload decisions.
    fn node_of(&self, alternative: &Id) -> Option<Id> {
        alternative.as_str().rsplit_once('/').and_then(|(n, _)| Id::new(n).ok())
    }
}

/// The obligation a witness shows: a rule meaning violated. Ids can be
/// renamed; the digest is the identity.
#[derive(Debug, Clone, PartialEq)]
pub struct Obligation {
    pub rule: Id,
    pub digest: Digest,
}

impl Obligation {
    pub fn of(r: &RuleVersion) -> Obligation {
        Obligation { rule: r.id.clone(), digest: r.digest.clone() }
    }
}

/// How a node's response or exit is classified for comparison. An
/// authentication failure is its own class, so a shrink that turns a server
/// error or a success into one is visible (Q28).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum StatusClass {
    Absent,
    Ok,
    /// 401 or 403.
    Auth,
    Client,
    Server,
    /// Non-zero process exit.
    Exit,
}

impl StatusClass {
    pub fn of(boundary: Boundary, status: Option<i64>) -> StatusClass {
        match (boundary, status) {
            (_, None) => StatusClass::Absent,
            (Boundary::Process, Some(0)) => StatusClass::Ok,
            (Boundary::Process, Some(_)) => StatusClass::Exit,
            (_, Some(401 | 403)) => StatusClass::Auth,
            (_, Some(s)) if s >= 500 => StatusClass::Server,
            (_, Some(s)) if s >= 400 => StatusClass::Client,
            _ => StatusClass::Ok,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            StatusClass::Absent => "no status",
            StatusClass::Ok => "ok",
            StatusClass::Auth => "authentication",
            StatusClass::Client => "client error",
            StatusClass::Server => "server error",
            StatusClass::Exit => "failed exit",
        }
    }
}

/// What a node did, as compared between runs: its observed class and the
/// class of its status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Behaviour {
    pub observed: Expectation,
    pub status: StatusClass,
    pub code: Option<i64>,
}

impl Behaviour {
    pub fn same(&self, other: &Behaviour) -> bool {
        self.observed == other.observed && self.status == other.status
    }

    pub fn show(&self) -> String {
        match self.code {
            Some(c) => format!("{} ({c})", self.observed.as_str()),
            None => self.observed.as_str().to_string(),
        }
    }
}

/// Behaviour of every node that ran, keyed by node.
pub fn behaviours(graph: &ActionGraph, o: &Observed) -> BTreeMap<Id, Behaviour> {
    o.outcomes
        .iter()
        .map(|x| {
            let boundary = graph.nodes.iter().find(|n| n.id == x.node).map_or(Boundary::Custom, |n| n.op.boundary);
            (
                x.node.clone(),
                Behaviour { observed: x.observed, status: StatusClass::of(boundary, x.status), code: x.status },
            )
        })
        .collect()
}
