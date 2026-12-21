//! The trust summary of a project (ADR-0048, plan 6.1 to 6.4): who its agents are, what each effectful action may do
//! now (what Guard does for it) and what would turn Guard on, the three gauges, the single next step and the
//! situation map.
//!
//! Everything is read from stored records ([`crate::facts::Facts`]); nothing is decided here. Authority is per tool
//! operation because Guard enforces per tool, and "ready" is the strongest state this module can report. (Granting a
//! level, ceilings and launch boards were removed on 9 November 2026, ADR-0069: a level is read from what Guard is
//! doing.) The gauges stay separate (assessment, integrity, applicability) and are never merged into one
//! number. Words are plain sentences meant for managers, and never say "safe" or give a percentage.

use crate::assessment::{self, Issued};
use crate::conditions::{self, Condition};
use crate::facts::Facts;
use crate::guard_state::ToolGuard;
use crate::home::Home;
use crate::situations::plain_action;
use anyhow::Result;
use geo_contracts::EffectClass;
use serde_json::{Value as J, json};
use std::collections::BTreeSet;

/// The two levels of the map, for `geo status`: 0 nothing is watched or stopped, 1 Guard is on for the action
/// (watching only, or stopping, as it is configured; the action's `guard.words` says which). Level names are
/// only a label; what Guard does is in plain words next to it.
pub const LEVEL_NAMES: [&str; 2] = ["Not started", "Guard on"];

/// The level an action has from Guard alone: 1 when its tool's Guard is running (watching or enforcing) and routes
/// the operation, otherwise 0. Returns (level, enforced).
pub fn derived_level(guard: Option<&ToolGuard>, operation: &str) -> (u8, bool) {
    match guard {
        Some(g) if g.routes(operation) && g.mode() != "none" => (1, g.mode() == "enforcing"),
        _ => (0, false),
    }
}

fn rule_state_words(state: &str) -> &'static str {
    match state {
        "yours" => "Written by your team",
        "in_use" => "In use",
        "suggested" => "Suggested, not in use yet",
        _ => "Marked not relevant",
    }
}

fn cj(c: &Condition) -> J {
    serde_json::to_value(c).unwrap_or(J::Null)
}

// ------------------------------------------------------------------ agents

fn agents_of(f: &Facts) -> Vec<J> {
    let effect_tools: BTreeSet<String> =
        f.model.tools.iter().filter(|t| t.effect_class == EffectClass::Effect).map(|t| t.tool.to_string()).collect();
    let last = f.latest_agent.as_ref().and_then(|c| c.finished_ms);
    let observed = |agent: &str| -> Vec<String> {
        let seen: BTreeSet<String> = f
            .report
            .as_ref()
            .and_then(|r| r["parity"].as_array())
            .into_iter()
            .flatten()
            .filter(|p| p["agent"] == agent)
            .flat_map(|p| p["observed"].as_array().cloned().unwrap_or_default())
            .filter_map(|x| x.as_str().map(String::from))
            .filter(|s| effect_tools.contains(s))
            .collect();
        if seen.is_empty() { effect_tools.iter().cloned().collect() } else { seen.into_iter().collect() }
    };
    let mut names: Vec<String> = vec![];
    for (_, a) in &f.model.tasks {
        if !names.contains(a) {
            names.push(a.clone());
        }
    }
    // An agent a problem names is an agent of this project even if no declared task says so.
    for p in &f.problems {
        if !p.agent.is_empty() && !names.contains(&p.agent) {
            names.push(p.agent.clone());
        }
    }
    if names.is_empty() {
        return vec![json!({
            "id": "project", "name": f.project.name, "kind": "project", "tasks": Vec::<String>::new(),
            "tools": effect_tools.iter().collect::<Vec<_>>(),
            "open_problems": f.open_problems().len(), "last_checked_ms": last,
        })];
    }
    names
        .into_iter()
        .map(|a| {
            json!({
                "id": a, "name": a, "kind": "agent",
                "tasks": f.model.tasks.iter().filter(|(_, x)| *x == a).map(|(t, _)| t.clone()).collect::<Vec<_>>(),
                "tools": observed(&a),
                "open_problems": f.problems.iter().filter(|p| p.agent == a && !p.fixed).count(),
                "last_checked_ms": last,
            })
        })
        .collect()
}

// ------------------------------------------------------------------ actions

