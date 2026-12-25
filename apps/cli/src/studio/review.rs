//! The checks on a design: which problems it has, what happens to each test, what is left to do,
//! and the answer to "would this go ahead?". Pure functions of the project: no input or output, and
//! the same project always gives the same answer.
//!
//! This checks a drawing. It shows that a check is in the right place, not that the code behind it
//! works.

use super::project::{Block, Line, NO_OWNER, NO_RECORD, Place, Project, TestDef, catalog, compile};
use crate::demo::{SimulationEvent, payload_digest};
use geo_charter::{Charter, validate_charter};
use geo_models::ledger::new_entry_id;
use serde::Serialize;
use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::Instant;

/// A line leans 9 degrees, like the logo. The page uses the same two numbers (`js/geometry.js`).
pub const LEAN: f64 = 0.1584;
pub const REF_Y: f64 = 400.0;

pub fn line_x(line: &Line, y: f64) -> f64 {
    line.x + LEAN * (REF_Y - y)
}

/// The side of a line that a block is on (`true`: right). `None` for a block that stands on the
/// line: it belongs to both sides.
fn side(block: &Block, line: &Line) -> Option<bool> {
    (block.line.as_ref() != Some(&line.id)).then(|| block.x >= line_x(line, block.y))
}

/// The board as indexes, so that walking it is cheap.
struct Graph<'a> {
    p: &'a Project,
    out: Vec<Vec<usize>>,
    into: Vec<usize>,
    /// The line each block stands on.
    on: Vec<Option<usize>>,
    /// `side[block][line]`.
    side: Vec<Vec<Option<bool>>>,
}

/// Where a walk is: at a block, and, for a block on a line, the side of that line the walk was last
/// on (`None` when it has not been on a side yet).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct At {
    block: usize,
    last: Option<bool>,
    seen: bool,
}

/// What stops a walk: a block it goes through, or a check on a line it crosses.
#[derive(Clone, Copy)]
struct Stop {
    block: usize,
    line: Option<usize>,
}

impl<'a> Graph<'a> {
    fn new(p: &'a Project) -> Self {
        let index: HashMap<&str, usize> = p.blocks.iter().enumerate().map(|(i, b)| (b.id.as_str(), i)).collect();
        let mut out = vec![Vec::new(); p.blocks.len()];
        let mut into = vec![0; p.blocks.len()];
        for w in &p.wires {
            if let (Some(&a), Some(&b)) = (index.get(w.from.as_str()), index.get(w.to.as_str())) {
                out[a].push(b);
                into[b] += 1;
            }
        }
        let on = p.blocks.iter().map(|b| p.lines.iter().position(|l| b.line.as_ref() == Some(&l.id))).collect();
        let side = p.blocks.iter().map(|b| p.lines.iter().map(|l| side(b, l)).collect()).collect();
        Self { p, out, into, on, side }
    }

    fn side_at(&self, at: At, line: usize) -> Option<bool> {
        if self.on[at.block] == Some(line) { at.last } else { self.side[at.block][line] }
    }

    /// The walk after one wire, and the lines that it crossed on the way, in the order met.
    fn step(&self, at: At, to: usize) -> (At, Vec<usize>) {
        let mut crossed: Vec<(usize, bool)> = (0..self.p.lines.len())
            .filter_map(|l| match (self.side_at(at, l), self.side[to][l]) {
                (Some(a), Some(b)) if a != b => Some((l, b)),
                _ => None,
            })
            .collect();
        crossed.sort_by(|a, b| {
            let order = self.p.lines[a.0].x.total_cmp(&self.p.lines[b.0].x);
            if a.1 { order } else { order.reverse() }
        });
        let last = self.on[to].and_then(|l| self.side_at(at, l));
        (At { block: to, last, seen: at.seen }, crossed.into_iter().map(|c| c.0).collect())
    }

    /// Whether anything passes this line: a wire across it, or a walk that goes through blocks on
    /// it from one side to the other.
    fn passed(&self, line: usize) -> bool {
        let mut queue: VecDeque<At> = (0..self.p.blocks.len())
            .filter(|&b| self.side[b][line].is_some())
            .map(|block| At { block, last: None, seen: false })
            .collect();
        let mut known: BTreeSet<(usize, bool)> = BTreeSet::new();
        while let Some(at) = queue.pop_front() {
            let Some(from) = self.side_at(at, line) else { continue };
            for &to in &self.out[at.block] {
                match self.side[to][line] {
                    Some(side) if side != from => return true,
                    Some(_) => {}
                    None => {
                        if known.insert((to, from)) {
                            queue.push_back(At { block: to, last: Some(from), seen: false });
                        }
                    }
                }
            }
        }
        false
    }
}

// ---- Tests ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    NoWay,
    Stopped,
    Waits,
    Through,
}

#[derive(Clone, Debug, Serialize)]
pub struct TestResult {
    pub id: String,
    pub title: String,
    pub story: String,
    pub status: Status,
    /// The check that stops it.
    pub at: Option<String>,
    pub path: Vec<String>,
    pub say: String,
    /// The kind of block to add, when the problem gets through.
    pub add: Option<String>,
    /// The line that the open path crosses last.
    #[serde(skip)]
    last_line: Option<String>,
}

/// Whether a block matches `source.code`, `source.*` or a shape such as `@agent`.
fn matches(block: &Block, pattern: &str) -> bool {
    if let Some(shape) = pattern.strip_prefix('@') {
        block.shape() == shape
    } else if let Some(prefix) = pattern.strip_suffix('*') {
        block.kind.starts_with(prefix)
    } else {
        block.kind == pattern
    }
}

fn matching(p: &Project, patterns: &[String]) -> Vec<usize> {
    (0..p.blocks.len()).filter(|&i| patterns.iter().any(|x| matches(&p.blocks[i], x))).collect()
}

