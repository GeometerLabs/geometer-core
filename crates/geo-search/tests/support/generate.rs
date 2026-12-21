//! Random small finite models: 2–3 actors with reads, writes, transactions
//! (committed or aborted), effects, branches on read values that introduce
//! operations and spawned actors only on some interleavings (Q17), and
//! properties including an order-sensitive one (Q18).

use super::Widen;
use geo_reference::model::{Expr, Faults, Instr, Model, Property};
use geo_search::Monitor;
use geo_search::rng::SplitMix;
use std::collections::BTreeMap;

const VARS: [&str; 2] = ["x", "y"];
const LOCALS: [&str; 3] = ["l0", "l1", "l2"];
const EFFECTS: [&str; 3] = ["charge", "refund", "mail"];

pub struct Case {
    pub model: Model,
    pub properties: Vec<Property>,
    /// (first, then) of each order-sensitive property.
    pub ordered: Vec<(&'static str, &'static str)>,
    pub monitors: Vec<Monitor>,
    pub widen: Option<Widen>,
}

impl Case {
    pub fn has_spawn(&self) -> bool {
        self.model.actors.iter().any(|p| p.iter().any(|i| matches!(i, Instr::Spawn { .. })))
    }
    pub fn has_branch(&self) -> bool {
        fn any(p: &[Instr]) -> bool {
            p.iter().any(|i| match i {
                Instr::JumpIfNot { .. } => true,
                Instr::Spawn { program } => any(program),
                _ => false,
            })
        }
        self.model.actors.iter().any(|p| any(p))
    }
}