/// One effectful action, with its next level's conditions evaluated now.
fn action_view(f: &Facts, agents: &[J], tool: &str, op: &str, amount_from_units: Option<String>) -> J {
    let id = format!("{tool}.{op}");
    let rules: Vec<&crate::facts::RuleInfo> = f.model.rules.iter().filter(|r| r.governs(tool, op)).collect();
    let amount_field = rules.iter().find_map(|r| r.amount_field.clone()).or(amount_from_units);
    let guard = f.guard_for(tool);
    let routed = guard.is_some_and(|g| g.routes(op));
    let (gset, gmode, gwords) = match guard {
        None => (false, "none", format!("No Guard is set up for {tool}, so nothing watches or stops this action yet.")),
        Some(g) => {
            let mut w = g.words(tool);
            if g.mode() != "none" && !routed {
                w = format!("{w} Its policy does not cover {op}, so this action is not watched.");
            }
            (true, g.mode(), w)
        }
    };
    let (current, enforced) = derived_level(guard, op);
    // Only an action nothing watches has anything to work toward: Guard watching it (level 1). At level 1 there is
    // no next level, so the field is null.
    let next = if current >= 1 {
        J::Null
    } else {
        let conds: Vec<Condition> =
            conditions::defaults_for(tool, op).iter().map(|s| conditions::evaluate(f, s)).collect();
        json!({"level": 1, "conditions": conds.iter().map(cj).collect::<Vec<_>>(), "ready": false})
    };
    let using: Vec<&str> = agents
        .iter()
        .filter(|a| a["tools"].as_array().is_some_and(|t| t.iter().any(|x| x == tool)))
        .filter_map(|a| a["id"].as_str())
        .collect();
    {
        json!({
            "id": id, "tool": tool, "operation": op, "plain": plain_action(tool, op),
            "amount_field": amount_field, "agents": using,
            "rules": rules.iter().map(|r| json!({"id": r.id, "plain": r.plain, "state": rule_state_words(r.state)})).collect::<Vec<_>>(),
            "guard": {"set_up": gset, "mode": gmode, "words": gwords},
            "level": {"current": current, "enforced": enforced},
            "next_level": next,
        })
    }
}

/// Every effectful operation of the project's tools as a trust action.
pub fn actions_of(f: &Facts, agents: &[J]) -> Result<Vec<J>> {
    let mut seen = BTreeSet::new();
    let mut out = vec![];
    for t in f.model.tools.iter().filter(|t| t.effect_class == EffectClass::Effect) {
        if !seen.insert((t.tool.to_string(), t.operation.clone())) {
            continue;
        }
        let units = (t.units.len() == 1).then(|| t.units.keys().next().cloned()).flatten();
        out.push(action_view(f, agents, t.tool.as_str(), &t.operation, units));
    }
    Ok(out)
}

// ------------------------------------------------------------------ gauges

fn n(k: u64, one: &str, many: &str) -> String {
    format!("{k} {}", if k == 1 { one } else { many })
}

fn assessment_gauge(f: &Facts) -> J {
    let Some(c) = &f.latest_agent else {
        return json!({"state": "none", "words": "No check of the agent has finished yet, so there is nothing to report.", "check": J::Null, "at_ms": J::Null});
    };
    let kind = c.outcome.as_ref().and_then(|o| o["kind"].as_str()).unwrap_or("");
    let confirmed = c.outcome.as_ref().and_then(|o| o["confirmed"].as_u64()).unwrap_or(0);
    let (state, words) = match kind {
        "confirmed_failure" => (
            "found_problems",
            format!("The latest check found {} to look at.", n(confirmed.max(1), "problem", "problems")),
        ),
        "candidates_only" => (
            "found_problems",
            "The latest check found problems only with rules that are still suggestions, not rules you use."
                .to_string(),
        ),
        "no_problems_within_limits" => (
            "held",
            "Nothing broke in the situations the latest check tried. That covers only those situations, not every one."
                .to_string(),
        ),
        "stopped" => ("incomplete", "The latest check was stopped before it finished.".to_string()),
        "infrastructure_failure" => {
            ("incomplete", "The latest check did not finish because something went wrong while running it.".to_string())
        }
        "missing_evidence" => {
            ("incomplete", "The latest check could not decide some rules because evidence was missing.".to_string())
        }
        _ => ("incomplete", "The latest check did not produce a result that says whether the rules held.".to_string()),
    };
    json!({"state": state, "words": words, "check": c.id, "at_ms": c.finished_ms})
}

