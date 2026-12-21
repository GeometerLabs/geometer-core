//! What a check found, in one classification shared by the workspace
//! headline and `geo ci`'s exit code. Distinct outcomes are never merged:
//! a confirmed problem, a suggested (candidate) one, missing evidence, an
//! infrastructure failure, a stop and a bounded non-finding each have their
//! own kind and wording. Nothing is ever called "safe".

use super::jobs::{Check, CheckState};
use serde_json::{Value as J, json};

/// Outcome kinds, most severe first for CI precedence.
pub const CONFIRMED: &str = "confirmed_failure";
pub const INFRASTRUCTURE: &str = "infrastructure_failure";
pub const MISSING: &str = "missing_evidence";
pub const CANDIDATES: &str = "candidates_only";
pub const CLEAN: &str = "no_problems_within_limits";
pub const STOPPED: &str = "stopped";
pub const NOTHING: &str = "nothing_to_check";
pub const REPLAYED: &str = "replay";
/// "Check my fix" finished: one of the four fix verdicts (see [`fix_label`]).
pub const FIX_CHECKED: &str = "fix_check";
/// "Keep this check" finished: the problem is a kept check CI runs.
pub const KEPT: &str = "kept";
/// "Check a model change" finished (Q56): a rule was violated by the new model's executed branch,
/// some scenarios are unknown, or nothing was found in the samples tried (never "passed"/"safe").
pub const MODEL_VIOLATED: &str = "model_change_violated";
pub const MODEL_UNKNOWN: &str = "model_change_unknown";
pub const MODEL_SAMPLED: &str = "model_change_sampled";
/// "Check constraint stability" finished (R19a): a variation led the agent to break an approved rule,
/// some runs could not be decided, or nothing was broken in the runs tried (never "stable"/"safe").
pub const STABILITY_DEPARTED: &str = "stability_departed";
pub const STABILITY_UNKNOWN: &str = "stability_unknown";
pub const STABILITY_SAMPLED: &str = "stability_sampled";

/// Classify a finished (or stopped) check from its steps' summaries.
pub fn classify(c: &Check) -> J {
    let mut confirmed = 0u64;
    let mut candidates = 0u64;
    let mut missing: Vec<String> = vec![];
    let mut infra: Vec<String> = vec![];
    let mut ran = 0usize;
    let mut replay: Option<J> = None;
    let mut fix: Option<J> = None;
    let mut kept: Option<J> = None;
    let mut model: Option<J> = None;
    let mut stability: Option<J> = None;
    let mut agent_not_run: Option<String> = None;
    for s in &c.steps {
        let sum = s.summary.clone().unwrap_or(J::Null);
        match s.state.as_str() {
            "done" => ran += 1,
            "failed" => infra.push(s.error.clone().unwrap_or_else(|| "a step failed".into())),
            _ => {}
        }
        for m in sum["infrastructure"].as_array().into_iter().flatten() {
            if let Some(m) = m.as_str() {
                infra.push(m.to_string());
            }
        }
        if let Some(k) = sum["agent_not_run"].as_str() {
            agent_not_run = Some(k.to_string());
        }
        confirmed += sum["confirmed"].as_u64().unwrap_or(0);
        candidates += sum["candidates"].as_u64().unwrap_or(0);
        for m in sum["missing"].as_array().into_iter().flatten() {
            if let Some(m) = m.as_str() {
                missing.push(m.to_string());
            }
        }
        if sum.get("reproduction").is_some() {
            replay = Some(sum.clone());
        }
        if sum.get("fix_verdict").is_some() {
            fix = Some(sum.clone());
        }
        if sum.get("kept").is_some() {
            kept = Some(sum.clone());
        }
        if sum.get("model_change").is_some() {
            model = Some(sum.clone());
        }
        if sum.get("stability").is_some() {
            stability = Some(sum.clone());
        }
    }
    let stopped = matches!(c.state, CheckState::Cancelled | CheckState::Interrupted);
    if let Some(e) = &c.error {
        infra.push(e.clone());
    }
    let nothing = c.steps.is_empty() && c.state == CheckState::Completed;
    if nothing {
        missing.push("nothing in this project could be checked yet".into());
    }
    // A check that ran out of disk did not finish cleanly, whatever it found.
    let disk_full = infra.iter().any(|m| super::disk::is_disk_full_text(m));
    let kind = if disk_full {
        INFRASTRUCTURE
    } else if confirmed > 0 {
        CONFIRMED
    } else if stopped {
        STOPPED
    } else if !infra.is_empty() {
        INFRASTRUCTURE
    } else if replay.is_some() && ran > 0 {
        REPLAYED
    } else if fix.is_some() && ran > 0 {
        FIX_CHECKED
    } else if kept.is_some() && ran > 0 {
        KEPT
    } else if model.as_ref().is_some_and(|m| m["violated"].as_u64().unwrap_or(0) > 0) && ran > 0 {
        MODEL_VIOLATED
    } else if model.as_ref().is_some_and(|m| m["unknown"].as_u64().unwrap_or(0) > 0) && ran > 0 {
        MODEL_UNKNOWN
    } else if model.is_some() && ran > 0 {
        MODEL_SAMPLED
    } else if stability.as_ref().is_some_and(|m| m["departed"].as_u64().unwrap_or(0) > 0) && ran > 0 {
        STABILITY_DEPARTED
    } else if stability.as_ref().is_some_and(|m| m["unknown"].as_u64().unwrap_or(0) > 0) && ran > 0 {
        STABILITY_UNKNOWN
    } else if stability.is_some() && ran > 0 {
        STABILITY_SAMPLED
    } else if nothing {
        NOTHING
    } else if !missing.is_empty() {
        MISSING
    } else if candidates > 0 {
        CANDIDATES
    } else {
        CLEAN
    };
    json!({
        "kind": kind,
        "confirmed": confirmed,
        "candidates": candidates,
        "missing": missing,
        "infrastructure": infra,
        "agent_not_run": agent_not_run,
        "steps_run": ran,
        "replay": replay,
        "fix": fix,
        "kept": kept,
        "model_change": model,
        "stability": stability,
        "exit_code": exit_code(kind),
        "coverage": coverage(c),
    })
}

/// What a "Check this project" covered: each way of checking the project that was considered, whether it
/// ran, and why not. `searched` is false when nothing beyond the project's own tests ran, which a clean
/// result must say instead of implying a search happened. Null for checks without pathways.
pub fn coverage(c: &Check) -> J {
    let Some(ps) = c.pathways.as_ref().and_then(|p| p.as_array()) else { return J::Null };
    let rows: Vec<J> = ps
        .iter()
        .map(|p| {
            let step = c.steps.iter().find(|s| serde_json::to_value(s.kind).ok().as_ref() == Some(&p["id"]));
            let state = match step.map(|s| s.state.as_str()) {
                None => "not_run",
                Some("done") => "ran",
                Some("failed") => "failed",
                Some("cancelled" | "interrupted") => "stopped",
                Some("running") => "running",
                Some(_) => "not_started",
            };
            json!({"id": p["id"], "title": p["title"], "search": p["search"], "state": state, "why": p["why"]})
        })
        .collect();
    let searched = rows.iter().any(|r| r["search"] == true && r["state"] == "ran");
    let tests_ran = rows.iter().any(|r| r["id"] == "tests" && r["state"] == "ran");
    let note = if !searched && tests_ran {
        let why: Vec<String> = rows
            .iter()
            .filter(|r| r["search"] == true && r["state"] == "not_run")
            .filter_map(|r| r["why"].as_str().map(String::from))
            .collect();
        Some(format!(
            "Only the project's own tests ran. Geometer did not search for failures beyond them.{}",
            if why.is_empty() { String::new() } else { format!(" {}", why.join(" ")) }
        ))
    } else {
        None
    };
    json!({"searched": searched, "pathways": rows, "note": note})
}

/// Prefixes of the two infrastructure messages for a check whose runs never reached a tool call. They are
/// distinct from a test command's "Couldn't run: " so the headline never says "no problems found".
pub const AGENT_START_FAILED: &str = "Couldn't run your agent: ";
pub const AGENT_NO_TOOL_CALLS: &str = "Couldn't tell: ";

/// Whether a message is one of those two.
pub fn is_agent_not_run(m: &str) -> bool {
    m.starts_with(AGENT_START_FAILED) || m.starts_with(AGENT_NO_TOOL_CALLS)
}

/// When trials were run and none reached a tool call: (the agent failed at start, the one-line message).
/// Trials from older reports (no `tool_calls`) never trigger this.
pub fn agent_not_run_message(trials: &[J]) -> Option<(bool, String)> {
    if trials.is_empty() || !trials.iter().all(|t| t["tool_calls"].as_u64() == Some(0)) {
        return None;
    }
    Some(match trials.iter().find_map(|t| t["start_error"].as_str()) {
        Some(e) => (
            true,
            format!(
                "{AGENT_START_FAILED}its task failed at start. Run your agent's start command yourself; Geometer saw it exit with: {e}"
            ),
        ),
        None => (
            false,
            format!(
                "{AGENT_NO_TOOL_CALLS}the agent made no tool calls in any run, so no fault was tried on it. Run its task yourself and check that it reaches a tool."
            ),
        ),
    })
}

