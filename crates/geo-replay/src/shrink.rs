//! Witness minimization (architecture §11; plan R9; qualification Q28).
//!
//! A finding's witness (workload + forced decisions) is shrunk by delta
//! debugging while the obligation is preserved: the same rule meaning (by
//! digest) is violated, no rule that was satisfied becomes violated, every
//! kept node behaves as it did in the original run (same observed class and
//! status class), declared setup stays and no kept node loses a binding.
//! A shorter setup error never replaces the application failure: a node that
//! newly fails authentication rejects the candidate even when the rule is
//! still violated.
//!
//! Passes, repeated in rounds until a round accepts nothing: nodes (ddmin
//! over non-setup nodes), decisions (ddmin over forced alternatives), inputs
//! (ddmin over literal/generated inputs, never path parameters or identity
//! bindings), values (literals toward zero/empty, boundary generators toward
//! their first pick; entity and credential slots are identities and are not
//! touched). Structural rejections are decided without running; every other
//! candidate runs from a verified reset through the [`Runner`]. The result is
//! `one_minimal` only when the last round tried every single removal and
//! simplification within the budget; otherwise `smallest_known`.
//!
//! Flake policy (live runners): with `Config::confirm` = n, the original and
//! every executed candidate run n times from reset and the verdicts must
//! agree. A candidate accepted in one run and refused in another is flaky: it
//! is refused as `unknown` (never accepted), its step says so, and no
//! minimality claim rests on it. An original that does not violate the rule
//! in every run is not shrunk.

