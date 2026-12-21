//! Host home: the durable store and this host instance's identity.

use anyhow::{Result, anyhow, bail};
use geo_artifacts::Store;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub struct Home {
    pub dir: PathBuf,
    pub host_id: String,
    pub store: Store,
    /// Shared lock on `<home>/lock`, held for this process's lifetime (see
    /// [`Home::open`]). Dropping the Home releases it.
    _live: std::fs::File,
}

impl Home {
    /// Ledger of images Geometer pulled on this host (removed after runs and by gc).
    /// `GEO_PULL_LEDGER` lets several host homes share one ledger (test
    /// harnesses running hosts concurrently), so whichever finishes last can
    /// remove images another host was still using.
    /// Per-environment secret files (0600), outside the artifact store.
    pub fn secret_vault(&self) -> PathBuf {
        self.dir.join("secrets")
    }

    /// Per-environment test CAs (R11, ADR-0022): the CA key of a TLS-intercepting
    /// environment lives here, mode 0600, until that environment is torn down.
    pub fn tls_dir(&self) -> PathBuf {
        self.dir.join("tls")
    }

    pub fn pull_ledger(&self) -> PathBuf {
        std::env::var_os("GEO_PULL_LEDGER")
            .map(PathBuf::from)
            .unwrap_or_else(|| geo_env::images::ledger_path(&self.dir))
    }

    /// `GEO_HOME`, else `~/.geometer-host`.
    pub fn default_dir() -> PathBuf {
        if let Ok(h) = std::env::var("GEO_HOME") {
            return PathBuf::from(h);
        }
        PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".geometer-host")
    }

    pub fn open(dir: &Path) -> Result<Home> {
        std::fs::create_dir_all(dir)?;
        // Network activity Geometer starts is noted in this home's ledger (best effort).
        crate::netledger::set_dir(dir);
        let layout = read_layout(dir)?;
        if let Some(l) = &layout
            && l.layout > LAYOUT_LATEST
        {
            return Err(anyhow!(too_new_message(dir, "layout", l.layout, LAYOUT_LATEST)));
        }
        let idf = dir.join("host-id");
        let host_id = match std::fs::read_to_string(&idf) {
            Ok(s) if !s.trim().is_empty() => s.trim().to_string(),
            _ => {
                let seed = format!("{:?}{}{:?}", std::time::SystemTime::now(), std::process::id(), dir);
                let id = hex::encode(&<sha2::Sha256 as sha2::Digest>::digest(seed.as_bytes())[..8]);
                std::fs::write(&idf, &id)?;
                id
            }
        };
        // Several processes may use one home at once: the CLI, `geo mcp` and
        // the detached check workers they start (crate::app). Crash recovery (`reconcile`) removes partial writes,
        // quarantines rowless objects and interrupts running campaigns, which
        // would corrupt a live process's work. So it runs only when no other
        // process holds the home: an exclusive try-lock on `<home>/lock`
        // succeeds only then. Every process then keeps a shared lock until it
        // exits (the kernel releases it on crash), so a later solitary open
        // still recovers what a dead process left behind.
        let live = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("lock"))?;
        // A child process another thread is forking holds a copy of a
        // lock fd until it execs; retry briefly before concluding someone
        // else is live (skipping recovery is the safe direction anyway).
        let try_alone = |tries: u32, pause_ms: u64| {
            for _ in 0..tries {
                if live.try_lock().is_ok() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(pause_ms));
            }
            false
        };
        let mut alone = try_alone(3, 10);
        // An upgrade changes the records' format, so it needs the home to
        // itself (a running older process must not see it change), and it is
        // backed up first. A store that does not exist yet needs neither.
        let store_root = dir.join("store");
        let found = geo_artifacts::upgrade::peek_version(&store_root)?;
        if let Some(v) = found {
            if v > geo_artifacts::upgrade::LATEST {
                return Err(anyhow!(too_new_message(dir, "store", v, geo_artifacts::upgrade::LATEST)));
            }
            if v < geo_artifacts::upgrade::LATEST {
                if !alone {
                    alone = try_alone(100, 100);
                }
                if !alone {
                    return Err(anyhow!(
                        "Geometer's records need updating to the new version, but another Geometer window or check is \
                         still using them. Close it (or wait for the running check to finish) and try again. \
                         Nothing was changed."
                    ));
                }
                backup_before_upgrade(dir, v)?;
            }
        }
        let store = Store::open(&store_root).map_err(|e| match e {
            geo_artifacts::StoreError::TooNew { found, supported } => {
                anyhow!(too_new_message(dir, "store", found, supported))
            }
            e => anyhow::Error::from(e),
        })?;
        write_layout(dir, layout.as_ref())?;
        crate::app::disk::ensure_reserve(dir);
        if alone {
            store.reconcile()?;
            live.unlock()?;
        }
        live.lock_shared()?;
        Ok(Home { dir: dir.to_path_buf(), host_id, store, _live: live })
    }
}