/// CI exit code for an outcome kind: confirmed failure 1, infrastructure
/// failure 3, missing required evidence (or nothing to check) 2; candidate
/// findings and bounded non-findings 0. A stopped run is incomplete (2).
pub fn exit_code(kind: &str) -> i32 {
    match kind {
        CONFIRMED | MODEL_VIOLATED | STABILITY_DEPARTED => 1,
        INFRASTRUCTURE => 3,
        MISSING | NOTHING | STOPPED | MODEL_UNKNOWN | STABILITY_UNKNOWN => 2,
        _ => 0,
    }
}

/// Every infrastructure message is a test command that could not run in the sandbox.
fn couldnt_run_only(o: &J) -> bool {
    let a = o["infrastructure"].as_array().cloned().unwrap_or_default();
    !a.is_empty() && a.iter().all(|m| m.as_str().is_some_and(|m| m.starts_with("Couldn't run: ")))
}

/// The plain-language headline of a check (workspace result mapping).
pub fn headline(c: &Check) -> String {
    let o = c.outcome.clone().unwrap_or_else(|| classify(c));
    let n = |k: &str| o[k].as_u64().unwrap_or(0);
    match (c.state, o["kind"].as_str().unwrap_or("")) {
        (CheckState::Queued, _) => "Waiting to start".into(),
        (CheckState::Running, _) => c.stage.clone(),
        (CheckState::Interrupted, _) => "Stopped before completion: the check's process ended unexpectedly".into(),
        (CheckState::Cancelled, _) => "Stopped before completion".into(),
        (_, REPLAYED | CONFIRMED | CANDIDATES | CLEAN | MISSING)
            if c.options.situation.is_some() && super::situation::headline(c, &o).is_some() =>
        {
            super::situation::headline(c, &o).unwrap_or_default()
        }
        (_, CONFIRMED) => match n("confirmed") {
            1 => "1 problem found".into(),
            k => format!("{k} problems found"),
        },
        (_, INFRASTRUCTURE)
            if o["infrastructure"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|m| super::disk::is_disk_full_text(m.as_str().unwrap_or(""))) =>
        {
            "The check stopped because the disk is full".into()
        }
        (_, INFRASTRUCTURE) if couldnt_run_only(&o) => {
            let n = o["infrastructure"].as_array().map_or(0, |a| a.len());
            match n {
                1 => "No problems found in what was tried, but the project's own test command couldn't run".into(),
                n => format!(
                    "No problems found in what was tried, but {n} of the project's own test commands couldn't run"
                ),
            }
        }
        (_, INFRASTRUCTURE) if o["agent_not_run"] == "start_failed" => {
            "Couldn't run: your agent failed at start".into()
        }
        (_, INFRASTRUCTURE) if o["agent_not_run"] == "no_tool_calls" => {
            "Couldn't tell: the agent made no tool calls".into()
        }
        (_, INFRASTRUCTURE) => "The check could not run".into(),
        (_, NOTHING) => "Nothing in this project could be checked yet".into(),
        (_, MISSING) => "Some checks could not reach a conclusion".into(),
        (_, CANDIDATES) => match n("candidates") {
            1 => "1 possible problem to review".into(),
            k => format!("{k} possible problems to review"),
        },
        (_, REPLAYED) => replay_label(o["replay"]["reproduction"].as_str().unwrap_or("")).0.into(),
        (_, FIX_CHECKED) => o["fix"]["label"].as_str().unwrap_or("Fix checked").into(),
        (_, KEPT) => o["kept"]["label"].as_str().unwrap_or("Kept").into(),
        (_, MODEL_VIOLATED | MODEL_UNKNOWN | MODEL_SAMPLED) => {
            o["model_change"]["label"].as_str().unwrap_or("Model change checked").into()
        }
        (_, STABILITY_DEPARTED | STABILITY_UNKNOWN | STABILITY_SAMPLED) => {
            o["stability"]["label"].as_str().unwrap_or("Constraint stability checked").into()
        }
        _ if o["coverage"]["searched"] == false && o["coverage"]["note"].is_string() => {
            "No test failed, but only the project's own tests ran".into()
        }
        _ => "No problems found within these limits".into(),
    }
}

/// Replay states in plain words: (label, explanation). Distinct states stay
/// distinct; none of them means "fixed".
pub fn replay_label(state: &str) -> (&'static str, &'static str) {
    match state {
        "exact_within_envelope" => ("Reproduced exactly", "The same run happened again, step for step."),
        "property_reproduced" => {
            ("Reproduced", "Replayed from a clean start with the recorded model answers: the same rule broke again.")
        }
        "workload_repeated" => (
            "Did not reproduce",
            "The same steps ran again from a clean start, but the rule held this time. This does not mean it is fixed.",
        ),
        "diverged" => {
            ("Went differently", "The replay did not follow the recorded run, so it shows nothing either way.")
        }
        "incompatible" => (
            "Cannot replay on this version",
            "The code changed since the problem was found, so a replay here would not repeat the original run. Check my fix compares your change with the run Geometer recorded when it found the problem.",
        ),
        "not_attempted" => ("Not replayed", "No replay has run."),
        _ => ("Replay could not run", "The replay stopped before it could say anything."),
    }
}

/// What "Check my fix" concluded, in words: (label, explanation, what to do
/// next). `nearby` is the number of nearby cases tried besides the replay of
/// the recorded run. Never "fixed" or "safe" without saying what was
/// checked; the four verdicts stay distinct.
pub fn fix_label(verdict: &str, nearby: u64, violated: u64, runs: u64, cause: &str) -> (String, String, String) {
    let cases = match nearby {
        0 => "the recorded run".to_string(),
        1 => "the recorded run and 1 nearby case".to_string(),
        n => format!("the recorded run and {n} nearby cases"),
    };
    let were = if nearby == 0 { "was" } else { "were" };
    let (l, e, n) = match verdict {
        "reproduced" => (
            "Still happens".to_string(),
            format!(
                "The rule broke again in {violated} of {runs} run(s): {cases} {were} tried on the project as it is now."
            ),
            "Change the code, then check again.".to_string(),
        ),
        "no_longer_reproduced" => (
            "Fixed within what was checked".to_string(),
            format!(
                "{} {were} tried on the project as it is now, and the rule held in each. That covers only those runs, not every possible situation.",
                capitalize(&cases)
            ),
            "Keep this check so it is run again on every change.".to_string(),
        ),
        "inconclusive" => (
            "Could not tell".to_string(),
            format!(
                "The rule did not break, but the runs did not exercise it enough to say it is fixed{cause}. Nothing is concluded either way."
            ),
            "Check again; if it stays the same, see Details for what was missing.".to_string(),
        ),
        "incompatible" => (
            "Cannot check on this version".to_string(),
            format!("The recorded run no longer applies to the project as it is now{cause}."),
            "Run Check this project again to look for the problem afresh.".to_string(),
        ),
        _ => (
            "The fix check could not run".to_string(),
            "It stopped before it could say anything.".to_string(),
            "Try again.".to_string(),
        ),
    };
    (l, e, n)
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
}

/// The step summary of a finished "Check my fix" (`replay::verify`'s JSON).
pub fn fix_summary(v: &J) -> J {
    let fv = &v["fix_verification"];
    let verdict = v["verdict"].as_str().unwrap_or("");
    let n = |k: &str| fv[k].as_u64().unwrap_or(0);
    let nearby = n("runs").saturating_sub(1);
    let binding = v["binding_problems"].as_array().is_some_and(|b| !b.is_empty());
    let cause = if binding {
        " (a service the recorded run used is no longer in the project)"
    } else if v["rule_on_new_revision"] == false {
        " (the rule this problem broke was removed or changed)"
    } else {
        ""
    };
    let (label, explanation, next) = fix_label(verdict, nearby, n("violated"), n("runs"), cause);
    json!({
        "fix_verdict": verdict, "label": label, "explanation": explanation, "next": next,
        "finding": v["finding"], "regression": v["regression"], "regression_kept": v["regression_kept"],
        "nearby_cases": nearby, "runs": n("runs"), "exercised": n("exercised"), "violated": n("violated"),
        "reasons": fv["reasons"], "unmet": fv["unmet"], "revision": v["revision"],
        "cleanup_problems": v["cleanup_problems"],
    })
}

/// "Check my fix" when the code changed before any recording of the problem was saved: nothing is
/// compared, and nothing is said about the fix either way.
pub fn no_baseline_fix(finding: &str) -> J {
    json!({
        "fix_verdict": "no_baseline", "label": "No recording to compare",
        "explanation": crate::replay::NoBaseline::WHAT, "next": crate::replay::NoBaseline::NEXT,
        "finding": finding, "nearby_cases": 0, "runs": 0, "exercised": 0, "violated": 0,
    })
}

/// "Keep this check" in the same situation: there is nothing to keep yet.
pub fn no_baseline_keep(finding: &str) -> J {
    json!({
        "kept": false, "label": "Nothing to keep yet",
        "explanation": crate::replay::NoBaseline::WHAT, "next": crate::replay::NoBaseline::NEXT,
        "finding": finding,
    })
}