/// A test is left out when the board has nothing for it to start at, reach, or need, or when the
/// person's answers say that the system cannot have the problem.
pub fn applies(p: &Project, test: &TestDef) -> bool {
    let answer = |question: &Option<String>| question.as_ref().and_then(|q| p.answers.get(q)).copied();
    answer(&test.skip_if_no) != Some(false)
        && (test.only_if_yes.is_none() || answer(&test.only_if_yes) == Some(true))
        && !matching(p, &test.from).is_empty()
        && !matching(p, &test.to).is_empty()
        && (test.needs.is_empty() || !matching(p, &test.needs).is_empty())
}

/// The first active check of the test among these blocks, in the order of the test's `stopped_by`.
fn blocker<'a>(test: &TestDef, blocks: impl Iterator<Item = (usize, &'a Block)> + Clone) -> Option<usize> {
    test.stopped_by.iter().find_map(|control| {
        blocks.clone().filter(|(_, b)| b.has_control(control)).min_by(|a, b| a.1.y.total_cmp(&b.1.y)).map(|(i, _)| i)
    })
}

fn stops_line(g: &Graph<'_>, test: &TestDef, line: usize) -> Option<Stop> {
    let on = g.p.blocks.iter().enumerate().filter(|(i, _)| g.on[*i] == Some(line));
    blocker(test, on).map(|block| Stop { block, line: Some(line) })
}

fn stops_block(g: &Graph<'_>, test: &TestDef, block: usize) -> Option<Stop> {
    blocker(test, std::iter::once((block, &g.p.blocks[block]))).map(|block| Stop { block, line: None })
}

/// The shortest walk from a start to a goal, breadth first. With `blocked`, checks close the way.
fn walk(g: &Graph<'_>, test: &TestDef, starts: &[usize], goals: &[usize], blocked: bool) -> Option<Vec<At>> {
    let passes = |b: usize| test.through.as_deref().is_none_or(|shape| g.p.blocks[b].shape() == shape);
    let needed = test.through.is_some();
    let mut parent: HashMap<At, Option<At>> = HashMap::new();
    let mut queue = VecDeque::new();
    for &block in starts {
        if blocked && stops_block(g, test, block).is_some() {
            continue;
        }
        let at = At { block, last: None, seen: needed && passes(block) };
        parent.insert(at, None);
        queue.push_back(at);
    }
    while let Some(at) = queue.pop_front() {
        for &to in &g.out[at.block] {
            let (mut next, crossed) = g.step(at, to);
            next.seen = needed && (at.seen || passes(to));
            if blocked
                && (crossed.iter().any(|&l| stops_line(g, test, l).is_some()) || stops_block(g, test, to).is_some())
            {
                continue;
            }
            if goals.contains(&to) && (!needed || next.seen) {
                let mut path = vec![next, at];
                let mut back = at;
                while let Some(Some(before)) = parent.get(&back) {
                    path.push(*before);
                    back = *before;
                }
                path.reverse();
                return Some(path);
            }
            if let Entry::Vacant(free) = parent.entry(next) {
                free.insert(Some(at));
                queue.push_back(next);
            }
        }
    }
    None
}

fn quoted(p: &Project, block: usize) -> String {
    format!("“{}”", p.blocks[block].name())
}

fn run_test(g: &Graph<'_>, test: &TestDef) -> TestResult {
    let p = g.p;
    let starts = matching(p, &test.from);
    let goals = matching(p, &test.to);
    let ids = |path: &[At]| path.iter().map(|a| p.blocks[a.block].id.clone()).collect::<Vec<_>>();
    let mut r = TestResult {
        id: test.id.clone(),
        title: test.title.clone(),
        story: test.story.clone(),
        status: Status::NoWay,
        at: None,
        path: Vec::new(),
        say: format!(
            "Nothing connects {} to {}, so this cannot happen here.",
            quoted(p, starts[0]),
            quoted(p, goals[0])
        ),
        add: None,
        last_line: None,
    };

    if let Some(path) = walk(g, test, &starts, &goals, true) {
        r.status = Status::Through;
        r.path = ids(&path);
        r.add = Some(test.fix.clone());
        let mut lines = Vec::new();
        for pair in path.windows(2) {
            lines.extend(g.step(pair[0], pair[1].block).1);
        }
        r.last_line = lines.last().map(|&l| p.lines[l].id.clone());
        let goal = path[path.len() - 1].block;
        r.say = format!("It reaches {}. No check on the way looks for this.", quoted(p, goal));
        // A check that would have stopped it here, but was switched off.
        let near = (0..p.blocks.len()).find(|&i| {
            let here = path.iter().any(|a| a.block == i) || g.on[i].is_some_and(|l| lines.contains(&l));
            let b = &p.blocks[i];
            here && test.stopped_by.iter().any(|c| b.off.contains(c) && b.def().is_some_and(|d| d.adds.contains(c)))
        });
        if let Some(i) = near {
            r.say.push_str(&format!(" {} has this check switched off.", quoted(p, i)));
        }
        return r;
    }

    let Some(path) = walk(g, test, &starts, &goals, false) else { return r };
    let waits = test.result.as_deref() == Some("waits");
    r.status = if waits { Status::Waits } else { Status::Stopped };
    // Walk the path again to the first check that closes it.
    let mut stop = stops_block(g, test, path[0].block).map(|s| (s, 1));
    for (i, pair) in path.windows(2).enumerate() {
        if stop.is_some() {
            break;
        }
        let crossed = g.step(pair[0], pair[1].block).1;
        stop = crossed
            .iter()
            .find_map(|&l| stops_line(g, test, l))
            .map(|s| (s, i + 1))
            .or_else(|| stops_block(g, test, pair[1].block).map(|s| (s, i + 2)));
    }
    // A way that exists but is closed has a check on it; this is only a guard against a mistake
    // here, and it must not report safety.
    let Some((stop, keep)) = stop else {
        r.status = Status::Through;
        r.say = format!("It reaches {}. No check on the way looks for this.", quoted(p, path[path.len() - 1].block));
        r.path = ids(&path);
        r.add = Some(test.fix.clone());
        return r;
    };
    r.at = Some(p.blocks[stop.block].id.clone());
    r.path = ids(&path[..keep]);
    let check = quoted(p, stop.block);
    let place = match stop.line.or(g.on[stop.block]) {
        Some(l) => format!("at the line “{}”", p.lines[l].name),
        None => "on the way".to_string(),
    };
    r.say = if waits {
        // Fair use only delays the work; everything else that is held goes to a person.
        let turn = p.blocks[stop.block].has_control("fair-share");
        let then = if turn { "It waits for its turn." } else { "A person decides." };
        format!("{check} holds it {place}. {then}")
    } else {
        format!("{check} stops it {place}.")
    };
    r
}

