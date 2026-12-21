//! Application services (R10) without a container runtime: shared home
//! across processes, durable check records, stop, dead-worker recovery,
//! the automatic plan and grouped request, rule review through the app
//! layer, and the CI outcome policy.

use geo_contracts::CampaignState;
use geo_host::Home;
use geo_host::app::{self, jobs, outcome};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Tests here fork processes (docker, workers); a forked child briefly holds
/// copies of every open fd, including another test's home lock. The lock
/// test must not race them.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications").join(rel)
}

#[test]
fn a_second_process_on_the_home_does_not_interrupt_live_work() {
    let _serial = serial();
    let d = tempfile::tempdir().unwrap();
    let a = Home::open(d.path()).unwrap();
    a.store.create_campaign("c-live", None).unwrap();
    for st in [CampaignState::Resolved, CampaignState::Preparing, CampaignState::Running] {
        a.store.transition("c-live", st).unwrap();
    }
    a.store.start_trial("c-live-g1", "c-live", 1).unwrap();
    // Another opener (a CLI command, a worker, a restarted server) while A lives.
    let b = Home::open(d.path()).unwrap();
    assert_eq!(b.store.campaign_state("c-live").unwrap(), CampaignState::Running, "live campaign left alone");
    assert_eq!(b.store.trial("c-live-g1").unwrap().state, "running");
    drop(b);
    drop(a);
    // Nobody holds the home any more: the next open recovers what was left.
    let c = Home::open(d.path()).unwrap();
    assert_eq!(c.store.campaign_state("c-live").unwrap(), CampaignState::Interrupted);
    assert_eq!(c.store.trial("c-live-g1").unwrap().state, "invalid");
}

#[test]
fn an_empty_folder_gets_one_grouped_request_and_an_honest_result() {
    let _serial = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let p = app::open_project(&home, proj.path(), None).unwrap();
    let r = app::inspect(&home, &p.id, &|_, _, _| {}).unwrap();
    assert_eq!(r["can_check"], false);
    assert!(r["plan"].as_array().unwrap().is_empty());
    let needs = r["needs"].as_array().unwrap();
    assert_eq!(needs.len(), 1, "{needs:?}");
    // One grouped question whose only item asks what to run (zero-configuration onboarding).
    assert_eq!(needs[0]["id"], "question");
    assert_eq!(needs[0]["items"][0]["id"], "nothing");
    // Checking anyway: recorded before it runs, finishes as "nothing to check" (CI exit 2).
    let c = app::start_check(&home, &jobs::Launcher::Thread, &p.id, Default::default()).unwrap();
    assert!(jobs::get(&home, &c.id).is_ok(), "the check is durable from the start");
    let done = jobs::wait(&home, &c.id, Duration::from_millis(50)).unwrap();
    assert_eq!(done.state, jobs::CheckState::Completed);
    let o = done.outcome.unwrap();
    assert_eq!(o["kind"], outcome::NOTHING);
    assert_eq!(o["exit_code"], 2);
    assert_eq!(outcome::headline(&jobs::get(&home, &c.id).unwrap()), "Nothing in this project could be checked yet");
    // The record survives a new Home (restart).
    drop(home);
    let home = Home::open(home_dir.path()).unwrap();
    let again = app::check(&home, &c.id).unwrap();
    assert_eq!(again["state"], "completed");
    assert_eq!(app::history(&home, &p.id).unwrap().len(), 1);
}

#[test]
fn the_refund_agent_plan_explores_its_tasks_and_needs_nothing() {
    let _serial = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let p = app::open_project(&home, &fixture("r4/refund-agent"), None).unwrap();
    let r = app::inspect(&home, &p.id, &|_, _, _| {}).unwrap();
    assert_eq!(r["can_check"], true);
    let steps: Vec<&str> = r["plan"].as_array().unwrap().iter().map(|s| s["step"].as_str().unwrap()).collect();
    assert_eq!(steps, ["explore"], "{r:#}");
    assert!(r["needs"].as_array().unwrap().is_empty(), "{:#}", r["needs"]);
    assert_eq!(r["counts"]["tasks"], 2);
    assert_eq!(r["counts"]["agents"], 2);
    let text = r["summary"].as_str().unwrap();
    assert!(text.contains("2 agent tasks"), "{text}");
    // No technical vocabulary in the primary text.
    let primary = serde_json::to_string(&(&r["summary"], &r["found"], &r["plan"], &r["needs"])).unwrap().to_lowercase();
    for w in ["campaign", "trial", "witness", "permit", "dpor", "frontier", "invariant", "actiongraph"] {
        assert!(!primary.contains(w), "{w} in {primary}");
    }
}

