//! Model proposals (plan R8b, architecture §9.2 source 5 and §12), the pure
//! half: the bounded prompt a model is shown and the parser that turns its
//! answer into ordinary [`Proposal`]s. No model is called here (the host
//! calls one through the `geo-models` boundary under a budget).
//!
//! The model sees the project's catalog (tables, columns and types, tool
//! operations), the rules the deterministic sources already found, and
//! numbered excerpts of tests, documentation, code and schema. It may only
//! answer with rule families the pipeline checks, naming only declared
//! tables, columns and operations, and must cite the excerpt lines it read
//! the rule from. The parser validates shape and citations; [`super::compile`]
//! then validates types and bindings exactly as for every other source, so a
//! model proposal is either a candidate like any other (basis
//! `model_proposal`, intent `candidate_rule`) or a counted rejection. Nothing
//! here decides that a proposal is true, and nothing activates one.
//!
//! Prompt lessons ported from the SDK proposer (provenance/ports/
//! sdk-proposer-prompt.json): state each family's JSON shape exactly, list
//! the only names allowed, require line citations and drop citations to
//! lines that were not shown, allow "none", and ask for JSON only.

use super::*;
use geo_contracts::json::Json as J;

fn field<'a>(v: &'a J, k: &str) -> &'a J {
    static NULL: J = J::Null;
    match v {
        J::Obj(m) => m.get(k).unwrap_or(&NULL),
        _ => &NULL,
    }
}

fn text_of(v: &J) -> Option<&str> {
    match v {
        J::Str(s) => Some(s),
        _ => None,
    }
}

fn list_of(v: &J) -> Option<&Vec<J>> {
    match v {
        J::Arr(xs) => Some(xs),
        _ => None,
    }
}

fn count_of(v: &J) -> Option<u64> {
    match v {
        J::Num(n) => n.parse().ok(),
        _ => None,
    }
}

fn shown(v: &J) -> String {
    String::from_utf8_lossy(&geo_contracts::json::to_canonical(v)).into_owned()
}

/// Version of the prompt and parser; part of every persisted output's key.
/// r8b-prompt-1 was tried once on the development fixture only (the model
/// wrote bare table names); prompt-2 adds the NAMES line and offers only
/// families the project can bind. Frozen before the evaluation runs.
pub const PROMPT_VERSION: &str = "r8b-prompt-2";
/// Proposals read from one answer; the rest are noted, not read.
pub const MAX_PROPOSALS: usize = 12;

/// One excerpt shown to the model: a file (bounded) and why it was chosen.
#[derive(Debug, Clone, PartialEq)]
pub struct Excerpt {
    pub path: String,
    /// `test`, `doc`, `code`, `api` or `schema`.
    pub kind: String,
    pub text: String,
}

impl Excerpt {
    fn lines(&self) -> Vec<&str> {
        self.text.lines().collect()
    }
}

fn kind_rank(k: &str) -> u8 {
    match k {
        "test" => 0,
        "doc" => 1,
        "code" => 2,
        "api" => 3,
        _ => 4,
    }
}

/// Choose excerpts deterministically: intent-bearing kinds first (tests,
/// documentation, code, API, schema), in the given order within a kind; each file cut to whole
/// lines within `max_file_chars`, all within `max_total_chars`. Returns the
/// excerpts and notes naming what was cut or left out.
pub fn select(
    mut files: Vec<(String, String, String)>,
    max_files: usize,
    max_file_chars: usize,
    max_total_chars: usize,
) -> (Vec<Excerpt>, Vec<String>) {
    // Stable by kind: within a kind the caller's order (e.g. relevance) is kept.
    files.sort_by_key(|f| kind_rank(&f.1));
    let (mut out, mut notes, mut total) = (vec![], vec![], 0usize);
    for (path, kind, text) in files {
        if out.len() >= max_files {
            notes.push(format!("{path}: not shown to the model (file limit {max_files})"));
            continue;
        }
        let mut kept = String::new();
        for line in text.lines() {
            if kept.len() + line.len() + 1 > max_file_chars || total + kept.len() + line.len() + 1 > max_total_chars {
                notes.push(format!("{path}: cut to {} lines for the model's prompt budget", kept.lines().count()));
                break;
            }
            kept.push_str(line);
            kept.push('\n');
        }
        if kept.is_empty() {
            notes.push(format!("{path}: not shown to the model (prompt budget)"));
            continue;
        }
        total += kept.len();
        out.push(Excerpt { path, kind, text: kept });
    }
    (out, notes)
}

