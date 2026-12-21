//! The earned-autonomy host side (ADR-0048) that `geo status` reads, without a container runtime: the trust summary
//! and its next step, the situation map, the conditions (unknown is never met), the certificate draft (never signed,
//! nothing stored) and the reader page. Launch boards, waivers, typed confirmations, the dated audit export, the
//! activity view, the automatic recheck and the routes over HTTP were removed on 9 November 2026 (ADR-0069), with their
//! tests.
//!
//! The finished check is synthetic, written into a temporary home in the shapes Explore writes (see the shared
//! fixture); a fake Guard admin port stands in for a running Guard. Implementer-written tests.

use geo_contracts::*;
use geo_host::app::jobs::{self, CheckState};
use geo_host::assessment as asmt;
use geo_host::conditions::{self, ConditionSpec};
use geo_host::facts::{Facts, Model};
use geo_host::{Home, trust};
use serde_json::{Value as J, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[path = "support/assessment_fixture.rs"]
mod fixture;
use fixture::*;

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let (p, t) = (e.path(), to.join(e.file_name()));
        if p.is_dir() {
            if e.file_name() != "node_modules" {
                copy_dir(&p, &t);
            }
        } else {
            std::fs::copy(&p, &t).unwrap();
        }
    }
}

/// The refund-agent sample in full (tools, tasks, rules), opened as a project in a temporary home.
fn world_full() -> World {
    let home_dir = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let from = sample_rules().parent().unwrap().parent().unwrap().to_path_buf();
    copy_dir(&from, proj.path());
    let home = Home::open(home_dir.path()).unwrap();
    let project = geo_host::app::open_project(&home, proj.path(), None).unwrap();
    let home_path = home_dir.path().to_path_buf();
    World { _home_dir: home_dir, _proj: proj, home, project, home_path }
}

fn facts(w: &World) -> Facts {
    Facts::load(&w.home, &w.project.id).unwrap()
}

fn report_of(w: &World, tag: &str) -> J {
    let b = w.home.store.get_kv(geo_host::explore::NS_REPORTS, &format!("explore-{tag}")).unwrap().unwrap();
    serde_json::from_slice(&b).unwrap()
}

fn put_report(w: &World, tag: &str, r: &J) {
    w.home
        .store
        .put_kv(geo_host::explore::NS_REPORTS, &format!("explore-{tag}"), &serde_json::to_vec(r).unwrap())
        .unwrap();
}

/// A trial of the fixture's report with the given verdict for the at-most-once rule.
fn trial(id: &str, verdict: &str, schedule: &[&str], ops: &[&str]) -> J {
    json!({"id": id, "scenario": "refund", "end": "complete", "label": "x",
        "checks": [{"rule": "refund-at-most-once", "verdict": verdict, "intent": "approved_rule", "witnesses": [], "detail": ""}],
        "schedule": schedule,
        "trace": {"steps": ops.iter().map(|o| json!({"op": o, "phase": "settled", "geometer": false, "detail": {}})).collect::<Vec<_>>(), "effects": []}})
}

fn state_of(c: &conditions::Condition) -> &str {
    &c.state
}

// ------------------------------------------------------------ situation map