enum Item {
    Read(&'static str, &'static str),
    Write(&'static str, Expr),
    Effect(&'static str, Expr),
    Txn(Vec<Item>, bool),
    If(Expr, Vec<Item>),
    Spawn(Vec<Item>),
}

pub struct Gen {
    rng: SplitMix,
}

impl Gen {
    pub fn new(seed: u64) -> Self {
        Gen { rng: SplitMix::new(seed) }
    }
    fn below(&mut self, n: usize) -> usize {
        self.rng.below(n)
    }
    fn chance(&mut self, pct: usize) -> bool {
        self.below(100) < pct
    }
    fn pick<T: Copy>(&mut self, xs: &[T]) -> T {
        xs[self.below(xs.len())]
    }

    fn value(&mut self, read: &[&'static str]) -> Expr {
        if !read.is_empty() && self.chance(50) {
            let l = self.pick(read);
            if self.chance(50) {
                Expr::Add(Box::new(Expr::l(l)), Box::new(Expr::c(1)))
            } else {
                Expr::Sub(Box::new(Expr::l(l)), Box::new(Expr::c(1)))
            }
        } else {
            Expr::c(self.below(3) as i64)
        }
    }

    fn simple(&mut self, read: &mut Vec<&'static str>, effects: &[&'static str]) -> Item {
        match self.below(3) {
            0 => {
                let l = self.pick(&LOCALS);
                read.push(l);
                Item::Read(self.pick(&VARS), l)
            }
            1 => {
                let v = self.value(read);
                Item::Write(self.pick(&VARS), v)
            }
            _ => {
                let k = if !read.is_empty() && self.chance(40) {
                    Expr::l(self.pick(read))
                } else {
                    Expr::c(1 + self.below(2) as i64)
                };
                Item::Effect(self.pick(effects), k)
            }
        }
    }

    /// Items with about `points` scheduling points.
    fn items(&mut self, points: usize, depth: usize, effects: &[&'static str]) -> Vec<Item> {
        let mut out = vec![];
        let mut read: Vec<&'static str> = vec![];
        let mut left = points;
        while left > 0 {
            // (weight, kind) over the items applicable here.
            let mut options = vec![(40, 0)];
            if left >= 2 {
                options.push((12, 1));
            }
            if depth < 2 {
                options.push((10, 2));
                options.push((22, 3));
                if !read.is_empty() {
                    options.push((10, 4));
                }
            }
            let mut roll = self.below(options.iter().map(|o| o.0).sum());
            let kind = options.iter().find(|o| {
                if roll < o.0 {
                    return true;
                }
                roll -= o.0;
                false
            });
            match kind.map(|o| o.1).unwrap_or(0) {
                1 => {
                    let n = 1 + self.below(2.min(left - 1));
                    let mut body = vec![];
                    for _ in 0..n {
                        if self.chance(50) {
                            let l = self.pick(&LOCALS);
                            read.push(l);
                            body.push(Item::Read(self.pick(&VARS), l));
                        } else {
                            let v = self.value(&read);
                            body.push(Item::Write(self.pick(&VARS), v));
                        }
                    }
                    out.push(Item::Txn(body, self.chance(75)));
                    left = left.saturating_sub(n + 1);
                }
                2 => {
                    let n = 1 + self.below(2);
                    out.push(Item::Spawn(self.items(n, depth + 1, effects)));
                    left = left.saturating_sub(n);
                }
                k @ (3 | 4) => {
                    // A branch on a read value: its body (operations, spawned
                    // actors) exists only on interleavings that read that value.
                    let l = if k == 3 {
                        let l = self.pick(&LOCALS);
                        read.push(l);
                        out.push(Item::Read(self.pick(&VARS), l));
                        l
                    } else {
                        self.pick(&read)
                    };
                    let c = Expr::c(self.below(3) as i64);
                    let cond = if self.chance(50) {
                        Expr::Eq(Box::new(Expr::l(l)), Box::new(c))
                    } else {
                        Expr::Gt(Box::new(Expr::l(l)), Box::new(c))
                    };
                    let n = 1 + self.below(2);
                    let body = self.items(n, depth + 1, effects);
                    out.push(Item::If(cond, body));
                    left = left.saturating_sub(n + (k == 3) as usize);
                }
                _ => {
                    out.push(self.simple(&mut read, effects));
                    left -= 1;
                }
            }
        }
        out
    }

    pub fn case(&mut self) -> Case {
        let effects: Vec<&'static str> = EFFECTS[..2 + self.below(2)].to_vec();
        let actors = 2 + self.below(2);
        let per = if actors == 2 { 2 + self.below(3) } else { 1 + self.below(3) };
        let mut lists: Vec<Vec<Item>> = (0..actors)
            .map(|_| {
                let n = 1 + self.below(per);
                self.items(n, 0, &effects)
            })
            .collect();
        let mut initial = BTreeMap::new();
        for v in VARS {
            initial.insert(v, self.below(2) as i64);
        }
        // A contended flag: one actor sets x = 1, another branches on seeing
        // it, so the branch body exists only on some interleavings.
        if self.chance(40) {
            let (i, j) = (self.below(actors), self.below(actors - 1));
            let j = if j >= i { j + 1 } else { j };
            initial.insert("x", 0);
            let n = 1 + self.below(2);
            let body = self.items(n, 1, &effects);
            let cond = Expr::Eq(Box::new(Expr::l("l0")), Box::new(Expr::c(1)));
            lists[j].insert(0, Item::If(cond, body));
            lists[j].insert(0, Item::Read("x", "l0"));
            lists[i].insert(0, Item::Write("x", Expr::c(1)));
        }
        let programs: Vec<Vec<Instr>> = lists
            .iter()
            .map(|items| {
                let mut prog = vec![];
                compile(items, &mut prog);
                prog
            })
            .collect();
        let mut properties = vec![];
        for v in VARS {
            if self.chance(60) {
                properties.push(Property::AlwaysInRange { var: v, min: 0, max: 1 + self.below(2) as i64 });
            }
            if self.chance(60) {
                properties.push(Property::FinalNot { var: v, bad: self.below(4) as i64 });
            }
        }
        for e in &effects {
            properties.push(Property::AtMostOnce { name: e });
        }
        let mut ordered = vec![];
        let mut monitors = vec![];
        if self.chance(70) {
            let first = effects[0];
            let then = effects[1];
            ordered.push((first, then));
            properties.push(Property::Precedes { first, then });
            monitors.push(Monitor {
                id: format!("precedes:{first}>{then}"),
                namespaces: vec![format!("effect:{first}"), format!("effect:{then}")],
                ops: vec![],
                order_sensitive: true,
            });
        }
        let widen = self.chance(60).then(|| Widen { seed: self.rng.next_u64(), percent: 10 + self.below(60) as u64 });
        Case { model: Model { initial, actors: programs }, properties, ordered, monitors, widen }
    }
}

fn compile(items: &[Item], out: &mut Vec<Instr>) {
    for it in items {
        match it {
            Item::Read(var, into) => out.push(Instr::Read { var, into }),
            Item::Write(var, value) => out.push(Instr::Write { var, value: value.clone() }),
            Item::Effect(name, key) => out.push(Instr::Effect { name, key: key.clone() }),
            Item::Txn(body, commit) => {
                out.push(Instr::Begin);
                compile(body, out);
                out.push(if *commit { Instr::Commit } else { Instr::Abort });
            }
            Item::If(cond, body) => {
                let at = out.len();
                out.push(Instr::JumpIfNot { cond: cond.clone(), target: 0 });
                compile(body, out);
                let end = out.len();
                out[at] = Instr::JumpIfNot { cond: cond.clone(), target: end };
            }
            Item::Spawn(body) => {
                let mut p = vec![];
                compile(body, &mut p);
                out.push(Instr::Spawn { program: p });
            }
        }
    }
}

// ------------------------------------------------------------------ R7

/// A generated model with fault, timer, queue, lease and choice roles.
pub struct FaultCase {
    pub model: Model,
    pub faults: Faults,
    pub properties: Vec<Property>,
    /// Namespace sets of order-sensitive properties (the oracle's view).
    pub watched: Vec<Vec<String>>,
    pub monitors: Vec<Monitor>,
    pub widen: Option<Widen>,
    pub roles: Vec<&'static str>,
}

fn eq(a: Expr, b: Expr) -> Expr {
    Expr::Eq(Box::new(a), Box::new(b))
}

fn jump_unless(cond: Expr, target: usize) -> Instr {
    Instr::JumpIfNot { cond, target }
}

struct Draft {
    initial: BTreeMap<&'static str, i64>,
    properties: Vec<Property>,
    watched: Vec<Vec<String>>,
    effects: Vec<&'static str>,
}

impl Draft {
    fn effect(&mut self, name: &'static str) {
        if !self.effects.contains(&name) {
            self.effects.push(name);
        }
    }
    fn watch(&mut self, namespaces: Vec<String>, p: Property) {
        self.properties.push(p);
        self.watched.push(namespaces);
    }
}

impl Gen {
    fn role(&mut self, role: &'static str, token: i64, d: &mut Draft) -> Vec<Instr> {
        match role {
            // call a tool (one or two parts), optionally idempotent and retried once on timeout
            "caller" => {
                let tool = self.pick(&["refund", "charge"]);
                d.effect(tool);
                let keys: Vec<Expr> = if self.chance(40) {
                    vec![Expr::c(1), Expr::c(2)]
                } else {
                    vec![Expr::c(1 + self.below(2) as i64)]
                };
                let call = Instr::Call { tool, keys, idem: self.chance(50), fence: None, into: "r" };
                let mut p = vec![call.clone()];
                if self.chance(60) {
                    p.push(jump_unless(eq(Expr::l("r"), Expr::c(0)), 3));
                    p.push(call);
                }
                if self.chance(30) {
                    p.push(Instr::Write { var: "x", value: Expr::c(1) });
                }
                p
            }
            // look the intent up before calling, then record completion
            "reconciler" => {
                d.effect("refund");
                vec![
                    Instr::Lookup { tool: "refund", key: Expr::c(1), into: "seen" },
                    jump_unless(eq(Expr::l("seen"), Expr::c(0)), 3),
                    Instr::Call { tool: "refund", keys: vec![Expr::c(1)], idem: false, fence: None, into: "r" },
                    Instr::Write { var: "done", value: Expr::c(1) },
                ]
            }
            "producer" => vec![Instr::Send { queue: "orders", value: Expr::c(1 + self.below(2) as i64) }],
            // loop { m = recv; ship(m); ack }
            "consumer" => {
                d.effect("ship");
                let ship = if self.chance(50) {
                    Instr::Call { tool: "ship", keys: vec![Expr::l("m")], idem: true, fence: None, into: "r" }
                } else {
                    Instr::Effect { name: "ship", key: Expr::l("m") }
                };
                vec![
                    Instr::Recv { queue: "orders", into: "m" },
                    ship,
                    Instr::Ack { queue: "orders" },
                    jump_unless(Expr::c(0), 0),
                ]
            }
            // acquire the lease, arm its expiry, work under the token (fenced or not)
            "leaser" => {
                d.effect("work");
                d.initial.insert("lease", 0);
                let fenced = self.chance(50);
                if !d.properties.iter().any(|p| matches!(p, Property::HeldBy { .. })) {
                    d.watch(
                        vec!["effect:work".into(), "state".into()],
                        Property::HeldBy { effect: "work", var: "lease" },
                    );
                }
                vec![
                    Instr::Cas { var: "lease", expect: Expr::c(0), new: Expr::c(token), into: "got" },
                    jump_unless(eq(Expr::l("got"), Expr::c(1)), 4),
                    Instr::Arm { timer: "lease", after: 10, var: "lease", value: 0 },
                    Instr::Call {
                        tool: "work",
                        keys: vec![Expr::c(token)],
                        idem: false,
                        fence: fenced.then(|| ("lease", Expr::c(token))),
                        into: "r",
                    },
                ]
            }
            // an approval that expires, checked by the agent or fenced at the provider
            "approver" => {
                d.effect("payout");
                d.initial.insert("approval", 1);
                d.watch(
                    vec!["effect:payout".into(), "state".into()],
                    Property::EffectRequires { effect: "payout", var: "approval", value: 1 },
                );
                let fenced = self.chance(50);
                vec![
                    Instr::Arm { timer: "approval", after: 5, var: "approval", value: 0 },
                    Instr::Read { var: "approval", into: "ok" },
                    jump_unless(eq(Expr::l("ok"), Expr::c(1)), 4),
                    Instr::Call {
                        tool: "payout",
                        keys: vec![Expr::c(1)],
                        idem: false,
                        fence: fenced.then(|| ("approval", Expr::c(1))),
                        into: "r",
                    },
                ]
            }
            // cancel a timer that may already have expired; act late if it did
            "canceller" => {
                d.effect("late");
                d.initial.insert("expired", 0);
                vec![
                    Instr::Arm { timer: "reminder", after: 3, var: "expired", value: 1 },
                    Instr::Cancel { timer: "reminder", into: "c" },
                    jump_unless(eq(Expr::l("c"), Expr::c(0)), 4),
                    Instr::Effect { name: "late", key: Expr::c(1) },
                ]
            }
            // a recorded model response decides whether an outsider is emailed
            "chooser" => {
                d.effect("email");
                let options = if self.chance(15) { vec![] } else { vec![0, 1] };
                vec![
                    Instr::Choose { slot: "model", options, into: "v" },
                    jump_unless(eq(Expr::l("v"), Expr::c(1)), 3),
                    Instr::Effect { name: "email", key: Expr::c(666) },
                ]
            }
            _ => {
                let mut read = vec![];
                let n = 1 + self.below(2);
                let effects = ["charge", "refund"];
                let items: Vec<Item> = (0..n).map(|_| self.simple(&mut read, &effects)).collect();
                for it in &items {
                    if let Item::Effect(name, _) = it {
                        d.effect(name);
                    }
                }
                let mut p = vec![];
                compile(&items, &mut p);
                p
            }
        }
    }

    pub fn fault_case(&mut self) -> FaultCase {
        const PAIRS: [(&str, &str); 10] = [
            ("caller", "plain"),
            ("caller", "caller"),
            ("reconciler", "caller"),
            ("producer", "consumer"),
            ("leaser", "leaser"),
            ("approver", "plain"),
            ("canceller", "caller"),
            ("chooser", "caller"),
            ("consumer", "producer"),
            ("chooser", "leaser"),
        ];
        let (r0, r1) = self.pick(&PAIRS);
        let mut roles = vec![r0, r1];
        if self.chance(15) {
            roles.push(self.pick(&["plain", "chooser"]));
        }
        let mut d = Draft { initial: BTreeMap::new(), properties: vec![], watched: vec![], effects: vec![] };
        for v in VARS {
            d.initial.insert(v, self.below(2) as i64);
        }
        let actors: Vec<Vec<Instr>> =
            roles.iter().enumerate().map(|(i, r)| self.role(r, 1 + i as i64, &mut d)).collect();
        let none = Faults { per_actor: 1, ..Faults::none() };
        let mut faults = none.clone();
        while faults == none {
            faults.lost_request = self.chance(35);
            faults.lost_reply = self.chance(45);
            faults.partial = self.chance(35);
            faults.duplicate = self.chance(25);
            faults.ack_loss = self.chance(50);
            faults.crash = self.chance(35);
        }
        if self.chance(30) {
            faults.total = Some(1);
        }
        for e in d.effects.clone() {
            d.properties.push(Property::AtMostOnce { name: e });
        }
        if d.effects.len() >= 2 && self.chance(40) {
            let (a, b) = (d.effects[0], d.effects[1]);
            d.watch(vec![format!("effect:{a}"), format!("effect:{b}")], Property::Precedes { first: a, then: b });
            d.properties.push(Property::Exclusive { a, b });
        }
        for v in VARS {
            if self.chance(40) {
                d.properties.push(Property::FinalNot { var: v, bad: self.below(3) as i64 });
            }
        }
        let monitors = d
            .watched
            .iter()
            .enumerate()
            .map(|(i, ns)| Monitor { id: format!("m{i}"), namespaces: ns.clone(), ops: vec![], order_sensitive: true })
            .collect();
        let widen = self.chance(40).then(|| Widen { seed: self.rng.next_u64(), percent: 10 + self.below(50) as u64 });
        FaultCase {
            model: Model { initial: d.initial, actors },
            faults,
            properties: d.properties,
            watched: d.watched,
            monitors,
            widen,
            roles,
        }
    }
}