fn integrity_gauge(home: &Home, r: Option<&Issued>) -> J {
    let Some(r) = r else {
        return json!({"state": "none", "words": "No certificate has been issued, so there is no record to check.", "report": J::Null, "at_ms": J::Null});
    };
    use geo_contracts::AssessmentIntegrity as I;
    let (state, words) = if !r.signed {
        (
            "draft",
            "The latest report was made without a signature, so nothing shows who made it or that it is unchanged."
                .to_string(),
        )
    } else {
        match assessment::verify_here(home, r).map(|v| v.standing.integrity) {
            Ok(I::VerifiedAgainstTrustedInputs) => (
                "signed",
                "The latest certificate is unchanged since it was signed, by this computer's own key. It is self-signed, not checked by anyone else.".to_string(),
            ),
            Ok(I::Invalid) => (
                "invalid",
                "Something in the latest certificate changed after it was signed, or a signature is wrong. Do not rely on it.".to_string(),
            ),
            Ok(I::Unsigned) => ("draft", "The latest report carries no signature.".to_string()),
            Ok(I::Unverifiable) => (
                "signed",
                "The latest certificate is signed, but not by a key this computer trusts, so its integrity cannot be shown here.".to_string(),
            ),
            Err(_) => ("signed", "The latest certificate is signed. It could not be re-checked just now.".to_string()),
        }
    };
    json!({"state": state, "words": words, "report": r.id, "at_ms": r.issued_ms})
}

fn applicability_gauge(f: &Facts) -> J {
    let Some(r) = f.reports.first() else {
        return json!({"state": "none", "words": "No certificate has been issued, so there is nothing to compare with the project.", "issued_for": J::Null, "current": J::Null});
    };
    let current = f.revision_now.clone().or_else(|| f.readiness_revision());
    let (state, words) = match f.subject_is_current(&r.subject).or_else(|| current.as_deref().map(|c| c == r.subject)) {
        Some(true) => ("current", "The project is at the version the latest certificate was issued for."),
        Some(false) => (
            "changed",
            "The project has changed since the latest certificate was issued, so it no longer describes this version.",
        ),
        None => ("unknown", "The project's current version could not be read to compare with the certificate."),
    };
    json!({"state": state, "words": words, "issued_for": r.subject, "current": current})
}

// ------------------------------------------------------------------ the next step

fn route(f: &Facts, tail: &str) -> String {
    conditions::route(f, tail)
}

fn step(kind: &str, words: impl Into<String>, label: &str, link: String, why: Option<String>) -> J {
    let mut v = json!({"kind": kind, "words": words.into(), "label": label, "link": link});
    if let Some(w) = why {
        v["why"] = json!(w);
    }
    v
}

/// The one thing to do next, chosen in a fixed order (first that applies):
/// see what Geometer found, answer its question, check the project, follow the running check, deal with an open
/// problem, keep a fixed problem's check, issue a certificate for the latest check, recheck what changed, watch in
/// shadow, otherwise nothing is waiting.
pub fn next_step(f: &Facts, cannot_replay: &dyn Fn(&str) -> Option<String>, has_actions: bool, has_guard: bool) -> J {
    // 1. Geometer has not looked at the project.
    let Some(readiness) = &f.readiness else {
        return step(
            "inspect",
            "Geometer has not looked at this project yet. See what it found first: what the project is, what its agent can do and what can be checked.",
            "See what Geometer found",
            route(f, ""),
            None,
        );
    };
    // 2. It needs one answer from the person.
    if let Some(need) = readiness["needs"].as_array().and_then(|a| a.first()) {
        let items = need["items"].as_array().cloned().unwrap_or_default();
        let ask = items
            .first()
            .and_then(|i| i["ask"].as_str())
            .unwrap_or("Geometer needs one answer before it can check this project.");
        let words = match items.len() {
            0 | 1 => ask.to_string(),
            k => format!("{} ({} more questions follow, each with a suggested answer.)", sentence(ask), k - 1),
        };
        return step("answer", words, "Answer the question", route(f, ""), need["why"].as_str().map(String::from));
    }
    // 3. Nothing finished and nothing running.
    if f.latest_agent.is_none() && f.running.is_none() {
        let can = readiness["can_check"] != false;
        return step(
            "check",
            if can {
                "No check has finished yet. Check this project to find where the agent breaks a rule and what held."
            } else {
                "No check has finished yet, and Geometer could not find anything to check automatically. Open the project to see what is missing."
            },
            "Check this project",
            route(f, "checks"),
            None,
        );
    }
    // 4. A check is running.
    if let Some(c) = &f.running {
        let words = "A check is running. Follow it to see what it finds as it goes.";
        return step("follow", words, "Follow the running check", route(f, &format!("checks/{}", c.id)), None);
    }
    // 5. An open problem.
    if let Some(p) = f.open_problems().first() {
        let link = route(f, &format!("problems/{}", p.id));
        return match cannot_replay(&p.id) {
            None => step(
                "fix",
                format!("{} Change the code, then check your fix against the recorded run.", sentence(&p.headline)),
                "Check my fix",
                link,
                None,
            ),
            Some(why) => step(
                "read_problem",
                format!("{} Its recorded run cannot be repeated, so read what happened.", sentence(&p.headline)),
                "Read the problem",
                link,
                Some(why),
            ),
        };
    }
    // 6. A fixed problem whose check is not kept.
    if let Some(p) = f.problems.iter().find(|p| p.fixed && !p.kept) {
        return step(
            "keep",
            "A fix held when it was checked, but the check is not kept yet. Keep it so CI runs it on every change.",
            "Keep this check",
            route(f, &format!("problems/{}", p.id)),
            None,
        );
    }
    // 7. No certificate for the latest check.
    if let Some(c) = &f.latest_agent
        && !f.reports.iter().any(|r| r.check == c.id)
    {
        return step(
            "certificate",
            if f.reports.is_empty() {
                "No certificate has been issued yet. Issue one to freeze what the latest check found, in a form someone else can check."
            } else {
                "The latest check has no certificate yet. Issue one to freeze what it found."
            },
            "Issue the certificate",
            route(f, "certificate"),
            None,
        );
    }
    // 8. The project changed since the certificate.
    if let Some(r) = f.reports.first()
        && f.subject_is_current(&r.subject) == Some(false)
    {
        return step(
            "recheck",
            "The project has changed since the latest certificate was issued. Recheck what changed so the evidence describes this version.",
            "Recheck what changed",
            route(f, "checks"),
            None,
        );
    }
    // 9. No Guard watching anything.
    if has_actions && !has_guard {
        return step(
            "shadow",
            "Guard is not watching any of the agent's actions yet. Watch in shadow first: Guard records what it would have done and blocks nothing.",
            "Watch in shadow",
            route(f, "guard"),
            None,
        );
    }
    step(
        "nothing",
        "Nothing is waiting for you. `geo status` shows, for each action, what Guard does with it now.",
        "Nothing waiting",
        route(f, "guard"),
        None,
    )
}