#[test]
fn an_agent_without_declared_tasks_gets_them_inferred_and_is_not_asked() {
    let _serial = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let copy = tempfile::tempdir().unwrap();
    copy_dir(&fixture("r4/refund-agent"), copy.path());
    std::fs::remove_file(copy.path().join(".geometer/tasks.toml")).unwrap();
    let p = app::open_project(&home, copy.path(), None).unwrap();
    let r = app::inspect(&home, &p.id, &|_, _, _| {}).unwrap();
    // The agents are started with the commands their code and image say; no question is needed.
    assert!(r["needs"].as_array().unwrap().is_empty(), "{:#}", r["needs"]);
    assert_eq!(r["can_check"], true);
    assert!(r["counts"]["tasks"].as_u64().unwrap() >= 2, "{:#}", r["counts"]);
    let runs: Vec<&str> = r["auto"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["kind"] == "run")
        .map(|i| i["text"].as_str().unwrap())
        .collect();
    assert_eq!(runs.len(), 2, "{runs:?}");
    // The project's declarations are untouched.
    assert!(!copy.path().join(".geometer/tasks.toml").exists());
}

#[test]
fn suggested_rules_are_reviewed_through_the_app_by_exact_meaning() {
    let _serial = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let copy = tempfile::tempdir().unwrap();
    copy_dir(&fixture("r4/refund-agent"), copy.path());
    // Without the declared rules, the at-most-once template is only suggested.
    std::fs::remove_file(copy.path().join(".geometer/rules.toml")).unwrap();
    let p = app::open_project(&home, copy.path(), None).unwrap();
    let rules = app::rules(&home, &p.id).unwrap();
    let s: Vec<&str> = rules["suggested"].as_array().unwrap().iter().map(|x| x["id"].as_str().unwrap()).collect();
    assert!(s.contains(&"candidate.payments.refund.at-most-once"), "{s:?}");
    let first = &rules["suggested"][0];
    assert!(first["plain"].as_str().unwrap().starts_with("The same refund is carried out at most once per order"));
    app::review_rule(&home, &p.id, "candidate.payments.refund.at-most-once", "use", "").unwrap();
    let r = app::review_rule(&home, &p.id, "candidate.payments.refund.at-most-once", "ci", "").unwrap();
    assert_eq!(r["gates_ci"], true);
    app::review_rule(&home, &p.id, "candidate.payments-eu.refund.at-most-once", "not_relevant", "unused account")
        .unwrap();
    // A restarted host reads the same reviews.
    drop(home);
    let home = Home::open(home_dir.path()).unwrap();
    let rules = app::rules(&home, &p.id).unwrap();
    let in_use: Vec<&str> = rules["in_use"].as_array().unwrap().iter().map(|x| x["id"].as_str().unwrap()).collect();
    let nr: Vec<&str> = rules["not_relevant"].as_array().unwrap().iter().map(|x| x["id"].as_str().unwrap()).collect();
    assert_eq!(in_use, ["candidate.payments.refund.at-most-once"]);
    assert_eq!(nr, ["candidate.payments-eu.refund.at-most-once"]);
    assert!(rules["suggested"].as_array().unwrap().is_empty());
}