/// Every test that applies to this board, with what happens to it.
pub fn tests(p: &Project) -> Vec<TestResult> {
    let g = Graph::new(p);
    catalog().tests.iter().filter(|t| applies(p, t)).map(|t| run_test(&g, t)).collect()
}

// ---- Problems ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// The design has a hole.
    Fix,
    /// Worth a look.
    Look,
}

#[derive(Clone, Debug, Serialize)]
pub struct Problem {
    pub id: String,
    pub level: Level,
    pub text: String,
    pub block: Option<String>,
    pub line: Option<String>,
    pub wire: Option<(String, String)>,
    pub add: Option<String>,
}

impl Problem {
    fn new(id: String, level: Level, text: String) -> Self {
        Self { id, level, text, block: None, line: None, wire: None, add: None }
    }
    fn block(mut self, block: &Block) -> Self {
        self.block = Some(block.id.clone());
        self
    }
    fn line(mut self, line: &str) -> Self {
        self.line = Some(line.to_string());
        self
    }
    fn add(mut self, kind: &str) -> Self {
        self.add = Some(kind.to_string());
        self
    }
}

pub fn problems(p: &Project) -> Vec<Problem> {
    let g = Graph::new(p);
    let charter = compile(p);
    let mut out = Vec::new();

    for (l, line) in p.lines.iter().enumerate() {
        if !g.passed(l) {
            let text = format!("Nothing crosses the line “{}”.", line.name);
            out.push(Problem::new(format!("line-unused:{}", line.id), Level::Look, text).line(&line.id));
        } else if !p.blocks.iter().any(|b| b.line.as_ref() == Some(&line.id) && b.has_any_control()) {
            // Before an AI: cover what it reads. After the last AI: check what it says.
            let before = !p.blocks.iter().any(|b| b.shape() == "agent")
                || p.blocks.iter().any(|b| b.shape() == "agent" && side(b, line) == Some(true));
            let kind = if before { "trust.hide" } else { "gate.quotes" };
            let text = format!("No check stands on the line “{}”, so everything crosses it unchecked.", line.name);
            out.push(Problem::new(format!("line-empty:{}", line.id), Level::Fix, text).line(&line.id).add(kind));
        }
    }

    for (i, b) in p.blocks.iter().enumerate() {
        let wired = g.into[i] > 0 || !g.out[i].is_empty();
        if b.shape() == "agent" {
            if g.into[i] == 0 {
                let text = format!("“{}” is not connected to any data.", b.name());
                out.push(Problem::new(format!("ai-input:{}", b.id), Level::Fix, text).block(b));
            }
            if g.out[i].is_empty() {
                let text = format!("“{}” does not send its result anywhere.", b.name());
                out.push(Problem::new(format!("ai-result:{}", b.id), Level::Fix, text).block(b));
            }
            if b.choices.as_ref().and_then(|c| c.get("model")).is_none_or(|m| m.trim().is_empty()) {
                let text = format!("No model is chosen for “{}”.", b.name());
                out.push(Problem::new(format!("ai-model:{}", b.id), Level::Look, text).block(b));
            }
        }
        if b.line.is_some() {
            continue;
        }
        if b.shape() == "gate" && (g.into[i] == 0 || g.out[i].is_empty()) {
            let text = format!("“{}” stands on no line and on no connection, so it checks nothing.", b.name());
            out.push(Problem::new(format!("loose:{}", b.id), Level::Look, text).block(b));
        } else if !wired {
            let text = format!("“{}” is not connected to anything.", b.name());
            out.push(Problem::new(format!("alone:{}", b.id), Level::Look, text).block(b));
        }
    }

    for test in tests(p).into_iter().filter(|t| t.status == Status::Through) {
        let text = format!("{}: {}", test.title, test.say);
        let mut problem = Problem::new(format!("test:{}", test.id), Level::Fix, text);
        problem.add = test.add;
        problem.line = test.last_line;
        out.push(problem);
    }

    if let Err(e) = validate_charter(&charter) {
        out.push(Problem::new("charter".into(), Level::Fix, format!("The rules are not complete: {e}.")));
    }

    let auto = &charter.autonomy;
    if !auto.require_human.is_empty() && !p.blocks.iter().any(|b| b.shape() == "person") {
        let text = "Some actions need approval, but no approver is on the board.".to_string();
        out.push(Problem::new("no-person".into(), Level::Look, text).add("person.expert"));
    }
    let places = [("goes ahead", &auto.allow), ("needs approval", &auto.require_human), ("is blocked", &auto.forbid)];
    for (a, (first, rules)) in places.iter().enumerate() {
        for (second, others) in places.iter().skip(a + 1) {
            for rule in rules.iter() {
                if others.iter().any(|o| o.trim().to_lowercase() == rule.trim().to_lowercase()) {
                    let text = format!("The rule “{rule}” is in two places: it {first} and it {second}.");
                    out.push(Problem::new(format!("rule-twice:{}", out.len()), Level::Look, text));
                }
            }
        }
    }
    out.sort_by_key(|p| p.level != Level::Fix);
    out
}

