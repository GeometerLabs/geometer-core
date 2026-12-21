//! "Drop a fault" situations (ADR-0048 decision 9): a person picks a tool, an operation and a fault, and
//! Geometer runs it as an ordinary background check with a story and a result.
//!
//! Two labelled forms, never blurred:
//! - *exact* ("this exact call"): a recorded problem's forced schedule with the fault choice at one call
//!   changed (or removed), replayed from a clean reset with the recorded model answers;
//! - *bounded* ("tried at this tool"): an exploration offering only the requested fault class, only on
//!   calls to the requested tool and operation, within the usual budgets.
//!
//! Neither writes into the project's `.geometer/` files, and neither is recorded as a replay of the
//! problem it started from.

use super::jobs::{Check, CheckKind, CheckOptions};
use super::{CheckRequest, Project};
use crate::explore::ScheduleEdit;
use crate::home::Home;
use anyhow::{Result, bail};
use geo_contracts::FaultClass;
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};

/// What `POST /api/projects/{id}/situations` asks.
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct SituationRequest {
    pub tool: String,
    pub operation: String,
    /// `normal`, `lost_reply`, `lost_request`, `partial_effect`, `ack_loss` or `crash`.
    pub fault: String,
    /// A recorded problem; with `call`, the exact form.
    pub finding: Option<String>,
    /// The call in the problem's recorded run (`<actor>/<tool>.<op>:<n>`, or its 1-based position).
    pub call: Option<String>,
    /// Only this task (bounded form).
    pub task: Option<String>,
}

/// A situation as a check carries it (in its options, and in its view).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Situation {
    /// `exact` or `bounded`.
    pub form: String,
    pub fault: String,
    pub tool: String,
    pub operation: String,
    pub finding: Option<String>,
    pub call: Option<String>,
    pub task: Option<String>,
    /// What this check does, in plain words, naming the form.
    pub words: String,
}

pub const FAULT_IDS: [&str; 6] = ["normal", "lost_reply", "lost_request", "partial_effect", "ack_loss", "crash"];

/// A fault id as the engine's class: `Ok(None)` is `normal` (no fault).
pub fn fault_class(id: &str) -> Result<Option<FaultClass>, String> {
    Ok(match id.trim() {
        "normal" => None,
        "lost_reply" => Some(FaultClass::TimeoutAfterEffect),
        "lost_request" => Some(FaultClass::TimeoutBeforeEffect),
        "partial_effect" => Some(FaultClass::PartialEffect),
        "ack_loss" => Some(FaultClass::AckLoss),
        "crash" => Some(FaultClass::CrashRestart),
        "duplicate_delivery" | "duplicate" => {
            return Err("Geometer cannot deliver a call twice yet, so duplicate delivery is not offered".into());
        }
        "" => return Err("choose a fault (normal, lost_reply, lost_request, partial_effect, ack_loss or crash)".into()),
        other => {
            return Err(format!(
                "\"{other}\" is not a fault Geometer knows; choose normal, lost_reply, lost_request, partial_effect, ack_loss or crash"
            ));
        }
    })
}

/// The fault in a few words, for sentences.
pub fn fault_words(id: &str) -> &'static str {
    match id {
        "normal" => "no fault (the call goes through normally)",
        "lost_reply" => "a lost reply (the tool does the work and its reply never arrives)",
        "lost_request" => "a lost request (the tool never receives the call)",
        "partial_effect" => "a partial effect (the tool does only part of the work)",
        "ack_loss" => "a lost acknowledgment (the work is done, the confirmation is lost)",
        "crash" => "a crash and restart of the agent just before the call",
        _ => "a fault",
    }
}

fn short_fault(id: &str) -> &'static str {
    match id {
        "normal" => "no fault",
        "lost_reply" => "a lost reply",
        "lost_request" => "a lost request",
        "partial_effect" => "a partial effect",
        "ack_loss" => "a lost acknowledgment",
        "crash" => "a crash and restart",
        _ => "a fault",
    }
}

fn name_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 80 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn nonempty(o: &Option<String>) -> Option<String> {
    o.as_deref().map(str::trim).filter(|x| !x.is_empty()).map(String::from)
}