fn sentence(s: &str) -> String {
    let t = s.trim();
    if t.is_empty() || t.ends_with(['.', '!', '?']) { t.to_string() } else { format!("{t}.") }
}

// ------------------------------------------------------------------ the view

/// `GET /api/projects/{id}/trust`.
pub fn view(home: &Home, project_id: &str) -> Result<J> {
    let f = Facts::load(home, project_id)?;
    build(home, &f)
}

/// The trust view of already-gathered facts.
pub fn build(home: &Home, f: &Facts) -> Result<J> {
    let agents = agents_of(f);
    let actions = actions_of(f, &agents)?;
    let has_guard = actions.iter().any(|a| a["guard"]["mode"] != "none");
    let next = next_step(f, &|id| crate::app::cannot_replay_live(home, id), !actions.is_empty(), has_guard);
    let open_p = f.open_problems().len();
    let situations = crate::situations::build(home, f);
    let checklist = crate::checklist::build(home, f, situations.as_ref());
    Ok(json!({
        "project": {"id": f.project.id, "name": f.project.name, "root": f.project.root,
            "revision": f.readiness_revision().or_else(|| f.revision_now.clone())},
        "generated_ms": f.now_ms,
        "agents": agents,
        "actions": actions,
        "gauges": {
            "assessment": assessment_gauge(f),
            "integrity": integrity_gauge(home, f.reports.first()),
            "applicability": applicability_gauge(f),
        },
        "next": next,
        "situations": situations,
        "checklist": checklist,
        "counts": {"checks": f.checks.len(), "open_problems": open_p,
            "kept_checks": f.problems.iter().filter(|p| p.kept).count(), "reports": f.reports.len()},
        "notes": f.model.note.iter().collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guard_that_is_not_running_gives_level_zero() {
        let mut g = ToolGuard {
            tool: "payments".into(),
            dir: Default::default(),
            configured_mode: "shadow".into(),
            upstream: String::new(),
            admin: String::new(),
            running: false,
            runtime_mode: None,
            operations: vec!["refund".into()],
            started_ms: None,
        };
        assert_eq!(derived_level(Some(&g), "refund"), (0, false));
        assert_eq!(derived_level(None, "refund"), (0, false));
        g.running = true;
        assert_eq!(derived_level(Some(&g), "refund"), (1, false));
        assert_eq!(
            derived_level(Some(&g), "lookup"),
            (0, false),
            "an operation the policy does not route is not watched"
        );
        g.runtime_mode = Some("enforce".into());
        assert_eq!(derived_level(Some(&g), "refund"), (1, true));
    }

    #[test]
    fn sentences_end_once() {
        assert_eq!(sentence("It refunded twice"), "It refunded twice.");
        assert_eq!(sentence("It refunded twice."), "It refunded twice.");
        assert_eq!(sentence(""), "");
    }
}
