//! Live R3 qualification of the environment runtime on the owned `shop`
//! fixture (Python API + Node worker, two Postgres, Valkey, RabbitMQ).
//! Requires a container runtime; run with `-- --ignored`.

use geo_env::runtime::{Env, EnvOptions, ResetControl};
use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications/r3/shop").canonicalize().unwrap()
}

fn log(l: &str) {
    eprintln!("    {l}");
}

struct Guard(Env);

fn ledger() -> PathBuf {
    std::env::temp_dir().join("geo-test-r3-pulled-images")
}

impl Drop for Guard {
    fn drop(&mut self) {
        for p in self.0.teardown(true) {
            eprintln!("cleanup problem: {p}");
        }
        // Images pulled by any test in this run that nothing uses any more.
        let l = ledger();
        geo_env::images::remove_pulled(&geo_env::images::ledger_entries(&l), Some(&l));
    }
}

fn provision(owner: &str) -> Guard {
    let r = root();
    let g = geo_discover::discover(&r, &Default::default()).unwrap();
    let files = geo_discover::snapshot_files(&r).unwrap();
    let planned = geo_env::plan::plan_with_secrets(&r, &g).unwrap();
    let spec = planned.spec;
    let mut opts = EnvOptions::new("test-r3", owner);
    opts.secrets = planned.secrets;
    opts.pull_ledger = Some(ledger());
    Guard(Env::provision(&r, &files, spec, opts, &log).unwrap())
}

fn api(e: &Env, path: &str) -> String {
    e.exec("api", &format!("python -c \"import urllib.request as u; print(u.urlopen(u.Request('http://127.0.0.1:8000{path}', method='POST')).read().decode())\"")).unwrap()
}

fn processed(e: &Env) -> String {
    e.exec("worker", "node -e \"fetch('http://127.0.0.1:8081/stats').then(r=>r.text()).then(t=>console.log(t))\"")
        .unwrap()
        .trim()
        .to_string()
}

