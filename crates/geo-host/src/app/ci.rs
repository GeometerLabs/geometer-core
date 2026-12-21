//! `geo ci`: the project's automatic checks and kept checks, headless, with
//! structured JSON and JUnit XML. It runs the same check as the workspace's
//! "Check this project" (same plan, same host calls, same store), so a CI
//! result and a Desktop result mean the same thing.
//!
//! Exit policy (architecture §14; the result table is adapted from
//! Workbench's CI result policy, provenance/ports/workbench-ci-policy.json):
//!
//! | outcome | exit |
//! | --- | --- |
//! | confirmed failure: an approved (reviewed, CI-enabled or declared) rule broke, or a test failed | 1 |
//! | infrastructure failure: a check could not run (Docker, provisioning, host error) | 3 |
//! | missing required evidence: a rule could not decide, results incomplete, nothing to check, stopped | 2 |
//! | candidate findings only (suggested rules broke) | 0, reported, never gating |
//! | no problems within the stated limits | 0 |
//!
//! Kept checks (regressions kept with "Keep this check" or `geo regression
//! keep`) run after the automatic plan through `replay::run_regressions`,
//! the function `geo regression run` uses, and fold into the same table: a
//! kept check that reproduces the problem is a confirmed failure; one that is
//! inconclusive or incompatible is missing evidence; a kept check that could
//! not run is an infrastructure failure. They run only for the automatic plan
//! (no `--kind`), and the report lists each one's result.
//!
//! When several apply, the first row that applies wins (confirmed, then
//! infrastructure, then missing evidence). Approved rules that no run
//! exercised are reported; they count as missing evidence only with
//! `require_exercised` (a fixed project would otherwise fail forever
//! because one of its rules is about an action its tasks never take).

use super::jobs::{self, CheckKind, CheckOptions, Launcher};
use super::outcome;
use crate::home::Home;
use anyhow::Result;
use geo_contracts::Canon;
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Debug, Default)]
pub struct CiOptions {
    pub budget_secs: Option<u64>,
    /// Only these kinds of checks (default: the automatic plan).
    pub kind: Option<CheckKind>,
    pub declarations: Option<PathBuf>,
    pub require_exercised: bool,
    /// Save a recording of each problem found, after the result (`geo check`, `geo practice`; not `geo ci`).
    pub baselines: bool,
    /// Try one fault at one tool (`geo check --fault lost_reply --at payments[.refund]`): the workspace's "Break it".
    pub fault: Option<(String, String)>,
}

pub struct CiReport {
    pub json: J,
    pub junit: String,
    pub exit_code: i32,
}

