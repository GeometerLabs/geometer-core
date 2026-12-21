//! A release's licence rules (plan decision 39, ADR-0070), over real sockets: a Guard that serves a shop refuses to start
//! without the `[licence]` block, and a rollout or a reload that would leave it without one is refused; the model Guard
//! (a policy that serves only `chat`) runs without one; a lease signed by a key that is not built in is never taken; a
//! lease signed with the built-in key is; and a lease that has run out is the wind-down exactly as before.
//!
//! A release is a build with fleet's production keys, which no test can sign with. These tests run a release's rules on
//! the test key through the `test-hooks` override (`GEO_GUARD_TEST_LICENCE_BUILD=production`), which a shipped binary
//! does not have. So the test key must be built in too:
//!
//! ```text
//! GEO_GUARD_LICENCE_KEYS=$PWD/adapters/boundaries/guard/tests/fixtures/licence-test-key.txt \
//!   cargo test -p geo-guard --features test-hooks --test licence_required
//! ```

mod harness;

use geo_contracts::*;
use geo_guard::licence::{self, Build};
use geo_rules::{binding, guard as policy};
use harness::licence::*;
use harness::*;
use serde_json::json;

/// Every test in this binary judges as a release. Set once, before any Guard of this process starts (each test calls
/// this first), so no thread reads the variable while it is written.
fn release() {
    need_test_key();
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: inside the Once, before any Guard (and so any other thread of these tests' own) reads the environment.
    ONCE.call_once(|| unsafe { std::env::set_var("GEO_GUARD_TEST_LICENCE_BUILD", "production") });
    assert_eq!(licence::build(), Build::Production);
}

/// The model Guard's policy: one route per model endpoint, all `chat`.
fn model_bundle() -> PolicyBundle {
    let rule = binding::version(
        Id::new("model-pin").unwrap(),
        RuleBody::ArgumentAllowlist {
            tool: tool(),
            operation: "chat".into(),
            field: "model".into(),
            allowed_suffixes: vec!["gpt-4o-mini".into()],
        },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    );
    policy::build(policy::BundleSpec {
        tenant: Id::new(TENANT).unwrap(),
        name: Id::new("model").unwrap(),
        version: 1,
        valid_until_ms: None,
        eval_timeout_ms: 2_000,
        approval_ttl_seconds: 900,
        routes: vec![GuardRoute {
            kind: RouteKind::Rest,
            method: Some("POST".into()),
            path: "/v1/chat/completions".into(),
            operation: "chat".into(),
        }],
        rules: vec![(rule.clone(), Some(reviewed(&rule, ActivationState::Production)))],
        limits: vec![],
        intents: vec![],
        fail_policy: vec![],
    })
    .unwrap()
}

#[test]
fn a_release_refuses_to_start_a_shops_guard_without_the_licence_block_and_says_how_to_pair() {
    release();
    let double = double();
    let e = try_start(Opts::new("enforce", &double, shop_bundle())).err().expect("refused");
    assert!(e.contains("guard.toml has no [licence] block"), "{e}");
    assert!(e.contains("Pair the server with Geometer (the install command does it"), "{e}");
    // Watching (shadow) is no way round it: the block is needed in either mode.
    let e = try_start(Opts::new("shadow", &double, shop_bundle())).err().expect("refused");
    assert!(e.contains("no [licence] block"), "{e}");
    // The same words from the one function every loader shares, so `verify-bundle --config` says it too.
    let refused = geo_guard::selfcheck::check_bundle_for(&shop_bundle(), TENANT, "payments", true, false).unwrap_err();
    assert!(refused.contains("no [licence] block"), "{refused}");
    assert!(geo_guard::selfcheck::check_bundle_for(&shop_bundle(), TENANT, "payments", true, true).is_ok());
}

#[test]
fn the_model_guard_serves_the_whole_server_and_runs_without_a_block() {
    release();
    assert!(licence::serves_only_chat(&model_bundle()));
    assert!(!licence::serves_only_chat(&shop_bundle()));
    let double = double();
    let g = start(Opts::new("enforce", &double, model_bundle()));
    assert_eq!(admin_get(&g, "/admin/licence")["configured"], false);
    assert_eq!(admin_get(&g, "/admin/licence")["build"], "production");
    // A shop's policy rolled out to it would serve a shop with no block: refused, and the model policy stays.
    let bytes = shop_bundle().encode();
    let e = g.guard.load_bundle_bytes(&bytes, "rollout", None, false).unwrap_err();
    assert!(e.contains("no [licence] block"), "{e}");
    assert_eq!(g.guard.store.active().unwrap().unwrap().bundle.name.as_str(), "model");
}

#[test]
fn a_reload_that_drops_the_block_is_refused_with_nothing_applied() {
    release();
    let files = Files::new();
    files.lease(&lease(10, NOW_S - 3600, vec![shop("glow-salon", "active", NOW_S + 40 * DAY)]));
    let s = open("enforce", files, "glow-salon");
    let mut next = (*s.g.guard.cfg()).clone();
    next.licence = None;
    let e = s.g.guard.reload(&next).unwrap_err();
    assert!(e.starts_with("the reload changes nothing:") && e.contains("no [licence] block"), "{e}");
    assert!(s.g.guard.cfg().licence.is_some(), "the running configuration keeps its block");
    assert_eq!(status_of(&s)["licensed"], true);
}

#[test]
fn only_a_lease_signed_with_a_built_in_key_is_taken() {
    release();
    // A builder's own key: refused as an unknown key, so the shop has no licence.
    let files = Files::new();
    files.lease(&lease_signed_by(&OTHER_SEED, 10, NOW_S - 3600, vec![shop("glow-salon", "active", NOW_S + 40 * DAY)]));
    let s = open("enforce", files, "glow-salon");
    assert!(suspended(&link(&s)));
    assert!(status_of(&s)["not_taken"].to_string().contains("unknown_key"));
    // The built-in key's lease, in place of it: taken at once, and new work goes.
    s.files.lease(&lease(11, NOW_S - 60, vec![shop("glow-salon", "active", NOW_S + 40 * DAY)]));
    assert!(s.g.guard.refresh_licence());
    assert!(!suspended(&link(&s)));
    let v = status_of(&s);
    assert_eq!(
        (v["lease"]["serial"].as_u64(), v["state"].as_str(), v["build"].as_str()),
        (Some(11), Some("active"), Some("production"))
    );
}

#[test]
fn a_lease_that_has_run_out_is_still_the_gentle_wind_down() {
    release();
    let files = Files::new();
    files.lease(&lease(10, NOW_S - 3600, vec![shop("glow-salon", "active", NOW_S + 60)]));
    let s = open("enforce", files, "glow-salon");
    assert!(!suspended(&link(&s)), "inside its cover");
    s.g.advance(60_000);
    let r = link(&s);
    assert!(suspended(&r));
    assert_eq!(body(&r)["guard"]["detail"]["state"], "wind_down", "the wind-down, not no licence");
    // Only the wind-down's list: a send to a customer still goes, as before ADR-0070.
    assert_eq!(send_to(&s, "911234567890").status, 200);
    assert_eq!(refund_call(&s, 1).status, 200);
    assert_eq!(status_of(&s)["refuses_now"], json!(["create_link"]));
}

#[test]
fn a_release_with_no_lease_file_starts_and_refuses_new_work_but_not_what_is_owed() {
    release();
    // A server whose lease file is missing (before its first lease, or lost) is never stuck: Guard starts, money owed goes.
    let s = open("enforce", Files::new(), "glow-salon");
    assert!(suspended(&link(&s)));
    assert_eq!(refund_call(&s, 1).status, 200);
    assert!(s.g.guard.tripwire_failure().is_none(), "ready: refunds must still work");
}