// ------------------------------------------------------------- versions

/// The newest home layout this build understands (`<home>/layout.json`).
pub const LAYOUT_LATEST: i64 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Layout {
    pub layout: i64,
    /// Store format last written here.
    pub store_format: i64,
    /// Candidate that last opened this home.
    pub opened_by: String,
    pub updated_ms: u64,
}

fn read_layout(dir: &Path) -> Result<Option<Layout>> {
    match std::fs::read(dir.join("layout.json")) {
        Ok(b) => Ok(serde_json::from_slice(&b).ok()),
        Err(_) => Ok(None),
    }
}

fn write_layout(dir: &Path, prev: Option<&Layout>) -> Result<()> {
    let l = Layout {
        layout: LAYOUT_LATEST,
        store_format: geo_artifacts::upgrade::LATEST,
        opened_by: crate::bundle::CANDIDATE.to_string(),
        updated_ms: crate::app::jobs::now_ms(),
    };
    // Only rewrite when something meaningful changed (opening is frequent).
    if prev.is_some_and(|p| p.layout == l.layout && p.store_format == l.store_format && p.opened_by == l.opened_by) {
        return Ok(());
    }
    let tmp = dir.join("layout.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&l)?)?;
    std::fs::rename(tmp, dir.join("layout.json"))?;
    Ok(())
}

fn too_new_message(dir: &Path, what: &str, found: i64, supported: i64) -> String {
    format!(
        "These Geometer records ({}) were made by a newer version. Their {what} format is {found} and this version \
         ({}) understands up to {supported}, so nothing was opened or changed. Install the newer Geometer again, \
         or run its installer with --rollback to return to this version's own records.",
        dir.display(),
        crate::bundle::CANDIDATE
    )
}

/// Where pre-upgrade backups live.
pub fn backups_dir(home: &Path) -> PathBuf {
    home.join("backups")
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BackupInfo {
    pub from_format: i64,
    pub to_format: i64,
    pub made_by: String,
    pub created_ms: u64,
}

/// Copy the records' database aside before an upgrade. The upgrade does not
/// go ahead when the copy cannot be made.
fn backup_before_upgrade(dir: &Path, from: i64) -> Result<PathBuf> {
    let ms = crate::app::jobs::now_ms();
    let b = backups_dir(dir).join(format!("{ms}-format{from}-to-{}", geo_artifacts::upgrade::LATEST));
    let done = (|| -> Result<()> {
        std::fs::create_dir_all(&b)?;
        geo_artifacts::upgrade::backup_database(&dir.join("store"), &b.join("store.sqlite"))?;
        if let Ok(l) = std::fs::read(dir.join("layout.json")) {
            std::fs::write(b.join("layout.json"), l)?;
        }
        let info = BackupInfo {
            from_format: from,
            to_format: geo_artifacts::upgrade::LATEST,
            made_by: crate::bundle::CANDIDATE.to_string(),
            created_ms: ms,
        };
        // Written last: a backup without it is incomplete and never used.
        std::fs::write(b.join("BACKUP.json"), serde_json::to_vec_pretty(&info)?)?;
        Ok(())
    })();
    if let Err(e) = done {
        let _ = std::fs::remove_dir_all(&b);
        let full = e.downcast_ref::<geo_artifacts::StoreError>().is_some_and(|s| s.is_disk_full())
            || format!("{e:#}").contains("disk is full")
            || format!("{e:#}").contains("No space left");
        return Err(if full {
            anyhow!(
                "There is not enough free disk space to back up your Geometer records before updating them, so \
                 nothing was changed. Free some space and open Geometer again."
            )
        } else {
            anyhow!("Could not back up your Geometer records before updating them, so nothing was changed: {e:#}")
        });
    }
    Ok(b)
}

/// Complete backups, newest first.
pub fn list_backups(dir: &Path) -> Vec<(PathBuf, BackupInfo)> {
    let mut v: Vec<(PathBuf, BackupInfo)> = std::fs::read_dir(backups_dir(dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let info: BackupInfo = serde_json::from_slice(&std::fs::read(p.join("BACKUP.json")).ok()?).ok()?;
            p.join("store.sqlite").is_file().then_some((p, info))
        })
        .collect();
    v.sort_by_key(|b| std::cmp::Reverse(b.1.created_ms));
    v
}

#[derive(Debug)]
pub struct RollbackReport {
    pub restored_from: PathBuf,
    pub set_aside: PathBuf,
    pub format: i64,
}

/// Return the records to what they were before the last upgrade: the copy
/// made then becomes the store, and the newer store is set aside (never
/// deleted). Needs the home to itself.
pub fn rollback(dir: &Path) -> Result<RollbackReport> {
    let Some((backup, info)) = list_backups(dir).into_iter().next() else {
        bail!(
            "There is no earlier copy of the records to go back to (nothing was upgraded here), so nothing was changed."
        );
    };
    let live = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("lock"))?;
    let mut alone = false;
    for _ in 0..50 {
        if live.try_lock().is_ok() {
            alone = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if !alone {
        bail!("Geometer is still running (a window or a check). Close it and try again; nothing was changed.");
    }
    let ms = crate::app::jobs::now_ms();
    let aside = backups_dir(dir).join(format!("{ms}-set-aside-newer-records"));
    std::fs::create_dir_all(&aside)?;
    let store = dir.join("store");
    for f in ["store.sqlite", "store.sqlite-wal", "store.sqlite-shm"] {
        if store.join(f).exists() {
            std::fs::rename(store.join(f), aside.join(f))?;
        }
    }
    if dir.join("layout.json").exists() {
        std::fs::rename(dir.join("layout.json"), aside.join("layout.json"))?;
    }
    std::fs::copy(backup.join("store.sqlite"), store.join("store.sqlite"))?;
    if backup.join("layout.json").exists() {
        std::fs::copy(backup.join("layout.json"), dir.join("layout.json"))?;
    }
    // The backup was used up: it must not be applied a second time.
    std::fs::rename(backup.join("BACKUP.json"), backup.join("USED.json"))?;
    live.unlock()?;
    Ok(RollbackReport { restored_from: backup, set_aside: aside, format: info.from_format })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_home_records_its_layout() {
        let d = tempfile::tempdir().unwrap();
        drop(Home::open(d.path()).unwrap());
        let l = read_layout(d.path()).unwrap().unwrap();
        assert_eq!((l.layout, l.store_format), (LAYOUT_LATEST, geo_artifacts::upgrade::LATEST));
    }

    #[test]
    fn records_from_a_newer_version_are_refused_in_words_and_left_alone() {
        let d = tempfile::tempdir().unwrap();
        drop(Home::open(d.path()).unwrap());
        let db = rusqlite::Connection::open(d.path().join("store/store.sqlite")).unwrap();
        db.pragma_update(None, "user_version", geo_artifacts::upgrade::LATEST + 1).unwrap();
        drop(db);
        let e = Home::open(d.path()).err().expect("refused");
        let m = format!("{e:#}");
        assert!(m.contains("newer version") && m.contains("--rollback"), "{m}");
        assert_eq!(
            geo_artifacts::upgrade::peek_version(&d.path().join("store")).unwrap(),
            Some(geo_artifacts::upgrade::LATEST + 1),
            "untouched"
        );
    }

    #[test]
    fn a_newer_layout_is_refused() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("layout.json"),
            r#"{"layout": 99, "store_format": 1, "opened_by": "future", "updated_ms": 0}"#,
        )
        .unwrap();
        let m = format!("{:#}", Home::open(d.path()).err().expect("refused"));
        assert!(m.contains("layout format is 99"), "{m}");
    }

    #[test]
    fn rollback_without_an_upgrade_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        drop(Home::open(d.path()).unwrap());
        let m = format!("{:#}", rollback(d.path()).unwrap_err());
        assert!(m.contains("nothing was changed"), "{m}");
    }

    /// A home as the previous format wrote it: baseline tables, one finalized
    /// trial with evidence, no layout file.
    fn old_home(dir: &Path) -> geo_contracts::Digest {
        let root = dir.join("store");
        std::fs::create_dir_all(&root).unwrap();
        let db = rusqlite::Connection::open(root.join("store.sqlite")).unwrap();
        db.execute_batch(geo_artifacts::upgrade::BASE_SCHEMA).unwrap();
        db.pragma_update(None, "user_version", 1).unwrap();
        let d = geo_contracts::Digest::of(b"first candidate result");
        let h = d.hex();
        std::fs::create_dir_all(root.join("objects").join(&h[..2])).unwrap();
        std::fs::write(root.join("objects").join(&h[..2]).join(&h[2..]), b"first candidate result").unwrap();
        db.execute("INSERT INTO objects(digest, bytes, kind, created_ms) VALUES (?1, 22, 'log', 5)", [d.as_str()])
            .unwrap();
        d
    }

    #[test]
    fn upgrading_backs_up_first_then_rollback_restores_and_sets_the_newer_records_aside() {
        let d = tempfile::tempdir().unwrap();
        let ev = old_home(d.path());
        // The store is on format 1 while this build writes the latest: opening upgrades.
        let home = Home::open(d.path()).unwrap();
        assert_eq!(home.store.read(&ev).unwrap(), b"first candidate result");
        let after = home.store.publish(b"made after the upgrade", "log").unwrap();
        drop(home);
        assert_eq!(
            geo_artifacts::upgrade::peek_version(&d.path().join("store")).unwrap(),
            Some(geo_artifacts::upgrade::LATEST)
        );
        let backups = list_backups(d.path());
        assert_eq!(backups.len(), 1, "one backup, made before the migration");
        assert_eq!(backups[0].1.from_format, 1);
        assert_eq!(
            geo_artifacts::upgrade::object_digests(&backups[0].0.join("store.sqlite")).unwrap(),
            vec![ev.as_str().to_string()]
        );
        // Opening again does not back up again.
        drop(Home::open(d.path()).unwrap());
        assert_eq!(list_backups(d.path()).len(), 1);

        let r = rollback(d.path()).unwrap();
        assert_eq!(r.format, 1);
        assert!(r.set_aside.join("store.sqlite").is_file(), "the newer records are kept, not deleted");
        assert_eq!(geo_artifacts::upgrade::peek_version(&d.path().join("store")).unwrap(), Some(1));
        // The restored records hold the first candidate's result and not the newer one.
        let db = rusqlite::Connection::open(d.path().join("store/store.sqlite")).unwrap();
        let n: i64 = db.query_row("SELECT count(*) FROM objects", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        drop(db);
        assert!(list_backups(d.path()).is_empty(), "a used backup is not applied twice");
        let _ = after;
    }

    #[test]
    fn an_upgrade_that_cannot_be_backed_up_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        old_home(d.path());
        // A file where the backups directory must go: the copy cannot be made.
        std::fs::write(d.path().join("backups"), b"in the way").unwrap();
        let m = format!("{:#}", Home::open(d.path()).err().expect("refused"));
        assert!(m.contains("nothing was changed"), "{m}");
        assert_eq!(geo_artifacts::upgrade::peek_version(&d.path().join("store")).unwrap(), Some(1));
    }
}