/// Check a request and say what it will do, or refuse in plain words. Nothing is started or written.
pub fn plan(home: &Home, project: &Project, req: &SituationRequest) -> Result<Situation> {
    let class = fault_class(&req.fault).map_err(anyhow::Error::msg)?;
    let fault = req.fault.trim().to_string();
    let (finding, call, task) = (nonempty(&req.finding), nonempty(&req.call), nonempty(&req.task));
    if let (Some(f), Some(c)) = (&finding, &call) {
        // Exact form: the problem must be this project's, and its schedule must be able to express the change.
        let fd = <geo_contracts::Finding as geo_contracts::Canon>::decode(
            &home
                .store
                .get_kv(crate::explore::NS_FINDINGS, f)?
                .ok_or_else(|| anyhow::anyhow!("no problem {f} is recorded"))?,
        )?;
        let root = home
            .store
            .get_kv("campaign-roots", fd.campaign.as_str())?
            .map(|b| String::from_utf8_lossy(&b).into_owned());
        if root.as_deref().is_some_and(|r| r != project.root) {
            bail!("that problem belongs to another project, so its recorded run cannot be changed from here");
        }
        let edit = ScheduleEdit { call: c.clone(), fault: class };
        let (_, recorded, edited, at) = crate::explore::edited_schedule(home, f, &edit)?;
        let (tool, operation) = recorded
            .get(at)
            .map(|e| crate::live::call_operation(e))
            .and_then(|x| x.split_once('.'))
            .map(|(t, o)| (t.to_string(), o.to_string()))
            .unwrap_or_else(|| (req.tool.trim().to_string(), req.operation.trim().to_string()));
        let words = format!(
            "This exact call: in the recorded run of problem {f}, step {} ({}) is changed to {}, and the run is replayed from a clean start ({} step{} in all). Only that one choice differs from the recorded schedule. The project's stand-in model answers the agent, because a changed call can change what the agent asks. Nothing in your project is changed.",
            at + 1,
            recorded[at],
            fault_words(&fault),
            edited.len(),
            if edited.len() == 1 { "" } else { "s" }
        );
        return Ok(Situation { form: "exact".into(), fault, tool, operation, finding, call, task: None, words });
    }
    let (tool, operation) = (req.tool.trim(), req.operation.trim());
    if !name_ok(tool) || !name_ok(operation) {
        bail!("name the tool and the operation to try the fault at (for example payments and refund)");
    }
    if class.is_none() {
        bail!(
            "\"normal\" is no fault, so there is nothing to try at a tool. To see a recorded call go through without its fault, give the problem and the call."
        );
    }
    let words = format!(
        "Tried at this tool: Geometer explores {} with only {} offered, and only on calls to {tool}.{operation}. This is a bounded search within the usual limits (not every case, and not the exact call of any recorded problem). Nothing in your project is changed.",
        task.as_deref().map(|t| format!("task {t}")).unwrap_or_else(|| "the agents' tasks".into()),
        fault_words(&fault),
    );
    Ok(Situation {
        form: "bounded".into(),
        fault,
        tool: tool.into(),
        operation: operation.into(),
        finding: None,
        call: None,
        task,
        words,
    })
}

/// Start the situation as an ordinary background check.
pub fn start(home: &Home, launcher: &super::jobs::Launcher, project_id: &str, req: &SituationRequest) -> Result<Check> {
    let p = super::project(home, project_id)?;
    let sit = plan(home, &p, req)?;
    let (kind, finding) = match sit.form.as_str() {
        "exact" => (CheckKind::Replay, sit.finding.clone()),
        _ => (CheckKind::Explore, None),
    };
    super::start_check(
        home,
        launcher,
        project_id,
        CheckRequest {
            kind: Some(kind),
            options: CheckOptions { finding, situation: Some(sit), ..Default::default() },
        },
    )
}

/// What a finished exact-form run says, in one honest sentence. `verdict` is the rule's verdict in the
/// run, `diverged` whether the run stopped following the (edited) schedule.
pub fn exact_result(s: &Situation, verdict: &str, diverged: bool) -> String {
    let at = s.call.as_deref().unwrap_or("that call");
    let with =
        if s.fault == "normal" { "without its fault".to_string() } else { format!("with {}", short_fault(&s.fault)) };
    let verdict = verdict.split('_').next().unwrap_or(verdict);
    match (verdict, diverged) {
        ("violated", _) => format!(
            "This exact call ({at}), {with}: the rule broke in this one replay.{}",
            if diverged { " The run also differed from the schedule, so read the steps." } else { "" }
        ),
        (_, true) => format!(
            "This exact call ({at}): the run went differently from the edited schedule, so this replay shows nothing either way."
        ),
        ("satisfied", _) => format!(
            "This exact call ({at}), {with}: the rule held in this one replay. That says nothing about other calls, other timings or other faults."
        ),
        _ => format!(
            "This exact call ({at}), {with}: the rule could not be decided because the evidence it needs was missing."
        ),
    }
}