fn catalog_text(cat: &Catalog) -> String {
    let mut out = String::new();
    for (svc, s) in &cat.stores {
        for (t, table) in &s.tables {
            let cols: Vec<String> = table
                .order
                .iter()
                .filter_map(|c| table.columns.get(c).map(|col| (c, col)))
                .map(|(c, col)| {
                    let mut d = format!("{c} {}", col.ty.name());
                    if let ColType::Enum(_, labels) = &col.ty {
                        d = format!("{c} enum({})", labels.join("|"));
                    }
                    if !col.nullable {
                        d.push_str(" not null");
                    }
                    if table.primary.contains(c) {
                        d.push_str(" primary key");
                    }
                    d
                })
                .collect();
            out.push_str(&format!("  table {svc}.{t}: {}\n", cols.join(", ")));
        }
    }
    for c in &cat.tools {
        let class = match c.effect_class {
            EffectClass::Read => "read",
            EffectClass::Effect => "effect",
            EffectClass::Unknown => "unknown",
        };
        out.push_str(&format!("  tool operation {}.{} ({class})\n", c.tool, c.operation));
    }
    if out.is_empty() {
        out.push_str("  (nothing declared)\n");
    }
    out
}

fn numbered(text: &str) -> String {
    text.lines().enumerate().map(|(i, l)| format!("{:>4}| {l}\n", i + 1)).collect()
}

/// The system and user prompts for one project. `known` are descriptions
/// of the candidates deterministic sources already produced.
pub fn prompt(cat: &Catalog, known: &[String], excerpts: &[Excerpt]) -> (String, String) {
    let tables: Vec<String> =
        cat.stores.iter().flat_map(|(svc, s)| s.tables.keys().map(move |t| format!("{svc}.{t}"))).collect();
    let ops: Vec<String> = cat.tools.iter().map(|c| format!("{}.{}", c.tool, c.operation)).collect();
    let mut system = vec![
        "You propose candidate business rules for an application, as JSON. Every rule you propose is checked later",
        "against the declared schema and executions; you do not decide whether a rule is true, and you must not invent",
        "names. Use ONLY the tables, columns and tool operations listed under CATALOG, spelled exactly as listed:",
        "a table is always written with its service prefix, as in the NAMES line (never a bare table name).",
        "Allowed rule shapes (one JSON object each):",
    ];
    // Only families the project can bind are offered.
    if !tables.is_empty() {
        system.extend([
            r#"  {"family": "not_null", "table": T, "column": C}                       -- C is never null in T"#,
            r#"  {"family": "value_domain", "table": T, "column": C, "allowed": [v, ...]}  -- C only takes these values"#,
            r#"  {"family": "unique_key", "table": T, "columns": [C, ...]}                -- no two rows share these values"#,
            r#"  {"family": "reference", "table": T, "columns": [C], "target_table": T2, "target_columns": [C2]}  -- C refers to an existing T2 row"#,
            r#"  {"family": "numeric_bound", "table": T, "column": C, "min": n or null, "max": n or null}  -- inclusive bounds"#,
        ]);
    }
    if !ops.is_empty() {
        system.push(
            r#"  {"family": "at_most_once_effect", "tool": TOOL, "operation": OP}      -- one committed effect per business intent"#,
        );
    }
    system.extend([
        "Ground every rule in the EXCERPTS: cite the lines that state or imply it, as",
        r#"  "citations": [{"path": P, "start_line": N, "end_line": M}]"#,
        "using the line numbers shown. Prefer rules a test, a document or an explicit check in code states; a rule that",
        "only restates the schema is already KNOWN and must not be repeated. Give at most 8 rules, and none if nothing",
        "supports one. Answer with JSON only:",
        r#"  {"proposals": [{"family": ..., ..., "citations": [...], "rationale": "one sentence"}]}"#,
    ]);
    let system = system.join("\n");
    let mut user = String::new();
    user.push_str("CATALOG\n");
    user.push_str(&catalog_text(cat));
    if !tables.is_empty() {
        user.push_str(&format!("NAMES tables: {}\n", tables.join(", ")));
    }
    if !ops.is_empty() {
        user.push_str(&format!("NAMES tool operations (tool.operation): {}\n", ops.join(", ")));
    }
    user.push_str("KNOWN (already proposed from the schema, API description, tool contracts and tests)\n");
    if known.is_empty() {
        user.push_str("  (none)\n");
    }
    for k in known {
        user.push_str(&format!("  {k}\n"));
    }
    user.push_str("EXCERPTS\n");
    for e in excerpts {
        user.push_str(&format!("=== {} ({}) ===\n{}", e.path, e.kind, numbered(&e.text)));
    }
    (system, user)
}

