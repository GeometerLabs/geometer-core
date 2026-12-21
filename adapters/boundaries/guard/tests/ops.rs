//! Q62: policy rollout and rollback, the kill switch, and stale dispatch
//! worker fencing. New work is fenced; effects already sent are reported
//! accurately (in flight until settled, never undone); the last valid policy
//! and its expiry contract stay in force.

mod harness;
use geo_contracts::*;
use geo_guard::engine::{CallCtx, Eval, Evaluator, RuleEvaluator};
use harness::*;
use serde_json::json;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[test]
fn the_kill_switch_fences_new_work_and_reports_in_flight_effects_accurately() {
    let d = double();
    let g = Arc::new(start(Opts::new("enforce", &d, bundle(BundleOpts::default()))));
    // A slow provider call in flight (the effect commits after 700 ms even if nobody waits).
    let (addr, slow) = (
        g.proxy.clone(),
        std::thread::spawn({
            let a = g.proxy.clone();
            move || post(&a, "tok-py", "/v1/messages", &json!({"to": "a@shop.example", "delay_ms": 700})).status
        }),
    );
    let _ = addr;
    std::thread::sleep(Duration::from_millis(250));
    let r = admin_post(&g, "/admin/kill", &json!({"on": true, "reason": "incident 42"}));
    assert_eq!(r.status, 200);
    let status = admin_get(&g, "/admin/status");
    assert_eq!(status["kill_switch"]["on"], json!(true));
    assert_eq!(
        status["in_flight"].as_array().unwrap().len(),
        1,
        "the effect already sent is reported in flight: {status}"
    );
    assert_eq!(effects(&d), 0, "the provider has not committed yet");
    // New work is fenced, including a call an approver already released.
    let r = post(&g.proxy, "tok-ts", "/v1/messages", &json!({"to": "b@shop.example"}));
    assert_eq!(r.status, 503);
    assert!(String::from_utf8_lossy(&r.body).contains("kill switch"));
    assert_eq!(effects(&d), 0);
    // The in-flight call completes: the kill switch does not undo or cancel it.
    assert_eq!(slow.join().unwrap(), 200);
    assert_eq!(effects(&d), 1);
    let status = admin_get(&g, "/admin/status");
    assert_eq!(status["in_flight"].as_array().unwrap().len(), 0, "settled once the provider answered");
    assert!(status["kill_switch"]["reason"].as_str().unwrap().contains("incident 42"));
    // Release the switch: work resumes.
    admin_post(&g, "/admin/kill", &json!({"on": false}));
    assert_eq!(post(&g.proxy, "tok-ts", "/v1/messages", &json!({"to": "b@shop.example"})).status, 200);
    assert_eq!(effects(&d), 2);
    // Shadow records the would-deny and still forwards once.
    let d2 = double();
    let s = start(Opts::new("shadow", &d2, bundle(BundleOpts::default())));
    admin_post(&s, "/admin/kill", &json!({"on": true}));
    assert_eq!(post(&s.proxy, "tok-py", "/v1/messages", &json!({"to": "a@shop.example"})).status, 200);
    assert_eq!(s.last().outcome, GuardOutcome::Deny);
    assert!(!s.last().prevented);
}

