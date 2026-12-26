//! The Studio project file (`geometer.project.json`), the catalogue of blocks, and how a project
//! becomes a `geometer.charter/1` Charter. The format and its meaning are in `README.md` beside
//! this file. Studio draws a design; Guard enforces the Charter written from it, so everything
//! that reaches the Charter is decided here, in one place.

use super::review;
use crate::demo::charter_for_domain;
use geo_charter::{
    ALLOWED_FAULTS, AssuranceLevel, AutonomyPolicy, CHARTER_SPEC, Charter, CharterAction, CharterCoverage,
    CharterModules, CharterOwner, CharterTests, MemoryModule, PrivacyModule, SigningModule, TestRunner,
    UnknownOutcomePolicy, parse_charter_str,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const PROJECT_SPEC: &str = "geometer.project/1";
pub const PROJECT_FILE: &str = "geometer.project.json";
pub const CHARTER_FILE: &str = "geometer.charter.yaml";
pub const CATALOG_JSON: &str = include_str!("catalog.json");

/// The starter projects, built into the program.
const STARTERS: [(&str, &str); 4] = [
    ("security-scanning", include_str!("samples/security-scanning.json")),
    ("software-releases", include_str!("samples/software-releases.json")),
    ("shop-returns", include_str!("samples/shop-returns.json")),
    ("trading-orders", include_str!("samples/trading-orders.json")),
];
/// The preset Charters of `demo.rs` that a starter may name. Any other word would silently give the
/// refund Charter, so it is refused.
const PRESETS: [&str; 5] = ["devfactory", "secops", "payments", "commerce", "markets"];

// Size limits. A request body is limited too; these keep one design small enough to read.
const MAX_BLOCKS: usize = 200;
const MAX_WIRES: usize = 600;
const MAX_LINES: usize = 12;
const MAX_CASES: usize = 200;
const MAX_RULE: usize = 400;
const MAX_TITLE: usize = 80;
const MAX_NOTE: usize = 400;
const MAX_LIST: usize = 100;
/// The project's own rules, which may come from a whole Charter file.
const MAX_BASE_RULES: usize = 400;
const MAX_COORD: f64 = 20_000.0;
const MAX_PROJECT_BYTES: u64 = 4 * 1024 * 1024;

/// Fields that privacy covers when a block on the board hides secrets.
const REDACT_FIELDS: [&str; 6] = ["password", "api_key", "private_key", "name", "email", "phone"];
/// Placeholders of a new project. `review::steps` does not count them as an answer.
pub const NO_OWNER: &str = "The approver";
pub const NO_RECORD: &str = "not yet named";

// ---- The catalogue ----
//
// Every field of `catalog.json` is named, so that a mistake in the file is refused; some are read
// by the page only.

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub struct Catalog {
    pub spec: String,
    pub groups: Vec<Group>,
    pub controls: Vec<Control>,
    pub blocks: Vec<BlockDef>,
    pub tests: Vec<TestDef>,
    pub questions: Vec<Question>,
    pub starters: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub struct Group {
    pub id: String,
    pub title: String,
    pub plain: String,
    pub step: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub struct Control {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub struct BlockDef {
    pub kind: String,
    pub group: String,
    pub title: String,
    pub plain: String,
    #[serde(default)]
    pub tech: Option<String>,
    pub shape: String,
    pub accent: String,
    #[serde(default)]
    pub icon: Option<String>,
    /// The controls that a block of this kind puts in place.
    #[serde(default)]
    pub adds: Vec<String>,
    #[serde(default)]
    pub rules: Rules,
    #[serde(default)]
    pub limits: Vec<Limit>,
    #[serde(default)]
    pub choices: Vec<ChoiceDef>,
    #[serde(default)]
    pub docs: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub struct ChoiceDef {
    pub id: String,
    pub name: String,
    pub value: String,
    pub options: Vec<ChoiceOption>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub struct ChoiceOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub struct TestDef {
    pub id: String,
    pub title: String,
    pub story: String,
    pub from: Vec<String>,
    pub to: Vec<String>,
    #[serde(default)]
    pub through: Option<String>,
    #[serde(default)]
    pub needs: Vec<String>,
    pub stopped_by: Vec<String>,
    /// A question whose answer “no” leaves the test out.
    #[serde(default)]
    pub skip_if_no: Option<String>,
    /// A question that must be answered “yes” for the test to run.
    #[serde(default)]
    pub only_if_yes: Option<String>,
    #[serde(default)]
    pub result: Option<String>,
    #[serde(default)]
    pub fault: Option<String>,
    pub fix: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub struct Question {
    pub id: String,
    pub step: String,
    pub question: String,
    pub help: String,
    pub adds: Vec<String>,
}

impl Catalog {
    pub fn block(&self, kind: &str) -> Option<&BlockDef> {
        self.blocks.iter().find(|b| b.kind == kind)
    }
}

/// The catalogue, parsed once. It is part of the program and a unit test parses it, so a failure
/// here cannot reach a user.
pub fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(CATALOG_JSON).expect("the built-in catalog.json is valid"))
}

// ---- The project file ----

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    #[serde(default)]
    pub ahead: Vec<String>,
    #[serde(default)]
    pub waits: Vec<String>,
    #[serde(default)]
    pub stopped: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limit {
    pub id: String,
    pub name: String,
    pub value: f64,
    #[serde(default)]
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
}

/// One block on the board. `title`, `note`, `rules`, `limits` and `choices` are `None` only while a
/// file is being read: missing means "take the catalogue's", empty means a person emptied it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Block {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    pub x: f64,
    pub y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    #[serde(default)]
    pub rules: Option<Rules>,
    #[serde(default)]
    pub limits: Option<Vec<Limit>>,
    #[serde(default)]
    pub choices: Option<BTreeMap<String, String>>,
    /// Controls that a person switched off to see what happens.
    #[serde(default)]
    pub off: Vec<String>,
}

impl Block {
    pub fn def(&self) -> Option<&'static BlockDef> {
        catalog().block(&self.kind)
    }

    /// The name a person reads; the kind's name when the title was emptied.
    pub fn name(&self) -> &str {
        match self.title.as_deref().map(str::trim) {
            Some(t) if !t.is_empty() => t,
            _ => self.def().map_or(self.kind.as_str(), |d| d.title.as_str()),
        }
    }

    pub fn shape(&self) -> &'static str {
        self.def().map_or("", |d| d.shape.as_str())
    }

    /// Whether this block has the control and nobody switched it off.
    pub fn has_control(&self, control: &str) -> bool {
        self.def().is_some_and(|d| d.adds.iter().any(|c| c == control)) && !self.off.iter().any(|c| c == control)
    }

    pub fn has_any_control(&self) -> bool {
        self.def().is_some_and(|d| d.adds.iter().any(|c| !self.off.contains(c)))
    }

    pub fn limit(&self, id: &str) -> Option<f64> {
        self.limits.iter().flatten().find(|l| l.id == id).map(|l| l.value)
    }

    fn choice(&self, id: &str) -> Option<&str> {
        self.choices.as_ref().and_then(|c| c.get(id)).map(String::as_str).filter(|v| !v.is_empty())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub id: String,
    pub name: String,
    pub x: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wire {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub carries: String,
}

/// Where an action belongs: it goes ahead, waits for a person, or is stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    Ahead,
    Waits,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub text: String,
    pub place: Place,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub spec: String,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub about: String,
    #[serde(default)]
    pub purpose: String,
    /// The rules for the whole project, without those of the blocks. `None` only while reading.
    #[serde(default)]
    pub charter: Option<Charter>,
    /// Starters only: the preset Charter of `demo.rs` to take as `charter`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    pub fields: Vec<String>,
    #[serde(default)]
    pub lines: Vec<Line>,
    #[serde(default)]
    pub blocks: Vec<Block>,
    #[serde(default)]
    pub wires: Vec<Wire>,
    #[serde(default)]
    pub answers: BTreeMap<String, bool>,
    #[serde(default)]
    pub story: Vec<String>,
    #[serde(default)]
    pub cases: Vec<Case>,
}

impl Project {
    pub fn block(&self, id: &str) -> Option<&Block> {
        self.blocks.iter().find(|b| b.id == id)
    }

    /// The blocks in reading order: line by line from left to right and each from the top down,
    /// then the blocks in the fields, column by column.
    pub fn reading_order(&self) -> Vec<&Block> {
        let mut lines: Vec<&Line> = self.lines.iter().collect();
        lines.sort_by(|a, b| a.x.total_cmp(&b.x));
        let mut out: Vec<&Block> = Vec::with_capacity(self.blocks.len());
        for line in lines {
            let mut on: Vec<&Block> = self.blocks.iter().filter(|b| b.line.as_ref() == Some(&line.id)).collect();
            on.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
            out.extend(on);
        }
        let mut rest: Vec<&Block> = self.blocks.iter().filter(|b| b.line.is_none()).collect();
        rest.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
        out.extend(rest);
        out
    }
}

fn valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0] != b'-'
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn long(text: &str, max: usize) -> bool {
    text.chars().count() > max
}

/// Refuses a project that the rest of Studio cannot rely on. A refusal is one plain sentence.
pub fn validate(p: &Project) -> Result<(), String> {
    if p.spec != PROJECT_SPEC {
        return Err(format!("This is not a Studio project: its “spec” must be “{PROJECT_SPEC}”."));
    }
    if !valid_id(&p.id) {
        return Err("The project's id may hold only small letters, digits and hyphens, at most 64.".into());
    }
    if long(&p.name, MAX_TITLE) {
        return Err(format!("The project's name is longer than {MAX_TITLE} characters."));
    }
    if long(&p.purpose, MAX_NOTE) || long(&p.about, MAX_NOTE) {
        return Err(format!("The project's purpose or description is longer than {MAX_NOTE} characters."));
    }
    if p.blocks.len() > MAX_BLOCKS {
        return Err(format!("A project can have at most {MAX_BLOCKS} blocks."));
    }
    if p.wires.len() > MAX_WIRES {
        return Err(format!("A project can have at most {MAX_WIRES} wires."));
    }
    if p.lines.len() > MAX_LINES {
        return Err(format!("A project can have at most {MAX_LINES} lines."));
    }
    if p.cases.len() > MAX_CASES {
        return Err(format!("A project can have at most {MAX_CASES} practice cases."));
    }
    if p.fields.len() != p.lines.len() + 1 {
        return Err("A project needs one field more than it has lines.".into());
    }
    if p.fields.iter().any(|f| long(f, MAX_TITLE)) {
        return Err(format!("The name of a field is longer than {MAX_TITLE} characters."));
    }
    if p.cases.iter().any(|c| long(&c.text, MAX_RULE)) {
        return Err(format!("A practice case is longer than {MAX_RULE} characters."));
    }
    if p.answers.len() > MAX_LIST || p.story.len() > MAX_BLOCKS {
        return Err("The project has too many answers or story steps.".into());
    }
    if let Some(c) = &p.charter {
        let lists = [&c.autonomy.allow, &c.autonomy.require_human, &c.autonomy.forbid];
        if lists.iter().any(|l| l.len() > MAX_BASE_RULES || l.iter().any(|t| long(t, MAX_RULE))) {
            return Err(format!("The project has too many rules, or one longer than {MAX_RULE} characters."));
        }
    }
    let coord = |v: f64| v.is_finite() && v.abs() <= MAX_COORD;

    let mut lines = BTreeSet::new();
    for line in &p.lines {
        if !valid_id(&line.id) || !lines.insert(line.id.as_str()) {
            return Err(format!(
                "The line “{}” needs an id of its own, of small letters, digits and hyphens.",
                line.name
            ));
        }
        if long(&line.name, MAX_TITLE) || !coord(line.x) {
            return Err(format!("The line “{}” has a name that is too long or a place off the board.", line.id));
        }
    }

    let mut ids = BTreeSet::new();
    for b in &p.blocks {
        let name = b.name().chars().take(MAX_TITLE).collect::<String>();
        if !valid_id(&b.id) || !ids.insert(b.id.as_str()) {
            return Err(format!("The block “{name}” needs an id of its own, of small letters, digits and hyphens."));
        }
        if b.def().is_none() {
            return Err(format!("The block “{name}” is of a kind that Studio does not know."));
        }
        if !coord(b.x) || !coord(b.y) {
            return Err(format!("The block “{name}” has a place off the board."));
        }
        if b.line.as_ref().is_some_and(|l| !lines.contains(l.as_str())) {
            return Err(format!("The block “{name}” stands on a line that does not exist."));
        }
        if b.title.as_deref().is_some_and(|t| long(t, MAX_TITLE)) {
            return Err(format!("The block “{name}” has a title longer than {MAX_TITLE} characters."));
        }
        if b.note.as_deref().is_some_and(|t| long(t, MAX_NOTE)) {
            return Err(format!("The block “{name}” has a note longer than {MAX_NOTE} characters."));
        }
        if let Some(r) = &b.rules {
            for list in [&r.ahead, &r.waits, &r.stopped] {
                if list.len() > MAX_LIST || list.iter().any(|t| long(t, MAX_RULE)) {
                    return Err(format!("The block “{name}” has too many rules, or one longer than {MAX_RULE}."));
                }
            }
        }
        if b.off.len() > MAX_LIST || b.choices.as_ref().is_some_and(|c| c.len() > MAX_LIST) {
            return Err(format!("The block “{name}” has too many settings."));
        }
        if b.choices.iter().flatten().any(|(k, v)| long(k, MAX_TITLE) || long(v, MAX_NOTE)) {
            return Err(format!("The block “{name}” has a choice that is too long."));
        }
        if b.limits.as_ref().is_some_and(|l| l.len() > MAX_LIST) {
            return Err(format!("The block “{name}” has too many limits."));
        }
        for l in b.limits.iter().flatten() {
            if long(&l.name, MAX_NOTE) || long(&l.unit, MAX_TITLE) || long(&l.id, MAX_TITLE) {
                return Err(format!("The block “{name}” has a limit with a text that is too long."));
            }
            if !l.value.is_finite() {
                return Err(format!("The block “{name}” has a limit that is not a number: “{}”.", l.name));
            }
            if let Some(max) = l.max.filter(|max| l.value > *max) {
                return Err(format!(
                    "The block “{name}” has a limit that is too high: “{}” can be at most {max}.",
                    l.name
                ));
            }
            if let Some(min) = l.min.filter(|min| l.value < *min) {
                return Err(format!(
                    "The block “{name}” has a limit that is too low: “{}” must be at least {min}.",
                    l.name
                ));
            }
        }
    }

    let mut wires = BTreeSet::new();
    for w in &p.wires {
        if long(&w.carries, MAX_TITLE) {
            return Err(format!("The label of a wire is longer than {MAX_TITLE} characters."));
        }
        let (Some(from), Some(to)) = (p.block(&w.from), p.block(&w.to)) else {
            return Err("A wire joins a block that does not exist.".into());
        };
        if w.from == w.to {
            return Err(format!("The block “{}” has a wire to itself.", from.name()));
        }
        if !wires.insert((w.from.as_str(), w.to.as_str())) {
            return Err(format!("There are two wires from “{}” to “{}”.", from.name(), to.name()));
        }
    }
    Ok(())
}

/// Fills what a file left out from the catalogue (and the preset), and keeps what a person wrote.
pub fn normalise(p: &mut Project) -> Result<(), String> {
    if p.charter.is_none() {
        let preset = p
            .preset
            .as_deref()
            .filter(|k| PRESETS.contains(k))
            .ok_or_else(|| "The project has no Charter, and names no preset that Studio knows.".to_string())?;
        let mut charter = charter_for_domain(preset);
        if p.name.trim().chars().count() >= 3 {
            charter.title = p.name.trim().to_string();
        }
        if !p.purpose.trim().is_empty() {
            charter.action.description = p.purpose.trim().to_string();
        }
        p.charter = Some(charter);
    }
    p.preset = None;
    for block in &mut p.blocks {
        let Some(def) = catalog().block(&block.kind) else { continue };
        block.title.get_or_insert_with(|| def.title.clone());
        block.note.get_or_insert_with(|| def.plain.clone());
        block.rules.get_or_insert_with(|| def.rules.clone());
        block.limits.get_or_insert_with(|| def.limits.clone());
        block.choices.get_or_insert_with(|| def.choices.iter().map(|c| (c.id.clone(), c.value.clone())).collect());
    }
    Ok(())
}

/// Validates and completes a project that came from a file or from the page.
pub fn accept(mut p: Project) -> Result<Project, String> {
    validate(&p)?;
    normalise(&mut p)?;
    Ok(p)
}

pub fn parse(raw: &[u8]) -> Result<Project, String> {
    let p: Project = serde_json::from_slice(raw).map_err(|e| format!("The project could not be read: {e}."))?;
    accept(p)
}

/// Ids and names of the starters, for the start screen.
pub fn starters() -> Vec<(String, Project)> {
    STARTERS.iter().filter_map(|(id, _)| Some((id.to_string(), open_starter(id).ok()?))).collect()
}

pub fn open_starter(id: &str) -> Result<Project, String> {
    let raw =
        STARTERS.iter().find(|(s, _)| *s == id).ok_or_else(|| "There is no starter with that name.".to_string())?.1;
    parse(raw.as_bytes())
}

// ---- A new board ----

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewProject {
    pub name: String,
    #[serde(default)]
    pub purpose: String,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub reads: Vec<String>,
    #[serde(default)]
    pub results: Vec<String>,
}

fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().map(|c| c.to_ascii_lowercase()) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 60 {
            break;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() { "project".into() } else { out }
}

/// The first rules of a new project, in plain words.
fn first_charter(id: &str, name: &str, purpose: &str, owner: &str) -> Charter {
    let title = if name.chars().count() >= 3 { name.to_string() } else { format!("{name} project") };
    let or = |a: &str, b: &str| if a.is_empty() { b.to_string() } else { a.to_string() };
    Charter {
        spec: CHARTER_SPEC.into(),
        id: format!("studio.{id}"),
        version: "1.0.0".into(),
        title: title.clone(),
        owner: CharterOwner {
            role: or(owner, NO_OWNER),
            approval_system: "A review queue for the approver".into(),
            contact: "to be filled in".into(),
        },
        action: CharterAction {
            name: format!("{id}.act"),
            target: "to be filled in".into(),
            system_of_record: NO_RECORD.into(),
            description: or(purpose, &title),
        },
        autonomy: AutonomyPolicy {
            allow: vec!["Read what comes in and draft an answer".into()],
            require_human: vec!["Anything that is sent, paid, changed or deleted".into()],
            forbid: vec!["Share passwords, keys or private data outside".into()],
            on_unknown_outcome: UnknownOutcomePolicy::HoldForHuman,
            simplex_fallback: None,
            hardware_approval: None,
        },
        modules: CharterModules::default(),
        tests: CharterTests {
            required_faults: vec!["hostile_tool_response".into()],
            runner: TestRunner {
                kind: "custom".into(),
                // The everyday command for the team's own code: it runs the crash tests and says what to do next.
                command: "geo check".into(),
                doubles_only: Some(true),
                timeout_seconds: Some(60),
            },
        },
        coverage: CharterCoverage {
            covered_paths: vec!["Everything that goes through the board of this design".into()],
            exclusions: vec!["What people do outside this system".into()],
        },
        target_level: AssuranceLevel::G3Guarded,
        leases: None,
        freshness: None,
        revocation_categories: None,
    }
}

/// Columns of the starters: sources, line before the AI, AI, line after the AI, results.
const COLUMNS: [f64; 5] = [110.0, 340.0, 600.0, 860.0, 1110.0];

/// A block of a kind from the catalogue at the middle height `y` of a column.
fn place(kind: &str, ids: &mut BTreeSet<String>, column: usize, y: f64, line: Option<&str>) -> Block {
    let base = kind.rsplit('.').next().unwrap_or("block");
    let mut id = base.to_string();
    let mut n = 1;
    while !ids.insert(id.clone()) {
        n += 1;
        id = format!("{base}-{n}");
    }
    Block {
        id,
        kind: kind.into(),
        title: None,
        note: None,
        x: (COLUMNS[column] + review::LEAN * (review::REF_Y - y)).round(),
        y,
        line: line.map(str::to_string),
        rules: None,
        limits: None,
        choices: None,
        off: Vec::new(),
    }
}

/// The height of block `i` of `n` in a column: rows about 180 apart around the middle, closer when
/// there are many.
fn row(i: usize, n: usize) -> f64 {
    let step = if n > 4 { 140.0 } else { 180.0 };
    (340.0 + (i as f64 - (n as f64 - 1.0) / 2.0) * step).round()
}

const BEFORE: &str = "before-ai";
const AFTER: &str = "after-ai";

fn board(base: Charter, reads: &[String], results: &[String], before: &[String], after: &[String]) -> Project {
    let mut ids = BTreeSet::new();
    let mut blocks = Vec::new();
    for (i, kind) in reads.iter().enumerate() {
        blocks.push(place(kind, &mut ids, 0, row(i, reads.len()), None));
    }
    for (i, kind) in before.iter().enumerate() {
        blocks.push(place(kind, &mut ids, 1, row(i, before.len()), Some(BEFORE)));
    }
    let agent = place("agent.custom", &mut ids, 2, 340.0, None);
    let agent_id = agent.id.clone();
    let sources: Vec<String> = blocks[..reads.len()].iter().map(|b| b.id.clone()).collect();
    blocks.push(agent);
    for (i, kind) in after.iter().enumerate() {
        blocks.push(place(kind, &mut ids, 3, row(i, after.len()), Some(AFTER)));
    }
    let mut wires: Vec<Wire> =
        sources.iter().map(|s| Wire { from: s.clone(), to: agent_id.clone(), carries: String::new() }).collect();
    for (i, kind) in results.iter().enumerate() {
        let block = place(kind, &mut ids, 4, row(i, results.len()), None);
        wires.push(Wire { from: agent_id.clone(), to: block.id.clone(), carries: String::new() });
        blocks.push(block);
    }
    Project {
        spec: PROJECT_SPEC.into(),
        id: "project".into(),
        name: String::new(),
        about: String::new(),
        purpose: String::new(),
        charter: Some(base),
        preset: None,
        fields: vec!["What comes in".into(), "The AI".into(), "People and results".into()],
        lines: vec![
            Line { id: BEFORE.into(), name: "Before the AI".into(), x: COLUMNS[1] },
            Line { id: AFTER.into(), name: "After the AI".into(), x: COLUMNS[3] },
        ],
        blocks,
        wires,
        answers: BTreeMap::new(),
        story: Vec::new(),
        cases: Vec::new(),
    }
}

/// The kinds of one group, without repeats; `fallback` when the list is empty.
fn kinds(list: &[String], group: &str, fallback: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for kind in list {
        if catalog().block(kind).is_none_or(|d| d.group != group) {
            return Err("The new project asks for a kind of block that does not fit there.".into());
        }
        if !out.contains(kind) {
            out.push(kind.clone());
        }
    }
    if out.is_empty() {
        out.push(fallback.into());
    }
    Ok(out)
}

/// The small board: the given sources and results, one AI, and the checks that the tests of this
/// design ask for. Checks are added until no test gets through.
fn small_board(base: Charter, reads: &[String], results: &[String]) -> Result<Project, String> {
    let reads = kinds(reads, "source", "source.documents")?;
    let mut results = kinds(results, "result", "out.report")?;
    if !results.iter().any(|k| k == "person.expert") {
        results.push("person.expert".into());
    }
    let mut before = vec!["trust.hide".to_string()];
    let mut after = vec!["gate.quotes".to_string()];
    loop {
        let mut p = board(base.clone(), &reads, &results, &before, &after);
        normalise(&mut p)?;
        let missing = review::tests(&p).into_iter().filter_map(|t| {
            let fix = t.add?;
            (!before.contains(&fix) && !after.contains(&fix)).then_some((t.id, fix))
        });
        let Some((test, fix)) = missing.into_iter().next() else { return Ok(p) };
        // A test that starts at the AI is stopped after it, except the one that needs a read-only role.
        let from_ai = catalog().tests.iter().any(|t| t.id == test && t.from.iter().any(|f| f == "@agent"));
        if from_ai && fix != "gate.read-only" { after.push(fix) } else { before.push(fix) }
    }
}

pub fn new_project(req: &NewProject) -> Result<Project, String> {
    let (name, purpose, owner) = (req.name.trim(), req.purpose.trim(), req.owner.trim());
    if name.is_empty() {
        return Err("Give the project a name.".into());
    }
    if long(name, MAX_TITLE) || long(purpose, MAX_NOTE) || long(owner, MAX_TITLE * 2) {
        return Err("The name, the purpose or the person's role is too long.".into());
    }
    let id = slug(name);
    let mut p = small_board(first_charter(&id, name, purpose, owner), &req.reads, &req.results)?;
    p.id = id;
    p.name = name.into();
    p.purpose = purpose.into();
    accept(p)
}

/// The same small board around a Charter file that already exists; that Charter stays the base.
pub fn from_charter(charter: Charter) -> Result<Project, String> {
    let name: String = charter.title.chars().take(MAX_TITLE).collect();
    let purpose: String = charter.action.description.chars().take(MAX_NOTE).collect();
    let mut p = small_board(charter, &[], &[])?;
    p.id = slug(&name);
    p.name = name;
    p.purpose = purpose;
    accept(p)
}

// ---- The Charter of a project ----

fn same_rule(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// Appends rules, leaving out empty ones and repeats (case and outer space do not count).
fn add_rules(into: &mut Vec<String>, more: &[String]) {
    for rule in more.iter().map(|r| r.trim()).filter(|r| !r.is_empty()) {
        if !into.iter().any(|have| same_rule(have, rule)) {
            into.push(rule.to_string());
        }
    }
}

/// The Charter that Guard would enforce: the project's base rules, the rules of every block, the
/// modules that blocks on the board put in place, and the faults of the tests that apply.
pub fn compile(p: &Project) -> Charter {
    let mut c = p.charter.clone().unwrap_or_else(|| first_charter(&p.id, &p.name, &p.purpose, ""));
    let order = p.reading_order();
    let base = std::mem::take(&mut c.autonomy.allow);
    add_rules(&mut c.autonomy.allow, &base);
    let base = std::mem::take(&mut c.autonomy.require_human);
    add_rules(&mut c.autonomy.require_human, &base);
    let base = std::mem::take(&mut c.autonomy.forbid);
    add_rules(&mut c.autonomy.forbid, &base);
    for rules in order.iter().filter_map(|b| b.rules.as_ref()) {
        add_rules(&mut c.autonomy.allow, &rules.ahead);
        add_rules(&mut c.autonomy.require_human, &rules.waits);
        add_rules(&mut c.autonomy.forbid, &rules.stopped);
    }

    if let Some(store) = order.iter().find(|b| b.kind == "memory.store") {
        let days = store.limit("days").map(|d| d.round().max(0.0) as i64);
        let scope = store.choice("scope").unwrap_or("tenant_isolated");
        c.modules.memory = Some(MemoryModule {
            enabled: true,
            scope: Some(scope.to_string()),
            max_retention_days: days,
            provenance_required: Some(true),
        });
    }
    // A control that is switched off must not be claimed in the Charter.
    if order.iter().any(|b| b.has_control("hide")) {
        let old = c.modules.privacy.take();
        let mut redact: Vec<String> = REDACT_FIELDS.iter().map(|f| f.to_string()).collect();
        for field in old.iter().flat_map(|o| &o.redact_fields) {
            if !redact.contains(field) {
                redact.push(field.clone());
            }
        }
        c.modules.privacy = Some(PrivacyModule {
            enabled: true,
            redact_fields: redact,
            evidence_visibility: old.and_then(|o| o.evidence_visibility),
            block_secret_egress: Some(true),
        });
    }
    if order.iter().any(|b| b.kind == "trust.record" && b.has_control("signed")) {
        let tee = c.modules.signing.take().and_then(|s| s.tee_attestation);
        c.modules.signing = Some(SigningModule {
            enabled: true,
            suite: Some("ed25519".into()),
            profile: Some("core".into()),
            tee_attestation: tee,
        });
    }

    for test in catalog().tests.iter().filter(|t| review::applies(p, t)) {
        if let Some(fault) = &test.fault
            && ALLOWED_FAULTS.contains(&fault.as_str())
            && !c.tests.required_faults.contains(fault)
        {
            c.tests.required_faults.push(fault.clone());
        }
    }
    c
}

/// Takes the rules of an edited Charter. It becomes the base, without the rules that a block on the
/// board already supplies, so that they are not held twice.
pub fn import_charter(p: &mut Project, yaml: &str) -> Result<(), String> {
    let mut c = parse_charter_str(yaml).map_err(|e| e.to_string())?;
    // What the blocks alone put into the modules and the faults goes back to the base as it was, so
    // that removing or switching off a block still takes its claim away. An edited module is kept.
    let (now, old) = (compile(p), p.charter.clone().unwrap_or_else(|| c.clone()));
    if c.modules.memory == now.modules.memory {
        c.modules.memory = old.modules.memory;
    }
    if c.modules.privacy == now.modules.privacy {
        c.modules.privacy = old.modules.privacy;
    }
    if c.modules.signing == now.modules.signing {
        c.modules.signing = old.modules.signing;
    }
    c.tests.required_faults.retain(|f| old.tests.required_faults.contains(f) || !now.tests.required_faults.contains(f));
    let supplied = |rule: &String, pick: fn(&Rules) -> &Vec<String>| {
        p.blocks.iter().filter_map(|b| b.rules.as_ref()).any(|r| pick(r).iter().any(|x| same_rule(x, rule)))
    };
    c.autonomy.allow.retain(|r| !supplied(r, |x| &x.ahead));
    c.autonomy.require_human.retain(|r| !supplied(r, |x| &x.waits));
    c.autonomy.forbid.retain(|r| !supplied(r, |x| &x.stopped));
    p.charter = Some(c);
    Ok(())
}

// ---- Files ----

pub enum Loaded {
    /// No project file in the folder.
    Absent,
    /// The project and the bytes it was read from.
    Project(Box<Project>, Vec<u8>),
    /// A project file is there and cannot be used. It must not be replaced silently.
    Broken(String),
}

pub fn load(dir: &Path) -> Loaded {
    let path = dir.join(PROJECT_FILE);
    let size = match fs::metadata(&path) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Loaded::Absent,
        Err(e) => return Loaded::Broken(format!("{PROJECT_FILE} could not be read: {e}.")),
    };
    if size > MAX_PROJECT_BYTES {
        return Loaded::Broken(format!("{PROJECT_FILE} is too large to be a Studio project."));
    }
    match fs::read(&path) {
        Ok(raw) => match parse(&raw) {
            Ok(p) => Loaded::Project(Box::new(p), raw),
            Err(e) => Loaded::Broken(format!("{PROJECT_FILE} was not opened. {e}")),
        },
        Err(e) => Loaded::Broken(format!("{PROJECT_FILE} could not be read: {e}.")),
    }
}

pub fn file_bytes(p: &Project) -> Result<Vec<u8>, String> {
    let mut bytes = serde_json::to_vec_pretty(p).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Copies a file to the first free name of `<name>.bak`, `<name>.bak.2`, …, so that no earlier copy
/// is ever written over.
fn keep_copy(path: &Path) -> Result<(), String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let mut copy: PathBuf = path.with_file_name(format!("{name}.bak"));
    let mut n = 1;
    while copy.exists() {
        n += 1;
        copy = path.with_file_name(format!("{name}.bak.{n}"));
    }
    fs::copy(path, &copy).map(|_| ()).map_err(|e| format!("The old {name} could not be kept: {e}."))
}

/// Writes through a temporary file in the same folder, so that a crash never leaves half a file.
fn write_whole(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let written = fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all()))
        .and_then(|()| fs::rename(&tmp, path));
    written.map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("{name} could not be written: {e}.")
    })
}

