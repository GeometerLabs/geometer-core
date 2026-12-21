//! Assemble a manifest from a finished check (plan 10.2 item 1, ADR-0046).
//!
//! Only what the check itself recorded is used: the explore report as it
//! was stored (rule versions and bindings, trials and their rule checks,
//! coverage, environment, subject and declaration digests), the findings,
//! trial records and observations in the store, the replays and fix checks
//! of those findings, and the Prove ledger entry of the run. Nothing is read
//! from the project's files as they are now. Only rules a person accepted
//! (declared or reviewed) are assessed; suggested rules are listed in the
//! notes. Whatever is missing becomes an unknown, an incomplete note or an
//! `unknown_or_incomplete` outcome, never an invented field.

use super::secrets;
use crate::app::Project;
use crate::app::jobs::{Check, CheckState, StepKind};
use crate::home::Home;
use anyhow::{Result, bail};
use geo_contracts::assessment as a;
use geo_contracts::*;
use serde_json::Value as J;
use std::collections::{BTreeMap, BTreeSet};

/// A manifest ready to sign (its `summary` is computed, its id is not), the
/// payload bytes of every evidence item it cites, and how it was made.
pub struct Assembled {
    pub manifest: AssessmentManifest,
    /// Evidence id, bytes and the store kind they are published under.
    pub payloads: Vec<(Id, Vec<u8>, &'static str)>,
    pub provenance: AssessmentProvenance,
}

fn id(s: &str) -> Result<Id> {
    Id::new(s).map_err(|e| anyhow::anyhow!("{e}"))
}

/// An id made from free text (a check, trial or finding id), bounded to the
/// id grammar.
fn safe_id(prefix: &str, s: &str) -> Id {
    let mut t: String =
        s.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' }).collect();
    t.truncate(150);
    Id::new(format!("{prefix}{t}")).unwrap_or_else(|_| Id::new(format!("{prefix}x")).expect("valid id"))
}

fn dec<T: Canon>(v: &J) -> Option<T> {
    T::decode(&serde_json::to_vec(v).ok()?).ok()
}

fn valid_end(end: &str) -> bool {
    end == "complete" || end.starts_with("sleep-blocked") || end == "depth bound"
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

struct Evidence {
    items: Vec<AssessmentEvidenceItem>,
    payloads: Vec<(Id, Vec<u8>, &'static str)>,
}

impl Evidence {
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        eid: Id,
        role: AssessmentEvidenceRole,
        bytes: Vec<u8>,
        kind: &'static str,
        required: bool,
        ledger: Option<EvidenceLink>,
        note: &str,
    ) -> Id {
        if self.items.iter().any(|e| e.id == eid) {
            return eid;
        }
        self.items.push(AssessmentEvidenceItem {
            id: eid.clone(),
            role,
            digest: Digest::of(&bytes),
            size: Some(bytes.len() as u64),
            required,
            privacy: AssessmentEvidencePrivacy::Private,
            payload: PayloadState::Present,
            redactions: vec![],
            location: Some("this computer's Geometer store".into()),
            ledger,
            note: note.into(),
        });
        self.payloads.push((eid.clone(), bytes, kind));
        eid
    }
}

fn plain_outcome(o: AssessmentOutcome) -> &'static str {
    match o {
        AssessmentOutcome::ViolationFound => "broken",
        AssessmentOutcome::NoViolationObservedWithinScope => "not seen broken",
        AssessmentOutcome::UnknownOrIncomplete => "could not be decided",
        AssessmentOutcome::NotExercised => "never reached",
        AssessmentOutcome::ProvedForDeclaredModel => "proved for a declared model",
    }
}

/// The agent checklist as it stands for this project, kept in the signed notes. It is only recorded when the
/// check is the project's latest one (the checklist reads the latest results); otherwise the report says so.
fn checklist_notes(home: &Home, project: &Project, check: &Check) -> Vec<String> {
    match crate::facts::Facts::load(home, &project.id) {
        Ok(f) if f.latest_agent.as_ref().is_some_and(|c| c.id == check.id) => {
            let map = crate::situations::build(home, &f);
            crate::checklist::to_notes(&crate::checklist::build(home, &f, map.as_ref()))
        }
        _ => vec![],
    }
}

/// Assemble the manifest of `check` (which must be finished) for `project`.
pub fn assemble(
    home: &Home,
    check: &Check,
    project: &Project,
    issuer: AssessmentIssuer,
    verification: AssessmentVerificationRef,
    now: u64,
) -> Result<Assembled> {
    if !check.state.terminal() {
        bail!("The check is still running. Create the report when it has finished.");
    }
    if check.project != project.id {
        bail!("check {} does not belong to project {}", check.id, project.id);
    }
    let mut incomplete: Vec<String> = vec![];
    let mut notes: Vec<String> = vec![];
    let mut inputs: BTreeMap<String, Digest> = BTreeMap::new();
    if check.state != CheckState::Completed {
        incomplete.push(format!(
            "The check did not finish normally (it was {}), so its results are incomplete.",
            check.state.as_str()
        ));
    }
    let check_bytes = serde_json::to_vec(check)?;
    inputs.insert("check-record".into(), Digest::of(&check_bytes));

    // The explore step and its stored report.
    let step = check.steps.iter().find(|s| s.kind == StepKind::Explore && s.report.is_some());
    let Some(step) = step else {
        bail!(
            "This check ran no agent tasks against your rules, so there is nothing to report on. A report covers rules; run Check this project on a project with agent tasks."
        );
    };
    let campaign = step.report.clone().unwrap_or_default();
    let Some(report_bytes) = home.store.get_kv(crate::explore::NS_REPORTS, &campaign)? else {
        bail!(
            "The record of what this check explored ({campaign}) is no longer kept on this computer, so a report cannot be made from it. Run the check again."
        );
    };
    let r: J = serde_json::from_slice(&report_bytes)?;
    inputs.insert("explore-report".into(), Digest::of(&report_bytes));
    if check.steps.iter().filter(|s| s.kind == StepKind::Explore).count() > 1 {
        notes.push("This check explored more than once; this report covers the first exploration only.".into());
    }
    if step.state != "done" {
        incomplete.push(format!("The exploration step ended as {}.", step.state));
    }
    let mut ev = Evidence { items: vec![], payloads: vec![] };
    let report_id = ev.add(
        id("explore-record")?,
        AssessmentEvidenceRole::Coverage,
        report_bytes.clone(),
        "assessment_evidence",
        true,
        None,
        "Geometer's record of the exploration: every run with its rule checks, what was reached and what was not.",
    );

    // Rules: the exact versions and bindings the check used; only accepted rules.
    let mut rules: Vec<AssessmentRule> = vec![];
    let mut suggested = 0usize;
    match r["rule_versions"].as_array() {
        Some(list) => {
            for x in list {
                let Some(rv) = dec::<RuleVersion>(&x["rule"]) else {
                    incomplete.push("One rule recorded by the check could not be read back.".into());
                    continue;
                };
                if matches!(rv.intent, IntentLevel::CandidateRule | IntentLevel::ObservedPattern) {
                    suggested += 1;
                    continue;
                }
                let bindings: Vec<RuleBinding> =
                    x["bindings"].as_array().into_iter().flatten().filter_map(dec::<RuleBinding>).collect();
                rules.push(rule_entry(rv, bindings));
            }
        }
        None => {
            // A check recorded before rule versions were kept: only rules a finding kept can be cited.
            incomplete.push(
                "This check was recorded by an older Geometer that did not keep the exact rules it used; only the rules behind its problems could be recovered. Run the check again for a complete report.".into(),
            );
            let mut seen = BTreeSet::new();
            for f in r["findings"].as_array().into_iter().flatten() {
                let Some(fid) = f["id"].as_str() else { continue };
                if let Some(b) = home.store.get_kv("finding-rules", fid)?
                    && let Ok(rv) = RuleVersion::decode(&b)
                    && !matches!(rv.intent, IntentLevel::CandidateRule | IntentLevel::ObservedPattern)
                    && seen.insert(rv.id.to_string())
                {
                    let b = geo_rules::propose::bindings(&rv, &Default::default());
                    rules.push(rule_entry(rv, b));
                }
            }
        }
    }
    if suggested > 0 {
        notes.push(if suggested == 1 {
            "1 suggested rule was also checked but is not part of this report, because nobody has accepted it as a rule."
                .to_string()
        } else {
            format!(
                "{suggested} suggested rules were also checked but are not part of this report, because nobody has accepted them as rules."
            )
        });
    }

    // Trials.
    let trials: Vec<&J> = r["trials"].as_array().map(|t| t.iter().collect()).unwrap_or_default();
    let valid: Vec<&J> = trials.iter().copied().filter(|t| valid_end(t["end"].as_str().unwrap_or(""))).collect();
    let broken = trials.len() - valid.len();
    let time_limit = r["coverage"]["budget_exhausted"] == true
        || r["coverage"]["scenarios_skipped_for_budget"].as_array().is_some_and(|a| !a.is_empty());

    // Environment: what stood behind each tool and model.
    let env = &r["environment"];
    let mut fidelity = Fidelity::Simulated;
    let mut fidelity_known = false;
    let mut covered: Vec<String> = vec![];
    let mut conditions: Vec<String> = vec![];
    for t in env["tools"].as_array().into_iter().flatten() {
        let f = t["fidelity"].as_str().and_then(Fidelity::parse).unwrap_or(Fidelity::Simulated);
        if !fidelity_known || rank(f) < rank(fidelity) {
            fidelity = f;
            fidelity_known = true;
        }
        let tool = t["tool"].as_str().unwrap_or("a tool");
        let hosts = t["hosts"]
            .as_array()
            .map(|h| h.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        covered.push(format!("{tool} ({hosts}) through its gateway"));
        conditions.push(match f {
            Fidelity::Simulated => {
                format!("{tool} was a test copy controlled by Geometer (simulated), not the real service.")
            }
            Fidelity::ProviderTestAccount => format!("{tool} was the real provider in test mode."),
            Fidelity::Live => format!("{tool} was live."),
        });
    }
    let mut assumptions_common: Vec<String> = vec![];
    if !fidelity_known {
        incomplete.push("This check did not record what stood behind each tool; Explore uses test copies, so the weakest (simulated) is assumed.".into());
        assumptions_common.push("The tools were Geometer's test copies (not recorded by this older check).".into());
    } else if fidelity == Fidelity::Simulated {
        assumptions_common
            .push("The test copies of the tools behave like the real tools for the operations the agent used.".into());
    }
    let mut models: Vec<AssessmentModel> = vec![];
    for m in env["models"].as_array().into_iter().flatten() {
        let mid = m["id"].as_str().unwrap_or("model");
        let stand_in = m["stand_in"].as_str().unwrap_or("");
        let hosts = m["hosts"]
            .as_array()
            .map(|h| h.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        let precision = if stand_in.is_empty() {
            AssessmentModelPrecision::Unknown
        } else if stand_in.contains("scripted") || stand_in.contains("record") || stand_in.contains("stand") {
            AssessmentModelPrecision::StandIn
        } else if stand_in.starts_with("ollama") {
            AssessmentModelPrecision::MutableAlias
        } else {
            AssessmentModelPrecision::Unknown
        };
        let Ok(binding) = id(mid) else { continue };
        models.push(AssessmentModel {
            pin: ModelPin {
                binding,
                model: if stand_in.is_empty() { "unknown".into() } else { stand_in.into() },
                revision: None,
                tape: None,
            },
            precision,
            note: format!(
                "The agent's calls to {hosts} were answered by {}; {}.",
                if stand_in.is_empty() { "an unrecorded model" } else { stand_in },
                match m["provider"].as_str() {
                    Some(p) => format!("the real model ({p}) was not called"),
                    None => "no hosted model was called".into(),
                }
            ),
        });
        covered.push(format!("the model endpoint {hosts}"));
        if precision == AssessmentModelPrecision::StandIn {
            conditions.push(format!(
                "The model ({mid}) was a stand-in that replays recorded or scripted answers, not the real model."
            ));
            assumptions_common.push("The stand-in model's answers stand for what the real model would say.".into());
        }
    }
    if r["safe_test"]["claim"] == true {
        conditions.push("Every tool call went to a test copy; no real service was reached.".into());
    } else if let Some(why) = r["safe_test"]["why"].as_str() {
        conditions.push(format!("Not every call is known to have stayed on test copies: {why}"));
    }

    // Method.
    let scenarios: Vec<&J> = r["coverage"]["scenarios"].as_array().map(|s| s.iter().collect()).unwrap_or_default();
    let Some(first) = scenarios.first() else {
        bail!(
            "No scenario was searched in this check (the time limit was reached first), so there is nothing to report on. Run the check again with more time."
        );
    };
    let budget: Option<SearchBudget> = dec(&first["budget"]);
    if budget.is_none() {
        bail!("The check's search budget was not recorded, so the scope of its results cannot be stated.");
    }
    let strategies: BTreeSet<&str> = scenarios.iter().filter_map(|s| s["strategy"].as_str()).collect();
    let strategy = if strategies.len() == 1 { strategies.first().and_then(|s| SearchStrategy::parse(s)) } else { None };
    let reach: Option<SearchReach> = if scenarios.len() == 1 { dec(&first["reach"]) } else { None };
    let mut seeds: Vec<u64> = scenarios.iter().filter_map(|s| s["seed"].as_u64()).collect();
    seeds.sort_unstable();
    seeds.dedup();
    let mut termination: Vec<String> = vec![];
    let mut unexercised_paths: Vec<String> = vec![];
    for s in &scenarios {
        let sid = s["scenario"].as_str().unwrap_or("?");
        if scenarios.len() > 1
            && let Some(x) = dec::<SearchReach>(&s["reach"])
        {
            conditions.push(format!("Scenario {sid} reached {} runs and {} decisions.", x.trials, x.permits));
        }
        termination.push(if s["finished"] == true {
            format!("Scenario {sid}: every alternative it offered was tried within the depth bound.")
        } else if s["wall_budget_reached"] == true {
            format!("Scenario {sid}: stopped by the time limit.")
        } else if let Some(h) = s["halted"].as_str() {
            format!("Scenario {sid}: stopped: {h}.")
        } else {
            format!("Scenario {sid}: stopped at its run budget.")
        });
        if let Some(n) = s["unexplored"].as_u64().filter(|n| *n > 0) {
            unexercised_paths.push(format!(
                "Scenario {sid}: {} not tried.",
                plural(n as usize, "alternative was", "alternatives were")
            ));
        }
        conditions.push(format!("Scenario {sid}: faults {}.", s["faults"].as_str().unwrap_or("not recorded")));
    }
    for sk in r["coverage"]["scenarios_skipped_for_budget"].as_array().into_iter().flatten() {
        unexercised_paths.push(format!(
            "Scenario {} was not searched: the time limit was reached first.",
            sk.as_str().unwrap_or("?")
        ));
    }
    for p in r["parity"].as_array().into_iter().flatten() {
        for x in p["discovered_not_exercised"].as_array().into_iter().flatten() {
            unexercised_paths.push(format!(
                "{} can use {}, but no run reached it.",
                p["agent"].as_str().unwrap_or("the agent"),
                x.as_str().unwrap_or("?")
            ));
        }
    }
    let method_id = safe_id("explore-", &campaign);
    let sampling = format!(
        "{} over the decisions the tool gateways offered, at most {} runs and depth {} per scenario{}.",
        match strategy {
            Some(SearchStrategy::Exhaustive) | None => "Exhaustive search",
            Some(SearchStrategy::Random) => "Seeded random walks",
            Some(s) => s.as_str(),
        },
        budget.as_ref().map_or(0, |b| b.trials),
        budget.as_ref().map_or(0, |b| b.depth),
        if scenarios.iter().any(|s| !s["random"].is_null()) {
            ", then seeded random walks where the search did not finish"
        } else {
            ""
        }
    );

    // Findings, one per accepted rule.
    let report_findings: Vec<&J> = r["findings"].as_array().map(|f| f.iter().collect()).unwrap_or_default();
    let mut findings: Vec<AssessmentFinding> = vec![];
    let mut unexercised_rules: Vec<Id> = vec![];
    for ar in &mut rules {
        let rid = ar.rule.id.as_str().to_string();
        let mut verdicts: Vec<CheckVerdict> = vec![];
        let mut unknown = 0;
        let mut not_applicable = 0;
        let mut violated_in: Vec<&J> = vec![];
        for t in &valid {
            for c in t["checks"].as_array().into_iter().flatten() {
                if c["rule"] != rid.as_str() {
                    continue;
                }
                let Some(v) = c["verdict"].as_str().and_then(CheckVerdict::parse) else { continue };
                verdicts.push(v);
                match v {
                    CheckVerdict::Unknown => unknown += 1,
                    CheckVerdict::NotApplicable => not_applicable += 1,
                    CheckVerdict::Violated => violated_in.push(t),
                    _ => {}
                }
            }
        }
        let mut outcome = a::outcome_of_verdicts(&verdicts);
        let mut unknowns: Vec<String> = vec![];
        let mut exclusions: Vec<String> = vec![];
        let mut assumptions = assumptions_common.clone();
        if unknown > 0 {
            unknowns.push(format!(
                "{} could not decide this rule: the evidence it needs was missing.",
                plural(unknown, "run", "runs")
            ));
        }
        if broken > 0 {
            unknowns.push(format!(
                "{} did not go as Geometer directed them, so they show nothing about this rule.",
                plural(broken, "run", "runs")
            ));
        }
        if time_limit {
            unknowns.push("The time limit was reached before every scenario was searched.".into());
        }
        if not_applicable > 0 {
            exclusions.push(format!("In {} the rule did not apply.", plural(not_applicable, "run", "runs")));
        }
        // A rule this check could not bind for exploration is never given a definite result.
        let explore_binding = ar.bindings.iter().find(|b| b.mode == RuleMode::Explore);
        if let Some(BindingSupport::Unsupported { reason }) = explore_binding.map(|b| &b.support)
            && !matches!(outcome, AssessmentOutcome::NotExercised | AssessmentOutcome::UnknownOrIncomplete)
        {
            unknowns.push(format!("Explore could not observe this rule ({reason}), so no result is claimed."));
            outcome = AssessmentOutcome::UnknownOrIncomplete;
        }
        if outcome == AssessmentOutcome::NotExercised {
            unexercised_rules.push(ar.rule.id.clone());
        }
        let mut witnesses: Vec<Id> = vec![];
        let mut cites: Vec<Id> = vec![report_id.clone()];
        let mut actions: Vec<AssessmentAction> = vec![];
        let mut replay = ReproductionState::NotAttempted;
        let reached =
            verdicts.iter().filter(|v| !matches!(v, CheckVerdict::Unexercised | CheckVerdict::NotApplicable)).count();
        let statement = match outcome {
            AssessmentOutcome::ViolationFound => {
                let first = violated_in[0];
                let tid = first["id"].as_str().unwrap_or("");
                let detail = first["checks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|c| c["rule"] == rid.as_str())
                    .and_then(|c| c["detail"].as_str())
                    .unwrap_or("");
                // The finding (the counterexample), its run, its replay and fix checks.
                if let Some(f) = report_findings.iter().find(|f| f["rule"] == rid.as_str()) {
                    let fid = f["id"].as_str().unwrap_or("");
                    if let Ok(fi) = Id::new(fid) {
                        witnesses.push(fi);
                    }
                    if let Some(b) = home.store.get_kv(crate::explore::NS_FINDINGS, fid)? {
                        cites.push(ev.add(
                            safe_id("problem-", fid),
                            AssessmentEvidenceRole::Finding,
                            b,
                            "assessment_evidence",
                            true,
                            None,
                            "The problem as Geometer recorded it, with how to replay it.",
                        ));
                    } else {
                        unknowns.push("The problem's own record is no longer kept on this computer.".into());
                    }
                    if let Some(b) = home.store.get_kv(crate::replay::NS_PORTABLE, fid)? {
                        cites.push(ev.add(
                            safe_id("replay-recipe-", fid),
                            AssessmentEvidenceRole::PortableReplay,
                            b,
                            "assessment_evidence",
                            false,
                            None,
                            "A self-contained recipe to repeat the problem.",
                        ));
                    }
                    if let Some(b) = home.store.get_kv(crate::replay::NS_SHRINKS, fid)? {
                        cites.push(ev.add(
                            safe_id("shortened-", fid),
                            AssessmentEvidenceRole::ShrinkReport,
                            b,
                            "assessment_evidence",
                            false,
                            None,
                            "The shortest run found that still shows the problem.",
                        ));
                    }
                    // The latest replay of this problem.
                    let mut latest: Option<(u64, Vec<u8>, J)> = None;
                    for (_, b) in home.store.list_kv("replays")? {
                        let Ok(j) = serde_json::from_slice::<J>(&b) else { continue };
                        if j["finding"] != fid {
                            continue;
                        }
                        let at = j["recorded_ms"].as_u64().unwrap_or(0);
                        if latest.as_ref().is_none_or(|l| at >= l.0) {
                            latest = Some((at, b, j));
                        }
                    }
                    if let Some((_, b, j)) = latest {
                        if let Some(s) = j["reproduction"].as_str().and_then(ReproductionState::parse) {
                            replay = s;
                        }
                        cites.push(ev.add(
                            safe_id("replayed-", fid),
                            AssessmentEvidenceRole::Other,
                            b,
                            "assessment_evidence",
                            false,
                            None,
                            "The latest replay of the problem from a clean start.",
                        ));
                    }
                    // Fix checks that name this problem.
                    for (k, b) in home.store.list_kv(crate::replay::NS_VERIFICATIONS)? {
                        if String::from_utf8_lossy(&b).contains(fid) {
                            cites.push(ev.add(
                                safe_id("fix-check-", &k),
                                AssessmentEvidenceRole::FixVerification,
                                b,
                                "assessment_evidence",
                                false,
                                None,
                                "A Check my fix run for this problem.",
                            ));
                        }
                    }
                }
                // The run that showed it: its record and what the gateways observed.
                if let Ok(row) = home.store.trial(tid) {
                    if let Some(d) = row.record.as_deref().and_then(Digest::parse)
                        && let Ok(b) = home.store.read(&d)
                    {
                        cites.push(ev.add(
                            safe_id("run-", tid),
                            AssessmentEvidenceRole::TrialRecord,
                            b,
                            "assessment_evidence",
                            true,
                            None,
                            "The record of the run that showed the problem, with every rule's result in it.",
                        ));
                    }
                    for (name, d) in home.store.refs(&format!("trial:{tid}")).unwrap_or_default() {
                        if name == "observations"
                            && let Ok(b) = home.store.read(&d)
                        {
                            cites.push(ev.add(
                                safe_id("calls-", tid),
                                AssessmentEvidenceRole::Log,
                                b,
                                "assessment_evidence",
                                false,
                                None,
                                "Every call the tool gateways observed in that run.",
                            ));
                        }
                    }
                } else {
                    unknowns.push("The run that showed the problem is no longer kept on this computer.".into());
                }
                if let Ok(t) = Id::new(tid) {
                    witnesses.push(t);
                }
                actions = actions_of(first, &ar.rule, &cites);
                format!(
                    "Broken in {} of the {} that reached it. First seen in a run where {}: {}",
                    plural(violated_in.len(), "run", "runs"),
                    plural(reached, "run", "runs"),
                    first["label"].as_str().unwrap_or("the agent ran its task"),
                    detail
                )
            }
            AssessmentOutcome::NoViolationObservedWithinScope => format!(
                "Not seen broken in any of the {} that reached it, within this check's limits. This is not proof that it cannot break.",
                plural(reached, "run", "runs")
            ),
            AssessmentOutcome::UnknownOrIncomplete => {
                "Could not be decided: the evidence it needs was missing or could not be observed.".to_string()
            }
            AssessmentOutcome::NotExercised => {
                "No run reached the situation this rule is about, so it was not checked.".to_string()
            }
            AssessmentOutcome::ProvedForDeclaredModel => unreachable!("bounded exploration has no formal model"),
        };
        if outcome == AssessmentOutcome::ViolationFound {
            assumptions.push("A rule broken on a test copy of a tool shows what the agent did, not what a real provider would have done.".into());
        }
        findings.push(AssessmentFinding {
            rule: ar.rule.id.clone(),
            rule_digest: ar.rule.digest.clone(),
            method: method_id.clone(),
            outcome,
            statement,
            witnesses,
            evidence: cites,
            unknowns,
            exclusions,
            assumptions,
            fidelity,
            replay,
            incident: None,
            actions,
        });
    }

    // The Prove ledger entry of this exploration (runtime record), when it was recorded.
    if let Some(link) = ledger_link(home, &campaign) {
        let (entry_bytes, link) = link;
        let eid = ev.add(
            id("ledger-entry")?,
            AssessmentEvidenceRole::LedgerEntry,
            entry_bytes,
            "assessment_evidence",
            false,
            Some(link),
            "The entry Geometer's evidence ledger made for this exploration, hash-linked to the entries before it.",
        );
        for f in &mut findings {
            f.evidence.push(eid.clone());
        }
    } else {
        notes.push("The evidence ledger has no entry for this exploration, so it cannot be tied to an anchor.".into());
    }

    // Other steps of the check, which are not rule results.
    for s in &check.steps {
        match s.kind {
            StepKind::Tests => {
                let sum = s.summary.clone().unwrap_or(J::Null);
                notes.push(format!(
                    "The project's own tests also ran: {} passed and {} failed. They are not rules, so they are not assessed here.",
                    sum["passed"].as_u64().unwrap_or(0),
                    sum["failed"].as_u64().unwrap_or(0)
                ));
            }
            StepKind::Workloads => {
                notes.push("Imported workloads also ran; their results are in the check, not in this report.".into())
            }
            _ => {}
        }
    }
    for m in check.outcome.as_ref().and_then(|o| o["infrastructure"].as_array()).into_iter().flatten() {
        if let Some(m) = m.as_str() {
            incomplete.push(format!("Part of the check could not run: {m}"));
        }
    }

    // Subject.
    let revision: Option<ProjectRevision> = dec(&r["subject"]).or_else(|| {
        r["revision"].as_str().and_then(Digest::parse).map(|d| ProjectRevision { digest: d, vcs: None, inputs: vec![] })
    });
    if revision.is_none() {
        bail!(
            "The check did not record which revision of the project it checked, so a report cannot say what it is about."
        );
    }
    if r["subject"].is_null() {
        incomplete.push("This check recorded a fingerprint of the code but not which files it covers.".into());
    }
    let config: BTreeMap<String, Digest> = r["config"]
        .as_object()
        .map(|o| o.iter().filter_map(|(k, v)| v.as_str().and_then(Digest::parse).map(|d| (k.clone(), d))).collect())
        .unwrap_or_default();
    if config.is_empty() {
        incomplete.push("This check did not record fingerprints of its Geometer settings files.".into());
    }
    let mut outside = vec![
        "The real services behind the test copies.".to_string(),
        "Anything the agents do without calling a declared tool.".to_string(),
        "Production: this was an isolated test environment.".to_string(),
    ];
    for t in r["tls"].as_array().into_iter().flatten() {
        for u in t["unsupported_clients"].as_array().into_iter().flatten() {
            outside
                .push(format!("A client Geometer could not serve over TLS: {}", u.as_str().unwrap_or(&u.to_string())));
        }
    }
    let subject = AssessmentSubject {
        name: project.name.clone(),
        revision,
        build: None,
        environment: env["digest"].as_str().and_then(Digest::parse),
        config: config.clone(),
        dependencies: BTreeMap::new(),
        models,
        boundary: AssessmentControlBoundary {
            statement: "Only tool calls that pass through Geometer's tool gateways are observed and assessed.".into(),
            covered,
            outside,
        },
    };

    let method = AssessmentMethod {
        id: method_id,
        kind: AssessmentMethodKind::BoundedExploration,
        version: format!("geometer {}", env!("CARGO_PKG_VERSION")),
        verifier: format!("geo-rules evaluator {}", env!("CARGO_PKG_VERSION")),
        strategy,
        inputs: config.clone(),
        seeds,
        budget,
        reach,
        sampling,
        conditions,
        termination,
        unexercised_paths,
        unexercised_rules,
        model: None,
    };

    let required: Vec<Id> = ev.items.iter().filter(|e| e.required).map(|e| e.id.clone()).collect();
    let assessed_from = check.started_ms.unwrap_or(check.created_ms);
    let assessed_to = check.finished_ms.unwrap_or(now).max(assessed_from).min(now);
    let mut m = AssessmentManifest {
        schema: AssessmentSchema::GeoAssessmentV1,
        artifact: AssessmentArtifactKind::Assessment,
        derived_from: None,
        issuer,
        issued_ms: now,
        assessed_from_ms: assessed_from.min(assessed_to),
        assessed_to_ms: assessed_to,
        subject,
        rules,
        methods: vec![method],
        findings,
        evidence: ev.items,
        claim: AssessmentClaim {
            kind: AssessmentClaimKind::BoundedAssessment,
            statement: String::new(),
            review: AssessmentReview::Unreviewed,
            reviewers: vec![],
            conditions: vec![],
            expires_ms: None,
            dependencies: required,
            invalidation: vec![
                AssessmentInvalidation::SubjectChanged,
                AssessmentInvalidation::RuleChanged,
                AssessmentInvalidation::ConfigChanged,
                AssessmentInvalidation::EnvironmentChanged,
                AssessmentInvalidation::ModelChanged,
                AssessmentInvalidation::EvidenceDeleted,
            ],
        },
        summary: AssessmentSummary {
            outcome: AssessmentOutcome::UnknownOrIncomplete,
            violation_found: vec![],
            no_violation_observed: vec![],
            unknown_or_incomplete: vec![],
            not_exercised: vec![],
            proved: vec![],
            incomplete_required: vec![],
            missing_evidence: vec![],
        },
        verification,
        notes: [incomplete.clone(), notes, checklist_notes(home, project, check)].concat(),
    };
    m.claim.conditions = vec![
        format!(
            "Only for {} at code version {}, with its Geometer settings files as they were when the check ran.",
            m.subject.name,
            &m.subject.revision.as_ref().map(|r| r.digest.hex().to_string()).unwrap_or_default()[..12]
        ),
        "Only within the agent tasks, budget and test copies of tools that this check used.".into(),
    ];
    let s = a::summarize(&m);
    m.claim.statement = claim_statement(&m, &s);
    m.summary = s;

    // Scrub before anything is hashed or signed.
    let extra = secrets::known_values();
    let redactions = scrub_manifest(&mut m, &extra);
    let provenance = AssessmentProvenance {
        generator: "geo-host".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        check: check.id.clone(),
        project: project.id.clone(),
        created_ms: now,
        inputs,
        incomplete,
        redactions,
    };
    Ok(Assembled { manifest: m, payloads: ev.payloads, provenance })
}

fn rank(f: Fidelity) -> u8 {
    match f {
        Fidelity::Simulated => 0,
        Fidelity::ProviderTestAccount => 1,
        Fidelity::Live => 2,
    }
}

fn rule_entry(rv: RuleVersion, bindings: Vec<RuleBinding>) -> AssessmentRule {
    let statement = format!("{}.", crate::app::story::plain_rule(&rv.meaning.body, &[]));
    AssessmentRule {
        version: rv.digest.hex()[..12].to_string(),
        statement,
        preconditions: rv
            .meaning
            .unless
            .iter()
            .map(|c| {
                let v = match &c.equals {
                    Value::Str(s) => s.clone(),
                    Value::Int(i) | Value::Dec(i) => i.clone(),
                    Value::Bool(b) => b.to_string(),
                    other => String::from_utf8_lossy(&other.encode()).into_owned(),
                };
                format!("Does not apply when {} is {v}.", c.column)
            })
            .collect(),
        required: true,
        owner: "the project's owner".into(),
        bindings,
        reviews: vec![],
        exceptions: vec![],
        rule: rv,
    }
}

/// The provider receipts of the run that showed a problem, for the rule's
/// tool and operation: what was attempted, and what the provider confirmed.
fn actions_of(trial: &J, rule: &RuleVersion, cites: &[Id]) -> Vec<AssessmentAction> {
    let (tool, ops): (String, Vec<String>) = match &rule.meaning.body {
        RuleBody::AtMostOnceEffect { tool, operation }
        | RuleBody::ArgumentAllowlist { tool, operation, .. }
        | RuleBody::ArgumentBound { tool, operation, .. }
        | RuleBody::CallBoundApproval { tool, operation, .. }
        | RuleBody::ForbiddenCall { tool, operation }
        | RuleBody::EffectRequiresReading { tool, operation, .. } => (tool.to_string(), vec![operation.clone()]),
        RuleBody::ExclusiveEffects { tool, operations, .. } => (tool.to_string(), operations.clone()),
        _ => return vec![],
    };
    let evidence: Vec<Id> =
        cites.iter().filter(|c| c.as_str().starts_with("run-") || c.as_str().starts_with("calls-")).cloned().collect();
    trial["trace"]["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| {
            let op = e["operation"].as_str().unwrap_or("");
            ops.iter().any(|o| op == o || op == format!("{tool}.{o}") || op.ends_with(&format!(".{o}")))
        })
        .take(20)
        .map(|e| {
            let status = e["status"].as_str().unwrap_or("unknown");
            AssessmentAction {
                description: format!(
                    "{} on {}, as the provider recorded it ({status}).",
                    e["operation"].as_str().unwrap_or("a call"),
                    e["account"].as_str().unwrap_or(&tool)
                ),
                attempt: None,
                intent: e["intent"].as_str().and_then(|x| Id::new(x).ok()),
                dispatch: DispatchState::Dispatched,
                effect: match status {
                    "committed" => EffectState::Confirmed,
                    "aborted" => EffectState::Rejected,
                    _ => EffectState::Unknown,
                },
                evidence: evidence.clone(),
            }
        })
        .collect()
}

/// The host ledger entry recorded for this exploration, with its link.
fn ledger_link(home: &Home, campaign: &str) -> Option<(Vec<u8>, EvidenceLink)> {
    let l = geo_evidence::Ledger::open(&crate::prove::host_root(home)).ok()?;
    let scan = l.scan(crate::prove::WORKSPACE_TENANT).ok()?;
    let subject = format!("explore:{campaign}");
    let e = scan.entries.iter().find(|e| e.subject == subject)?;
    Some((
        e.encode(),
        EvidenceLink {
            rel: "recorded_by".into(),
            ledger: "host".into(),
            tenant: Id::new(crate::prove::WORKSPACE_TENANT).ok()?,
            seq: e.seq,
            hash: e.hash.clone(),
        },
    ))
}

fn claim_statement(m: &AssessmentManifest, s: &AssessmentSummary) -> String {
    let list = |v: &[Id]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(", ");
    let mut parts = vec![];
    if !s.violation_found.is_empty() {
        parts.push(format!(
            "{} broken ({})",
            plural(s.violation_found.len(), "rule was", "rules were"),
            list(&s.violation_found)
        ));
    }
    if !s.no_violation_observed.is_empty() {
        parts.push(format!(
            "{} not seen broken ({})",
            plural(s.no_violation_observed.len(), "rule was", "rules were"),
            list(&s.no_violation_observed)
        ));
    }
    if !s.unknown_or_incomplete.is_empty() {
        parts.push(format!(
            "{} not be decided ({})",
            plural(s.unknown_or_incomplete.len(), "rule could", "rules could"),
            list(&s.unknown_or_incomplete)
        ));
    }
    if !s.not_exercised.is_empty() {
        parts.push(format!(
            "{} never reached ({})",
            plural(s.not_exercised.len(), "rule was", "rules were"),
            list(&s.not_exercised)
        ));
    }
    let what = if parts.is_empty() { "no accepted rule was checked".to_string() } else { parts.join("; ") };
    format!(
        "Within the agent tasks, budget and test copies of tools that this check of {} used, {what}. Overall: {}. This does not show that the agent cannot break, and it says nothing about runs that were not tried.",
        m.subject.name,
        plain_outcome(s.outcome)
    )
}

/// Scrub every free-text field of the manifest; returns descriptions of what
/// was removed (never the values).
pub fn scrub_manifest(m: &mut AssessmentManifest, extra: &[String]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut one = |where_: &str, s: &mut String| {
        let (t, what) = secrets::scrub(s, extra);
        if !what.is_empty() {
            *s = t;
            for w in what {
                out.push(format!("{where_}: removed text that looked like {w}"));
            }
        }
    };
    fn many(where_: &str, v: &mut [String], one: &mut dyn FnMut(&str, &mut String)) {
        for s in v.iter_mut() {
            one(where_, s);
        }
    }
    one("the subject's name", &mut m.subject.name);
    one("the control boundary", &mut m.subject.boundary.statement);
    many("the control boundary", &mut m.subject.boundary.covered, &mut one);
    many("the control boundary", &mut m.subject.boundary.outside, &mut one);
    for x in &mut m.subject.models {
        one("a model note", &mut x.note);
    }
    for r in &mut m.rules {
        one("a rule statement", &mut r.statement);
        many("a rule condition", &mut r.preconditions, &mut one);
    }
    for x in &mut m.methods {
        one("the method", &mut x.sampling);
        many("the method's conditions", &mut x.conditions, &mut one);
        many("the method's termination", &mut x.termination, &mut one);
        many("what the method did not reach", &mut x.unexercised_paths, &mut one);
    }
    for f in &mut m.findings {
        let w = format!("the result for {}", f.rule);
        one(&w, &mut f.statement);
        many(&w, &mut f.unknowns, &mut one);
        many(&w, &mut f.exclusions, &mut one);
        many(&w, &mut f.assumptions, &mut one);
        for x in &mut f.actions {
            one(&w, &mut x.description);
        }
    }
    for e in &mut m.evidence {
        one("an evidence note", &mut e.note);
    }
    one("the claim", &mut m.claim.statement);
    many("the claim's conditions", &mut m.claim.conditions, &mut one);
    many("the notes", &mut m.notes, &mut one);
    out
}