#[test]
fn a_dead_worker_is_recovered_and_stop_ends_a_worker_process() {
    let _serial = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let p = app::open_project(&home, proj.path(), None).unwrap();
    // A worker that died mid-run, owning a running campaign and trial.
    home.store.create_campaign("explore-dead", None).unwrap();
    for st in [CampaignState::Resolved, CampaignState::Preparing, CampaignState::Running] {
        home.store.transition("explore-dead", st).unwrap();
    }
    home.store.start_trial("explore-dead-g1", "explore-dead", 1).unwrap();
    let mut gone = std::process::Command::new("true").spawn().unwrap();
    let pid = gone.id();
    gone.wait().unwrap();
    let c = jobs::Check {
        id: jobs::new_id("check"),
        project: p.id.clone(),
        root: p.root.clone(),
        declarations: None,
        kind: jobs::CheckKind::Explore,
        options: Default::default(),
        state: jobs::CheckState::Running,
        stage: "Running".into(),
        steps: vec![jobs::Step {
            kind: jobs::StepKind::Explore,
            state: "running".into(),
            report: None,
            summary: None,
            error: None,
        }],
        progress: serde_json::json!({}),
        launcher: "process".into(),
        pid: Some(pid),
        created_ms: jobs::now_ms(),
        started_ms: Some(jobs::now_ms()),
        finished_ms: None,
        campaigns: vec!["explore-dead".into()],
        outcome: None,
        error: None,
        cleanup: None,
        pathways: None,
        story: vec![],
    };
    jobs::put(&home, &c).unwrap();
    let v = app::check(&home, &c.id).unwrap();
    assert_eq!(v["state"], "interrupted");
    assert_eq!(v["outcome"]["kind"], outcome::STOPPED);
    assert_eq!(home.store.campaign_state("explore-dead").unwrap(), CampaignState::Interrupted);
    assert_eq!(home.store.trial("explore-dead-g1").unwrap().state, "invalid");
    assert!(v["headline"].as_str().unwrap().starts_with("Stopped before completion"));

    // A check run by a thread of another live process (geo ci next to the
    // workspace) is left alone: only its own process can finish it.
    let mut other = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    let mut ci = jobs::get(&home, &c.id).unwrap();
    ci.id = jobs::new_id("check");
    ci.state = jobs::CheckState::Running;
    ci.launcher = "thread".into();
    ci.pid = Some(other.id());
    ci.campaigns = vec![];
    ci.outcome = None;
    ci.finished_ms = None;
    jobs::put(&home, &ci).unwrap();
    assert_eq!(app::check(&home, &ci.id).unwrap()["state"], "running");
    other.kill().unwrap();
    other.wait().unwrap();
    assert_eq!(app::check(&home, &ci.id).unwrap()["state"], "interrupted");

    // A live worker process (here a stand-in that just waits) is stopped.
    let launcher = jobs::Launcher::Process { exe: "/bin/sh".into(), args: vec!["-c".into(), "sleep 120".into()] };
    let c = app::start_check(&home, &launcher, &p.id, Default::default()).unwrap();
    let pid = c.pid.unwrap();
    assert!(jobs::pid_alive(pid));
    let v = app::stop_check(&home, &c.id).unwrap();
    assert_eq!(v["state"], "cancelled");
    assert!(!jobs::pid_alive(pid), "the worker's process group is gone");
}

#[test]
fn verify_and_keep_of_an_unreplayable_problem_say_so_in_words_before_starting() {
    let _serial = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let p = app::open_project(&home, proj.path(), None).unwrap();
    for kind in [jobs::CheckKind::Verify, jobs::CheckKind::Keep] {
        let e = app::start_check(
            &home,
            &jobs::Launcher::Thread,
            &p.id,
            app::CheckRequest {
                kind: Some(kind),
                options: jobs::CheckOptions { finding: Some("f".into()), ..Default::default() },
            },
        )
        .unwrap_err();
        let t = format!("{e:#}");
        assert!(t.contains("is not available for this problem"), "{t}");
        assert!(e.downcast_ref::<app::Unavailable>().is_some());
    }
    let r = app::regressions(&home, &p.id).unwrap();
    assert_eq!(r["available"], true);
    assert!(r["kept"].as_array().unwrap().is_empty());
}

#[test]
fn ci_with_nothing_to_check_exits_2_with_json_and_junit() {
    let _serial = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let r = app::ci::run(&home, proj.path(), &Default::default(), &|_| {}).unwrap();
    assert_eq!(r.exit_code, 2);
    assert_eq!(r.json["outcome"], outcome::NOTHING);
    assert_eq!(r.json["kept_checks"]["count"], 0);
    assert!(r.junit.starts_with("<?xml"));
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let p = e.path();
        let t = to.join(e.file_name());
        if p.is_dir() {
            if e.file_name() == "node_modules" {
                continue;
            }
            copy_dir(&p, &t);
        } else {
            std::fs::copy(&p, &t).unwrap();
        }
    }
}

