//! Store format versions and forward migration (R13).
//!
//! The format version is SQLite's `PRAGMA user_version`.
//!
//! - `0` with no tables: a new store, created at [`LATEST`].
//! - `0` with the baseline tables: a store written before versioning; it is
//!   the baseline format ([`BASELINE`]) and is stamped, not rebuilt.
//! - `1..=LATEST`: migrated forward one step at a time. Each step is one
//!   `BEGIN IMMEDIATE` transaction that re-reads the version first, so two
//!   processes opening at once apply it once, and a failed step changes
//!   nothing.
//! - Above [`LATEST`]: refused with `StoreError::TooNew`. A newer store is
//!   never opened, read or changed by an older binary.
//!
//! Steps only add: no step drops or rewrites what an earlier version wrote.
//! Going back is done by restoring the pre-upgrade backup (see
//! `geo_host::home`), not by a down-migration.

use crate::{Result, StoreError};
use rusqlite::{Connection, OptionalExtension};
use std::path::Path;

/// The format written before versioning existed.
pub const BASELINE: i64 = 1;
/// The newest format this build understands and writes.
pub const LATEST: i64 = 2;

/// The baseline tables (format 1). Public so tests of upgrades can make a store as an older version did.
#[doc(hidden)]
pub const BASE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS objects(digest TEXT PRIMARY KEY, bytes INTEGER NOT NULL, kind TEXT NOT NULL, created_ms INTEGER NOT NULL, missing INTEGER NOT NULL DEFAULT 0);
     CREATE TABLE IF NOT EXISTS campaigns(id TEXT PRIMARY KEY, state TEXT NOT NULL, plan TEXT, created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL);
     CREATE TABLE IF NOT EXISTS trials(id TEXT PRIMARY KEY, campaign TEXT NOT NULL REFERENCES campaigns(id), generation INTEGER NOT NULL, state TEXT NOT NULL, record TEXT REFERENCES objects(digest));
     CREATE TABLE IF NOT EXISTS refs(owner TEXT NOT NULL, name TEXT NOT NULL, digest TEXT NOT NULL REFERENCES objects(digest), PRIMARY KEY(owner, name));
     CREATE TABLE IF NOT EXISTS kv(ns TEXT NOT NULL, key TEXT NOT NULL, value BLOB NOT NULL, updated_ms INTEGER NOT NULL, PRIMARY KEY(ns, key));
     CREATE TABLE IF NOT EXISTS events(seq INTEGER PRIMARY KEY AUTOINCREMENT, campaign TEXT, kind TEXT NOT NULL, detail TEXT NOT NULL, ts_ms INTEGER NOT NULL);";

/// The statements that take a store from `to - 1` to `to` (`to >= 2`).
fn step(to: i64) -> Option<&'static str> {
    match to {
        // Format 2 (R13): when each object was last verified, the record of
        // damaged objects moved to quarantine, and an index the retention
        // sweep uses to find a campaign's trials.
        2 => Some(
            "ALTER TABLE objects ADD COLUMN verified_ms INTEGER;
             UPDATE objects SET verified_ms = created_ms;
             CREATE TABLE IF NOT EXISTS quarantine(digest TEXT NOT NULL, kind TEXT NOT NULL, bytes INTEGER NOT NULL, moved_ms INTEGER NOT NULL, reason TEXT NOT NULL, path TEXT NOT NULL, PRIMARY KEY(digest, moved_ms));
             CREATE INDEX IF NOT EXISTS trials_by_campaign ON trials(campaign);",
        ),
        _ => None,
    }
}

pub fn user_version(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("PRAGMA user_version", [], |r| r.get(0))
}

fn has_table(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    Ok(db
        .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1", [name], |r| r.get::<_, i64>(0))
        .optional()?
        .is_some())
}

