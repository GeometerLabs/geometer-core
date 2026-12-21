//! Guard on a real licence lease (plan B13, ADR-0062 and ADR-0070), over real sockets: the wind-down refuses new work
//! with its own reason (`subscription_suspended`, a 402, not a policy denial) and lets refunds, cancellations and reads
//! through; the final stop also refuses a send, except to the owner's number; with no good lease, or a lease that does
//! not list the shop, the shop has no licence and everything but refunds, cancellations, reads and a send to the owner is
//! refused; a lease that runs out winds the shop down and an extension pushes that out; a clock set back is judged no
//! earlier than the newest issue time taken; an older lease played back, a broken one or one for another deployment
//! changes nothing; the files are read again when they change, with no restart; and every refusal is in the decision
//! record and the evidence ledger. A release's own rules (the block required) are `tests/licence_required.rs`.
//!
//! The leases are signed with RFC 8032's published test key, which must be built in through the same variable a
//! release build sets (`tests/harness/licence.rs` has the helpers):
//!
//! ```text
//! GEO_GUARD_LICENCE_KEYS=$PWD/adapters/boundaries/guard/tests/fixtures/licence-test-key.txt \
//!   cargo test -p geo-guard --test licence
//! ```

mod harness;

use geo_contracts::*;
use geo_guard::licence;
use harness::licence::*;
use harness::*;
use serde_json::{Value as J, json};
use std::path::PathBuf;

#[test]
fn the_wind_down_refuses_new_work_with_its_own_reason_and_lets_refunds_cancellations_and_reads_through() {
    let files = Files::new();
    files.lease(&lease(10, NOW_S - 3600, vec![shop("glow-salon", "wind_down", NOW_S - DAY)]));
    let s = open("enforce", files, "glow-salon");
    let before = effects(&s.double);

    let r = link(&s);
    assert!(suspended(&r), "{} {}", r.status, String::from_utf8_lossy(&r.body));
    assert_eq!(body(&r)["guard"]["detail"]["state"], "wind_down");
    assert_eq!(body(&r)["guard"]["detail"]["lease_serial"], "10");
    assert_eq!(effects(&s.double), before, "nothing reached the provider");
    let d = s.g.last();
    assert_eq!((d.outcome, d.dispatched, d.prevented), (GuardOutcome::Deny, false, true));
    assert!(d.reasons[0].starts_with("subscription_suspended:"), "{:?}", d.reasons);
    assert!(d.evaluations.is_empty(), "refused before any rule was asked: not a policy denial");

    // Money owed to a customer, a cancellation, a read, and (in the wind-down) a message all go through.
    let r = refund_call(&s, 1);
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(effects(&s.double), before + 1);
    let r = post(&s.g.proxy, "tok-py", "/v1/links/l-1/cancel", &json!({}));
    assert!(!suspended(&r) && r.status != 402);
    let r = send(&s.g.proxy, "GET", "/v1/refunds?order_id=o-1", &[("Authorization", "Bearer tok-py")], None).unwrap();
    assert_eq!(r.status, 200);
    let r = send_to(&s, "911234567890");
    assert_eq!(r.status, 200, "a send is refused only in the final stop");
    // The policy still decides everything else: a refund above its threshold is still held.
    let r = post(&s.g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "80.00", "r-big"));
    assert_eq!(r.status, 202, "a licence never widens a limit");

    // The evidence ledger has the refusal, the lease taken and the state.
    let l = s.g.ledger();
    let p = geo_evidence::export::pack(&l, &geo_evidence::Access::Operator, TENANT, &Default::default()).unwrap();
    let all = String::from_utf8(p.encode()).unwrap();
    for want in [
        "subscription_suspended: the licence for shop glow-salon is in its wind-down",
        "control:licence_lease_taken",
        "control:licence_state",
    ] {
        assert!(all.contains(want), "{want} is not in the evidence");
    }
    // The Guard stays ready: refunds must still work.
    assert!(s.g.guard.tripwire_failure().is_none());
}