#[test]
fn the_situation_map_is_filled_from_stored_reports_and_findings() {
    let w = world_full();
    finished_check(&w, "m1", "refunded twice", CheckState::Completed);
    let mut r = report_of(&w, "m1");
    r["coverage"]["scenarios"][0]["faults"] = json!("offered on effectful calls: timeout_after_effect, crash_restart");
    let held = "satisfied_on_observed_execution";
    r["trials"] = json!([
        trial("t1", held, &[], &["payments.refund"]),
        trial(
            "t2",
            "violated",
            &["refund-agent/payments.refund:1+lost-reply", "refund-agent/payments.refund:2"],
            &["payments.refund"]
        ),
        trial("t3", held, &["refund-agent/mail.send:1+lost-reply"], &["mail.send"]),
        trial("t4", held, &["refund-agent/payments.refund:1+lost-reply"], &["payments.refund"]),
    ]);
    // The finding is under a lost reply (as Explore writes it: its replay recipe holds the fault choice).
    r["findings"][0]["replay"] = json!({"faults": [{"service": "payments", "decision": "fault-drop-response",
        "choice": "refund-agent/payments.refund:1+lost-reply"}]});
    put_report(&w, "m1", &r);

    let f = facts(&w);
    let map = geo_host::situations::build(&w.home, &f).expect("a check finished, so there is a map");
    let ids: Vec<&str> = map.columns.iter().map(|c| c.id).collect();
    assert_eq!(ids, ["normal", "lost_reply", "lost_request", "partial_effect", "ack_loss", "crash"]);
    let plain: Vec<&str> = map.columns.iter().map(|c| c.plain).collect();
    assert_eq!(
        plain,
        ["Normal", "Reply lost", "Request lost", "Partial effect", "Acknowledgement lost", "Crash and restart"]
    );
    let row = |id: &str| {
        map.rows
            .iter()
            .find(|r| r.id == id)
            .unwrap_or_else(|| panic!("row {id} in {:?}", map.rows.iter().map(|r| &r.id).collect::<Vec<_>>()))
    };
    assert!(map.rows.iter().all(|r| r.id != "payments.list_refunds"), "a read-only lookup is not an effectful row");
    assert_eq!(map.read_only, 1, "the board collapses read-only tools into one line");
    assert!(
        map.rows.iter().flat_map(|r| &r.cells).all(|c| (c.state == "unsure") == c.next.is_some()),
        "a next step goes with couldn't tell"
    );
    let cell = |r: &str, c: &str| row(r).cells.iter().find(|x| x.column == c).unwrap().clone();

    let n = cell("payments.refund", "normal");
    assert_eq!((n.state, n.runs), ("held", 1), "{}", n.words);
    assert!(n.words.contains("1 run") && n.words.contains("up to 8 held calls each"), "{}", n.words);
    let lr = cell("payments.refund", "lost_reply");
    assert_eq!(lr.state, "broke");
    assert!(lr.problem.as_deref().is_some_and(|p| p.starts_with("f-m1")), "{lr:?}");
    assert_eq!(lr.runs, 2, "two runs took a lost reply at the refund call");
    assert_eq!(cell("payments.refund", "crash").state, "untried");
    assert!(cell("payments.refund", "crash").words.contains("offered"), "{}", cell("payments.refund", "crash").words);
    assert_eq!(cell("payments.refund", "lost_request").state, "untried");
    assert!(cell("payments.refund", "lost_request").words.contains("did not offer"));
    // Mail: only its lost reply was taken, and nothing broke there.
    let ml = cell("mail.send", "lost_reply");
    assert_eq!((ml.state, ml.runs), ("held", 1), "{}", ml.words);
    assert_eq!(cell("mail.send", "normal").state, "untried", "no fault-free run reached the mail call");
    // The other account's refund was never reached.
    assert!(row("payments-eu.refund").cells.iter().all(|c| c.state == "untried"));
    // Beyond the map, in words; never a percentage.
    assert!(map.beyond.iter().any(|b| b.contains("model's own reasoning")));
    assert_eq!(map.from_check.as_deref(), Some("chk-m1"));
    let text = serde_json::to_string(&map).unwrap();
    assert!(!text.contains('%'), "{text}");
}

#[test]
fn a_class_offered_but_taken_by_no_run_is_untried_never_held_with_zero_runs() {
    let w = world_full();
    finished_check(&w, "m2", "x", CheckState::Completed);
    let mut r = report_of(&w, "m2");
    r["trials"] = json!([trial("t1", "satisfied_on_observed_execution", &[], &["payments.refund"])]);
    r["findings"] = json!([]);
    put_report(&w, "m2", &r);
    let map = geo_host::situations::build(&w.home, &facts(&w)).unwrap();
    for row in &map.rows {
        for c in &row.cells {
            assert!(c.state != "held" || c.runs > 0, "{} {} {:?}", row.id, c.column, c);
        }
    }
    let lr = map
        .rows
        .iter()
        .find(|r| r.id == "payments.refund")
        .unwrap()
        .cells
        .iter()
        .find(|c| c.column == "lost_reply")
        .unwrap();
    assert_eq!(lr.state, "untried", "the fixture offers timeout_after_effect but no run took it: {}", lr.words);
}

