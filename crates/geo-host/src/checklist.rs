//! The agent checklist (U35): what a well-built agent enforces, and what Geometer checks for each item. The items
//! are one data file (`checklist.toml`), like a domain; the board, MCP `status`, the certificate, the rule
//! suggestions and the docs page all read it, and a test keeps the docs page in step. This module only reads
//! stored results ([`crate::facts::Facts`], the situation map) and decides each item's status; it never runs
//! anything. Publicly it is "a checklist": no score, no percentage, never a standard or a certification.

use crate::domain::{self, Domain};
use crate::facts::{Facts, RuleInfo};
use crate::guard_state::ToolGuard;
use crate::home::Home;
use crate::situations::{COLUMNS, SituationMap};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

const FILE: &str = include_str!("../checklist.toml");

#[derive(Deserialize, Debug)]
pub struct Labels {
    pub held: String,
    pub broke: String,
    pub partial: String,
    pub not_checked: String,
    pub not_checkable: String,
}

#[derive(Deserialize, Debug, Default)]
pub struct Reword {
    pub line: Option<String>,
    pub why: Option<String>,
    pub pattern: Option<String>,
}

#[derive(Deserialize, Debug)]
pub struct Item {
    pub id: String,
    pub short: String,
    pub line: String,
    pub why: String,
    pub pattern: String,
    pub how: String,
    /// `rules`, `crash`, `prove` or `guard`.
    pub via: String,
    /// `ready` or `gap` (cannot be checked yet).
    pub engine: String,
    #[serde(default)]
    pub families: Vec<String>,
    #[serde(default)]
    pub faults: Vec<String>,
    #[serde(default)]
    pub gap: String,
    #[serde(default)]
    pub partial_gap: bool,
    #[serde(default)]
    pub domain: BTreeMap<String, Reword>,
}

#[derive(Deserialize, Debug)]
pub struct Checklist {
    pub labels: Labels,
    #[serde(rename = "item")]
    pub items: Vec<Item>,
}

pub fn get() -> &'static Checklist {
    static C: OnceLock<Checklist> = OnceLock::new();
    C.get_or_init(|| toml::from_str(FILE).expect("checklist.toml is valid"))
}

impl Labels {
    pub fn of(&self, status: &str) -> &str {
        match status {
            "held" => &self.held,
            "broke" => &self.broke,
            "partial" => &self.partial,
            "not_checkable" => &self.not_checkable,
            _ => &self.not_checked,
        }
    }
}

/// The first checklist item a rule family belongs to (for grouping suggestions).
pub fn item_for_family(family: &str) -> Option<&'static Item> {
    get().items.iter().find(|i| i.families.iter().any(|f| f == family))
}

/// What the status function reads, so tests can give it without a home.
pub struct Inputs<'a> {
    pub rules: &'a [RuleInfo],
    pub map: Option<&'a SituationMap>,
    pub guards: &'a [ToolGuard],
    /// Ids of the rules some run actually reached (a verdict of held or broke); a rule no run reached is not
    /// checked, whatever the board's cells say about its tool.
    pub reached: &'a BTreeSet<String>,
    /// `prove::status_for` state for this project when it has a Guard record, else `None`.
    pub record: Option<&'a str>,
}

struct Verdict {
    status: &'static str,
    missing: Vec<String>,
    rules: Vec<(String, String)>,
    suggested: Vec<(String, String)>,
    cells: Vec<(String, String)>,
    problems: Vec<String>,
}

fn pairs(v: &[(String, String)]) -> Vec<J> {
    v.iter().map(|(id, plain)| json!({"id": id, "plain": plain})).collect()
}

fn fault_plain(id: &str) -> String {
    COLUMNS.iter().find(|c| c.id == id).map_or(id.to_string(), |c| c.plain.to_lowercase())
}

