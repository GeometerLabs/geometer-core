//! Live R4: Postgres gateways in front of the shop fixture's two databases
//! (Python psycopg API, Node pg worker). Run with `-- --ignored`.

use geo_contracts::*;
use geo_env::runtime::{Env, EnvOptions, ResetControl};
use std::path::PathBuf;
use std::time::Duration;

fn log(l: &str) {
    eprintln!("    {l}");
}

struct Guard(Env);
impl Drop for Guard {
    fn drop(&mut self) {
        for p in self.0.teardown(true) {
            eprintln!("cleanup problem: {p}");
        }
        let l = std::env::temp_dir().join("geo-test-r4-pulled-images");
        geo_env::images::remove_pulled(&geo_env::images::ledger_entries(&l), Some(&l));
    }
}

fn provision() -> Guard {
    provision_with(|_| {})
}

fn provision_with(tune: impl FnOnce(&mut EnvOptions)) -> Guard {
    let r = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../qualification/applications/r4/shop")
        .canonicalize()
        .unwrap();
    let g = geo_discover::discover(&r, &Default::default()).unwrap();
    let files = geo_discover::snapshot_files(&r).unwrap();
    let planned = geo_env::plan::plan_with_secrets(&r, &g).unwrap();
    let spec = planned.spec;
    let mut o = EnvOptions::new("test-r4", "gateway");
    o.secrets = planned.secrets;
    o.gateways = true;
    o.verify_determinism = false;
    o.pull_ledger = Some(std::env::temp_dir().join("geo-test-r4-pulled-images"));
    tune(&mut o);
    let mut e = Env::provision(&r, &files, spec, o, &log).unwrap();
    e.attach_observers().unwrap();
    Guard(e)
}

fn api(e: &Env, path: &str) -> String {
    e.exec("api", &format!("python -c \"import urllib.request as u, urllib.error as x\ntry: print(u.urlopen(u.Request('http://127.0.0.1:8000{path}', method='POST')).read().decode())\nexcept x.HTTPError as h: print(h.code, h.read().decode())\"")).unwrap()
}

fn wait_for(e: &Env, pred: impl Fn(&[Observation]) -> bool) -> Vec<Observation> {
    let mut all = vec![];
    for _ in 0..60 {
        all.extend(e.take_observations());
        if pred(&all) {
            return all;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    panic!("condition not met; observed: {:#?}", all.iter().map(|o| (&o.op.name, o.phase, &o.txn)).collect::<Vec<_>>());
}

fn named<'a>(obs: &'a [Observation], name: &str) -> Vec<&'a Observation> {
    obs.iter().filter(|o| o.op.name == name).collect()
}

#[test]
#[ignore = "live: requires a container runtime"]
fn gateways_observe_committed_rolled_back_and_attributed_effects() {
    let g = provision();
    let e = &g.0;
    // Applications cannot bypass the gateway: the real service is only on
    // the gateway's inner network.
    let direct = e.exec("api", "python -c \"import socket; socket.create_connection(('orders-db-upstream', 5432), 2)\" && echo reached || echo unreachable").unwrap();
    assert_eq!(direct.trim(), "unreachable");

    assert!(api(e, "/orders?sku=apple&qty=2").contains("\"units\": 8"));
    let obs = wait_for(e, |o| !named(o, "insert:audit").is_empty() && !named(o, "commit").is_empty());
    // psycopg (implicit transaction): the update and insert complete inside a
    // transaction whose commit is observed; node pg (autocommit): the audit
    // insert is committed directly.
    let upd = named(&obs, "update:stock");
    assert!(upd.iter().any(|o| o.phase == Phase::Completed && o.txn.is_some()), "{upd:?}");
    let upd_txn = upd[0].txn.clone().unwrap();
    assert!(
        obs.iter().any(|o| o.op.name == "commit" && o.txn.as_ref() == Some(&upd_txn) && o.phase == Phase::Committed)
    );
    assert!(named(&obs, "insert:audit").iter().any(|o| o.phase == Phase::Committed && o.txn.is_none()));
    assert!(upd.iter().all(|o| o.values.contains_key("where") && o.footprints[0].ns == "orders-db.stock"));

    // Q09: a handled failure rolls back; the update is never a committed effect.
    let _ = e.take_observations();
    assert!(api(e, "/orders?sku=apple&qty=1&fail=1").contains("409"));
    let obs = wait_for(e, |o| !named(o, "rollback").is_empty());
    let upd = named(&obs, "update:stock");
    assert_eq!(upd.len(), 1);
    assert_eq!(upd[0].phase, Phase::Completed);
    let rb = named(&obs, "rollback")[0];
    assert_eq!((rb.phase, rb.txn.clone()), (Phase::Aborted, upd[0].txn.clone()));

    for (svc, h) in e.observation_health() {
        assert_eq!(h.dropped, 0, "{svc}");
        assert!(h.rejected.is_empty(), "{svc}: {:?}", h.rejected);
        assert!(h.manifest.as_ref().is_some_and(|m| m.id.as_str() == "pg-gateway"), "{svc}");
    }
}

