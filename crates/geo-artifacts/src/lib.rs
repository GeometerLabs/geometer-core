//! Durable campaign store (architecture §13).
//!
//! SQLite owns campaign/trial state, lifecycle events and references;
//! immutable content-addressed files own evidence. Publication order is:
//! write to `tmp/`, fsync, verify digest, rename into `objects/`, fsync the
//! directory, and only then commit the metadata row. A crash at any point
//! leaves either nothing referenced or a fully durable object; `reconcile`
//! removes partial writes, quarantines unreferenced objects and marks any
//! record whose evidence is missing or corrupt, so a final result is never
//! reported without durable evidence.
//!
//! The store has a format version (`PRAGMA user_version`, see [`upgrade`]).
//! Opening migrates an older store forward inside one transaction per step
//! and refuses a newer one with [`StoreError::TooNew`]; the caller makes the
//! pre-upgrade backup (`geo-host` does, before opening).

pub mod upgrade;

use geo_contracts::{CampaignState, Digest};
use rusqlite::{Connection, OptionalExtension, params};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("sqlite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("object {0} is not durable in this store")]
    MissingObject(String),
    #[error("object {0} failed verification")]
    CorruptObject(String),
    #[error("invalid campaign transition {from} -> {to}")]
    InvalidTransition { from: String, to: String },
    #[error("unknown {0} {1}")]
    Unknown(&'static str, String),
    #[error("trial {0} cannot be finalized: {1}")]
    Unfinalizable(String, String),
    /// The store was written by a newer version of Geometer.
    #[error("the records use store format {found}, newer than the format {supported} this version understands")]
    TooNew { found: i64, supported: i64 },
}

impl StoreError {
    /// The disk had no room (a file write or SQLite reported it).
    pub fn is_disk_full(&self) -> bool {
        match self {
            StoreError::Io(e) => e.raw_os_error() == Some(28),
            StoreError::Sql(rusqlite::Error::SqliteFailure(e, _)) => e.code == rusqlite::ErrorCode::DiskFull,
            _ => false,
        }
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// Points at which a publication can be interrupted; used by crash-injection
/// tests to abort a real process at each boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishStage {
    TmpWritten,
    Renamed,
    RowCommitted,
}

pub struct Store {
    root: PathBuf,
    db: Connection,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fsync_dir(p: &Path) -> std::io::Result<()> {
    File::open(p)?.sync_all()
}

/// Allowed campaign lifecycle edges (architecture §13).
pub fn transition_allowed(from: CampaignState, to: CampaignState) -> bool {
    use CampaignState::*;
    matches!(
        (from, to),
        (Draft, Resolved)
            | (Resolved, Preparing)
            | (Preparing, Running)
            | (Running, Finalizing)
            | (Finalizing, Completed)
            | (Running, Paused)
            | (Paused, Running)
            | (Preparing | Running | Finalizing | Paused, Interrupted | Failed)
            | (Interrupted, Running)
    )
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub partial_writes_removed: usize,
    pub orphans_quarantined: Vec<String>,
    pub missing_or_corrupt: Vec<String>,
    pub trials_invalidated: Vec<String>,
    pub campaigns_interrupted: Vec<String>,
}

/// Something that names an object (see [`Store::referrers`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Referrer {
    Attachment { owner: String, name: String },
    TrialRecord { trial: String, campaign: String },
    CampaignPlan { campaign: String },
    Record { ns: String, key: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Damaged {
    pub digest: String,
    pub kind: String,
    pub bytes: u64,
    /// `corrupt` (content differs), `missing` (file gone) or `quarantined`
    /// (already moved aside).
    pub state: String,
    /// When it was moved to quarantine (0 if not).
    pub moved_ms: i64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct IntegrityReport {
    pub checked: usize,
    pub damaged: Vec<Damaged>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrialRow {
    pub id: String,
    pub campaign: String,
    pub generation: u64,
    /// running | finalized | evidence_missing | invalid
    pub state: String,
    pub record: Option<String>,
}

impl Store {
    pub fn open(root: impl AsRef<Path>) -> Result<Store> {
        let root = root.as_ref().to_path_buf();
        for d in ["objects", "tmp", "orphans", "quarantine"] {
            fs::create_dir_all(root.join(d))?;
        }
        let db = Connection::open(root.join("store.sqlite"))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "FULL")?;
        db.pragma_update(None, "foreign_keys", "ON")?;
        // Format versioning (see `upgrade`): a fresh store is created at the
        // latest format, an older one is migrated forward, a newer one refused.
        upgrade::init_and_migrate(&db)?;
        Ok(Store { root, db })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn object_path(&self, d: &Digest) -> PathBuf {
        let h = d.hex();
        self.root.join("objects").join(&h[..2]).join(&h[2..])
    }

    pub fn publish(&self, bytes: &[u8], kind: &str) -> Result<Digest> {
        self.publish_with_hook(bytes, kind, &mut |_| {})
    }

    /// Publication with a hook invoked after each durable stage (tests use it
    /// to abort the process).
    pub fn publish_with_hook(&self, bytes: &[u8], kind: &str, hook: &mut dyn FnMut(PublishStage)) -> Result<Digest> {
        let digest = Digest::of(bytes);
        let target = self.object_path(&digest);
        // An object file already there is reused only if it really holds these
        // bytes: a damaged file is replaced, never trusted because its name matches.
        let intact = target.exists() && fs::read(&target).map(|b| b == bytes).unwrap_or(false);
        if !intact {
            let tmp = self.root.join("tmp").join(format!(
                "{}-{}",
                std::process::id(),
                TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            {
                let mut f = File::create(&tmp)?;
                f.write_all(bytes)?;
                f.sync_all()?;
            }
            if Digest::of(&fs::read(&tmp)?) != digest {
                fs::remove_file(&tmp)?;
                return Err(StoreError::CorruptObject(digest.to_string()));
            }
            hook(PublishStage::TmpWritten);
            let dir = target.parent().unwrap();
            fs::create_dir_all(dir)?;
            fs::rename(&tmp, &target)?;
            fsync_dir(dir)?;
            hook(PublishStage::Renamed);
        }
        self.db.execute(
            "INSERT INTO objects(digest, bytes, kind, created_ms, verified_ms) VALUES (?1, ?2, ?3, ?4, ?4)
             ON CONFLICT(digest) DO UPDATE SET missing = 0, verified_ms = ?4",
            params![digest.as_str(), bytes.len() as i64, kind, now_ms()],
        )?;
        hook(PublishStage::RowCommitted);
        Ok(digest)
    }

    /// Read and verify an object.
    pub fn read(&self, d: &Digest) -> Result<Vec<u8>> {
        let known: Option<i64> = self
            .db
            .query_row("SELECT missing FROM objects WHERE digest = ?1", [d.as_str()], |r| r.get(0))
            .optional()?;
        if known != Some(0) {
            return Err(StoreError::MissingObject(d.to_string()));
        }
        let bytes = fs::read(self.object_path(d)).map_err(|_| StoreError::MissingObject(d.to_string()))?;
        if Digest::of(&bytes) != *d {
            return Err(StoreError::CorruptObject(d.to_string()));
        }
        Ok(bytes)
    }

    fn verify(&self, d: &Digest) -> bool {
        self.read(d).is_ok()
    }

    pub fn event(&self, campaign: Option<&str>, kind: &str, detail: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO events(campaign, kind, detail, ts_ms) VALUES (?1, ?2, ?3, ?4)",
            params![campaign, kind, detail, now_ms()],
        )?;
        Ok(())
    }

    pub fn events(&self, campaign: &str) -> Result<Vec<(String, String)>> {
        let mut st = self.db.prepare("SELECT kind, detail FROM events WHERE campaign = ?1 ORDER BY seq")?;
        let rows = st.query_map([campaign], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Small mutable records owned by the host (remembered decisions, session
    /// registry). Values are canonical contract encodings or plain text.
    pub fn put_kv(&self, ns: &str, key: &str, value: &[u8]) -> Result<()> {
        self.db.execute(
            "INSERT INTO kv(ns, key, value, updated_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(ns, key) DO UPDATE SET value = excluded.value, updated_ms = excluded.updated_ms",
            params![ns, key, value, now_ms()],
        )?;
        Ok(())
    }

    pub fn get_kv(&self, ns: &str, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .db
            .query_row("SELECT value FROM kv WHERE ns = ?1 AND key = ?2", params![ns, key], |r| r.get(0))
            .optional()?)
    }

    pub fn list_kv(&self, ns: &str) -> Result<Vec<(String, Vec<u8>)>> {
        let mut st = self.db.prepare("SELECT key, value FROM kv WHERE ns = ?1 ORDER BY key")?;
        let rows = st.query_map([ns], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn kv_namespaces(&self) -> Result<Vec<String>> {
        let mut st = self.db.prepare("SELECT DISTINCT ns FROM kv ORDER BY ns")?;
        Ok(st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_kv(&self, ns: &str, key: &str) -> Result<()> {
        self.db.execute("DELETE FROM kv WHERE ns = ?1 AND key = ?2", params![ns, key])?;
        Ok(())
    }

    pub fn create_campaign(&self, id: &str, plan: Option<&Digest>) -> Result<()> {
        let t = now_ms();
        self.db.execute(
            "INSERT INTO campaigns(id, state, plan, created_ms, updated_ms) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![id, CampaignState::Draft.as_str(), plan.map(|p| p.as_str().to_owned()), t],
        )?;
        self.event(Some(id), "created", "draft")
    }

    pub fn campaign_state(&self, id: &str) -> Result<CampaignState> {
        let s: Option<String> =
            self.db.query_row("SELECT state FROM campaigns WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        let s = s.ok_or_else(|| StoreError::Unknown("campaign", id.into()))?;
        Ok(CampaignState::parse(&s).expect("stored campaign state is valid"))
    }

    pub fn transition(&self, id: &str, to: CampaignState) -> Result<()> {
        let from = self.campaign_state(id)?;
        if !transition_allowed(from, to) {
            return Err(StoreError::InvalidTransition { from: from.as_str().into(), to: to.as_str().into() });
        }
        if to == CampaignState::Completed {
            let open: i64 = self.db.query_row(
                "SELECT count(*) FROM trials WHERE campaign = ?1 AND state != 'finalized' AND state != 'invalid'",
                [id],
                |r| r.get(0),
            )?;
            if open > 0 {
                return Err(StoreError::InvalidTransition {
                    from: from.as_str().into(),
                    to: format!("completed with {open} unfinalized trial(s)"),
                });
            }
        }
        self.db.execute(
            "UPDATE campaigns SET state = ?2, updated_ms = ?3 WHERE id = ?1",
            params![id, to.as_str(), now_ms()],
        )?;
        self.event(Some(id), "transition", &format!("{} -> {}", from.as_str(), to.as_str()))
    }

    pub fn start_trial(&self, id: &str, campaign: &str, generation: u64) -> Result<()> {
        self.db.execute(
            "INSERT INTO trials(id, campaign, generation, state) VALUES (?1, ?2, ?3, 'running')",
            params![id, campaign, generation as i64],
        )?;
        Ok(())
    }

    /// Attach a durable object to an owner (e.g. `trial:<id>`) under a name.
    pub fn attach(&self, owner: &str, name: &str, d: &Digest) -> Result<()> {
        if !self.verify(d) {
            return Err(StoreError::MissingObject(d.to_string()));
        }
        self.db.execute(
            "INSERT OR REPLACE INTO refs(owner, name, digest) VALUES (?1, ?2, ?3)",
            params![owner, name, d.as_str()],
        )?;
        Ok(())
    }

    /// Attach objects and write host records in one transaction: either every
    /// attachment and record is committed or none is (assessment issuance,
    /// ADR-0046). Every object must already be durable and verify; a record
    /// that already exists is refused unless `replace` allows its namespace,
    /// so an issued record is never overwritten.
    pub fn commit_records(
        &self,
        attach: &[(&str, &str, &Digest)],
        records: &[(&str, &str, &[u8])],
        replace: &[&str],
    ) -> Result<()> {
        for (owner, name, d) in attach {
            if !self.verify(d) {
                return Err(StoreError::MissingObject(format!("{d} (for {owner}/{name})")));
            }
        }
        let tx = self.db.unchecked_transaction()?;
        for (owner, name, d) in attach {
            tx.execute(
                "INSERT OR REPLACE INTO refs(owner, name, digest) VALUES (?1, ?2, ?3)",
                params![owner, name, d.as_str()],
            )?;
        }
        let t = now_ms();
        for (ns, key, value) in records {
            if !replace.contains(ns) {
                let exists: Option<i64> = tx
                    .query_row("SELECT 1 FROM kv WHERE ns = ?1 AND key = ?2", params![ns, key], |r| r.get(0))
                    .optional()?;
                if exists.is_some() {
                    return Err(StoreError::InvalidTransition {
                        from: format!("{ns}/{key} exists"),
                        to: "overwritten (records in this namespace are immutable)".into(),
                    });
                }
            }
            tx.execute(
                "INSERT INTO kv(ns, key, value, updated_ms) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(ns, key) DO UPDATE SET value = excluded.value, updated_ms = excluded.updated_ms",
                params![ns, key, value, t],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Remove one attachment (the object stays until a sweep finds it
    /// unreferenced).
    pub fn detach(&self, owner: &str, name: &str) -> Result<()> {
        self.db.execute("DELETE FROM refs WHERE owner = ?1 AND name = ?2", params![owner, name])?;
        Ok(())
    }

    pub fn refs(&self, owner: &str) -> Result<Vec<(String, Digest)>> {
        let mut st = self.db.prepare("SELECT name, digest FROM refs WHERE owner = ?1 ORDER BY name")?;
        let rows = st
            .query_map([owner], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows.into_iter().map(|(n, d)| (n, Digest::parse(&d).expect("stored digest"))).collect())
    }

    /// Finalize a trial with its record. Every attached evidence object and
    /// the record itself must verify; otherwise the trial stays unfinalized.
    pub fn finalize_trial(&self, id: &str, record: &Digest) -> Result<()> {
        let state: Option<String> =
            self.db.query_row("SELECT state FROM trials WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        match state.as_deref() {
            None => return Err(StoreError::Unknown("trial", id.into())),
            Some("running") => {}
            Some(s) => return Err(StoreError::Unfinalizable(id.into(), format!("state is {s}"))),
        }
        if !self.verify(record) {
            return Err(StoreError::Unfinalizable(id.into(), format!("record {record} not durable")));
        }
        for (name, d) in self.refs(&format!("trial:{id}"))? {
            if !self.verify(&d) {
                return Err(StoreError::Unfinalizable(id.into(), format!("evidence {name} ({d}) not durable")));
            }
        }
        let tx = self.db.unchecked_transaction()?;
        tx.execute("UPDATE trials SET state = 'finalized', record = ?2 WHERE id = ?1", params![id, record.as_str()])?;
        tx.commit()?;
        Ok(())
    }

    pub fn invalidate_trial(&self, id: &str, why: &str) -> Result<()> {
        let campaign: String = self.db.query_row("SELECT campaign FROM trials WHERE id = ?1", [id], |r| r.get(0))?;
        self.db.execute("UPDATE trials SET state = 'invalid' WHERE id = ?1", [id])?;
        self.event(Some(&campaign), "trial_invalidated", &format!("{id}: {why}"))
    }

    pub fn trial(&self, id: &str) -> Result<TrialRow> {
        self.db
            .query_row("SELECT id, campaign, generation, state, record FROM trials WHERE id = ?1", [id], |r| {
                Ok(TrialRow {
                    id: r.get(0)?,
                    campaign: r.get(1)?,
                    generation: r.get::<_, i64>(2)? as u64,
                    state: r.get(3)?,
                    record: r.get(4)?,
                })
            })
            .optional()?
            .ok_or_else(|| StoreError::Unknown("trial", id.into()))
    }

    /// Move a damaged object file out of `objects/` into `quarantine/` and
    /// mark the object missing. The bytes are kept for diagnosis; nothing is
    /// deleted. Returns where the file went.
    pub fn quarantine_object(&self, d: &Digest, reason: &str) -> Result<PathBuf> {
        let src = self.object_path(d);
        let dest = self.root.join("quarantine").join(format!("{}-{}", d.hex(), now_ms()));
        let bytes = fs::metadata(&src).map(|m| m.len() as i64).unwrap_or(0);
        if src.exists() {
            fs::rename(&src, &dest)?;
        }
        let kind: String = self
            .db
            .query_row("SELECT kind FROM objects WHERE digest = ?1", [d.as_str()], |r| r.get(0))
            .optional()?
            .unwrap_or_default();
        self.db.execute(
            "INSERT OR REPLACE INTO quarantine(digest, kind, bytes, moved_ms, reason, path) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![d.as_str(), kind, bytes, now_ms(), reason, dest.to_string_lossy()],
        )?;
        self.db.execute("UPDATE objects SET missing = 1 WHERE digest = ?1", [d.as_str()])?;
        self.event(None, "object_quarantined", &format!("{d}: {reason}"))?;
        Ok(dest)
    }

    /// Everything that names this object: `owner/name` attachments, trial
    /// records, campaign plans and host records (`ns/key`) that mention it.
    pub fn referrers(&self, d: &Digest) -> Result<Vec<Referrer>> {
        let mut out = vec![];
        let mut st = self.db.prepare("SELECT owner, name FROM refs WHERE digest = ?1")?;
        for r in st.query_map([d.as_str()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (owner, name) = r?;
            out.push(Referrer::Attachment { owner, name });
        }
        let mut st = self.db.prepare("SELECT id, campaign FROM trials WHERE record = ?1")?;
        for r in st.query_map([d.as_str()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (trial, campaign) = r?;
            out.push(Referrer::TrialRecord { trial, campaign });
        }
        let mut st = self.db.prepare("SELECT id FROM campaigns WHERE plan = ?1")?;
        for r in st.query_map([d.as_str()], |r| r.get::<_, String>(0))? {
            out.push(Referrer::CampaignPlan { campaign: r? });
        }
        let mut st = self.db.prepare("SELECT ns, key FROM kv WHERE instr(value, ?1) > 0")?;
        for r in st.query_map([d.as_str().as_bytes()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (ns, key) = r?;
            out.push(Referrer::Record { ns, key });
        }
        Ok(out)
    }

    /// The campaign a trial belongs to.
    pub fn trial_campaign(&self, trial: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT campaign FROM trials WHERE id = ?1", [trial], |r| r.get(0)).optional()?)
    }

    /// Objects currently unavailable: quarantined (damaged, moved aside) or
    /// missing. `moved_ms` is when it was quarantined (0 if it never was).
    pub fn damaged_objects(&self) -> Result<Vec<Damaged>> {
        let mut st = self.db.prepare(
            "SELECT o.digest, o.kind, o.bytes, COALESCE(MAX(q.moved_ms), 0) FROM objects o
             LEFT JOIN quarantine q ON q.digest = o.digest WHERE o.missing = 1 GROUP BY o.digest ORDER BY o.digest",
        )?;
        let rows = st.query_map([], |r| {
            let moved: i64 = r.get(3)?;
            Ok(Damaged {
                digest: r.get(0)?,
                kind: r.get(1)?,
                bytes: r.get::<_, i64>(2)? as u64,
                state: if moved > 0 { "quarantined".into() } else { "missing".into() },
                moved_ms: moved,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Re-hash every object the store believes is present. With `quarantine`,
    /// damaged files are moved aside, their objects marked missing, and trials
    /// that depended on them lose their final status (as `reconcile` does).
    pub fn verify_all(&self, quarantine: bool) -> Result<IntegrityReport> {
        let rows: Vec<(String, String, i64)> = {
            let mut st = self.db.prepare("SELECT digest, kind, bytes FROM objects WHERE missing = 0")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?
        };
        let mut rep = IntegrityReport { checked: rows.len(), ..Default::default() };
        for (digest, kind, bytes) in rows {
            let d = Digest::parse(&digest).expect("stored digest");
            match fs::read(self.object_path(&d)) {
                Ok(b) if Digest::of(&b) == d => {
                    self.db
                        .execute("UPDATE objects SET verified_ms = ?2 WHERE digest = ?1", params![digest, now_ms()])?;
                }
                Ok(_) => {
                    if quarantine {
                        self.quarantine_object(&d, "content does not match its digest")?;
                    }
                    rep.damaged.push(Damaged {
                        digest,
                        kind,
                        bytes: bytes as u64,
                        state: "corrupt".into(),
                        moved_ms: 0,
                    });
                }
                Err(_) => {
                    if quarantine {
                        self.db.execute("UPDATE objects SET missing = 1 WHERE digest = ?1", [&digest])?;
                        self.event(None, "object_missing", &digest)?;
                    }
                    rep.damaged.push(Damaged {
                        digest,
                        kind,
                        bytes: bytes as u64,
                        state: "missing".into(),
                        moved_ms: 0,
                    });
                }
            }
        }
        if quarantine && !rep.damaged.is_empty() {
            // Trials whose record or evidence is now gone lose their final status.
            self.db.execute(
                "UPDATE trials SET state = 'evidence_missing' WHERE state = 'finalized' AND id IN (
                   SELECT DISTINCT t.id FROM trials t
                   LEFT JOIN refs r ON r.owner = 'trial:' || t.id
                   LEFT JOIN objects o1 ON o1.digest = t.record
                   LEFT JOIN objects o2 ON o2.digest = r.digest
                   WHERE o1.missing = 1 OR o2.missing = 1)",
                [],
            )?;
        }
        Ok(rep)
    }

    // ------------------------------------------------------------ retention

    /// Every campaign with its state and creation time (newest first).
    pub fn campaigns(&self) -> Result<Vec<(String, String, i64)>> {
        let mut st = self.db.prepare("SELECT id, state, created_ms FROM campaigns ORDER BY created_ms DESC, id")?;
        Ok(st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?)
    }

    /// Remove a finished campaign's own rows: its trials, their attachments,
    /// its events and the campaign. Evidence files stay until a sweep finds
    /// them unreferenced ([`Store::unreferenced_objects`]). Refuses a campaign
    /// that is not finished.
    pub fn delete_campaign(&self, id: &str) -> Result<()> {
        let state = self.campaign_state(id)?;
        if matches!(
            state,
            CampaignState::Preparing | CampaignState::Running | CampaignState::Finalizing | CampaignState::Paused
        ) {
            return Err(StoreError::InvalidTransition { from: state.as_str().into(), to: "deleted".into() });
        }
        let tx = self.db.unchecked_transaction()?;
        tx.execute("DELETE FROM refs WHERE owner IN (SELECT 'trial:' || id FROM trials WHERE campaign = ?1)", [id])?;
        tx.execute("DELETE FROM trials WHERE campaign = ?1", [id])?;
        tx.execute("DELETE FROM events WHERE campaign = ?1", [id])?;
        tx.execute("DELETE FROM campaigns WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// Digests mentioned anywhere in the host's records (`kv`): findings,
    /// kept regressions, reports and so on.
    pub fn record_digests(&self) -> Result<std::collections::HashSet<String>> {
        let mut out = std::collections::HashSet::new();
        let mut st = self.db.prepare("SELECT value FROM kv")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let v: Vec<u8> = r.get(0)?;
            let t = String::from_utf8_lossy(&v);
            let mut rest: &str = &t;
            while let Some(i) = rest.find("sha256:") {
                let cand = &rest[i..];
                if cand.len() >= 71 && cand[7..71].bytes().all(|b| b.is_ascii_hexdigit()) {
                    out.insert(cand[..71].to_string());
                }
                rest = &rest[i + 7..];
            }
        }
        Ok(out)
    }

    /// Objects nothing refers to: no attachment, trial record or plan names
    /// them, they are not in `protected`, and they are older than
    /// `min_age_ms` (so a publication that has not been attached yet is not
    /// taken). Returns (digest, bytes).
    pub fn unreferenced_objects(
        &self,
        min_age_ms: i64,
        protected: &std::collections::HashSet<String>,
    ) -> Result<Vec<(String, u64)>> {
        let cutoff = now_ms() - min_age_ms;
        let mut st = self.db.prepare(
            "SELECT digest, bytes FROM objects WHERE created_ms < ?1
               AND digest NOT IN (SELECT digest FROM refs)
               AND digest NOT IN (SELECT record FROM trials WHERE record IS NOT NULL)
               AND digest NOT IN (SELECT plan FROM campaigns WHERE plan IS NOT NULL)",
        )?;
        let rows: Vec<(String, i64)> =
            st.query_map([cutoff], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows.into_iter().filter(|(d, _)| !protected.contains(d)).map(|(d, b)| (d, b as u64)).collect())
    }

    /// Delete these objects (file and row). Returns the bytes freed.
    pub fn remove_objects(&self, digests: &[String]) -> Result<u64> {
        let mut freed = 0;
        for d in digests {
            let dg = Digest::parse(d).ok_or_else(|| StoreError::Unknown("digest", d.clone()))?;
            let p = self.object_path(&dg);
            freed += fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            let _ = fs::remove_file(&p);
            self.db.execute("DELETE FROM objects WHERE digest = ?1", [d])?;
        }
        Ok(freed)
    }

    /// Crash recovery. Safe to run at every open.
    pub fn reconcile(&self) -> Result<ReconcileReport> {
        let mut rep = ReconcileReport::default();
        for e in fs::read_dir(self.root.join("tmp"))? {
            fs::remove_file(e?.path())?;
            rep.partial_writes_removed += 1;
        }
        // Objects present on disk without a metadata row are unreferenced by
        // construction (rows precede refs); quarantine them for diagnostics.
        for shard in fs::read_dir(self.root.join("objects"))? {
            let shard = shard?;
            if !shard.file_type()?.is_dir() {
                continue;
            }
            for f in fs::read_dir(shard.path())? {
                let f = f?;
                let digest =
                    format!("sha256:{}{}", shard.file_name().to_string_lossy(), f.file_name().to_string_lossy());
                let known: Option<i64> =
                    self.db.query_row("SELECT 1 FROM objects WHERE digest = ?1", [&digest], |r| r.get(0)).optional()?;
                if known.is_none() {
                    fs::rename(f.path(), self.root.join("orphans").join(digest.replace(':', "-")))?;
                    rep.orphans_quarantined.push(digest);
                }
            }
        }
        // Rows whose file is missing or corrupt.
        let digests: Vec<String> = {
            let mut st = self.db.prepare("SELECT digest FROM objects WHERE missing = 0")?;
            st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        for d in digests {
            let dg = Digest::parse(&d).expect("stored digest");
            let ok = fs::read(self.object_path(&dg)).map(|b| Digest::of(&b) == dg).unwrap_or(false);
            if !ok {
                // A damaged file is moved out of `objects/` so it can never be
                // read (or re-published over) as if it were the evidence.
                if self.object_path(&dg).exists() {
                    self.quarantine_object(&dg, "content does not match its digest")?;
                }
                self.db.execute("UPDATE objects SET missing = 1 WHERE digest = ?1", [&d])?;
                rep.missing_or_corrupt.push(d);
            }
        }
        // Finalized trials whose record or evidence is gone lose their final status.
        let affected: Vec<String> = {
            let mut st = self.db.prepare(
                "SELECT DISTINCT t.id FROM trials t
                 LEFT JOIN refs r ON r.owner = 'trial:' || t.id
                 LEFT JOIN objects o1 ON o1.digest = t.record
                 LEFT JOIN objects o2 ON o2.digest = r.digest
                 WHERE t.state = 'finalized' AND (o1.missing = 1 OR o2.missing = 1)",
            )?;
            st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        for t in affected {
            self.db.execute("UPDATE trials SET state = 'evidence_missing' WHERE id = ?1", [&t])?;
            rep.trials_invalidated.push(t);
        }
        // A campaign left running/preparing/finalizing by a dead process is
        // interrupted; its running trials are invalid (no unknown half-executed
        // environment is reused).
        let stuck: Vec<String> = {
            let mut st =
                self.db.prepare("SELECT id FROM campaigns WHERE state IN ('preparing', 'running', 'finalizing')")?;
            st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        for c in stuck {
            self.db.execute("UPDATE trials SET state = 'invalid' WHERE campaign = ?1 AND state = 'running'", [&c])?;
            self.db.execute(
                "UPDATE campaigns SET state = 'interrupted', updated_ms = ?2 WHERE id = ?1",
                params![c, now_ms()],
            )?;
            self.event(Some(&c), "reconciled", "interrupted by unclean shutdown")?;
            rep.campaigns_interrupted.push(c);
        }
        Ok(rep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_edges() {
        use CampaignState::*;
        assert!(transition_allowed(Draft, Resolved));
        assert!(!transition_allowed(Draft, Running));
        assert!(!transition_allowed(Completed, Running));
        assert!(transition_allowed(Paused, Running));
        assert!(transition_allowed(Running, Interrupted));
    }

    #[test]
    fn publish_is_idempotent_and_verified() {
        let t = tempfile::tempdir().unwrap();
        let s = Store::open(t.path()).unwrap();
        let a = s.publish(b"evidence", "log").unwrap();
        let b = s.publish(b"evidence", "log").unwrap();
        assert_eq!(a, b);
        assert_eq!(s.read(&a).unwrap(), b"evidence");
        fs::write(s.object_path(&a), b"tampered").unwrap();
        assert!(matches!(s.read(&a), Err(StoreError::CorruptObject(_))));
    }

    #[test]
    fn commit_records_is_all_or_nothing_and_never_overwrites() {
        let t = tempfile::tempdir().unwrap();
        let s = Store::open(t.path()).unwrap();
        let a = s.publish(b"manifest", "assessment").unwrap();
        s.commit_records(&[("assessment:x", "manifest", &a)], &[("assessments", "x", b"row")], &[]).unwrap();
        assert_eq!(s.get_kv("assessments", "x").unwrap().unwrap(), b"row");
        assert_eq!(s.refs("assessment:x").unwrap().len(), 1);
        // An issued record is never overwritten, and a refused commit leaves nothing behind.
        let b = s.publish(b"other", "assessment").unwrap();
        assert!(
            s.commit_records(&[("assessment:y", "manifest", &b)], &[("assessments", "x", b"changed")], &[]).is_err()
        );
        assert_eq!(s.get_kv("assessments", "x").unwrap().unwrap(), b"row");
        assert!(s.refs("assessment:y").unwrap().is_empty());
        // A missing object refuses the whole commit.
        let missing = Digest::of(b"never published");
        assert!(
            s.commit_records(&[("assessment:z", "manifest", &missing)], &[("assessments", "z", b"row")], &[]).is_err()
        );
        assert!(s.get_kv("assessments", "z").unwrap().is_none());
        // A namespace allowed to change can be updated in the same transaction.
        s.commit_records(&[], &[("assessment-index", "x", b"v2")], &["assessment-index"]).unwrap();
        s.commit_records(&[], &[("assessment-index", "x", b"v3")], &["assessment-index"]).unwrap();
        assert_eq!(s.get_kv("assessment-index", "x").unwrap().unwrap(), b"v3");
        s.detach("assessment:x", "manifest").unwrap();
        assert!(s.refs("assessment:x").unwrap().is_empty());
    }

    #[test]
    fn completed_requires_finalized_trials() {
        let t = tempfile::tempdir().unwrap();
        let s = Store::open(t.path()).unwrap();
        s.create_campaign("c1", None).unwrap();
        for st in [CampaignState::Resolved, CampaignState::Preparing, CampaignState::Running, CampaignState::Finalizing]
        {
            s.transition("c1", st).unwrap();
        }
        s.start_trial("t1", "c1", 1).unwrap();
        assert!(s.transition("c1", CampaignState::Completed).is_err());
        let rec = s.publish(b"{}", "trial").unwrap();
        s.finalize_trial("t1", &rec).unwrap();
        s.transition("c1", CampaignState::Completed).unwrap();
    }
}