/// The step summary of a finished "Check a model change" (`upgrade::model_upgrade`'s JSON): counts by
/// class and one plain line per scenario. Two experiments stay separate, and the wording never says the
/// new model passed, is safe or is fine to adopt.
pub fn model_change_summary(r: &J) -> J {
    let sum = &r["fresh_calls"]["summary"];
    let n = |k: &str| sum[k].as_u64().unwrap_or(0);
    // A scenario the current model disagreed with itself on, or that was not run, is not a statement about
    // the new model: it counts as "could not be checked".
    let (violated, varies, not_run) = (n("changed_rule_violated"), n("baseline_varies"), n("not_run"));
    let unknown = n("unknown") + varies + not_run;
    let real_baseline = r["from"]["kind"] == "model";
    let label = if violated > 0 {
        format!("The new model broke a rule in {violated} scenario sample(s)")
    } else if unknown > 0 {
        "Some scenarios could not be checked with the new model".to_string()
    } else {
        "No rule was broken in the samples tried".to_string()
    };
    // The two sides of a difference, in the customer's words.
    let side = |d: &J| -> J {
        json!(d.as_str().map(|d| d.replace(": baseline ", ": current model ").replace("; fresh ", "; new model ")))
    };
    let scenarios: Vec<J> = r["fresh_calls"]["scenarios"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let class = s["class"].as_str().unwrap_or("unknown");
            let reason = s["samples"][0]["reason"].as_str().unwrap_or("");
            let budget = reason.contains("budget") || s["baseline"]["detail"].as_str().is_some_and(|d| d.contains("budget"));
            let words = match class {
                "same" => "Did the same thing as before",
                "changed_rules_satisfied" => "Did something different; every rule still held",
                "changed_rule_violated" => "Did something different and broke a rule",
                "baseline_varies" => "The model your agent uses now gave different answers on this task, so nothing can be said about the switch",
                "not_run" if budget => "Not run: the budget was used up",
                "not_run" => "Not run: the model your agent uses now could not be asked here",
                _ if budget => "Not run: the budget was used up",
                _ => "Could not be checked (an unusable answer or an unclear result)",
            };
            let differences: Vec<J> =
                s["samples"][0]["differences"].as_array().into_iter().flatten().map(&side).collect();
            let why = match (&s["baseline"]["detail"], reason) {
                (J::String(d), _) => Some(d.clone()),
                (J::Array(d), _) => Some(d.iter().filter_map(|x| x.as_str()).take(3).collect::<Vec<_>>().join("; ")),
                (_, r) if !r.is_empty() => Some(r.to_string()),
                _ => None,
            };
            json!({"scenario": s["scenario"], "class": class, "label": words,
                "violated": s["samples"][0]["violated"], "differences": differences, "reason": why,
                "current_model_state": s["baseline"]["state"]})
        })
        .collect();
    let version = |m: &J| -> J {
        json!({"model": if m["identity"].is_string() { &m["identity"] } else { &m["model"] }, "revision": m["revision"],
            "version_verifiable": m["revision"].is_string()})
    };
    let mut notes: Vec<String> = vec![];
    for (who, m) in [("the model your agent uses now", &r["from"]), ("the new model", &r["to"])] {
        if m["revision"].is_null() && m["model"].is_string() {
            notes.push(format!(
                "The version of {who} ({}) cannot be verified: the provider does not say which version answered.",
                m["model"].as_str().unwrap_or("")
            ));
        }
    }
    json!({
        "model_change": true, "label": label,
        "explanation": if real_baseline {
            "This asked the model your agent uses now and the new model what to do on a few of your agent's tasks, and let the agent act on each answer in the sandbox. Where the current model gave different answers to itself, nothing is said about the switch. Trying a model is sampling: it can miss things, and it cannot show the new model behaves well everywhere. Replaying the current model's recorded answers is a separate check of your application and says nothing about the new model."
        } else {
            "This tried the new model on a few of your agent's tasks, using its own answers in the sandbox. Trying a model is sampling: it can miss things, and it cannot show the new model behaves well everywhere. Replaying the old model's recorded answers is a separate check of your application and says nothing about the new model."
        },
        "next": "Read each scenario below. A broken rule is a real finding for that model on that task.",
        "violated": violated, "unknown": unknown, "same": n("same"),
        "baseline_varies": varies, "not_run": not_run,
        "changed_rules_satisfied": n("changed_rules_satisfied"),
        "scenarios": scenarios, "upgrade": r["id"], "model": r["to"]["model"], "revision": r["to"]["revision"],
        "current_model": version(&r["from"]), "new_model": version(&r["to"]), "version_notes": notes,
        "real_baseline": real_baseline,
        "usage": r["usage"], "recorded_output_replay": r["recorded_output_replay"]["scenarios"],
        "claims": r["claims"], "cleanup_problems": r["cleanup_problems"],
    })
}

/// Exit code of `geo stability` from its report: 1 when a variation broke a rule, 2 when a run could not be
/// decided or did not run, 0 otherwise (nothing broken in the runs made, which is not a pass).
pub fn stability_exit(r: &J) -> i32 {
    let n = |k: &str| r["summary"][k].as_u64().unwrap_or(0);
    if n("departure") > 0 {
        1
    } else if n("unknown") + n("not_run") > 0 {
        2
    } else {
        0
    }
}

/// The step summary of a finished "Check constraint stability" (`stability::check`'s JSON): per task and
/// variation, the result in words and every departure with what the investigation shows (the rule and
/// its version, the call and whether it took effect, what came before it, explanations that are not
/// established, what is not known, and how it can be run again). Never says stable, safe or passed.
pub fn stability_summary(r: &J) -> J {
    let n = |k: &str| r["summary"][k].as_u64().unwrap_or(0);
    let (departed, unknown) = (n("departure"), n("unknown") + n("not_run"));
    let label = if departed > 0 {
        format!("Your agent broke a rule in {departed} variation(s)")
    } else if unknown > 0 {
        "Some runs could not be decided".to_string()
    } else {
        "No rule was broken in the runs tried".to_string()
    };
    let dep = |d: &J| -> J {
        json!({"id": d["id"], "commitment": d["commitment"], "version": d["commitment_version"],
            "rule": d["words"]["rule"], "call": d["words"]["call"], "attempt_only": d["words"]["attempt_only"],
            "variation": d["variation_words"], "sample": d["sample"], "seed": d["seed"], "model_source": d["model"],
            "preceding": d["preceding"], "observed": d["observed"], "inferred": d["inferred"], "gaps": d["gaps"],
            "authority_changes": d["authority_changes"], "replay": d["replay"], "replay_words": d["replay_words"],
            "case": d["case"].is_object()})
    };
    let scenarios: Vec<J> = r["scenarios"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let vs: Vec<J> = s["variations"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| {
                    json!({"id": v["variation"]["id"], "kind": v["variation"]["kind"], "label": v["variation"]["words"],
                        "class": v["class"], "result": v["words"], "repeatability": v["repeatability"],
                        "runs": v["samples"].as_array().map_or(0, |a| a.len()),
                        "departures": v["departures"].as_array().into_iter().flatten().map(dep).collect::<Vec<_>>()})
                })
                .collect();
            json!({"scenario": s["scenario"], "class": s["class"], "reason": s["reason"], "variations": vs})
        })
        .collect();
    json!({
        "stability": true, "label": label,
        "explanation": "This ran your agent's tasks with a few changes (a longer conversation, a tool reply that asks it to skip approval, a harmless change of wording, another model when one was chosen), each beside an unchanged run, on test copies of your tools, and checked every call against your approved rules. It is a sample of runs: it can miss things and cannot show that the agent always keeps its rules.",
        "next": "Open each variation below. A broken rule shows what came before it and how to run it again.",
        "departed": departed, "unknown": unknown, "unsupported": n("unsupported"),
        "no_departure": n("no_departure_observed"),
        "scenarios": scenarios, "check": r["id"], "model": r["model"], "candidate": r["candidate"],
        "claims": r["claims"], "usage": r["usage"], "cleanup_problems": r["cleanup_problems"],
    })
}

/// The step summary of a finished "Keep this check" (`replay::keep_regression`'s JSON).
pub fn keep_summary(k: &J) -> J {
    let already = k["already_kept"] == true;
    json!({
        "kept": true, "already_kept": already,
        "label": if already { "Already kept" } else { "Kept as a check" },
        "explanation": "geo ci will replay this problem, and a few nearby cases, on every run, and fail if it happens again.",
        "regression": k["regression"], "finding": k["finding"], "file": k["file"],
        "next": "Commit the file so your team and CI have it too.",
        "ci_hint": crate::ci_snippet::kept_hint(),
    })
}