/// What one model answer yielded.
#[derive(Debug, Clone, Default)]
pub struct Parsed {
    pub found: Found,
    /// The answer could not be read as the requested JSON (why).
    pub invalid_output: Option<String>,
    /// Proposal objects read from the answer.
    pub read: usize,
}

fn value(v: &J) -> Option<Value> {
    Some(match v {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(*b),
        J::Str(s) => Value::Str(s.clone()),
        J::Num(t) => {
            if t.contains(['e', 'E']) {
                return None;
            }
            canonical_number(&if t.contains('.') { Value::Dec(t.clone()) } else { Value::Int(t.clone()) })
        }
        _ => return None,
    })
}

/// A bound: a number, or a string holding one.
fn number(v: &J) -> Option<Option<Value>> {
    match v {
        J::Null => Some(None),
        J::Str(s) => match geo_contracts::json::parse(s.as_bytes()).ok()? {
            n @ J::Num(_) => value(&n).map(Some),
            _ => None,
        },
        J::Num(_) => value(v).map(Some),
        _ => None,
    }
}

fn strings(v: &J) -> Option<Vec<String>> {
    list_of(v)?.iter().map(|x| text_of(x).map(str::to_string)).collect()
}

/// The typed rule a proposal object states, or why it states none.
fn body(p: &J) -> Result<RuleBody, String> {
    let s = |k: &str| text_of(field(p, k)).map(str::to_string).ok_or_else(|| format!("missing string field {k}"));
    let list = |k: &str| strings(field(p, k)).ok_or_else(|| format!("missing list field {k}"));
    let fam = s("family")?;
    Ok(match fam.as_str() {
        "not_null" => RuleBody::NotNull { ns: s("table")?, column: s("column")? },
        "value_domain" => RuleBody::ValueDomain {
            ns: s("table")?,
            column: s("column")?,
            allowed: list_of(field(p, "allowed"))
                .ok_or("missing list field allowed")?
                .iter()
                .map(|x| value(x).ok_or_else(|| format!("{} is not a scalar value", shown(x))))
                .collect::<Result<_, _>>()?,
        },
        "unique_key" => RuleBody::UniqueKey { ns: s("table")?, columns: list("columns")? },
        "reference" => RuleBody::Reference {
            ns: s("table")?,
            columns: list("columns")?,
            target_ns: s("target_table")?,
            target_columns: list("target_columns")?,
        },
        "numeric_bound" => RuleBody::NumericBound {
            ns: s("table")?,
            column: s("column")?,
            min: number(field(p, "min")).ok_or("min is not a number")?,
            max: number(field(p, "max")).ok_or("max is not a number")?,
        },
        "at_most_once_effect" => RuleBody::AtMostOnceEffect {
            tool: Id::new(s("tool")?).map_err(|e| format!("tool: {e}"))?,
            operation: s("operation")?,
        },
        other => return Err(format!("{other} is not a rule family the pipeline checks")),
    })
}