use crate::*;
use geo_contracts::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub struct Config {
    /// Candidate runs allowed. Structural rejections and repeated candidates
    /// cost nothing; the original's baseline run is not counted.
    pub budget: u32,
    /// Rounds of all passes.
    pub rounds: u32,
    /// Runs per executed candidate (and of the original) whose verdicts must
    /// agree; 1 trusts each run (deterministic runners).
    pub confirm: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config { budget: 500, rounds: 8, confirm: 1 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ShrinkError {
    /// The original witness is not a valid workload.
    Invalid(String),
    /// The original run could not be made.
    Run(String),
    /// The original run did not show the obligation under this runner:
    /// nothing to preserve.
    NotReproduced(String),
}

impl std::fmt::Display for ShrinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ShrinkError::Invalid(s) => write!(f, "invalid witness: {s}"),
            ShrinkError::Run(s) => write!(f, "the original witness could not run: {s}"),
            ShrinkError::NotReproduced(s) => write!(f, "the original witness does not reproduce: {s}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Shrunk {
    pub witness: Witness,
    /// The accepted run of the result (the baseline run when nothing shrank).
    pub observed: Observed,
    pub report: ShrinkReport,
}

/// The original run everything is compared with.
#[derive(Debug, Clone)]
pub struct Baseline {
    pub behaviour: BTreeMap<Id, Behaviour>,
    pub violated: BTreeSet<Digest>,
}

impl Baseline {
    pub fn of(w: &Witness, o: &Observed) -> Baseline {
        Baseline {
            behaviour: behaviours(&w.recipe.graph, o),
            violated: o
                .checks
                .iter()
                .filter(|c| c.result.verdict == CheckVerdict::Violated)
                .map(|c| c.digest.clone())
                .collect(),
        }
    }
}

pub type Rejection = (ShrinkRejection, String);

/// Does run `o` of candidate `w` show the same obligation as the baseline?
/// Ok carries the acceptance detail. Reasons are checked in a fixed order:
/// divergence, incomplete evidence, authentication, a new violation, the
/// target unexercised or satisfied, then any other change of a kept node.
pub fn judge(target: &Obligation, base: &Baseline, w: &Witness, o: &Observed) -> Result<String, Rejection> {
    if let Some(d) = &o.divergence {
        return Err((ShrinkRejection::Diverged, d.clone()));
    }
    if !o.complete {
        return Err((ShrinkRejection::Unknown, "evidence incomplete: no classification".into()));
    }
    let now = behaviours(&w.recipe.graph, o);
    let kept: Vec<&ActionNode> = w.recipe.graph.nodes.iter().collect();
    let auth: Vec<String> = kept
        .iter()
        .filter_map(|n| {
            let (b0, b1) = (base.behaviour.get(&n.id)?, now.get(&n.id)?);
            (b1.status == StatusClass::Auth && b0.status != StatusClass::Auth)
                .then(|| format!("{}: {} -> {}", n.id, b0.show(), b1.show()))
        })
        .collect();
    if !auth.is_empty() {
        return Err((
            ShrinkRejection::Authentication,
            format!("newly refused as unauthenticated or forbidden: {}", auth.join("; ")),
        ));
    }
    let Some(c) = o.check(&target.digest) else {
        return Err((ShrinkRejection::Unknown, format!("rule {} ({}) was not evaluated", target.rule, target.digest)));
    };
    if c.verdict == CheckVerdict::Unknown {
        return Err((ShrinkRejection::Unknown, format!("rule {} unknown: {}", target.rule, c.detail)));
    }
    let new: Vec<String> = o
        .checks
        .iter()
        .filter(|x| x.result.verdict == CheckVerdict::Violated && !base.violated.contains(&x.digest))
        .map(|x| x.result.rule.to_string())
        .collect();
    if !new.is_empty() {
        return Err((
            ShrinkRejection::DifferentViolation,
            format!("violates {} which the original did not", new.join(", ")),
        ));
    }
    match c.verdict {
        CheckVerdict::Unexercised | CheckVerdict::NotApplicable => {
            return Err((ShrinkRejection::Unexercised, format!("rule {} not exercised", target.rule)));
        }
        CheckVerdict::SatisfiedOnObservedExecution => {
            return Err((ShrinkRejection::NotViolated, format!("rule {} satisfied", target.rule)));
        }
        _ => {}
    }
    let changed: Vec<String> = kept
        .iter()
        .filter_map(|n| {
            let b0 = base.behaviour.get(&n.id)?;
            match now.get(&n.id) {
                None => Some(format!("{}: {} -> did not run", n.id, b0.show())),
                Some(b1) if !b1.same(b0) => Some(format!("{}: {} -> {}", n.id, b0.show(), b1.show())),
                _ => None,
            }
        })
        .collect();
    if !changed.is_empty() {
        return Err((ShrinkRejection::OutcomeChanged, changed.join("; ")));
    }
    Ok(format!("rule {} violated again; kept nodes unchanged", target.rule))
}

/// Result of one removal attempt inside [`ddmin`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attempt {
    Accepted,
    Rejected,
    /// Stop now (budget spent).
    Stop,
}

/// Delta debugging in removal form (Zeller and Hildebrandt's ddmin): try
/// removing chunks of `items`, then keeping single chunks, refining the
/// granularity down to single items. `remove` applies a removal to the
/// caller's current state and says whether it was accepted. Returns the
/// items kept and whether it ran to single items (false: stopped).
pub fn ddmin<T: Clone + PartialEq>(items: Vec<T>, mut remove: impl FnMut(&[T]) -> Attempt) -> (Vec<T>, bool) {
    let mut items = items;
    let mut n = 2usize;
    loop {
        if items.is_empty() {
            return (items, true);
        }
        let k = n.min(items.len());
        let chunks = split(&items, k);
        let mut progressed = false;
        for c in &chunks {
            match remove(c) {
                Attempt::Accepted => {
                    items.retain(|x| !c.contains(x));
                    n = k.saturating_sub(1).max(2);
                    progressed = true;
                    break;
                }
                Attempt::Rejected => {}
                Attempt::Stop => return (items, false),
            }
        }
        if !progressed && k > 2 {
            for c in &chunks {
                let rest: Vec<T> = items.iter().filter(|x| !c.contains(x)).cloned().collect();
                match remove(&rest) {
                    Attempt::Accepted => {
                        items = c.clone();
                        n = 2;
                        progressed = true;
                        break;
                    }
                    Attempt::Rejected => {}
                    Attempt::Stop => return (items, false),
                }
            }
        }
        if !progressed {
            if k >= items.len() {
                return (items, true);
            }
            n = (2 * k).min(items.len());
        }
    }
}

fn split<T: Clone>(items: &[T], k: usize) -> Vec<Vec<T>> {
    let (len, mut out, mut start) = (items.len(), vec![], 0);
    for i in 0..k {
        let end = start + (len - start) / (k - i);
        out.push(items[start..end].to_vec());
        start = end;
    }
    out
}

/// Inputs the inputs pass may remove: literal or generated values of
/// non-setup nodes that are not path parameters (part of the operation) or
/// identity bindings.
pub fn removable_inputs(g: &ActionGraph) -> Vec<(Id, String)> {
    g.nodes
        .iter()
        .filter(|n| n.stage != Stage::Setup)
        .flat_map(|n| {
            n.inputs
                .iter()
                .filter(|(k, b)| {
                    !k.starts_with("path.") && matches!(b, Binding::Literal { .. } | Binding::Generated { .. })
                })
                .map(move |(k, _)| (n.id.clone(), k.clone()))
        })
        .collect()
}

pub fn size(w: &Witness, o: &Observed) -> ShrinkSize {
    ShrinkSize {
        nodes: w.recipe.graph.nodes.len() as u32,
        inputs: removable_inputs(&w.recipe.graph).len() as u32,
        forced: w.forced.len() as u32,
        decisions: o.schedule.len() as u32,
    }
}

fn digest_of(w: &Witness) -> Digest {
    let mut b = w.recipe.encode();
    for f in &w.forced {
        b.push(b'\n');
        b.extend_from_slice(f.as_str().as_bytes());
    }
    Digest::of(&b)
}

/// `w` without the nodes in `removed`: ordering edges to them are dropped;
/// a kept node that consumes, completes on or retries a removed node is a
/// broken binding; declared setup is never removed; forced decisions of
/// removed nodes go with them.
pub fn without_nodes<R: Runner + ?Sized>(w: &Witness, removed: &[Id], runner: &R) -> Result<Witness, Rejection> {
    let gone: BTreeSet<&Id> = removed.iter().collect();
    let g = &w.recipe.graph;
    if let Some(n) = g.nodes.iter().find(|n| gone.contains(&n.id) && n.stage == Stage::Setup) {
        return Err((ShrinkRejection::DroppedSetup, format!("{} is declared setup", n.id)));
    }
    for n in g.nodes.iter().filter(|n| !gone.contains(&n.id)) {
        if let Some(r) = n.retry_of.as_ref().filter(|r| gone.contains(r)) {
            return Err((ShrinkRejection::BrokenBinding, format!("{} retries {r}", n.id)));
        }
        for (k, b) in &n.inputs {
            if let Binding::Output { node, .. } = b
                && gone.contains(node)
            {
                return Err((ShrinkRejection::BrokenBinding, format!("{}.{k} consumes the output of {node}", n.id)));
            }
        }
        if let Some(c) = &n.completion {
            for b in c.matches.values() {
                if let Binding::Output { node, .. } = b
                    && gone.contains(node)
                {
                    return Err((
                        ShrinkRejection::BrokenBinding,
                        format!("{}'s completion matches the output of {node}", n.id),
                    ));
                }
            }
        }
    }
    let mut r = w.recipe.clone();
    r.graph.nodes.retain(|n| !gone.contains(&n.id));
    for n in &mut r.graph.nodes {
        n.after.retain(|a| !gone.contains(a));
    }
    let problems = geo_workloads::validate(&r.graph);
    if !problems.is_empty() {
        return Err((ShrinkRejection::InvalidWorkload, problems.join("; ")));
    }
    let forced = w.forced.iter().filter(|a| runner.node_of(a).is_none_or(|n| !gone.contains(&n))).cloned().collect();
    Ok(Witness { recipe: r, forced })
}

// ------------------------------------------------------------- values

fn dec_parts(s: &str) -> Option<(i128, usize)> {
    let (neg, body) = s.strip_prefix('-').map_or((false, s), |r| (true, r));
    let (i, f) = body.split_once('.')?;
    let n: i128 = format!("{i}{f}").parse().ok()?;
    Some((if neg { -n } else { n }, f.len()))
}

fn dec_show(n: i128, scale: usize) -> String {
    let neg = n < 0;
    let a = format!("{:0>width$}", n.unsigned_abs(), width = scale + 1);
    let (i, f) = a.split_at(a.len() - scale);
    format!("{}{i}.{f}", if neg { "-" } else { "" })
}

/// Toward zero: 0, then values approaching `n` by halving distances.
fn toward_zero(n: i128) -> Vec<i128> {
    if n == 0 {
        return vec![];
    }
    let mut out = vec![0];
    let mut d = n.unsigned_abs() / 2;
    while d > 0 {
        let d_i = d as i128;
        out.push(if n > 0 { n - d_i } else { n + d_i });
        d /= 2;
    }
    out.dedup();
    out.retain(|x| *x != n);
    out
}

/// Simpler values, simplest first (never floats, references or maps).
pub fn simpler_value(v: &Value) -> Vec<Value> {
    match v {
        Value::Int(_) => v.as_i128().map(|n| toward_zero(n).into_iter().map(Value::int).collect()).unwrap_or_default(),
        Value::Dec(s) => dec_parts(s)
            .map(|(n, scale)| toward_zero(n).into_iter().map(|x| Value::Dec(dec_show(x, scale))).collect())
            .unwrap_or_default(),
        Value::Str(s) => {
            let chars: Vec<char> = s.chars().collect();
            let mut out: Vec<String> = vec![];
            for len in [0, chars.len() / 2, chars.len().saturating_sub(1)] {
                let c: String = chars[..len].iter().collect();
                if len < chars.len() && !out.contains(&c) {
                    out.push(c);
                }
            }
            out.into_iter().map(Value::Str).collect()
        }
        Value::Bool(true) => vec![Value::Bool(false)],
        Value::List(xs) if !xs.is_empty() => {
            let mut out = vec![Value::List(vec![])];
            if xs.len() > 2 {
                out.push(Value::List(xs[..xs.len() / 2].to_vec()));
            }
            if xs.len() > 1 {
                out.push(Value::List(xs[..xs.len() - 1].to_vec()));
            }
            out
        }
        Value::Bytes(b) if !b.is_empty() => {
            let mut out = vec![Value::Bytes(vec![])];
            if b.len() > 1 {
                out.push(Value::Bytes(b[..b.len() - 1].to_vec()));
            }
            out
        }
        _ => vec![],
    }
}

const INT_PICKS: &[&str] = &["min", "above_min", "below_max", "max"];
const DEC_PICKS: &[&str] = &["at", "below", "above"];

fn text(p: &BTreeMap<String, Value>, k: &str) -> Option<String> {
    match p.get(k)? {
        Value::Str(s) => Some(s.clone()),
        _ => None,
    }
}

/// Simpler generator parameters: a pinned earlier `choice`, an earlier
/// boundary pick. `fresh` identities are never simplified.
pub fn simpler_generated(generator: &str, p: &BTreeMap<String, Value>) -> Vec<(String, BTreeMap<String, Value>)> {
    let with = |k: &str, v: Value| {
        let mut q = p.clone();
        q.insert(k.into(), v);
        q
    };
    let picks = |order: &[&str], default: &str| -> Vec<(String, BTreeMap<String, Value>)> {
        let cur = text(p, "pick").unwrap_or_else(|| default.into());
        let at = order.iter().position(|x| *x == cur).unwrap_or(0);
        order[..at].iter().map(|x| (format!("pick {cur} -> {x}"), with("pick", Value::str(*x)))).collect()
    };
    match generator {
        "choice" => {
            let n = match p.get("values") {
                Some(Value::List(vs)) => vs.len(),
                _ => 0,
            };
            let cur = p.get("index").and_then(|v| v.as_i128()).map(|i| i as usize);
            let upto = cur.map_or(n, |c| c.min(n));
            (0..upto)
                .map(|i| {
                    let from = cur.map_or("seeded".to_string(), |c| c.to_string());
                    (format!("index {from} -> {i}"), with("index", Value::int(i as i128)))
                })
                .collect()
        }
        "int_boundary" => picks(INT_PICKS, "min"),
        "decimal_boundary" => picks(DEC_PICKS, "at"),
        _ => vec![],
    }
}

fn show(v: &Value) -> String {
    String::from_utf8_lossy(&v.encode()).into_owned()
}

#[derive(Debug, Clone)]
enum Site {
    Input(Id, String),
    Param(String),
}

fn sites(w: &Witness) -> Vec<Site> {
    let g = &w.recipe.graph;
    let mut out: Vec<Site> = g
        .nodes
        .iter()
        .filter(|n| n.stage != Stage::Setup)
        .flat_map(|n| {
            n.inputs
                .iter()
                .filter(|(_, b)| matches!(b, Binding::Literal { .. } | Binding::Generated { .. }))
                .map(move |(k, _)| Site::Input(n.id.clone(), k.clone()))
        })
        .collect();
    // Slots declared setup reads are part of the setup.
    let setup_slots: BTreeSet<&str> = g
        .nodes
        .iter()
        .filter(|n| n.stage == Stage::Setup)
        .flat_map(|n| n.inputs.values())
        .filter_map(|b| match b {
            Binding::Slot { slot } => Some(slot.as_str()),
            _ => None,
        })
        .collect();
    for k in w.recipe.parameters.keys().filter(|k| !setup_slots.contains(k.as_str())) {
        let ty = g.slots.iter().find(|s| s.id.as_str() == k).map(|s| s.ty.as_str());
        let identity = k.starts_with("cred/") || ty.is_some_and(|t| t.starts_with("entity:"));
        if !identity {
            out.push(Site::Param(k.clone()));
        }
    }
    out
}

fn simplify(w: &Witness, s: &Site) -> Vec<(String, Witness)> {
    match s {
        Site::Input(node, key) => {
            let Some(n) = w.recipe.graph.nodes.iter().position(|n| &n.id == node) else { return vec![] };
            let set = |b: Binding| {
                let mut c = w.clone();
                c.recipe.graph.nodes[n].inputs.insert(key.clone(), b);
                c
            };
            match w.recipe.graph.nodes[n].inputs.get(key) {
                Some(Binding::Literal { value }) => simpler_value(value)
                    .into_iter()
                    .map(|v| {
                        (format!("{node}.{key}: {} -> {}", show(value), show(&v)), set(Binding::Literal { value: v }))
                    })
                    .collect(),
                Some(Binding::Generated { generator, params }) => simpler_generated(generator.as_str(), params)
                    .into_iter()
                    .map(|(d, p)| {
                        (
                            format!("{node}.{key} ({generator}): {d}"),
                            set(Binding::Generated { generator: generator.clone(), params: p }),
                        )
                    })
                    .collect(),
                _ => vec![],
            }
        }
        Site::Param(k) => {
            let Some(v) = w.recipe.parameters.get(k) else { return vec![] };
            simpler_value(v)
                .into_iter()
                .map(|x| {
                    let mut c = w.clone();
                    c.recipe.parameters.insert(k.clone(), x.clone());
                    (format!("parameter {k}: {} -> {}", show(v), show(&x)), c)
                })
                .collect()
        }
    }
}

// ------------------------------------------------------------- engine

/// The verdict of repeated runs of one candidate: accepted only when every
/// run was accepted, refused (first reason) when every run was refused; a
/// disagreement is a flaky candidate, refused as unknown.
fn agree(mut verdicts: Vec<Result<(String, Observed), Rejection>>) -> Result<(String, Observed), Rejection> {
    let n = verdicts.len();
    let accepted = verdicts.iter().filter(|v| v.is_ok()).count();
    if accepted == n {
        let last = verdicts.pop().expect("at least one run");
        return last.map(|(d, o)| (if n > 1 { format!("{d} (in {n} of {n} runs)") } else { d }, o));
    }
    if accepted == 0 {
        return verdicts.into_iter().next().expect("at least one run");
    }
    let shown: Vec<String> = verdicts
        .iter()
        .enumerate()
        .map(|(i, v)| match v {
            Ok(_) => format!("run {} accepted", i + 1),
            Err((r, d)) => format!("run {} {} ({d})", i + 1, r.as_str()),
        })
        .collect();
    Err((ShrinkRejection::Unknown, format!("flaky: {}; not accepted", shown.join("; "))))
}

struct Engine<'a, R: Runner + ?Sized> {
    target: &'a Obligation,
    base: Baseline,
    runner: &'a mut R,
    budget: u32,
    confirm: u32,
    runs: u32,
    steps: Vec<ShrinkStep>,
    refused: BTreeSet<Digest>,
    exhausted: Option<String>,
    simplified: u32,
    current: Witness,
    observed: Observed,
}