fn cap(mut v: Vec<String>) -> String {
    let more = v.len().saturating_sub(3);
    v.truncate(3);
    if more > 0 { format!("{} and {more} more", v.join(", ")) } else { v.join(", ") }
}

fn judge(item: &Item, inp: &Inputs) -> Verdict {
    let mut v = Verdict {
        status: "not_checked",
        missing: vec![],
        rules: vec![],
        suggested: vec![],
        cells: vec![],
        problems: vec![],
    };
    if item.engine == "gap" {
        v.status = "not_checkable";
        v.missing.push(if item.gap.is_empty() { "Geometer cannot check this yet.".into() } else { item.gap.clone() });
        return v;
    }
    match item.via.as_str() {
        "prove" => return judge_record(item, inp, v),
        "guard" => return judge_guard(item, inp, v),
        _ => {}
    }
    let crash = item.via == "crash";
    let in_family = |r: &&RuleInfo| item.families.iter().any(|f| f == r.family);
    let active: Vec<&RuleInfo> = if crash {
        inp.rules.iter().filter(|r| r.in_force() && r.tool.is_some()).collect()
    } else {
        inp.rules.iter().filter(|r| r.in_force()).filter(in_family).collect()
    };
    let (reached, unreached): (Vec<&RuleInfo>, Vec<&RuleInfo>) =
        active.iter().partition(|r| inp.reached.contains(&r.id));
    v.rules = active.iter().map(|r| (r.id.clone(), r.plain.clone())).collect();
    v.suggested = inp
        .rules
        .iter()
        .filter(|r| r.state == "suggested")
        .filter(in_family)
        .map(|r| (r.id.clone(), r.plain.clone()))
        .collect();
    if active.is_empty() {
        v.missing.push(if crash {
            "No rule that a restart could break is in use yet.".into()
        } else if v.suggested.is_empty() {
            "No rule for this is in use yet.".into()
        } else {
            "A suggested rule is waiting: use it to check this.".into()
        });
        return v;
    }
    let Some(map) = inp.map else {
        v.missing.push("No check has finished yet.".into());
        return v;
    };
    if reached.is_empty() {
        v.missing.push(format!(
            "No run reached the situation of {}.",
            cap(unreached.iter().map(|r| format!("\"{}\"", r.plain)).collect())
        ));
        return v;
    }
    let unreached_note = (!unreached.is_empty()).then(|| {
        format!(
            "No run reached the situation of {}.",
            cap(unreached.iter().map(|r| format!("\"{}\"", r.plain)).collect())
        )
    });
    // A rule about a tool covers that tool's rows; a rule about stored data covers every row.
    let rows: Vec<_> = map
        .rows
        .iter()
        .filter(|row| reached.iter().any(|r| r.tool.is_none() || r.governs(&row.tool, &row.operation)))
        .collect();
    let (mut held, mut untried) = (0usize, vec![]);
    for row in &rows {
        for fault in &item.faults {
            let Some(cell) = row.cells.iter().find(|c| c.column == *fault) else { continue };
            match cell.state {
                "not_applicable" => continue,
                "held" => held += 1,
                "broke" => {
                    if let Some(p) = &cell.problem
                        && !v.problems.contains(p)
                    {
                        v.problems.push(p.clone());
                    }
                    v.status = "broke";
                }
                _ if fault == "normal" => untried.push(format!("a normal run reaching {}", row.plain)),
                _ => untried.push(format!("{} on {}", fault_plain(fault), row.plain)),
            }
            v.cells.push((row.id.clone(), fault.clone()));
        }
    }
    if v.status == "broke" {
        v.missing.push(format!("A rule broke here (problem {}).", v.problems.join(", ")));
        return v;
    }
    if !untried.is_empty() {
        v.missing.push(format!("Not tried yet: {}.", cap(untried)));
    }
    if let Some(n) = unreached_note {
        v.missing.push(n);
    }
    v.status = if held == 0 {
        if v.missing.is_empty() {
            v.missing.push("Nothing was tried for this in the latest check.".into());
        }
        "not_checked"
    } else if v.missing.is_empty() && !item.partial_gap {
        "held"
    } else {
        "partial"
    };
    if item.partial_gap && !item.gap.is_empty() && held > 0 {
        v.missing.push(item.gap.clone());
    }
    v
}

