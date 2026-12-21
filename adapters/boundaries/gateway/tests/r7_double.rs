//! The recording double's R7 features, in process: a provider-enforced claim
//! (compare-and-set, refused with 409 and no effect), resources that expire on
//! a virtual clock only when the host expires them, dispatch-time readings in
//! the ledger, an opt-in fencing check, and reset restoring the fresh state.

use geo_gateway::double::recording::{Double, parse_spec};
use geo_gateway::http::{Request, Response};
use serde_json::{Value as J, json};

fn spec() -> Double {
    Double::new(
        parse_spec(
            &json!({
                "tool": "jobs",
                "account": "acct-jobs-1",
                "operations": [
                    {"name": "claim", "method": "POST", "path": "/orders/{order_id}/claim", "effect": true,
                     "updates": "orders", "requires_absent": ["claimed_by"]},
                    {"name": "acquire", "method": "POST", "path": "/leases/{lease}/acquire", "effect": true,
                     "updates": "leases", "requires_absent": ["holder"],
                     "expires": {"after": 30, "unset": ["holder", "token"]}},
                    {"name": "work", "method": "POST", "path": "/leases/{lease}/work", "effect": true,
                     "creates": "work", "enforce_if": "fence",
                     "guards": [{"reading": "holds_lease", "collection": "leases", "id_arg": "lease",
                                 "require": {"token": "${args.token}"}}]},
                    {"name": "get_approval", "method": "GET", "path": "/approvals/{approval}", "gets": "approvals"},
                    {"name": "payout", "method": "POST", "path": "/payouts", "effect": true, "creates": "payouts",
                     "enforce_if": "fence",
                     "guards": [{"reading": "approval_valid", "collection": "approvals", "id_arg": "approval",
                                 "require": {"status": "valid"}}]}
                ],
                "collections": {
                    "orders": [{"id": "o-1"}],
                    "leases": [{"id": "job-lock"}],
                    "approvals": [{"id": "ap-1", "status": "valid"}]
                },
                "seed_expiry": {"approvals": {"after": 300, "set": {"status": "expired"}}}
            })
            .to_string(),
        )
        .unwrap(),
    )
}

fn send(d: &Double, method: &str, path: &str, body: Option<J>) -> Response {
    d.handle(&Request {
        method: method.into(),
        path: path.into(),
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: body.map(|b| b.to_string().into_bytes()).unwrap_or_default(),
    })
}

fn json_of(r: &Response) -> J {
    serde_json::from_slice(&r.body).unwrap()
}

fn ledger(d: &Double) -> Vec<J> {
    json_of(&send(d, "GET", "/__geo/ledger", None))["effects"].as_array().unwrap().clone()
}

fn timers(d: &Double) -> J {
    json_of(&send(d, "GET", "/__geo/timers", None))
}

#[test]
fn a_claim_is_a_compare_and_set_the_double_enforces() {
    let d = spec();
    let first = send(&d, "POST", "/orders/o-1/claim", Some(json!({"claimed_by": "refund"})));
    assert_eq!(first.status, 200, "{first:?}");
    let second = send(&d, "POST", "/orders/o-1/claim", Some(json!({"claimed_by": "ship"})));
    assert_eq!(second.status, 409);
    assert!(json_of(&second)["message"].as_str().unwrap().contains("claimed_by"));
    // The refused claim is no effect and did not overwrite the winner.
    let l = ledger(&d);
    assert_eq!(l.len(), 1);
    assert_eq!(l[0]["args"]["claimed_by"], "refund");
    assert_eq!(json_of(&send(&d, "GET", "/__geo/state", None))["collections"]["orders"][0]["claimed_by"], "refund");
    // The request log still shows the refusal.
    let log = json_of(&send(&d, "GET", "/__geo/requests", None))["requests"].as_array().unwrap().clone();
    assert_eq!(log.iter().map(|r| r["status"].as_u64().unwrap()).collect::<Vec<_>>(), [200, 409]);
}