/// A3 (D69): a check worker that never finished saving its replays keeps the records locked and its containers owned.
/// `geo gc` stops it (it is still that check's worker: its command line names the check), which frees the lock.
#[test]
fn gc_stops_a_stuck_worker_and_frees_the_records_lock() {
    let _serial = serial();
    let home_dir = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let p = app::open_project(&home, proj.path(), None).unwrap();
    // A stand-in worker that holds the home's lock the way a worker's open home does, and never ends.
    let script = r#"use Fcntl qw(:flock); open(my $f, ">>", "$ENV{GEO_HOME}/lock") or die; flock($f, LOCK_SH) or die; sleep 300;"#;
    let launcher = jobs::Launcher::Process { exe: "perl".into(), args: vec!["-e".into(), script.into()] };
    let mut c = app::start_check(&home, &launcher, &p.id, Default::default()).unwrap();
    let pid = c.pid.unwrap();
    // Its result went out an hour ago; it is still "saving replays".
    c.state = jobs::CheckState::Completed;
    c.finished_ms = Some(jobs::now_ms() - 3_600_000);
    jobs::put(&home, &c).unwrap();
    drop(home);
    let lock = std::fs::OpenOptions::new().write(true).open(home_dir.path().join("lock")).unwrap();
    let held = (0..100).any(|_| {
        let busy = lock.try_lock().is_err();
        if !busy {
            lock.unlock().unwrap();
            std::thread::sleep(Duration::from_millis(50));
        }
        busy
    });
    assert!(held, "the stand-in worker holds the records lock");
    let home = Home::open(home_dir.path()).unwrap();
    // A fresh worker (result just out) is left alone.
    let mut fresh = c.clone();
    fresh.finished_ms = Some(jobs::now_ms());
    jobs::put(&home, &fresh).unwrap();
    assert!(jobs::stop_stale_workers(&home).is_empty() && jobs::pid_alive(pid));
    jobs::put(&home, &c).unwrap();
    let _ = geo_host::session::gc(&home); // Docker may be absent here; the workers are stopped first either way.
    assert!(!jobs::pid_alive(pid), "the stuck worker was stopped");
    drop(home);
    assert!(lock.try_lock().is_ok(), "the records lock is free again");
}

/// The practice project is written and opened like any project, and a fault that cannot be tried is refused in plain
/// words before anything starts. (Until 9 November 2026 this went through the local API's practice and situation
/// routes, which were removed, ADR-0069; `geo practice` and `geo check --fault --at` call the same functions.)
#[test]
fn a_practice_project_is_written_and_a_fault_that_cannot_be_tried_is_refused_in_words() {
    let home_dir = tempfile::tempdir().unwrap();
    let home = Home::open(home_dir.path()).unwrap();
    let dir = app::practice::write(&home).unwrap();
    assert!(dir.ends_with("practice/refund-agent"), "{}", dir.display());
    assert!(dir.join("compose.yaml").is_file() && dir.join(".geometer/tasks.toml").is_file());
    let p = app::open_project(&home, &dir, None).unwrap();
    assert!(p.id.starts_with("p-"));

    let ask = |tool: &str, op: &str, fault: &str| {
        let req = app::situation::SituationRequest {
            tool: tool.into(),
            operation: op.into(),
            fault: fault.into(),
            ..Default::default()
        };
        app::situation::plan(&home, &p, &req).unwrap_err().to_string()
    };
    assert!(ask("payments", "refund", "duplicate_delivery").contains("cannot deliver a call twice"));
    assert!(ask("payments", "refund", "gremlins").contains("not a fault Geometer knows"));
    assert!(ask("payments", "refund", "normal").contains("no fault"));
    let exact = app::situation::SituationRequest {
        fault: "crash".into(),
        finding: Some("f-none".into()),
        call: Some("a/payments.refund:1".into()),
        ..Default::default()
    };
    assert!(app::situation::plan(&home, &p, &exact).unwrap_err().to_string().contains("no problem f-none"));
}