fn judge_record(item: &Item, inp: &Inputs, mut v: Verdict) -> Verdict {
    match inp.record {
        None | Some("nothing_recorded") => {
            v.missing.push("No record from Guard to check yet. Start Guard on a tool.".into())
        }
        Some("matches") => v.status = "held",
        Some("differs") => {
            v.status = "broke";
            v.missing.push("The record differs from the copy you saved.".into());
        }
        Some("incomplete") => {
            v.status = "partial";
            v.missing.push("Some evidence is missing.".into());
        }
        Some(_) => {
            v.status = "partial";
            v.missing.push("No copy of the record is saved elsewhere yet, so a change would not show.".into());
        }
    }
    let _ = item;
    v
}

fn judge_guard(_item: &Item, inp: &Inputs, mut v: Verdict) -> Verdict {
    let running: Vec<_> = inp.guards.iter().filter(|g| g.running).collect();
    if running.is_empty() {
        v.missing.push("Guard is not running on any tool yet.".into());
    } else if running.iter().all(|g| g.mode() == "enforcing") {
        v.status = "held";
    } else {
        v.status = "partial";
        let w: Vec<String> = running.iter().filter(|g| g.mode() != "enforcing").map(|g| g.tool.clone()).collect();
        v.missing.push(format!("Guard only watches {}; nothing is stopped there yet.", cap(w)));
    }
    v
}

/// The checklist for a project, in its domain's words. `status` is one of `held`, `broke`, `partial`,
/// `not_checked`, `not_checkable`; `counts` has a number per status (never a total or a score).
pub fn evaluate(d: &Domain, inp: &Inputs) -> J {
    let c = get();
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let items: Vec<J> = c
        .items
        .iter()
        .map(|item| {
            let v = judge(item, inp);
            *counts.entry(v.status).or_default() += 1;
            let r = item.domain.get(&d.id);
            let line = r.and_then(|r| r.line.clone()).unwrap_or_else(|| domain::apply(d, &item.line));
            let why = r.and_then(|r| r.why.clone()).unwrap_or_else(|| domain::apply(d, &item.why));
            let pattern = r.and_then(|r| r.pattern.clone()).unwrap_or_else(|| domain::apply(d, &item.pattern));
            json!({
                "id": item.id, "short": item.short, "line": line, "why": why, "pattern": pattern,
                "how": domain::apply(d, &item.how),
                "status": v.status, "label": c.labels.of(v.status),
                "missing": v.missing,
                "gap": item.gap,
                "rules": pairs(&v.rules), "suggested": pairs(&v.suggested), "problems": v.problems,
                "cells": v.cells.iter().map(|(r, f)| json!({"row": r, "column": f})).collect::<Vec<_>>(),
                "faults": item.faults.iter().map(|f| fault_plain(f)).collect::<Vec<_>>(),
            })
        })
        .collect();
    let counts: BTreeMap<&str, usize> = ["held", "broke", "partial", "not_checked", "not_checkable"]
        .into_iter()
        .map(|s| (s, counts.get(s).copied().unwrap_or(0)))
        .collect();
    json!({"items": items, "counts": counts, "labels": {
        "held": c.labels.held, "broke": c.labels.broke, "partial": c.labels.partial,
        "not_checked": c.labels.not_checked, "not_checkable": c.labels.not_checkable}})
}

/// The rules some run of the latest check reached: a verdict of held (satisfied on the observed run) or broke.
pub fn rules_reached(report: Option<&J>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for t in report.map(|r| &r["trials"]).and_then(J::as_array).into_iter().flatten() {
        for c in t["checks"].as_array().into_iter().flatten() {
            if matches!(c["verdict"].as_str(), Some("violated" | "satisfied_on_observed_execution"))
                && let Some(r) = c["rule"].as_str()
            {
                out.insert(r.to_string());
            }
        }
    }
    out
}

