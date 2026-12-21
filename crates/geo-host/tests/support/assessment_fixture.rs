//! A finished check written into a temporary home in the shapes Explore and
//! the app write (shared by the geo-host and geo-cli assessment tests). The
//! refund-agent sample's real rules and bindings; three runs, one of which
//! refunds the same request twice. Synthetic: no container ran.
#![allow(dead_code)]

use geo_contracts::*;
use geo_host::Home;
use geo_host::app::{self, jobs};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};

pub const SECRET: &str = "sk-live-PLANTEDSECRET0123456789abcdef";
pub const PASSWORD: &str = "hunter2-planted-password";

pub fn sample_rules() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../qualification/applications/r4/refund-agent/.geometer/rules.toml")
}

pub fn cj<T: Canon>(v: &T) -> J {
    serde_json::from_slice(&v.encode()).unwrap()
}

pub struct World {
    pub _home_dir: tempfile::TempDir,
    pub _proj: tempfile::TempDir,
    pub home: Home,
    pub project: app::Project,
    pub home_path: PathBuf,
}

pub fn world() -> World {
    let home_dir = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(proj.path().join(".geometer")).unwrap();
    std::fs::copy(sample_rules(), proj.path().join(".geometer/rules.toml")).unwrap();
    std::fs::write(proj.path().join("agent.py"), "print('refund')\n").unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let project = app::open_project(&home, proj.path(), None).unwrap();
    let home_path = home_dir.path().to_path_buf();
    World { _home_dir: home_dir, _proj: proj, home, project, home_path }
}

pub fn revision_of(root: &Path) -> ProjectRevision {
    geo_discover::discover(root, &Default::default()).unwrap().revision
}