#[test]
fn rollout_and_rollback_keep_the_last_valid_policy_and_refuse_stale_or_tampered_bundles() {
    let d = double();
    let v1 = bundle(BundleOpts::default());
    let g = start(Opts::new("enforce", &d, v1.clone()));
    let v1d = geo_rules::guard::digest(&v1);
    let bad = json!({"to": "someone@evil.example"});
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &bad).status, 403);
    // v2 drops the allowlist (a rollout that loosens the policy).
    let v2 = bundle(BundleOpts { version: 2, rules: vec![approval_rule()], ..Default::default() });
    let text = String::from_utf8(v2.encode()).unwrap();
    // A pinned digest that does not match: refused, the active policy is unchanged.
    let r = admin_post(&g, "/admin/policy", &json!({"bundle": text, "digest": v1d.as_str()}));
    assert_eq!(r.status, 409);
    assert_eq!(admin_get(&g, "/admin/status")["policy"]["digest"], json!(v1d.as_str()));
    // A tampered bundle (a rule's meaning altered without its digest): refused.
    let mut tampered = v2.clone();
    tampered.version = 3;
    if let RuleBody::CallBoundApproval { threshold, .. } = &mut tampered.rules[0].rule.meaning.body {
        *threshold = Value::Dec("5000.00".into());
    }
    let r = admin_post(&g, "/admin/policy", &json!({"bundle": String::from_utf8(tampered.encode()).unwrap()}));
    assert_eq!(r.status, 409);
    assert!(String::from_utf8_lossy(&r.body).contains("digest does not match"), "{}", String::from_utf8_lossy(&r.body));
    // A hand-made bundle carrying a rule that was only ever a candidate: refused.
    let mut sneaky = v2.clone();
    sneaky.version = 4;
    sneaky.rules[0].activation = ActivationState::CiEnabled;
    assert_eq!(
        admin_post(&g, "/admin/policy", &json!({"bundle": String::from_utf8(sneaky.encode()).unwrap()})).status,
        409
    );
    // Garbage does not decode.
    assert_eq!(admin_post(&g, "/admin/policy", &json!({"bundle": "{not json"})).status, 409);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &bad).status, 403, "the last valid policy is still in force");
    let gen1 = g.guard.store.generation().unwrap();
    // The genuine v2 rolls out; the same call is now allowed.
    assert_eq!(admin_post(&g, "/admin/policy", &json!({"bundle": text})).status, 200);
    assert!(g.guard.store.generation().unwrap() > gen1);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &bad).status, 200);
    // Replaying the older v1 as a rollout is a stale deployment.
    let r = admin_post(&g, "/admin/policy", &json!({"bundle": String::from_utf8(v1.encode()).unwrap()}));
    assert_eq!(r.status, 409);
    assert!(String::from_utf8_lossy(&r.body).contains("stale deployment"));
    // Rollback returns to v1 under a newer fencing generation; decisions record the policy each used.
    let gen2 = g.guard.store.generation().unwrap();
    let rb = admin_post(&g, "/admin/policy/rollback", &json!({}));
    assert_eq!(rb.status, 200, "{}", String::from_utf8_lossy(&rb.body));
    assert_eq!(body(&rb)["active"], json!(v1d.as_str()));
    assert!(g.guard.store.generation().unwrap() > gen2);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &bad).status, 403);
    let used: Vec<u64> = g.decisions().iter().filter(|d| d.operation == "send").map(|d| d.policy_version).collect();
    assert_eq!(used, [1, 1, 2, 1], "each decision names the policy version it ran under");
    // The policy survives a restart of the Guard (a new process over the same store).
    let cfg = g.guard.cfg().as_ref().clone();
    let again = geo_guard::engine::Guard::new(
        geo_guard::config::Config { listen: "127.0.0.1:0".into(), admin_listen: "127.0.0.1:0".into(), ..cfg },
        geo_guard::util::system_clock(),
        None,
    )
    .unwrap();
    assert_eq!(
        again.store.active().unwrap().unwrap().digest,
        v1d,
        "an older bundle file never rolls the stored policy back"
    );
}

/// An evaluator that blocks until released: a dispatch worker that stalls
/// between deciding and dispatching.
struct Gate {
    entered: Mutex<Sender<()>>,
    release: Mutex<Receiver<()>>,
}

impl Evaluator for Gate {
    fn evaluate(&self, b: &PolicyBundle, c: &CallCtx<'_>, a: &[Approval]) -> Vec<Eval> {
        if c.operation == "send" {
            let _ = self.entered.lock().unwrap().send(());
            let _ = self.release.lock().unwrap().recv_timeout(Duration::from_secs(5));
        }
        RuleEvaluator.evaluate(b, c, a)
    }
}