#[test]
fn resources_expire_only_when_the_host_expires_them() {
    let d = spec();
    let fresh = json_of(&send(&d, "GET", "/__geo/digest", None))["digest"].clone();
    // The seeded approval is armed at reset; no time passes by itself.
    let t = timers(&d);
    assert_eq!((t["now"].as_u64(), t["timers"].as_array().unwrap().len()), (Some(0), 1));
    assert_eq!(t["timers"][0]["timer"], "approvals/ap-1");
    assert_eq!(t["timers"][0]["deadline"], 300);
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(json_of(&send(&d, "GET", "/approvals/ap-1", None))["status"], "valid");
    // Unfenced payout, valid approval: the reading and the clock are in the ledger.
    let ok = send(&d, "POST", "/payouts", Some(json!({"payout_id": "p-1", "approval": "ap-1"})));
    assert_eq!(ok.status, 201, "{ok:?}");
    assert_eq!(ledger(&d)[0]["readings"], json!({"approval_valid": true, "clock": 0}));
    // The host expires it: fields are written and the clock moves to the deadline.
    let e = send(&d, "POST", "/__geo/expire", Some(json!({"timer": "approvals/ap-1"})));
    assert_eq!((e.status, json_of(&e)["now"].as_u64()), (200, Some(300)));
    assert_eq!(json_of(&send(&d, "GET", "/approvals/ap-1", None))["status"], "expired");
    assert_eq!(timers(&d)["timers"].as_array().unwrap().len(), 0);
    assert_eq!(send(&d, "POST", "/__geo/expire", Some(json!({"timer": "approvals/ap-1"}))).status, 404);
    // Unfenced payout with the expired approval is accepted, and the ledger says it was invalid.
    let late = send(&d, "POST", "/payouts", Some(json!({"payout_id": "p-2", "approval": "ap-1"})));
    assert_eq!(late.status, 201);
    assert_eq!(ledger(&d)[1]["readings"], json!({"approval_valid": false, "clock": 300}));
    // Fenced: refused with 409 and no effect (nothing added to the ledger).
    let fenced = send(&d, "POST", "/payouts", Some(json!({"payout_id": "p-3", "approval": "ap-1", "fence": true})));
    assert_eq!(fenced.status, 409);
    assert_eq!(ledger(&d).len(), 2);
    // Reset restores the fresh state: clock, armed timer and digest.
    send(&d, "POST", "/__geo/reset", None);
    assert_eq!(json_of(&send(&d, "GET", "/__geo/digest", None))["digest"], fresh);
    assert_eq!(timers(&d)["timers"][0]["deadline"], 300);
}

#[test]
fn a_lease_is_armed_by_its_acquire_and_a_stale_write_is_read_as_such() {
    let d = spec();
    assert_eq!(timers(&d)["timers"].as_array().unwrap().len(), 1, "only the seeded approval");
    let a = send(&d, "POST", "/leases/job-lock/acquire", Some(json!({"holder": "w1", "token": 1})));
    assert_eq!(a.status, 200, "{a:?}");
    assert_eq!(send(&d, "POST", "/leases/job-lock/acquire", Some(json!({"holder": "w2", "token": 2}))).status, 409);
    let t = timers(&d);
    let lease = t["timers"].as_array().unwrap().iter().find(|x| x["timer"] == "leases/job-lock").unwrap().clone();
    assert_eq!(lease["deadline"], 30);
    // w1 works while it holds the lease.
    assert_eq!(send(&d, "POST", "/leases/job-lock/work", Some(json!({"token": 1}))).status, 201);
    // The lease expires; w2 acquires; w1's write is stale.
    send(&d, "POST", "/__geo/expire", Some(json!({"timer": "leases/job-lock"})));
    assert_eq!(send(&d, "POST", "/leases/job-lock/acquire", Some(json!({"holder": "w2", "token": 2}))).status, 200);
    assert_eq!(send(&d, "POST", "/leases/job-lock/work", Some(json!({"token": 1, "fence": true}))).status, 409);
    assert_eq!(send(&d, "POST", "/leases/job-lock/work", Some(json!({"token": 1}))).status, 201);
    assert_eq!(send(&d, "POST", "/leases/job-lock/work", Some(json!({"token": 2, "fence": true}))).status, 201);
    let work: Vec<J> = ledger(&d).into_iter().filter(|e| e["operation"] == "work").collect();
    let reads: Vec<J> = work.iter().map(|e| e["readings"]["holds_lease"].clone()).collect();
    assert_eq!(reads, [json!(true), json!(false), json!(true)]);
    // Re-acquiring armed the lease's timer again, on the clock that had moved to 30.
    let lease =
        timers(&d)["timers"].as_array().unwrap().iter().find(|x| x["timer"] == "leases/job-lock").unwrap().clone();
    assert_eq!(lease["deadline"], 60);
}
