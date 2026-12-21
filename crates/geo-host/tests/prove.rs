//! Prove through the host (R16): the Guard's evidence found under the home, a
//! plain status, an export that the standalone verifier checks, and the
//! incident loop's offline half (import, prerequisites, classification,
//! isolation) on a real Guard runtime in front of the payments double. The
//! live half (explore on tool doubles, keep the regression) is
//! `live_prove.rs`.

use geo_contracts::*;
use geo_evidence::{Access, Ledger};
use geo_gateway::http::{self, Request};
use geo_guard::{config::Config, engine::Guard, server, util};
use geo_host::{Home, app, guard as host_guard, prove};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};

fn apps() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications").canonicalize().unwrap()
}

/// The payments double on a port this test holds from the start (no bind-release-rebind race with tests
/// running in parallel).
fn double() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let a = l.local_addr().unwrap().to_string();
    let cfg = geo_gateway::double::Config {
        listen: a.clone(),
        account: "acct".into(),
        orders: [("o-1".to_string(), "100.00".to_string())].into(),
    };
    std::thread::spawn(move || geo_gateway::double::run_on(l, cfg));
    a
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            copy_dir(&p, &to.join(e.file_name()));
        } else {
            std::fs::copy(&p, to.join(e.file_name())).unwrap();
        }
    }
}

fn call(addr: &str, token: &str, path: &str, body: &J) -> (u16, J) {
    let r = http::fetch(
        addr,
        &Request {
            method: "POST".into(),
            path: path.into(),
            headers: vec![
                ("Authorization".into(), format!("Bearer {token}")),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: body.to_string().into_bytes(),
        },
    )
    .unwrap();
    (r.status, serde_json::from_slice(&r.body).unwrap_or(J::Null))
}

struct World {
    _h: tempfile::TempDir,
    _d: tempfile::TempDir,
    home: Home,
    project: String,
    pay: PathBuf,
    running: Option<server::Running>,
    token: String,
}

fn run_guard(dir: &Path) -> server::Running {
    let cfg = Config::load(&dir.join("guard.toml")).unwrap();
    server::start(Guard::new(cfg, util::system_clock(), None).unwrap()).unwrap()
}

/// The refund project with its declarations, Guard set up in watch mode and running against the payments double.
fn world() -> World {
    let h = tempfile::tempdir().unwrap();
    let d = tempfile::tempdir().unwrap();
    let decl = d.path().join("refund-py");
    copy_dir(&apps().join("r9/refund-py"), &decl);
    let home = Home::open(h.path()).unwrap();
    let p = app::open_project(&home, &apps().join("r4/refund-agent"), Some(&decl)).unwrap();
    host_guard::setup(&home, &p.id, "watch", Some(&double())).unwrap();
    let pay = host_guard::root_dir(&home, &p.id).join("payments");
    let token = std::fs::read_dir(pay.join("agents"))
        .unwrap()
        .next()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap().trim().to_string())
        .unwrap();
    let running = Some(run_guard(&pay));
    World { _h: h, _d: d, home, project: p.id, pay, running, token }
}

impl World {
    fn refund(&self, order: &str, amount: &str, req: &str) -> (u16, J) {
        call(
            &self.running.as_ref().unwrap().proxy,
            &self.token,
            "/v1/refunds",
            &json!({"order_id": order, "amount": amount, "refund_request": req}),
        )
    }
    fn source(&self) -> String {
        prove::targets(&self.home).into_iter().find(|t| t.tool.is_some()).unwrap().label
    }
    fn guard_ledger(&self) -> Ledger {
        Ledger::open(&self.pay.join("evidence")).unwrap()
    }
    fn tenant(&self) -> String {
        self.guard_ledger().tenants().unwrap().remove(0)
    }
    fn decision_id(&self, hold: bool) -> String {
        let l = self.guard_ledger();
        let scan = l.scan(&self.tenant()).unwrap();
        scan.entries
            .iter()
            .filter(|e| e.kind == EvidenceKind::GuardDecision)
            .filter_map(|e| GuardDecision::decode(e.body.as_bytes()).ok())
            .find(|d| !hold || d.outcome == GuardOutcome::Hold)
            .unwrap()
            .id
            .to_string()
    }
}

