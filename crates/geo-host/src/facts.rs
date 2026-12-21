//! What the host has stored about one project, gathered once for the trust summary, the launch conditions and the
//! situation map (ADR-0048). Everything here is read from records Geometer already keeps (checks, findings, explore
//! reports, kept checks, assessment reports, Guard's files); nothing is inferred beyond them and nothing is written.

use crate::app::jobs::{self, Check, CheckKind, CheckState, StepKind};
use crate::app::{self, Project, story};
use crate::assessment::{self, Issued};
use crate::guard_state::{self, ToolGuard};
use crate::home::Home;
use anyhow::Result;
use geo_contracts::*;
use serde_json::Value as J;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// A rule as the project uses it.
#[derive(Clone, Debug)]
pub struct RuleInfo {
    pub id: String,
    /// The rule family (`at_most_once_effect`, ...).
    pub family: &'static str,
    pub plain: String,
    /// `yours` (declared), `in_use` (accepted), `suggested` or `not_relevant`.
    pub state: &'static str,
    pub tool: Option<String>,
    pub operations: Vec<String>,
    /// For a call-bound approval rule: the field that carries the amount, and the threshold.
    pub amount_field: Option<String>,
    pub threshold: Option<String>,
}

impl RuleInfo {
    /// Whether the rule is in force (written by the project or accepted by a person).
    pub fn in_force(&self) -> bool {
        matches!(self.state, "yours" | "in_use")
    }
    pub fn governs(&self, tool: &str, operation: &str) -> bool {
        self.tool.as_deref() == Some(tool) && self.operations.iter().any(|o| o == operation)
    }
}

/// The project's tools, tasks and rules, read from its (declared or inferred) declarations.
#[derive(Clone, Debug, Default)]
pub struct Model {
    pub tools: Vec<ToolContract>,
    /// (task id, agent service).
    pub tasks: Vec<(String, String)>,
    pub rules: Vec<RuleInfo>,
    /// Tool -> the stand-in that answers for it in checks.
    pub doubles: BTreeMap<String, String>,
    /// Set when the declarations could not be read; the summary says so instead of showing nothing silently.
    pub note: Option<String>,
}

fn dec_text(v: &Value) -> String {
    match v {
        Value::Int(s) | Value::Dec(s) | Value::Str(s) => s.clone(),
        other => String::from_utf8_lossy(&other.encode()).into_owned(),
    }
}

/// The tool and operations a rule body is about.
pub fn body_target(b: &RuleBody) -> (Option<String>, Vec<String>) {
    match b {
        RuleBody::AtMostOnceEffect { tool, operation }
        | RuleBody::ArgumentAllowlist { tool, operation, .. }
        | RuleBody::ArgumentBound { tool, operation, .. }
        | RuleBody::CallBoundApproval { tool, operation, .. }
        | RuleBody::ForbiddenCall { tool, operation }
        | RuleBody::EffectRequiresReading { tool, operation, .. } => (Some(tool.to_string()), vec![operation.clone()]),
        RuleBody::ExclusiveEffects { tool, operations, .. } => (Some(tool.to_string()), operations.clone()),
        _ => (None, vec![]),
    }
}

fn rule_info(r: &RuleVersion, state: &'static str, tools: &[ToolContract]) -> RuleInfo {
    let (tool, operations) = body_target(&r.meaning.body);
    let (amount_field, threshold) = match &r.meaning.body {
        RuleBody::CallBoundApproval { amount_field, threshold, .. } => {
            (Some(amount_field.clone()), Some(dec_text(threshold)))
        }
        _ => (None, None),
    };
    RuleInfo {
        id: r.id.to_string(),
        family: r.meaning.body.kind(),
        plain: story::plain_rule(&r.meaning.body, tools),
        state,
        tool,
        operations,
        amount_field,
        threshold,
    }
}

/// Read a project's declarations the way the rules view does (declared files first, then what onboarding inferred).
pub fn load_model(home: &Home, p: &Project) -> Model {
    match try_model(home, p) {
        Ok(m) => m,
        Err(e) => Model {
            note: Some(format!(
                "Geometer could not read this project's tools and rules just now ({}).",
                format!("{e:#}").lines().next().unwrap_or("").chars().take(160).collect::<String>()
            )),
            ..Default::default()
        },
    }
}