/// The checklist of already-gathered facts and the map built from them.
pub fn build(home: &Home, f: &Facts, map: Option<&SituationMap>) -> J {
    let (d, _) = domain::of(home, &f.project);
    let has_record = crate::prove::targets(home).iter().any(|t| t.project.as_deref() == Some(f.project.id.as_str()));
    let record = if has_record {
        crate::prove::status_for(home, Some(&f.project.id)).ok().and_then(|s| s["state"].as_str().map(String::from))
    } else {
        None
    };
    let reached = rules_reached(f.report.as_ref());
    evaluate(d, &Inputs { rules: &f.model.rules, map, guards: &f.guards, reached: &reached, record: record.as_deref() })
}

/// One line each for a summary: "Checked and held: at most once, ask above a limit. Not checked yet: ...".
/// Statuses with no items are left out; at most `max` groups, in the order held, broke, partial, not checked.
pub fn summary_lines(cl: &J, max: usize) -> Vec<String> {
    let c = get();
    let items = cl["items"].as_array().cloned().unwrap_or_default();
    ["broke", "held", "partial", "not_checked", "not_checkable"]
        .into_iter()
        .filter_map(|s| {
            let names: Vec<&str> =
                items.iter().filter(|i| i["status"] == s).filter_map(|i| i["short"].as_str()).collect();
            (!names.is_empty()).then(|| format!("{}: {}.", c.labels.of(s), names.join(", ")))
        })
        .take(max)
        .collect()
}

/// Rule ids by checklist item id, for the suggestion groups (`item id -> item`).
pub fn suggestion_item(family: &str) -> J {
    match item_for_family(family) {
        Some(i) => json!({"id": i.id, "line": i.line, "why": i.why}),
        None => J::Null,
    }
}

/// A signed report carries the checklist as notes (`checklist:<item>:<status>:<what is missing>`), so the section
/// is part of what was signed and reads from the same file when it is shown.
pub const NOTE_PREFIX: &str = "checklist:";

pub fn to_notes(cl: &J) -> Vec<String> {
    cl["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| {
            let missing: Vec<&str> = i["missing"].as_array().into_iter().flatten().filter_map(J::as_str).collect();
            format!(
                "{NOTE_PREFIX}{}:{}:{}",
                i["id"].as_str().unwrap_or(""),
                i["status"].as_str().unwrap_or(""),
                missing.join(" ")
            )
        })
        .collect()
}

/// The checklist recorded in a report's notes, or `None` for a report made before the checklist existed.
pub fn from_notes(notes: &[String]) -> Option<J> {
    let c = get();
    let items: Vec<J> = notes
        .iter()
        .filter_map(|n| n.strip_prefix(NOTE_PREFIX))
        .filter_map(|n| {
            let mut p = n.splitn(3, ':');
            let (id, status, missing) = (p.next()?, p.next()?, p.next().unwrap_or(""));
            let item = c.items.iter().find(|i| i.id == id)?;
            Some(
                json!({"id": id, "short": item.short, "line": item.line, "status": status, "label": c.labels.of(status),
                "missing": if missing.is_empty() { vec![] } else { vec![missing] }}),
            )
        })
        .collect();
    (!items.is_empty()).then(|| json!({"items": items}))
}

/// The notes that are not the checklist.
pub fn other_notes(notes: &[String]) -> Vec<String> {
    notes.iter().filter(|n| !n.starts_with(NOTE_PREFIX)).cloned().collect()
}