#[test]
fn a_stale_dispatch_worker_is_fenced_after_a_rollout_or_a_kill() {
    let d = double();
    let (entered_tx, entered_rx) = channel();
    let (release_tx, release_rx) = channel();
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    o.evaluator = Some(Arc::new(Gate { entered: Mutex::new(entered_tx), release: Mutex::new(release_rx) }));
    let g = Arc::new(start(o));
    let a = g.proxy.clone();
    let worker = std::thread::spawn(move || post(&a, "tok-py", "/v1/messages", &json!({"to": "a@shop.example"})));
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    // While that worker is deciding under generation 1, the operator rolls out policy 2.
    let v2 = bundle(BundleOpts { version: 2, ..Default::default() });
    assert_eq!(
        admin_post(&g, "/admin/policy", &json!({"bundle": String::from_utf8(v2.encode()).unwrap()})).status,
        200
    );
    release_tx.send(()).unwrap();
    let r = worker.join().unwrap();
    assert_eq!(r.status, 409, "{}", String::from_utf8_lossy(&r.body));
    assert!(String::from_utf8_lossy(&r.body).contains("policy changed while this call was being decided"));
    assert_eq!(effects(&d), 0, "the stale worker never dispatched");
    let dec = g.last();
    assert!(!dec.dispatched && dec.prevented);
    // The same for a kill switch engaged between decision and dispatch.
    let a = g.proxy.clone();
    let worker = std::thread::spawn(move || post(&a, "tok-py", "/v1/messages", &json!({"to": "a@shop.example"})));
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    admin_post(&g, "/admin/kill", &json!({"on": true, "reason": "stop"}));
    release_tx.send(()).unwrap();
    let r = worker.join().unwrap();
    assert!(r.status == 409 || r.status == 503, "{}", r.status);
    assert_eq!(effects(&d), 0);
}

#[test]
fn a_stale_enforce_file_cannot_make_a_shadow_only_policy_enforce() {
    let d = double();
    // A shadow Guard: production-reviewed v1, then a rollout of v2 whose rules are only reviewed to guard_shadow.
    let g = start(Opts::new("shadow", &d, bundle(BundleOpts::default())));
    let v2 = bundle(BundleOpts { version: 2, state: ActivationState::GuardShadow, ..Default::default() });
    assert_eq!(
        admin_post(&g, "/admin/policy", &json!({"bundle": String::from_utf8(v2.encode()).unwrap()})).status,
        200
    );
    // The config is switched to enforce with a production bundle file that is not newer than the stored one:
    // the stale file changes nothing, so the policy that would run is shadow-reviewed and enforce refuses to start.
    let prod = bundle(BundleOpts { version: 2, ..Default::default() });
    let file = g.dir.join("prod-v2.json");
    std::fs::write(&file, prod.encode()).unwrap();
    let cfg = geo_guard::config::Config {
        mode: "enforce".into(),
        bundle: file,
        bundle_digest: None,
        listen: "127.0.0.1:0".into(),
        admin_listen: "127.0.0.1:0".into(),
        ..g.guard.cfg().as_ref().clone()
    };
    let err = geo_guard::engine::Guard::new(cfg, geo_guard::util::system_clock(), None).err().unwrap();
    assert!(err.contains("reviewed only to guard_shadow"), "{err}");
    // A newer production bundle does roll out and may enforce.
    let prod3 = bundle(BundleOpts { version: 3, ..Default::default() });
    let file = g.dir.join("prod-v3.json");
    std::fs::write(&file, prod3.encode()).unwrap();
    let cfg = geo_guard::config::Config {
        mode: "enforce".into(),
        bundle: file,
        bundle_digest: None,
        listen: "127.0.0.1:0".into(),
        admin_listen: "127.0.0.1:0".into(),
        ..g.guard.cfg().as_ref().clone()
    };
    assert!(geo_guard::engine::Guard::new(cfg, geo_guard::util::system_clock(), None).is_ok());
}