#[test]
fn the_final_stop_also_refuses_a_send_except_to_the_owners_number() {
    let files = Files::new();
    files.lease(&lease(10, NOW_S - 3600, vec![shop("glow-salon", "stopped", NOW_S - 40 * DAY)]));
    let s = open("enforce", files, "glow-salon");
    let before = effects(&s.double);
    assert!(suspended(&link(&s)));
    let r = send_to(&s, "911234567890");
    assert!(suspended(&r), "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(body(&r)["guard"]["detail"]["state"], "stopped");
    assert_eq!(effects(&s.double), before);
    // The owner's number, however it is written.
    for (i, to) in [OWNER, "+91 98765 43210", "+919876543210"].iter().enumerate() {
        let r = send_to(&s, to);
        assert_eq!(r.status, 200, "{to}: {}", String::from_utf8_lossy(&r.body));
        assert_eq!(effects(&s.double), before + 1 + i);
    }
    // Refunds still go through in the stop.
    assert_eq!(refund_call(&s, 2).status, 200);
    // Over MCP, the same refusal in the tool's error.
    let call = |name: &str, args: J| {
        post(
            &s.g.proxy,
            "tok-py",
            "/mcp",
            &json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": name, "arguments": args}}),
        )
    };
    let r = call("send_email", json!({"to": "911234567890"}));
    let b = body(&r);
    assert_eq!(r.status, 200);
    assert_eq!(b["result"]["isError"], true);
    assert_eq!(b["result"]["structuredContent"]["guard"]["code"], "subscription_suspended");
    let r = call("create_payment_link", json!({"amount": 1}));
    assert_eq!(body(&r)["result"]["structuredContent"]["guard"]["reason_code"], "subscription_suspended");
}

#[test]
fn no_lease_and_a_shop_the_lease_does_not_list_have_no_licence_and_only_what_is_owed_goes_through() {
    let s = open("enforce", Files::new(), "glow-salon");
    let before = effects(&s.double);
    let r = link(&s);
    assert!(suspended(&r), "{} {}", r.status, String::from_utf8_lossy(&r.body));
    let detail = &body(&r)["guard"]["detail"];
    assert_eq!((detail["state"].as_str(), detail["operation"].as_str()), (Some("no_licence"), Some("create_link")));
    assert!(body(&r)["guard"]["reason"].as_str().unwrap().contains("has no licence on this server"), "{}", body(&r));
    // Not only the wind-down's list: a send to a customer is refused too. The owner's number, a refund, a cancellation
    // and a read go through.
    assert!(suspended(&send_to(&s, "911234567890")));
    assert_eq!(effects(&s.double), before, "nothing reached the provider");
    assert_eq!(send_to(&s, OWNER).status, 200, "the owner's number: the relay asking about a held refund");
    assert_eq!(refund_call(&s, 1).status, 200, "money owed to a customer");
    assert!(!suspended(&post(&s.g.proxy, "tok-py", "/v1/links/l-1/cancel", &json!({}))));
    let r = send(&s.g.proxy, "GET", "/v1/refunds?order_id=o-1", &[("Authorization", "Bearer tok-py")], None).unwrap();
    assert_eq!(r.status, 200);
    let v = status_of(&s);
    assert_eq!(
        (v["configured"].as_bool(), v["listed"].as_bool(), v["licensed"].as_bool()),
        (Some(true), Some(false), Some(false))
    );
    assert_eq!(
        (v["state"].as_str(), v["takes_new_work"].as_bool(), v["build"].as_str()),
        (Some("no_licence"), Some(false), Some("test"))
    );
    assert_eq!(v["refuses_now"], json!(["*"]));
    assert!(v["note"].as_str().unwrap().contains("no good lease for this server has been read"), "{v}");
    // The Guard stays ready: refunds must still work.
    assert!(s.g.guard.tripwire_failure().is_none());

    // A good lease for this server that lists other shops only: still no licence for this one.
    s.files.lease(&lease(10, NOW_S - 3600, vec![shop("chai-point", "active", NOW_S + 40 * DAY)]));
    assert!(s.g.guard.refresh_licence());
    assert!(suspended(&link(&s)));
    let v = status_of(&s);
    assert_eq!(v["lease"]["serial"], 10);
    assert!(v["note"].as_str().unwrap().contains("does not list this shop"), "{v}");
    // A newer lease that lists it: in order at once, no restart.
    s.files.lease(&lease(
        11,
        NOW_S - 60,
        vec![shop("chai-point", "active", NOW_S + 40 * DAY), shop("glow-salon", "active", NOW_S + 40 * DAY)],
    ));
    assert!(s.g.guard.refresh_licence());
    assert!(!suspended(&link(&s)));
    assert_eq!(status_of(&s)["licensed"], true);

    // Every no-licence refusal is in the evidence, with its own state.
    let l = s.g.ledger();
    let p = geo_evidence::export::pack(&l, &geo_evidence::Access::Operator, TENANT, &Default::default()).unwrap();
    let all = String::from_utf8(p.encode()).unwrap();
    assert!(all.contains("subscription_suspended: shop glow-salon has no licence on this server"));
    assert!(all.contains("no_licence"));
}

#[test]
fn a_lease_signed_by_a_key_not_built_in_is_never_taken_so_the_shop_has_no_licence() {
    // A builder who signs their own lease (RFC 8032's TEST 2 key, say): Guard checks only with the keys built into it.
    let files = Files::new();
    files.lease(&lease_signed_by(&OTHER_SEED, 10, NOW_S - 3600, vec![shop("glow-salon", "active", NOW_S + 40 * DAY)]));
    let s = open("enforce", files, "glow-salon");
    assert!(suspended(&link(&s)));
    let v = status_of(&s);
    assert!(v["lease"].is_null(), "{v}");
    assert!(v["not_taken"].to_string().contains("unknown_key"), "{v}");
    assert_eq!(v["state"], "no_licence");
}

#[test]
fn a_lease_that_runs_out_winds_the_shop_down_never_stops_it_and_an_extension_pushes_it_out() {
    let files = Files::new();
    files.lease(&lease(10, NOW_S - 3600, vec![shop("glow-salon", "active", NOW_S + 60)]));
    let s = open("enforce", files, "glow-salon");
    assert!(!suspended(&link(&s)), "inside its cover");
    s.g.advance(60_000);
    let r = link(&s);
    assert!(suspended(&r), "at its expiry the shop winds down");
    assert_eq!(body(&r)["guard"]["detail"]["state"], "wind_down");
    // Years later, dates alone still never make the final stop: a send to anyone is not refused.
    s.g.advance(3 * 365 * DAY * 1000);
    assert_eq!(send_to(&s, "911234567890").status, 200);
    assert_eq!(status_of(&s)["state"], "wind_down");
    // An emergency extension that covers this deployment pushes the expiry out.
    let now = s.g.now() / 1000;
    s.files.extension("a.gx1", &extension(now - 10, now + DAY, &["*"]));
    assert!(s.g.guard.refresh_licence());
    assert!(!suspended(&link(&s)));
    assert_eq!(status_of(&s)["extension_until"], now + DAY);
    // One for another deployment does not.
    s.files.extension("a.gx1", &extension(now - 10, now + DAY, &["other-vps"]));
    assert!(s.g.guard.refresh_licence());
    assert!(suspended(&link(&s)));
    assert!(status_of(&s)["not_taken"].to_string().contains("does not name this deployment"));
}

#[test]
fn an_extension_never_lifts_a_stated_wind_down() {
    let files = Files::new();
    files.lease(&lease(10, NOW_S - 3600, vec![shop("glow-salon", "wind_down", NOW_S - DAY)]));
    files.extension("e.gx1", &extension(NOW_S - 10, NOW_S + 20 * DAY, &["acme-vps-1"]));
    let s = open("enforce", files, "glow-salon");
    assert!(suspended(&link(&s)));
    assert_eq!(status_of(&s)["extensions"], 1);
}

#[test]
fn a_clock_set_back_is_judged_no_earlier_than_the_newest_issue_time_taken() {
    let files = Files::new();
    // Active, covered until an hour from the Guard's clock; but the bundle has already taken a lease signed two hours on.
    files.lease(&lease(10, NOW_S - 3600, vec![shop("glow-salon", "active", NOW_S + 3600)]));
    files.seen(NOW_S + 7200);
    let s = open("enforce", files, "glow-salon");
    assert!(suspended(&link(&s)), "the clock is behind what was already seen");
    let v = status_of(&s);
    assert_eq!((v["judged_at"].as_u64(), v["newest_issued_at"].as_u64()), (Some(NOW_S + 7200), Some(NOW_S + 7200)));
    // A seen.json moved back afterwards never lowers the floor while Guard runs.
    s.files.seen(0);
    assert!(s.g.guard.refresh_licence());
    assert!(suspended(&link(&s)));
    // Fleet's own good lease restores the shop at once (serial up, issued no earlier, covered further out).
    s.files.lease(&lease(11, NOW_S + 7300, vec![shop("glow-salon", "active", NOW_S + 40 * DAY)]));
    assert!(s.g.guard.refresh_licence());
    assert!(!suspended(&link(&s)));
}

#[test]
fn an_older_lease_played_back_a_broken_one_or_one_for_another_deployment_changes_nothing() {
    let files = Files::new();
    files.lease(&lease(10, NOW_S - 3600, vec![shop("glow-salon", "wind_down", NOW_S - DAY)]));
    let s = open("enforce", files, "glow-salon");
    assert!(suspended(&link(&s)));
    let not_taken = |s: &Shop| status_of(s)["not_taken"].to_string();

    // An older lease that said active, played back.
    s.files.lease(&lease(9, NOW_S - 7200, vec![shop("glow-salon", "active", NOW_S + 40 * DAY)]));
    assert!(s.g.guard.refresh_licence());
    assert!(suspended(&link(&s)));
    assert!(not_taken(&s).contains("played back"), "{}", not_taken(&s));
    // A higher serial signed earlier than the one kept: also not taken.
    s.files.lease(&lease(12, NOW_S - 7200, vec![shop("glow-salon", "active", NOW_S + 40 * DAY)]));
    assert!(s.g.guard.refresh_licence());
    assert!(suspended(&link(&s)));
    // A changed character.
    let good = lease(13, NOW_S, vec![shop("glow-salon", "active", NOW_S + 40 * DAY)]);
    let mut bad = good.clone().into_bytes();
    let i = bad.len() - 5;
    bad[i] = if bad[i] == b'A' { b'B' } else { b'A' };
    s.files.lease(&String::from_utf8(bad).unwrap());
    assert!(s.g.guard.refresh_licence());
    assert!(suspended(&link(&s)));
    assert!(not_taken(&s).contains("bad_signature"), "{}", not_taken(&s));
    // A good lease for another server.
    s.files.lease(&lease_for("other-vps", 14, NOW_S, vec![shop("glow-salon", "active", NOW_S + 40 * DAY)]));
    assert!(s.g.guard.refresh_licence());
    assert!(suspended(&link(&s)));
    assert!(not_taken(&s).contains("not this one"), "{}", not_taken(&s));
    // The file deleted: the lease taken stays in force.
    std::fs::remove_file(s.files.lease_file()).unwrap();
    assert!(s.g.guard.refresh_licence());
    assert!(suspended(&link(&s)));
    assert!(not_taken(&s).contains("missing"), "{}", not_taken(&s));
    // The good one, newer: restored at once.
    s.files.lease(&good);
    assert!(s.g.guard.refresh_licence());
    assert!(!suspended(&link(&s)));
    assert_eq!(status_of(&s)["lease"]["serial"], 13);
    // The same files again change nothing.
    assert!(!s.g.guard.refresh_licence());
}

#[test]
fn the_files_are_read_again_when_they_change_with_no_restart() {
    let files = Files::new();
    files.lease(&lease(10, NOW_S - 3600, vec![shop("glow-salon", "active", NOW_S + 40 * DAY)]));
    let s = open("enforce", files, "glow-salon");
    assert!(!suspended(&link(&s)));
    // The watcher (started with the server) picks the new lease up by itself.
    s.files.lease(&lease(11, NOW_S - 60, vec![shop("glow-salon", "wind_down", NOW_S - DAY)]));
    let mut seen = J::Null;
    for _ in 0..100 {
        seen = status_of(&s)["lease"]["serial"].clone();
        if seen == 11 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(seen, 11, "the watcher took the new lease");
    assert!(suspended(&link(&s)));
}

#[test]
fn watching_records_a_would_refuse_and_sends_the_call() {
    let files = Files::new();
    files.lease(&lease(10, NOW_S - 3600, vec![shop("glow-salon", "stopped", NOW_S - 40 * DAY)]));
    let s = open("shadow", files, "glow-salon");
    let before = effects(&s.double);
    let r = send_to(&s, "911234567890");
    assert_eq!(r.status, 200, "watching: the call is sent");
    assert_eq!(effects(&s.double), before + 1);
    let d = s.g.last();
    assert_eq!((d.outcome, d.enforced, d.prevented), (GuardOutcome::Deny, false, false));
    assert!(d.reasons[0].starts_with("subscription_suspended:"), "{:?}", d.reasons);
}

#[test]
fn the_tripwires_check_the_licence_and_the_status_shows_what_guard_sees() {
    let files = Files::new();
    files.lease(&lease(10, NOW_S - 3600, vec![shop("glow-salon", "wind_down", NOW_S - DAY)]));
    let s = open("enforce", files, "glow-salon");
    // The policy's own tripwire (one hold) and the licence's: create_link in the wind-down and in the stop, and a send
    // to a number that is not the owner's in the stop.
    let t = s.g.guard.tripwire_status();
    assert_eq!((t["ok"].as_bool(), t["passed"].as_u64()), (Some(true), Some(4)), "{t}");
    // A licence list that would refuse nothing in the wind-down fails its tripwire (the configuration refuses such a
    // list; this is the check behind it).
    let mut lc = s.files.block("glow-salon");
    lc.wind_down_refuses = vec!["refund".into()];
    lc.stopped_refuses = vec![];
    let r = geo_guard::selfcheck::run_licence(&shop_bundle(), false, &lc);
    assert_eq!((r.passed, r.failed.len()), (0, 2), "{:?}", r.failed);
    assert_eq!(
        (r.failed[0].kind, r.failed[1].reason.as_str()),
        ("licence", "the licence check let it through in the final stop")
    );
    // An operation no route reaches is not tested.
    lc.wind_down_refuses = vec!["insert".into()];
    assert_eq!(geo_guard::selfcheck::run_licence(&shop_bundle(), false, &lc).total(), 0);

    let st = admin_get(&s.g, "/admin/status");
    let v = &st["licence"];
    assert_eq!(v["state"], "wind_down");
    assert_eq!(v["takes_new_work"], false);
    assert_eq!(v["refuses_now"], json!(["create_link"]));
    assert_eq!(v["shop_entry"]["id"], "glow-salon");
    assert_eq!(v["keys"], json!([{"kid": licence::TEST_KID, "test_key": true}]));
    assert_eq!(v["keys_from"], "GEO_GUARD_LICENCE_KEYS");
    assert!(st["health"]["warnings"].to_string().contains("test key"), "{}", st["health"]["warnings"]);
    assert_eq!(st["kill_switch"]["on"], false, "a wind-down is not the kill switch");
}

#[test]
fn a_reload_applies_a_changed_licence_block_at_once() {
    let files = Files::new();
    files.lease(&lease(
        10,
        NOW_S - 3600,
        vec![shop("chai-point", "active", NOW_S + 40 * DAY), shop("glow-salon", "wind_down", NOW_S - DAY)],
    ));
    let s = open("enforce", files, "glow-salon");
    assert!(suspended(&link(&s)));
    let mut next = (*s.g.guard.cfg()).clone();
    next.licence = Some(s.files.block("chai-point"));
    let report = s.g.guard.reload(&next).unwrap();
    assert!(report.applied.iter().any(|a| a == "licence changed"), "{:?}", report.applied);
    assert!(!suspended(&link(&s)));
    // And with no block, nothing is checked.
    next.licence = None;
    s.g.guard.reload(&next).unwrap();
    assert!(!suspended(&link(&s)));
    assert_eq!(status_of(&s)["configured"], false);
}

#[test]
fn fleets_own_vector_lease_is_taken_as_signed() {
    // The good lease from fleet's vectors, byte for byte: chai-point active, glow-salon wound down, spa-one stopped.
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../apps/fleet/test/fixtures/licence-vectors.json");
    let v: J = serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap();
    let token = v["valid"][0]["token"].as_str().unwrap().to_string();
    for (shop_id, want) in [("glow-salon", "wind_down"), ("spa-one", "stopped"), ("chai-point", "wind_down")] {
        let files = Files::new();
        files.lease(&token);
        let s = open("enforce", files, shop_id);
        // The harness clock (15 January 2027) is past chai-point's cover (7 January), so it has wound down by date.
        assert_eq!(status_of(&s)["state"], want, "{shop_id}");
        assert!(suspended(&link(&s)), "{shop_id}");
    }
}