/// Create, adopt or migrate the store's database to [`LATEST`].
pub fn init_and_migrate(db: &Connection) -> Result<()> {
    let v = user_version(db)?;
    if v > LATEST {
        return Err(StoreError::TooNew { found: v, supported: LATEST });
    }
    if v == LATEST {
        return Ok(());
    }
    db.execute_batch("BEGIN IMMEDIATE")?;
    let r = (|| -> Result<()> {
        // Re-read under the write lock: another process may have finished first.
        let mut v = user_version(db)?;
        if v > LATEST {
            return Err(StoreError::TooNew { found: v, supported: LATEST });
        }
        if v == 0 {
            // New store, or one written before versioning: the baseline
            // statements are all `IF NOT EXISTS`.
            db.execute_batch(BASE_SCHEMA)?;
            v = BASELINE;
            db.pragma_update(None, "user_version", v)?;
        }
        while v < LATEST {
            let to = v + 1;
            let sql = step(to).ok_or_else(|| StoreError::Unknown("migration to format", to.to_string()))?;
            db.execute_batch(sql)?;
            db.pragma_update(None, "user_version", to)?;
            v = to;
        }
        Ok(())
    })();
    match r {
        Ok(()) => db.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(())
}

/// The format of the store at `root` without changing it: `None` when there
/// is no store there yet (or an empty file), `Some(BASELINE)` for a store
/// written before versioning.
pub fn peek_version(root: &Path) -> Result<Option<i64>> {
    let p = root.join("store.sqlite");
    if !p.is_file() {
        return Ok(None);
    }
    let db = Connection::open(&p)?;
    let v = user_version(&db)?;
    if v == 0 {
        return Ok(if has_table(&db, "objects")? { Some(BASELINE) } else { None });
    }
    Ok(Some(v))
}

/// A consistent copy of the store's database at `dest` (`VACUUM INTO`: safe
/// while the database is in WAL mode, unlike copying the files). `dest` must
/// not exist. Evidence files are immutable and content-addressed and are not
/// copied.
pub fn backup_database(root: &Path, dest: &Path) -> Result<()> {
    let db = Connection::open(root.join("store.sqlite"))?;
    db.execute("VACUUM INTO ?1", [dest.to_string_lossy().as_ref()])?;
    Ok(())
}

/// Digests the database at `db_path` lists as present (used to keep the
/// evidence a backup depends on out of retention sweeps).
pub fn object_digests(db_path: &Path) -> Result<Vec<String>> {
    let db = Connection::open(db_path)?;
    if !has_table(&db, "objects")? {
        return Ok(vec![]);
    }
    let mut st = db.prepare("SELECT digest FROM objects")?;
    Ok(st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_store_is_created_at_the_latest_format() {
        let t = tempfile::tempdir().unwrap();
        let s = crate::Store::open(t.path()).unwrap();
        drop(s);
        assert_eq!(peek_version(t.path()).unwrap(), Some(LATEST));
    }

    /// A store as an older version wrote it: baseline tables, one object,
    /// one finalized trial, `user_version` as given.
    fn old_store(root: &Path, user_version: i64) -> geo_contracts::Digest {
        std::fs::create_dir_all(root).unwrap();
        let db = Connection::open(root.join("store.sqlite")).unwrap();
        db.execute_batch(BASE_SCHEMA).unwrap();
        let d = geo_contracts::Digest::of(b"old evidence");
        let hex = d.hex();
        std::fs::create_dir_all(root.join("objects").join(&hex[..2])).unwrap();
        std::fs::write(root.join("objects").join(&hex[..2]).join(&hex[2..]), b"old evidence").unwrap();
        db.execute("INSERT INTO objects(digest, bytes, kind, created_ms) VALUES (?1, 12, 'log', 1234)", [d.as_str()])
            .unwrap();
        db.execute("INSERT INTO campaigns(id, state, created_ms, updated_ms) VALUES ('c1', 'completed', 1, 1)", [])
            .unwrap();
        db.execute(
            "INSERT INTO trials(id, campaign, generation, state, record) VALUES ('t1', 'c1', 1, 'finalized', ?1)",
            [d.as_str()],
        )
        .unwrap();
        db.pragma_update(None, "user_version", user_version).unwrap();
        d
    }

    #[test]
    fn a_store_from_before_versioning_is_adopted_then_migrated() {
        let t = tempfile::tempdir().unwrap();
        let d = old_store(t.path(), 0);
        assert_eq!(peek_version(t.path()).unwrap(), Some(BASELINE));
        let s = crate::Store::open(t.path()).unwrap();
        assert_eq!(s.read(&d).unwrap(), b"old evidence");
        assert_eq!(s.trial("t1").unwrap().state, "finalized");
        drop(s);
        assert_eq!(peek_version(t.path()).unwrap(), Some(LATEST));
        let db = Connection::open(t.path().join("store.sqlite")).unwrap();
        let v: i64 = db.query_row("SELECT verified_ms FROM objects", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 1234, "the migration backfilled from what was known");
    }

    #[test]
    fn a_baseline_store_migrates_forward_keeping_every_result() {
        let t = tempfile::tempdir().unwrap();
        let d = old_store(t.path(), 1);
        let s = crate::Store::open(t.path()).unwrap();
        assert_eq!(s.read(&d).unwrap(), b"old evidence");
        // And it is usable at the new format.
        assert_eq!(s.publish(b"new evidence", "log").unwrap(), geo_contracts::Digest::of(b"new evidence"));
        drop(s);
        assert_eq!(peek_version(t.path()).unwrap(), Some(LATEST));
    }

    #[test]
    fn a_damaged_object_is_quarantined_named_and_never_reinstated_by_republishing() {
        let t = tempfile::tempdir().unwrap();
        let s = crate::Store::open(t.path()).unwrap();
        let d = s.publish(b"evidence", "log").unwrap();
        s.attach("trial:t9", "log", &d).unwrap();
        let h = d.hex();
        let path = t.path().join("objects").join(&h[..2]).join(&h[2..]);
        std::fs::write(&path, b"evidencX").unwrap(); // one flipped byte
        let rep = s.verify_all(true).unwrap();
        assert_eq!(rep.checked, 1);
        assert_eq!(rep.damaged.len(), 1);
        assert_eq!(rep.damaged[0].state, "corrupt");
        assert!(!path.exists(), "moved out of objects/");
        assert!(matches!(s.read(&d), Err(crate::StoreError::MissingObject(_))));
        assert_eq!(
            s.referrers(&d).unwrap(),
            vec![crate::Referrer::Attachment { owner: "trial:t9".into(), name: "log".into() }]
        );
        // Publishing the same bytes again writes a fresh, correct file.
        s.publish(b"evidence", "log").unwrap();
        assert_eq!(s.read(&d).unwrap(), b"evidence");
        assert!(s.verify_all(true).unwrap().damaged.is_empty());
    }

    #[test]
    fn republishing_over_a_damaged_file_that_was_never_noticed_heals_it() {
        let t = tempfile::tempdir().unwrap();
        let s = crate::Store::open(t.path()).unwrap();
        let d = s.publish(b"evidence", "log").unwrap();
        let h = d.hex();
        std::fs::write(t.path().join("objects").join(&h[..2]).join(&h[2..]), b"garbage").unwrap();
        s.publish(b"evidence", "log").unwrap();
        assert_eq!(s.read(&d).unwrap(), b"evidence");
    }

    #[test]
    fn a_newer_store_is_refused_and_left_untouched() {
        let t = tempfile::tempdir().unwrap();
        drop(crate::Store::open(t.path()).unwrap());
        let db = Connection::open(t.path().join("store.sqlite")).unwrap();
        db.pragma_update(None, "user_version", LATEST + 1).unwrap();
        drop(db);
        match crate::Store::open(t.path()) {
            Err(StoreError::TooNew { found, supported }) => assert_eq!((found, supported), (LATEST + 1, LATEST)),
            other => panic!("expected TooNew, got {:?}", other.map(|_| ())),
        }
        assert_eq!(peek_version(t.path()).unwrap(), Some(LATEST + 1));
    }

    #[test]
    fn backup_is_a_consistent_copy() {
        let t = tempfile::tempdir().unwrap();
        let s = crate::Store::open(t.path()).unwrap();
        let d = s.publish(b"x", "log").unwrap();
        let dest = t.path().join("copy.sqlite");
        backup_database(t.path(), &dest).unwrap();
        assert_eq!(object_digests(&dest).unwrap(), vec![d.as_str().to_string()]);
    }
}