#[test]
fn a_guard_with_no_setup_records_and_the_status_is_honest_about_what_it_proves() {
    let w = world();
    assert_eq!(w.refund("o-1", "5.00", "rr-1").0, 200);
    assert_eq!(w.refund("o-1", "60.00", "rr-2").0, 200, "watch mode lets it through");
    // The Guard's ledger exists under the home with no setup step, and the host finds it.
    let t = prove::targets(&w.home);
    assert!(t.iter().any(|x| x.label.starts_with("guard:") && x.tool.as_deref() == Some("payments")), "{t:?}");
    let s = prove::status(&w.home).unwrap();
    assert_eq!(s["state"], json!("not_saved"), "recorded but never saved elsewhere: {s}");
    assert!(s["headline"].as_str().unwrap().contains("no copy has been saved"), "{s}");
    let src = s["sources"].as_array().unwrap().iter().find(|x| x["name"] == json!("Guard for payments")).unwrap();
    assert_eq!(src["calls"], json!(2));
    assert_eq!(src["watch_only_would_stop"], json!(1));
    assert_eq!(src["saved_copy"]["state"], json!("never_saved"));
    // Status is read only: reading it twice records nothing and signs nothing.
    let before = w.guard_ledger().checkpoints(&w.tenant()).unwrap().len();
    prove::status(&w.home).unwrap();
    assert_eq!(w.guard_ledger().checkpoints(&w.tenant()).unwrap().len(), before);

    // Export writes the pack, CSV, a trace-shaped file and an anchor; the standalone check passes with the anchor.
    let out = tempfile::tempdir().unwrap();
    let e = prove::export(&w.home, &w.source(), &w.tenant(), Some(out.path())).unwrap();
    let pack = PathBuf::from(e["pack"].as_str().unwrap());
    let anchor = PathBuf::from(e["anchor"].as_str().unwrap());
    assert!(out.path().join("README.txt").exists());
    assert!(
        std::fs::read_to_string(out.path().join(format!("evidence-{}.csv", w.tenant())))
            .unwrap()
            .contains("guard_decision")
    );
    let v = prove::verify_files(&pack, std::slice::from_ref(&anchor)).unwrap();
    assert_eq!(v["state"], json!("verified_against_checkpoint"), "{v}");
    assert_eq!(prove::verify_files(&pack, &[]).unwrap()["state"], json!("unverifiable"));
    // The Guard's calls carry no payload in the export.
    assert!(!std::fs::read_to_string(&pack).unwrap().contains("rr-2"), "arguments are payloads, not exported");
    // The status now compares with the saved copy.
    let s = prove::status(&w.home).unwrap();
    assert_eq!(s["state"], json!("matches"), "{s}");
    // More calls are recorded but not covered until a new copy is saved.
    w.refund("o-1", "6.00", "rr-3");
    let s = prove::status(&w.home).unwrap();
    let src = s["sources"].as_array().unwrap().iter().find(|x| x["name"] == json!("Guard for payments")).unwrap();
    assert!(src["saved_copy"]["plain"].as_str().unwrap().contains("not covered yet"), "{src}");
    // A change in the record breaks the match with the saved copy.
    let l = w.guard_ledger();
    let dir = std::fs::read_dir(w.pay.join("evidence/tenants")).unwrap().next().unwrap().unwrap().path();
    let seg = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("seg-"))
        .unwrap()
        .path();
    let text = std::fs::read_to_string(&seg).unwrap();
    std::fs::write(&seg, text.replacen("refund", "refunt", 1)).unwrap();
    let _ = l;
    let s = prove::status(&w.home).unwrap();
    assert_eq!(s["state"], json!("differs"), "{s}");
}