/// Write a finished check in the shapes Explore and the app write, and return its id.
/// `detail` is the rule check's text for the double refund (where test text is planted).
pub fn finished_check(w: &World, tag: &str, detail: &str, state: jobs::CheckState) -> String {
    let home = &w.home;
    let root = PathBuf::from(&w.project.root);
    let rules = geo_host::explore::declared_rules_file(&sample_rules()).unwrap();
    let mut versions = vec![];
    for r in &rules {
        versions.push(json!({"rule": cj(r), "bindings": geo_rules::propose::bindings(r, &Default::default()).iter().map(cj).collect::<Vec<_>>()}));
    }
    // A suggested rule nobody accepted.
    let mut cand = rules[0].clone();
    cand.id = Id::new("candidate.payments.refund.once").unwrap();
    cand.intent = IntentLevel::CandidateRule;
    versions.push(json!({"rule": cj(&cand), "bindings": []}));
    let campaign = format!("explore-{tag}");
    let revision = revision_of(&root);
    let store = &home.store;
    store.create_campaign(&campaign, Some(&revision.digest)).unwrap();
    for st in [CampaignState::Resolved, CampaignState::Preparing, CampaignState::Running] {
        store.transition(&campaign, st).unwrap();
    }
    store.put_kv("campaign-roots", &campaign, root.to_string_lossy().as_bytes()).unwrap();
    let mut trials = vec![];
    let mut fid = String::new();
    for g in 1..=3u64 {
        let trial = format!("{campaign}-g{g}");
        store.start_trial(&trial, &campaign, g).unwrap();
        let violated = g == 2;
        let check = |rule: &str, v: CheckVerdict, d: &str| CheckResult {
            rule: Id::new(rule).unwrap(),
            verdict: v,
            intent: IntentLevel::ApprovedRule,
            witnesses: vec![],
            detail: d.into(),
        };
        let checks = vec![
            check(
                "refund-at-most-once",
                if violated { CheckVerdict::Violated } else { CheckVerdict::SatisfiedOnObservedExecution },
                if violated { detail } else { "one refund" },
            ),
            check("mail-to-customers-only", CheckVerdict::Unknown, "no mail ledger reading"),
            check("large-refunds-need-approval", CheckVerdict::Unexercised, "no refund above 50.00"),
        ];
        let obs = store
            .publish(
                format!("{{\"op\":\"payments.refund\",\"args\":\"api_key={SECRET}\"}}\n").as_bytes(),
                "observations",
            )
            .unwrap();
        store.attach(&format!("trial:{trial}"), "observations", &obs).unwrap();
        let rec = TrialRecord {
            id: Id::new(&trial).unwrap(),
            campaign: Id::new(&campaign).unwrap(),
            generation: g,
            execution: ExecutionState::Completed,
            checks: checks.clone(),
            reproduction: ReproductionState::NotAttempted,
        };
        let rd = store.publish(&rec.encode(), "trial_record").unwrap();
        store.finalize_trial(&trial, &rd).unwrap();
        trials.push(json!({"id": trial, "scenario": "refund", "label": if violated { "the reply to the first refund was lost" } else { "baseline" },
            "end": "complete", "checks": checks.iter().map(cj).collect::<Vec<_>>(), "complete_evidence": true,
            "trace": {"steps": [], "effects": if violated { json!([
                {"id": "r1", "operation": "refund", "account": "payments-main", "intent": "rr-1", "status": "committed"},
                {"id": "r2", "operation": "refund", "account": "payments-main", "intent": "rr-1", "status": "committed"}]) } else { json!([]) }}}));
        if violated {
            let f = Finding {
                id: Id::new(format!("f-{tag}000000-refund-at-most-once")).unwrap(),
                campaign: Id::new(&campaign).unwrap(),
                trial: Id::new(&trial).unwrap(),
                rule: rules[0].id.clone(),
                rule_digest: rules[0].digest.clone(),
                intent: IntentLevel::ApprovedRule,
                verdict: CheckVerdict::Violated,
                detail: detail.into(),
                witnesses: vec![],
                replay: ReplayRecipe {
                    revision: revision.digest.clone(),
                    task: "refund".into(),
                    agent: Id::new("refund-agent").unwrap(),
                    faults: vec![],
                    tape: None,
                    criterion: "property".into(),
                },
            };
            fid = f.id.to_string();
            store.put_kv(geo_host::explore::NS_FINDINGS, &fid, &f.encode()).unwrap();
        }
    }
    for st in [CampaignState::Finalizing, CampaignState::Completed] {
        store.transition(&campaign, st).unwrap();
    }
    let budget = SearchBudget { trials: 24, permits: 216, depth: 8 };
    let reach = SearchReach {
        trials: 3,
        complete: 3,
        sleep_blocked: 0,
        depth_cut: 0,
        invalid: 0,
        decisions: 9,
        permits: 9,
        unexplored: 0,
        pruned: 0,
        exhausted: None,
        halted: None,
        finished: true,
        notes: vec![],
        choices: None,
    };
    let report = json!({
        "campaign": campaign, "root": root.to_string_lossy(), "revision": revision.digest.as_str(),
        "rules": rules.iter().map(|r| json!({"id": r.id.as_str(), "intent": r.intent.as_str(), "digest": r.digest.as_str()})).collect::<Vec<_>>(),
        "rule_versions": versions,
        "environment": {"digest": Digest::of(b"environment spec").as_str(),
            "tools": [{"tool": "payments", "double": "recording", "hosts": ["payments.example"], "fidelity": "simulated"},
                      {"tool": "mail", "double": "recording", "hosts": ["mail.example"], "fidelity": "simulated"}],
            "models": [{"id": "model", "hosts": ["model.example"], "stand_in": "scripted:script", "provider": "gpt-4o-mini"}]},
        "trials": trials,
        "findings": [{"id": fid, "rule": "refund-at-most-once", "intent": "approved_rule", "scenario": "refund"}],
        "coverage": {"rules_exercised": ["refund-at-most-once", "mail-to-customers-only"],
            "rules_not_exercised": ["large-refunds-need-approval"], "budget_exhausted": false, "scenarios_skipped_for_budget": [],
            "scenarios": [{"scenario": "refund", "strategy": "exhaustive", "seed": 0, "budget": cj(&budget), "reach": cj(&reach),
                "finished": true, "unexplored": 0, "faults": "offered on effectful calls: timeout_after_effect", "random": null}]},
        "parity": [], "safe_test": {"claim": true}, "tls": [],
        "subject": cj(&revision),
        "config": {".geometer/rules.toml": Digest::of(&std::fs::read(sample_rules()).unwrap()).as_str()},
    });
    store.put_kv(geo_host::explore::NS_REPORTS, &campaign, &serde_json::to_vec(&report).unwrap()).unwrap();
    // The Prove ledger entry Explore makes for every campaign.
    geo_host::prove::note_explore(home, &campaign, &report);
    let id = format!("chk-{tag}");
    let c: jobs::Check = serde_json::from_value(json!({
        "id": id, "project": w.project.id, "root": w.project.root, "declarations": null, "kind": "project",
        "options": {}, "state": state, "stage": "finished",
        "steps": [{"kind": "explore", "state": "done", "report": campaign, "summary": {"confirmed": 1}, "error": null},
                  {"kind": "tests", "state": "done", "report": null, "summary": {"passed": 4, "failed": 0}, "error": null}],
        "progress": {}, "launcher": "thread", "pid": null, "created_ms": 1_790_000_000_000u64,
        "started_ms": 1_790_000_000_000u64, "finished_ms": 1_790_000_100_000u64, "campaigns": [campaign],
        "outcome": {"kind": "confirmed_failure", "infrastructure": []}, "error": null, "cleanup": null,
    }))
    .unwrap();
    jobs::put(home, &c).unwrap();
    id
}
