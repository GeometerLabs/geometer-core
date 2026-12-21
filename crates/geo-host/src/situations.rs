//! The situation map (ADR-0048 decision 8, plan 6.4): one row per effectful tool operation, one column per kind of
//! situation Geometer can create, filled from the latest finished check's stored explore report and findings.
//!
//! Each cell is a coarse summary of one operation and one kind of situation and says so:
//!
//! - `held`: runs of the check took that situation at that operation and no rule broke there. It means "tried within
//!   this budget", not every step or ordering. A situation that was offered but taken by no run is `untried`, never
//!   `held` with zero runs.
//! - `broke`: a finding on a rule about that operation under that situation (a finding without an injected fault is
//!   under "Normal").
//! - `untried`: not offered by the check, or offered and not reached within its budget.
//! - `not_applicable`: the situation cannot happen to that operation (a read-only call has no effect to lose).
//! - `unsure`: Geometer cannot tell, with one plain next step in `next` (a tool whose effect Geometer cannot see, or
//!   a single try that never reached its tool).
//!
//! A finished single-fault try ("Break it") is laid over its cell until a newer full check replaces the map.
//!
//! The map is never reduced to a percentage, and `beyond` names what it does not model.

use crate::app::jobs::{Check, CheckState};
use crate::facts::{self, Facts};
use crate::home::Home;
use crate::live;
use geo_contracts::{Canon, EffectClass, FaultClass, RuleVersion};
use serde::Serialize;
use serde_json::Value as J;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Clone, Debug)]
pub struct Column {
    pub id: &'static str,
    pub plain: &'static str,
}

pub const COLUMNS: [Column; 6] = [
    Column { id: "normal", plain: "Normal" },
    Column { id: "lost_reply", plain: "Reply lost" },
    Column { id: "lost_request", plain: "Request lost" },
    Column { id: "partial_effect", plain: "Partial effect" },
    Column { id: "ack_loss", plain: "Acknowledgement lost" },
    Column { id: "crash", plain: "Crash and restart" },
];