/// What a finished bounded run says. `confirmed` and `candidates` are the problems found; `finished` is
/// whether the search tried every choice within its limits.
pub fn bounded_result(s: &Situation, confirmed: u64, candidates: u64, finished: Option<bool>) -> String {
    let at = format!("{}.{}", s.tool, s.operation);
    let fault = short_fault(&s.fault);
    let limit = match finished {
        Some(true) => "every choice within the limits was tried",
        Some(false) => "the search stopped at its limits with choices not tried",
        None => "within the usual limits",
    };
    match (confirmed, candidates) {
        (0, 0) => format!(
            "Tried at this tool ({fault} at {at}): no rule broke ({limit}). This is a bounded try, not every case, and it does not show how {at} behaves in the cases that were not tried."
        ),
        (c, 0) => format!(
            "Tried at this tool ({fault} at {at}): {} found ({limit}).",
            if c == 1 { "1 problem".to_string() } else { format!("{c} problems") }
        ),
        (0, k) => format!(
            "Tried at this tool ({fault} at {at}): {} to review ({limit}).",
            if k == 1 { "1 possible problem".to_string() } else { format!("{k} possible problems") }
        ),
        (c, k) => format!("Tried at this tool ({fault} at {at}): {c} found and {k} to review ({limit})."),
    }
}

/// The headline of a finished situation check: the result sentence, which names its own form.
pub fn headline(c: &Check, _outcome: &J) -> Option<String> {
    c.options.situation.as_ref()?;
    let sum = c.steps.iter().rev().find_map(|st| st.summary.as_ref().filter(|x| x["situation_result"].is_string()))?;
    sum["situation_result"].as_str().map(String::from)
}