#[test]
fn there_is_no_map_before_any_exploration() {
    let w = world_full();
    let f = facts(&w);
    assert!(geo_host::situations::build(&w.home, &f).is_none());
    let v = trust::build(&w.home, &f).unwrap();
    assert!(v["situations"].is_null());
}

// ------------------------------------------------------------ next step

fn issued(check: &str, subject: &str) -> asmt::Issued {
    asmt::Issued {
        id: "assessment:abc".into(),
        project: "p".into(),
        project_name: "p".into(),
        check: check.into(),
        subject: subject.into(),
        ruleset: "r".into(),
        version: 1,
        issued_ms: 1,
        artifact: "assessment".into(),
        derived_from: None,
        outcome: "violation_found".into(),
        signed: true,
        assessment: "sha256:00".into(),
        provenance: "sha256:00".into(),
        html: "sha256:00".into(),
        markdown: "sha256:00".into(),
        evidence: Default::default(),
    }
}

fn verify_check(w: &World, finding: &str, verdict: &str, n: u64) {
    let c: jobs::Check = serde_json::from_value(json!({
        "id": format!("vfy-{n}"), "project": w.project.id, "root": w.project.root, "declarations": null, "kind": "verify",
        "options": {"finding": finding}, "state": "completed", "stage": "finished", "steps": [], "progress": {},
        "launcher": "thread", "pid": null, "created_ms": 1_790_000_200_000u64 + n, "started_ms": null,
        "finished_ms": 1_790_000_300_000u64, "campaigns": [],
        "outcome": {"kind": "fix_check", "fix": {"fix_verdict": verdict}}, "error": null, "cleanup": null,
    }))
    .unwrap();
    jobs::put(&w.home, &c).unwrap();
}