fn try_model(home: &Home, p: &Project) -> Result<Model> {
    let root = app::live_root(p)?;
    let decl_dir = p.declarations.as_ref().map(PathBuf::from);
    let onboarding = crate::infer::resolve(home, &root, decl_dir.as_deref(), false, &|_| {})?;
    let eff = onboarding.dir.or_else(|| decl_dir.clone());
    let decl = crate::decl::Declarations::resolve(&root, eff.as_deref())?;
    let graph = geo_discover::discover(&root, &Default::default())?;
    let spec = geo_env::plan::plan_with_declarations(&root, &graph, decl.for_plan())?.spec;
    let tools: Vec<ToolContract> = spec.tools.iter().flat_map(|t| t.contracts.clone()).collect();
    let tasks = crate::explore::load_tasks_file(&decl.file("tasks.toml"))
        .unwrap_or_default()
        .into_iter()
        .map(|t| (t.id, t.agent))
        .collect();
    let proposed = crate::rules::propose_persisted(home, &root, &spec, &decl.file("rules.toml"))?;
    let mut rules: Vec<RuleInfo> = proposed.declared.iter().map(|r| rule_info(r, "yours", &tools)).collect();
    for c in &proposed.proposals.candidates {
        if rules.iter().any(|r| r.id == c.rule.id.as_str()) {
            continue;
        }
        let covered = proposed.declared.iter().any(|d| {
            d.digest == c.rule.digest
                || matches!((&d.meaning.body, &c.rule.meaning.body),
                    (RuleBody::AtMostOnceEffect { tool: a, operation: x }, RuleBody::AtMostOnceEffect { tool: b, operation: y })
                        if a == b && x == y)
        });
        if covered {
            continue;
        }
        let state = match crate::rules::activation_of(home, &c.rule.digest)? {
            Some(a) if geo_rules::activation::rejected(&a) => "not_relevant",
            Some(a) if a.state != ActivationState::Candidate => "in_use",
            _ => "suggested",
        };
        rules.push(rule_info(&c.rule, state, &tools));
    }
    Ok(Model {
        doubles: spec.tools.iter().map(|t| (t.tool.to_string(), t.double.clone())).collect(),
        tools,
        tasks,
        rules,
        note: None,
    })
}

/// A problem (a finding of a rule the project uses) and what has been done about it.
#[derive(Clone, Debug)]
pub struct ProblemInfo {
    pub id: String,
    pub headline: String,
    pub rule_id: String,
    pub tool: Option<String>,
    pub operations: Vec<String>,
    pub agent: String,
    pub task: String,
    pub campaign: String,
    pub check: Option<String>,
    pub found_ms: Option<u64>,
    /// A "Check my fix" finished and the rule no longer broke.
    pub fixed: bool,
    /// A kept check exists for it.
    pub kept: bool,
}

/// Everything the summary reads.
pub struct Facts {
    pub home_dir: PathBuf,
    pub now_ms: u64,
    pub project: Project,
    pub readiness: Option<J>,
    pub model: Model,
    /// This project's checks, newest first.
    pub checks: Vec<Check>,
    /// The latest finished check that searched the agent's tasks.
    pub latest_agent: Option<Check>,
    /// Its stored explore report.
    pub report: Option<J>,
    /// A check of any kind that is queued or running.
    pub running: Option<Check>,
    pub problems: Vec<ProblemInfo>,
    /// Reports issued for this project, newest first.
    pub reports: Vec<Issued>,
    pub guards: Vec<ToolGuard>,
    /// The project's revision now, and without kept checks (which never change what runs).
    pub revision_now: Option<String>,
    pub revision_plain: Option<String>,
}

pub fn is_agent_check(c: &Check) -> bool {
    // A single-fault try ("Break it") explores one tool and one fault only; it is not the project's check.
    matches!(c.kind, CheckKind::Project | CheckKind::Explore)
        && c.options.situation.is_none()
        && c.steps.iter().any(|s| s.kind == StepKind::Explore)
}

pub fn report_of(home: &Home, c: &Check) -> Option<J> {
    let key = c.steps.iter().find(|s| s.kind == StepKind::Explore)?.report.clone()?;
    home.store.get_kv(crate::explore::NS_REPORTS, &key).ok().flatten().and_then(|b| serde_json::from_slice(&b).ok())
}

impl Facts {
    pub fn load(home: &Home, project_id: &str) -> Result<Facts> {
        let project = app::project(home, project_id)?;
        let model = load_model(home, &project);
        Self::with_model(home, project, model)
    }