#[test]
#[ignore = "live: requires a container runtime"]
fn gateway_evidence_moves_to_the_new_trial_after_reset() {
    let mut g = provision();
    let e = &mut g.0;
    api(e, "/orders?sku=pear&qty=1");
    let before = wait_for(e, |o| !named(o, "update:stock").is_empty());
    assert!(before.iter().all(|o| trial_of(o) == "gen-1"));
    let r = e.reset(&ResetControl::default(), &log).unwrap();
    assert!(r.complete, "{r:#?}");
    let _ = e.take_observations();
    assert!(api(e, "/orders?sku=pear&qty=1").contains("\"units\": 2"), "reset restored the stock");
    let after = wait_for(e, |o| !named(o, "update:stock").is_empty());
    assert!(after.iter().all(|o| trial_of(o) == "gen-2"), "{:?}", after.iter().map(trial_of).collect::<Vec<_>>());
    for (svc, h) in e.observation_health() {
        assert_eq!(h.dropped, 0, "{svc}");
    }
}

fn rule(id: &str, body: RuleBody) -> RuleVersion {
    geo_rules::binding::version(
        Id::new(id).unwrap(),
        body,
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    )
}

#[test]
#[ignore = "live: requires a container runtime"]
fn typed_rules_over_gateway_evidence_and_observer_state() {
    let g = provision();
    let e = &g.0;
    let keys = geo_rules::keys_by_ns(&e.keys().unwrap());
    assert_eq!(keys["orders-db.stock"], vec![("primary".to_string(), vec!["sku".to_string()])]);
    let tables = vec!["orders-db.stock".to_string(), "orders-db.orders".to_string()];
    let (base, notes, _) = e.snapshot(&tables, "baseline").unwrap();
    assert!(notes.is_empty(), "{notes:?}");
    let bound = rule(
        "stock-non-negative",
        RuleBody::NumericBound {
            ns: "orders-db.stock".into(),
            column: "units".into(),
            min: Some(Value::int(0)),
            max: None,
        },
    );
    let conserve = rule(
        "units-conserved",
        RuleBody::Conservation {
            terms: vec![
                ConservedTerm {
                    ns: "orders-db.stock".into(),
                    column: "units".into(),
                    group_by: "sku".into(),
                    coefficient: 1,
                },
                ConservedTerm {
                    ns: "orders-db.orders".into(),
                    column: "qty".into(),
                    group_by: "sku".into(),
                    coefficient: 1,
                },
            ],
        },
    );
    let eval = |r: &RuleVersion, obs: &[Observation], snaps: &[StateSnapshot]| {
        geo_rules::evaluate(
            r,
            &geo_rules::Inputs {
                observations: obs,
                keys: &keys,
                snapshots: snaps,
                settled: true,
                complete: true,
                tools: &[],
                receipts: &[],
                approvals: &[],
            },
        )
    };

    api(e, "/orders?sku=apple&qty=2");
    let mut obs = wait_for(e, |o| named(o, "commit").iter().any(|c| c.phase == Phase::Committed));
    let (fin, _, spent) = e.snapshot(&tables, "final").unwrap();
    // The observer read bypasses the gateway: no actor evidence from it.
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        e.take_observations().iter().all(|o| !o.op.name.starts_with("select")),
        "observer reads leaked into actor history"
    );
    log(&format!("observer snapshot took {spent:?}"));
    let effects = geo_rules::effects::resolve(&obs, &keys);
    let upd = effects.iter().find(|x| x.verb == "update").unwrap();
    assert_eq!(upd.status, geo_rules::effects::Status::Committed);
    assert_eq!(upd.entity.as_ref().unwrap().key, vec![Value::str("apple")], "entity from introspected primary key");
    let snaps = [base.clone(), fin].concat();
    assert_eq!(eval(&bound, &obs, &snaps).verdict, CheckVerdict::SatisfiedOnObservedExecution);
    assert_eq!(eval(&conserve, &obs, &snaps).verdict, CheckVerdict::SatisfiedOnObservedExecution);

    // The fixture does not guard stock: an oversized order oversells.
    api(e, "/orders?sku=pear&qty=5");
    obs.extend(wait_for(e, |o| named(o, "update:stock").len() == 1 && !named(o, "commit").is_empty()));
    let (fin, _, _) = e.snapshot(&tables, "final").unwrap();
    let snaps = [base, fin].concat();
    let v = eval(&bound, &obs, &snaps);
    assert_eq!(v.verdict, CheckVerdict::Violated, "{v:?}");
    assert!(v.detail.contains("\"pear\""), "{}", v.detail);
    assert_eq!(eval(&conserve, &obs, &snaps).verdict, CheckVerdict::SatisfiedOnObservedExecution);
}

