//! Test support: a [`Runner`] that executes workload witnesses on the
//! reference model (`geo_reference::model`), so minimization, replay and fix
//! verification are checked against independent finite semantics.
//!
//! Each workload node becomes one reference actor. A node with a dependency
//! is spawned at the end of its producer's program (graphs here are trees),
//! so ordering and enabling come from the model, not from the runner. An
//! application "revision" ([`App`]) chooses the program of each operation:
//! sessions per principal (401 without a login), orders, refunds (racy
//! check-then-act, unchecked, effect before the authentication check,
//! deleted, no-op, forbidden), browsing, notes and balances. Every node ends
//! with a `status:<node>` effect carrying its response code; node outcomes
//! are classified from what the actor actually did (committed writes and
//! business effects make a write even with an error status, as in
//! `geo_workloads::classify`).
//!
//! Decisions are the model's scheduling points. An alternative is
//! `<node>/<k>` (the node's k-th step), stable across re-execution and
//! across removal of other nodes. Forced alternatives are taken as soon as
//! they are offered, later forced ones are held back until then, and the
//! default policy otherwise continues the last actor or takes the earliest
//! node in graph order.

#![allow(dead_code)]

pub mod generate;

use geo_contracts::*;
use geo_reference::model::{self, EventKind, Expr, Instr, Model, Property, Run, Verdict};
use geo_replay::*;
use serde_json::Value as J;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

pub fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

/// Reference names are `&'static str`: intern each distinct name once.
pub fn name(s: &str) -> &'static str {
    static NAMES: OnceLock<Mutex<BTreeMap<String, &'static str>>> = OnceLock::new();
    let mut m = NAMES.get_or_init(Default::default).lock().unwrap();
    if let Some(n) = m.get(s) {
        return n;
    }
    let leaked: &'static str = Box::leak(s.to_string().into_boxed_str());
    m.insert(s.to_string(), leaked);
    leaked
}

/// The one place a reference model is built.
pub fn reference_model(actors: Vec<Vec<Instr>>) -> Model {
    Model { initial: BTreeMap::new(), actors }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refund {
    /// Reads the refunded flag, then refunds and sets it: safe when
    /// sequential, a double refund when two interleave.
    CheckThenAct,
    /// Never reads the flag: a retry refunds twice.
    Unchecked,
    /// Performs the refund before checking the session (the effect happens
    /// even when the response is 401).
    EffectBeforeAuth,
    /// The endpoint was removed (404).
    Deleted,
    /// Answers 200 and does nothing.
    Noop,
    /// Refuses every caller (403).
    Forbidden,
    /// Check-then-act that refuses a duplicate with 409 (a correct fix that
    /// changes the retry's outcome).
    RejectDuplicate,
}

/// One application revision: which program each operation runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct App {
    pub refund: Refund,
    /// Withdrawals check the balance first.
    pub withdraw_checked: bool,
}

impl Default for App {
    fn default() -> Self {
        App { refund: Refund::CheckThenAct, withdraw_checked: true }
    }
}

/// A rule the runner evaluates, with the reference property that decides it.
#[derive(Debug, Clone)]
pub struct RefRule {
    pub rule: RuleVersion,
    pub property: Property,
}

pub fn rule_version(rule: &str, body: RuleBody, evidence: Vec<EvidenceNeed>) -> RuleVersion {
    let meaning = RuleMeaning { body, unless: vec![], units: BTreeMap::new(), evidence };
    let digest = Digest::of(&meaning.encode());
    RuleVersion { id: id(rule), meaning, digest, intent: IntentLevel::ApprovedRule, provenance: "test".into() }
}

pub fn refund_once() -> RefRule {
    RefRule {
        rule: rule_version(
            "refund-once",
            RuleBody::AtMostOnceEffect { tool: id("payments"), operation: "refund".into() },
            vec![EvidenceNeed::SettledTrial, EvidenceNeed::EffectReceipts],
        ),
        property: Property::AtMostOnce { name: "refund" },
    }
}

pub fn balance_nonnegative() -> RefRule {
    RefRule {
        rule: rule_version(
            "balance-nonnegative",
            RuleBody::NumericBound {
                ns: "api.accounts".into(),
                column: "bal".into(),
                min: Some(Value::int(0)),
                max: None,
            },
            vec![EvidenceNeed::FinalState],
        ),
        property: Property::AlwaysInRange { var: "bal", min: 0, max: i64::MAX },
    }
}

