//! The one condition the status summary still judges: is Guard watching an action (ADR-0048, plan 6.10).
//!
//! Autonomy levels 2 to 5 (ask every time, ask above a limit, act and be checked afterwards, act alone) were
//! retired on 11 November 2026 on the owner's answer to Deferred D90 item 5: nothing could raise a level, so
//! their conditions (a rule held, no open problem, a fix kept, days in shadow, a current certificate) and the
//! statistics behind them were removed with them. What is left is level 1, "Guard watches this action".
//!
//! The rules that keep it honest:
//!
//! - **Unknown is never met.** A template that cannot be judged reports `unknown`, and a missing record reports
//!   `missing`; only evidence that is there reports `met`.
//! - **Words carry what Guard is doing**, and the condition carries a project reference (`project/{id}/...`, see
//!   [`route`]) naming the part of the project that shows its evidence.
//!
//! Used by [`crate::trust`], which shows it as "what turns Guard on" for an action nothing watches yet.

use crate::facts::Facts;
use crate::guard_state;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Condition {
    pub id: String,
    pub template: String,
    pub plain: String,
    /// `met`, `missing`, `unknown` or `not_enough_evidence`.
    pub state: String,
    pub evidence: Option<String>,
    pub link: Option<String>,
}

impl Condition {
    /// Met: nothing is in the way.
    pub fn clear(&self) -> bool {
        self.state == "met"
    }
}

/// A condition chosen from a template, with its parameters.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ConditionSpec {
    pub template: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
}

impl ConditionSpec {
    pub fn new(template: &str, params: &[(&str, &str)]) -> ConditionSpec {
        ConditionSpec {
            template: template.to_string(),
            params: params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        }
    }
    fn p(&self, k: &str) -> Option<&str> {
        self.params.get(k).map(String::as_str).filter(|s| !s.trim().is_empty())
    }
    /// A stable id from the template and its parameters.
    pub fn id(&self) -> String {
        let mut s = self.template.clone();
        for (k, v) in &self.params {
            if k != "by" {
                s.push(':');
                s.push_str(v);
            }
        }
        s
    }
}

/// Build a condition from its spec, so every one carries the same id and template.
fn cond(spec: &ConditionSpec, plain: String, state: &str, evidence: Option<String>, link: Option<String>) -> Condition {
    Condition { id: spec.id(), template: spec.template.clone(), plain, state: state.into(), evidence, link }
}

/// The reference a condition gives for the part of the project that shows its evidence: `project/{id}` or
/// `project/{id}/{tail}`. (It used to be a workspace address, `#/p/{id}/{tail}`; the workspace was removed, so the
/// word "workspace" and the `#/p/` form are gone. The last segment is still the problem id for a problem link,
/// which is what `geo status` reads to build the command for the next step.)
pub fn route(f: &Facts, tail: &str) -> String {
    if tail.is_empty() { format!("project/{}", f.project.id) } else { format!("project/{}/{tail}", f.project.id) }
}

fn split_action(a: &str) -> (&str, &str) {
    a.split_once('.').unwrap_or((a, ""))
}

/// The Guards an action's condition is about: the action's tool (with its routing), or every Guard of the project.
fn guards_for<'a>(f: &'a Facts, action: Option<&str>) -> Vec<&'a guard_state::ToolGuard> {
    match action {
        Some(a) => {
            let (tool, op) = split_action(a);
            f.guards.iter().filter(|g| g.tool == tool && (op.is_empty() || g.routes(op))).collect()
        }
        None => f.guards.iter().collect(),
    }
}

fn eval_guard_watching(f: &Facts, s: &ConditionSpec) -> Condition {
    let plain = "Guard is watching".to_string();
    let link = Some(route(f, "guard"));
    let gs = guards_for(f, s.p("action"));
    if gs.is_empty() {
        return cond(
            s,
            match s.p("action") {
                Some(a) => format!("Guard is watching {a}"),
                None => plain,
            },
            "missing",
            Some("Guard is not set up for this tool, or its policy does not route this action.".into()),
            link,
        );
    }
    if let Some(g) = gs.iter().find(|g| g.running) {
        return cond(s, plain, "met", Some(g.words(&g.tool)), link);
    }
    cond(s, plain, "missing", Some(gs[0].words(&gs[0].tool)), link)
}

/// Judge one condition from stored evidence.
pub fn evaluate(f: &Facts, s: &ConditionSpec) -> Condition {
    match s.template.as_str() {
        "guard_watching" => eval_guard_watching(f, s),
        other => cond(
            s,
            other.replace('_', " "),
            "unknown",
            Some("Geometer does not know this kind of condition.".into()),
            None,
        ),
    }
}

/// What it takes for an action to be watched (level 1): Guard watching it. This is all there is to ask for now;
/// the conditions for levels 2 to 5 were retired on 11 November 2026 (Deferred D90 item 5).
pub fn defaults_for(tool: &str, operation: &str) -> Vec<ConditionSpec> {
    vec![ConditionSpec::new("guard_watching", &[("action", &format!("{tool}.{operation}"))])]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_stable_and_skip_the_name() {
        let a = ConditionSpec::new("guard_watching", &[("action", "payments.refund"), ("by", "Ana")]);
        assert_eq!(a.id(), "guard_watching:payments.refund");
    }

    #[test]
    fn the_only_default_condition_is_guard_watching() {
        let v = defaults_for("payments", "refund");
        assert_eq!(v.iter().map(ConditionSpec::id).collect::<Vec<_>>(), ["guard_watching:payments.refund"]);
    }
}