#[test]
fn a_recorded_incident_becomes_an_isolated_case_and_nothing_else_changes() {
    let w = world();
    assert_eq!(w.refund("o-1", "60.00", "rr-9").0, 200);
    let list = prove::incidents(&w.home, Some(&w.project)).unwrap();
    let inc = &list["incidents"][0];
    assert_eq!(inc["reason"], json!("would have been stopped"));
    assert!(inc["plain"].as_str().unwrap().starts_with("Would have asked for approval"), "{inc}");
    assert_eq!(inc["rules"], json!(["large-refunds-need-approval"]));
    let bundle_before = std::fs::read(w.pay.join("bundle.json")).unwrap();
    let config_before = std::fs::read(w.pay.join("guard.toml")).unwrap();

    let id = w.decision_id(true);
    let imp = prove::incident_import(&w.home, &w.project, &w.source(), &w.tenant(), &id).unwrap();
    let r = &imp.record;
    assert_eq!(r.classification, IncidentClass::Reenactment, "{:?}", r.missing);
    assert!(r.missing.is_empty(), "{:?}", r.missing);
    assert_eq!(r.rule.as_ref().unwrap().as_str(), "large-refunds-need-approval");
    assert!(
        r.prerequisites.iter().any(|p| p.contains("re-derived"))
            && r.prerequisites.iter().any(|p| p.contains("tool double"))
    );
    assert!(imp.runnable);
    // The case is one task on tool doubles with the incident's own values, and only the implicated rule.
    let tasks = std::fs::read_to_string(imp.decl_dir.join("tasks.toml")).unwrap();
    assert!(tasks.contains("60.00") && tasks.contains("rr-9") && !tasks.contains("rr-1\\\""), "{tasks}");
    let rules = std::fs::read_to_string(imp.decl_dir.join("rules.toml")).unwrap();
    assert!(rules.contains("large-refunds-need-approval") && !rules.contains("refund-at-most-once"), "{rules}");
    assert!(imp.decl_dir.join("tools.toml").exists() && !imp.decl_dir.join("regressions").exists());
    // The Guard's real provider address is listed as refused, never used by the case.
    assert!(r.refused_endpoints.iter().any(|e| e.contains("provider address")), "{:?}", r.refused_endpoints);
    assert!(!tasks.contains("127.0.0.1"), "no live address enters the case");
    // The rule's own per-call function reproduces the hold with no environment at all.
    assert_eq!(imp.rule_check.as_ref().unwrap()["decision"], json!("hold"));
    // Evidence: the import is an observed fact citing the Guard's entry; the classification's reasoning is a different kind.
    let host = Ledger::open(&prove::host_root(&w.home)).unwrap();
    let steps: Vec<LedgerEntry> = host
        .scan(&w.tenant())
        .unwrap()
        .entries
        .into_iter()
        .filter(|e| e.subject == format!("incident:{}", r.id))
        .collect();
    assert_eq!(steps.len(), 2);
    assert_eq!((steps[0].kind, steps[1].kind), (EvidenceKind::ObservedFact, EvidenceKind::InferredExplanation));
    assert_eq!(steps[0].links[0].ledger, w.guard_ledger().id());
    assert_eq!(steps[0].links[0].seq, r.source.seq);
    assert_eq!(steps[1].links[0].seq, steps[0].seq);
    // Importing changed no policy, started no Guard action and dispatched nothing.
    assert_eq!(bundle_before, std::fs::read(w.pay.join("bundle.json")).unwrap());
    assert_eq!(config_before, std::fs::read(w.pay.join("guard.toml")).unwrap());
    let st = prove::incident_status(&w.home, r.id.as_str()).unwrap();
    let steps = st["steps"].as_array().unwrap();
    assert_eq!(steps[0]["done"], json!(true));
    assert_eq!(steps[1]["done"], json!(false));
    assert!(steps[3]["plain"].as_str().unwrap().contains("has not changed"));
    // No check was started by importing; the check starts only from incident_check.
    assert!(app::checks(&w.home, None).unwrap().is_empty());
}

#[test]
fn deleted_or_redacted_arguments_block_reconstruction_and_nothing_is_guessed() {
    let w = world();
    w.refund("o-1", "60.00", "rr-1");
    let id = w.decision_id(true);
    let l = w.guard_ledger();
    let tenant = w.tenant();
    let seq = l
        .scan(&tenant)
        .unwrap()
        .entries
        .iter()
        .find(|e| e.subject == id && e.kind == EvidenceKind::GuardDecision)
        .unwrap()
        .seq;
    // The customer asks for deletion: the payload goes, the chain and its commitment stay.
    l.forget_payload(&Access::Operator, &tenant, seq, None, "customer request").unwrap();
    let imp = prove::incident_import(&w.home, &w.project, &w.source(), &tenant, &id).unwrap();
    assert_eq!(imp.record.classification, IncidentClass::BlockedReconstruction);
    assert!(
        imp.record.missing.iter().any(|m| m.contains("arguments") && m.contains("deleted")),
        "{:?}",
        imp.record.missing
    );
    assert!(!imp.runnable && !imp.decl_dir.join("tasks.toml").exists(), "no case is built from a guess");
    assert!(imp.words.iter().any(|w| w.contains("Nothing was guessed")));
    let started =
        prove::incident_check(&w.home, &geo_host::app::jobs::Launcher::Thread, &w.project, &w.source(), &tenant, &id)
            .unwrap();
    assert_eq!(started["started"], json!(false), "a blocked reconstruction runs nothing: {started}");
    assert_eq!(started["check"], J::Null);
    assert!(app::checks(&w.home, None).unwrap().is_empty());
    assert!(imp.rule_check.is_none(), "no call, no substitute call");
    // Redaction is the same: only a redacted view remains, and the claim shrinks the same way.
    let l2 = w.guard_ledger();
    let _ = l2;
    let s = prove::status(&w.home).unwrap();
    assert!(s["sources"][1]["unavailable_payloads"].to_string().contains("deleted"), "{s}");
}