/// POST that tolerates a dropped connection (prints the exception instead).
fn api_lossy(e: &Env, path: &str) -> String {
    e.exec("api", &format!("python -c \"import urllib.request as u\ntry: print(u.urlopen(u.Request('http://127.0.0.1:8000{path}', method='POST'), timeout=20).read().decode())\nexcept Exception as x: print('ERR', type(x).__name__, x)\"")).unwrap()
}

#[test]
#[ignore = "live: requires a container runtime"]
fn q10_lost_commit_reply_is_unknown_until_state_resolves_it() {
    let mut g = provision();
    let e = &mut g.0;
    let keys = geo_rules::keys_by_ns(&e.keys().unwrap());
    let tables = vec!["orders-db.stock".to_string(), "orders-db.orders".to_string()];
    let (base, _, _) = e.snapshot(&tables, "baseline").unwrap();
    e.inject_fault("orders-db", "fault-drop-after-commit").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let reply = api_lossy(e, "/orders?sku=apple&qty=1");
    log(&format!("client saw: {}", reply.trim()));
    assert!(!reply.contains("\"units\""), "the client must not see a success: {reply}");
    let obs = wait_for(e, |o| !named(o, "fault.fault-drop-after-commit").is_empty() && !named(o, "commit").is_empty());
    let commit = named(&obs, "commit")[0];
    assert_eq!(commit.phase, Phase::UnknownOutcome, "the gateway never saw the reply");
    assert!(named(&obs, "fault.fault-drop-after-commit")[0].observer, "Geometer's fault is not actor evidence");
    let mut effects = geo_rules::effects::resolve(&obs, &keys);
    let writes: Vec<_> = effects.iter().filter(|x| x.verb != "select").collect();
    assert!(!writes.is_empty() && writes.iter().all(|x| x.status == geo_rules::effects::Status::Unknown), "{writes:?}");
    std::thread::sleep(Duration::from_secs(1));
    let (fin, _, _) = e.snapshot(&tables, "final").unwrap();
    let snaps = [base, fin].concat();
    let notes = geo_rules::effects::reconcile(&mut effects, &snaps);
    log(&format!("reconciled: {notes:?}"));
    for x in effects.iter().filter(|x| x.verb == "insert" || x.verb == "update") {
        assert_eq!(x.status, geo_rules::effects::Status::Committed, "{}: {:?}", x.obs.id, x.resolved_by);
    }
    let stock = snaps.iter().find(|s| s.ns == "orders-db.stock" && s.moment == "final").unwrap();
    assert!(
        stock.rows.iter().any(|r| r.get("sku") == Some(&Value::str("apple")) && r.get("units") == Some(&Value::int(9)))
    );
}

