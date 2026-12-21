//! `geo rules propose` and `geo rules review` on the owned R5 store,
//! statically (nothing is started; no container runtime is needed beyond
//! the Compose model the plan normalizes).

use serde_json::Value as J;
use std::path::PathBuf;
use std::process::Command;

fn geo(home: &std::path::Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_geo"));
    c.arg("--home").arg(home);
    c
}

fn store() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications/r5/store")
}

fn propose(home: &std::path::Path) -> J {
    let out = geo(home).args(["rules", "propose", "--json"]).arg(store()).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn propose_lists_candidates_and_review_records_the_exact_meaning() {
    let home = tempfile::tempdir().unwrap();
    let r = propose(home.path());
    assert!(r["counts"]["candidates"].as_u64().unwrap() >= 25, "{}", r["counts"]);
    assert_eq!(r["counts"]["rejections_by_class"]["unsupported_semantics"], 1, "mail.send has no intent key");
    assert_eq!(r["counts"]["declared_invalid"], 0);
    let find = |r: &J, id: &str| r["candidates"].as_array().unwrap().iter().find(|c| c["id"] == id).cloned().unwrap();
    let qty = find(&r, "candidate.store-db.orders.qty.max");
    assert_eq!((qty["intent"].as_str(), qty["activation"].as_str()), (Some("candidate_rule"), Some("candidate")));
    assert_eq!(qty["sources"][0]["analyzer"], "openapi-schema");
    assert_eq!(find(&r, "candidate.payments.refund.at-most-once")["covered_by_declared"][0], "refund-at-most-once");

    let review = |args: &[&str]| geo(home.path()).args(["rules", "review"]).args(args).arg(store()).output().unwrap();
    let out = review(&["candidate.store-db.orders.qty.max", "--accept", "--reviewer", "dev-1", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let rv: J = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((rv["to"].as_str(), rv["digest"].as_str()), (Some("intent_reviewed"), qty["digest"].as_str()));
    assert_eq!(find(&propose(home.path()), "candidate.store-db.orders.qty.max")["activation"], "intent_reviewed");
    // Exactly one decision; declared rules and unknown ids are refused (usage errors).
    assert_eq!(review(&["candidate.store-db.orders.qty.max", "--accept", "--reject"]).status.code(), Some(3));
    assert_eq!(review(&["refund-at-most-once", "--accept"]).status.code(), Some(3));
    assert_eq!(review(&["candidate.nope", "--reject"]).status.code(), Some(3));
    // The text report names sources and bindings per mode.
    let out = geo(home.path()).args(["rules", "propose"]).arg(store()).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("CANDIDATE candidate.store-db.stock.units.min [candidate] store-db.stock.units >= 0"),
        "{text}"
    );
    assert!(text.contains("db/store.sql:3 sql-ddl (declared_constraint, enforced by store-db)"), "{text}");
    assert!(text.contains("REJECTED unsupported_semantics mail.send"), "{text}");
}