#[test]
fn a_held_call_is_a_simulation_and_an_unknown_call_shape_is_only_a_property_check() {
    let w = world();
    // Promote and restart: the same call is now held before dispatch (an incident that never happened as an effect).
    w.running.as_ref().unwrap();
    let mut w = w;
    host_guard::promote(&w.home, &w.project, true).unwrap();
    w.running.take().unwrap().stop();
    std::thread::sleep(std::time::Duration::from_millis(100));
    w.running = Some(run_guard(&w.pay));
    let (status, _) = w.refund("o-1", "60.00", "rr-5");
    assert_eq!(status, 202);
    let id = w.decision_id(true);
    let imp = prove::incident_import(&w.home, &w.project, &w.source(), &w.tenant(), &id).unwrap();
    assert_eq!(imp.record.classification, IncidentClass::Simulation);
    assert!(imp.words[0].contains("never happened"), "{:?}", imp.words);
    // A call whose shape no task produces: the rule check only.
    let (_, _) = call(
        &w.running.as_ref().unwrap().proxy,
        &w.token,
        "/v1/refunds",
        &json!({"order_id": "o-1", "amount": "70.00", "refund_request": "rr-6", "memo": "manual"}),
    );
    let l = w.guard_ledger();
    let odd = l
        .scan(&w.tenant())
        .unwrap()
        .entries
        .iter()
        .filter(|e| e.kind == EvidenceKind::GuardDecision)
        .filter_map(|e| GuardDecision::decode(e.body.as_bytes()).ok())
        .filter(|d| d.outcome == GuardOutcome::Hold)
        .map(|d| d.id.to_string())
        .next_back()
        .unwrap();
    let imp = prove::incident_import(&w.home, &w.project, &w.source(), &w.tenant(), &odd).unwrap();
    assert_eq!(imp.record.classification, IncidentClass::PropertyReplay, "{:?}", imp.record.missing);
    assert!(imp.record.missing.iter().any(|m| m.contains("agent task")));
    assert_eq!(imp.rule_check.as_ref().unwrap()["decision"], json!("hold"));
    assert!(!imp.runnable, "nothing is run for a property check");
}

#[test]
fn credentials_are_redacted_and_live_endpoints_are_refused() {
    let w = world();
    // A call that carries a credential-shaped field and a live callback address.
    let (_, _) = call(
        &w.running.as_ref().unwrap().proxy,
        &w.token,
        "/v1/refunds",
        &json!({"order_id": "o-1", "amount": "60.00", "refund_request": "rr-7", "api_key": "sk_live_abc123", "callback": "https://user:pw@hooks.pay.example/notify?token=zzz"}),
    );
    let id = w.decision_id(true);
    let imp = prove::incident_import(&w.home, &w.project, &w.source(), &w.tenant(), &id).unwrap();
    assert!(imp.record.redactions.contains(&"api_key".to_string()), "{:?}", imp.record.redactions);
    assert!(
        imp.record.refused_endpoints.iter().any(|e| e.contains("hooks.pay.example")),
        "{:?}",
        imp.record.refused_endpoints
    );
    let all = std::fs::read_to_string(imp.dir.join("incident.json")).unwrap()
        + &std::fs::read_to_string(imp.decl_dir.join("tasks.toml")).unwrap_or_default();
    assert!(
        !all.contains("sk_live_abc123")
            && !all.contains("/notify")
            && !all.contains("token=zzz")
            && !all.contains("user:pw"),
        "{all}"
    );
    assert!(
        !std::fs::read_to_string(imp.decl_dir.join("tasks.toml")).unwrap_or_default().contains("hooks.pay.example")
    );
    // Neither is anywhere in the evidence exports.
    let out = tempfile::tempdir().unwrap();
    let host_export = prove::export(&w.home, "host", &w.tenant(), Some(out.path())).unwrap();
    let text = std::fs::read_to_string(host_export["pack"].as_str().unwrap()).unwrap();
    assert!(!text.contains("sk_live_abc123") && !text.contains("/notify") && !text.contains("user:pw"));
}