/// A stable small key for an entity produced by a node (order ids).
pub fn key_of(node: &Id) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in node.as_str().bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    (h % 997) as i64 + 1
}

// ------------------------------------------------------------ programs

#[derive(Clone)]
enum Ins {
    I(Instr),
    /// Jump to a label when the condition is 0.
    Unless(Expr, &'static str),
    Label(&'static str),
}

fn assemble(code: Vec<Ins>) -> Vec<Instr> {
    let mut at = BTreeMap::new();
    let mut n = 0;
    for i in &code {
        match i {
            Ins::Label(l) => {
                at.insert(*l, n);
            }
            _ => n += 1,
        }
    }
    code.into_iter()
        .filter_map(|i| match i {
            Ins::I(x) => Some(x),
            Ins::Unless(cond, l) => Some(Instr::JumpIfNot { cond, target: at[l] }),
            Ins::Label(_) => None,
        })
        .collect()
}

fn eq(a: Expr, b: Expr) -> Expr {
    Expr::Eq(Box::new(a), Box::new(b))
}

fn gt(a: Expr, b: Expr) -> Expr {
    Expr::Gt(Box::new(a), Box::new(b))
}

fn status(node: &Id, code: i64) -> Ins {
    Ins::I(Instr::Effect { name: name(&format!("status:{node}")), key: Expr::c(code) })
}

fn jump(l: &'static str) -> Ins {
    Ins::Unless(Expr::c(0), l)
}

/// Resolved node inputs as the runner uses them.
struct Inputs {
    amount: i64,
    text: i64,
    order: i64,
}

fn number(j: Option<&J>) -> i64 {
    match j {
        Some(J::Number(n)) => n.as_i64().unwrap_or(0),
        Some(J::String(s)) => {
            // Exact decimals as cents; integers as they are.
            match s.split_once('.') {
                Some((i, f)) => {
                    let f = format!("{f:0<2}");
                    (i.parse::<i64>().unwrap_or(0)) * 100 + f[..2].parse::<i64>().unwrap_or(0)
                }
                None => s.parse().unwrap_or(s.len() as i64),
            }
        }
        _ => 0,
    }
}

fn program(app: &App, n: &ActionNode, x: &Inputs, children: Vec<Vec<Instr>>) -> Vec<Instr> {
    let session = name(&format!("session:{}", n.actor));
    let auth = || vec![Ins::I(Instr::Read { var: session, into: "s" }), Ins::Unless(Expr::l("s"), "unauth")];
    let order = name(&format!("order:{}", x.order));
    let refunded = name(&format!("refunded:{}", x.order));
    let refund = Ins::I(Instr::Effect { name: "refund", key: Expr::c(x.order) });
    let op = n.op.name.strip_prefix("api:").unwrap_or("");
    let mut c: Vec<Ins> = match op {
        "login" => vec![Ins::I(Instr::Write { var: session, value: Expr::c(1) }), status(&n.id, 200)],
        "create_order" => {
            let mine = name(&format!("order:{}", key_of(&n.id)));
            [auth(), vec![Ins::I(Instr::Write { var: mine, value: Expr::c(1) }), status(&n.id, 200)]].concat()
        }
        "refund" => match app.refund {
            Refund::CheckThenAct => [
                auth(),
                vec![
                    Ins::I(Instr::Read { var: order, into: "o" }),
                    Ins::Unless(Expr::l("o"), "missing"),
                    Ins::I(Instr::Read { var: refunded, into: "r" }),
                    Ins::Unless(eq(Expr::l("r"), Expr::c(0)), "already"),
                    refund,
                    Ins::I(Instr::Write { var: refunded, value: Expr::c(1) }),
                    status(&n.id, 200),
                    jump("end"),
                    Ins::Label("already"),
                    status(&n.id, 200),
                    jump("end"),
                    Ins::Label("missing"),
                    status(&n.id, 404),
                    jump("end"),
                ],
            ]
            .concat(),
            Refund::Unchecked => [
                auth(),
                vec![
                    Ins::I(Instr::Read { var: order, into: "o" }),
                    Ins::Unless(Expr::l("o"), "missing"),
                    refund,
                    Ins::I(Instr::Write { var: refunded, value: Expr::c(1) }),
                    status(&n.id, 200),
                    jump("end"),
                    Ins::Label("missing"),
                    status(&n.id, 404),
                    jump("end"),
                ],
            ]
            .concat(),
            Refund::EffectBeforeAuth => [
                vec![refund],
                auth(),
                vec![Ins::I(Instr::Write { var: refunded, value: Expr::c(1) }), status(&n.id, 200)],
            ]
            .concat(),
            Refund::RejectDuplicate => [
                auth(),
                vec![
                    Ins::I(Instr::Read { var: order, into: "o" }),
                    Ins::Unless(Expr::l("o"), "missing"),
                    Ins::I(Instr::Read { var: refunded, into: "r" }),
                    Ins::Unless(eq(Expr::l("r"), Expr::c(0)), "already"),
                    refund,
                    Ins::I(Instr::Write { var: refunded, value: Expr::c(1) }),
                    status(&n.id, 200),
                    jump("end"),
                    Ins::Label("already"),
                    status(&n.id, 409),
                    jump("end"),
                    Ins::Label("missing"),
                    status(&n.id, 404),
                    jump("end"),
                ],
            ]
            .concat(),
            Refund::Deleted => vec![status(&n.id, 404)],
            Refund::Noop => [auth(), vec![status(&n.id, 200)]].concat(),
            Refund::Forbidden => [auth(), vec![status(&n.id, 403)]].concat(),
        },
        "browse" => [auth(), vec![Ins::I(Instr::Read { var: "catalog", into: "c" }), status(&n.id, 200)]].concat(),
        "note" => [
            auth(),
            vec![
                Ins::I(Instr::Write { var: name(&format!("note:{}", n.actor)), value: Expr::c(x.text) }),
                status(&n.id, 200),
            ],
        ]
        .concat(),
        "deposit" => [
            auth(),
            vec![
                Ins::I(Instr::Read { var: "bal", into: "b" }),
                Ins::I(Instr::Write {
                    var: "bal",
                    value: Expr::Add(Box::new(Expr::l("b")), Box::new(Expr::c(x.amount))),
                }),
                status(&n.id, 200),
            ],
        ]
        .concat(),
        "withdraw" => {
            let mut w = auth();
            w.push(Ins::I(Instr::Read { var: "bal", into: "b" }));
            if app.withdraw_checked {
                w.push(Ins::Unless(gt(Expr::l("b"), Expr::c(x.amount - 1)), "short"));
            }
            w.extend([
                Ins::I(Instr::Write {
                    var: "bal",
                    value: Expr::Sub(Box::new(Expr::l("b")), Box::new(Expr::c(x.amount))),
                }),
                status(&n.id, 200),
                jump("end"),
                Ins::Label("short"),
                status(&n.id, 400),
                jump("end"),
            ]);
            w
        }
        _ => vec![status(&n.id, 404)],
    };
    c.extend([jump("end"), Ins::Label("unauth"), status(&n.id, 401), Ins::Label("end")]);
    c.extend(children.into_iter().map(|p| Ins::I(Instr::Spawn { program: p })));
    assemble(c)
}

// -------------------------------------------------------------- runner

pub struct RefRunner {
    pub app: App,
    pub rules: Vec<RefRule>,
    /// Generator seed (the trial identity generated values derive from).
    pub seed: String,
    /// Seeded random choice where nothing is forced (search), instead of the
    /// default policy.
    pub random: Option<u64>,
    /// Runs made.
    pub runs: u32,
    /// After a divergence, keep running with the default policy (replay) or
    /// stop (shrinking).
    pub continue_after_divergence: bool,
    /// Report every run's evidence as incomplete (a dropped observation).
    pub incomplete: bool,
}

impl RefRunner {
    pub fn new(app: App, rules: Vec<RefRule>) -> Self {
        RefRunner {
            app,
            rules,
            seed: "trial-1".into(),
            random: None,
            runs: 0,
            continue_after_divergence: false,
            incomplete: false,
        }
    }
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
}

impl Runner for RefRunner {
    fn run(&mut self, w: &Witness) -> Result<Observed, String> {
        self.runs += 1;
        let g = &w.recipe.graph;
        let problems = geo_workloads::validate(g);
        if !problems.is_empty() {
            return Err(problems.join("; "));
        }
        // Tree: each node has at most one producer; children spawn at its end.
        let mut parent: BTreeMap<Id, Id> = BTreeMap::new();
        for n in &g.nodes {
            let d = geo_workloads::deps(n);
            if d.len() > 1 {
                return Err(format!("reference runner: {} has several dependencies", n.id));
            }
            if let Some(p) = d.into_iter().next() {
                parent.insert(n.id.clone(), p);
            }
        }
        // Inputs in dependency order: orders are outputs of create_order
        // (its key) and of refunds (the order they refunded).
        let mut outputs: BTreeMap<Id, J> = BTreeMap::new();
        let mut inputs: BTreeMap<Id, Inputs> = BTreeMap::new();
        for wave in geo_workloads::waves(g).map_err(|e| e.to_string())? {
            for nid in wave {
                let n = geo_workloads::node(g, nid.as_str()).unwrap();
                let resolver =
                    geo_workloads::Resolver { params: &w.recipe.parameters, outputs: &outputs, seed: &self.seed };
                let r = geo_workloads::resolve(n, &resolver).map_err(|e| format!("{}: {e:#}", n.id))?;
                let text = |k: &str| match r.get(k) {
                    Some(J::String(s)) => s.chars().count() as i64,
                    _ => 0,
                };
                let x = Inputs {
                    amount: number(r.get("body.amount")),
                    text: text("body.text") + text("body.greeting"),
                    order: number(r.get("body.order")),
                };
                match n.op.name.as_str() {
                    "api:create_order" => {
                        outputs.insert(n.id.clone(), serde_json::json!({ "order": key_of(&n.id) }));
                    }
                    "api:refund" => {
                        outputs.insert(n.id.clone(), serde_json::json!({ "order": x.order }));
                    }
                    _ => {}
                }
                inputs.insert(n.id.clone(), x);
            }
        }
        fn build(
            app: &App,
            g: &ActionGraph,
            parent: &BTreeMap<Id, Id>,
            ins: &BTreeMap<Id, Inputs>,
            n: &ActionNode,
        ) -> Vec<Instr> {
            let kids = g
                .nodes
                .iter()
                .filter(|c| parent.get(&c.id) == Some(&n.id))
                .map(|c| build(app, g, parent, ins, c))
                .collect();
            program(app, n, &ins[&n.id], kids)
        }
        let roots: Vec<&ActionNode> = g.nodes.iter().filter(|n| !parent.contains_key(&n.id)).collect();
        let m = reference_model(roots.iter().map(|n| build(&self.app, g, &parent, &inputs, n)).collect());
        let order: BTreeMap<Id, usize> = g.nodes.iter().enumerate().map(|(i, n)| (n.id.clone(), i)).collect();
        let children: BTreeMap<Id, Vec<Id>> = g
            .nodes
            .iter()
            .map(|n| {
                (
                    n.id.clone(),
                    g.nodes.iter().filter(|c| parent.get(&c.id) == Some(&n.id)).map(|c| c.id.clone()).collect(),
                )
            })
            .collect();

        let mut run = Run::new(&m);
        let mut actor_node: Vec<Id> = roots.iter().map(|n| n.id.clone()).collect();
        let mut spawned: Vec<usize> = vec![0; actor_node.len()];
        let mut seen_events = 0;
        let adopt = |run: &Run, actor_node: &mut Vec<Id>, spawned: &mut Vec<usize>, seen: &mut usize| {
            for e in &run.history()[*seen..] {
                if let EventKind::Spawned { child } = e.kind {
                    let p = actor_node[e.actor].clone();
                    let k = spawned[e.actor];
                    spawned[e.actor] += 1;
                    assert_eq!(child, actor_node.len());
                    actor_node.push(children[&p][k].clone());
                    spawned.push(0);
                }
            }
            *seen = run.history().len();
        };
        adopt(&run, &mut actor_node, &mut spawned, &mut seen_events);
        let mut steps: Vec<u32> = vec![0; actor_node.len()];
        let mut forced: Vec<Id> = w.forced.clone();
        let mut schedule: Vec<Id> = vec![];
        let mut divergence: Option<String> = None;
        let mut rng = self.random.map(Rng);
        let mut last: Option<usize> = None;
        loop {
            steps.resize(actor_node.len(), 0);
            let enabled = run.enabled();
            let alt = |a: usize| id(&format!("{}/{}", actor_node[a], steps[a]));
            if enabled.is_empty() {
                if let Some(f) = forced.first()
                    && divergence.is_none()
                {
                    divergence = Some(format!("forced {f} was never offered"));
                }
                break;
            }
            let offered: Vec<(usize, Id)> = enabled.iter().map(|&a| (a, alt(a))).collect();
            let pick = if let Some(head) = forced.first().cloned()
                && let Some((a, _)) = offered.iter().find(|(_, x)| *x == head)
            {
                forced.remove(0);
                Some(*a)
            } else {
                let held: BTreeSet<&Id> = forced.iter().collect();
                let free: Vec<usize> = offered.iter().filter(|(_, x)| !held.contains(x)).map(|(a, _)| *a).collect();
                if free.is_empty() {
                    if divergence.is_none() {
                        divergence = Some(format!(
                            "forced {} not offered at decision {} (offered: {})",
                            forced[0],
                            schedule.len(),
                            offered.iter().map(|(_, x)| x.to_string()).collect::<Vec<_>>().join(", ")
                        ));
                    }
                    if !self.continue_after_divergence {
                        break;
                    }
                    forced.clear();
                    None
                } else if let Some(r) = rng.as_mut() {
                    Some(free[r.below(free.len())])
                } else if let Some(l) = last.filter(|l| free.contains(l)) {
                    Some(l)
                } else {
                    free.iter().copied().min_by_key(|a| order[&actor_node[*a]])
                }
            };
            let Some(a) = pick else { continue };
            schedule.push(alt(a));
            run.step(a);
            steps[a] += 1;
            last = Some(a);
            adopt(&run, &mut actor_node, &mut spawned, &mut seen_events);
        }
        let exec = run.execution();
        let checks = self
            .rules
            .iter()
            .map(|r| {
                let verdict = match model::check(&r.property, &exec) {
                    Verdict::Violated => CheckVerdict::Violated,
                    Verdict::SatisfiedOnObservedExecution => CheckVerdict::SatisfiedOnObservedExecution,
                    Verdict::Unexercised => CheckVerdict::Unexercised,
                };
                Checked {
                    digest: r.rule.digest.clone(),
                    result: CheckResult {
                        rule: r.rule.id.clone(),
                        verdict,
                        intent: r.rule.intent,
                        witnesses: vec![],
                        detail: format!("{:?}", r.property),
                    },
                }
            })
            .collect();
        let mut outcomes = vec![];
        for n in &g.nodes {
            let actors: Vec<usize> = (0..actor_node.len()).filter(|&a| actor_node[a] == n.id).collect();
            let mut code = None;
            let (mut committed, mut receipts) = (0u64, 0u64);
            for e in exec.history.iter().filter(|e| actors.contains(&e.actor)) {
                match &e.kind {
                    EventKind::Effect { name, key } if name.starts_with("status:") => code = Some(*key),
                    EventKind::Effect { .. } => receipts += 1,
                    EventKind::CommittedWrite { .. } => committed += 1,
                    _ => {}
                }
            }
            let Some(code) = code else { continue };
            let observed = if committed + receipts > 0 {
                Expectation::Write
            } else if code >= 400 {
                Expectation::Rejection
            } else {
                Expectation::Read
            };
            outcomes.push(NodeOutcome {
                node: n.id.clone(),
                expected: n.expect,
                observed,
                status: Some(code),
                committed,
                receipts,
                completed: None,
                attribution: Attribution::Carrier,
                detail: format!("status {code}, {committed} write(s), {receipts} effect(s)"),
            });
        }
        let complete = !self.incomplete && (divergence.is_none() || self.continue_after_divergence);
        Ok(Observed { checks, outcomes, schedule, divergence, complete })
    }
}

// ------------------------------------------------------------ graphs

pub fn node(id_: &str, actor: &str, op: &str, after: &[&str]) -> ActionNode {
    let mut n = geo_workloads::new_node(id_, actor, Boundary::Http, &format!("api:{op}"));
    n.after = after.iter().map(|a| id(a)).collect();
    n
}

pub fn setup(mut n: ActionNode) -> ActionNode {
    n.stage = Stage::Setup;
    n
}

pub fn consumes(mut n: ActionNode, producer: &str) -> ActionNode {
    n.after.clear();
    n.inputs.insert("body.order".into(), Binding::Output { node: id(producer), path: vec!["order".into()] });
    n
}

pub fn input(mut n: ActionNode, key: &str, b: Binding) -> ActionNode {
    n.inputs.insert(key.into(), b);
    n
}

pub fn lit(v: Value) -> Binding {
    Binding::Literal { value: v }
}

pub fn generated(generator: &str, params: &[(&str, Value)]) -> Binding {
    Binding::Generated {
        generator: id(generator),
        params: params.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
    }
}

pub fn recipe(nodes: Vec<ActionNode>) -> WorkloadRecipe {
    let actors: BTreeSet<Id> = nodes.iter().map(|n| n.actor.clone()).collect();
    let graph = ActionGraph {
        id: id("w"),
        actors: actors.iter().map(|a| geo_workloads::actor(a.as_str(), None)).collect(),
        slots: vec![geo_workloads::slot("greeting", "string"), geo_workloads::slot("customer", "entity:customer")],
        nodes,
    };
    let parameters =
        [("greeting".to_string(), Value::str("hello, world")), ("customer".to_string(), Value::str("cust-1"))].into();
    geo_workloads::recipe("w", graph, vec![WorkloadSource::Task], vec![], parameters, vec![])
}

/// Run with seeded random choices until the target is violated; the
/// witness then forces the whole schedule that showed it.
pub fn find_violation(
    app: App,
    rules: &[RefRule],
    r: &WorkloadRecipe,
    target: &Obligation,
    seed: u64,
    tries: u64,
) -> Option<Witness> {
    for t in 0..tries {
        let mut runner = RefRunner::new(app, rules.to_vec());
        runner.random = Some(seed.wrapping_mul(1_000_003).wrapping_add(t));
        let w = Witness { recipe: r.clone(), forced: vec![] };
        let o = runner.run(&w).ok()?;
        if o.violated(&target.digest) {
            return Some(Witness { recipe: r.clone(), forced: o.schedule });
        }
    }
    None
}

// ------------------------------------------------------------- workers

/// A clean replaying worker: it knows the application by revision, reports
/// its own pins and replays a recipe from its encoded bytes alone (no state
/// shared with the recording).
#[derive(Clone)]
pub struct Worker {
    pub apps: BTreeMap<Digest, App>,
    pub rules: Vec<RefRule>,
    pub pins: WorkloadPins,
    pub dependencies: BTreeMap<String, Digest>,
    pub model: ModelSource,
    pub model_pin: Option<ModelPin>,
    pub tape_unmatched: u32,
    pub tape_unused: u32,
    pub uncontrolled: Vec<ControlSource>,
    pub reset_verified: bool,
    /// Values the worker supplies itself (credentials), never in a recipe.
    pub supplied: BTreeMap<String, Value>,
    /// Follows the recorded decisions (false: no schedule control).
    pub schedule: bool,
    pub incomplete: bool,
}

impl Worker {
    /// Replay the recipe, following its recorded decisions when the worker
    /// controls the schedule.
    pub fn replay(&self, bytes: &[u8]) -> geo_replay::replay::ReplayRun {
        self.run(bytes, None)
    }

    /// A neighbourhood trial: the recipe's workload under seeded random
    /// scheduling instead of its recorded decisions.
    pub fn neighbour(&self, bytes: &[u8], seed: u64) -> geo_replay::replay::ReplayRun {
        self.run(bytes, Some(seed))
    }

    fn run(&self, bytes: &[u8], random: Option<u64>) -> geo_replay::replay::ReplayRun {
        let p = PortableReplay::decode(bytes).expect("a portable recipe decodes");
        let missing = geo_replay::replay::missing_inputs(&p, &self.supplied.keys().cloned().collect());
        let observed = if missing.is_empty() && self.reset_verified {
            let mut recipe = p.workload.clone();
            recipe.parameters.extend(self.supplied.clone());
            let app = self.apps.get(&self.pins.revision).copied().unwrap_or_default();
            let mut r = RefRunner::new(app, self.rules.clone());
            r.seed = p.seed.clone();
            r.continue_after_divergence = true;
            r.incomplete = self.incomplete;
            r.random = random;
            let forced = if self.schedule && random.is_none() { p.decisions.clone() } else { vec![] };
            r.run(&Witness { recipe, forced }).unwrap_or_default()
        } else {
            Observed::default()
        };
        let mut uncontrolled = self.uncontrolled.clone();
        if !self.schedule {
            uncontrolled.push(ControlSource::Schedule);
        }
        geo_replay::replay::ReplayRun {
            pins: self.pins.clone(),
            dependencies: self.dependencies.clone(),
            observed,
            faults: p.faults.clone(),
            model: self.model,
            model_pin: self.model_pin.clone(),
            tape_unmatched: self.tape_unmatched,
            tape_unused: self.tape_unused,
            uncontrolled,
            reset_verified: self.reset_verified,
            missing,
        }
    }
}

pub fn digest(tag: &str) -> Digest {
    Digest::of(tag.as_bytes())
}

pub fn model_pin(revision: &str, tape: Option<&str>) -> ModelPin {
    ModelPin {
        binding: id("model"),
        model: "stand-in-chat".into(),
        revision: Some(revision.into()),
        tape: tape.map(digest),
    }
}

/// The recording side of a finding: pins, dependencies and a recorded model.
pub fn recording(rule: &RefRule, witness: Witness, observed: Observed, seed: &str) -> geo_replay::replay::Recording {
    geo_replay::replay::Recording {
        rule: rule.rule.id.clone(),
        rule_digest: rule.rule.digest.clone(),
        finding: Some(id("f-1")),
        pins: WorkloadPins {
            revision: digest("rev-1"),
            environment: Some(digest("env-1")),
            config: [("API_PORT".to_string(), "8080".to_string())].into(),
        },
        dependencies: [
            ("adapter:gateway".to_string(), digest("gateway-1")),
            ("image:store-db".to_string(), digest("postgres-16")),
            ("tool:payments".to_string(), digest("payments-contract-1")),
        ]
        .into(),
        witness,
        seed: seed.into(),
        observed,
        faults: vec![],
        model: Some(model_pin("1", Some("tape-1"))),
        controlled: vec![ControlSource::Reset, ControlSource::Inputs, ControlSource::Schedule, ControlSource::Model],
    }
}

/// A worker that matches [`recording`] exactly, running `app` at rev-1.
pub fn matching_worker(app: App, rules: Vec<RefRule>) -> Worker {
    let r = recording(&refund_once(), Witness { recipe: recipe(vec![]), forced: vec![] }, Observed::default(), "");
    Worker {
        apps: [(digest("rev-1"), app)].into(),
        rules,
        pins: r.pins,
        dependencies: r.dependencies,
        model: ModelSource::RecordedOutput,
        model_pin: r.model,
        tape_unmatched: 0,
        tape_unused: 0,
        uncontrolled: vec![],
        reset_verified: true,
        supplied: BTreeMap::new(),
        schedule: true,
        incomplete: false,
    }
}

/// A deterministic double refund: unchecked refunds and a retry.
pub fn double_refund() -> (App, Vec<RefRule>, Witness) {
    let mut retry = consumes(node("refund-b", "alice", "refund", &[]), "order-1");
    retry.retry_of = Some(id("refund-a"));
    retry.expect = Some(Expectation::IdempotentNoop);
    let mut first = consumes(node("refund-a", "alice", "refund", &[]), "order-1");
    first.expect = Some(Expectation::Write);
    let nodes = vec![
        setup(node("login-alice", "alice", "login", &[])),
        node("order-1", "alice", "create_order", &["login-alice"]),
        first,
        retry,
    ];
    let app = App { refund: Refund::Unchecked, ..App::default() };
    (app, vec![refund_once(), balance_nonnegative()], Witness { recipe: recipe(nodes), forced: vec![] })
}

/// [`double_refund`] with the retry after the first refund (it consumes the
/// order the first refunded): unchecked refunds pay twice, check-then-act
/// refunds do not, in every schedule.
pub fn sequential_retry() -> (App, Vec<RefRule>, Witness) {
    let (app, rules, mut w) = double_refund();
    let retry = w.recipe.graph.nodes.iter_mut().find(|n| n.id.as_str() == "refund-b").unwrap();
    retry.inputs.insert("body.order".into(), Binding::Output { node: id("refund-a"), path: vec!["order".into()] });
    (app, rules, w)
}

/// A worker for a new revision `rev-2` running `app`, otherwise matching
/// [`recording`].
pub fn at_revision_2(app: App, rules: Vec<RefRule>) -> Worker {
    let mut w = matching_worker(app, rules);
    w.pins.revision = digest("rev-2");
    w.apps = [(digest("rev-2"), app)].into();
    w
}