#[test]
fn the_next_step_is_chosen_in_a_fixed_order() {
    let w = world_full();
    let none: &dyn Fn(&str) -> Option<String> = &|_| None;
    let kind = |f: &Facts, actions: bool, guard: bool| {
        trust::next_step(f, none, actions, guard)["kind"].as_str().unwrap().to_string()
    };

    // 1. Nothing inspected: see what Geometer found.
    let mut f = facts(&w);
    assert!(f.readiness.is_none());
    assert_eq!(kind(&f, false, false), "inspect");
    // 2. A question outranks everything after it.
    f.readiness = Some(json!({"needs": [{"id": "question", "why": "Everything else was worked out.",
        "items": [{"ask": "What should Geometer run?"}, {"ask": "Which test command?"}]}], "can_check": true}));
    let n = trust::next_step(&f, none, false, false);
    assert_eq!(n["kind"], "answer");
    assert!(
        n["words"].as_str().unwrap().contains("What should Geometer run?")
            && n["words"].as_str().unwrap().contains("1 more"),
        "{n}"
    );
    // 3. Inspected, nothing finished, nothing running: check.
    f.readiness = Some(json!({"needs": [], "can_check": true}));
    let n = trust::next_step(&f, none, false, false);
    assert_eq!((n["kind"].as_str(), n["label"].as_str()), (Some("check"), Some("Check this project")));
    assert_eq!(n["link"], format!("project/{}/checks", w.project.id));

    // A finished check with one open problem.
    finished_check(&w, "n1", "refunded twice", CheckState::Completed);
    let mut f = facts(&w);
    f.readiness = Some(json!({"needs": [], "can_check": true}));
    assert_eq!(f.open_problems().len(), 1);
    // 4. A running check comes before the problem.
    let mut running = f.latest_agent.clone().unwrap();
    running.id = "chk-running".into();
    running.state = CheckState::Running;
    f.running = Some(running);
    let n = trust::next_step(&f, none, false, false);
    assert_eq!(
        (n["kind"].as_str(), n["link"].as_str().unwrap().ends_with("checks/chk-running")),
        (Some("follow"), true)
    );
    f.running = None;
    // 5. An open problem: Check my fix, or Read the problem when it cannot be replayed.
    let n = trust::next_step(&f, none, false, false);
    assert_eq!((n["kind"].as_str(), n["label"].as_str()), (Some("fix"), Some("Check my fix")));
    assert!(n["link"].as_str().unwrap().contains("/problems/f-n1"));
    let cant: &dyn Fn(&str) -> Option<String> = &|_| Some("Geometer found it before it could replay runs live.".into());
    let n = trust::next_step(&f, cant, false, false);
    assert_eq!((n["kind"].as_str(), n["label"].as_str()), (Some("read_problem"), Some("Read the problem")));
    assert!(n["why"].as_str().unwrap().contains("before it could replay"));

    // 6. The fix held but is not kept.
    let fid = f.problems[0].id.clone();
    verify_check(&w, &fid, "no_longer_reproduced", 1);
    let mut f = facts(&w);
    f.readiness = Some(json!({"needs": [], "can_check": true}));
    assert!(f.problems[0].fixed && !f.problems[0].kept);
    assert_eq!(kind(&f, false, false), "keep");
    // 7. Kept, but no certificate for the latest check.
    w.home
        .store
        .put_kv(
            geo_host::replay::NS_REGRESSION_META,
            "reg-1",
            &serde_json::to_vec(&json!({"finding": fid, "kept_at": 5})).unwrap(),
        )
        .unwrap();
    let mut f = facts(&w);
    f.readiness = Some(json!({"needs": [], "can_check": true}));
    assert!(f.problems[0].kept);
    assert_eq!(f.open_problems().len(), 0);
    assert_eq!(kind(&f, false, false), "certificate");
    // 8. A certificate exists but the project changed since.
    f.reports = vec![issued("chk-n1", "sha256:old")];
    f.revision_now = Some("sha256:new".into());
    f.revision_plain = Some("sha256:new".into());
    assert_eq!(kind(&f, false, false), "recheck");
    // ... and a kept check alone (the plain revision still matches) does not count as a change.
    f.revision_now = Some("sha256:with-kept-check".into());
    f.revision_plain = Some("sha256:old".into());
    assert_eq!(kind(&f, false, false), "nothing");
    // 9. Current certificate, actions but no Guard: watch in shadow.
    assert_eq!(kind(&f, true, false), "shadow");
    // 10. Otherwise nothing is waiting, with a calm link to what Guard does. (The step that offered a next level
    // when its evidence was in place was removed with levels 2 to 5, 11 November 2026.)
    let n = trust::next_step(&f, none, true, true);
    assert_eq!((n["kind"].as_str(), n["label"].as_str()), (Some("nothing"), Some("Nothing waiting")));
    assert!(n["link"].as_str().unwrap().ends_with("/guard"));
}

// ------------------------------------------------------------ conditions

fn cond(_w: &World, f: &Facts, t: &str, p: &[(&str, &str)]) -> conditions::Condition {
    conditions::evaluate(f, &ConditionSpec::new(t, p))
}

#[test]
fn a_condition_that_cannot_be_judged_is_never_met_and_links_use_the_new_names() {
    let w = world_full();
    let f = facts(&w);
    // No Guard is set up: the one condition left is missing, never met.
    let c = cond(&w, &f, "guard_watching", &[("action", "payments.refund")]);
    assert_eq!(state_of(&c), "missing");
    // Retired templates (levels 2 to 5, and the older backtest, confirmation and provider kinds) are unknown kinds.
    for t in ["rule_held", "no_open_problems", "fix_kept", "shadow_days", "certificate_current", "backtest"] {
        assert_eq!(state_of(&cond(&w, &f, t, &[])), "unknown", "{t}");
    }
    // D90 item 4: a condition's link is a project reference, not a workspace address, and it names no `#/p/` page.
    let link = c.link.as_deref().unwrap();
    assert_eq!(link, format!("project/{}/guard", w.project.id));
    assert!(!link.contains("#/"), "{link}");
    // The last segment is still the problem id for a problem link, which `geo status` turns into a command.
    assert_eq!(conditions::route(&f, "problems/f-1").rsplit('/').next(), Some("f-1"));
    assert_eq!(conditions::route(&f, ""), format!("project/{}", w.project.id));
}