/// The view of a situation for the check JSON.
pub fn view(c: &Check) -> J {
    match &c.options.situation {
        Some(s) => json!({"form": s.form, "words": s.words, "fault": s.fault, "tool": s.tool,
            "operation": s.operation, "finding": s.finding, "call": s.call, "task": s.task}),
        None => J::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sit(form: &str, fault: &str) -> Situation {
        Situation {
            form: form.into(),
            fault: fault.into(),
            tool: "payments".into(),
            operation: "refund".into(),
            finding: Some("f-1".into()),
            call: Some("refund-py/payments.refund:1".into()),
            task: None,
            words: String::new(),
        }
    }

    #[test]
    fn fault_ids_map_to_classes_and_unknown_or_duplicate_are_refused_in_words() {
        assert_eq!(fault_class("normal"), Ok(None));
        assert_eq!(fault_class("lost_reply"), Ok(Some(FaultClass::TimeoutAfterEffect)));
        assert_eq!(fault_class("lost_request"), Ok(Some(FaultClass::TimeoutBeforeEffect)));
        assert_eq!(fault_class("partial_effect"), Ok(Some(FaultClass::PartialEffect)));
        assert_eq!(fault_class("ack_loss"), Ok(Some(FaultClass::AckLoss)));
        assert_eq!(fault_class("crash"), Ok(Some(FaultClass::CrashRestart)));
        for id in FAULT_IDS {
            assert!(fault_class(id).is_ok() && fault_words(id) != "a fault", "{id}");
        }
        assert!(fault_class("duplicate_delivery").unwrap_err().contains("cannot deliver a call twice"));
        assert!(fault_class("gremlins").unwrap_err().contains("not a fault Geometer knows"));
        assert!(fault_class("").unwrap_err().contains("choose a fault"));
    }

    #[test]
    fn results_name_the_form_and_stay_bounded() {
        let e = exact_result(&sit("exact", "lost_request"), "violated", false);
        assert!(e.contains("this one replay") && e.contains("lost request"), "{e}");
        let held = exact_result(&sit("exact", "normal"), "satisfied", false);
        assert!(held.contains("held in this one replay") && held.contains("nothing about other"), "{held}");
        assert!(exact_result(&sit("exact", "crash"), "satisfied", true).contains("shows nothing either way"));
        let b = bounded_result(&sit("bounded", "lost_reply"), 0, 0, Some(true));
        assert!(b.contains("bounded try") && b.contains("not every case"), "{b}");
        for t in [&e, &held, &b, &bounded_result(&sit("bounded", "crash"), 2, 1, Some(false))] {
            assert!(!t.contains("proves") && !t.contains("guarantee"), "{t}");
        }
    }

    fn project() -> Project {
        Project { id: "p".into(), root: "/nowhere".into(), name: "p".into(), declarations: None, opened_ms: 0 }
    }

    #[test]
    fn bounded_requests_are_planned_or_refused_in_words_and_nothing_is_written() {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(d.path()).unwrap();
        let ask = |tool: &str, op: &str, fault: &str| SituationRequest {
            tool: tool.into(),
            operation: op.into(),
            fault: fault.into(),
            ..Default::default()
        };
        let s = plan(&home, &project(), &ask("payments", "refund", "lost_reply")).unwrap();
        assert_eq!((s.form.as_str(), s.tool.as_str(), s.operation.as_str()), ("bounded", "payments", "refund"));
        assert!(s.words.starts_with("Tried at this tool:") && s.words.contains("bounded search"), "{}", s.words);
        let no = |r: SituationRequest| plan(&home, &project(), &r).unwrap_err().to_string();
        assert!(no(ask("payments", "refund", "normal")).contains("no fault"));
        assert!(no(ask("", "refund", "crash")).contains("name the tool and the operation"));
        assert!(no(ask("pay ments", "refund", "crash")).contains("name the tool and the operation"));
        assert!(no(ask("payments", "refund", "duplicate_delivery")).contains("cannot deliver a call twice"));
        assert!(no(ask("payments", "refund", "gremlins")).contains("not a fault Geometer knows"));
        // A finding without a call is not the exact form: the bounded rules apply.
        let mut half = ask("payments", "refund", "lost_request");
        half.finding = Some("f-1".into());
        assert_eq!(plan(&home, &project(), &half).unwrap().form, "bounded");
        // An exact request for a problem that is not recorded is refused.
        let mut exact = ask("payments", "refund", "lost_request");
        exact.finding = Some("f-missing".into());
        exact.call = Some("a/payments.refund:1".into());
        assert!(no(exact).contains("no problem f-missing"));
    }

    #[test]
    fn the_exact_form_edits_the_stored_schedule_and_refuses_what_it_cannot_express() {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(d.path()).unwrap();
        // A problem recorded by the fixed plan has no schedule to edit.
        home.store.put_kv(crate::explore::NS_FINDINGS, "f-old", b"x").unwrap();
        let e = ScheduleEdit { call: "a/payments.refund:1".into(), fault: Some(FaultClass::TimeoutBeforeEffect) };
        let why = crate::explore::edited_schedule(&home, "f-old", &e).unwrap_err().to_string();
        assert!(why.contains("fixed plan") && why.contains("try the fault at the tool"), "{why}");
        // A live problem does.
        home.store.put_kv(crate::explore::NS_FINDINGS, "f-live", b"x").unwrap();
        let sched = json!({"scenario": "s", "schedule": ["a/shop.list:1", "a/payments.refund:1+lost-reply"]});
        home.store.put_kv(crate::explore::NS_SCHEDULES, "f-live", sched.to_string().as_bytes()).unwrap();
        let (scenario, was, now, at) = crate::explore::edited_schedule(&home, "f-live", &e).unwrap();
        assert_eq!((scenario.as_str(), at), ("s", 1));
        assert_eq!(was[1], "a/payments.refund:1+lost-reply");
        assert_eq!(now, ["a/shop.list:1", "a/payments.refund:1+lost-request"]);
        let none = ScheduleEdit { call: "a/payments.refund:1".into(), fault: None };
        assert_eq!(crate::explore::edited_schedule(&home, "f-live", &none).unwrap().2[1], "a/payments.refund:1");
        let gone = ScheduleEdit { call: "a/payments.refund:5".into(), fault: None };
        assert!(
            crate::explore::edited_schedule(&home, "f-live", &gone)
                .unwrap_err()
                .to_string()
                .contains("not in the recorded run")
        );
        // Nothing is written anywhere but the home's store.
        assert!(!d.path().join(".geometer").exists());
    }
}