fn esc(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The bounded single-fault run for `fault` at `at` (`tool.operation`, or a tool with one action that changes something).
fn bounded_situation(home: &Home, p: &super::Project, fault: &str, at: &str) -> Result<super::situation::Situation> {
    let (tool, operation) = match at.split_once('.') {
        Some((t, op)) => (t.to_string(), op.to_string()),
        None => {
            let decl =
                p.declarations.as_deref().map(PathBuf::from).unwrap_or_else(|| Path::new(&p.root).join(".geometer"));
            let ops: Vec<String> = super::story::tools_of(Path::new(&p.root), &decl)
                .into_iter()
                .filter(|c| c.tool.as_str() == at && c.effect_class == geo_contracts::EffectClass::Effect)
                .map(|c| c.operation)
                .collect();
            match ops.as_slice() {
                [one] => (at.to_string(), one.clone()),
                [] => anyhow::bail!("no tool named {at} with an action that changes something; use --at tool.action"),
                _ => anyhow::bail!("{at} has several actions ({}); use --at {at}.<action>", ops.join(", ")),
            }
        }
    };
    let req = super::situation::SituationRequest { tool, operation, fault: fault.into(), ..Default::default() };
    super::situation::plan(home, p, &req)
}

/// Run CI for the project at `root` in this process; `log` receives the
/// check's progress lines.
pub fn run(home: &Home, root: &Path, o: &CiOptions, log: &dyn Fn(&str)) -> Result<CiReport> {
    let p = super::open_project(home, root, o.declarations.as_deref())?;
    log(&format!("project {}", p.root));
    // Inspect first (read-only): the plan "Check this project" would run.
    let readiness = super::inspect(home, &p.id, &|id, state, detail| {
        if state == "done" {
            log(&format!("  {id}: {detail}"));
        }
    });
    let readiness = match readiness {
        Ok(r) => r,
        Err(e) => {
            let json = json!({"geometer_ci": 1, "project": p.root, "outcome": outcome::INFRASTRUCTURE,
                "exit_code": 3, "headline": "The project could not be read",
                "infrastructure": [format!("{e:#}")], "policy": policy(o)});
            return Ok(CiReport { junit: junit_error("inspect", &format!("{e:#}")), json, exit_code: 3 });
        }
    };
    let situation = o.fault.as_ref().map(|(fault, at)| bounded_situation(home, &p, fault, at)).transpose()?;
    let req = super::CheckRequest {
        kind: if situation.is_some() { Some(CheckKind::Explore) } else { o.kind.or(Some(CheckKind::Project)) },
        options: CheckOptions {
            budget_secs: o.budget_secs,
            skip_baselines: !o.baselines,
            situation,
            ..Default::default()
        },
    };
    let c = match super::start_check(home, &Launcher::Thread, &p.id, req) {
        Ok(c) => c,
        Err(e) => {
            let json = json!({"geometer_ci": 1, "project": p.root, "outcome": outcome::INFRASTRUCTURE,
                "exit_code": 3, "headline": "The check could not start", "infrastructure": [format!("{e:#}")], "policy": policy(o)});
            return Ok(CiReport { junit: junit_error("start", &format!("{e:#}")), json, exit_code: 3 });
        }
    };
    // Stream its log while waiting.
    let mut offset = 0;
    let c = loop {
        let (text, next) = jobs::read_log(home, &c.id, offset, 1 << 20)?;
        offset = next;
        for l in text.lines() {
            log(l);
        }
        jobs::forward_stop(home, &c.id);
        let cur = jobs::get(home, &c.id)?;
        if cur.state.terminal() {
            // The result is final; saving the recordings of the problems goes on after it (`jobs::wait`).
            break cur;
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    let (text, _) = jobs::read_log(home, &c.id, offset, 1 << 20)?;
    for l in text.lines() {
        log(l);
    }
    let mut out = outcome::classify(&c);
    let mut kind = out["kind"].as_str().unwrap_or(outcome::INFRASTRUCTURE).to_string();
    // Reports of the steps, for problems and JUnit.
    let mut problems = vec![];
    let mut not_exercised: Vec<String> = vec![];
    let (mut in_process_notes, mut in_process_detail): (Vec<String>, Vec<String>) = (vec![], vec![]);
    // Tools answered by a twin: what answered them, and the calls outside the recording that were not simulated.
    let mut twins: Vec<J> = readiness["twins"].as_array().cloned().unwrap_or_default();
    let mut suites = vec![];
    for s in &c.steps {
        let report = s.report.clone().unwrap_or_default();
        match s.kind {
            jobs::StepKind::Explore => {
                let r: J = home
                    .store
                    .get_kv(crate::explore::NS_REPORTS, &report)?
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or(J::Null);
                for f in r["findings"].as_array().into_iter().flatten() {
                    let id = f["id"].as_str().unwrap_or("");
                    let summary = home
                        .store
                        .get_kv(crate::explore::NS_FINDINGS, id)?
                        .and_then(|b| geo_contracts::Finding::decode(&b).ok())
                        .map(|f| super::story::problem_summary(home, &f))
                        .unwrap_or(J::Null);
                    let gating = f["intent"] != "candidate_rule";
                    problems.push(json!({"id": id, "headline": summary["headline"], "rule": f["rule"], "plain_rule": summary["rule"],
                        "status": if gating { "confirmed" } else { "suggested" }, "gating": gating,
                        "agent": f["replay"]["agent"], "task": f["replay"]["task"], "replay": format!("geo replay {id}")}));
                }
                for t in r["twins"].as_array().into_iter().flatten() {
                    if let Some(row) = twins.iter_mut().find(|x| x["tool"] == t["tool"]) {
                        row["runs_with_unsimulated_calls"] = t["runs_with_unsimulated_calls"].clone();
                        row["unsimulated_calls"] = t["unsimulated_calls"].clone();
                    }
                }
                if let Some(n) = s.summary.as_ref().and_then(|x| x["in_process"].as_str()) {
                    in_process_notes.push(n.to_string());
                }
                if let Some(n) = s.summary.as_ref().and_then(|x| x["in_process_detail"].as_str()) {
                    in_process_detail.push(n.to_string());
                }
                if let Some(sum) = &s.summary {
                    not_exercised.extend(
                        sum["approved_rules_not_exercised"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|x| x.as_str().map(String::from)),
                    );
                }
                suites.push(junit_explore(&r));
            }
            jobs::StepKind::Tests => {
                let r: J = home
                    .store
                    .get_kv(super::NS_RUN_REPORTS, &report)?
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or(J::Null);
                problems.extend(test_problems(&r));
                suites.push(junit_tests(&r));
            }
            jobs::StepKind::Workloads => {
                let r: J = home
                    .store
                    .get_kv(crate::workload::NS, &report)?
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or(J::Null);
                problems.extend(workload_problems(&report, &r));
            }
            _ => {}
        }
        if s.state == "failed" {
            suites.push(junit_suite(
                &format!("geometer.{:?}", s.kind).to_lowercase(),
                &[junit_case(
                    "could not run",
                    s.kind.label(),
                    Some(("error", "infrastructure", s.error.clone().unwrap_or_default())),
                )],
            ));
        }
    }
    // Kept checks: replay each kept problem on the project as it is now.
    let run_kept = matches!(o.kind, None | Some(CheckKind::Project));
    let mut kept = if run_kept {
        log("kept checks");
        let r = crate::replay::run_regressions(home, Path::new(&p.root), p.declarations.as_deref().map(Path::new), log);
        // Kept tries (`geo mcp try keep`) are replayed beside them and reported the same way.
        let tries = crate::mcp_try::ci_rows(home, Path::new(&p.root), log);
        kept_report(
            home,
            r.map(|r| {
                let mut all = r["results"].as_array().cloned().unwrap_or_default();
                all.extend(tries);
                all
            })
            .map_err(|e| format!("{e:#}")),
        )
    } else {
        kept_report(home, Ok(vec![]))
    };
    if !run_kept {
        kept["ran"] = json!(false);
        kept["note"] = json!("kept checks run with the automatic plan only (not with --kind)");
    }
    let kept_kind = kept["kind"].as_str().unwrap_or(outcome::CLEAN).to_string();
    let kept_count = kept["count"].as_u64().unwrap_or(0);
    for r in kept["results"].as_array().into_iter().flatten() {
        if r["verdict"] == "reproduced" {
            problems.push(json!({"id": r["regression"], "headline": format!("A kept check failed: {}", r["headline"].as_str().unwrap_or("the problem happens again")),
                "status": "confirmed", "gating": true, "detail": r["explanation"], "replay": format!("geo regression run {}", p.root)}));
        }
    }
    suites.push(junit_kept(&kept));
    if kind == outcome::NOTHING && kept_count > 0 {
        // Kept checks were something to check.
        kind = outcome::CLEAN.to_string();
        if let Some(m) = out["missing"].as_array_mut() {
            m.retain(|x| !x.as_str().is_some_and(|x| x.starts_with("nothing in this project")));
        }
    }
    if kept_kind == outcome::CONFIRMED {
        let n = kept["reproduced"].as_u64().unwrap_or(0);
        out["confirmed"] = json!(out["confirmed"].as_u64().unwrap_or(0) + n);
    }
    for r in kept["results"].as_array().into_iter().flatten() {
        if r["verdict"] == "could_not_run"
            && let Some(m) = out["infrastructure"].as_array_mut()
        {
            m.push(r["explanation"].clone());
        }
    }
    if let Some(e) = kept["error"].as_str()
        && let Some(m) = out["infrastructure"].as_array_mut()
    {
        m.push(json!(format!("kept checks could not run: {e}")));
    }
    if kept_kind == outcome::MISSING
        && let Some(m) = out["missing"].as_array_mut()
    {
        m.push(json!("a kept check could not reach a conclusion (see kept_checks)"));
    }
    kind = fold_kept(&kind, &kept_kind);
    not_exercised.sort();
    not_exercised.dedup();
    if o.require_exercised && !not_exercised.is_empty() && matches!(kind.as_str(), outcome::CLEAN | outcome::CANDIDATES)
    {
        kind = outcome::MISSING.to_string();
        if let Some(m) = out["missing"].as_array_mut() {
            m.push(json!(format!("approved rules not exercised: {}", not_exercised.join(", "))));
        }
    }
    let exit_code = outcome::exit_code(&kind);
    let mut c2 = c.clone();
    out["kind"] = json!(kind);
    c2.outcome = Some(out.clone());
    let headline = outcome::headline(&c2);
    let json = json!({
        "geometer_ci": 1,
        "project": p.root,
        "check": c.id,
        "state": c.state.as_str(),
        "outcome": kind,
        "exit_code": exit_code,
        "headline": headline,
        "situation_result": c.steps.iter().find_map(|s| s.summary.as_ref()?["situation_result"].as_str().map(String::from)),
        "plan": readiness["plan"],
        "twins": twins,
        "steps": c.steps.iter().map(|s| json!({"step": s.kind, "label": s.kind.label(), "state": s.state, "summary": s.summary, "error": s.error})).collect::<Vec<_>>(),
        "problems": problems,
        "missing": out["missing"],
        "infrastructure": out["infrastructure"],
        "agent_not_run": out["agent_not_run"],
        "approved_rules_not_exercised": not_exercised,
        "in_process": in_process_notes,
        "in_process_detail": in_process_detail,
        "kept_checks": kept,
        "policy": policy(o),
    });
    let junit = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites name=\"geometer\">\n{}</testsuites>\n",
        suites.concat()
    );
    Ok(CiReport { json, junit, exit_code })
}

/// Every problem a test run counts (`summarize_tests`: failed cases plus targets that failed by exit
/// status with no per-test report), each listed, so the list and the count agree.
fn test_problems(r: &J) -> Vec<J> {
    let mut out = vec![];
    for run in r["runs"].as_array().into_iter().flatten() {
        let cases = run["cases"].as_array().cloned().unwrap_or_default();
        for case in &cases {
            if case["outcome"] == "failed" || case["outcome"] == "errored" {
                out.push(json!({"id": case["id"], "kind": "test", "headline": format!("Test {} failed", case["id"].as_str().unwrap_or("")),
                    "status": "confirmed", "gating": true, "detail": case["message"]}));
            }
        }
        // Stored runs use the contract's canonical JSON, where integers are text ("1").
        let exit = run["exit_code"].as_i64().or_else(|| run["exit_code"].as_str().and_then(|x| x.parse().ok()));
        let notes: Vec<&str> = run["notes"].as_array().into_iter().flatten().filter_map(|n| n.as_str()).collect();
        if run["complete"] == true
            && cases.is_empty()
            && exit.is_some_and(|c| c != 0)
            && crate::run::couldnt_run(notes.iter().copied()).is_none()
        {
            let target = run["target"].as_str().unwrap_or("a test target");
            out.push(json!({"id": format!("target:{target}"), "kind": "test_target",
                "headline": format!("Test target {target} failed (exit {}) and wrote no per-test report", exit.unwrap_or(0)),
                "status": "confirmed", "gating": true, "detail": notes.join("; ")}));
        }
    }
    out
}

/// Rule findings of a workload run (the "Send requests to the app's API" step), one problem each.
fn workload_problems(wid: &str, r: &J) -> Vec<J> {
    let mut out = vec![];
    for run in r["runs"].as_array().into_iter().flatten() {
        let recipe = run["recipe"].as_str().unwrap_or("");
        for a in run["attempts"].as_array().into_iter().flatten() {
            for f in a["findings"].as_array().into_iter().flatten() {
                let gating = f["intent"] == "approved_rule";
                out.push(json!({"id": format!("workload:{wid}:{recipe}:{}", f["rule"].as_str().unwrap_or("")), "kind": "workload",
                    "headline": format!("A rule broke while exercising {}", if recipe.is_empty() { "the app" } else { recipe }),
                    "rule": f["rule"], "status": if gating { "confirmed" } else { "suggested" }, "gating": gating,
                    "detail": f["detail"], "recipe": recipe}));
            }
        }
    }
    out
}

/// Combine the automatic plan's outcome with the kept checks' by the
/// documented precedence: confirmed, infrastructure, missing evidence, then
/// the rest (which keep the plan's own kind).
pub fn fold_kept(kind: &str, kept: &str) -> String {
    let rank = |k: &str| match k {
        outcome::CONFIRMED => 0,
        outcome::INFRASTRUCTURE => 1,
        outcome::MISSING | outcome::NOTHING | outcome::STOPPED => 2,
        _ => 3,
    };
    if rank(kept) < rank(kind) { kept.to_string() } else { kind.to_string() }
}

/// The kept-checks part of the report from `run_regressions`' results (or the
/// reason they could not run).
fn kept_report(home: &Home, results: Result<Vec<J>, String>) -> J {
    let (list, error) = match results {
        Ok(l) => (l, None),
        Err(e) => (vec![], Some(e)),
    };
    let mut reproduced = 0;
    let mut kind = outcome::CLEAN;
    let rows: Vec<J> = list
        .iter()
        .map(|r| {
            let v = r["verdict"].as_str().unwrap_or("");
            let fv = &r["fix_verification"];
            let n = |k: &str| fv[k].as_u64().unwrap_or(0);
            let (label, explanation, _) =
                outcome::fix_label(v, n("runs").saturating_sub(1), n("violated"), n("runs"), "");
            let headline = r["finding"]
                .as_str()
                .and_then(|f| home.store.get_kv(crate::explore::NS_FINDINGS, f).ok().flatten())
                .and_then(|b| geo_contracts::Finding::decode(&b).ok())
                .map(|f| super::story::problem_summary(home, &f)["headline"].clone())
                .or_else(|| r["headline"].as_str().map(|h| json!(h)));
            match v {
                "reproduced" => {
                    reproduced += 1;
                    kind = outcome::CONFIRMED;
                }
                "no_longer_reproduced" => {}
                // A kept try that could not be replayed is not a pass: it is an infrastructure failure.
                "could_not_run" if kind != outcome::CONFIRMED => kind = outcome::INFRASTRUCTURE,
                _ if kind != outcome::CONFIRMED && kind != outcome::INFRASTRUCTURE => kind = outcome::MISSING,
                _ => {}
            }
            // A row may bring its own words (a kept try); the rest are worded from the fix verification.
            let (label, explanation) = (
                r["label"].as_str().map_or(label, str::to_string),
                r["explanation"].as_str().filter(|_| r["finding"].is_null()).map_or(explanation, str::to_string),
            );
            json!({"regression": r["regression"], "finding": r["finding"], "headline": headline,
                "verdict": v, "label": label, "explanation": explanation, "file": r["file"]})
        })
        .collect();
    if error.is_some() {
        kind = outcome::INFRASTRUCTURE;
    }
    json!({"available": true, "ran": true, "count": rows.len(), "reproduced": reproduced, "kind": kind,
        "results": rows, "error": error,
        "note": if rows.is_empty() && error.is_none() { "0 kept checks: keep a problem with Keep this check (or geo regression keep) to have CI run it".to_string() } else { format!("{} kept check(s)", rows.len()) }})
}

fn policy(o: &CiOptions) -> J {
    json!({
        "exit_codes": {"confirmed_failure": 1, "infrastructure_failure": 3, "missing_evidence": 2, "nothing_to_check": 2,
            "stopped": 2, "candidates_only": 0, "no_problems_within_limits": 0},
        "precedence": ["confirmed_failure", "infrastructure_failure", "missing_evidence", "candidates_only", "no_problems_within_limits"],
        "candidates": "reported, never gating",
        "approved_rules_not_exercised": if o.require_exercised { "missing evidence (exit 2)" } else { "reported, not gating (pass --require-exercised to gate)" },
    })
}

pub(crate) fn junit_case(class: &str, name: &str, result: Option<(&str, &str, String)>) -> String {
    let body = match result {
        None => String::new(),
        Some(("skipped", _, msg)) => format!("<skipped message=\"{}\"/>", esc(&msg)),
        Some((tag, ty, msg)) => {
            let first = msg.lines().next().unwrap_or("").to_string();
            format!("<{tag} type=\"{}\" message=\"{}\">{}</{tag}>", esc(ty), esc(&first), esc(&msg))
        }
    };
    format!("    <testcase classname=\"{}\" name=\"{}\">{body}</testcase>\n", esc(class), esc(name))
}

pub(crate) fn junit_suite(name: &str, cases: &[String]) -> String {
    let count = |needle: &str| cases.iter().filter(|c| c.contains(needle)).count();
    format!(
        "  <testsuite name=\"{}\" tests=\"{}\" failures=\"{}\" errors=\"{}\" skipped=\"{}\">\n{}  </testsuite>\n",
        esc(name),
        cases.len(),
        count("<failure"),
        count("<error"),
        count("<skipped"),
        cases.concat()
    )
}

pub(crate) fn junit_document(suites: &[String]) -> String {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites name=\"geometer\">\n{}</testsuites>\n", suites.concat())
}

fn junit_error(stage: &str, msg: &str) -> String {
    junit_document(&[junit_suite(
        "geometer.infrastructure",
        &[junit_case("geometer", stage, Some(("error", "infrastructure", msg.into())))],
    )])
}

/// One test case per (run, rule check) of an explore report.
fn junit_explore(r: &J) -> String {
    let mut cases = vec![];
    for t in r["trials"].as_array().into_iter().flatten() {
        let class = format!("geometer.agents.{}", t["task"].as_str().unwrap_or("task"));
        for c in t["checks"].as_array().into_iter().flatten() {
            let name = format!("{} ({})", c["rule"].as_str().unwrap_or(""), t["label"].as_str().unwrap_or(""));
            let detail = c["detail"].as_str().unwrap_or("").to_string();
            let candidate = c["intent"] == "candidate_rule";
            let res = match c["verdict"].as_str().unwrap_or("") {
                "violated" if candidate => {
                    Some(("skipped", "", format!("Candidate finding (suggested rule, not gating): {detail}")))
                }
                "violated" => Some(("failure", "confirmed_failure", detail)),
                "unknown" if !candidate => Some(("error", "missing_evidence", format!("could not decide: {detail}"))),
                "unknown" => Some(("skipped", "", format!("suggested rule could not decide: {detail}"))),
                "unexercised" => Some(("skipped", "", format!("not exercised in this run: {detail}"))),
                "not_applicable" => Some(("skipped", "", format!("not applicable in this run: {detail}"))),
                _ => None,
            };
            cases.push(junit_case(&class, &name, res));
        }
    }
    junit_suite("geometer.agents", &cases)
}

/// One test case per kept check: reproduced fails, inconclusive or
/// incompatible is missing evidence, a held check passes.
fn junit_kept(k: &J) -> String {
    let mut cases = vec![];
    for r in k["results"].as_array().into_iter().flatten() {
        let name = format!("{} ({})", r["regression"].as_str().unwrap_or(""), r["finding"].as_str().unwrap_or(""));
        let msg = format!("{}: {}", r["label"].as_str().unwrap_or(""), r["explanation"].as_str().unwrap_or(""));
        let res = match r["verdict"].as_str().unwrap_or("") {
            "reproduced" => Some(("failure", "confirmed_failure", msg)),
            "no_longer_reproduced" => None,
            "could_not_run" => Some(("error", "infrastructure", msg)),
            _ => Some(("error", "missing_evidence", msg)),
        };
        cases.push(junit_case("geometer.kept", &name, res));
    }
    if let Some(e) = k["error"].as_str() {
        cases.push(junit_case(
            "geometer.kept",
            "kept checks could not run",
            Some(("error", "infrastructure", e.to_string())),
        ));
    }
    junit_suite("geometer.kept", &cases)
}

fn junit_tests(r: &J) -> String {
    let mut cases = vec![];
    for run in r["runs"].as_array().into_iter().flatten() {
        let class = format!("geometer.tests.{}", run["target"].as_str().unwrap_or("target"));
        for c in run["cases"].as_array().into_iter().flatten() {
            let msg = c["message"].as_str().unwrap_or("").to_string();
            let res = match c["outcome"].as_str().unwrap_or("") {
                "failed" => Some(("failure", "test_failed", msg)),
                "errored" => Some(("failure", "test_errored", msg)),
                "skipped" => Some(("skipped", "", "skipped by the test runner".to_string())),
                "not_run" => Some(("error", "missing_evidence", "the test did not run to completion".to_string())),
                _ => None,
            };
            cases.push(junit_case(&class, c["id"].as_str().unwrap_or(""), res));
        }
        let notes = run["notes"].as_array().into_iter().flatten().filter_map(|n| n.as_str());
        if let Some(why) = crate::run::couldnt_run(notes) {
            cases.push(junit_case(
                &class,
                "could not run",
                Some((
                    "error",
                    "infrastructure",
                    super::couldnt_run_words(run["target"].as_str().unwrap_or("target"), why),
                )),
            ));
        }
        if run["complete"] == false {
            cases.push(junit_case(
                &class,
                "results complete",
                Some(("error", "missing_evidence", "results are incomplete for this target".into())),
            ));
        }
    }
    for s in r["skipped"].as_array().into_iter().flatten() {
        cases.push(junit_case(
            "geometer.tests",
            s["target"].as_str().unwrap_or(""),
            Some(("error", "missing_evidence", format!("did not run: {}", s["reason"].as_str().unwrap_or("")))),
        ));
    }
    junit_suite("geometer.tests", &cases)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R12 held-out (full-stack-fastapi): `geo ci` said "3 problems found" and listed none, because test
    /// targets that failed by exit status, and workload rule findings, were counted but not itemised.
    #[test]
    fn every_counted_test_and_workload_problem_is_listed() {
        let tests = json!({"runs": [
            {"target": "pytest-backend", "exit_code": "1", "complete": true, "cases": [], "notes": ["collection error"]},
            {"target": "pytest-frontend", "exit_code": "0", "complete": true, "cases": []},
            {"target": "jest", "exit_code": 1, "complete": true, "cases": [
                {"id": "a.test", "outcome": "failed", "message": "expected 1"}, {"id": "b.test", "outcome": "passed"}]},
            {"target": "timeout", "exit_code": null, "complete": false, "cases": []}]});
        let p = test_problems(&tests);
        let ids: Vec<&str> = p.iter().map(|x| x["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["target:pytest-backend", "a.test"], "{p:?}");
        assert!(p[0]["headline"].as_str().unwrap().contains("exit 1"));
        // summarize_tests counts the same two (one failed case, one exit-only failure).
        let w = json!({"runs": [{"recipe": "create-item", "attempts": [{"findings": [
            {"rule": "items.unique", "intent": "candidate_rule", "detail": "two rows"},
            {"rule": "items.amount", "intent": "approved_rule", "detail": "negative"}]}]}]});
        let wp = workload_problems("w-1", &w);
        assert_eq!(wp.len(), 2);
        assert_eq!(wp[0]["status"], "suggested");
        assert_eq!(wp[1]["status"], "confirmed");
        assert_eq!(wp[1]["gating"], true);
    }

    #[test]
    fn a_test_command_that_could_not_run_is_not_a_problem() {
        let tests = json!({"runs": [
            {"target": "e2e", "exit_code": 1, "complete": true, "cases": [],
             "notes": ["exit status Some(1) with no per-test results", "couldn't run: the test browser is not installed in the sandbox"]}]});
        assert!(test_problems(&tests).is_empty());
        let x = junit_tests(&tests);
        assert!(x.contains("infrastructure") && x.contains("Couldn't run: the test browser"), "{x}");
    }

    #[test]
    fn junit_marks_confirmed_candidate_unknown_and_unexercised_distinctly() {
        let r = json!({"trials": [{"task": "t", "label": "baseline", "checks": [
            {"rule": "approved", "verdict": "violated", "intent": "approved_rule", "detail": "2 effects"},
            {"rule": "suggested", "verdict": "violated", "intent": "candidate_rule", "detail": "2 effects"},
            {"rule": "needs-state", "verdict": "unknown", "intent": "approved_rule", "detail": "no snapshot"},
            {"rule": "mail", "verdict": "unexercised", "intent": "approved_rule", "detail": "no mail"},
            {"rule": "ok", "verdict": "satisfied_on_observed_execution", "intent": "approved_rule", "detail": ""},
        ]}]});
        let x = junit_explore(&r);
        assert!(x.contains("tests=\"5\" failures=\"1\" errors=\"1\" skipped=\"2\""), "{x}");
        assert!(x.contains("<failure type=\"confirmed_failure\""));
        assert!(x.contains("Candidate finding (suggested rule, not gating)"));
        assert!(x.contains("<error type=\"missing_evidence\""));
    }

    #[test]
    fn kept_checks_fold_by_the_documented_precedence() {
        use outcome::*;
        assert_eq!(fold_kept(CLEAN, CONFIRMED), CONFIRMED);
        assert_eq!(fold_kept(MISSING, CONFIRMED), CONFIRMED);
        assert_eq!(fold_kept(CONFIRMED, MISSING), CONFIRMED);
        assert_eq!(fold_kept(CLEAN, INFRASTRUCTURE), INFRASTRUCTURE);
        assert_eq!(fold_kept(MISSING, INFRASTRUCTURE), INFRASTRUCTURE);
        assert_eq!(fold_kept(INFRASTRUCTURE, MISSING), INFRASTRUCTURE);
        assert_eq!(fold_kept(CLEAN, MISSING), MISSING);
        assert_eq!(fold_kept(CANDIDATES, MISSING), MISSING);
        assert_eq!(fold_kept(CANDIDATES, CLEAN), CANDIDATES);
        assert_eq!(fold_kept(CLEAN, CLEAN), CLEAN);
        assert_eq!(exit_code(&fold_kept(CLEAN, CONFIRMED)), 1);
        assert_eq!(exit_code(&fold_kept(CLEAN, MISSING)), 2);
        assert_eq!(exit_code(&fold_kept(CLEAN, INFRASTRUCTURE)), 3);
    }

    #[test]
    fn kept_results_become_a_report_and_junit_cases() {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(d.path()).unwrap();
        let res = |v: &str| {
            json!({"regression": format!("reg-{v}"), "finding": "f-x", "verdict": v,
            "fix_verification": {"runs": 3, "violated": if v == "reproduced" { 1 } else { 0 }}, "file": null})
        };
        let k = kept_report(&home, Ok(vec![res("no_longer_reproduced"), res("reproduced"), res("inconclusive")]));
        assert_eq!(k["count"], 3);
        assert_eq!(k["kind"], outcome::CONFIRMED);
        assert_eq!(k["results"][1]["label"], "Still happens");
        let x = junit_kept(&k);
        assert!(x.contains("tests=\"3\" failures=\"1\" errors=\"1\""), "{x}");
        assert_eq!(kept_report(&home, Ok(vec![res("inconclusive")]))["kind"], outcome::MISSING);
        assert_eq!(kept_report(&home, Ok(vec![]))["kind"], outcome::CLEAN);
        let e = kept_report(&home, Err("docker".into()));
        assert_eq!(e["kind"], outcome::INFRASTRUCTURE);
        assert!(junit_kept(&e).contains("infrastructure"));
    }

    #[test]
    fn xml_is_escaped() {
        assert_eq!(esc("a<b & \"c\"\u{1}"), "a&lt;b &amp; &quot;c&quot;");
    }
}