/// Read one model answer. Proposals with a valid shape and at least one
/// valid citation become [`Proposal`]s (to be validated by [`compile`]);
/// the others become rejections with the model as their analyzer.
pub fn parse(text: &str, excerpts: &[Excerpt], analyzer: &str) -> Parsed {
    let mut out = Parsed::default();
    // Tolerate a fenced block or text around one JSON object.
    let (a, b) = (text.find('{'), text.rfind('}'));
    let doc = match (a, b) {
        (Some(a), Some(b)) if b > a => geo_contracts::json::parse(&text.as_bytes()[a..=b]).ok(),
        _ => None,
    };
    let Some(items) = doc.as_ref().and_then(|d| list_of(field(d, "proposals"))) else {
        out.invalid_output = Some(match doc {
            Some(_) => "the answer has no \"proposals\" list".into(),
            None => format!("the answer is not JSON: {:?}", text.chars().take(120).collect::<String>()),
        });
        return out;
    };
    if items.len() > MAX_PROPOSALS {
        out.found.notes.push(format!("model answer: {} proposals, only the first {MAX_PROPOSALS} read", items.len()));
    }
    for p in items.iter().take(MAX_PROPOSALS) {
        out.read += 1;
        // Citations: only lines of excerpts the model was shown.
        let cites: Vec<(String, u32, u32)> = list_of(field(p, "citations"))
            .into_iter()
            .flatten()
            .filter_map(|c| {
                let path = text_of(field(c, "path"))?;
                let (s, e) =
                    (count_of(field(c, "start_line"))? as u32, count_of(field(c, "end_line")).unwrap_or(0) as u32);
                let e = e.max(s);
                let ex = excerpts.iter().find(|x| x.path == path)?;
                (s >= 1 && (e as usize) <= ex.lines().len()).then(|| (path.to_string(), s, e))
            })
            .collect();
        let cited_text = cites
            .first()
            .and_then(|(path, s, e)| {
                let ex = excerpts.iter().find(|x| &x.path == path)?;
                Some(
                    ex.lines()[(*s as usize - 1)..(*e as usize)].iter().map(|l| l.trim()).collect::<Vec<_>>().join(" "),
                )
            })
            .unwrap_or_default();
        let rationale = text_of(field(p, "rationale")).unwrap_or("").chars().take(200).collect::<String>();
        let excerpt = format!(
            "{}{}",
            cited_text.chars().take(300).collect::<String>(),
            if rationale.is_empty() { String::new() } else { format!(" | model rationale: {rationale}") }
        );
        let src = match cites.first() {
            Some((path, s, _)) => source(path, Some(*s), analyzer, RuleBasis::ModelProposal, excerpt),
            None => source("model-output", None, analyzer, RuleBasis::ModelProposal, excerpt),
        };
        match body(p) {
            Err(e) => {
                let subject = text_of(field(p, "family")).unwrap_or("?").to_string();
                let class = if e.contains("not a rule family") {
                    RejectionClass::UnsupportedSemantics
                } else {
                    RejectionClass::TypeMismatch
                };
                out.found.reject(src, class, subject, e);
            }
            Ok(b) if cites.is_empty() => {
                out.found.reject(
                    src,
                    RejectionClass::Unbound,
                    describe(&b),
                    "cites no line of the excerpts it was shown (an uncited model proposal is not proposed)",
                );
            }
            Ok(b) => out.found.proposals.push(Proposal::new(b, vec![], src)),
        }
    }
    out
}

/// Whether every source of a candidate is a model proposal (its yield is
/// the model's alone).
pub fn model_only(c: &RuleCandidate) -> bool {
    !c.sources.is_empty() && c.sources.iter().all(|s| s.basis == RuleBasis::ModelProposal)
}
