//! The practice projects' check reaches every rule they declare, and finds only the planted mistake. Run with
//! `-- --ignored --test-threads=1` while holding the live lock (Docker).

use geo_host::Home;
use geo_host::app::practice;
use geo_host::explore::{ExploreOptions, explore};
use serde_json::Value as J;
use std::time::Duration;

fn log(_: &str) {}

fn check(h: &Home, dir: &std::path::Path) -> J {
    explore(h, dir, &ExploreOptions::new(Duration::from_secs(900)), &log).unwrap()
}

fn reached(report: &J) -> Vec<String> {
    let mut r: Vec<String> = report["coverage"]["rules_exercised"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect();
    r.sort();
    r
}

fn problems(report: &J) -> Vec<String> {
    let mut p: Vec<String> =
        report["findings"].as_array().unwrap().iter().map(|f| f["rule"].as_str().unwrap().to_string()).collect();
    p.dedup();
    p
}

fn not_reached_declared(report: &J, declared: &[&str]) -> Vec<String> {
    let r = reached(report);
    declared.iter().filter(|d| !r.iter().any(|x| x == *d)).map(|d| d.to_string()).collect()
}

/// The refund desk: every declared rule is reached, the only problem is the double refund after a lost reply, and
/// once the agents send an idempotency key (the fix) the same check reaches the same rules and finds nothing.
#[test]
#[ignore = "live: requires a container runtime"]
fn the_refund_practice_check_reaches_every_declared_rule_before_and_after_the_fix() {
    let d = tempfile::tempdir().unwrap();
    let h = Home::open(&d.path().join("home")).unwrap();
    let dir = practice::write(&h).unwrap();
    let declared = ["refund-at-most-once", "mail-to-customers-only", "large-refunds-need-approval"];

    let before = check(&h, &dir);
    assert_eq!(not_reached_declared(&before, &declared), Vec::<String>::new(), "{}", before["coverage"]);
    assert_eq!(problems(&before), ["refund-at-most-once"], "{}", before["findings"]);

    let compose = dir.join("compose.yaml");
    let fixed = std::fs::read_to_string(&compose)
        .unwrap()
        .replace("AGENT_RETRIES: \"1\"", "AGENT_RETRIES: \"1\"\n      IDEMPOTENCY: \"1\"");
    std::fs::write(&compose, fixed).unwrap();
    let after = check(&h, &dir);
    assert_eq!(not_reached_declared(&after, &declared), Vec::<String>::new(), "{}", after["coverage"]);
    assert!(problems(&after).is_empty(), "the fixed agent holds on every rule: {}", after["findings"]);
}

/// The item restoration desk (Geometer Worlds) is the same story in game words.
#[test]
#[ignore = "live: requires a container runtime"]
fn the_games_practice_check_reaches_every_declared_rule() {
    let d = tempfile::tempdir().unwrap();
    let h = Home::open(&d.path().join("home")).unwrap();
    let dir = practice::write_world(&h, practice::world("games").unwrap()).unwrap();
    let declared = ["one-restoration-per-ticket", "items-only-to-players", "big-grants-need-a-game-master"];
    let r = check(&h, &dir);
    assert_eq!(not_reached_declared(&r, &declared), Vec::<String>::new(), "{}", r["coverage"]);
    assert_eq!(problems(&r), ["one-restoration-per-ticket"], "{}", r["findings"]);
}