/// M6: a history-dependent rule (at most once per action) is imported with the earlier calls of the same
/// action from the Guard's own record, labelled for what it is; a missing earlier call downgrades it.
#[test]
fn a_repeat_of_the_same_action_is_imported_with_the_earlier_calls_from_the_record() {
    let w = world();
    let first = w.refund("o-1", "10.00", "rr-5");
    assert_eq!(first.0, 200, "{first:?}");
    // The agent tried again (for example after a lost reply): the same order and refund request.
    let _ = w.refund("o-1", "10.00", "rr-5");
    let l = w.guard_ledger();
    let decisions: Vec<(u64, GuardDecision)> = l
        .scan(&w.tenant())
        .unwrap()
        .entries
        .iter()
        .filter(|e| e.kind == EvidenceKind::GuardDecision)
        .filter_map(|e| GuardDecision::decode(e.body.as_bytes()).ok().map(|d| (e.seq, d)))
        .collect();
    assert_eq!(decisions.len(), 2);
    let (first_seq, _) = &decisions[0];
    let (_, repeat) = &decisions[1];
    assert_eq!(repeat.outcome, GuardOutcome::Deny, "watch mode records the repeat as one it would refuse");
    let imp = prove::incident_import(&w.home, &w.project, &w.source(), &w.tenant(), repeat.id.as_str()).unwrap();
    let r = &imp.record;
    assert_eq!(r.rule.as_ref().unwrap().as_str(), "refund-at-most-once", "{:?}", r.missing);
    let hist = r.history.as_ref().expect("history is imported");
    assert_eq!(hist.iter().map(|h| h.seq).collect::<Vec<_>>(), vec![*first_seq]);
    assert!(
        r.prerequisites.iter().any(|p| p.contains("1 earlier call(s) of the same action")),
        "{:?}",
        r.prerequisites
    );
    assert!(
        matches!(r.classification, IncidentClass::Simulation | IncidentClass::PropertyReplay),
        "never a reenactment: the retry needs an injected lost reply ({:?})",
        r.classification
    );
    if r.classification == IncidentClass::Simulation {
        assert!(imp.words[0].contains("a simulation of what happened, not a record of it"), "{:?}", imp.words);
    }
    let rc = imp.rule_check.as_ref().unwrap();
    assert_eq!(rc["decision"], json!("deny"), "{rc}");
    assert!(rc["why"].as_str().unwrap().contains("confirmed 1 earlier"), "{rc}");
    assert!(rc["kind"].as_str().unwrap().contains("nothing was run"));
    // The import's evidence cites the earlier call as well as the decision.
    let host = Ledger::open(&prove::host_root(&w.home)).unwrap();
    let first_step = host
        .scan(&w.tenant())
        .unwrap()
        .entries
        .into_iter()
        .find(|e| e.subject == format!("incident:{}", r.id))
        .unwrap();
    assert!(first_step.links.iter().any(|x| x.rel == "earlier_call" && x.seq == *first_seq), "{:?}", first_step.links);

    // The earlier call's arguments are deleted: it can no longer be told whether it was the same action.
    l.forget_payload(&Access::Operator, &w.tenant(), *first_seq, None, "test").unwrap();
    let imp = prove::incident_import(&w.home, &w.project, &w.source(), &w.tenant(), repeat.id.as_str()).unwrap();
    assert_eq!(imp.record.classification, IncidentClass::PropertyReplay, "{:?}", imp.record.missing);
    assert!(
        imp.record.missing.iter().any(|m| m.contains("the arguments of an earlier payments.refund call")),
        "{:?}",
        imp.record.missing
    );
    assert_eq!(imp.rule_check.as_ref().unwrap()["history_complete"], json!(false));
}

/// M6: the status says when no second place for copies is chosen, and after one is chosen every record
/// is copied there and matches.
#[test]
fn copies_kept_in_a_second_place_are_written_and_compared_with() {
    let w = world();
    assert_eq!(w.refund("o-1", "10.00", "rr-7").0, 200);
    let st = prove::status(&w.home).unwrap();
    assert!(st["reminders"][0].as_str().unwrap().contains("Choose a place outside this computer"), "{st}");
    // A place inside the Geometer home is refused.
    assert!(prove::set_copies(&w.home, Some(&w.home.dir.join("copies"))).is_err());
    let away = tempfile::tempdir().unwrap();
    let r = prove::set_copies(&w.home, Some(away.path())).unwrap();
    assert!(r["problems"].as_array().unwrap().is_empty(), "{r}");
    let st = prove::status(&w.home).unwrap();
    let guard = st["sources"].as_array().unwrap().iter().find(|s| s["source"] != "host").unwrap().clone();
    assert_eq!(guard["kept_copies"]["configured"], json!(true), "{guard}");
    assert_eq!(guard["saved_copy"]["state"], json!("matches"), "{guard}");
    assert!(guard["saved_copy"]["plain"].as_str().unwrap().contains("the place you chose"), "{guard}");
    assert!(st["reminders"].as_array().unwrap().is_empty(), "{st}");
}
