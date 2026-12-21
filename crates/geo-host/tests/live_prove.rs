//! Q70, live: a real Guard incident becomes an isolated Explore case, replay
//! verifies its prerequisites, the developer keeps a regression, and a policy
//! change is a separate rollout, with linked evidence across every step.
//!
//! The incident is real: the R4 Python refund agent runs as a host process
//! through a running Guard (in watch mode) in front of the payments double and
//! asks for a large refund; the Guard would have held it. The case then runs
//! the same agent in the sandbox on tool doubles only (Docker), the rule is
//! violated there too, and "Keep this check" is a separate decision. Run with
//! `-- --ignored --test-threads=1` while holding the live lock.

use geo_contracts::*;
use geo_evidence::{Access, Ledger};
use geo_guard::{config::Config, engine::Guard, server, util};
use geo_host::app::jobs::{self, CheckState, Launcher};
use geo_host::{Home, app, guard as host_guard, prove};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn apps() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications").canonicalize().unwrap()
}

fn port() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("127.0.0.1:{}", l.local_addr().unwrap().port())
}

fn wait_port(a: &str) {
    for _ in 0..200 {
        if std::net::TcpStream::connect(a).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("nothing listens on {a}");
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

fn wait_check(home: &Home, id: &str, limit: Duration) -> CheckState {
    let start = Instant::now();
    loop {
        let mut c = jobs::get(home, id).unwrap();
        jobs::refresh(home, &mut c).unwrap();
        if c.state.terminal() {
            if c.state != CheckState::Completed {
                eprintln!("check {id} ended {:?}: error={:?} stage={} steps={:?}", c.state, c.error, c.stage, c.steps);
                if let Ok(t) = std::fs::read_to_string(home.dir.join("app").join("checks").join(format!("{id}.log"))) {
                    eprintln!(
                        "{}",
                        t.lines().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")
                    );
                }
            }
            return c.state;
        }
        assert!(start.elapsed() < limit, "check {id} did not finish: {}", c.stage);
        std::thread::sleep(Duration::from_secs(5));
    }
}

/// The R4 Python refund agent as a real process through the Guard.
fn run_agent(model: &str, guard: &str, token: &str, task: &J) -> bool {
    let agents = apps().join("r4/refund-agent");
    let prefix = format!("http://{guard}/_geo_agent/{token}");
    let script = format!(
        "import os,builtins,runpy,sys\n_m=os.makedirs\nos.makedirs=lambda p,*a,**k: None if str(p)=='/data' else _m(p,*a,**k)\n_o=builtins.open\nbuiltins.open=lambda f,*a,**k: _o(os.devnull,*a,**k) if str(f)=='/data/memory.jsonl' else _o(f,*a,**k)\nsys.argv=['agent.py',sys.argv[1]]\nrunpy.run_path('{}/py/agent.py',run_name='__main__')",
        agents.display()
    );
    Command::new("python3")
        .args(["-c", &script])
        .arg(task.to_string())
        .env("MODEL_URL", format!("http://{model}/v1"))
        .env("PAYMENTS_URL", &prefix)
        .env("EMAIL_URL", &prefix)
        .env("OPENAI_API_KEY", "sk-test-refund-agent-key")
        .env("AGENT_RETRIES", "1")
        .output()
        .unwrap()
        .status
        .success()
}

#[test]
#[ignore = "live: requires a container runtime"]
fn a_guard_incident_becomes_an_isolated_case_a_kept_regression_and_a_separate_policy_change() {
    let h = tempfile::tempdir().unwrap();
    let d = tempfile::tempdir().unwrap();
    let home = Home::open(h.path()).unwrap();
    let decl = d.path().join("refund-py");
    copy_dir(&apps().join("r9/refund-py"), &decl);
    let root = apps().join("r4/refund-agent");
    let p = app::open_project(&home, &root, Some(&decl)).unwrap();

    // A Guard in watch mode in front of the payments double, on the configuration the host wrote.
    let double = port();
    std::thread::spawn({
        let cfg = geo_gateway::double::Config {
            listen: double.clone(),
            account: "acct".into(),
            orders: [("o-1".to_string(), "100.00".to_string())].into(),
        };
        move || geo_gateway::double::run(cfg)
    });
    wait_port(&double);
    let model = port();
    std::thread::spawn({
        let l = model.clone();
        move || geo_gateway::model::run(&l)
    });
    wait_port(&model);
    host_guard::setup(&home, &p.id, "watch", Some(&double)).unwrap();
    let pay = host_guard::root_dir(&home, &p.id).join("payments");
    let token = std::fs::read_dir(pay.join("agents"))
        .unwrap()
        .next()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap().trim().to_string())
        .unwrap();
    let running =
        server::start(Guard::new(Config::load(&pay.join("guard.toml")).unwrap(), util::system_clock(), None).unwrap())
            .unwrap();
    let bundle_v1 = std::fs::read(pay.join("bundle.json")).unwrap();

    // The incident: the agent asks for a large refund; watch mode lets it through and records what it would have done.
    let task = json!({"refunds": [{"order_id": "o-1", "amount": "60.00", "refund_request": "rr-incident"}]});
    assert!(run_agent(&model, &running.proxy, &token, &task), "the agent ran");
    let list = prove::incidents(&home, Some(&p.id)).unwrap();
    let inc = list["incidents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["rules"] == json!(["large-refunds-need-approval"]))
        .expect("the incident is listed")
        .clone();
    let (decision, source, tenant) = (
        inc["id"].as_str().unwrap().to_string(),
        inc["source"].as_str().unwrap().to_string(),
        inc["tenant"].as_str().unwrap().to_string(),
    );

    // One action: "Turn this incident into a check". It reports its classification and what it used.
    let started = prove::incident_check(&home, &Launcher::Thread, &p.id, &source, &tenant, &decision).unwrap();
    assert_eq!(started["classification"], "reenactment", "{started:#}");
    assert_eq!(started["started"], true, "{started:#}");
    assert!(started["missing"].as_array().unwrap().is_empty());
    assert!(
        started["refused_endpoints"].to_string().contains("provider address"),
        "the real provider address is refused, never used"
    );
    assert_eq!(started["rule_check"]["decision"], "hold", "the rule's own check agrees before anything runs");
    let incident = started["incident"].as_str().unwrap().to_string();
    let check = started["check"].as_str().unwrap().to_string();
    // Nothing else moved: no regression, no policy change, the case is on tool doubles.
    assert_eq!(std::fs::read(pay.join("bundle.json")).unwrap(), bundle_v1);
    let case_tasks = std::fs::read_to_string(prove::case_declarations(&home, &incident).join("tasks.toml")).unwrap();
    assert!(
        case_tasks.contains("60.00") && case_tasks.contains("rr-incident") && !case_tasks.contains("127.0.0.1"),
        "{case_tasks}"
    );

    // Replay: the same agent in the isolated environment, until it finishes.
    assert_eq!(wait_check(&home, &check, Duration::from_secs(3000)), CheckState::Completed);
    let st = prove::incident_status(&home, &incident).unwrap();
    eprintln!("{st:#}");
    assert_eq!(st["steps"][1]["reproduced"], true, "{st:#}");
    let finding = st["finding"].as_str().expect("a finding").to_string();
    assert_eq!(st["steps"][2]["done"], false, "nothing is kept automatically");
    assert!(st["regression"].is_null());

    // The developer keeps it (a separate decision, R9 keep_regression as a check).
    let kept = prove::incident_keep(&home, &Launcher::Thread, &incident).unwrap();
    assert_eq!(
        wait_check(&home, kept["keep_check"].as_str().unwrap(), Duration::from_secs(3000)),
        CheckState::Completed
    );
    let st = prove::incident_status(&home, &incident).unwrap();
    let reg = st["regression"].as_str().unwrap_or_else(|| panic!("kept: {st:#}")).to_string();
    assert_eq!(st["steps"][2]["done"], true);
    // The kept regression is now beside the project's own declarations.
    assert!(
        decl.join("regressions").read_dir().unwrap().flatten().any(|f| f.file_name().to_string_lossy().contains(&reg)),
        "the regression file was copied to the project"
    );
    // Still no policy change: the Guard's bundle and its running policy are as they were.
    assert_eq!(std::fs::read(pay.join("bundle.json")).unwrap(), bundle_v1);
    assert_eq!(st["steps"][3]["done"], false, "{st:#}");

    // A policy change is a separate, explicit deploy through geo guard: promote writes a new bundle, rollout applies it.
    host_guard::promote(&home, &p.id, true).unwrap();
    host_guard::rollout(&home, &p.id, Some("payments")).unwrap();
    let st = prove::incident_status(&home, &incident).unwrap();
    assert_eq!(st["steps"][3]["done"], true, "the separate rollout is visible now: {st:#}");
    assert!(st["steps"][3]["plain"].as_str().unwrap().contains("separately"));

    // Linked evidence across every step, in one verifiable record.
    let hostl = Ledger::open(&prove::host_root(&home)).unwrap();
    let steps: Vec<LedgerEntry> = hostl
        .scan(&tenant)
        .unwrap()
        .entries
        .into_iter()
        .filter(|e| e.subject == format!("incident:{incident}"))
        .collect();
    let kinds: Vec<&str> = steps.iter().map(|e| e.body_type.as_str()).collect();
    for want in [
        "IncidentImport",
        "IncidentClassification",
        "IncidentRuleCheck",
        "IncidentCheckStarted",
        "IncidentReplay",
        "IncidentRegression",
    ] {
        assert!(kinds.contains(&want), "{want} in {kinds:?}");
    }
    assert!(
        steps.iter().skip(1).all(|e| e.links.iter().any(|l| l.rel == "previous_step")),
        "each step cites the one before"
    );
    assert_eq!(
        steps[0].links[0].ledger,
        Ledger::open(&pay.join("evidence")).unwrap().id(),
        "the first step cites the Guard's own record"
    );
    let anchor = hostl.anchor(&tenant, "test").unwrap();
    let pack = geo_evidence::export::pack(&hostl, &Access::Operator, &tenant, &Default::default()).unwrap();
    assert_eq!(geo_verify::verify_pack(&pack, &[anchor]).state, IntegrityState::VerifiedAgainstCheckpoint);
    let _ = (finding, json!(null));
    running.stop();
}