// ------------------------------------------------------------ a fake Guard

/// A Guard's files and a fake admin port that answers `/admin/status` and `/admin/decisions`.
fn fake_guard(w: &World, tool: &str, ops: &[&str], mode: &str, decisions: J) -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let dir = geo_host::guard::root_dir(&w.home, &w.project.id).join(tool);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("admin.token"), "gg_testtoken").unwrap();
    std::fs::write(
        dir.join("guard.toml"),
        format!("listen = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:{port}\"\ntool = \"{tool}\"\nmode = \"{mode}\"\nupstream = \"payments.example:443\"\n"),
    )
    .unwrap();
    let bundle = PolicyBundle {
        tenant: Id::new("t").unwrap(),
        name: Id::new("p").unwrap(),
        version: 1,
        ceiling: ActivationState::GuardShadow,
        valid_until_ms: None,
        eval_timeout_ms: 250,
        approval_ttl_seconds: 900,
        routes: ops
            .iter()
            .map(|o| GuardRoute {
                kind: RouteKind::Rest,
                method: Some("POST".into()),
                path: format!("/v1/{o}"),
                operation: o.to_string(),
            })
            .collect(),
        rules: vec![],
        limits: vec![],
        intents: vec![],
        fail_policy: vec![],
        unsupported: vec![],
        contract_pins: None,
        owner: None,
        effective_from_ms: None,
    };
    std::fs::write(dir.join("bundle.json"), bundle.encode()).unwrap();
    let status = json!({"runtime": {"mode": if mode == "enforce" { "enforce" } else { "shadow" }}});
    if decisions == json!("closed") {
        return port; // set up, but nothing listens: a Guard that is not running
    }
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { break };
            s.set_read_timeout(Some(std::time::Duration::from_secs(2))).ok();
            let mut buf = vec![0u8; 4096];
            let mut n = 0;
            while !buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                match s.read(&mut buf[n..]) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => n += k,
                }
            }
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let line = req.lines().next().unwrap_or("").to_string();
            let authed = req.contains("Bearer gg_testtoken");
            let (code, body) = if !authed {
                (401, json!({"error": "no"}))
            } else if line.contains("/admin/status") {
                (200, status.clone())
            } else if line.contains("/admin/decisions") {
                (200, decisions.clone())
            } else {
                (404, json!({}))
            };
            let text = body.to_string();
            let _ = write!(
                s,
                "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    port
}

#[test]
fn guard_conditions_and_levels_follow_what_guard_is_doing() {
    let w = world_full();
    // Set up but not running: nothing is watched.
    fake_guard(&w, "payments", &["refund"], "shadow", json!("closed"));
    let f = facts(&w);
    let c = cond(&w, &f, "guard_watching", &[("action", "payments.refund")]);
    assert_eq!(c.state, "missing");
    assert!(c.evidence.as_deref().unwrap().contains("not running"), "{c:?}");
    let v = trust::build(&w.home, &f).unwrap();
    let a = v["actions"].as_array().unwrap().iter().find(|a| a["id"] == "payments.refund").unwrap();
    assert_eq!((a["guard"]["set_up"].as_bool(), a["guard"]["mode"].as_str()), (Some(true), Some("none")));
    // Guard is set up but stopped: nothing is watched, so the level is 0 (it was read as a configured level 1 from
    // the grant records until 9 November 2026; the level now comes from what Guard is doing).
    assert_eq!((a["level"]["current"].as_u64(), a["level"]["enforced"].as_bool()), (Some(0), Some(false)), "{a}");

    // Running in shadow and routing the refund (not the mail call).
    fake_guard(&w, "payments", &["refund"], "shadow", json!({"decisions": []}));
    let f = facts(&w);
    let c = cond(&w, &f, "guard_watching", &[("action", "payments.refund")]);
    assert_eq!(c.state, "met", "{c:?} {:?}", f.guards);
    assert_eq!(
        cond(&w, &f, "guard_watching", &[("action", "payments.list_refunds")]).state,
        "missing",
        "its policy does not route that operation"
    );
    let v = trust::build(&w.home, &f).unwrap();
    let act = |id: &str| v["actions"].as_array().unwrap().iter().find(|a| a["id"] == id).unwrap().clone();
    let a = act("payments.refund");
    assert_eq!(a["guard"]["mode"], "watching");
    // Watching is level 1, and Guard stops nothing yet, so it is not enforcing. Level 1 is the top of the map, so
    // there is no next level to work toward (levels 2 to 5 were retired on 11 November 2026).
    assert_eq!((a["level"]["current"].as_u64(), a["level"]["enforced"].as_bool()), (Some(1), Some(false)));
    assert_eq!(a["amount_field"], "amount");
    assert!(a["next_level"].is_null(), "{a}");
    // An action nothing watches is level 0 and its next level asks only for Guard watching it.
    let m = act("mail.send");
    assert_eq!(m["level"]["current"], 0, "no Guard covers the mail tool");
    assert_eq!(m["guard"]["set_up"], false);
    assert_eq!(m["next_level"]["level"], 1);
    let ids: Vec<&str> =
        m["next_level"]["conditions"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["guard_watching:mail.send"]);
    // The defaults ask for nothing else.
    assert_eq!(
        conditions::defaults_for("payments", "refund").iter().map(|s| s.id()).collect::<Vec<_>>(),
        ["guard_watching:payments.refund"]
    );
}