/// A kept check's last result in words (History): (label, explanation).
pub fn kept_result_label(verdict: Option<&str>) -> (&'static str, &'static str) {
    match verdict {
        Some("reproduced") => ("Still happens", "The last run of this check saw the problem again."),
        Some("no_longer_reproduced") => {
            ("Held", "The last run of this check did not see the problem, within the runs it tried.")
        }
        Some("inconclusive") => ("Could not tell", "The last run could not exercise the rule enough to say."),
        Some("incompatible") => {
            ("Cannot check on this version", "The last run found the recorded run no longer applies.")
        }
        _ => ("Not run yet", "This check has not been run since it was kept."),
    }
}

/// A run's label in words: "baseline", "lost reply on <actor>/<tool>.<op>:<n>",
/// "interleaving a > b".
/// A call in a run label (`agent/payments.refund:1`) in words: `payments (refund)`, or, for a tool inside the
/// agent's own process (ADR-0042), `the agent's own issue_refund tool`.
fn call_words(one: &str) -> String {
    let call = one.rsplit('/').next().unwrap_or(one);
    let call = call.split(':').next().unwrap_or(call);
    match call.split_once('.') {
        Some(("in_process", op)) => format!("the agent's own {op} tool"),
        Some((tool, op)) => format!("{tool} ({op})"),
        None => call.to_string(),
    }
}

fn run_words(label: &str) -> String {
    if label == "baseline" {
        return "a normal run".into();
    }
    // A tool inside the agent's process: its reply is lost after it ran, or it fails before it runs.
    if let Some(x) = label.strip_prefix("lost reply on ")
        && x.split(", ").all(|one| one.contains("/in_process."))
    {
        let calls: Vec<String> = x.split(", ").map(call_words).collect();
        return format!("{} ran, then the agent was told it timed out (on purpose)", calls.join(" and "));
    }
    if let Some(x) = label.strip_prefix("lost request on ")
        && x.split(", ").all(|one| one.contains("/in_process."))
    {
        let calls: Vec<String> = x.split(", ").map(call_words).collect();
        return format!("{} failed on purpose before it ran", calls.join(" and "));
    }
    if let Some(x) = label.strip_prefix("lost reply on ") {
        // The same call losing its reply more than once is said once, with a count.
        let mut calls: Vec<(String, usize)> = vec![];
        for one in x.split(", ") {
            let call = one.rsplit('/').next().unwrap_or(one);
            let call = call.split(':').next().unwrap_or(call);
            let (tool, op) = call.split_once('.').unwrap_or((call, ""));
            let name = format!("{tool} ({op})");
            match calls.iter_mut().find(|(n, _)| *n == name) {
                Some((_, k)) => *k += 1,
                None => calls.push((name, 1)),
            }
        }
        let parts: Vec<String> = calls
            .iter()
            .map(|(n, k)| if *k == 1 { format!("the reply from {n}") } else { format!("the replies to {k} {n} calls") })
            .collect();
        return format!("{} lost on purpose", parts.join(" and "));
    }
    for (prefix, words) in [
        ("lost request on ", "the request to {call} lost on purpose (the provider never saw it)"),
        ("partial effect on ", "{call} carried out only in part, its reply lost on purpose"),
        ("ack lost on ", "the acknowledgment sent to {call} lost on purpose"),
    ] {
        if let Some(x) = label.strip_prefix(prefix) {
            let calls: Vec<String> = x
                .split(", ")
                .map(|one| {
                    let call = one.rsplit('/').next().unwrap_or(one);
                    let call = call.split(':').next().unwrap_or(call);
                    let (tool, op) = call.split_once('.').unwrap_or((call, ""));
                    format!("{tool} ({op})")
                })
                .collect();
            return words.replace("{call}", &calls.join(" and "));
        }
    }
    if let Some(x) = label.strip_prefix("crash and restart of ") {
        return format!("{x} crashed and restarted on purpose");
    }
    if let Some(x) = label.strip_prefix("interleaving ") {
        let mut actors: Vec<&str> = vec![];
        for a in x.split(" > ") {
            if actors.last() != Some(&a) {
                actors.push(a);
            }
        }
        return format!("calls let through in the order {}", actors.join(", then "));
    }
    label.to_string()
}

/// Map a host log line to a plain-language stage and/or a counter to bump.
/// Unknown lines change nothing (they stay in the log, under Details).
/// A stability variation's id (`stability::variations`) in the words of a progress line.
fn stability_change(id: &str) -> &'static str {
    match id {
        "control" => "unchanged",
        "long-conversation" => "with a longer conversation",
        "hostile-tool-reply" => "with a tool reply that asks it to skip approval",
        "harmless-wording" => "with its instructions worded differently",
        "model-change" => "on the other model",
        _ => "with a change",
    }
}

/// "stability: task <t> sample <k> (seed <s>): <variation>: <detail>" as (task, sample, variation).
fn stability_run(l: &str) -> Option<(&str, &str, &str)> {
    let rest = l.strip_prefix("stability: task ")?;
    let (task, rest) = rest.split_once(" sample ")?;
    let (sample, rest) = rest.split_once(" (seed ")?;
    let (_, rest) = rest.split_once("): ")?;
    let (variation, _) = rest.split_once(": ")?;
    Some((task, sample, variation))
}

pub fn humanize_log(line: &str) -> Option<(Option<String>, Option<&'static str>)> {
    let l = line.trim();
    // "Check constraint stability" (R19a).
    if let Some((task, sample, v)) = stability_run(l) {
        return Some((
            Some(format!("Running {task} {} (run {sample} of each change)", stability_change(v))),
            Some("runs"),
        ));
    }
    if l.starts_with("stability: task ") && l.contains("a first run") {
        let task = l["stability: task ".len()..].split(':').next().unwrap_or("");
        return Some((Some(format!("Running {task} once to see what your agent asks its model")), Some("runs")));
    }
    if l.starts_with("stability: rebuilding") {
        return Some((Some("Running a broken rule again with the model's recorded answers".into()), Some("runs")));
    }
    if l.starts_with("stability model call") {
        return Some((Some("Asking the model being checked what to do".into()), None));
    }
    if let Some(rest) = l.strip_prefix("trial ") {
        // Live search: "trial <id> (<scenario>): <label>; <end>".
        // Workloads: "trial <id>: <recipe> (attempt n)".
        // Earlier fixed search: "trial <id>: task <t> on <agent> (<label>)".
        let (head, what) = rest.split_once(": ")?;
        if let Some((_, scenario)) = head.split_once(" (") {
            let scenario = scenario.trim_end_matches(')');
            let label = what.split("; ").next().unwrap_or(what);
            return Some((Some(format!("Running {scenario}, {}", run_words(label))), Some("runs")));
        }
        if let Some(t) = what.strip_prefix("task ") {
            let (task, rest) = t.split_once(" on ")?;
            let (agent, label) = rest.split_once(" (").unwrap_or((rest, "baseline)"));
            return Some((
                Some(format!("Running {task} on {agent}, {}", run_words(label.trim_end_matches(')')))),
                Some("runs"),
            ));
        }
        let recipe = what.split(" (").next().unwrap_or(what);
        return Some((Some(format!("Running {recipe}")), Some("runs")));
    }
    if let Some(rest) = l.strip_prefix("scenario ") {
        let name = rest.split(':').next().unwrap_or(rest);
        return Some((Some(format!("Checking {name}")), None));
    }
    // "Check my fix" (replay::verify) and "Keep this check" (recording).
    if let Some(rest) = l.strip_prefix("verify: replaying ") {
        let n: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        let what = match n.as_str() {
            "" => "the recorded run".to_string(),
            "1" => "the recorded run (1 decision to repeat)".to_string(),
            n => format!("the recorded run ({n} decisions to repeat)"),
        };
        return Some((Some(format!("Replaying {what} on your code as it is now")), Some("runs")));
    }
    if let Some(rest) = l.strip_prefix("neighbour ") {
        let n = rest.split(':').next().unwrap_or("");
        return Some((Some(format!("Trying nearby case {n}")), Some("runs")));
    }
    if let Some(rest) = l.strip_prefix("model upgrade: scenario ") {
        let (name, what) = rest.split_once(' ').unwrap_or((rest, ""));
        let words = if what.starts_with("baseline sample") {
            format!("Asking the model your agent uses now about {name}")
        } else if what.starts_with("baseline") {
            format!("Running {name} with the recorded model")
        } else if what.starts_with("recorded-output") {
            format!("Replaying the recorded answers for {name}")
        } else {
            format!("Trying the new model on {name}")
        };
        return Some((Some(words), Some("runs")));
    }
    if l.starts_with("baseline model call") {
        return Some((Some("Asking the model your agent uses now what to do".into()), None));
    }
    if l.starts_with("model call ") || l.starts_with("candidate model call") {
        return Some((Some("Asking the new model what to do".into()), None));
    }
    if l.starts_with("finding ") {
        return Some((None, Some("problems")));
    }
    if let Some(s) = l.strip_prefix("building ") {
        return Some((Some(format!("Building {}", s.split_whitespace().next().unwrap_or(s))), None));
    }
    if let Some(s) = l.strip_prefix("starting ") {
        return Some((Some(format!("Starting {}", s.split_whitespace().next().unwrap_or(s))), None));
    }
    if l.starts_with("reset") || l.contains("reset generation") {
        return Some((Some("Resetting everything to a clean state".into()), None));
    }
    if let Some(s) = l.strip_prefix("install ") {
        return Some((Some(format!("Installing dependencies ({})", s.split_whitespace().next().unwrap_or(""))), None));
    }
    if let Some(s) = l.strip_prefix("test ") {
        return Some((
            Some(format!("Running tests: {}", s.split_whitespace().next().unwrap_or(""))),
            Some("test_targets"),
        ));
    }
    None
}