fn wait_processed(e: &Env, want: &str) {
    for _ in 0..60 {
        if processed(e).contains(want) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    panic!("worker never reached {want}: {}", processed(e));
}

#[test]
#[ignore = "live: requires a container runtime"]
fn shop_provisions_resets_and_verifies_repeatedly() {
    let mut g = provision("smoke");
    let e = &mut g.0;
    assert_eq!(e.permit_trial().unwrap().generation, 1);
    for round in 0..3 {
        let out = api(e, "/orders?sku=apple&qty=2&hold=1");
        assert!(out.contains("\"units\": 8"), "round {round}: stock must start at 10 after every reset: {out}");
        wait_processed(e, "\"processed\":1");
        let r = e.reset(&ResetControl::default(), &log).unwrap();
        assert!(r.complete, "round {round}: {r:#?}");
        assert_eq!(processed(e), "{\"processed\":0}", "worker memory cleared by recreation");
        assert_eq!(e.permit_trial().unwrap().generation, round + 2);
    }
}

fn verified(r: &geo_contracts::ResetReceipt, svc: &str) -> bool {
    r.participants.iter().find(|p| p.resource.as_str() == svc).map(|p| p.verified).unwrap_or(false)
}

fn valkey(e: &Env, cmd: &str) -> String {
    e.exec("cache", &format!("valkey-cli {cmd}")).unwrap()
}

fn psql(e: &Env, sql: &str) -> String {
    e.exec("orders-db", &format!("psql -U shop -d shop -tAc \"{sql}\"")).unwrap()
}

#[test]
#[ignore = "live: requires a container runtime"]
fn skipping_the_reset_of_any_contaminated_participant_blocks_the_next_trial() {
    // Q06: each contaminant class is either cleared (normal reset) or, when
    // its participant's reset is deliberately skipped, reported incomplete.
    let mut g = provision("contamination");
    let e = &mut g.0;
    type Contaminate = fn(&Env);
    let classes: Vec<(&str, &str, Contaminate)> = vec![
        ("database row", "orders-db", |e| {
            api(e, "/orders?sku=pear&qty=1&queue=slow");
        }),
        ("sequence value only", "orders-db", |e| {
            psql(e, "INSERT INTO orders (sku, qty) VALUES ('apple', 1); DELETE FROM orders;");
        }),
        ("cached value with TTL", "cache", |e| {
            valkey(e, "SET stray value EX 300");
        }),
        ("pending message", "broker", |e| {
            api(e, "/orders?sku=apple&qty=1&queue=slow");
        }),
        ("unacknowledged message", "broker", |e| {
            api(e, "/orders?sku=apple&qty=1&hold=1");
            wait_processed(e, "\"processed\":1");
        }),
        ("worker memory", "worker", |e| {
            api(e, "/orders?sku=apple&qty=1");
            wait_processed(e, "\"processed\":1");
        }),
    ];
    for (class, participant, contaminate) in classes {
        contaminate(e);
        let r = e.reset(&ResetControl { skip: vec![participant.into()], ..Default::default() }, &log).unwrap();
        assert!(!r.complete, "{class}: skipping {participant} must leave the receipt incomplete: {r:#?}");
        assert!(!verified(&r, participant), "{class}: {participant} must be unverified");
        assert!(e.permit_trial().is_err(), "{class}: no trial may start after a partial reset");
        if participant == "worker" {
            // Memory is not observed; the receipt says the process was not
            // recreated. (Its dependencies were reset underneath it, which may
            // also crash it: that is the reason apps are always fenced.)
            let p = r.participants.iter().find(|p| p.resource.as_str() == "worker").unwrap();
            assert_eq!(p.method, "skipped");
        }
        let r = e.reset(&ResetControl::default(), &log).unwrap();
        assert!(r.complete, "{class}: normal reset must clear it: {r:#?}");
        e.permit_trial().unwrap();
    }
    // Two databases of one type stay separate: contaminating orders-db does
    // not change audit-db's projection.
    let before = e.projections().unwrap();
    psql(e, "UPDATE stock SET units = 0");
    let after = e.projections().unwrap();
    assert_ne!(before["orders-db"], after["orders-db"]);
    assert_eq!(before["audit-db"], after["audit-db"]);
}

#[test]
#[ignore = "live: requires a container runtime"]
fn failure_midway_through_reset_blocks_trials_until_recovery() {
    // Q07.
    let mut g = provision("midway");
    let e = &mut g.0;
    api(e, "/orders?sku=apple&qty=3&hold=1");
    valkey(e, "SET stray 1");
    let r = e.reset(&ResetControl { fail_after: Some("broker".into()), ..Default::default() }, &log).unwrap();
    assert!(!r.complete);
    assert!(r.unknown_state.iter().any(|u| u.contains("injected failure")));
    assert!(r.participants.iter().any(|p| p.method == "not_reset"), "{r:#?}");
    let err = e.permit_trial().unwrap_err().to_string();
    assert!(err.contains("incomplete"), "{err}");
    let r = e.recover(&log).unwrap();
    assert!(r.complete, "{r:#?}");
    assert!(
        r.participants
            .iter()
            .filter(|p| p.resource.as_str() != "api" && p.resource.as_str() != "worker")
            .all(|p| p.method == "recreate")
    );
    e.permit_trial().unwrap();
    assert!(api(e, "/orders?sku=apple&qty=1").contains("\"units\": 9"), "state after recovery is the initial state");
}

#[test]
#[ignore = "live: requires a container runtime"]
fn targeted_resets_are_equivalent_to_recreate() {
    // Admission evidence for template_restore (postgres), flush (valkey) and
    // purge_queues (rabbitmq): after identical contamination both methods
    // reach the baseline projection.
    let mut g = provision("equivalence");
    let e = &mut g.0;
    let dirty = |e: &Env| {
        api(e, "/orders?sku=apple&qty=2&hold=1");
        api(e, "/orders?sku=pear&qty=1&queue=slow");
        valkey(e, "SET stray 1 EX 60");
        wait_processed(e, "\"processed\":1");
    };
    dirty(e);
    let r = e.reset(&ResetControl::default(), &log).unwrap();
    assert!(r.complete, "{r:#?}");
    let methods: Vec<(String, String)> =
        r.participants.iter().map(|p| (p.resource.to_string(), p.method.clone())).collect();
    for (svc, m) in [
        ("orders-db", "template_restore"),
        ("audit-db", "template_restore"),
        ("cache", "flush"),
        ("broker", "purge_queues"),
    ] {
        assert!(methods.contains(&(svc.to_string(), m.to_string())), "{svc} should use {m}: {methods:?}");
    }
    let targeted = e.projections().unwrap();
    dirty(e);
    let r = e.reset(&ResetControl { recreate_all: true, ..Default::default() }, &log).unwrap();
    assert!(r.complete, "{r:#?}");
    let recreated = e.projections().unwrap();
    assert_eq!(targeted, recreated, "targeted reset must reach the same state as recreate");
}

#[test]
#[ignore = "live: requires a container runtime"]
fn concurrent_environments_are_isolated() {
    // Q05: two campaigns of the same project provision concurrently with
    // separate networks, containers and state.
    let a = std::thread::spawn(|| provision("campaign-a"));
    let b = std::thread::spawn(|| provision("campaign-b"));
    let (a, b) = (a.join().unwrap(), b.join().unwrap());
    assert_ne!(a.0.state.network, b.0.state.network);
    assert!(a.0.state.containers.values().all(|c| !b.0.state.containers.values().any(|d| d == c)));
    let b_before = b.0.projections().unwrap();
    api(&a.0, "/orders?sku=apple&qty=5");
    valkey(&a.0, "SET only-in-a 1");
    assert_eq!(b.0.projections().unwrap(), b_before, "contaminating campaign A changed campaign B");
    assert!(api(&b.0, "/orders?sku=apple&qty=1").contains("\"units\": 9"));
}

#[test]
#[ignore = "live: requires a container runtime"]
fn undeclared_hostname_is_observed_and_nothing_leaves_the_trial_network() {
    // Q42 / A28: a hardcoded hostname the plan does not provide becomes a
    // visible observed dependency; the declared one does not; no egress.
    let r = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../qualification/applications/r3/undeclared-endpoint")
        .canonicalize()
        .unwrap();
    let g = geo_discover::discover(&r, &Default::default()).unwrap();
    let files = geo_discover::snapshot_files(&r).unwrap();
    let planned = geo_env::plan::plan_with_secrets(&r, &g).unwrap();
    let spec = planned.spec;
    let secrets = planned.secrets;
    let mut guard = Guard(
        Env::provision(
            &r,
            &files,
            spec,
            {
                let mut o = EnvOptions::new("test-r3", "undeclared");
                o.pull_ledger = Some(ledger());
                o.secrets = secrets;
                o
            },
            &log,
        )
        .unwrap(),
    );
    let e = &mut guard.0;
    let mut names = vec![];
    for _ in 0..40 {
        names = e.observed_dependencies().unwrap();
        if names.iter().any(|n| n.name == "payments.internal.example") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    assert!(names.iter().any(|n| n.service == "app" && n.name == "payments.internal.example"), "{names:?}");
    assert!(!names.iter().any(|n| n.name == "db"), "declared services resolve inside the environment: {names:?}");
    let logs = std::process::Command::new("docker").args(["logs", e.container("app").unwrap()]).output().unwrap();
    let logs = String::from_utf8_lossy(&logs.stdout);
    assert!(logs.contains("db ok"), "{logs}");
    assert!(logs.contains("payments failed") && !logs.contains("payments ok"), "no egress for undeclared names");
    assert!(
        logs.contains("hardcoded-ip failed") && !logs.contains("hardcoded-ip ok"),
        "no egress to hardcoded addresses"
    );
    // Measured limitation: a hardcoded IP literal needs no DNS, so the
    // resolver cannot observe it (connection-attempt observation is R4).
    assert!(!names.iter().any(|n| n.name.contains("203.0.113.10")));
}