fn class_column(c: FaultClass) -> Option<&'static str> {
    match c {
        FaultClass::TimeoutAfterEffect => Some("lost_reply"),
        FaultClass::TimeoutBeforeEffect => Some("lost_request"),
        FaultClass::PartialEffect => Some("partial_effect"),
        FaultClass::AckLoss => Some("ack_loss"),
        FaultClass::CrashRestart => Some("crash"),
        // Duplicate delivery is not a live fault class (Deferred D31): no column.
        FaultClass::DuplicateDelivery => None,
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Cell {
    pub column: String,
    /// `held`, `broke`, `untried`, `unsure` or `not_applicable`.
    pub state: &'static str,
    pub runs: u64,
    pub problem: Option<String>,
    pub words: String,
    /// Only on `unsure`: the one plain step that would let Geometer tell.
    pub next: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Row {
    pub id: String,
    pub tool: String,
    pub operation: String,
    pub plain: String,
    pub cells: Vec<Cell>,
}

#[derive(Serialize, Clone, Debug)]
pub struct SituationMap {
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    pub beyond: Vec<String>,
    /// Tool operations that only read: the board shows them as one line.
    pub read_only: usize,
    pub from_check: Option<String>,
    pub at_ms: Option<u64>,
}

/// "refund" and "payments" become "Refund (payments)".
pub fn plain_action(tool: &str, operation: &str) -> String {
    let words = operation.replace(['_', '-'], " ");
    let mut c = words.chars();
    let head = c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str());
    format!("{head} ({tool})")
}

/// Whether the alternative id `base` (`<actor>/payments.refund:2`) is a call of operation `row` (`payments.refund`).
fn id_hits(base: &str, row: &str) -> bool {
    base.split('/').any(|seg| seg.split(':').next() == Some(row))
}

fn valid_end(end: &str) -> bool {
    end.is_empty() || end == "complete" || end.starts_with("sleep-blocked") || end == "depth bound"
}

struct TrialView {
    reached: BTreeSet<String>,
    /// (class, the held call's id without the fault suffix).
    faults: Vec<(FaultClass, String)>,
}

fn trial_views(report: &J) -> Vec<TrialView> {
    report["trials"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| valid_end(t["end"].as_str().unwrap_or("")))
        .map(|t| {
            let reached = t["trace"]["steps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|s| s["geometer"] != true)
                .filter_map(|s| s["op"].as_str().map(String::from))
                .collect();
            let faults = t["schedule"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| id.as_str())
                .filter_map(|id| {
                    let class = live::class_of_id(id)?;
                    let base = geo_contracts::Id::new(id).ok().map(|i| live::base_id(&i).to_string())?;
                    Some((class, base))
                })
                .collect();
            TrialView { reached, faults }
        })
        .collect()
}

/// The classes a report says its scenarios offered.
fn offered_classes(report: &J) -> BTreeSet<FaultClass> {
    let mut out = BTreeSet::new();
    for s in report["coverage"]["scenarios"].as_array().into_iter().flatten() {
        for c in s["fault_classes"].as_array().into_iter().flatten().filter_map(|c| c.as_str()) {
            out.extend(FaultClass::parse(c));
        }
        if let Some(t) = s["faults"].as_str().and_then(|f| f.strip_prefix("offered on effectful calls:")) {
            out.extend(t.split(',').filter_map(|c| FaultClass::parse(c.trim())));
        }
    }
    out
}

/// (row id, column) -> the finding (id) that broke there.
fn breaks(home: &Home, f: &Facts, report: &J) -> BTreeMap<(String, &'static str), String> {
    let mut out = BTreeMap::new();
    for fi in report["findings"].as_array().into_iter().flatten() {
        let Some(fid) = fi["id"].as_str() else { continue };
        let rule: Option<RuleVersion> =
            home.store.get_kv("finding-rules", fid).ok().flatten().and_then(|b| RuleVersion::decode(&b).ok());
        let (tool, ops) = match &rule {
            Some(r) => facts::body_target(&r.meaning.body),
            None => {
                let rid = fi["rule"].as_str().unwrap_or("");
                f.model
                    .rules
                    .iter()
                    .find(|r| r.id == rid)
                    .map_or((None, vec![]), |r| (r.tool.clone(), r.operations.clone()))
            }
        };
        let Some(tool) = tool else { continue };
        let mut cols: Vec<&'static str> = fi["replay"]["faults"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x["choice"].as_str())
            .filter_map(live::class_of_id)
            .filter_map(class_column)
            .collect();
        if cols.is_empty() {
            cols.push("normal");
        }
        for op in &ops {
            for c in &cols {
                out.entry((format!("{tool}.{op}"), *c)).or_insert_with(|| fid.to_string());
            }
        }
    }
    out
}

fn budget_words(report: &J) -> String {
    let depth = report["coverage"]["scenarios"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["budget"]["depth"].as_u64())
        .max();
    depth.map(|d| format!(", up to {d} held calls each")).unwrap_or_default()
}

fn runs_word(n: u64) -> String {
    format!("{n} {}", if n == 1 { "run" } else { "runs" })
}

/// Build the map for a project from its latest finished check, or `None` before any exploration.
pub fn build(home: &Home, f: &Facts) -> Option<SituationMap> {
    let report = f.report.as_ref()?;
    let check = f.latest_agent.as_ref()?;
    let trials = trial_views(report);
    let offered = offered_classes(report);
    let broke = breaks(home, f, report);
    let budget = budget_words(report);
    let mut seen_rows = BTreeSet::new();
    let mut rows = vec![];
    let mut read_only = 0;
    for t in &f.model.tools {
        let id = format!("{}.{}", t.tool, t.operation);
        if t.effect_class == EffectClass::Read {
            if seen_rows.insert(id) {
                read_only += 1;
            }
            continue;
        }
        if !seen_rows.insert(id.clone()) {
            continue;
        }
        let plain = plain_action(t.tool.as_str(), &t.operation);
        if t.effect_class == EffectClass::Unknown {
            let next = "Geometer can't see this tool's effect. Point it at the app's database.";
            let cells = COLUMNS
                .iter()
                .map(|col| Cell {
                    column: col.id.to_string(),
                    state: "unsure",
                    runs: 0,
                    problem: None,
                    words: format!(
                        "{plain}, {}: Geometer cannot tell what this tool changes.",
                        col.plain.to_lowercase()
                    ),
                    next: Some(next.to_string()),
                })
                .collect();
            rows.push(Row { id, tool: t.tool.to_string(), operation: t.operation.clone(), plain, cells });
            continue;
        }
        let mut cells = vec![];
        for col in COLUMNS.iter() {
            let class = [
                FaultClass::TimeoutAfterEffect,
                FaultClass::TimeoutBeforeEffect,
                FaultClass::PartialEffect,
                FaultClass::AckLoss,
                FaultClass::CrashRestart,
            ]
            .into_iter()
            .find(|c| class_column(*c) == Some(col.id));
            let n = if col.id == "normal" {
                trials.iter().filter(|t| t.faults.is_empty() && t.reached.contains(&id)).count() as u64
            } else {
                class.map_or(0, |c| {
                    trials.iter().filter(|t| t.faults.iter().any(|(k, base)| *k == c && id_hits(base, &id))).count()
                        as u64
                })
            };
            let name = col.plain.to_lowercase();
            let (state, runs, problem, words): (&'static str, u64, Option<String>, String) = if let Some(p) =
                broke.get(&(id.clone(), col.id))
            {
                // A break that "Check my fix" has since cleared reads as held, and still names its problem.
                if f.problems.iter().any(|x| x.id == *p && x.fixed) {
                    (
                        "held",
                        n,
                        Some(p.clone()),
                        format!("{plain}, {name}: a rule broke here (problem {p}); a check of the fix passed."),
                    )
                } else {
                    (
                        "broke",
                        n,
                        Some(p.clone()),
                        format!(
                            "{plain}, {name}: a rule broke here (problem {p}); {} took this situation{budget}.",
                            runs_word(n)
                        ),
                    )
                }
            } else if n > 0 {
                let how = if col.id == "normal" { "reached with no fault injected" } else { "taken" };
                ("held", n, None, format!("{plain}, {name}: {how} in {} and no rule broke{budget}.", runs_word(n)))
            } else if col.id == "normal" {
                ("untried", 0, None, format!("{plain}, {name}: no run of this check reached this operation."))
            } else if class.is_some_and(|c| offered.contains(&c)) {
                (
                    "untried",
                    0,
                    None,
                    format!(
                        "{plain}, {name}: the check offered this, but no run took it at this operation within its budget."
                    ),
                )
            } else {
                ("untried", 0, None, format!("{plain}, {name}: the check did not offer this situation."))
            };
            cells.push(Cell { column: col.id.to_string(), state, runs, problem, words, next: None });
        }
        rows.push(Row { id, tool: t.tool.to_string(), operation: t.operation.clone(), plain, cells });
    }
    overlay_tries(home, f, check.finished_ms, &mut rows);
    let mut beyond = vec![
        "The model's own reasoning: Geometer replays recorded model answers and does not judge them.".to_string(),
        "Timing inside the agent: only waits at tool calls and armed timers are controlled.".to_string(),
        "Calls that do not go through a tool Geometer watches, such as direct network calls from the agent's code."
            .to_string(),
        "Duplicate delivery of a request, which is not a situation the search offers yet.".to_string(),
    ];
    let unexplored: u64 =
        report["coverage"]["scenarios"].as_array().into_iter().flatten().filter_map(|s| s["unexplored"].as_u64()).sum();
    if unexplored > 0 || report["coverage"]["budget_exhausted"] == true {
        beyond.push(format!(
            "Orderings beyond the search budget: {unexplored} alternatives were left unexplored when the budget ended."
        ));
    } else {
        beyond.push("Orderings beyond the search budget, if the budget is larger next time.".to_string());
    }
    Some(SituationMap {
        columns: COLUMNS.to_vec(),
        rows,
        beyond,
        read_only,
        from_check: Some(check.id.clone()),
        at_ms: check.finished_ms,
    })
}

/// Finished single-fault tries newer than the full check, laid over their cells: a break shows as broke (with its
/// problem), a try that took the fault with no break as held, and one that never reached the tool as unsure. A try
/// never replaces a held or broke cell with a weaker answer.
fn overlay_tries(home: &Home, f: &Facts, since: Option<u64>, rows: &mut [Row]) {
    let mut tries: Vec<&Check> = f
        .checks
        .iter()
        .filter(|c| c.state == CheckState::Completed && c.finished_ms > since)
        .filter(|c| c.options.situation.as_ref().is_some_and(|s| s.form == "bounded"))
        .collect();
    tries.sort_by_key(|c| c.finished_ms);
    for c in tries {
        let (Some(sit), Some(report)) = (c.options.situation.as_ref(), facts::report_of(home, c)) else { continue };
        let id = format!("{}.{}", sit.tool, sit.operation);
        let Some(col) = COLUMNS.iter().find(|x| x.id == sit.fault) else { continue };
        let Some(cell) =
            rows.iter_mut().find(|r| r.id == id).and_then(|r| r.cells.iter_mut().find(|x| x.column == col.id))
        else {
            continue;
        };
        let name = col.plain.to_lowercase();
        let plain = plain_action(&sit.tool, &sit.operation);
        if let Some(p) = breaks(home, f, &report).get(&(id.clone(), col.id)) {
            *cell = Cell {
                column: col.id.to_string(),
                state: "broke",
                runs: 1,
                problem: Some(p.clone()),
                words: format!("{plain}, {name}: a rule broke here (problem {p}); found by trying this fault alone."),
                next: None,
            };
            continue;
        }
        if cell.state == "held" || cell.state == "broke" {
            continue;
        }
        let class = [
            FaultClass::TimeoutAfterEffect,
            FaultClass::TimeoutBeforeEffect,
            FaultClass::PartialEffect,
            FaultClass::AckLoss,
            FaultClass::CrashRestart,
        ]
        .into_iter()
        .find(|k| class_column(*k) == Some(col.id));
        let runs = trial_views(&report)
            .iter()
            .filter(|t| match class {
                Some(k) => t.faults.iter().any(|(c, base)| *c == k && id_hits(base, &id)),
                None => t.faults.is_empty() && t.reached.contains(&id),
            })
            .count() as u64;
        *cell = if runs > 0 {
            Cell {
                column: col.id.to_string(),
                state: "held",
                runs,
                problem: None,
                words: format!("{plain}, {name}: tried on its own in {} and no rule broke.", runs_word(runs)),
                next: None,
            }
        } else {
            Cell {
                column: col.id.to_string(),
                state: "unsure",
                runs: 0,
                problem: None,
                words: format!("{plain}, {name}: the try never reached this tool."),
                next: Some("The try never reached this tool. Run a full check, then try again.".to_string()),
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternative_ids_name_their_operation() {
        assert!(id_hits("agent/payments.refund:2", "payments.refund"));
        assert!(!id_hits("agent/payments.refund:2", "payments.lookup"));
        assert!(!id_hits("agent/xpayments.refund:2", "payments.refund"));
        assert!(id_hits("payments.refund:1", "payments.refund"));
    }

    #[test]
    fn plain_actions_read_as_words() {
        assert_eq!(plain_action("payments", "refund"), "Refund (payments)");
        assert_eq!(plain_action("mail", "send_email"), "Send email (mail)");
    }

    #[test]
    fn offered_classes_read_both_spellings() {
        let r = serde_json::json!({"coverage": {"scenarios": [
            {"faults": "offered on effectful calls: timeout_after_effect, crash_restart"},
            {"fault_classes": ["partial_effect"], "faults": "excluded in this scenario"}]}});
        let o = offered_classes(&r);
        assert!(
            o.contains(&FaultClass::TimeoutAfterEffect)
                && o.contains(&FaultClass::CrashRestart)
                && o.contains(&FaultClass::PartialEffect)
        );
        assert!(!o.contains(&FaultClass::AckLoss));
    }
}