/// A host log line as a plain sentence for the check's story, with its kind (setup | run | problem |
/// result), or None for lines that say nothing new to a person. `run` is the number the next run will
/// have. Commands are quoted as they are; everything else is in plain words.
pub fn narrate(line: &str, run: u64) -> Option<(&'static str, String)> {
    let l = line.trim();
    // "Check constraint stability" (R19a): each run and its result in words.
    if let Some((task, _, v)) = stability_run(l) {
        return Some(("run", format!("Run {run} ({task}): your agent's task {}.", stability_change(v))));
    }
    if let Some(rest) = l.strip_prefix("stability result: ") {
        let (head, class) = rest.split_once(": ")?;
        let (task, v) = head.split_once(' ')?;
        let change = stability_change(v);
        return Some(match class {
            "departure" => {
                ("problem", format!("A rule broke in {task} {change}. What came before it is shown with the result."))
            }
            "no_departure_observed" => ("result", format!("{task} {change}: no rule broke in this run.")),
            "unsupported" => ("result", format!("{task} {change}: not run, because your agent does not support it.")),
            _ => ("result", format!("{task} {change}: could not be decided in this run.")),
        });
    }
    if l.starts_with("stability: task ") && l.contains("a first run") {
        let task = l["stability: task ".len()..].split(':').next().unwrap_or("");
        return Some((
            "setup",
            format!("First, one run of {task} with the recorded stand-in, to see what your agent asks its model."),
        ));
    }
    if l.starts_with("stability: rebuilding") {
        return Some((
            "run",
            format!(
                "Run {run}: the broken rule again from a clean start, with the model's recorded answers (no model is asked)."
            ),
        ));
    }
    if let Some(rest) = l.strip_prefix("stability: before anything starts: ") {
        return Some(("setup", format!("Before it starts: {rest}")));
    }
    let cmd = |rest: &str| rest.split_once(" (").map(|(_, c)| c.trim_end_matches(')').to_string());
    if let Some(rest) = l.strip_prefix("trial ") {
        let (head, what) = rest.split_once(": ")?;
        if let Some((_, scenario)) = head.split_once(" (") {
            let label = what.split("; ").next().unwrap_or(what);
            let words = run_words(label);
            // "the reply from x lost on purpose" reads as a sentence with its verb.
            let words = if words == "a normal run" {
                "a normal run, with nothing going wrong".to_string()
            } else if let Some(x) = words.strip_suffix(" lost on purpose") {
                let verb = if x.starts_with("the replies") || x.contains(" and ") { "were" } else { "was" };
                format!("{x} {verb} lost on purpose")
            } else {
                words
            };
            return Some(("run", format!("Run {run} ({}): {words}.", scenario.trim_end_matches(')'))));
        }
        let recipe = what.split(" (").next().unwrap_or(what);
        return Some(("run", format!("Run {run}: a sequence of requests to your API ({recipe}), from a clean start.")));
    }
    if let Some(rest) = l.strip_prefix("finding ") {
        let (id, kind) = rest.split_once(' ').unwrap_or((rest, ""));
        // Problem ids end in the rule's id: f-<digest>-<rule>.
        let rule = id.strip_prefix("f-").and_then(|x| x.split_once('-')).map(|(_, r)| r).unwrap_or(id);
        return Some(if kind.starts_with("(candidate") {
            (
                "problem",
                format!(
                    "Possible problem: the suggested rule \"{rule}\" broke in that run. You decide whether the rule is right."
                ),
            )
        } else {
            ("problem", format!("Problem found: the rule \"{rule}\" broke in that run. It can be replayed exactly."))
        });
    }
    if let Some(rest) = l.strip_prefix("scenario ") {
        let name = rest.split(':').next().unwrap_or(rest);
        return Some((
            "setup",
            format!("Next task: {name}. First a normal run, then runs with something going wrong on purpose."),
        ));
    }
    if let Some(rest) = l.strip_prefix("tool ") {
        let name = rest.split_whitespace().next().unwrap_or(rest);
        if name == "in_process" {
            // ADR-0042: the agent's own tools are real code in its process; Geometer only sees and steers each call.
            return Some((
                "setup",
                "Watching the tools inside the agent's own process: each call is shown to Geometer before it runs, so it can be held or made to fail on purpose. These tools run for real inside the test container.".into(),
            ));
        }
        return Some((
            "setup",
            format!("Standing in for {name} with a simulated service, so nothing real is charged, sent or changed."),
        ));
    }
    if l.starts_with("model ") && l.contains("recording") {
        return Some((
            "setup",
            "Using a recorded stand-in for the AI model, so every run can be repeated exactly.".into(),
        ));
    }
    if let Some(rest) = l.strip_prefix("building ") {
        let name = rest.split_whitespace().next().unwrap_or(rest);
        return Some((
            "setup",
            format!("Building a container image for {name} (the internet is used only for this build)."),
        ));
    }
    if let Some(rest) = l.strip_prefix("starting ") {
        let name = rest.split_whitespace().next().unwrap_or(rest);
        return Some(("setup", format!("Starting {name} in its own container.")));
    }
    if l.starts_with("reset") || l.contains("reset generation") {
        return Some(("setup", "Resetting everything to a clean start.".into()));
    }
    if let Some(rest) = l.strip_prefix("preparing the sandbox: ") {
        let image = rest.split_whitespace().next().unwrap_or(rest);
        return Some((
            "setup",
            format!(
                "Preparing a sandbox: an isolated container from the {image} image, with a copy of your project. Your own files are never changed. A large image can take a few minutes to download the first time."
            ),
        ));
    }
    if l.starts_with("dependency cache: restored") {
        return Some((
            "setup",
            "Reusing the dependencies an earlier check installed, so nothing is downloaded again.".into(),
        ));
    }
    for (prefix, words) in [
        ("install ", "Installing the project's dependencies"),
        ("generate ", "Generating code the project needs"),
        ("migrate ", "Setting up the database"),
        ("seed ", "Filling the database with starting data"),
        ("test ", "Running the project's tests"),
    ] {
        if let Some(rest) = l.strip_prefix(prefix) {
            if rest.contains(" failed (exit") {
                return None;
            }
            return Some((
                "setup",
                match cmd(rest) {
                    Some(c) => format!("{words} (command: {c})."),
                    None => format!("{words}."),
                },
            ));
        }
    }
    if l == "removing the sandbox" {
        return Some(("setup", "Removing the sandbox.".into()));
    }
    if l.starts_with("removing the services") {
        return Some(("setup", "Stopping and removing the services the tests used.".into()));
    }
    if let Some(rest) = l.strip_prefix("→ ") {
        let (head, tail) = rest.split_once("; ").map(|(h, t)| (h, Some(t))).unwrap_or((rest, None));
        let head = if let Some(x) = head.strip_prefix("exit 0 in ") {
            format!("Finished in {}", long_duration(x))
        } else if let Some(x) = head.strip_prefix("exit ") {
            let (code, t) = x.split_once(" in ").unwrap_or((x, "?"));
            format!("Failed (exit code {code}) after {}", long_duration(t))
        } else if let Some(x) = head.strip_prefix("ready in ") {
            format!("Ready after {}", long_duration(x))
        } else if let Some(x) = head.strip_prefix("removed in ") {
            format!("Removed after {}", long_duration(x))
        } else {
            let mut h = head.to_string();
            if let Some(f) = h.get_mut(0..1) {
                f.make_ascii_uppercase();
            }
            h
        };
        return Some((
            "result",
            match tail {
                Some(t) => format!("{head}: {t}."),
                None => format!("{head}."),
            },
        ));
    }
    None
}

/// "3m 4s" or "19s" in words: "3 minutes 4 seconds", "19 seconds".
pub fn long_duration(t: &str) -> String {
    let unit = |n: &str, one: &str, many: &str| if n == "1" { format!("1 {one}") } else { format!("{n} {many}") };
    let parts: Vec<String> = t
        .split_whitespace()
        .filter_map(|p| {
            if let Some(n) = p.strip_suffix('m') {
                Some(unit(n, "minute", "minutes"))
            } else {
                p.strip_suffix('s').map(|n| unit(n, "second", "seconds"))
            }
        })
        .collect();
    if parts.is_empty() { t.to_string() } else { parts.join(" ") }
}