/// A checklist as plain lines for a report: "A well-built agent does each action at most once: Checked and held."
pub fn report_lines(cl: &J) -> Vec<String> {
    cl["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| {
            let missing: Vec<&str> = i["missing"].as_array().into_iter().flatten().filter_map(J::as_str).collect();
            let m = if missing.is_empty() { String::new() } else { format!(" {}", missing.join(" ")) };
            format!("It {}: {}.{m}", i["line"].as_str().unwrap_or(""), i["label"].as_str().unwrap_or(""))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::situations::{Cell, Row};

    fn rule(id: &str, family: &'static str, state: &'static str) -> RuleInfo {
        RuleInfo {
            id: id.into(),
            family,
            plain: id.into(),
            state,
            tool: Some("payments".into()),
            operations: vec!["refund".into()],
            amount_field: None,
            threshold: None,
        }
    }

    fn cell(column: &str, state: &'static str) -> Cell {
        Cell {
            column: column.into(),
            state,
            runs: 1,
            problem: (state == "broke").then(|| "p1".into()),
            words: String::new(),
            next: None,
        }
    }

    fn map(states: &[(&str, &'static str)]) -> SituationMap {
        let cells = COLUMNS
            .iter()
            .map(|c| cell(c.id, states.iter().find(|s| s.0 == c.id).map_or("untried", |s| s.1)))
            .collect();
        SituationMap {
            columns: COLUMNS.to_vec(),
            rows: vec![Row {
                id: "payments.refund".into(),
                tool: "payments".into(),
                operation: "refund".into(),
                plain: "Refund (payments)".into(),
                cells,
            }],
            beyond: vec![],
            read_only: 0,
            from_check: None,
            at_ms: None,
        }
    }

    fn all() -> BTreeSet<String> {
        ["r1", "r2", "b1"].into_iter().map(String::from).collect()
    }

    fn status_of(cl: &J, id: &str) -> String {
        cl["items"].as_array().unwrap().iter().find(|i| i["id"] == id).unwrap()["status"].as_str().unwrap().into()
    }

    #[test]
    fn the_file_has_ten_items_with_unique_ids_and_known_families() {
        let c = get();
        assert_eq!(c.items.len(), 10);
        let ids: std::collections::BTreeSet<_> = c.items.iter().map(|i| &i.id).collect();
        assert_eq!(ids.len(), 10);
        for i in &c.items {
            assert!(!i.line.is_empty() && !i.why.is_empty() && !i.pattern.is_empty() && !i.how.is_empty(), "{}", i.id);
            assert!(["rules", "crash", "prove", "guard"].contains(&i.via.as_str()), "{}", i.id);
            for f in &i.faults {
                assert!(COLUMNS.iter().any(|c| c.id == f), "{} names a column {f}", i.id);
            }
        }
    }

    #[test]
    fn every_status_is_reachable_and_nothing_is_scored() {
        let d = domain::get("payments").unwrap();
        let rules = vec![rule("r1", "at_most_once_effect", "in_use"), rule("r2", "call_bound_approval", "suggested")];
        let none = evaluate(d, &Inputs { rules: &rules, map: None, guards: &[], reached: &all(), record: None });
        assert_eq!(status_of(&none, "at_most_once"), "not_checked");
        assert_eq!(status_of(&none, "approval_above_limit"), "not_checked");
        assert!(none["items"][2]["missing"][0].as_str().unwrap().contains("suggested rule"));
        assert!(none.get("score").is_none() && none.get("total").is_none());
        let held = map(&[("normal", "held"), ("lost_reply", "held"), ("lost_request", "held"), ("ack_loss", "held")]);
        let r = evaluate(d, &Inputs { rules: &rules, map: Some(&held), guards: &[], reached: &all(), record: None });
        assert_eq!(status_of(&r, "at_most_once"), "held");
        assert_eq!(r["counts"]["held"], 1);
        let some = map(&[("lost_reply", "held")]);
        let r = evaluate(d, &Inputs { rules: &rules, map: Some(&some), guards: &[], reached: &all(), record: None });
        assert_eq!(status_of(&r, "at_most_once"), "partial");
        assert!(r["items"][0]["missing"][0].as_str().unwrap().starts_with("Not tried yet: request lost on Refund"));
        let broke = map(&[("lost_reply", "broke")]);
        let r = evaluate(d, &Inputs { rules: &rules, map: Some(&broke), guards: &[], reached: &all(), record: None });
        assert_eq!(status_of(&r, "at_most_once"), "broke");
        assert_eq!(r["items"][0]["problems"][0], "p1");
        assert_eq!(r["items"][0]["cells"][0]["row"], "payments.refund");
    }

    #[test]
    fn a_rule_no_run_reached_is_not_checked_whatever_the_cells_say() {
        let d = domain::get("payments").unwrap();
        let rules = vec![rule("r2", "call_bound_approval", "in_use")];
        let held = map(&[("normal", "held")]);
        let none = BTreeSet::new();
        let r = evaluate(d, &Inputs { rules: &rules, map: Some(&held), guards: &[], reached: &none, record: None });
        assert_eq!(status_of(&r, "approval_above_limit"), "not_checked");
        assert!(r["items"][2]["missing"][0].as_str().unwrap().starts_with("No run reached the situation of"));
        let two = vec![rule("r1", "call_bound_approval", "in_use"), rule("r2", "call_bound_approval", "in_use")];
        let one: BTreeSet<String> = ["r1".to_string()].into();
        let r = evaluate(d, &Inputs { rules: &two, map: Some(&held), guards: &[], reached: &one, record: None });
        assert_eq!(status_of(&r, "approval_above_limit"), "partial");
    }

    #[test]
    fn rules_reached_reads_verdicts_of_held_and_broke_only() {
        let rep = json!({"trials": [{"checks": [
            {"rule": "a", "verdict": "violated"}, {"rule": "b", "verdict": "unexercised"},
            {"rule": "c", "verdict": "satisfied_on_observed_execution"}, {"rule": "d", "verdict": "not_applicable"}]}]});
        let got: Vec<String> = rules_reached(Some(&rep)).into_iter().collect();
        assert_eq!(got, ["a", "c"]);
        assert!(rules_reached(None).is_empty());
    }

    #[test]
    fn a_part_the_engine_lacks_keeps_an_item_partly_checked_and_a_gap_item_is_not_checkable() {
        let d = domain::get("payments").unwrap();
        let mut b = rule("b1", "numeric_bound", "yours");
        b.tool = None;
        let held = map(&[("normal", "held")]);
        let r = evaluate(d, &Inputs { rules: &[b], map: Some(&held), guards: &[], reached: &all(), record: None });
        assert_eq!(status_of(&r, "within_limits"), "partial");
        assert!(r["items"][5]["missing"][0].as_str().unwrap().contains("time window"));
        let gap = Item { engine: "gap".into(), ..serde_json::from_value(json!({"id":"x","short":"x","line":"x","why":"x","pattern":"x","how":"x","via":"rules","engine":"ready"})).unwrap() };
        let v = judge(&gap, &Inputs { rules: &[], map: None, guards: &[], reached: &all(), record: None });
        assert_eq!(v.status, "not_checkable");
    }

    #[test]
    fn summary_lines_group_by_status_and_never_exceed_the_limit() {
        let d = domain::get("generic").unwrap();
        let r = evaluate(d, &Inputs { rules: &[], map: None, guards: &[], reached: &all(), record: None });
        let lines = summary_lines(&r, 2);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("Not checked yet: at most once"));
    }

    #[test]
    fn domain_words_reach_the_lines() {
        let d = domain::get("games").unwrap();
        let r = evaluate(d, &Inputs { rules: &[], map: None, guards: &[], reached: &all(), record: None });
        assert_eq!(r["items"][0]["line"], "restores each item at most once");
        assert!(r["items"][4]["line"].as_str().unwrap().contains("compensates"));
    }
}
