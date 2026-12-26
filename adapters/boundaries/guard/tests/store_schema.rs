//! Guard store schema versions (M3 introduces versioning, M5 qualifies it; ADR-0039/0041).
//! A store written before versioning (the schema below is copied verbatim from the R15 release,
//! commit 4e36eea) is migrated in place and keeps its records; a store written by a newer Guard
//! is refused rather than misread.

use geo_guard::store::{SCHEMA_VERSION, Store};

const SCHEMA_V1_VERBATIM: &str = "
CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS bundles(digest TEXT PRIMARY KEY, version INTEGER NOT NULL, tenant TEXT NOT NULL, bytes BLOB NOT NULL, added_ms INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS policy_log(gen INTEGER PRIMARY KEY AUTOINCREMENT, digest TEXT, action TEXT NOT NULL, at_ms INTEGER NOT NULL, note TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS decisions(id TEXT PRIMARY KEY, at_ms INTEGER NOT NULL, tenant TEXT NOT NULL, principal TEXT NOT NULL, tool TEXT NOT NULL, operation TEXT NOT NULL, call TEXT NOT NULL, mode TEXT NOT NULL, outcome TEXT NOT NULL, enforced INTEGER NOT NULL, dispatched INTEGER NOT NULL, prevented INTEGER NOT NULL, settled INTEGER NOT NULL, provider_status INTEGER, blob BLOB NOT NULL);
CREATE INDEX IF NOT EXISTS decisions_at ON decisions(at_ms);
CREATE TABLE IF NOT EXISTS approvals(id TEXT PRIMARY KEY, tenant TEXT NOT NULL, principal TEXT NOT NULL, tool TEXT NOT NULL, operation TEXT NOT NULL, call TEXT NOT NULL, policy TEXT NOT NULL, state TEXT NOT NULL, requested_at_ms INTEGER NOT NULL, expires_at_ms INTEGER NOT NULL, approver TEXT, decided_at_ms INTEGER, consumed_by TEXT, summary TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS consumptions(approval TEXT PRIMARY KEY, blob BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS usage(k TEXT PRIMARY KEY, used INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS reservations(id TEXT PRIMARY KEY, tenant TEXT NOT NULL, limit_id TEXT NOT NULL, k TEXT NOT NULL, amount INTEGER NOT NULL, cap INTEGER NOT NULL, amount_v TEXT NOT NULL, cap_v TEXT NOT NULL, state TEXT NOT NULL, decision TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS intents(ns TEXT NOT NULL, tenant TEXT NOT NULL, intent TEXT NOT NULL, tool TEXT NOT NULL, operation TEXT NOT NULL, call TEXT NOT NULL, state TEXT NOT NULL, attempts INTEGER NOT NULL, decision TEXT NOT NULL, provider_effect TEXT, detail TEXT NOT NULL, status INTEGER, response BLOB, updated_ms INTEGER NOT NULL, PRIMARY KEY(ns, tenant, intent));
CREATE TABLE IF NOT EXISTS bypass(id TEXT PRIMARY KEY, decision TEXT, kind TEXT NOT NULL, detail TEXT NOT NULL, at_ms INTEGER NOT NULL);
";

#[test]
fn a_store_from_before_versioning_is_migrated_and_keeps_its_records() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("state.db");
    {
        let c = rusqlite::Connection::open(&p).unwrap();
        c.execute_batch(SCHEMA_V1_VERBATIM).unwrap();
        c.execute("INSERT INTO meta(k,v) VALUES('generation','7'),('kill','0'),('kill_reason','')", []).unwrap();
        c.execute(
            "INSERT INTO intents(ns,tenant,intent,tool,operation,call,state,attempts,decision,provider_effect,detail,status,response,updated_ms) VALUES('enforce','acme','intent:aa','payments','refund','sha256:0000000000000000000000000000000000000000000000000000000000000000','confirmed',1,'gd-1','re_1','old',200,x'7b7d',5)",
            [],
        )
        .unwrap();
        let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 0, "the old schema had no version");
    }
    let s = Store::open(&p, None).unwrap();
    assert_eq!(s.generation().unwrap(), 7);
    let rows = s.intents("enforce", 5).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].provider_effect.as_deref(), Some("re_1"));
    assert_eq!(rows[0].effect, None, "facts the old store never recorded stay unknown");
    // v8 migration creates ADR-0072 durable lease, category switch, and hardware approval tables.
    assert!(s.authority_leases().unwrap().is_empty());
    assert!(s.category_revocations().unwrap().is_empty());
    assert!(!s.has_hardware_approval("ap-none").unwrap());
    drop(s);
    let c = rusqlite::Connection::open(&p).unwrap();
    let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, SCHEMA_VERSION);
    // Opening again is a no-op.
    drop(c);
    assert!(Store::open(&p, None).is_ok());
}

#[test]
fn a_store_written_by_a_newer_guard_is_refused_not_misread() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("state.db");
    drop(Store::open(&p, None).unwrap());
    let c = rusqlite::Connection::open(&p).unwrap();
    c.execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_VERSION + 1)).unwrap();
    drop(c);
    let e = Store::open(&p, None).err().unwrap().to_string();
    assert!(e.contains("newer Guard") && e.contains("not opened"), "{e}");
}