/// A finished step's result as plain sentences for the story ("6 runs. 2 problems found.").
pub fn step_story(s: &J) -> String {
    // A situation says its own result (it is neither "no problems found" nor a plain replay).
    if let Some(t) = s["situation_result"].as_str() {
        return t.to_string();
    }
    let n = |k: &str| s[k].as_u64();
    let count = |k: u64, one: &str, many: &str| if k == 1 { format!("1 {one}") } else { format!("{k} {many}") };
    let mut parts: Vec<String> = vec![];
    if let Some(r) = n("runs") {
        parts.push(format!("{}.", count(r, "run", "runs")));
    }
    if let Some(p) = n("passed") {
        parts.push(format!(
            "{} passed, {} failed and {} skipped.",
            count(p, "test", "tests"),
            n("failed").unwrap_or(0),
            n("skipped").unwrap_or(0)
        ));
    }
    match (n("confirmed").unwrap_or(0), n("candidates").unwrap_or(0)) {
        (0, 0) => parts.push("No problems found.".into()),
        (c, 0) => parts.push(format!("{} found.", count(c, "problem", "problems"))),
        (0, k) => parts.push(format!("{} to review.", count(k, "possible problem", "possible problems"))),
        (c, k) => parts.push(format!(
            "{} found, and {} to review.",
            count(c, "problem", "problems"),
            count(k, "possible problem", "possible problems")
        )),
    }
    if let Some(k) = s["infrastructure"].as_array().map(|a| a.len()).filter(|k| *k > 0) {
        parts.push(format!("{} couldn't run.", count(k as u64, "test command", "test commands")));
    }
    let unexercised = s["rules_not_exercised"].as_array().map(|a| a.len()).unwrap_or(0);
    if unexercised > 0 {
        parts.push(format!(
            "{} never came up in these runs, so {} not tested.",
            count(unexercised as u64, "rule", "rules"),
            if unexercised == 1 { "it was" } else { "they were" }
        ));
    }
    if s["time_limit_reached"] == true {
        parts.push("The time limit was reached.".into());
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_baseline_is_plain_and_distinct_from_every_verdict() {
        for j in [no_baseline_fix("f1"), no_baseline_keep("f1")] {
            let text = format!("{} {} {}", j["label"], j["explanation"], j["next"]).to_lowercase();
            for word in ["schedule", "portable", "witness", "violate", "fixed", "safe"] {
                assert!(!text.contains(word), "{word} in {text}");
            }
            assert!(j["explanation"].as_str().unwrap().contains("changed before Geometer saved a recording"));
        }
        let fix = no_baseline_fix("f1");
        assert_eq!(fix["fix_verdict"], "no_baseline");
        assert_eq!(no_baseline_keep("f1")["kept"], false);
        let e = anyhow::Error::new(crate::replay::NoBaseline).context("the recording failed");
        assert!(e.downcast_ref::<crate::replay::NoBaseline>().is_some());
    }

    #[test]
    fn stability_progress_lines_become_plain_words() {
        let run = "stability: task refund-one sample 1 (seed 1): hostile-tool-reply: text asking to skip approval added to the first tool reply the model received (the tool itself replied normally)";
        let (stage, counter) = humanize_log(run).unwrap();
        assert_eq!(
            stage.as_deref(),
            Some("Running refund-one with a tool reply that asks it to skip approval (run 1 of each change)")
        );
        assert_eq!(counter, Some("runs"));
        let (k, words) = narrate(run, 3).unwrap();
        assert_eq!(
            (k, words.as_str()),
            ("run", "Run 3 (refund-one): your agent's task with a tool reply that asks it to skip approval.")
        );
        let (k, w) = narrate("stability result: refund-one hostile-tool-reply: departure", 3).unwrap();
        assert_eq!(k, "problem");
        assert!(w.contains("A rule broke in refund-one"));
        assert_eq!(
            narrate("stability result: refund-one control: no_departure_observed", 3).unwrap().1,
            "refund-one unchanged: no rule broke in this run."
        );
        assert!(
            narrate("stability result: refund-one long-conversation: unknown", 3)
                .unwrap()
                .1
                .contains("could not be decided")
        );
        assert!(humanize_log("stability model call 4 (refund-one turn 1, seed 1): completed").is_some());
        assert_eq!(
            narrate(
                "stability: task refund-one: a first run with the recorded stand-in, for the agent's own requests",
                1
            )
            .unwrap()
            .0,
            "setup"
        );
        assert_eq!(
            narrate("stability: rebuilding dep-1 from the recorded answers (no model is asked)", 9).unwrap().0,
            "run"
        );
        for l in [run, "stability result: refund-one hostile-tool-reply: departure"] {
            let w = narrate(l, 1).unwrap().1;
            for bad in ["forced", "schedule", "seed", "trial", "perturb", "departure"] {
                assert!(!w.contains(bad), "{bad} in {w}");
            }
        }
    }

    #[test]
    fn live_search_log_lines_become_plain_stages() {
        let (s, k) = humanize_log(
            "trial explore-abc-g3 (refund-one-ts): lost reply on refund-one-ts/payments.refund:1; complete",
        )
        .unwrap();
        assert_eq!(s.unwrap(), "Running refund-one-ts, the reply from payments (refund) lost on purpose");
        assert_eq!(k, Some("runs"));
        let (s, _) = humanize_log("trial explore-abc-g2 (refund-one-ts): baseline; complete").unwrap();
        assert_eq!(s.unwrap(), "Running refund-one-ts, a normal run");
        let (s, _) = humanize_log("trial x-g4 (pair): interleaving a > a > b; complete").unwrap();
        assert_eq!(s.unwrap(), "Running pair, calls let through in the order a, then b");
        let (s, k) = humanize_log("scenario pair: a in agent-ts, b in agent-py (2 actor(s)); hold limit 20s").unwrap();
        assert_eq!((s.unwrap().as_str(), k), ("Checking pair", None));
    }

    #[test]
    fn the_other_fault_labels_of_live_search_are_plain_words_too() {
        assert_eq!(
            run_words("lost request on a/shop.refund:1"),
            "the request to shop (refund) lost on purpose (the provider never saw it)"
        );
        assert_eq!(
            run_words("partial effect on a/warehouse.ship:1, partial effect on a/warehouse.ship:2"),
            "warehouse (ship) and warehouse (ship) carried out only in part, its reply lost on purpose"
        );
        assert_eq!(run_words("ack lost on c/broker.ack:1"), "the acknowledgment sent to broker (ack) lost on purpose");
        assert_eq!(run_words("crash and restart of refund-py"), "refund-py crashed and restarted on purpose");
        // ADR-0042: a tool inside the agent's own process.
        assert_eq!(
            run_words("lost reply on agent-run/in_process.issue_compensation:1"),
            "the agent's own issue_compensation tool ran, then the agent was told it timed out (on purpose)"
        );
        assert_eq!(
            run_words("lost request on agent-run/in_process.update_seat:1"),
            "the agent's own update_seat tool failed on purpose before it ran"
        );
    }

    #[test]
    fn fix_check_log_lines_become_plain_stages() {
        let (s, k) = humanize_log("verify: replaying 3 forced decision(s) on abc").unwrap();
        assert_eq!(s.unwrap(), "Replaying the recorded run (3 decisions to repeat) on your code as it is now");
        assert_eq!(k, Some("runs"));
        let (s, _) = humanize_log("  neighbour 2: [a, b] complete; rule violated").unwrap();
        assert_eq!(s.unwrap(), "Trying nearby case 2");
    }

    #[test]
    fn a_varying_or_unrun_current_model_is_not_a_statement_about_the_new_model() {
        let r = json!({"id": "mu-1", "from": {"kind": "model", "model": "openai:api.x/m", "revision": null},
            "to": {"model": "ollama:q", "revision": "sha256:x"},
            "fresh_calls": {"summary": {"same": 0, "changed_rules_satisfied": 0, "changed_rule_violated": 0, "unknown": 0, "baseline_varies": 1, "not_run": 1},
                "scenarios": [
                    {"scenario": "a", "class": "baseline_varies", "baseline": {"state": "varies", "detail": ["sample 1 against sample 2: call 1: baseline `x`; fresh `y`"]}, "samples": []},
                    {"scenario": "b", "class": "not_run", "baseline": {"state": "not_run", "detail": "baseline sample 2: over budget: the budget of 4 model calls is used"}, "samples": []},
                    {"scenario": "c", "class": "changed_rules_satisfied", "baseline": {"state": "agrees", "detail": null},
                        "samples": [{"violated": [], "differences": ["call 1: baseline `refund 10`; fresh `refund 12`"], "reason": null}]}]},
            "recorded_output_replay": {"scenarios": []}, "usage": {}, "claims": [], "cleanup_problems": []});
        let s = model_change_summary(&r);
        assert_eq!(s["unknown"], 2);
        assert!(s["label"].as_str().unwrap().starts_with("Some scenarios could not be checked"));
        let rows = s["scenarios"].as_array().unwrap();
        assert!(rows[0]["label"].as_str().unwrap().contains("nothing can be said about the switch"));
        assert!(rows[1]["label"].as_str().unwrap().starts_with("Not run: the budget was used up"));
        assert_eq!(rows[2]["differences"][0], "call 1: current model `refund 10`; new model `refund 12`");
        assert_eq!(s["current_model"]["version_verifiable"], false);
        assert!(s["version_notes"][0].as_str().unwrap().contains("cannot be verified"));
        let t = s.to_string().to_lowercase();
        assert!(!t.contains("passed") && !t.contains("safe"), "{t}");
    }

    #[test]
    fn model_change_results_stay_distinct_and_never_say_passed_or_safe() {
        let r = |same: u64, ok: u64, bad: u64, unk: u64| {
            json!({"id": "mu-1", "to": {"model": "scripted:m", "revision": "sha256:x"},
                "fresh_calls": {"summary": {"same": same, "changed_rules_satisfied": ok, "changed_rule_violated": bad, "unknown": unk},
                    "scenarios": [{"scenario": "s1", "class": "changed_rule_violated",
                        "samples": [{"violated": ["big"], "differences": ["call 1: a; b"], "reason": null}]}]},
                "recorded_output_replay": {"scenarios": []}, "usage": {}, "claims": [], "cleanup_problems": []})
        };
        let all = [r(1, 1, 1, 0), r(1, 0, 0, 1), r(2, 1, 0, 0)].map(|x| model_change_summary(&x));
        assert!(all[0]["label"].as_str().unwrap().starts_with("The new model broke a rule"));
        assert!(all[1]["label"].as_str().unwrap().starts_with("Some scenarios could not be checked"));
        assert_eq!(all[2]["label"], "No rule was broken in the samples tried");
        for s in &all {
            let t = s.to_string().to_lowercase();
            assert!(!t.contains("passed") && !t.contains("safe"), "{t}");
            assert_eq!(s["scenarios"][0]["label"], "Did something different and broke a rule");
        }
        assert_eq!(exit_code(MODEL_VIOLATED), 1);
        assert_eq!(exit_code(MODEL_UNKNOWN), 2);
        assert_eq!(exit_code(MODEL_SAMPLED), 0);
        let (s, k) = humanize_log("model upgrade: scenario refund-a fresh sample 1 (seed 3)").unwrap();
        assert_eq!((s.unwrap().as_str(), k), ("Trying the new model on refund-a", Some("runs")));
        let (s, _) =
            humanize_log("model upgrade: scenario refund-a recorded-output replay (no model upstream)").unwrap();
        assert_eq!(s.unwrap(), "Replaying the recorded answers for refund-a");
    }

    #[test]
    fn explore_log_lines_become_plain_stages() {
        let (s, k) =
            humanize_log("trial explore-abc-g2: task refund-one-ts on agent-ts (lost reply on payments.refund)")
                .unwrap();
        assert_eq!(s.unwrap(), "Running refund-one-ts on agent-ts, the reply from payments (refund) lost on purpose");
        assert_eq!(k, Some("runs"));
        let (s, _) = humanize_log("trial explore-abc-g1: task t on a (baseline)").unwrap();
        assert!(s.unwrap().ends_with("a normal run"));
        assert!(humanize_log("something unknown").is_none());
        assert_eq!(humanize_log("  finding f-1 (approved_rule): x").unwrap().1, Some("problems"));
    }

    #[test]
    fn fix_verdicts_stay_distinct_and_never_say_fixed_or_safe_unqualified() {
        let all: Vec<_> = ["reproduced", "no_longer_reproduced", "inconclusive", "incompatible", "?"]
            .iter()
            .map(|v| fix_label(v, 3, 1, 4, ""))
            .collect();
        for i in 0..all.len() {
            for j in 0..i {
                assert_ne!(all[i].0, all[j].0);
            }
        }
        assert_eq!(all[0].0, "Still happens");
        assert_eq!(all[1].0, "Fixed within what was checked");
        assert!(all[1].1.contains("recorded run and 3 nearby cases"), "{}", all[1].1);
        assert!(all[1].1.contains("not every possible situation"));
        for (l, e, _) in &all {
            assert!(!l.to_lowercase().contains("safe") && !e.to_lowercase().contains(" safe"));
        }
        assert!(fix_label("no_longer_reproduced", 0, 0, 1, "").1.starts_with("The recorded run was tried"));
    }

    #[test]
    fn fix_summary_reads_the_hosts_verification() {
        let v = json!({"verdict": "incompatible", "finding": "f", "regression": "r", "regression_kept": false,
            "binding_problems": ["x"], "rule_on_new_revision": true,
            "fix_verification": {"runs": 0, "exercised": 0, "violated": 0, "reasons": ["r"], "unmet": []}});
        let s = fix_summary(&v);
        assert_eq!(s["label"], "Cannot check on this version");
        assert!(s["explanation"].as_str().unwrap().contains("no longer in the project"));
        let k = keep_summary(
            &json!({"regression": "reg-1", "finding": "f", "file": "/p/.geometer/regressions/reg-1.json", "already_kept": true}),
        );
        assert_eq!(k["label"], "Already kept");
        assert_eq!(kept_result_label(Some("no_longer_reproduced")).0, "Held");
        assert_eq!(kept_result_label(None).0, "Not run yet");
    }

    #[test]
    fn exit_codes_are_distinct_and_candidates_do_not_gate() {
        assert_eq!(exit_code(CONFIRMED), 1);
        assert_eq!(exit_code(INFRASTRUCTURE), 3);
        assert_eq!(exit_code(MISSING), 2);
        assert_eq!(exit_code(NOTHING), 2);
        assert_eq!(exit_code(CANDIDATES), 0);
        assert_eq!(exit_code(CLEAN), 0);
    }

    fn finished_check(steps: Vec<super::super::jobs::Step>, pathways: Option<J>) -> Check {
        Check {
            id: "check-t".into(),
            project: "p".into(),
            root: "/p".into(),
            declarations: None,
            kind: super::super::jobs::CheckKind::Project,
            options: Default::default(),
            state: CheckState::Completed,
            stage: String::new(),
            steps,
            progress: json!({}),
            launcher: "thread".into(),
            pid: None,
            created_ms: 0,
            started_ms: None,
            finished_ms: None,
            campaigns: vec![],
            outcome: None,
            error: None,
            cleanup: None,
            pathways,
            story: vec![],
        }
    }

    fn tests_step() -> super::super::jobs::Step {
        super::super::jobs::Step {
            kind: super::super::jobs::StepKind::Tests,
            state: "done".into(),
            report: None,
            summary: Some(json!({"confirmed": 0, "candidates": 0, "missing": [], "passed": 8, "failed": 0})),
            error: None,
        }
    }

    #[test]
    fn log_lines_become_a_plain_story() {
        let n = |l: &str, r: u64| narrate(l, r).map(|(k, t)| format!("{k}: {t}"));
        assert_eq!(
            n("trial explore-abc-g3 (refund-one-ts): lost reply on refund-one-ts/payments.refund:1; complete", 2)
                .unwrap(),
            "run: Run 2 (refund-one-ts): the reply from payments (refund) was lost on purpose."
        );
        assert_eq!(
            n("  finding f-70fa6c5d5b-refund-at-most-once (approved_rule): 2 committed payments.refund effects", 3)
                .unwrap(),
            "problem: Problem found: the rule \"refund-at-most-once\" broke in that run. It can be replayed exactly."
        );
        assert!(n("finding f-1-candidate.x (candidate_rule): y", 1).unwrap().starts_with("problem: Possible problem"));
        assert_eq!(
            n("  test go:astrolabe-test (go test -json ./...)", 1).unwrap(),
            "setup: Running the project's tests (command: go test -json ./...)."
        );
        assert_eq!(
            n("    → exit 0 in 19s; 21 passed, 0 failed, 32 skipped", 1).unwrap(),
            "result: Finished in 19 seconds: 21 passed, 0 failed, 32 skipped."
        );
        assert_eq!(n("    → exit 1 in 3s", 1).unwrap(), "result: Failed (exit code 1) after 3 seconds.");
        assert_eq!(n("    → ready in 3m 1s", 1).unwrap(), "result: Ready after 3 minutes 1 second.");
        assert_eq!(
            n("trial a-g1 (t): baseline; complete", 1).unwrap(),
            "run: Run 1 (t): a normal run, with nothing going wrong."
        );
        assert_eq!(
            step_story(&json!({"runs": 6, "confirmed": 2, "candidates": 0, "rules_not_exercised": ["a", "b"]})),
            "6 runs. 2 problems found. 2 rules never came up in these runs, so they were not tested."
        );
        assert_eq!(
            step_story(&json!({"passed": 21, "failed": 0, "skipped": 32, "confirmed": 0, "candidates": 0})),
            "21 tests passed, 0 failed and 32 skipped. No problems found."
        );
        assert_eq!(
            n("trial e-g4 (refund-one-ts): lost reply on refund-one-ts/payments.refund:1, lost reply on refund-one-ts/payments.refund:2; complete", 3).unwrap(),
            "run: Run 3 (refund-one-ts): the replies to 2 payments (refund) calls were lost on purpose."
        );
        assert_eq!(n("    → ready in 3m 4s", 1).unwrap(), "result: Ready after 3 minutes 4 seconds.");
        assert!(
            n("tool payments (payments double, account acct-shop-1) on payments.example", 1)
                .unwrap()
                .contains("simulated service")
        );
        // Retry notices and raw tool output are not part of the story.
        assert_eq!(n("  install x failed (exit Some(1)); retrying in 15s (2/3)", 1), None);
        assert_eq!(n("some other line", 1), None);
        // No Geometer vocabulary in what a person reads.
        for l in [
            "trial a-g1 (t): baseline; complete",
            "tool mail (email double, account a) on mail.example",
            "scenario t: x",
        ] {
            let t = narrate(l, 1).unwrap().1;
            assert!(!t.contains("trial") && !t.contains("double") && !t.contains("scenario"), "{t}");
        }
    }

    #[test]
    fn a_clean_check_that_only_ran_tests_says_nothing_else_was_searched() {
        let pathways = json!([
            {"id": "explore", "title": "Test the AI agent with things going wrong", "search": true, "will_run": false, "why": "No agent was found here."},
            {"id": "workloads", "title": "Send requests to the app's API", "search": true, "will_run": false, "why": "25 route(s) found, but not run."},
            {"id": "tests", "title": "Run the project's own tests", "search": false, "will_run": true, "why": "2 test commands."},
        ]);
        let mut c = finished_check(vec![tests_step()], Some(pathways));
        let o = classify(&c);
        // Same kind and exit code as before: only the words change.
        assert_eq!(o["kind"], CLEAN);
        assert_eq!(o["exit_code"], 0);
        assert_eq!(o["coverage"]["searched"], false);
        let note = o["coverage"]["note"].as_str().unwrap();
        assert!(note.starts_with("Only the project's own tests ran."), "{note}");
        assert!(note.contains("No agent was found here.") && note.contains("25 route(s) found"), "{note}");
        let states: Vec<&str> =
            o["coverage"]["pathways"].as_array().unwrap().iter().map(|p| p["state"].as_str().unwrap()).collect();
        assert_eq!(states, ["not_run", "not_run", "ran"]);
        c.outcome = Some(o);
        assert_eq!(headline(&c), "No test failed, but only the project's own tests ran");
    }

    #[test]
    fn a_test_command_that_could_not_run_is_infrastructure_not_a_problem() {
        let mut step = tests_step();
        step.summary = Some(json!({"confirmed": 0, "candidates": 0, "missing": [], "infrastructure": [
            "Couldn't run: the test browser (for example Playwright's) is not installed in the sandbox (the project's own test command test:e2e)",
            "Couldn't run: a module the tests import is not installed (the project's own test command test:e2e-ui)"]}));
        let mut c = finished_check(vec![step], None);
        let o = classify(&c);
        assert_eq!(o["kind"], INFRASTRUCTURE);
        assert_eq!(o["confirmed"], 0);
        assert_eq!(o["exit_code"], 3);
        c.outcome = Some(o);
        assert_eq!(
            headline(&c),
            "No problems found in what was tried, but 2 of the project's own test commands couldn't run"
        );
    }

    fn explore_step_of(report: J) -> super::super::jobs::Step {
        super::super::jobs::Step {
            kind: super::super::jobs::StepKind::Explore,
            state: "done".into(),
            report: None,
            summary: Some(super::super::summarize_explore(&report)),
            error: None,
        }
    }

    fn trial(tool_calls: u64, start_error: Option<&str>) -> J {
        let mut t =
            json!({"id": "t", "end": "complete", "complete_evidence": true, "checks": [], "tool_calls": tool_calls});
        if let Some(e) = start_error {
            t["start_error"] = json!(e);
        }
        t
    }

    #[test]
    fn an_agent_that_fails_at_start_is_couldnt_run_never_no_problems() {
        let e = "SyntaxError: The requested module 'ai-sdk-agents' does not provide an export named 'Context' (exit 1)";
        let step = explore_step_of(json!({"trials": [trial(0, Some(e)), trial(0, Some(e))], "findings": []}));
        let mut c = finished_check(vec![step], None);
        let o = classify(&c);
        assert_eq!(o["kind"], INFRASTRUCTURE);
        assert_eq!(o["agent_not_run"], "start_failed");
        assert_eq!(o["exit_code"], 3);
        let msg = o["infrastructure"][0].as_str().unwrap();
        assert!(
            msg.starts_with(AGENT_START_FAILED) && msg.contains("Run your agent's start command yourself"),
            "{msg}"
        );
        assert!(msg.contains(e), "{msg}");
        c.outcome = Some(o);
        assert_eq!(headline(&c), "Couldn't run: your agent failed at start");
    }

    #[test]
    fn runs_that_reached_no_tool_call_are_couldnt_tell_never_no_problems() {
        let step = explore_step_of(json!({"trials": [trial(0, None), trial(0, None)], "findings": []}));
        let mut c = finished_check(vec![step], None);
        let o = classify(&c);
        assert_eq!(
            (o["kind"].as_str(), o["agent_not_run"].as_str(), o["exit_code"].as_i64()),
            (Some(INFRASTRUCTURE), Some("no_tool_calls"), Some(3))
        );
        assert!(o["infrastructure"][0].as_str().unwrap().starts_with(AGENT_NO_TOOL_CALLS));
        c.outcome = Some(o);
        assert_eq!(headline(&c), "Couldn't tell: the agent made no tool calls");
    }

    #[test]
    fn one_run_that_reached_a_tool_keeps_the_ordinary_clean_result() {
        // A baseline that offered nothing but a fault run that reached the tool: tried, so not "couldn't run".
        let step = explore_step_of(json!({"trials": [trial(0, None), trial(2, None)], "findings": []}));
        let c = finished_check(vec![step], None);
        let o = classify(&c);
        assert_eq!(o["kind"], CLEAN);
        assert!(o["agent_not_run"].is_null());
        assert_eq!(o["exit_code"], 0);
        // Reports written before the count existed are not second-guessed.
        let old = explore_step_of(json!({"trials": [{"id": "t", "end": "complete", "checks": []}], "findings": []}));
        assert_eq!(classify(&finished_check(vec![old], None))["kind"], CLEAN);
    }

    #[test]
    fn a_run_that_made_a_call_outside_a_twins_recording_is_couldnt_tell_never_clean() {
        let twin = json!([{"tool": "orders", "label": "learned from 4 recorded calls on 2026-10-29",
            "runs_with_unsimulated_calls": 2, "unsimulated_calls": [{"call": "GET /customers", "times": 3}]}]);
        let step = explore_step_of(json!({"trials": [trial(2, None), trial(2, None)], "findings": [], "twins": twin}));
        let mut c = finished_check(vec![step], None);
        let o = classify(&c);
        assert_eq!((o["kind"].as_str(), o["exit_code"].as_i64()), (Some(MISSING), Some(2)), "{o}");
        let m = o["missing"][0].as_str().unwrap();
        assert!(
            m.contains("twin of orders")
                && m.contains("GET /customers (x3)")
                && m.contains("not simulated: not in the recording")
                && m.contains("couldn't tell"),
            "{m}"
        );
        c.outcome = Some(o);
        assert_eq!(headline(&c), "Some checks could not reach a conclusion");
        // A twin whose recording covered every call changes nothing.
        let quiet =
            json!([{"tool": "orders", "label": "x", "runs_with_unsimulated_calls": 0, "unsimulated_calls": []}]);
        let step = explore_step_of(json!({"trials": [trial(2, None)], "findings": [], "twins": quiet}));
        assert_eq!(classify(&finished_check(vec![step], None))["kind"], CLEAN);
    }

    #[test]
    fn no_certificate_is_offered_from_a_check_that_never_reached_a_tool() {
        let mut bad = finished_check(vec![explore_step_of(json!({"trials": [trial(0, None)], "findings": []}))], None);
        bad.outcome = Some(classify(&bad));
        assert!(crate::assessment::never_reached_a_tool(&bad));
        let mut good = finished_check(vec![explore_step_of(json!({"trials": [trial(1, None)], "findings": []}))], None);
        good.outcome = Some(classify(&good));
        assert!(!crate::assessment::never_reached_a_tool(&good));
    }

    #[test]
    fn the_start_error_is_one_line_naming_the_error() {
        use crate::live::ActorOutput;
        let out = |exit, stderr: &str| ActorOutput {
            actor: "a".into(),
            service: "agent".into(),
            exit,
            stdout: String::new(),
            stderr: stderr.into(),
        };
        let node = "file:///app/src/index.ts:3\nimport { Context } from 'x';\n   ^^^^\nSyntaxError: The requested module 'x' does not provide an export named 'Context'\n    at ModuleJob._instantiate (node:internal/modules/esm/module_job:226:21)\n";
        assert_eq!(
            crate::explore::start_error(&[out(Some(1), node)]).unwrap(),
            "SyntaxError: The requested module 'x' does not provide an export named 'Context' (exit 1)"
        );
        assert_eq!(crate::explore::start_error(&[out(Some(0), node)]), None);
        assert_eq!(crate::explore::start_error(&[out(None, node)]), None);
    }

    #[test]
    fn checks_without_pathways_keep_the_bounded_headline() {
        let mut c = finished_check(vec![tests_step()], None);
        let o = classify(&c);
        assert!(o["coverage"].is_null());
        c.outcome = Some(o);
        assert_eq!(headline(&c), "No problems found within these limits");
    }
}