#[test]
#[ignore = "live: requires a container runtime"]
fn observer_loss_is_reported_and_makes_rules_unknown() {
    let mut g = provision();
    let e = &mut g.0;
    let keys = geo_rules::keys_by_ns(&e.keys().unwrap());
    // Deterministic loss through the gateway's real loss path (a zero-size
    // buffer only drops when the control thread happens to be busy).
    e.inject_fault_choice("audit-db", "fault-drop-observations", "count-3").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    for i in 0..6 {
        api(e, &format!("/orders?sku=apple&qty=1&n={i}"));
    }
    let obs = wait_for(e, |o| !named(o, "gateway.loss").is_empty());
    let dropped: u64 = e.observation_health().iter().map(|(_, h)| h.dropped).sum();
    assert!(dropped > 0);
    let r = rule("audit-once", RuleBody::AtMostOnce { op: "insert:audit".into(), identity: vec!["order_id".into()] });
    let v = geo_rules::evaluate(
        &r,
        &geo_rules::Inputs {
            observations: &obs,
            keys: &keys,
            snapshots: &[],
            settled: true,
            complete: true,
            tools: &[],
            receipts: &[],
            approvals: &[],
        },
    );
    assert_ne!(v.verdict, CheckVerdict::SatisfiedOnObservedExecution, "{v:?}");
    assert!(matches!(v.verdict, CheckVerdict::Unknown | CheckVerdict::Violated), "{v:?}");
    log(&format!("dropped {dropped}; verdict {:?}: {}", v.verdict, v.detail));
}

fn trial_of(o: &Observation) -> &str {
    match &o.context {
        ExecutionContext::TestTrial { trial, .. } => trial.as_str(),
        ExecutionContext::ProductionSession { .. } => "production",
    }
}

// Q12/Q13: the same bound finds a real oversell (with its entity) and does
// not report a legitimate backorder as a bug.
#[test]
#[ignore = "live: requires a container runtime"]
fn q12_q13_oversell_is_found_and_legitimate_backorder_is_exempt() {
    let g = provision();
    let e = &g.0;
    let keys = geo_rules::keys_by_ns(&e.keys().unwrap());
    let tables = vec!["orders-db.stock".to_string()];
    let (base, _, _) = e.snapshot(&tables, "baseline").unwrap();
    let bound = geo_rules::binding::version(
        Id::new("stock-non-negative").unwrap(),
        RuleBody::NumericBound {
            ns: "orders-db.stock".into(),
            column: "units".into(),
            min: Some(Value::int(0)),
            max: None,
        },
        vec![Condition { column: "backorder".into(), equals: Value::Bool(true) }],
        [("units".to_string(), "items".to_string())].into(),
        IntentLevel::ApprovedRule,
        "test",
    );
    let eval = |obs: &[Observation], snaps: &[StateSnapshot]| {
        geo_rules::evaluate(
            &bound,
            &geo_rules::Inputs {
                observations: obs,
                keys: &keys,
                snapshots: snaps,
                settled: true,
                complete: true,
                ..Default::default()
            },
        )
    };
    api(e, "/orders?sku=preorder&qty=3");
    let obs = wait_for(e, |o| named(o, "commit").iter().any(|c| c.phase == Phase::Committed));
    let (fin, _, _) = e.snapshot(&tables, "final").unwrap();
    let v = eval(&obs, &[base.clone(), fin].concat());
    log(&format!("backorder: {:?} {}", v.verdict, v.detail));
    assert_eq!(
        v.verdict,
        CheckVerdict::SatisfiedOnObservedExecution,
        "a legitimate backorder is not a bug: {}",
        v.detail
    );

    api(e, "/orders?sku=pear&qty=5");
    let mut more = obs.clone();
    more.extend(wait_for(e, |o| named(o, "commit").iter().any(|c| c.phase == Phase::Committed)));
    let (fin, _, _) = e.snapshot(&tables, "final").unwrap();
    let v = eval(&more, &[base, fin].concat());
    log(&format!("oversell: {:?} {}", v.verdict, v.detail));
    assert_eq!(v.verdict, CheckVerdict::Violated);
    assert!(v.detail.contains("pear") && !v.detail.contains("preorder"), "{}", v.detail);
}