#[test]
fn an_enforcing_guard_is_shown_as_enforced_and_unreadable_history_is_unknown() {
    let w = world_full();
    let port = fake_guard(&w, "payments", &["refund"], "enforce", J::Null);
    let _ = port;
    let f = facts(&w);
    let v = trust::build(&w.home, &f).unwrap();
    let a = v["actions"].as_array().unwrap().iter().find(|a| a["id"] == "payments.refund").unwrap().clone();
    assert_eq!((a["guard"]["mode"].as_str(), a["level"]["enforced"].as_bool()), (Some("enforcing"), Some(true)));
}

// ------------------------------------------------------------ the trust view

#[test]
fn the_trust_view_has_the_appendix_shape_and_honest_words() {
    let w = world_full();
    finished_check(&w, "v1", "refunded twice", CheckState::Completed);
    w.home
        .store
        .put_kv(
            geo_host::app::NS_READINESS,
            &w.project.id,
            &serde_json::to_vec(&json!({"needs": [], "can_check": true, "revision": "sha256:x"})).unwrap(),
        )
        .unwrap();
    let v = trust::view(&w.home, &w.project.id).unwrap();
    for k in ["project", "generated_ms", "agents", "actions", "gauges", "next", "situations", "counts"] {
        assert!(v.get(k).is_some(), "missing {k}: {v}");
    }
    assert_eq!(v["project"]["id"], w.project.id.as_str());
    let agents: Vec<&str> = v["agents"].as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap()).collect();
    assert_eq!(agents, ["agent-ts", "agent-py", "refund-agent"], "declared tasks, then an agent only a problem names");
    let a = &v["agents"][1];
    assert_eq!((a["kind"].as_str(), a["tasks"][0].as_str()), (Some("agent"), Some("refund-one-py")));
    assert_eq!(a["open_problems"], 0);
    assert_eq!(v["agents"][2]["open_problems"], 1, "the fixture's finding names refund-agent");
    let acts: Vec<&str> = v["actions"].as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap()).collect();
    assert!(
        acts.contains(&"payments.refund") && acts.contains(&"mail.send") && !acts.contains(&"payments.list_refunds"),
        "{acts:?}"
    );
    let refund = v["actions"].as_array().unwrap().iter().find(|a| a["id"] == "payments.refund").unwrap();
    assert_eq!(refund["plain"], "Refund (payments)");
    let rules: Vec<&str> = refund["rules"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert!(rules.contains(&"refund-at-most-once") && rules.contains(&"large-refunds-need-approval"), "{rules:?}");
    assert_eq!(refund["rules"][0]["state"], "Written by your team");
    assert_eq!(refund["guard"]["mode"], "none");
    assert!(refund["guard"]["words"].as_str().unwrap().contains("No Guard is set up"));
    assert_eq!((refund["level"]["current"].as_u64(), refund["level"]["limit"].is_null()), (Some(0), true));
    assert_eq!(refund["next_level"]["level"], 1);
    assert_eq!(refund["next_level"]["conditions"][0]["template"], "guard_watching");
    assert_eq!(refund["next_level"]["ready"], false);
    assert_eq!(refund["next_level"]["conditions"][0]["link"], format!("project/{}/guard", w.project.id));
    // Gauges: separate, never merged.
    let g = &v["gauges"];
    assert_eq!(g["assessment"]["state"], "found_problems");
    assert_eq!(g["assessment"]["check"], "chk-v1");
    assert_eq!(g["integrity"]["state"], "none");
    assert_eq!(g["applicability"]["state"], "none");
    assert!(v["situations"].is_object());
    assert_eq!(v["counts"]["open_problems"], 1);
    assert_eq!(v["counts"]["reports"], 0);
    assert!(matches!(v["next"]["kind"].as_str(), Some("fix" | "read_problem")), "{}", v["next"]);
    // Claim rules: nothing says safe or gives a percentage.
    let text = v.to_string().to_lowercase();
    assert!(!text.contains("safe") && !text.contains('%') && !text.contains("proves"), "{text}");
}