fn list(xs: impl IntoIterator<Item = impl std::fmt::Display>) -> String {
    xs.into_iter().map(|x| x.to_string()).collect::<Vec<_>>().join(", ")
}

impl<R: Runner + ?Sized> Engine<'_, R> {
    fn step(&mut self, pass: &str, change: String, ran: bool, verdict: Result<String, Rejection>) {
        let (accepted, rejection, detail) = match verdict {
            Ok(d) => (true, None, d),
            Err((r, d)) => (false, Some(r), d),
        };
        self.steps.push(ShrinkStep { pass: pass.into(), change, ran, accepted, rejection, detail });
    }

    /// Judge one candidate; on acceptance it becomes the current witness.
    fn attempt(&mut self, pass: &str, change: String, candidate: Result<Witness, Rejection>) -> Attempt {
        if self.exhausted.is_some() {
            return Attempt::Stop;
        }
        let w = match candidate {
            Ok(w) => w,
            Err(r) => {
                self.step(pass, change, false, Err(r));
                return Attempt::Rejected;
            }
        };
        let d = digest_of(&w);
        if self.refused.contains(&d) {
            return Attempt::Rejected;
        }
        if self.runs + self.confirm > self.budget {
            self.exhausted = Some(format!("run budget {} spent", self.budget));
            return Attempt::Stop;
        }
        let mut verdicts = vec![];
        for _ in 0..self.confirm {
            self.runs += 1;
            verdicts.push(match self.runner.run(&w) {
                Ok(o) => judge(self.target, &self.base, &w, &o).map(|ok| (ok, o)),
                Err(e) => Err((ShrinkRejection::Unknown, format!("run failed: {e}"))),
            });
        }
        let verdict = agree(verdicts);
        match verdict {
            Ok((detail, o)) => {
                self.step(pass, change, true, Ok(detail));
                self.current = w;
                self.observed = o;
                Attempt::Accepted
            }
            Err(r) => {
                self.step(pass, change, true, Err(r));
                self.refused.insert(d);
                Attempt::Rejected
            }
        }
    }

    fn nodes(&mut self) -> bool {
        let items: Vec<Id> =
            self.current.recipe.graph.nodes.iter().filter(|n| n.stage != Stage::Setup).map(|n| n.id.clone()).collect();
        ddmin(items, |set| {
            let cand = without_nodes(&self.current, set, &*self.runner);
            self.attempt("nodes", format!("remove nodes {}", list(set)), cand)
        })
        .1
    }

    fn decisions(&mut self) -> bool {
        let items = self.current.forced.clone();
        ddmin(items, |set| {
            let mut w = self.current.clone();
            w.forced.retain(|f| !set.contains(f));
            self.attempt("decisions", format!("release forced decisions {}", list(set)), Ok(w))
        })
        .1
    }

    fn inputs(&mut self) -> bool {
        let items = removable_inputs(&self.current.recipe.graph);
        ddmin(items, |set| {
            let mut w = self.current.clone();
            for n in &mut w.recipe.graph.nodes {
                n.inputs.retain(|k, _| !set.iter().any(|(id, key)| id == &n.id && key == k));
            }
            let change = format!("remove inputs {}", list(set.iter().map(|(n, k)| format!("{n}.{k}"))));
            self.attempt("inputs", change, Ok(w))
        })
        .1
    }

    fn values(&mut self) -> bool {
        for site in sites(&self.current) {
            loop {
                let mut accepted = false;
                for (change, cand) in simplify(&self.current, &site) {
                    match self.attempt("values", change, Ok(cand)) {
                        Attempt::Accepted => {
                            self.simplified += 1;
                            accepted = true;
                            break;
                        }
                        Attempt::Rejected => {}
                        Attempt::Stop => return false,
                    }
                }
                if !accepted {
                    break;
                }
            }
        }
        self.exhausted.is_none()
    }
}