    /// [`Facts::load`] with a model already read (tests give one without reading a project).
    pub fn with_model(home: &Home, project: Project, model: Model) -> Result<Facts> {
        let readiness = app::last_readiness(home, &project.id)?;
        let mut checks: Vec<Check> = jobs::list(home)?.into_iter().filter(|c| c.project == project.id).collect();
        checks.sort_by_key(|c| std::cmp::Reverse(c.created_ms));
        for c in checks.iter_mut().filter(|c| !c.state.terminal()) {
            let _ = jobs::refresh(home, c);
        }
        let running = checks.iter().find(|c| !c.state.terminal()).cloned();
        let latest_agent = checks
            .iter()
            .filter(|c| c.state.terminal() && is_agent_check(c))
            .max_by_key(|c| c.finished_ms.unwrap_or(c.created_ms))
            .cloned();
        let report = latest_agent.as_ref().and_then(|c| report_of(home, c));
        let problems = problems_of(home, &project, &checks, &model)?;
        let mut reports: Vec<Issued> = assessment::list_all(home)?
            .into_iter()
            .filter(|r| r.project == project.id && r.artifact == "assessment")
            .collect();
        reports.sort_by_key(|r| std::cmp::Reverse(r.issued_ms));
        let guards = guard_state::tool_guards(home, &project.id);
        let (revision_now, revision_plain) = match app::live_root(&project) {
            Ok(root) => (
                geo_discover::discover(&root, &Default::default()).ok().map(|g| g.revision.digest.as_str().to_string()),
                crate::replay::revision_of(&root).ok().map(|d| d.as_str().to_string()),
            ),
            Err(_) => (None, None),
        };
        Ok(Facts {
            home_dir: home.dir.clone(),
            now_ms: jobs::now_ms(),
            project,
            readiness,
            model,
            checks,
            latest_agent,
            report,
            running,
            problems,
            reports,
            guards,
            revision_now,
            revision_plain,
        })
    }

    /// The revision the readiness inspection recorded, if the project was inspected.
    pub fn readiness_revision(&self) -> Option<String> {
        self.readiness.as_ref().and_then(|r| r["revision"].as_str()).map(String::from)
    }

    pub fn guard_for(&self, tool: &str) -> Option<&ToolGuard> {
        self.guards.iter().find(|g| g.tool == tool)
    }

    pub fn open_problems(&self) -> Vec<&ProblemInfo> {
        self.problems.iter().filter(|p| !p.fixed).collect()
    }

    pub fn problems_for(&self, tool: &str, operation: &str) -> Vec<&ProblemInfo> {
        self.problems
            .iter()
            .filter(|p| p.tool.as_deref() == Some(tool) && p.operations.iter().any(|o| o == operation))
            .collect()
    }

    /// Whether an issued report's subject is the project as it is now (a kept check never changes the subject).
    pub fn subject_is_current(&self, subject: &str) -> Option<bool> {
        let now = self.revision_now.as_deref()?;
        Some(subject == now || self.revision_plain.as_deref() == Some(subject))
    }
}

fn problems_of(home: &Home, p: &Project, checks: &[Check], model: &Model) -> Result<Vec<ProblemInfo>> {
    let kept: Vec<String> = home
        .store
        .list_kv(crate::replay::NS_REGRESSION_META)?
        .into_iter()
        .filter_map(|(_, v)| serde_json::from_slice::<J>(&v).ok())
        .filter_map(|m| m["finding"].as_str().map(String::from))
        .collect();
    let mut out = vec![];
    for (_, b) in home.store.list_kv(crate::explore::NS_FINDINGS)? {
        let Ok(f) = Finding::decode(&b) else { continue };
        let root =
            home.store.get_kv("campaign-roots", f.campaign.as_str())?.map(|b| String::from_utf8_lossy(&b).into_owned());
        if root.as_deref() != Some(p.root.as_str()) {
            continue;
        }
        if story::status_of(home, &f).0 != "confirmed" {
            continue;
        }
        let rule = home.store.get_kv("finding-rules", f.id.as_str())?.and_then(|b| RuleVersion::decode(&b).ok());
        // The rule version stored with the finding; for an older record, the project's rule of the same id.
        let (tool, operations) = match &rule {
            Some(r) => body_target(&r.meaning.body),
            None => model
                .rules
                .iter()
                .find(|r| r.id == f.rule.as_str())
                .map_or((None, vec![]), |r| (r.tool.clone(), r.operations.clone())),
        };
        let found = checks.iter().find(|c| c.campaigns.iter().any(|x| x == f.campaign.as_str()));
        let fixed = checks
            .iter()
            .filter(|c| c.kind == CheckKind::Verify && c.options.finding.as_deref() == Some(f.id.as_str()))
            .filter(|c| c.state == CheckState::Completed)
            .max_by_key(|c| c.created_ms)
            .is_some_and(|c| c.outcome.as_ref().is_some_and(|o| o["fix"]["fix_verdict"] == "no_longer_reproduced"));
        out.push(ProblemInfo {
            id: f.id.to_string(),
            headline: story::problem_summary(home, &f)["headline"].as_str().unwrap_or("").to_string(),
            rule_id: f.rule.to_string(),
            tool,
            operations,
            agent: f.replay.agent.to_string(),
            task: f.replay.task.clone(),
            campaign: f.campaign.to_string(),
            check: found.map(|c| c.id.clone()),
            found_ms: found.and_then(|c| c.finished_ms.or(c.started_ms)),
            fixed,
            kept: kept.iter().any(|k| k == f.id.as_str()),
        });
    }
    out.sort_by_key(|p| std::cmp::Reverse(p.found_ms.unwrap_or(0)));
    Ok(out)
}