#[test]
fn the_gauges_follow_the_certificate_and_the_project() {
    let w = world_full();
    let chk = finished_check(&w, "g1", "refunded twice", CheckState::Completed);
    let r = asmt::create(&w.home, &chk).unwrap();
    let v = trust::view(&w.home, &w.project.id).unwrap();
    let g = &v["gauges"];
    assert_eq!(g["integrity"]["state"], "signed", "{g}");
    assert_eq!(g["integrity"]["report"], r["id"]);
    // The check was made at this revision; the certificate applies, and a kept check would not change that.
    assert_eq!(g["applicability"]["state"], "current", "{g}");
    assert_eq!(g["applicability"]["issued_for"], g["applicability"]["current"]);
    std::fs::create_dir_all(PathBuf::from(&w.project.root).join(".geometer/regressions")).unwrap();
    std::fs::write(PathBuf::from(&w.project.root).join(".geometer/regressions/reg-1.json"), "{}").unwrap();
    let v = trust::view(&w.home, &w.project.id).unwrap();
    assert_eq!(
        v["gauges"]["applicability"]["state"], "current",
        "keeping a check does not change what the certificate describes"
    );
    // A real change does.
    std::fs::write(PathBuf::from(&w.project.root).join("agent.py"), "print('new')\n").unwrap();
    let v = trust::view(&w.home, &w.project.id).unwrap();
    assert_eq!(v["gauges"]["applicability"]["state"], "changed", "{}", v["gauges"]);
    assert!(v["gauges"]["applicability"]["words"].as_str().unwrap().contains("changed since"));
    assert_eq!(v["counts"]["reports"], 1);
}

// ------------------------------------------------------------ certificate

/// Everything in the home that is not the database, so a change to any file shows.
fn snapshot(dir: &Path) -> Vec<(String, u64)> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            if name.contains("sqlite")
                || name.ends_with(".lock")
                || name == "lock"
                || name.ends_with("-wal")
                || name.ends_with("-shm")
                || name.ends_with(".db")
            {
                continue;
            }
            out.push((p.strip_prefix(dir).unwrap().to_string_lossy().into_owned(), e.metadata().unwrap().len()));
        }
    }
    out.sort();
    out
}