/// Shrink `original` while it keeps showing `target`. The original runs
/// first (not counted against the budget) and must violate the target; its
/// node behaviours and violated rules are the baseline every candidate is
/// judged against.
pub fn shrink<R: Runner + ?Sized>(
    target: &Obligation,
    original: Witness,
    runner: &mut R,
    cfg: &Config,
) -> Result<Shrunk, ShrinkError> {
    let problems = geo_workloads::validate(&original.recipe.graph);
    if !problems.is_empty() {
        return Err(ShrinkError::Invalid(problems.join("; ")));
    }
    let o = runner.run(&original).map_err(ShrinkError::Run)?;
    if let Some(d) = &o.divergence {
        return Err(ShrinkError::NotReproduced(format!("diverged: {d}")));
    }
    if !o.complete {
        return Err(ShrinkError::NotReproduced("evidence incomplete".into()));
    }
    if !o.violated(&target.digest) {
        let got = o.check(&target.digest).map_or("not evaluated", |c| c.verdict.as_str());
        return Err(ShrinkError::NotReproduced(format!("rule {} is {got}", target.rule)));
    }
    let base = Baseline::of(&original, &o);
    // The original must show the same obligation in every confirming run.
    for i in 1..cfg.confirm.max(1) {
        let again = runner.run(&original).map_err(ShrinkError::Run)?;
        if let Err((r, d)) = judge(target, &base, &original, &again) {
            return Err(ShrinkError::NotReproduced(format!(
                "flaky: run {} of the original was refused as {} ({d})",
                i + 1,
                r.as_str()
            )));
        }
    }
    let original_size = size(&original, &o);
    let mut e = Engine {
        target,
        base,
        runner,
        budget: cfg.budget,
        confirm: cfg.confirm.max(1),
        runs: 0,
        steps: vec![],
        refused: BTreeSet::new(),
        exhausted: None,
        simplified: 0,
        current: original,
        observed: o,
    };
    let setup: Vec<Id> =
        e.current.recipe.graph.nodes.iter().filter(|n| n.stage == Stage::Setup).map(|n| n.id.clone()).collect();
    for s in setup {
        e.step(
            "setup",
            format!("remove setup node {s}"),
            false,
            Err((
                ShrinkRejection::DroppedSetup,
                "declared setup is kept: a shorter setup failure must not replace the application failure".into(),
            )),
        );
    }
    let mut minimal = false;
    for round in 1..=cfg.rounds.max(1) {
        let (before, from) = (e.steps.iter().filter(|s| s.accepted).count(), e.steps.len());
        let complete = e.nodes() && e.decisions() && e.inputs() && e.values() && e.nodes();
        if !complete || e.exhausted.is_some() {
            break;
        }
        if e.steps.iter().filter(|s| s.accepted).count() == before {
            // A candidate refused for missing evidence was not shown to lose
            // the violation: no minimality claim rests on it.
            let unknown = e.steps[from..].iter().filter(|s| s.rejection == Some(ShrinkRejection::Unknown)).count();
            if unknown == 0 {
                minimal = true;
            } else {
                e.exhausted = Some(format!(
                    "no minimality claim: {unknown} candidate(s) of the last round had no conclusive evidence"
                ));
            }
            break;
        }
        if round == cfg.rounds.max(1) {
            e.exhausted = Some(format!("round limit {} reached while still shrinking", cfg.rounds.max(1)));
        }
    }
    let report = ShrinkReport {
        rule: target.rule.clone(),
        rule_digest: target.digest.clone(),
        original: original_size,
        result: size(&e.current, &e.observed),
        simplified: e.simplified,
        workload: e.current.recipe.clone(),
        forced: e.current.forced.clone(),
        runs: e.runs,
        budget: e.budget,
        minimality: if minimal { Minimality::OneMinimal } else { Minimality::SmallestKnown },
        exhausted: e.exhausted.clone(),
        steps: e.steps,
    };
    Ok(Shrunk { witness: e.current, observed: e.observed, report })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ddmin_finds_a_one_minimal_pair() {
        let items: Vec<u32> = (0..16).collect();
        let mut kept: Vec<u32> = items.clone();
        let (out, complete) = ddmin(items, |set| {
            let rest: Vec<u32> = kept.iter().copied().filter(|x| !set.contains(x)).collect();
            if rest.contains(&3) && rest.contains(&11) {
                kept = rest;
                Attempt::Accepted
            } else {
                Attempt::Rejected
            }
        });
        assert!(complete);
        assert_eq!(out, vec![3, 11]);
    }

    #[test]
    fn ddmin_stops_when_told() {
        let mut calls = 0;
        let (out, complete) = ddmin((0..8).collect::<Vec<u32>>(), |_| {
            calls += 1;
            if calls == 3 { Attempt::Stop } else { Attempt::Rejected }
        });
        assert!(!complete);
        assert_eq!(out.len(), 8);
    }

    #[test]
    fn values_simplify_toward_zero_and_empty() {
        assert_eq!(simpler_value(&Value::int(100)), [0, 50, 75, 88, 94, 97, 99].map(Value::int));
        assert_eq!(simpler_value(&Value::int(-3)), [0, -2].map(Value::int));
        assert!(simpler_value(&Value::int(0)).is_empty());
        assert_eq!(simpler_value(&Value::Dec("10.50".into()))[0], Value::Dec("0.00".into()));
        assert_eq!(
            simpler_value(&Value::Dec("-0.04".into())),
            vec![Value::Dec("0.00".into()), Value::Dec("-0.02".into()), Value::Dec("-0.03".into())]
        );
        assert_eq!(simpler_value(&Value::str("abcd")), vec![Value::str(""), Value::str("ab"), Value::str("abc")]);
        assert_eq!(simpler_value(&Value::Bool(true)), vec![Value::Bool(false)]);
        assert!(simpler_value(&Value::F64(0)).is_empty());
    }

    #[test]
    fn generators_simplify_to_earlier_picks_and_never_touch_fresh() {
        let p = |kv: &[(&str, Value)]| kv.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<BTreeMap<_, _>>();
        let d = simpler_generated("decimal_boundary", &p(&[("pick", Value::str("above"))]));
        assert_eq!(d.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["pick above -> at", "pick above -> below"]);
        assert!(simpler_generated("decimal_boundary", &p(&[])).is_empty());
        assert_eq!(simpler_generated("int_boundary", &p(&[("pick", Value::str("max"))])).len(), 3);
        let c = simpler_generated("choice", &p(&[("values", Value::List(vec![Value::int(1), Value::int(2)]))]));
        assert_eq!(c.len(), 2);
        assert!(simpler_generated("fresh", &p(&[("prefix", Value::str("rr"))])).is_empty());
    }

    #[test]
    fn status_classes_separate_authentication() {
        assert_eq!(StatusClass::of(Boundary::Http, Some(401)), StatusClass::Auth);
        assert_eq!(StatusClass::of(Boundary::Http, Some(403)), StatusClass::Auth);
        assert_eq!(StatusClass::of(Boundary::Http, Some(404)), StatusClass::Client);
        assert_eq!(StatusClass::of(Boundary::Http, Some(503)), StatusClass::Server);
        assert_eq!(StatusClass::of(Boundary::Process, Some(1)), StatusClass::Exit);
        assert_eq!(StatusClass::of(Boundary::Process, Some(0)), StatusClass::Ok);
        assert_eq!(StatusClass::of(Boundary::Http, None), StatusClass::Absent);
    }
}
