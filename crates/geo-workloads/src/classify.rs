//! Q16: what an executed node actually did, from attributed committed
//! effects, provider receipts and completion observations. The response
//! status alone never decides: a 2xx with no committed effect is not a
//! write, an acknowledgment is async only when a later completion is seen,
//! and incomplete evidence classifies as unknown.

use crate::*;

fn is_write(o: &Observation) -> bool {
    ["insert:", "update:", "delete:"].iter().any(|p| o.op.name.starts_with(p))
}

fn rows(o: &Observation) -> Option<i128> {
    o.values.get("rows_affected").and_then(|v| v.as_i128())
}

/// Did this statement's effect commit? Autocommitted statements are
/// committed themselves; statements in a transaction follow its end.
pub fn committed(o: &Observation, all: &[Observation]) -> bool {
    match (&o.txn, o.phase) {
        (_, Phase::Committed) => true,
        (Some(t), Phase::Completed) => all.iter().any(|c| {
            c.op.name == "commit" && c.txn.as_ref() == Some(t) && c.source == o.source && c.phase == Phase::Committed
        }),
        _ => false,
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Writes {
    /// Committed writes that changed rows.
    pub committed: u64,
    /// Committed writes that changed nothing (rows_affected = 0).
    pub unchanged: u64,
    /// Writes whose transaction did not commit.
    pub uncommitted: u64,
}

pub fn writes(stmts: &[&Observation], all: &[Observation]) -> Writes {
    let mut w = Writes::default();
    for o in stmts.iter().filter(|o| !o.observer && is_write(o)) {
        if !committed(o, all) {
            w.uncommitted += 1;
        } else if rows(o) == Some(0) {
            w.unchanged += 1;
        } else {
            w.committed += 1;
        }
    }
    w
}

/// Does `o` match a completion's resolved values? Keys are `where.<col>`,
/// `set.<col>`, `param` (any statement parameter) or a plain value name.
pub fn matches(o: &Observation, want: &BTreeMap<String, J>) -> bool {
    want.iter().all(|(k, v)| {
        let v = value(v);
        let eq = |x: &Value| {
            x == &v
                || plain(x) == plain(&v)
                || plain(x).to_string().trim_matches('"') == plain(&v).to_string().trim_matches('"')
        };
        let field = |m: &str, c: &str| match o.values.get(m) {
            Some(Value::Map(mm)) => mm.get(c).is_some_and(eq),
            _ => false,
        };
        if let Some(c) = k.strip_prefix("where.") {
            field("where", c)
        } else if let Some(c) = k.strip_prefix("set.") {
            field("set", c)
        } else if k == "param" {
            matches!(o.values.get("params"), Some(Value::List(ps)) if ps.iter().any(eq))
        } else {
            o.values.get(k).is_some_and(eq)
        }
    })
}

/// Is the completion observed (committed where it is a statement)?
pub fn completion_seen(c: &Completion, want: &BTreeMap<String, J>, all: &[Observation]) -> bool {
    all.iter().any(|o| {
        !o.observer
            && o.op.name == c.op.name
            && o.op.boundary == c.op.boundary
            && matches(o, want)
            && (o.op.boundary != Boundary::Sql || committed(o, all))
    })
}

pub struct NodeEvidence<'a> {
    pub node: &'a ActionNode,
    /// HTTP status or process exit code.
    pub status: Option<i64>,
    /// Store statements attributed to this node.
    pub statements: Vec<&'a Observation>,
    /// Every observation of the trial (transaction ends).
    pub all: &'a [Observation],
    /// Provider effects that appeared while the node ran.
    pub new_receipts: u64,
    /// For a node with a completion: whether it was seen within its bound.
    pub completion: Option<bool>,
    pub attribution: Attribution,
    /// Observation channels lost nothing.
    pub complete: bool,
    /// Stateful services in the environment whose effects are not observed
    /// (e.g. a cache or broker without a gateway): "nothing observed" is then
    /// not "nothing written".
    pub unobserved: &'a [String],
}

fn failed(status: Option<i64>, process: bool) -> bool {
    match status {
        Some(s) if process => s != 0,
        Some(s) => s >= 400,
        None => false,
    }
}

pub fn classify(e: &NodeEvidence) -> NodeOutcome {
    let n = e.node;
    let w = writes(&e.statements, e.all);
    let effects = w.committed + e.new_receipts;
    let process = n.op.boundary == Boundary::Process;
    let (observed, detail) = if !e.complete {
        (Expectation::Unknown, "observation evidence is incomplete; no classification".to_string())
    } else if e.attribution == Attribution::None && n.op.boundary == Boundary::Http && e.new_receipts == 0 {
        (Expectation::Unknown, "store effects could not be attributed to this node".to_string())
    } else if effects > 0 {
        let why = if failed(e.status, process) {
            format!("error status {:?} but {effects} committed effect(s): a partial effect", e.status)
        } else {
            format!("{} committed write(s), {} provider effect(s)", w.committed, e.new_receipts)
        };
        (Expectation::Write, why)
    } else if failed(e.status, process) {
        (
            Expectation::Rejection,
            format!(
                "status {:?}; nothing committed ({} write(s) rolled back or not committed)",
                e.status, w.uncommitted
            ),
        )
    } else if let Some(seen) = e.completion {
        if seen {
            (Expectation::AsyncAck, "acknowledged without an immediate effect; completion observed later".into())
        } else {
            (
                Expectation::Unknown,
                "acknowledged; completion not observed within its bound (incomplete, not a read)".into(),
            )
        }
    } else if w.unchanged > 0 || (n.retry_of.is_some() && e.new_receipts == 0) {
        (Expectation::IdempotentNoop, format!("{} write(s) changed nothing; no provider effect", w.unchanged))
    } else if !e.unobserved.is_empty() && n.expect != Some(Expectation::Read) {
        (
            Expectation::Unknown,
            format!(
                "no effect on observed stores, but {} not observed: not assumed to be a read",
                e.unobserved.join(", ")
            ),
        )
    } else if !e.unobserved.is_empty() {
        (Expectation::Read, format!("no effect on observed stores ({} not observed)", e.unobserved.join(", ")))
    } else {
        (Expectation::Read, "no write attempted, no provider effect".into())
    };
    let detail = match n.expect {
        Some(x) if x != observed && observed != Expectation::Unknown => {
            format!("expected {}, observed {}: {detail}", x.as_str(), observed.as_str())
        }
        _ => detail,
    };
    NodeOutcome {
        node: n.id.clone(),
        expected: n.expect,
        observed,
        status: e.status,
        committed: w.committed,
        receipts: e.new_receipts,
        completed: e.completion,
        attribution: e.attribution,
        detail,
    }
}