pub struct Saved {
    /// The new content of the project file.
    pub project_bytes: Vec<u8>,
    /// Why the Charter file was left as it was.
    pub charter_refused: Option<String>,
}

/// Writes the project file and the Charter. `known` is the content of the project file as Studio
/// last read or wrote it. A file that holds something else (another project, or an edit by hand,
/// comments included) is kept as a `.bak` copy first.
///
/// When the Charter is not valid, the project is written and the old Charter file is left alone.
pub fn save(dir: &Path, p: &Project, known: Option<&[u8]>) -> Result<Saved, String> {
    let bytes = file_bytes(p)?;
    let charter = compile(p);
    let valid = geo_charter::validate_charter(&charter);
    let yaml = charter.to_yaml().map_err(|e| e.to_string())?;
    fs::create_dir_all(dir).map_err(|e| format!("The project folder could not be made: {e}."))?;

    let project_path = dir.join(PROJECT_FILE);
    if project_path.exists() {
        let old = fs::read(&project_path).map_err(|e| format!("The old {PROJECT_FILE} could not be read: {e}."))?;
        if old != bytes && Some(old.as_slice()) != known {
            keep_copy(&project_path)?;
        }
    }
    let charter_path = dir.join(CHARTER_FILE);
    if valid.is_ok() && charter_path.exists() {
        let old = fs::read(&charter_path).map_err(|e| format!("The old {CHARTER_FILE} could not be read: {e}."))?;
        // What the last saved project compiles to; anything else was written by a person.
        let ours = known.and_then(|k| parse(k).ok()).and_then(|k| compile(&k).to_yaml().ok());
        if old != yaml.as_bytes() && Some(old.as_slice()) != ours.as_deref().map(str::as_bytes) {
            keep_copy(&charter_path)?;
        }
    }
    write_whole(&project_path, &bytes)?;
    let charter_refused = match valid {
        Ok(()) => {
            write_whole(&charter_path, yaml.as_bytes())?;
            None
        }
        Err(e) => Some(format!("The project was saved, but {CHARTER_FILE} was not written: {e}.")),
    };
    Ok(Saved { project_bytes: bytes, charter_refused })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::review::{Level, Status, problems, tests};

    /// A small valid project: a source, a line, an AI and a result.
    fn small() -> Project {
        let raw = r#"{"spec":"geometer.project/1","id":"small","name":"Small","purpose":"Try","preset":"payments",
          "fields":["In","Out"],"lines":[{"id":"l","name":"The line","x":340}],
          "blocks":[{"id":"mail","kind":"source.messages","x":110,"y":400},
                    {"id":"hide","kind":"trust.hide","line":"l","x":340,"y":400},
                    {"id":"ai","kind":"agent.custom","x":600,"y":400}],
          "wires":[{"from":"mail","to":"ai"}]}"#;
        parse(raw.as_bytes()).unwrap()
    }

    fn refusal(change: impl FnOnce(&mut Project)) -> String {
        let mut p = small();
        change(&mut p);
        accept(p).unwrap_err()
    }

    #[test]
    fn the_catalogue_holds_together() {
        let c = catalog();
        let groups: Vec<_> = c.groups.iter().map(|g| g.id.as_str()).collect();
        let controls: Vec<_> = c.controls.iter().map(|x| x.id.as_str()).collect();
        let mut kinds = BTreeSet::new();
        for b in &c.blocks {
            assert!(kinds.insert(b.kind.as_str()), "{} twice", b.kind);
            assert!(groups.contains(&b.group.as_str()), "group of {}", b.kind);
            for a in &b.adds {
                assert!(controls.contains(&a.as_str()), "{} adds {a}", b.kind);
            }
        }
        assert_eq!(c.blocks.iter().filter(|b| b.group == "plugin").count(), 10);
        for t in &c.tests {
            assert!(t.stopped_by.iter().all(|s| controls.contains(&s.as_str())), "{}", t.id);
            assert!(c.block(&t.fix).is_some(), "{}", t.id);
            // The fix must really put one of the stopping controls in place.
            assert!(c.block(&t.fix).unwrap().adds.iter().any(|a| t.stopped_by.contains(a)), "{}", t.id);
            assert!(t.fault.as_deref().is_none_or(|f| ALLOWED_FAULTS.contains(&f)), "{}", t.id);
            for asked in t.skip_if_no.iter().chain(&t.only_if_yes) {
                assert!(c.questions.iter().any(|q| &q.id == asked), "{} asks {asked}", t.id);
            }
        }
        for q in &c.questions {
            assert!(q.adds.iter().all(|k| c.block(k).is_some()), "{}", q.id);
        }
        assert_eq!(c.starters.len(), STARTERS.len());
        assert!(c.starters.iter().all(|s| STARTERS.iter().any(|(id, _)| id == s)));
    }

    #[test]
    fn every_starter_is_valid_and_has_no_hole() {
        for id in &catalog().starters {
            let p = open_starter(id).unwrap();
            geo_charter::validate_charter(&compile(&p)).unwrap_or_else(|e| panic!("{id}: {e}"));
            let holes: Vec<_> = problems(&p).into_iter().filter(|x| x.level == Level::Fix).map(|x| x.text).collect();
            assert!(holes.is_empty(), "{id}: {holes:?}");
            assert!(tests(&p).iter().all(|t| t.status != Status::Through), "{id}");
            // Writing and reading it back changes nothing.
            assert_eq!(parse(&file_bytes(&p).unwrap()).unwrap(), p, "{id}");
        }
        let p = open_starter("shop-returns").unwrap();
        assert_eq!(p.charter.as_ref().unwrap().title, p.name);
        assert_eq!(p.charter.as_ref().unwrap().action.description, p.purpose);
    }

    #[test]
    fn what_a_person_emptied_stays_empty_and_what_is_missing_is_filled() {
        let mut p = small();
        assert_eq!(p.blocks[1].title.as_deref(), Some("Hide passwords and names"));
        assert!(!p.blocks[1].rules.as_ref().unwrap().stopped.is_empty());
        p.blocks[1].title = Some(String::new());
        p.blocks[1].rules = Some(Rules::default());
        let back = parse(&file_bytes(&p).unwrap()).unwrap();
        assert_eq!(back.blocks[1].title.as_deref(), Some(""));
        assert_eq!(back.blocks[1].rules, Some(Rules::default()));
    }

    #[test]
    fn a_project_outside_the_limits_is_refused_in_a_sentence() {
        assert!(refusal(|p| p.blocks[0].id = "Mail".into()).contains("id"));
        assert!(refusal(|p| p.blocks[0].id = "hide".into()).contains("id of its own"));
        assert!(refusal(|p| p.blocks[0].kind = "source.nothing".into()).contains("kind"));
        assert!(refusal(|p| p.blocks[0].x = 20_001.0).contains("off the board"));
        assert!(refusal(|p| p.blocks[0].y = f64::NAN).contains("off the board"));
        assert!(refusal(|p| p.blocks[1].line = Some("gone".into())).contains("line that does not exist"));
        assert!(refusal(|p| p.wires.push(p.wires[0].clone())).contains("two wires"));
        assert!(refusal(|p| p.wires[0].to = "mail".into()).contains("itself"));
        assert!(refusal(|p| p.wires[0].to = "gone".into()).contains("does not exist"));
        assert!(refusal(|p| p.fields.push("x".into())).contains("one field more"));
        assert!(refusal(|p| p.blocks[2].title = Some("x".repeat(81))).contains("title"));
        assert!(refusal(|p| p.blocks[2].note = Some("x".repeat(401))).contains("note"));
        assert!(refusal(|p| p.blocks[2].rules.as_mut().unwrap().ahead.push("x".repeat(401))).contains("rules"));
        assert!(refusal(|p| p.charter.as_mut().unwrap().autonomy.allow.push("x".repeat(401))).contains("rules"));
        let many = refusal(|p| {
            for i in 0..200 {
                let mut b = p.blocks[2].clone();
                b.id = format!("b{i}");
                p.blocks.push(b);
            }
        });
        assert!(many.contains("200 blocks"));
        let high = refusal(|p| p.blocks[2].limits.as_mut().unwrap()[0].value = 100_001.0);
        assert!(high.starts_with("The block “AI agent” has a limit that is too high"), "{high}");
        let low = refusal(|p| p.blocks[2].limits.as_mut().unwrap()[0].value = -1.0);
        assert!(low.contains("too low"));
        // An unknown field is refused, not dropped.
        let mut v = serde_json::to_value(small()).unwrap();
        v["blocks"][0]["colour"] = "red".into();
        assert!(parse(&serde_json::to_vec(&v).unwrap()).unwrap_err().contains("colour"));
    }

    #[test]
    fn a_new_board_lets_nothing_through_whatever_it_reads_and_writes() {
        let of = |group: &str| {
            catalog().blocks.iter().filter(|b| b.group == group).map(|b| b.kind.clone()).collect::<Vec<_>>()
        };
        let (sources, results) = (of("source"), of("result"));
        let mut asked = vec![(vec![], vec![]), (sources.clone(), results.clone())];
        for s in &sources {
            for r in &results {
                asked.push((vec![s.clone()], vec![r.clone()]));
            }
        }
        for (reads, results) in asked {
            let req = NewProject { name: "My thing".into(), reads, results, ..NewProject::default() };
            let p = new_project(&req).unwrap();
            let holes: Vec<_> = problems(&p).into_iter().filter(|x| x.level == Level::Fix).map(|x| x.text).collect();
            assert!(holes.is_empty(), "{:?} {:?}: {holes:?}", req.reads, req.results);
            geo_charter::validate_charter(&compile(&p)).unwrap();
        }
        let p = new_project(&NewProject { name: "A".into(), ..NewProject::default() }).unwrap();
        assert!(p.block("documents").is_some() && p.block("report").is_some() && p.block("expert").is_some());
        assert!(new_project(&NewProject::default()).is_err());
        let wrong = NewProject { name: "n".into(), reads: vec!["out.report".into()], ..NewProject::default() };
        assert!(new_project(&wrong).is_err());
    }

    #[test]
    fn a_board_around_a_charter_keeps_it_as_the_base() {
        let base = charter_for_domain("devfactory");
        let p = from_charter(base.clone()).unwrap();
        assert_eq!(p.charter, Some(base.clone()));
        assert_eq!(p.name, base.title);
        let c = compile(&p);
        assert!(base.autonomy.forbid.iter().all(|r| c.autonomy.forbid.contains(r)));
        // Fields that the base already redacted are not lost when a block adds its own.
        assert!(c.modules.privacy.unwrap().redact_fields.contains(&"env_secret".to_string()));
    }

    #[test]
    fn the_charter_takes_rules_in_reading_order_once_and_the_modules_from_the_blocks() {
        let mut p = small();
        p.charter.as_mut().unwrap().autonomy.allow = vec!["  Base rule ".into()];
        p.charter.as_mut().unwrap().modules = CharterModules::default();
        p.blocks[2].rules.as_mut().unwrap().ahead = vec!["BASE RULE".into(), "From the AI".into()];
        p.blocks[1].rules.as_mut().unwrap().ahead = vec!["From the line".into()];
        let c = compile(&p);
        assert_eq!(c.autonomy.allow, ["Base rule", "From the line", "From the AI"]);
        assert!(c.modules.privacy.as_ref().unwrap().block_secret_egress.unwrap());
        assert_eq!(c.modules.privacy.unwrap().redact_fields, REDACT_FIELDS);
        assert!(c.modules.memory.is_none() && c.modules.signing.is_none());

        // A control that is switched off is not claimed.
        p.blocks[1].off = vec!["hide".into()];
        assert!(compile(&p).modules.privacy.is_none());

        let memory = place("memory.store", &mut BTreeSet::new(), 2, 200.0, None);
        let record = place("trust.record", &mut BTreeSet::new(), 4, 200.0, None);
        p.blocks.extend([memory, record]);
        let mut p = accept(p).unwrap();
        p.blocks[3].limits.as_mut().unwrap()[0].value = 7.0;
        p.blocks[3].choices.as_mut().unwrap().insert("scope".into(), "task_scoped".into());
        let c = compile(&p);
        let m = c.modules.memory.unwrap();
        assert_eq!((m.scope.as_deref(), m.max_retention_days), (Some("task_scoped"), Some(7)));
        assert_eq!(m.provenance_required, Some(true));
        assert_eq!(c.modules.signing.unwrap().suite.as_deref(), Some("ed25519"));
        assert!(c.tests.required_faults.iter().all(|f| ALLOWED_FAULTS.contains(&f.as_str())));
    }

    #[test]
    fn an_edited_charter_comes_back_without_what_the_blocks_supply() {
        for id in &catalog().starters {
            let mut p = open_starter(id).unwrap();
            let before = compile(&p);
            import_charter(&mut p, &before.to_yaml().unwrap()).unwrap();
            let after = compile(&p);
            assert_eq!(after.modules, before.modules, "{id}");
            assert_eq!(after.autonomy.allow.len(), before.autonomy.allow.len(), "{id}");
            assert_eq!(after.autonomy.forbid.len(), before.autonomy.forbid.len(), "{id}");
        }
        // After a round trip, taking the block away still takes its rule and its claim away.
        let mut p = small();
        p.charter.as_mut().unwrap().modules = CharterModules::default();
        let mut edited = compile(&p);
        edited.autonomy.require_human.push("A rule written by hand".into());
        import_charter(&mut p, &edited.to_yaml().unwrap()).unwrap();
        p.blocks.remove(1);
        let c = compile(&p);
        assert!(c.modules.privacy.is_none());
        assert!(!c.autonomy.forbid.iter().any(|r| r.contains("a password or a key")));
        assert!(c.autonomy.require_human.contains(&"A rule written by hand".to_string()));
        let wrong = import_charter(&mut p, "spec: geometer.charter/1\nnonsense: 1\n").unwrap_err();
        assert!(wrong.contains("nonsense") || wrong.contains("missing field"), "{wrong}");
    }

    #[test]
    fn saving_keeps_what_somebody_else_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| dir.path().join(name);
        let read = |name: &str| fs::read_to_string(file(name)).unwrap();
        let p = small();

        fs::write(file(CHARTER_FILE), "# written by hand\n").unwrap();
        let saved = save(dir.path(), &p, None).unwrap();
        assert!(saved.charter_refused.is_none());
        assert_eq!(read("geometer.charter.yaml.bak"), "# written by hand\n");
        assert!(read(PROJECT_FILE).ends_with("}\n"));
        assert_eq!(parse_charter_str(&read(CHARTER_FILE)).unwrap(), compile(&p));

        // Saving again, and saving a change, makes no copy of Studio's own files.
        let mut changed = p.clone();
        changed.blocks[2].rules.as_mut().unwrap().waits.push("Something new".into());
        let saved = save(dir.path(), &changed, Some(&saved.project_bytes)).unwrap();
        assert!(!file("geometer.project.json.bak").exists());
        assert!(!file("geometer.charter.yaml.bak.2").exists());

        // A comment added by hand is kept, and the first copy is not written over.
        let commented = format!("# why\n{}", read(CHARTER_FILE));
        fs::write(file(CHARTER_FILE), &commented).unwrap();
        save(dir.path(), &changed, Some(&saved.project_bytes)).unwrap();
        assert_eq!(read("geometer.charter.yaml.bak.2"), commented);
        assert_eq!(read("geometer.charter.yaml.bak"), "# written by hand\n");

        // Another project than the one in the folder: the old file is kept.
        let old = read(PROJECT_FILE);
        save(dir.path(), &p, None).unwrap();
        assert_eq!(read("geometer.project.json.bak"), old);
        assert!(fs::read_dir(dir.path()).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));

        // A Charter that is not valid never replaces a good one.
        let good = read(CHARTER_FILE);
        let mut empty = p.clone();
        empty.charter.as_mut().unwrap().autonomy.forbid.clear();
        for b in &mut empty.blocks {
            b.rules = Some(Rules::default());
        }
        let refused = save(dir.path(), &empty, None).unwrap().charter_refused.unwrap();
        assert!(refused.contains("forbid"), "{refused}");
        assert_eq!(read(CHARTER_FILE), good);
    }

    #[test]
    fn a_broken_project_file_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(load(dir.path()), Loaded::Absent));
        fs::write(dir.path().join(PROJECT_FILE), "{ half").unwrap();
        assert!(matches!(load(dir.path()), Loaded::Broken(why) if why.contains("was not opened")));
    }
}