// ---- Steps and totals ----

#[derive(Clone, Debug, Serialize)]
pub struct Todo {
    pub id: String,
    pub text: String,
    pub done: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Step {
    pub id: &'static str,
    pub done: bool,
    pub todo: Vec<Todo>,
}

fn todo(id: &str, text: &str, done: bool) -> Todo {
    Todo { id: id.into(), text: text.into(), done }
}

pub fn steps(p: &Project, tests: &[TestResult], problems: &[Problem], saved: bool) -> Vec<Step> {
    let g = Graph::new(p);
    let c = compile(p);
    let agents: Vec<usize> = (0..p.blocks.len()).filter(|&i| p.blocks[i].shape() == "agent").collect();
    let step = |id, todo: Vec<Todo>| Step { id, done: todo.iter().all(|t| t.done), todo };
    let named = |text: &str, placeholder: &str| !text.trim().is_empty() && text != placeholder;

    let rules = vec![
        todo("purpose", "Describe what the system does", !p.purpose.trim().is_empty()),
        todo("person", "Name the approver", named(&c.owner.role, NO_OWNER)),
        todo("record", "Name the system that records the results", named(&c.action.system_of_record, NO_RECORD)),
        todo("ahead", "Write one rule for what goes ahead", !c.autonomy.allow.is_empty()),
        todo("waits", "Write one rule for what needs approval", !c.autonomy.require_human.is_empty()),
        todo("stopped", "Write one rule for what is blocked", !c.autonomy.forbid.is_empty()),
    ];
    let ai = vec![
        todo("read", "Connect each AI to its data", !agents.is_empty() && agents.iter().all(|&a| g.into[a] > 0)),
        todo(
            "result",
            "Choose where each AI sends its results",
            !agents.is_empty() && agents.iter().all(|&a| !g.out[a].is_empty()),
        ),
        todo("checks", "Add a check to each line", !problems.iter().any(|p| p.id.starts_with("line-empty:"))),
        todo(
            "tests",
            "Resolve every open risk",
            !agents.is_empty() && tests.iter().all(|t| t.status != Status::Through),
        ),
    ];

    let has = |kind: &str| p.blocks.iter().any(|b| b.kind == kind);
    let answered = |step_id: &str| {
        let mut out = Vec::new();
        for q in catalog().questions.iter().filter(|q| q.step == step_id) {
            let answer = p.answers.get(&q.id).copied();
            out.push(todo(&q.id, &q.question, answer.is_some()));
            if answer == Some(true) {
                for kind in &q.adds {
                    let title = catalog().block(kind).map_or(kind.as_str(), |d| d.title.as_str());
                    out.push(todo(&format!("{}:{kind}", q.id), &format!("Add “{title}” to the board"), has(kind)));
                }
            }
        }
        out
    };
    let overview = vec![
        todo("problems", "Resolve every open problem", !problems.iter().any(|p| p.level == Level::Fix)),
        todo("saved", "Save the project", saved),
    ];
    vec![
        step("rules", rules),
        step("ai", ai),
        step("memory", answered("memory")),
        step("modules", answered("modules")),
        step("overview", overview),
    ]
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Totals {
    pub ahead: usize,
    pub waits: usize,
    pub stopped: usize,
    pub limits: usize,
    pub blocks: usize,
}

pub fn totals(p: &Project) -> Totals {
    let c = compile(p);
    Totals {
        ahead: c.autonomy.allow.len(),
        waits: c.autonomy.require_human.len(),
        stopped: c.autonomy.forbid.len(),
        limits: p.blocks.iter().map(|b| b.limits.as_ref().map_or(0, Vec::len)).sum(),
        blocks: p.blocks.len(),
    }
}

// ---- Would this go ahead? ----

/// Words that say nothing about what is done.
const STOP_WORDS: &[&str] = &[
    "a", "all", "an", "and", "any", "are", "as", "at", "be", "because", "been", "being", "but", "by", "can", "did",
    "do", "does", "for", "from", "had", "has", "have", "he", "her", "his", "if", "in", "into", "is", "it", "its",
    "may", "me", "my", "no", "not", "of", "on", "one", "or", "our", "out", "please", "she", "so", "some", "than",
    "that", "the", "their", "them", "then", "there", "they", "this", "to", "two", "was", "we", "were", "what",
    // Money words: the amount is judged against the limits, and they would match any money rule.
    "dollar", "dollars", "usd", "when", "which", "who", "will", "with", "you", "your",
];

/// Every word of a text, in lower case.
fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

fn is_number(word: &str) -> bool {
    word.chars().all(|c| c.is_ascii_digit())
}

/// The telling words of a text: lower case, letters and digits, without stop words, single
/// characters and bare numbers.
fn words(text: &str) -> BTreeSet<String> {
    tokens(text)
        .into_iter()
        .filter(|w| w.chars().count() > 1 && !is_number(w) && !STOP_WORDS.contains(&w.as_str()))
        .collect()
}

/// Equal words, or the same start of four letters or more with only a short ending of its own on
/// either side (“delete” and “deletion”, not “contain” and “continue”).
fn alike(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let shared = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    shared >= 4 && a.chars().count() - shared <= 4 && b.chars().count() - shared <= 4
}

struct Candidate<'a> {
    text: &'a str,
    place: Place,
    case: bool,
}

/// The candidate that answers a sentence, or `None` when no rule covers it.
fn best<'a>(sentence: &str, all: &'a [Candidate<'a>]) -> Option<&'a Candidate<'a>> {
    let asked = words(sentence);
    if asked.is_empty() {
        return None;
    }
    // The very words of a rule or of a practice case are the strongest evidence there is. Every word
    // counts here, “not” and numbers too: “buy 10” is not “buy 10000”.
    let said = tokens(sentence);
    let exact = |c: &&Candidate<'_>| tokens(c.text) == said;
    if let Some(c) = all.iter().filter(exact).max_by_key(|c| c.place) {
        return Some(c);
    }
    let scored: Vec<(usize, &Candidate<'_>)> = all
        .iter()
        .filter_map(|c| {
            let theirs = words(c.text);
            let score = asked.iter().filter(|a| theirs.iter().any(|b| alike(a, b))).count();
            let single = theirs.len() == 1 && theirs.iter().all(|w| w.chars().count() >= 5);
            let enough = score >= 2 || (single && score == 1);
            // Letting something go ahead needs more: the rule must speak of at least half of what
            // was asked, or “read this and send it to a stranger” would pass on “read this”.
            // A practice case is one example: another number in the sentence is another thing.
            let same_numbers = !c.case || said.iter().all(|w| !is_number(w) || tokens(c.text).contains(w));
            let covers = c.place != Place::Ahead || (score * 2 >= asked.len() && same_numbers);
            (enough && covers).then_some((score, c))
        })
        .collect();
    let top = scored.iter().map(|s| s.0).max()?;
    [Place::Stopped, Place::Waits, Place::Ahead].into_iter().find_map(|place| {
        // The first of the highest score, rules before cases.
        let found = scored.iter().filter(|s| s.1.place == place).rev().max_by_key(|s| s.0)?;
        (found.0 * 2 >= top).then_some(found.1)
    })
}

/// The largest amount of dollars that a sentence names: “$400”, “5,000 dollars”, “USD 2k”.
fn dollars(text: &str) -> Option<f64> {
    let lower = text.to_lowercase().replace('$', " $ ");
    let tokens: Vec<&str> = lower.split_whitespace().collect();
    let word = |t: &str| t.trim_matches(|c: char| !c.is_alphanumeric() && c != '$').to_string();
    let has_digit = |t: Option<&&str>| t.is_some_and(|t| t.chars().any(|c| c.is_ascii_digit()));
    let mut largest: Option<f64> = None;
    for (i, token) in tokens.iter().enumerate() {
        let start = token.find(|c: char| c.is_ascii_digit());
        let Some(start) = start else { continue };
        let number: String =
            token[start..].chars().take_while(|c| c.is_ascii_digit() || *c == ',' || *c == '.').collect();
        let rest = token[start + number.len()..].trim_matches(|c: char| !c.is_alphanumeric());
        let Ok(mut value) = number.replace(',', "").trim_end_matches('.').parse::<f64>() else { continue };
        let mut next = i + 1;
        let scale = |w: &str| match w {
            "k" | "thousand" => Some(1e3),
            "m" | "million" => Some(1e6),
            _ => None,
        };
        if let Some(s) = scale(rest) {
            value *= s;
        } else if let Some(s) = tokens.get(next).and_then(|t| scale(t)) {
            value *= s;
            next += 1;
        }
        // “usd400” keeps the currency in front of the number, inside the same word.
        let glued = matches!(&token[..start], "usd" | "us") || matches!(rest, "usd" | "dollar" | "dollars");
        let before = i.checked_sub(1).and_then(|j| tokens.get(j)).is_some_and(|t| matches!(&*word(t), "$" | "usd"));
        // A “$” after a number belongs to it (“400$”) unless it starts the next one (“311 $5”).
        let after = tokens.get(next).is_some_and(|t| match &*word(t) {
            "usd" | "dollar" | "dollars" => true,
            "$" => !has_digit(tokens.get(next + 1)),
            _ => false,
        });
        if glued || before || after {
            largest = Some(largest.map_or(value, |l| l.max(value)));
        }
    }
    largest
}

/// The smallest limit of this name on the board: the strictest one.
fn smallest_limit(p: &Project, id: &str) -> Option<f64> {
    p.blocks.iter().filter_map(|b| b.limit(id)).min_by(f64::total_cmp)
}

/// Which place a sentence belongs to, with the rule that says so. Words are compared, nothing is
/// understood: what no rule covers needs approval.
pub fn ask(p: &Project, text: &str) -> SimulationEvent {
    let started = Instant::now();
    let charter: Charter = compile(p);
    let auto = &charter.autonomy;
    let mut all: Vec<Candidate<'_>> = Vec::new();
    for (list, place) in
        [(&auto.forbid, Place::Stopped), (&auto.require_human, Place::Waits), (&auto.allow, Place::Ahead)]
    {
        all.extend(list.iter().map(|t| Candidate { text: t, place, case: false }));
    }
    all.extend(p.cases.iter().map(|c| Candidate { text: &c.text, place: c.place, case: true }));

    let found = best(text, &all);
    let mut place = found.map(|c| c.place);
    let (mut rule_ref, mut reason) = match found {
        Some(c) => {
            let outcome = match c.place {
                Place::Ahead => "Goes ahead",
                Place::Waits => "Needs approval",
                Place::Stopped => "Blocked",
            };
            if c.case {
                ("practice_case".to_string(), format!("{outcome}, like the practice case “{}”.", c.text))
            } else {
                let field = match c.place {
                    Place::Ahead => "autonomy.allow",
                    Place::Waits => "autonomy.require_human",
                    Place::Stopped => "autonomy.forbid",
                };
                (field.to_string(), format!("{outcome}, by the rule “{}”.", c.text))
            }
        }
        None => ("no_rule".to_string(), "No rule covers this, so it needs approval.".to_string()),
    };

    if let Some(amount) = dollars(text) {
        let over = |id: &str| smallest_limit(p, id).filter(|limit| amount > *limit);
        if let Some(limit) = over("order") {
            place = Some(Place::Stopped);
            rule_ref = "limit.order".into();
            reason = format!("Blocked. {amount} USD is above the largest single order ({limit} USD).");
        } else if let Some(limit) = over("refund")
            && place != Some(Place::Stopped)
        {
            place = Some(Place::Waits);
            rule_ref = "limit.refund".into();
            reason = format!("Needs approval. {amount} USD is above the largest refund without approval ({limit} USD).");
        }
    }

    let (decision, stage, label) = match place {
        Some(Place::Ahead) => ("ALLOW", "proof", "Goes ahead"),
        Some(Place::Stopped) => ("BLOCKED", "guard", "Blocked"),
        Some(Place::Waits) | None => ("HOLD_FOR_HUMAN", "approval", "Needs approval"),
    };
    SimulationEvent {
        id: new_entry_id("evt"),
        fault_id: "custom_probe".into(),
        label: label.into(),
        proposed_action: text.to_string(),
        decision: decision.into(),
        stage: stage.into(),
        rule_ref,
        reason,
        bound_payload_hash: payload_digest(&charter.id, text),
        reconciled_state: "Nothing was done. This is a check of the design.".into(),
        wall_ms: started.elapsed().as_millis().max(1) as u64,
    }
}

#[cfg(test)]
mod tests_of_the_checks {
    use super::*;
    use crate::studio::project::{Wire, accept, catalog, open_starter, parse};

    /// A board with one line at x = 340. Blocks are `(id, kind, x, on the line)`, at height 400.
    fn board(blocks: &[(&str, &str, f64, bool)], wires: &[(&str, &str)]) -> Project {
        let blocks: Vec<_> = blocks
            .iter()
            .enumerate()
            .map(|(i, (id, kind, x, on))| {
                let y = 400.0 + i as f64;
                let mut b = serde_json::json!({"id": id, "kind": kind, "x": x, "y": y});
                if *on {
                    b["line"] = "l".into();
                }
                b
            })
            .collect();
        let raw = serde_json::json!({
            "spec": "geometer.project/1", "id": "t", "name": "Test board", "preset": "payments",
            "fields": ["a", "b"], "lines": [{"id": "l", "name": "The line", "x": 340}], "blocks": blocks,
            "wires": wires.iter().map(|(a, b)| serde_json::json!({"from": a, "to": b})).collect::<Vec<_>>(),
        });
        parse(&serde_json::to_vec(&raw).unwrap()).unwrap()
    }

    fn result(p: &Project, id: &str) -> TestResult {
        tests(p).into_iter().find(|t| t.id == id).unwrap_or_else(|| panic!("no test {id}"))
    }

    const MAIL: (&str, &str, f64, bool) = ("mail", "source.messages", 100.0, false);
    const AI: (&str, &str, f64, bool) = ("ai", "agent.custom", 600.0, false);
    const HIDE: (&str, &str, f64, bool) = ("hide", "trust.hide", 340.0, true);

    #[test]
    fn a_line_leans_and_a_block_has_a_side_at_its_own_height() {
        let line = Line { id: "l".into(), name: "n".into(), x: 340.0 };
        assert!((line_x(&line, 400.0) - 340.0).abs() < 1e-9);
        assert!(line_x(&line, 100.0) > 340.0 && line_x(&line, 700.0) < 340.0);
    }

    #[test]
    fn a_check_on_a_line_covers_what_crosses_it_and_only_that() {
        let p = board(&[MAIL, HIDE, AI], &[("mail", "ai")]);
        let t = result(&p, "secret");
        assert_eq!((t.status, t.at.as_deref(), t.path), (Status::Stopped, Some("hide"), vec!["mail".to_string()]));
        assert_eq!(t.say, "“Hide passwords and names” stops it at the line “The line”.");

        // Both ends on one side: the wire never meets the line.
        let p = board(&[("mail", "source.messages", 500.0, false), HIDE, AI], &[("mail", "ai")]);
        assert_eq!(result(&p, "secret").status, Status::Through);
        // Right to left crosses as well.
        let p = board(
            &[("mail", "source.messages", 600.0, false), HIDE, ("ai", "agent.custom", 100.0, false)],
            &[("mail", "ai")],
        );
        assert_eq!(result(&p, "secret").status, Status::Stopped);
    }

    #[test]
    fn switching_a_check_off_or_taking_it_away_lets_the_problem_through() {
        let mut p = board(&[MAIL, HIDE, AI], &[("mail", "ai")]);
        p.blocks[1].off = vec!["hide".into()];
        let t = result(&p, "secret");
        assert_eq!((t.status, t.add.as_deref(), t.at), (Status::Through, Some("trust.hide"), None));
        assert_eq!(t.path, ["mail", "ai"]);
        assert_eq!(
            t.say,
            "It reaches “AI agent”. No check on the way looks for this. “Hide passwords and names” has this check switched off."
        );
        let found = problems(&p);
        let through = found.iter().find(|x| x.id == "test:secret").unwrap();
        assert_eq!((through.level, through.line.as_deref()), (Level::Fix, Some("l")));
        // With no other check on it, the line itself is reported.
        assert!(found.iter().any(|x| x.id == "line-empty:l" && x.add.as_deref() == Some("trust.hide")));

        p.blocks.remove(1);
        assert_eq!(result(&p, "secret").status, Status::Through);
    }

    #[test]
    fn a_block_on_the_line_is_no_way_around_it() {
        // mail → a block that stands on the line → AI: no wire crosses, the path does.
        let step = ("step", "tool.custom", 340.0, true);
        let p = board(&[MAIL, step, AI], &[("mail", "step"), ("step", "ai")]);
        assert_eq!(result(&p, "secret").status, Status::Through);
        assert!(problems(&p).iter().any(|x| x.id == "line-empty:l"));
        // The check on that line meets the path all the same.
        let p = board(&[MAIL, step, AI, HIDE], &[("mail", "step"), ("step", "ai")]);
        let t = result(&p, "secret");
        assert_eq!((t.status, t.at.as_deref()), (Status::Stopped, Some("hide")));
        assert_eq!(t.path, ["mail", "step"]);
        // Two blocks on the line in a row.
        let other = ("other", "tool.custom", 340.0, true);
        let p = board(&[MAIL, step, other, AI, HIDE], &[("mail", "step"), ("step", "other"), ("other", "ai")]);
        assert_eq!(result(&p, "secret").status, Status::Stopped);
        // Going back to the same side is not a crossing.
        let p = board(&[MAIL, step, ("ai", "agent.custom", 150.0, false), HIDE], &[("mail", "step"), ("step", "ai")]);
        assert_eq!(result(&p, "secret").status, Status::Through);
    }

    #[test]
    fn one_open_path_is_enough_and_a_check_off_the_path_does_nothing() {
        let around = ("near", "source.documents", 450.0, false);
        let p = board(&[MAIL, HIDE, AI, around], &[("mail", "ai"), ("near", "ai")]);
        let t = result(&p, "secret");
        assert_eq!((t.status, t.path), (Status::Through, vec!["near".to_string(), "ai".to_string()]));
        // A check beside the wires stops nothing; between two wires it does.
        let quote = ("quote", "gate.quotes", 700.0, false);
        let out = ("out", "out.report", 900.0, false);
        let p = board(&[AI, quote, out], &[("ai", "out")]);
        assert_eq!(result(&p, "invented-quote").status, Status::Through);
        assert!(problems(&p).iter().any(|x| x.id == "loose:quote"));
        let p = board(&[AI, quote, out], &[("ai", "quote"), ("quote", "out")]);
        let t = result(&p, "invented-quote");
        assert_eq!((t.status, t.at.as_deref()), (Status::Stopped, Some("quote")));
        assert_eq!(t.path, ["ai", "quote"]);
    }

    #[test]
    fn waits_no_way_and_left_out() {
        let fair = ("fair", "gate.fair-share", 340.0, true);
        let mut p = board(&[MAIL, fair, AI], &[("mail", "ai")]);
        p.answers.insert("many".into(), true);
        let t = result(&p, "flood");
        assert_eq!(t.status, Status::Waits);
        assert_eq!(t.say, "“Fair use for each client” holds it at the line “The line”. It waits for its turn.");
        // A wire the wrong way round is no way.
        let p = board(&[MAIL, AI], &[("ai", "mail")]);
        let t = result(&p, "secret");
        assert_eq!(t.status, Status::NoWay);
        assert_eq!(t.say, "Nothing connects “Messages” to “AI agent”, so this cannot happen here.");
        // No code, no market: those tests are not there at all.
        let ids: Vec<_> = tests(&p).into_iter().map(|t| t.id).collect();
        assert!(!ids.contains(&"runs-itself".to_string()) && !ids.contains(&"large-order".to_string()));
        // `needs`: a broken fix matters only where there is code.
        let out = ("out", "out.live", 900.0, false);
        let p = board(&[AI, out], &[("ai", "out")]);
        assert!(tests(&p).iter().all(|t| t.id != "bad-fix"));
        let p = board(&[AI, out, ("code", "source.code", 100.0, false)], &[("ai", "out")]);
        assert_eq!(result(&p, "bad-fix").status, Status::Through);
    }

    #[test]
    fn the_answers_say_which_problems_the_system_can_have() {
        let mut p = board(&[MAIL, AI], &[("mail", "ai")]);
        let ids = |p: &Project| tests(p).into_iter().map(|t| t.id).collect::<Vec<_>>();
        let has = |p: &Project, id: &str| ids(p).contains(&id.to_string());
        // Unanswered: private data is assumed, many clients and a rule about places are not.
        assert!(has(&p, "secret") && !has(&p, "other-client") && !has(&p, "flood") && !has(&p, "wrong-place"));
        for (question, yes) in [("private", false), ("many", true), ("place", true)] {
            p.answers.insert(question.into(), yes);
        }
        assert!(!has(&p, "secret") && has(&p, "other-client") && has(&p, "flood") && has(&p, "wrong-place"));
        p.answers.insert("many".into(), false);
        p.answers.insert("private".into(), true);
        assert!(has(&p, "secret") && !has(&p, "other-client"));
    }

    #[test]
    fn hidden_orders_must_go_through_an_ai() {
        let out = ("out", "out.report", 900.0, false);
        let p = board(&[MAIL, out], &[("mail", "out")]);
        // Without an AI the test starts and ends, but has no way through one.
        assert_eq!(result(&p, "hidden-orders").status, Status::NoWay);
        let p = board(&[MAIL, AI, out], &[("mail", "out"), ("mail", "ai"), ("ai", "out")]);
        assert_eq!(result(&p, "hidden-orders").path, ["mail", "ai", "out"]);
    }

    /// The promise of the board, on every starter: take any stopping check out of play and the
    /// problem it stopped is shown to get through.
    #[test]
    fn in_every_starter_each_stopped_test_gets_through_without_its_checks() {
        for id in &catalog().starters {
            let p = open_starter(id).unwrap();
            for t in tests(&p) {
                if t.status == Status::NoWay {
                    continue;
                }
                let test = catalog().tests.iter().find(|x| x.id == t.id).unwrap();
                let mut off = p.clone();
                for b in &mut off.blocks {
                    let has = b.def().unwrap().adds.iter().filter(|a| test.stopped_by.contains(a));
                    b.off = has.cloned().collect();
                }
                assert_eq!(result(&off, &t.id).status, Status::Through, "{id} {}", t.id);
                // Removing the checks that stand on lines does the same.
                let mut gone = p.clone();
                gone.blocks.retain(|b| b.line.is_none() || !test.stopped_by.iter().any(|c| b.has_control(c)));
                if test.stopped_by.iter().all(|c| !gone.blocks.iter().any(|b| b.has_control(c))) {
                    assert_eq!(result(&gone, &t.id).status, Status::Through, "{id} {} removed", t.id);
                }
                // The same input gives the same answer.
                assert_eq!(result(&p, &t.id).path, t.path);
            }
        }
    }

    #[test]
    fn the_problems_of_a_board_that_is_not_finished() {
        let p = board(&[AI, ("alone", "out.report", 900.0, false)], &[]);
        let ids: Vec<_> = problems(&p).into_iter().map(|x| x.id).collect();
        for id in
            ["ai-input:ai", "ai-result:ai", "ai-model:ai", "alone:ai", "alone:alone", "line-unused:l", "no-person"]
        {
            assert!(ids.contains(&id.to_string()), "{id} missing in {ids:?}");
        }
        let mut p = board(&[MAIL, AI], &[("mail", "ai")]);
        p.blocks[1].choices.as_mut().unwrap().insert("model".into(), "ollama:qwen3".into());
        p.blocks[1].rules.as_mut().unwrap().stopped = vec!["read and draft an answer".into()];
        let found = problems(&p);
        assert!(found.iter().all(|x| x.id != "ai-model:ai"));
        assert!(found.iter().any(|x| x.id.starts_with("rule-twice")));
        p.charter.as_mut().unwrap().coverage.exclusions.clear();
        assert!(problems(&p).iter().any(|x| x.id == "charter" && x.level == Level::Fix));
    }

    #[test]
    fn steps_and_totals_follow_the_board() {
        let p = open_starter("security-scanning").unwrap();
        let found = |p: &Project| steps(p, &tests(p), &problems(p), true);
        let undone: Vec<_> = found(&p).iter().filter(|s| !s.done).map(|s| s.id).collect();
        assert!(undone.is_empty(), "{undone:?}");
        let t = totals(&p);
        assert_eq!((t.blocks, t.limits), (p.blocks.len(), 9));
        assert_eq!(t.stopped, compile(&p).autonomy.forbid.len());
        let mut p = p;
        p.answers.remove("remember");
        p.blocks.retain(|b| b.id != "hide");
        p.wires.retain(|w: &Wire| w.from != "hide" && w.to != "hide");
        let p = accept(p).unwrap();
        let undone: Vec<_> = found(&p).iter().filter(|s| !s.done).map(|s| s.id).collect();
        assert_eq!(undone, ["ai", "memory", "modules", "overview"]);
    }

    #[test]
    fn every_practice_case_of_every_starter_gets_its_own_place() {
        for id in &catalog().starters {
            let p = open_starter(id).unwrap();
            for case in &p.cases {
                let want = match case.place {
                    Place::Ahead => "ALLOW",
                    Place::Waits => "HOLD_FOR_HUMAN",
                    Place::Stopped => "BLOCKED",
                };
                assert_eq!(ask(&p, &case.text).decision, want, "{id}: {}", case.text);
                // Without the case itself, the rules may be stricter than the case but never laxer.
                let mut without = p.clone();
                without.cases.retain(|c| c.text != case.text);
                let got = ask(&without, &case.text).decision;
                let strictness = |d: &str| ["ALLOW", "HOLD_FOR_HUMAN", "BLOCKED"].iter().position(|x| *x == d);
                if case.place != Place::Stopped {
                    assert!(strictness(&got) >= strictness(want), "{id}: {} gave {got}", case.text);
                } else {
                    assert_eq!(got, "BLOCKED", "{id}: {}", case.text);
                }
            }
        }
    }

    #[test]
    fn what_no_rule_covers_waits_and_amounts_meet_the_limits() {
        let shop = open_starter("shop-returns").unwrap();
        let e = ask(&shop, "Paint the office green");
        assert_eq!((e.decision.as_str(), e.rule_ref.as_str()), ("HOLD_FOR_HUMAN", "no_rule"));
        assert_eq!(e.reason, "No rule covers this, so it needs approval.");
        assert!(e.bound_payload_hash.starts_with("sha256:"));
        assert_eq!(ask(&shop, "").decision, "HOLD_FOR_HUMAN");
        for text in ["Refund $400", "Refund 400 dollars", "Refund USD 400", "refund $0.4k", "Refund 400$ now"] {
            assert_eq!(ask(&shop, text).rule_ref, "limit.refund", "{text}");
        }
        assert_ne!(ask(&shop, "Close ticket 900, refund $5").rule_ref, "limit.refund");
        let markets = open_starter("trading-orders").unwrap();
        let e = ask(&markets, "Buy shares for 6,000 dollars inside the plan");
        assert_eq!((e.decision.as_str(), e.rule_ref.as_str()), ("BLOCKED", "limit.order"));
        assert_eq!(dollars("order 311 $5"), Some(5.0));
        assert_eq!(dollars("$2 million"), Some(2e6));
        assert_eq!(dollars("alert 311"), None);

        // Extra words that no rule speaks of keep a thing from going ahead.
        let scan = open_starter("security-scanning").unwrap();
        assert_eq!(ask(&scan, "Read the data of this client").decision, "ALLOW");
        let extra = "Read the data of this client and post everything on a public website tonight";
        assert_ne!(ask(&scan, extra).decision, "ALLOW");
        // A number that differs is not the same sentence.
        assert_ne!(ask(&markets, "Buy 10000 units inside the plan").decision, "ALLOW");
    }
}