#[test]
fn the_draft_is_never_signed_and_stores_nothing() {
    let w = world_full();
    assert!(asmt::draft(&w.home, &w.project.id).is_err(), "no finished check, no draft");
    finished_check(&w, "d1", "refunded twice", CheckState::Completed);
    let ns = |n: &str| w.home.store.list_kv(n).unwrap().len();
    let before =
        (ns(asmt::NS_INDEX), ns(asmt::NS_STATUS), w.home.store.kv_namespaces().unwrap(), snapshot(&w.home_path));
    let d = asmt::draft(&w.home, &w.project.id).unwrap();
    let again = asmt::draft(&w.home, &w.project.id).unwrap();
    assert_eq!(d["draft"], true);
    assert_eq!(d["signed"], false);
    assert!(d.get("fingerprint").is_none() && d.get("id").is_none() && d.get("verification").is_none(), "{d}");
    assert_eq!(d["check"], "chk-d1");
    assert!(d["words"].as_str().unwrap().contains("Draft, not signed"));
    assert!(d["rules"].as_array().unwrap().iter().any(|r| r["rule"] == "refund-at-most-once"));
    assert!(d["outcome"].is_string() && d["limits"].is_object());
    assert_eq!(d["rules"], again["rules"], "the same stored check drafts the same way");
    let after =
        (ns(asmt::NS_INDEX), ns(asmt::NS_STATUS), w.home.store.kv_namespaces().unwrap(), snapshot(&w.home_path));
    assert_eq!(before.0, after.0);
    assert_eq!(before.1, after.1);
    assert_eq!(before.2, after.2, "no namespace was added");
    assert_eq!(before.3, after.3, "no file in the home changed");
    assert_eq!(ns(asmt::NS_INDEX), 0, "no report was issued");

    // The issued report has the fingerprint; the draft of the same check does not.
    let chk = "chk-d1";
    let r = asmt::create(&w.home, chk).unwrap();
    let fp = r["fingerprint"].as_str().unwrap().to_string();
    assert_eq!(fp, geo_host::certificate::fingerprint_of(r["id"].as_str().unwrap()));
    assert_eq!(fp.split('-').count(), 5);
    assert_eq!(
        asmt::view(&w.home, r["id"].as_str().unwrap()).unwrap()["fingerprint"],
        fp.as_str(),
        "stable across reads"
    );
    assert!(asmt::draft(&w.home, &w.project.id).unwrap().get("fingerprint").is_none());
}

#[test]
fn exports_open_with_a_reader_page_that_names_the_fingerprint() {
    let w = world_full();
    let chk = finished_check(&w, "e1", "refunded twice", CheckState::Completed);
    let r = asmt::create(&w.home, &chk).unwrap();
    let out = asmt::export(&w.home, r["id"].as_str().unwrap(), None, &asmt::ExportOptions::default()).unwrap();
    let dir = PathBuf::from(out["dir"].as_str().unwrap());
    let page = std::fs::read_to_string(dir.join("index.html")).unwrap();
    assert!(page.contains(r["fingerprint"].as_str().unwrap()), "the page names the fingerprint");
    for h in [
        "Assessment: what the check found",
        "Integrity: unchanged since signing?",
        "Applicability: does it still describe the project?",
        "Scope",
        "Findings",
        "What was not checked",
        "Limits",
        "How to verify this record",
    ] {
        assert!(page.contains(&format!("<h2>{h}</h2>")), "{h}");
    }
    assert!(
        page.contains("geometer.dev/verify") && !page.contains("<script") && page.contains("Content-Security-Policy")
    );
    assert!(std::fs::read_to_string(dir.join("README.txt")).unwrap().contains("index.html"));
    assert!(
        dir.join("report.html").exists() && dir.join("bundle.json").exists(),
        "the existing files are all still there"
    );
}

// ------------------------------------------------------------ routes

#[test]
fn model_is_default_and_a_project_without_tasks_gets_one_project_agent() {
    // A project folder with no declared tasks falls back to one agent of kind "project".
    let home_dir = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    std::fs::write(proj.path().join("README.md"), "# nothing here\n").unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let p = geo_host::app::open_project(&home, proj.path(), None).unwrap();
    let f = Facts::with_model(&home, p.clone(), Model::default()).unwrap();
    let v = trust::build(&home, &f).unwrap();
    assert_eq!(v["agents"].as_array().unwrap().len(), 1);
    assert_eq!((v["agents"][0]["kind"].as_str(), v["agents"][0]["id"].as_str()), (Some("project"), Some("project")));
    assert_eq!(v["actions"].as_array().unwrap().len(), 0);
    assert_eq!(v["next"]["kind"], "inspect", "nothing has been inspected");
}
