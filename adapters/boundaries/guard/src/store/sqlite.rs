//! The SQLite implementation of [`GuardStore`](super::GuardStore): the Guard's durable store: active policy and its fencing
//! generation, the kill switch, decisions, approvals, limit usage and
//! reservations, the intent ledger and bypass records.
//!
//! Every state transition that must not race is one conditional statement or
//! one `BEGIN IMMEDIATE` transaction, so two agents, two threads or two Guard
//! processes on one database file can never both pass on a stale read (Q59).
//! `admit` is the single admission point: fence check, kill switch, approval
//! consumption, limit reservations, intent claim and the durable dispatch
//! record commit together or not at all.

use geo_contracts::*;
use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior, params};
use serde_json::Value as J;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use super::*;
impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        match e.sqlite_error_code() {
            Some(ErrorCode::DiskFull) => StoreError::Full(e.to_string()),
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => StoreError::Busy(e.to_string()),
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => StoreError::Corrupt(e.to_string()),
            Some(
                ErrorCode::SystemIoFailure
                | ErrorCode::CannotOpen
                | ErrorCode::ReadOnly
                | ErrorCode::PermissionDenied
                | ErrorCode::FileLockingProtocolFailed,
            ) => StoreError::Unavailable(e.to_string()),
            _ => StoreError::Other(e.to_string()),
        }
    }
}

impl From<rusqlite::Error> for AdmitError {
    fn from(e: rusqlite::Error) -> Self {
        AdmitError::Store(e.into())
    }
}

type R<T> = Result<T, StoreError>;

pub struct SqliteStore {
    conn: Mutex<Connection>,
    /// Test hook (M5): make every call fail as if the store could not be reached. Never set by the
    /// Guard itself.
    unavailable: std::sync::atomic::AtomicBool,
    /// Where the store lives (free-space checks).
    path: std::path::PathBuf,
    /// The `meta` key of this process's clock high-water mark. One key per replica: a replica
    /// whose clock is behind another's must not be refused for the other's readings (ADR-0052).
    clock_key: String,
}

const SCHEMA: &str = "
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

/// Version 2 (M3, ADR-0039): provider-side facts of an intent, tool-definition pins and the
/// provider events already processed.
const SCHEMA_V2: &str = "
ALTER TABLE intents ADD COLUMN effect TEXT;
ALTER TABLE intents ADD COLUMN confirmed_by TEXT;
ALTER TABLE intents ADD COLUMN first_dispatch_ms INTEGER;
ALTER TABLE intents ADD COLUMN idem_key TEXT;
ALTER TABLE intents ADD COLUMN key_epoch INTEGER;
CREATE INDEX IF NOT EXISTS intents_effect ON intents(ns, provider_effect);
CREATE TABLE IF NOT EXISTS tool_pins(name TEXT PRIMARY KEY, tool TEXT NOT NULL, source TEXT NOT NULL, digest TEXT NOT NULL, state TEXT NOT NULL, pending TEXT, first_seen_ms INTEGER NOT NULL, changed_ms INTEGER, reviewed_by TEXT, reviewed_ms INTEGER, summary TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS tool_defs(digest TEXT PRIMARY KEY, def BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS provider_events(id TEXT PRIMARY KEY, kind TEXT NOT NULL, received_ms INTEGER NOT NULL, effect TEXT, outcome TEXT NOT NULL);
";

/// Version 3 (M4, ADR-0040): what a reviewer is shown about a held call and who may decide it, the
/// approver directory, issued credentials, per-agent stops and policy exceptions.
const SCHEMA_V3: &str = "
ALTER TABLE approvals ADD COLUMN rule TEXT;
ALTER TABLE approvals ADD COLUMN rule_digest TEXT;
ALTER TABLE approvals ADD COLUMN args BLOB;
ALTER TABLE approvals ADD COLUMN amount TEXT;
ALTER TABLE approvals ADD COLUMN policy_version INTEGER;
ALTER TABLE approvals ADD COLUMN role TEXT;
ALTER TABLE approvals ADD COLUMN escalated_ms INTEGER;
ALTER TABLE approvals ADD COLUMN chain TEXT;
CREATE TABLE IF NOT EXISTS roles(id TEXT PRIMARY KEY, spec BLOB NOT NULL, source TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS approvers(id TEXT PRIMARY KEY, spec BLOB NOT NULL, source TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS credentials(id TEXT PRIMARY KEY, kind TEXT NOT NULL, subject TEXT NOT NULL, token_sha256 TEXT NOT NULL UNIQUE, issued_ms INTEGER NOT NULL, expires_ms INTEGER, revoked_ms INTEGER, issued_by TEXT NOT NULL, note TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS agent_kill(agent TEXT PRIMARY KEY, reason TEXT NOT NULL, at_ms INTEGER NOT NULL, by TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS exceptions(id TEXT PRIMARY KEY, tenant TEXT NOT NULL, rule TEXT NOT NULL, until_ms INTEGER NOT NULL, revoked_ms INTEGER, spec BLOB NOT NULL);
";

/// Version 4 (M5, ADR-0041): configured credentials retired for rotation without downtime.
const SCHEMA_V4: &str = "
CREATE TABLE IF NOT EXISTS retired_static(token_sha256 TEXT PRIMARY KEY, kind TEXT NOT NULL, subject TEXT NOT NULL, at_ms INTEGER NOT NULL);
";

/// Version 5 (ADR-0052 slice 6): the nonces of signed approval notifications seen inside the replay window, so a
/// captured notification cannot be sent again even while its timestamp is still fresh.
const SCHEMA_V5: &str = "
CREATE TABLE IF NOT EXISTS notify_nonces(approver TEXT NOT NULL, nonce TEXT NOT NULL, at_ms INTEGER NOT NULL, PRIMARY KEY(approver, nonce));
";

/// Version 6 (ADR-0052 slice 9): the lease of the latest attempt of an intent (the fence is `attempts`), a short lease
/// for the reconciler, and the writes that were refused because their fence was out of date.
const SCHEMA_V6: &str = "
ALTER TABLE intents ADD COLUMN lease_until INTEGER NOT NULL DEFAULT 0;
ALTER TABLE intents ADD COLUMN reconcile_until INTEGER NOT NULL DEFAULT 0;
CREATE TABLE IF NOT EXISTS fenced_writes(id INTEGER PRIMARY KEY AUTOINCREMENT, ns TEXT NOT NULL, tenant TEXT NOT NULL, intent TEXT NOT NULL, writer TEXT NOT NULL, expected_fence INTEGER NOT NULL, current_fence INTEGER NOT NULL, lease_until INTEGER NOT NULL, at_ms INTEGER NOT NULL, to_state TEXT NOT NULL, reason TEXT NOT NULL);
";

/// Version 7 (B37, ADR-0061): approval by several named people. Who asked for a held call (none of them may decide
/// it), how many approvals it needs, and each approver's own decision. A request that needs one approver and names no
/// requester leaves all three empty, as before.
const SCHEMA_V7: &str = "
ALTER TABLE approvals ADD COLUMN requested_by TEXT;
ALTER TABLE approvals ADD COLUMN needed INTEGER;
ALTER TABLE approvals ADD COLUMN votes TEXT;
";

/// Version 8 (ADR-0072): durable multi-dimensional authority leases (with atomic vector budget
/// usage), category-scoped circuit breakers, and verified hardware approval assertions so leases,
/// spent budgets, revocations, paused categories, and hardware-signed approvals survive Guard
/// restarts and serialize cleanly under concurrent calls.
const SCHEMA_V8: &str = "
CREATE TABLE IF NOT EXISTS authority_leases(
    id TEXT PRIMARY KEY,
    parent_lease TEXT,
    tenant TEXT NOT NULL,
    subject TEXT NOT NULL,
    issued_ms INTEGER NOT NULL,
    expires_ms INTEGER NOT NULL,
    revoked_ms INTEGER,
    blob BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS authority_leases_tenant ON authority_leases(tenant, expires_ms);
CREATE TABLE IF NOT EXISTS category_revocations(
    category TEXT PRIMARY KEY,
    revoked INTEGER NOT NULL,
    at_ms INTEGER NOT NULL,
    blob BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS hardware_approvals(
    approval_id TEXT PRIMARY KEY,
    key_id TEXT NOT NULL,
    verified_ms INTEGER NOT NULL,
    assertion BLOB NOT NULL
);
";

/// The store schema this Guard writes. A store with a newer version is refused (it was written by
/// a newer Guard whose records this one cannot read faithfully); an older one is migrated in one
/// transaction.
pub const SCHEMA_VERSION: i64 = 8;

fn migrate(conn: &mut Connection) -> R<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let v: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v > SCHEMA_VERSION {
        return Err(StoreError::Other(format!(
            "this Guard store was written by a newer Guard (schema version {v}; this Guard knows up to {SCHEMA_VERSION}): it is not opened, so nothing in it is misread. Run the newer Guard, or restore a backup made for this version"
        )));
    }
    if v < 1 {
        tx.execute_batch(SCHEMA)?;
    }
    if v < 2 {
        tx.execute_batch(SCHEMA_V2)?;
    }
    if v < 3 {
        tx.execute_batch(SCHEMA_V3)?;
    }
    if v < 4 {
        tx.execute_batch(SCHEMA_V4)?;
    }
    if v < 5 {
        tx.execute_batch(SCHEMA_V5)?;
    }
    if v < 6 {
        tx.execute_batch(SCHEMA_V6)?;
    }
    if v < 7 {
        tx.execute_batch(SCHEMA_V7)?;
    }
    if v < 8 {
        tx.execute_batch(SCHEMA_V8)?;
    }
    if v < SCHEMA_VERSION {
        tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
    }
    tx.commit()?;
    Ok(())
}

fn approval_state(s: &str) -> ApprovalState {
    ApprovalState::parse(s).unwrap_or(ApprovalState::Revoked)
}

impl SqliteStore {
    /// Open (creating) the store. Several Guard processes may share one file:
    /// WAL, a busy timeout and immediate transactions serialize their writes.
    pub fn open(path: &Path, max_page_count: Option<u32>) -> R<SqliteStore> {
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        // M5: the supported topology is one machine with the store on its own disk.
        if let Some(t) = crate::topology::fs_type(path) {
            crate::topology::check_fs_type(&t, path).map_err(StoreError::Other)?;
        }
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        let _: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        conn.execute_batch("PRAGMA synchronous=FULL;")?;
        migrate(&mut conn)?;
        conn.execute("INSERT OR IGNORE INTO meta(k,v) VALUES('generation','0'),('kill','0'),('kill_reason','')", [])?;
        if let Some(n) = max_page_count {
            let _: i64 = conn.query_row(&format!("PRAGMA max_page_count={n}"), [], |r| r.get(0))?;
        }
        // M5: a damaged store is not used (restore it from a backup).
        let check: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        if check != "ok" {
            return Err(StoreError::Corrupt(format!(
                "the Guard's store {} is damaged ({check}); it is not used. Restore it from a backup (geo-guard restore)",
                path.display()
            )));
        }
        Ok(SqliteStore {
            conn: Mutex::new(conn),
            unavailable: Default::default(),
            path: path.to_path_buf(),
            clock_key: "clock_hw".into(),
        })
    }

    /// Test hook (M5): simulate a store that cannot be reached.
    pub fn simulate_unavailable(&self, on: bool) {
        self.unavailable.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    fn reachable(&self) -> R<()> {
        if self.unavailable.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(StoreError::Unavailable("the store cannot be reached (simulated)".into()));
        }
        Ok(())
    }

    /// Bytes free on the store's disk.
    pub fn free_bytes(&self) -> Option<u64> {
        crate::topology::free_bytes(&self.path)
    }

    /// The schema version of this store.
    pub fn schema_version(&self) -> R<i64> {
        Ok(self.c().query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// Keep the clock high-water mark of replica `id` apart from every other replica's. With no
    /// replica id the single shared mark is used, which assumes one Guard process per store.
    pub fn for_replica(mut self, id: Option<&str>) -> SqliteStore {
        self.clock_key = match id {
            Some(r) if !r.is_empty() => format!("clock_hw:{r}"),
            _ => "clock_hw".into(),
        };
        self
    }

    /// The highest clock reading this replica has recorded (M5, rollback detection).
    pub fn clock_high_water(&self) -> R<u64> {
        let v: Option<String> =
            self.c().query_row("SELECT v FROM meta WHERE k=?1", [&self.clock_key], |r| r.get(0)).optional()?;
        Ok(v.and_then(|v| v.parse().ok()).unwrap_or(0))
    }

    /// A consistent copy of the store at `to` (M5 backups): SQLite's `VACUUM INTO`.
    pub fn snapshot_to(&self, to: &Path) -> R<()> {
        self.reachable()?;
        let p = to.to_string_lossy().replace('\'', "''");
        self.c().execute_batch(&format!("VACUUM INTO '{p}'"))?;
        Ok(())
    }

    /// Retire a credential written in the configuration from `at_ms` on (M5 rotation without
    /// downtime: a new credential is issued first, then the configured one stops working).
    pub fn retire_static(&self, kind: &str, subject: &str, token_sha256: &str, at_ms: u64) -> R<()> {
        self.c().execute(
            "INSERT OR REPLACE INTO retired_static(token_sha256, kind, subject, at_ms) VALUES(?1,?2,?3,?4)",
            params![token_sha256, kind, subject, at_ms as i64],
        )?;
        Ok(())
    }

    /// When a configured credential stops (or stopped) working, if it was retired.
    pub fn static_retired_at(&self, token_sha256: &str) -> R<Option<u64>> {
        let v: Option<i64> = self
            .c()
            .query_row("SELECT at_ms FROM retired_static WHERE token_sha256=?1", [token_sha256], |r| r.get(0))
            .optional()?;
        Ok(v.map(|v| v as u64))
    }

    /// End an issued credential at a time (now: revoked; later: it expires then).
    pub fn expire_credential(&self, id: &str, at_ms: u64) -> R<bool> {
        let n = self.c().execute(
            "UPDATE credentials SET expires_ms=CASE WHEN expires_ms IS NULL OR expires_ms>?1 THEN ?1 ELSE expires_ms END WHERE id=?2 AND revoked_ms IS NULL",
            params![at_ms as i64, id],
        )?;
        Ok(n == 1)
    }

    fn c(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ------------------------------------------------------------ policy

    pub fn generation(&self) -> R<u64> {
        let v: String = self.c().query_row("SELECT v FROM meta WHERE k='generation'", [], |r| r.get(0))?;
        Ok(v.parse().unwrap_or(0))
    }

    pub fn active(&self) -> R<Option<Active>> {
        self.reachable()?;
        let c = self.c();
        let gn: String = c.query_row("SELECT v FROM meta WHERE k='generation'", [], |r| r.get(0))?;
        let digest: Option<String> =
            c.query_row("SELECT v FROM meta WHERE k='active_digest'", [], |r| r.get(0)).optional()?;
        let Some(digest) = digest else { return Ok(None) };
        let bytes: Vec<u8> = c.query_row("SELECT bytes FROM bundles WHERE digest=?1", [&digest], |r| r.get(0))?;
        let bundle = PolicyBundle::decode(&bytes).map_err(|e| StoreError::Other(format!("stored bundle: {e}")))?;
        let activated: Option<i64> = c
            .query_row("SELECT max(at_ms) FROM policy_log WHERE digest=?1", [&digest], |r| r.get(0))
            .optional()?
            .flatten();
        Ok(Some(Active {
            generation: gn.parse().unwrap_or(0),
            digest: Digest::parse(&digest).ok_or_else(|| StoreError::Other("stored digest".into()))?,
            bundle,
            activated_ms: activated.unwrap_or(0) as u64,
        }))
    }

    /// The bundle history, newest first: (digest, version).
    pub fn history(&self) -> R<Vec<(Digest, u64, String)>> {
        let c = self.c();
        let mut st = c.prepare("SELECT digest, version, tenant FROM bundles ORDER BY rowid DESC")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?;
        Ok(rows.filter_map(|r| r.ok()).filter_map(|(d, v, t)| Some((Digest::parse(&d)?, v as u64, t))).collect())
    }

    /// Make a verified bundle the active policy and advance the fencing
    /// generation. A stale deployment (a version no newer than the active one
    /// that is not a rollback to a stored bundle) is refused.
    pub fn activate(&self, bundle: &PolicyBundle, action: &str, now_ms: u64) -> R<(u64, Digest)> {
        let digest = geo_rules::guard::digest(bundle);
        let mut c = self.c();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active: Option<String> =
            tx.query_row("SELECT v FROM meta WHERE k='active_digest'", [], |r| r.get(0)).optional()?;
        if active.as_deref() == Some(digest.as_str()) {
            let g: String = tx.query_row("SELECT v FROM meta WHERE k='generation'", [], |r| r.get(0))?;
            return Ok((g.parse().unwrap_or(0), digest));
        }
        let known: bool =
            tx.query_row("SELECT 1 FROM bundles WHERE digest=?1", [digest.as_str()], |_| Ok(())).optional()?.is_some();
        if let Some(a) = &active {
            let at: String = tx.query_row("SELECT tenant FROM bundles WHERE digest=?1", [a], |r| r.get(0))?;
            if at != bundle.tenant.as_str() {
                return Err(StoreError::Other(format!(
                    "bundle is for tenant {}, this store serves {at}",
                    bundle.tenant
                )));
            }
            let av: i64 = tx.query_row("SELECT version FROM bundles WHERE digest=?1", [a], |r| r.get(0))?;
            let is_rollback = action == "rollback" && known;
            if !is_rollback && (bundle.version as i64) <= av {
                return Err(StoreError::Other(format!(
                    "stale deployment refused: bundle version {} is not newer than the active version {av}",
                    bundle.version
                )));
            }
        }
        tx.execute(
            "INSERT OR IGNORE INTO bundles(digest, version, tenant, bytes, added_ms) VALUES(?1,?2,?3,?4,?5)",
            params![digest.as_str(), bundle.version as i64, bundle.tenant.as_str(), bundle.encode(), now_ms as i64],
        )?;
        tx.execute(
            "INSERT INTO policy_log(digest, action, at_ms, note) VALUES(?1,?2,?3,?4)",
            params![digest.as_str(), action, now_ms as i64, format!("version {}", bundle.version)],
        )?;
        let gn: i64 = tx.query_row("SELECT max(gen) FROM policy_log", [], |r| r.get(0))?;
        tx.execute("INSERT OR REPLACE INTO meta(k,v) VALUES('generation', ?1)", [gn.to_string()])?;
        tx.execute("INSERT OR REPLACE INTO meta(k,v) VALUES('active_digest', ?1)", [digest.as_str()])?;
        tx.commit()?;
        Ok((gn as u64, digest))
    }

    pub fn bundle_bytes(&self, d: &Digest) -> R<Option<Vec<u8>>> {
        Ok(self.c().query_row("SELECT bytes FROM bundles WHERE digest=?1", [d.as_str()], |r| r.get(0)).optional()?)
    }

    pub fn kill(&self) -> R<(bool, String)> {
        let c = self.c();
        let on: String = c.query_row("SELECT v FROM meta WHERE k='kill'", [], |r| r.get(0))?;
        let why: String = c.query_row("SELECT v FROM meta WHERE k='kill_reason'", [], |r| r.get(0))?;
        Ok((on == "1", why))
    }

    /// Engage or release the kill switch. Both advance the generation, so a
    /// call evaluated before the change cannot be admitted after it.
    pub fn set_kill(&self, on: bool, reason: &str, now_ms: u64) -> R<u64> {
        let mut c = self.c();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO policy_log(digest, action, at_ms, note) VALUES(NULL,?1,?2,?3)",
            params![if on { "kill_on" } else { "kill_off" }, now_ms as i64, reason],
        )?;
        let gn: i64 = tx.query_row("SELECT max(gen) FROM policy_log", [], |r| r.get(0))?;
        tx.execute("INSERT OR REPLACE INTO meta(k,v) VALUES('generation', ?1)", [gn.to_string()])?;
        tx.execute("INSERT OR REPLACE INTO meta(k,v) VALUES('kill', ?1)", [if on { "1" } else { "0" }])?;
        tx.execute("INSERT OR REPLACE INTO meta(k,v) VALUES('kill_reason', ?1)", [reason])?;
        tx.commit()?;
        Ok(gn as u64)
    }

    // --------------------------------------------------------- decisions

    /// Insert or replace a decision (a decision is rewritten as its dispatch
    /// and settlement progress).
    pub fn save_decision(&self, d: &GuardDecision, settled: bool, status: Option<u16>) -> R<()> {
        self.reachable()?;
        save_decision(&self.c(), d, settled, status)
    }

    pub fn decisions(&self, limit: usize) -> R<Vec<GuardDecision>> {
        let c = self.c();
        let mut st = c.prepare("SELECT blob FROM decisions ORDER BY at_ms DESC, rowid DESC LIMIT ?1")?;
        let rows = st.query_map([limit as i64], |r| r.get::<_, Vec<u8>>(0))?;
        Ok(rows.filter_map(|b| b.ok()).filter_map(|b| GuardDecision::decode(&b).ok()).collect())
    }

    pub fn decisions_after(&self, after_seq: u64, limit: usize) -> R<DecisionPage> {
        let limit = limit.clamp(1, 2000);
        if after_seq > i64::MAX as u64 {
            return Ok(DecisionPage { decisions: vec![], has_more: false, next_after_seq: after_seq });
        }
        let c = self.c();
        let mut st = c.prepare("SELECT rowid, blob FROM decisions WHERE rowid > ?1 ORDER BY rowid ASC LIMIT ?2")?;
        let rows = st.query_map(params![after_seq as i64, (limit + 1) as i64], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
        })?;
        let mut items: Vec<(u64, GuardDecision)> = vec![];
        for r in rows {
            let (seq, blob) = r?;
            if let Ok(d) = GuardDecision::decode(&blob) {
                items.push((seq as u64, d));
            }
        }
        let has_more = items.len() > limit;
        if has_more {
            items.truncate(limit);
        }
        let next_after_seq = items.last().map_or(after_seq, |(s, _)| *s);
        Ok(DecisionPage { decisions: items, has_more, next_after_seq })
    }

    pub fn decision(&self, id: &str) -> R<Option<GuardDecision>> {
        let b: Option<Vec<u8>> =
            self.c().query_row("SELECT blob FROM decisions WHERE id=?1", [id], |r| r.get(0)).optional()?;
        Ok(b.and_then(|b| GuardDecision::decode(&b).ok()))
    }

    pub fn count_decisions(&self) -> R<u64> {
        Ok(self.c().query_row("SELECT count(*) FROM decisions", [], |r| r.get::<_, i64>(0))? as u64)
    }

    /// Decisions dispatched and not yet settled: effects the Guard sent whose
    /// outcome it has not recorded (in flight, or lost in a crash).
    pub fn in_flight(&self) -> R<Vec<GuardDecision>> {
        let c = self.c();
        let mut st = c.prepare("SELECT blob FROM decisions WHERE dispatched=1 AND settled=0 ORDER BY at_ms")?;
        let rows = st.query_map([], |r| r.get::<_, Vec<u8>>(0))?;
        Ok(rows.filter_map(|b| b.ok()).filter_map(|b| GuardDecision::decode(&b).ok()).collect())
    }

    // --------------------------------------------------------- approvals

    /// A pending approval for exactly this call, principal, tenant and policy
    /// (one per call: repeating a held call finds it again).
    pub fn pending_for(
        &self,
        tenant: &Id,
        principal: &Id,
        call: &Digest,
        policy: &Digest,
        now_ms: u64,
    ) -> R<Option<ApprovalRequest>> {
        let c = self.c();
        let r = c
            .query_row(
                "SELECT id FROM approvals WHERE tenant=?1 AND principal=?2 AND call=?3 AND policy=?4 AND state='pending' AND expires_at_ms>?5 ORDER BY requested_at_ms DESC LIMIT 1",
                params![tenant.as_str(), principal.as_str(), call.as_str(), policy.as_str(), now_ms as i64],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        drop(c);
        match r {
            Some(id) => self.approval(&id),
            None => Ok(None),
        }
    }

    /// The newest denial of exactly this call decided after `since_ms` (the policy is not part of it: a person's no is about
    /// the call). See [`GuardStore::denied_since`].
    pub fn denied_since(
        &self,
        tenant: &Id,
        principal: &Id,
        call: &Digest,
        since_ms: u64,
    ) -> R<Option<ApprovalRequest>> {
        let id: Option<String> = self
            .c()
            .query_row(
                "SELECT id FROM approvals WHERE tenant=?1 AND principal=?2 AND call=?3 AND state='denied' AND decided_at_ms>?4 ORDER BY decided_at_ms DESC LIMIT 1",
                params![tenant.as_str(), principal.as_str(), call.as_str(), since_ms as i64],
                |r| r.get(0),
            )
            .optional()?;
        match id {
            Some(id) => self.approval(&id),
            None => Ok(None),
        }
    }

    /// An approved, unexpired, unconsumed approval for exactly this call.
    pub fn usable_approval(
        &self,
        tenant: &Id,
        principal: &Id,
        call: &Digest,
        policy: &Digest,
        now_ms: u64,
    ) -> R<Option<ApprovalRequest>> {
        let id: Option<String> = self
            .c()
            .query_row(
                "SELECT id FROM approvals WHERE tenant=?1 AND principal=?2 AND call=?3 AND policy=?4 AND state='approved' AND expires_at_ms>?5 ORDER BY decided_at_ms LIMIT 1",
                params![tenant.as_str(), principal.as_str(), call.as_str(), policy.as_str(), now_ms as i64],
                |r| r.get(0),
            )
            .optional()?;
        match id {
            Some(id) => self.approval(&id),
            None => Ok(None),
        }
    }

    /// Record a new approval request; `chain` is its escalation chain (M4), starting with the role
    /// it is assigned to.
    pub fn create_approval(&self, a: &ApprovalRequest, chain: &[Id]) -> R<()> {
        self.c().execute(
            "INSERT INTO approvals(id,tenant,principal,tool,operation,call,policy,state,requested_at_ms,expires_at_ms,approver,decided_at_ms,consumed_by,summary,rule,rule_digest,args,amount,policy_version,role,escalated_ms,chain,requested_by,needed,votes) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,NULL,NULL,NULL,?11,?12,?13,?14,?15,?16,?17,NULL,?18,?19,?20,?21)",
            params![
                a.id.as_str(),
                a.tenant.as_str(),
                a.principal.as_str(),
                a.tool.as_str(),
                a.operation,
                a.call.as_str(),
                a.policy.as_str(),
                a.state.as_str(),
                a.requested_at_ms as i64,
                a.expires_at_ms as i64,
                a.summary,
                a.rule.as_ref().map(|r| r.as_str()),
                a.rule_digest.as_ref().map(|d| d.as_str()),
                a.arguments.as_ref().map(|m| Value::Map(m.clone()).encode()),
                a.amount.as_ref().map(|v| String::from_utf8_lossy(&v.encode()).into_owned()),
                a.policy_version.map(|v| v as i64),
                a.role.as_ref().map(|r| r.as_str()),
                serde_json::to_string(&chain.iter().map(|c| c.as_str()).collect::<Vec<_>>()).unwrap_or_default(),
                super::ids_text(&a.requested_by),
                a.approvals_needed.map(|n| n as i64),
                super::votes_text(&a.votes),
            ],
        )?;
        Ok(())
    }

    /// The escalation chain of an approval (empty for one made before roles existed).
    pub fn approval_chain(&self, id: &str) -> R<Vec<Id>> {
        let t: Option<Option<String>> =
            self.c().query_row("SELECT chain FROM approvals WHERE id=?1", [id], |r| r.get(0)).optional()?;
        let names: Vec<String> = t.flatten().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Ok(names.into_iter().filter_map(|n| Id::new(n).ok()).collect())
    }

    /// Move a pending approval to the next role of its chain (time-based escalation).
    pub fn escalate(&self, id: &str, to: &Id, now_ms: u64) -> R<bool> {
        let n = self.c().execute(
            "UPDATE approvals SET role=?1, escalated_ms=?2 WHERE id=?3 AND state='pending'",
            params![to.as_str(), now_ms as i64, id],
        )?;
        Ok(n == 1)
    }

    pub fn approval(&self, id: &str) -> R<Option<ApprovalRequest>> {
        let c = self.c();
        let r = c
            .query_row(&format!("SELECT {APPROVAL_COLS} FROM approvals WHERE id=?1"), [id], row_approval)
            .optional()?;
        Ok(r.flatten())
    }

    pub fn approvals(&self, state: Option<&str>, limit: usize) -> R<Vec<ApprovalRequest>> {
        let c = self.c();
        let sql = format!(
            "SELECT {APPROVAL_COLS} FROM approvals WHERE (?1 IS NULL OR state=?1) ORDER BY requested_at_ms DESC, rowid DESC LIMIT ?2"
        );
        let mut st = c.prepare(&sql)?;
        let rows = st.query_map(params![state, limit as i64], row_approval)?;
        Ok(rows.filter_map(|r| r.ok()).flatten().collect())
    }

    /// Approve or deny a pending, unexpired approval. One conditional update:
    /// only `pending` moves, so a second decision (or a decision after expiry,
    /// revocation or consumption) changes nothing and reports why.
    pub fn decide(&self, id: &str, approve: bool, approver: &Id, now_ms: u64) -> R<Result<ApprovalRequest, String>> {
        let n = self.c().execute(
            "UPDATE approvals SET state=?1, approver=?2, decided_at_ms=?3 WHERE id=?4 AND state='pending' AND expires_at_ms>?3",
            params![if approve { "approved" } else { "denied" }, approver.as_str(), now_ms as i64, id],
        )?;
        let a = self.approval(id)?;
        Ok(match (n, a) {
            (1, Some(a)) => Ok(a),
            (_, None) => Err(format!("no approval {id}")),
            (_, Some(a)) if a.state == ApprovalState::Pending => {
                Err(format!("approval {id} expired before it was decided"))
            }
            (_, Some(a)) => Err(format!("approval {id} is already {}", a.state.as_str())),
        })
    }

    /// B37: one approver's vote, read and written in one immediate transaction (see [`super::apply_vote`]).
    pub fn vote(&self, id: &str, v: &ApprovalVote, now_ms: u64) -> R<Result<ApprovalRequest, String>> {
        let mut c = self.c();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(a) = tx
            .query_row(&format!("SELECT {APPROVAL_COLS} FROM approvals WHERE id=?1"), [id], row_approval)
            .optional()?
            .flatten()
        else {
            return Ok(Err(format!("no approval {id}")));
        };
        let out = match super::apply_vote(&a, v, now_ms) {
            Ok(out) => out,
            Err(m) => return Ok(Err(m)),
        };
        tx.execute(
            "UPDATE approvals SET state=?1, approver=?2, decided_at_ms=?3, votes=?4 WHERE id=?5 AND state='pending'",
            params![
                out.state.as_str(),
                out.approver.as_ref().map(|x| x.as_str()),
                out.decided_at_ms.map(|d| d as i64),
                super::votes_text(&out.votes),
                id
            ],
        )?;
        tx.commit()?;
        Ok(Ok(out))
    }

    /// B37: add requesters to a pending request.
    pub fn add_requesters(&self, id: &str, who: &[Id]) -> R<()> {
        let mut c = self.c();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let have: Option<Option<String>> = tx
            .query_row("SELECT requested_by FROM approvals WHERE id=?1 AND state='pending'", [id], |r| r.get(0))
            .optional()?;
        let Some(have) = have else { return Ok(()) };
        if let Some(all) = super::with_requesters(&super::ids_from(have), who) {
            tx.execute(
                "UPDATE approvals SET requested_by=?1 WHERE id=?2 AND state='pending'",
                params![super::ids_text(&Some(all)), id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Revoke an approval that has not been consumed.
    pub fn revoke(&self, id: &str, approver: &Id, now_ms: u64) -> R<Result<ApprovalRequest, String>> {
        let n = self.c().execute(
            "UPDATE approvals SET state='revoked', approver=?1, decided_at_ms=?2 WHERE id=?3 AND state IN ('pending','approved')",
            params![approver.as_str(), now_ms as i64, id],
        )?;
        let a = self.approval(id)?;
        Ok(match (n, a) {
            (1, Some(a)) => Ok(a),
            (_, None) => Err(format!("no approval {id}")),
            (_, Some(a)) => Err(format!("approval {id} is already {}", a.state.as_str())),
        })
    }

    // -------------------------------------------------------- admission

    /// The one admission point (see the module docs). On success the decision
    /// is durably recorded as dispatched-and-unsettled, approvals are
    /// consumed, limits reserved and the intent claimed; on any error nothing
    /// changed.
    pub fn admit(&self, a: &Admission<'_>) -> Result<Admitted, AdmitError> {
        self.reachable()?;
        let mut c = self.c();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let gn: String = tx.query_row("SELECT v FROM meta WHERE k='generation'", [], |r| r.get(0))?;
        let gn: u64 = gn.parse().unwrap_or(0);
        if gn != a.generation {
            return Err(AdmitError::Fenced { evaluated: a.generation, current: gn });
        }
        let (kill, why): (String, String) = (
            tx.query_row("SELECT v FROM meta WHERE k='kill'", [], |r| r.get(0))?,
            tx.query_row("SELECT v FROM meta WHERE k='kill_reason'", [], |r| r.get(0))?,
        );
        if kill == "1" {
            return Err(AdmitError::KillSwitch(why));
        }
        // M4: a per-agent stop fences only that agent's calls (no generation change, so other
        // agents' decisions are not fenced).
        let agent = a.decision.principal.workload.as_str();
        let stopped: Option<String> =
            tx.query_row("SELECT reason FROM agent_kill WHERE agent=?1", [agent], |r| r.get(0)).optional()?;
        if let Some(reason) = stopped {
            return Err(AdmitError::KillSwitch(format!(
                "agent {agent} is stopped{}",
                if reason.is_empty() { String::new() } else { format!(": {reason}") }
            )));
        }
        let now = a.now_ms as i64;
        if let Some(u) = &a.approval {
            // Recheck at use: exactly this call, principal, tenant, operation and
            // policy, still approved, unexpired and unconsumed.
            let n = tx.execute(
                "UPDATE approvals SET state='consumed', consumed_by=?1 WHERE id=?2 AND state='approved' AND expires_at_ms>?3 AND tenant=?4 AND principal=?5 AND tool=?6 AND operation=?7 AND call=?8 AND policy=?9",
                params![a.decision.id.as_str(), u.id.as_str(), now, u.tenant.as_str(), u.principal.as_str(), u.tool.as_str(), u.operation, u.call.as_str(), u.policy.as_str()],
            )?;
            if n == 1 {
                // M4: the approval is used only if whoever gave it still may: an approver who was
                // removed, or whose roles no longer cover this call (a narrowed role, a lowered
                // limit), does not authorize it any more.
                if let Err(w) = recheck_authority(&tx, u.id.as_str()) {
                    return Err(AdmitError::ApprovalUnusable(w));
                }
            }
            if n != 1 {
                let st: Option<String> = tx
                    .query_row("SELECT state FROM approvals WHERE id=?1", [u.id.as_str()], |r| r.get(0))
                    .optional()?;
                return Err(AdmitError::ApprovalUnusable(match st.as_deref() {
                    None => format!("approval {} does not exist", u.id),
                    Some("approved") => format!(
                        "approval {} is not valid for this call, principal, tenant or policy, or has expired",
                        u.id
                    ),
                    Some(s) => format!("approval {} is {s}", u.id),
                }));
            }
            let cons = ApprovalConsumption {
                approval: u.id.clone(),
                decision: a.decision.id.clone(),
                call: u.call.clone(),
                policy: u.policy.clone(),
                principal: u.principal.clone(),
                tenant: u.tenant.clone(),
                at_ms: a.now_ms,
            };
            tx.execute(
                "INSERT INTO consumptions(approval, blob) VALUES(?1,?2)",
                params![u.id.as_str(), cons.encode()],
            )?;
        }
        let mut reservations = vec![];
        for l in &a.limits {
            tx.execute("INSERT OR IGNORE INTO usage(k, used) VALUES(?1, 0)", [&l.key])?;
            let n = tx.execute(
                "UPDATE usage SET used = used + ?1 WHERE k=?2 AND used + ?1 <= ?3",
                params![l.amount_micros, l.key, l.cap_micros],
            )?;
            if n != 1 {
                let used: i64 = tx.query_row("SELECT used FROM usage WHERE k=?1", [&l.key], |r| r.get(0))?;
                return Err(AdmitError::LimitExceeded {
                    limit: l.limit.clone(),
                    key: l.key.clone(),
                    used,
                    cap: l.cap_micros,
                    requested: l.amount_micros,
                });
            }
            let rid = crate::util::id(format!("rv-{}-{}", a.decision.id, reservations.len()));
            tx.execute(
                "INSERT INTO reservations(id,tenant,limit_id,k,amount,cap,amount_v,cap_v,state,decision) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'reserved',?9)",
                params![rid.as_str(), a.decision.principal.tenant.as_ref().map_or("", |t| t.as_str()), l.limit.as_str(), l.key, l.amount_micros, l.cap_micros,
                    String::from_utf8_lossy(&l.value.encode()).to_string(), String::from_utf8_lossy(&l.cap.encode()).to_string(), a.decision.id.as_str()],
            )?;
            reservations.push(rid);
        }
        // ADR-0072: charge the AuthorityLease vector budgets inside the same IMMEDIATE
        // transaction so concurrent calls cannot double-spend a lease, and a failed admission
        // (intent conflict / fence / limit) rolls back the budget charge atomically.
        if let Some(charge) = &a.authority_lease {
            charge_lease_in_tx(&tx, charge, a.now_ms)?;
        }
        let fence = match &a.intent {
            Some(i) => Some(claim_intent(&tx, i, a)?),
            None => None,
        };
        let mut d = a.decision.clone();
        d.reservations = reservations.clone();
        save_decision(&tx, &d, false, None)?;
        // M5: remember the latest clock reading an admission used (rollback detection).
        tx.execute(
            "INSERT INTO meta(k,v) VALUES(?2, ?1) ON CONFLICT(k) DO UPDATE SET v=CASE WHEN CAST(v AS INTEGER) < CAST(?1 AS INTEGER) THEN ?1 ELSE v END",
            params![a.now_ms.to_string(), self.clock_key],
        )?;
        tx.commit()?;
        Ok(Admitted { reservations, fence })
    }

    /// Settle a decision's reservations: committed keeps the capacity,
    /// released returns it (only ever from `reserved`, once), unknown keeps it
    /// held until reconciliation.
    pub fn settle_reservations(&self, decision: &str, to: ReservationState, guard: Option<FenceGuard<'_>>) -> R<()> {
        let mut c = self.c();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(g) = guard
            && !fence_stands(&tx, &g, to.as_str())?
        {
            return Ok(());
        }
        let rows: Vec<(String, String, i64)> = {
            let mut st = tx.prepare(
                "SELECT id, k, amount FROM reservations WHERE decision=?1 AND state IN ('reserved','unknown')",
            )?;
            st.query_map([decision], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.filter_map(|r| r.ok()).collect()
        };
        for (id, k, amount) in rows {
            let from_ok = tx.execute(
                "UPDATE reservations SET state=?1 WHERE id=?2 AND state IN ('reserved','unknown')",
                params![to.as_str(), id],
            )?;
            if from_ok == 1 && to == ReservationState::Released {
                tx.execute("UPDATE usage SET used = used - ?1 WHERE k=?2", params![amount, k])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn usage(&self, key: &str) -> R<i64> {
        Ok(self.c().query_row("SELECT used FROM usage WHERE k=?1", [key], |r| r.get(0)).optional()?.unwrap_or(0))
    }

    /// Shadow accounting (never touches enforcement usage): add and report
    /// whether the total is over the cap.
    pub fn shadow_add(&self, key: &str, amount: i64, cap: i64) -> R<(i64, bool)> {
        let mut c = self.c();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("INSERT OR IGNORE INTO usage(k, used) VALUES(?1, 0)", [key])?;
        let before: i64 = tx.query_row("SELECT used FROM usage WHERE k=?1", [key], |r| r.get(0))?;
        tx.execute("UPDATE usage SET used = used + ?1 WHERE k=?2", params![amount, key])?;
        tx.commit()?;
        Ok((before, before + amount > cap))
    }

    pub fn reservations(&self, decision: &str) -> R<Vec<Reservation>> {
        let c = self.c();
        let mut st =
            c.prepare("SELECT id,tenant,limit_id,k,amount_v,cap_v,state,decision FROM reservations WHERE decision=?1")?;
        let rows = st.query_map([decision], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?;
        let mut out = vec![];
        for (id, tenant, limit, key, amount, cap, state, decision) in rows.flatten() {
            let (Ok(id), Ok(tenant), Ok(limit), Ok(decision), Ok(amount), Ok(cap), Some(state)) = (
                Id::new(id),
                Id::new(tenant),
                Id::new(limit),
                Id::new(decision),
                Value::decode(amount.as_bytes()),
                Value::decode(cap.as_bytes()),
                ReservationState::parse(&state),
            ) else {
                continue;
            };
            out.push(Reservation { id, tenant, limit, key, amount, cap, state, decision });
        }
        Ok(out)
    }

    // ----------------------------------------------------------- intents

    pub fn intent(&self, ns: &str, tenant: &Id, intent: &Id) -> R<Option<IntentRow>> {
        let c = self.c();
        let r = c
            .query_row(
                &format!("SELECT {INTENT_COLS} FROM intents WHERE ns=?1 AND tenant=?2 AND intent=?3"),
                params![ns, tenant.as_str(), intent.as_str()],
                row_intent,
            )
            .optional()?;
        Ok(r.flatten())
    }

    /// The intent whose provider record has this id (a provider event names the record).
    pub fn intent_by_effect(&self, ns: &str, effect: &str) -> R<Option<IntentRow>> {
        let c = self.c();
        let r = c
            .query_row(
                &format!("SELECT {INTENT_COLS} FROM intents WHERE ns=?1 AND provider_effect=?2 ORDER BY updated_ms DESC LIMIT 1"),
                params![ns, effect],
                row_intent,
            )
            .optional()?;
        Ok(r.flatten())
    }

    /// Enforced intents whose outcome is uncertain or only acknowledged, last changed at or
    /// before `cutoff_ms` (younger ones may still be in flight).
    pub fn intents_to_reconcile(&self, cutoff_ms: u64, limit: usize) -> R<Vec<IntentRow>> {
        let c = self.c();
        let mut st = c.prepare(&format!(
            "SELECT {INTENT_COLS} FROM intents WHERE ns='enforce' AND state IN ('dispatched','outcome_unknown','acknowledged') AND updated_ms<=?1 ORDER BY updated_ms LIMIT ?2"
        ))?;
        let rows = st.query_map(params![cutoff_ms as i64, limit as i64], row_intent)?;
        Ok(rows.filter_map(|r| r.ok()).flatten().collect())
    }

    /// The rows `intents_to_reconcile` would return, each with a short reconcile lease taken (the single writer of a
    /// SQLite file makes this one transaction).
    pub fn claim_for_reconcile(&self, now_ms: u64, cutoff_ms: u64, limit: usize, lease_ms: u64) -> R<Vec<IntentRow>> {
        let mut c = self.c();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows: Vec<IntentRow> = {
            let mut st = tx.prepare(&format!(
                "SELECT {INTENT_COLS} FROM intents WHERE ns='enforce' AND state IN ('dispatched','outcome_unknown','acknowledged') AND updated_ms<=?1 AND lease_until<?2 AND reconcile_until<?2 ORDER BY updated_ms LIMIT ?3"
            ))?;
            st.query_map(params![cutoff_ms as i64, now_ms as i64, limit as i64], row_intent)?
                .filter_map(|r| r.ok())
                .flatten()
                .collect()
        };
        for r in &rows {
            tx.execute(
                "UPDATE intents SET reconcile_until=?1 WHERE ns='enforce' AND tenant=?2 AND intent=?3",
                params![now_ms.saturating_add(lease_ms) as i64, r.record.tenant.as_str(), r.record.intent.as_str()],
            )?;
        }
        tx.commit()?;
        Ok(rows)
    }

    /// Writes that were refused because the writer's fence was out of date or the attempt's lease was still live.
    pub fn fenced_writes(&self, limit: usize) -> R<Vec<J>> {
        let c = self.c();
        let mut st = c.prepare("SELECT ns, tenant, intent, writer, expected_fence, current_fence, lease_until, at_ms, to_state, reason FROM fenced_writes ORDER BY id DESC LIMIT ?1")?;
        let rows = st.query_map([limit as i64], |r| {
            Ok(serde_json::json!({"ns": r.get::<_, String>(0)?, "tenant": r.get::<_, String>(1)?, "intent": r.get::<_, String>(2)?,
                "writer": r.get::<_, String>(3)?, "expected_fence": r.get::<_, i64>(4)?, "current_fence": r.get::<_, i64>(5)?,
                "lease_until_ms": r.get::<_, i64>(6)?.to_string(), "at_ms": r.get::<_, i64>(7)?.to_string(),
                "to_state": r.get::<_, String>(8)?, "reason": r.get::<_, String>(9)?}))
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    /// Record a provider event id; false when it was already processed (a duplicate delivery).
    pub fn record_provider_event(
        &self,
        id: &str,
        kind: &str,
        now_ms: u64,
        effect: Option<&str>,
        outcome: &str,
    ) -> R<bool> {
        let n = self.c().execute(
            "INSERT OR IGNORE INTO provider_events(id, kind, received_ms, effect, outcome) VALUES(?1,?2,?3,?4,?5)",
            params![id, kind, now_ms as i64, effect, outcome],
        )?;
        Ok(n == 1)
    }

    /// Remember the nonce of a signed notification. Returns false when this approver already used it (a replay).
    /// Nonces older than `keep_ms` are forgotten: a notification that old is refused by its timestamp anyway.
    pub fn use_notify_nonce(&self, approver: &str, nonce: &str, at_ms: u64, now_ms: u64, keep_ms: u64) -> R<bool> {
        let c = self.c();
        c.execute("DELETE FROM notify_nonces WHERE at_ms < ?1", params![now_ms.saturating_sub(keep_ms) as i64])?;
        let n = c.execute(
            "INSERT OR IGNORE INTO notify_nonces(approver, nonce, at_ms) VALUES(?1,?2,?3)",
            params![approver, nonce, at_ms as i64],
        )?;
        Ok(n == 1)
    }

    pub fn set_provider_event_outcome(&self, id: &str, outcome: &str) -> R<()> {
        self.c().execute("UPDATE provider_events SET outcome=?1 WHERE id=?2", params![outcome, id])?;
        Ok(())
    }

    pub fn provider_events(&self, limit: usize) -> R<Vec<J>> {
        let c = self.c();
        let mut st = c.prepare("SELECT id, kind, received_ms, effect, outcome FROM provider_events ORDER BY received_ms DESC, rowid DESC LIMIT ?1")?;
        let rows = st.query_map([limit as i64], |r| {
            Ok(serde_json::json!({"id": r.get::<_, String>(0)?, "kind": r.get::<_, String>(1)?,
                "received_ms": r.get::<_, i64>(2)?.to_string(), "effect": r.get::<_, Option<String>>(3)?, "outcome": r.get::<_, String>(4)?}))
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    pub fn intents(&self, ns: &str, limit: usize) -> R<Vec<IntentRecord>> {
        let ids: Vec<(String, String)> = {
            let c = self.c();
            let mut st =
                c.prepare("SELECT tenant, intent FROM intents WHERE ns=?1 ORDER BY updated_ms DESC LIMIT ?2")?;
            st.query_map(params![ns, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?.filter_map(|r| r.ok()).collect()
        };
        let mut out = vec![];
        for (t, i) in ids {
            if let (Ok(t), Ok(i)) = (Id::new(t), Id::new(i))
                && let Some(row) = self.intent(ns, &t, &i)?
            {
                out.push(row.record);
            }
        }
        Ok(out)
    }

    /// Move an intent to a new state with a conditional update on its current
    /// state (`from`), recording what the provider did when known.
    #[allow(clippy::too_many_arguments)]
    pub fn intent_transition(
        &self,
        ns: &str,
        tenant: &Id,
        intent: &Id,
        from: &[IntentState],
        to: IntentState,
        provider_effect: Option<&str>,
        detail: &str,
        response: Option<(u16, &[u8])>,
        by: Writer,
        now_ms: u64,
    ) -> R<bool> {
        self.intent_settle(
            ns,
            tenant,
            intent,
            from,
            to,
            Facts { provider_effect, ..Default::default() },
            detail,
            response,
            by,
            now_ms,
        )
    }

    /// Like [`SqliteStore::intent_transition`], also recording what the provider's own record shows
    /// and how that was established (M3).
    #[allow(clippy::too_many_arguments)]
    pub fn intent_settle(
        &self,
        ns: &str,
        tenant: &Id,
        intent: &Id,
        from: &[IntentState],
        to: IntentState,
        facts: Facts<'_>,
        detail: &str,
        response: Option<(u16, &[u8])>,
        by: Writer,
        now_ms: u64,
    ) -> R<bool> {
        let froms = from.iter().map(|s| format!("'{}'", s.as_str())).collect::<Vec<_>>().join(",");
        let mut c = self.c();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The attempt's owner writes with its own fence and ends the lease; anyone else writes with the fence they read
        // and only once the lease has run out. The state condition stays as it was.
        let n = tx.execute(
            &format!("UPDATE intents SET state=?1, provider_effect=COALESCE(?2, provider_effect), detail=?3, status=COALESCE(?4, status), response=COALESCE(?5, response), updated_ms=?6, effect=COALESCE(?10, effect), confirmed_by=COALESCE(?11, confirmed_by), lease_until=CASE WHEN ?13 THEN 0 ELSE lease_until END WHERE ns=?7 AND tenant=?8 AND intent=?9 AND state IN ({froms}) AND attempts=?12 AND (?13 OR lease_until<?6)"),
            params![to.as_str(), facts.provider_effect, detail, response.map(|r| r.0 as i64), response.map(|r| r.1.to_vec()), now_ms as i64, ns, tenant.as_str(), intent.as_str(), facts.effect.map(|e| e.as_str()), facts.confirmed_by, by.fence() as i64, !matches!(by, Writer::Takeover(_))],
        )?;
        if n == 0 {
            // Refused for its fence or its lease (not just its state)? Then it is recorded as a late write.
            let g = FenceGuard { ns, tenant, intent, by, now_ms };
            let row: Option<(String, i64, i64)> = tx
                .query_row(
                    "SELECT state, attempts, lease_until FROM intents WHERE ns=?1 AND tenant=?2 AND intent=?3",
                    params![ns, tenant.as_str(), intent.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((state, _, _)) = row
                && from.iter().any(|f| f.as_str() == state)
            {
                let _ = fence_stands(&tx, &g, to.as_str())?;
            }
        }
        tx.commit()?;
        Ok(n == 1)
    }

    /// Shadow bookkeeping of an intent (never enforcement state): claim it
    /// once so a second shadow call of the same intent is a would-deny.
    pub fn shadow_claim_intent(&self, i: &IntentClaim, decision: &Id, now_ms: u64) -> R<bool> {
        let n = self.c().execute(
            "INSERT OR IGNORE INTO intents(ns,tenant,intent,tool,operation,call,state,attempts,decision,provider_effect,detail,status,response,updated_ms) VALUES(?1,?2,?3,?4,?5,?6,'dispatched',1,?7,NULL,'shadow: forwarded',NULL,NULL,?8)",
            params![i.ns, i.tenant.as_str(), i.intent.as_str(), i.tool.as_str(), i.operation, i.call.as_str(), decision.as_str(), now_ms as i64],
        )?;
        Ok(n == 1)
    }

    // ------------------------------------------------------------ bypass

    pub fn record_bypass(&self, b: &BypassRecord) -> R<()> {
        self.c().execute(
            "INSERT OR REPLACE INTO bypass(id, decision, kind, detail, at_ms) VALUES(?1,?2,?3,?4,?5)",
            params![b.id.as_str(), b.decision.as_ref().map(|d| d.as_str()), b.kind.as_str(), b.detail, b.at_ms as i64],
        )?;
        Ok(())
    }

    pub fn bypasses(&self, limit: usize) -> R<Vec<BypassRecord>> {
        let c = self.c();
        let mut st = c.prepare("SELECT id, decision, kind, detail, at_ms FROM bypass ORDER BY at_ms DESC LIMIT ?1")?;
        let rows = st.query_map([limit as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;
        Ok(rows
            .flatten()
            .filter_map(|(id, d, k, detail, at)| {
                Some(BypassRecord {
                    id: Id::new(id).ok()?,
                    decision: d.and_then(|d| Id::new(d).ok()),
                    kind: BypassKind::parse(&k)?,
                    detail,
                    recorded_in: "ledger".into(),
                    at_ms: at as u64,
                })
            })
            .collect())
    }

    // ------------------------------------------------- approver directory (M4)

    /// Add or replace a role (`source`: config or admin).
    pub fn put_role(&self, r: &ApproverRole, source: &str) -> R<()> {
        self.c().execute(
            "INSERT OR REPLACE INTO roles(id, spec, source) VALUES(?1,?2,?3)",
            params![r.id.as_str(), r.encode(), source],
        )?;
        Ok(())
    }

    pub fn roles(&self) -> R<Vec<ApproverRole>> {
        Ok(read_roles(&self.c())?)
    }

    pub fn put_approver(&self, a: &Approver, source: &str) -> R<()> {
        self.c().execute(
            "INSERT OR REPLACE INTO approvers(id, spec, source) VALUES(?1,?2,?3)",
            params![a.id.as_str(), a.encode(), source],
        )?;
        Ok(())
    }

    pub fn approver(&self, id: &str) -> R<Option<Approver>> {
        Ok(read_approver(&self.c(), id)?)
    }

    pub fn approvers(&self) -> R<Vec<Approver>> {
        let c = self.c();
        let mut st = c.prepare("SELECT spec FROM approvers ORDER BY id")?;
        let rows = st.query_map([], |r| r.get::<_, Vec<u8>>(0))?;
        Ok(rows.filter_map(|b| b.ok()).filter_map(|b| Approver::decode(&b).ok()).collect())
    }

    /// Remove an approver: their past approvals are not used any more.
    pub fn disable_approver(&self, id: &str, now_ms: u64) -> R<Option<Approver>> {
        let Some(mut a) = self.approver(id)? else { return Ok(None) };
        if a.disabled_ms.is_none() {
            a.disabled_ms = Some(now_ms);
            self.c().execute("UPDATE approvers SET spec=?1 WHERE id=?2", params![a.encode(), id])?;
            let now = now_ms as i64;
            self.c().execute(
                "UPDATE credentials SET revoked_ms=?1 WHERE kind='approver' AND subject=?2 AND revoked_ms IS NULL",
                params![now, id],
            )?;
        }
        Ok(Some(a))
    }

    pub fn add_credential(&self, c: &GuardCredential, token_sha256: &str) -> R<()> {
        self.c().execute(
            "INSERT INTO credentials(id, kind, subject, token_sha256, issued_ms, expires_ms, revoked_ms, issued_by, note) VALUES(?1,?2,?3,?4,?5,?6,NULL,?7,?8)",
            params![c.id.as_str(), c.kind.as_str(), c.subject.as_str(), token_sha256, c.issued_ms as i64, c.expires_ms.map(|e| e as i64), c.issued_by.as_str(), c.note],
        )?;
        Ok(())
    }

    /// The credential with this token hash, whether or not it is still valid.
    pub fn credential_by_hash(&self, h: &str) -> R<Option<GuardCredential>> {
        let c = self.c();
        let r = c
            .query_row(&format!("SELECT {CRED_COLS} FROM credentials WHERE token_sha256=?1"), [h], row_cred)
            .optional()?;
        Ok(r.flatten())
    }

    pub fn credentials(&self) -> R<Vec<GuardCredential>> {
        let c = self.c();
        let mut st = c.prepare(&format!("SELECT {CRED_COLS} FROM credentials ORDER BY issued_ms DESC, id"))?;
        let rows = st.query_map([], row_cred)?;
        Ok(rows.filter_map(|r| r.ok()).flatten().collect())
    }

    pub fn revoke_credential(&self, id: &str, now_ms: u64) -> R<bool> {
        let n = self.c().execute(
            "UPDATE credentials SET revoked_ms=?1 WHERE id=?2 AND revoked_ms IS NULL",
            params![now_ms as i64, id],
        )?;
        Ok(n == 1)
    }

    /// Stop or allow one agent's new calls (M4, the per-agent kill switch).
    pub fn set_agent_kill(&self, agent: &str, on: bool, reason: &str, by: &str, now_ms: u64) -> R<()> {
        let c = self.c();
        if on {
            c.execute(
                "INSERT OR REPLACE INTO agent_kill(agent, reason, at_ms, by) VALUES(?1,?2,?3,?4)",
                params![agent, reason, now_ms as i64, by],
            )?;
        } else {
            c.execute("DELETE FROM agent_kill WHERE agent=?1", [agent])?;
        }
        Ok(())
    }

    pub fn agent_stopped(&self, agent: &str) -> R<Option<String>> {
        Ok(self.c().query_row("SELECT reason FROM agent_kill WHERE agent=?1", [agent], |r| r.get(0)).optional()?)
    }

    pub fn agent_kills(&self) -> R<Vec<J>> {
        let c = self.c();
        let mut st = c.prepare("SELECT agent, reason, at_ms, by FROM agent_kill ORDER BY agent")?;
        let rows = st.query_map([], |r| {
            Ok(serde_json::json!({"agent": r.get::<_, String>(0)?, "reason": r.get::<_, String>(1)?,
                "at_ms": r.get::<_, i64>(2)?.to_string(), "by": r.get::<_, String>(3)?}))
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    pub fn add_exception(&self, e: &PolicyException) -> R<()> {
        self.c().execute(
            "INSERT INTO exceptions(id, tenant, rule, until_ms, revoked_ms, spec) VALUES(?1,?2,?3,?4,NULL,?5)",
            params![e.id.as_str(), e.tenant.as_str(), e.rule.as_str(), e.until_ms as i64, e.encode()],
        )?;
        Ok(())
    }

    pub fn exceptions(&self) -> R<Vec<PolicyException>> {
        let c = self.c();
        let mut st = c.prepare("SELECT spec FROM exceptions ORDER BY until_ms DESC")?;
        let rows = st.query_map([], |r| r.get::<_, Vec<u8>>(0))?;
        Ok(rows.filter_map(|b| b.ok()).filter_map(|b| PolicyException::decode(&b).ok()).collect())
    }

    /// Exceptions for one rule that have not ended or been revoked.
    pub fn live_exceptions(&self, tenant: &str, rule: &str, now_ms: u64) -> R<Vec<PolicyException>> {
        let c = self.c();
        let mut st = c.prepare(
            "SELECT spec FROM exceptions WHERE tenant=?1 AND rule=?2 AND until_ms>?3 AND revoked_ms IS NULL",
        )?;
        let rows = st.query_map(params![tenant, rule, now_ms as i64], |r| r.get::<_, Vec<u8>>(0))?;
        Ok(rows.filter_map(|b| b.ok()).filter_map(|b| PolicyException::decode(&b).ok()).collect())
    }

    pub fn revoke_exception(&self, id: &str, by: &Id, now_ms: u64) -> R<Option<PolicyException>> {
        let b: Option<Vec<u8>> =
            self.c().query_row("SELECT spec FROM exceptions WHERE id=?1", [id], |r| r.get(0)).optional()?;
        let Some(mut e) = b.and_then(|b| PolicyException::decode(&b).ok()) else { return Ok(None) };
        if e.revoked_ms.is_none() {
            e.revoked_ms = Some(now_ms);
            e.revoked_by = Some(by.clone());
            self.c().execute(
                "UPDATE exceptions SET revoked_ms=?1, spec=?2 WHERE id=?3",
                params![now_ms as i64, e.encode(), id],
            )?;
        }
        Ok(Some(e))
    }

    // --------------------------------------------------------- tool pins (M3)

    pub fn set_tool_list_unverified(&self, on: bool) -> R<()> {
        self.c().execute(
            "INSERT OR REPLACE INTO meta(k,v) VALUES('tool_list_unverified', ?1)",
            [if on { "1" } else { "0" }],
        )?;
        Ok(())
    }

    pub fn tool_list_unverified(&self) -> R<bool> {
        let v: Option<String> =
            self.c().query_row("SELECT v FROM meta WHERE k='tool_list_unverified'", [], |r| r.get(0)).optional()?;
        Ok(v.as_deref() == Some("1"))
    }

    /// Record a definition seen for a tool. Returns the pin when this sighting is a new change
    /// (calls are now held); `None` when it is the pinned definition, a change already recorded,
    /// or the first sighting (pinned as unreviewed).
    #[allow(clippy::too_many_arguments)]
    pub fn pin_seen(
        &self,
        tool: &Id,
        name: &str,
        source: &str,
        digest: &Digest,
        def: &J,
        now_ms: u64,
    ) -> R<Option<ToolPin>> {
        let mut c = self.c();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO tool_defs(digest, def) VALUES(?1, ?2)",
            params![digest.as_str(), serde_json::to_vec(def).unwrap_or_default()],
        )?;
        let cur = tx
            .query_row(&format!("SELECT {PIN_COLS} FROM tool_pins WHERE name=?1"), [name], row_pin)
            .optional()?
            .flatten();
        let out = match cur {
            None => {
                tx.execute(
                    "INSERT INTO tool_pins(name, tool, source, digest, state, pending, first_seen_ms, changed_ms, reviewed_by, reviewed_ms, summary) VALUES(?1,?2,?3,?4,'unreviewed',NULL,?5,NULL,NULL,NULL,'first seen; nobody has reviewed it yet')",
                    params![name, tool.as_str(), source, digest.as_str(), now_ms as i64],
                )?;
                None
            }
            Some(p) if &p.digest == digest => {
                if p.state == ToolPinState::Changed {
                    let back = if p.reviewed_by.is_some() { "reviewed" } else { "unreviewed" };
                    tx.execute(
                        "UPDATE tool_pins SET state=?1, pending=NULL, summary='changed back to the pinned definition' WHERE name=?2",
                        params![back, name],
                    )?;
                }
                None
            }
            Some(p) if p.pending.as_ref() == Some(digest) => None,
            Some(p) => {
                let old: Option<J> = tx
                    .query_row("SELECT def FROM tool_defs WHERE digest=?1", [p.digest.as_str()], |r| {
                        r.get::<_, Vec<u8>>(0)
                    })
                    .optional()?
                    .and_then(|b| serde_json::from_slice(&b).ok());
                let summary = if source == "tool_contract" {
                    "changed what Geometer knows about how it works".to_string()
                } else {
                    crate::pins::summarize_change(old.as_ref(), def)
                };
                tx.execute(
                    "UPDATE tool_pins SET state='changed', pending=?1, changed_ms=?2, summary=?3 WHERE name=?4",
                    params![digest.as_str(), now_ms as i64, summary, name],
                )?;
                tx.query_row(&format!("SELECT {PIN_COLS} FROM tool_pins WHERE name=?1"), [name], row_pin)
                    .optional()?
                    .flatten()
            }
        };
        tx.commit()?;
        Ok(out)
    }

    pub fn tool_pin(&self, name: &str) -> R<Option<ToolPin>> {
        Ok(self
            .c()
            .query_row(&format!("SELECT {PIN_COLS} FROM tool_pins WHERE name=?1"), [name], row_pin)
            .optional()?
            .flatten())
    }

    pub fn tool_pins(&self) -> R<Vec<ToolPin>> {
        let c = self.c();
        let mut st = c.prepare(&format!("SELECT {PIN_COLS} FROM tool_pins ORDER BY name"))?;
        let rows = st.query_map([], row_pin)?;
        Ok(rows.filter_map(|r| r.ok()).flatten().collect())
    }

    pub fn tool_def(&self, d: &Digest) -> R<Option<J>> {
        let b: Option<Vec<u8>> =
            self.c().query_row("SELECT def FROM tool_defs WHERE digest=?1", [d.as_str()], |r| r.get(0)).optional()?;
        Ok(b.and_then(|b| serde_json::from_slice(&b).ok()))
    }

    /// A person accepts the tool's current (or changed) definition, or refuses it.
    pub fn review_pin(&self, name: &str, accept: bool, by: &Id, now_ms: u64) -> R<Result<ToolPin, String>> {
        let Some(p) = self.tool_pin(name)? else { return Ok(Err(format!("no tool {name} is pinned"))) };
        let c = self.c();
        if accept {
            let digest = p.pending.clone().unwrap_or(p.digest.clone());
            c.execute(
                "UPDATE tool_pins SET digest=?1, pending=NULL, state='reviewed', reviewed_by=?2, reviewed_ms=?3, summary=?4 WHERE name=?5",
                params![digest.as_str(), by.as_str(), now_ms as i64, format!("accepted by {by}"), name],
            )?;
        } else {
            c.execute(
                "UPDATE tool_pins SET state='rejected', reviewed_by=?1, reviewed_ms=?2, summary=?3 WHERE name=?4",
                params![by.as_str(), now_ms as i64, format!("refused by {by}; calls stay refused"), name],
            )?;
        }
        drop(c);
        Ok(self.tool_pin(name)?.ok_or_else(|| format!("no tool {name} is pinned")))
    }

    /// Row counts for status.
    pub fn counts(&self) -> R<BTreeMap<String, u64>> {
        let c = self.c();
        let mut out = BTreeMap::new();
        for (name, sql) in [
            ("decisions", "SELECT count(*) FROM decisions"),
            ("pending_approvals", "SELECT count(*) FROM approvals WHERE state='pending'"),
            ("bypasses", "SELECT count(*) FROM bypass"),
            (
                "unknown_intents",
                "SELECT count(*) FROM intents WHERE ns='enforce' AND state IN ('dispatched','outcome_unknown')",
            ),
            // M3: accepted by the provider, not yet confirmed by its own record.
            ("acknowledged_intents", "SELECT count(*) FROM intents WHERE ns='enforce' AND state='acknowledged'"),
            ("changed_tools", "SELECT count(*) FROM tool_pins WHERE state='changed'"),
            // M4
            ("stopped_agents", "SELECT count(*) FROM agent_kill"),
            (
                "escalated_approvals",
                "SELECT count(*) FROM approvals WHERE state='pending' AND escalated_ms IS NOT NULL",
            ),
        ] {
            out.insert(name.to_string(), c.query_row(sql, [], |r| r.get::<_, i64>(0))? as u64);
        }
        Ok(out)
    }

    // ---------------------------------------------------------------- ADR-0072 durable primitives

    /// Durably register a root or strictly attenuated child [`AuthorityLease`] inside an
    /// `IMMEDIATE` transaction. Rejects duplicate lease ids (preventing budget-reset overwrites)
    /// and validates `child ⊑ parent` against the committed parent lease row.
    pub fn register_authority_lease(&self, lease: &AuthorityLease, now_ms: u64) -> R<Result<(), String>> {
        self.reachable()?;
        if let Err(why) = geo_rules::primitives::validate_lease(lease) {
            return Ok(Err(why));
        }
        let mut c = self.c();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: Option<i64> = tx
            .query_row("SELECT 1 FROM authority_leases WHERE id=?1", [lease.id.as_str()], |r| r.get(0))
            .optional()?;
        if exists.is_some() {
            return Ok(Err(format!("authority lease {} is already registered", lease.id)));
        }
        if let Some(parent_id) = &lease.parent_lease {
            let parent_blob: Option<Vec<u8>> = tx
                .query_row("SELECT blob FROM authority_leases WHERE id=?1", [parent_id.as_str()], |r| r.get(0))
                .optional()?;
            let Some(blob) = parent_blob else {
                return Ok(Err(format!("parent lease {parent_id} is not registered")));
            };
            let parent = AuthorityLease::decode(&blob)
                .map_err(|e| StoreError::Corrupt(format!("corrupt parent lease {parent_id}: {e}")))?;
            if let Err(why) = geo_rules::primitives::check_attenuation(&parent, lease, now_ms) {
                return Ok(Err(why));
            }
        }
        tx.execute(
            "INSERT INTO authority_leases(id,parent_lease,tenant,subject,issued_ms,expires_ms,revoked_ms,blob) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                lease.id.as_str(),
                lease.parent_lease.as_ref().map(|p| p.as_str()),
                lease.tenant.as_str(),
                lease.subject.as_str(),
                lease.issued_ms as i64,
                lease.expires_ms as i64,
                lease.revoked_ms.map(|v| v as i64),
                lease.encode(),
            ],
        )?;
        tx.commit()?;
        Ok(Ok(()))
    }

    pub fn authority_lease(&self, id: &str) -> R<Option<AuthorityLease>> {
        self.reachable()?;
        let blob: Option<Vec<u8>> =
            self.c().query_row("SELECT blob FROM authority_leases WHERE id=?1", [id], |r| r.get(0)).optional()?;
        match blob {
            None => Ok(None),
            Some(b) => AuthorityLease::decode(&b)
                .map(Some)
                .map_err(|e| StoreError::Corrupt(format!("corrupt authority lease {id}: {e}"))),
        }
    }

    pub fn authority_leases(&self) -> R<Vec<AuthorityLease>> {
        self.reachable()?;
        let c = self.c();
        let mut st = c.prepare("SELECT id, blob FROM authority_leases ORDER BY id")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (id, blob) = row?;
            let lease = AuthorityLease::decode(&blob)
                .map_err(|e| StoreError::Corrupt(format!("corrupt authority lease {id}: {e}")))?;
            out.push(lease);
        }
        Ok(out)
    }

    pub fn revoke_authority_lease(&self, id: &str, now_ms: u64) -> R<Result<AuthorityLease, String>> {
        self.reachable()?;
        let mut c = self.c();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let blob: Option<Vec<u8>> =
            tx.query_row("SELECT blob FROM authority_leases WHERE id=?1", [id], |r| r.get(0)).optional()?;
        let Some(blob) = blob else {
            return Ok(Err(format!("no such lease {id}")));
        };
        let mut lease = AuthorityLease::decode(&blob)
            .map_err(|e| StoreError::Corrupt(format!("corrupt authority lease {id}: {e}")))?;
        if lease.revoked_ms.is_none() {
            lease.revoked_ms = Some(now_ms);
            tx.execute(
                "UPDATE authority_leases SET revoked_ms=?2, blob=?3 WHERE id=?1",
                params![id, now_ms as i64, lease.encode()],
            )?;
        }
        tx.commit()?;
        Ok(Ok(lease))
    }

    pub fn check_or_charge_authority_lease(
        &self,
        charge: &AuthorityLeaseCharge,
        now_ms: u64,
        commit: bool,
    ) -> R<geo_rules::primitives::LeaseCheck> {
        self.reachable()?;
        if !commit {
            let lease = self.authority_lease(charge.lease_id.as_str())?;
            return Ok(super::evaluate_lease_charge(lease.as_ref(), charge, now_ms));
        }
        let mut c = self.c();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let blob: Option<Vec<u8>> = tx
            .query_row("SELECT blob FROM authority_leases WHERE id=?1", [charge.lease_id.as_str()], |r| r.get(0))
            .optional()?;
        let lease = match blob {
            None => None,
            Some(b) => Some(
                AuthorityLease::decode(&b)
                    .map_err(|e| StoreError::Corrupt(format!("corrupt authority lease {}: {e}", charge.lease_id)))?,
            ),
        };
        let check = super::evaluate_lease_charge(lease.as_ref(), charge, now_ms);
        if matches!(check.verdict, geo_rules::primitives::PrimitiveVerdict::Allow(_))
            && let Some(next) = &check.updated_lease
        {
            tx.execute(
                "UPDATE authority_leases SET revoked_ms=?2, blob=?3 WHERE id=?1",
                params![charge.lease_id.as_str(), next.revoked_ms.map(|v| v as i64), next.encode()],
            )?;
        }
        tx.commit()?;
        Ok(check)
    }

    pub fn set_category_revocation(&self, rev: &CategoryRevocation) -> R<()> {
        self.reachable()?;
        self.c().execute(
            "INSERT INTO category_revocations(category,revoked,at_ms,blob) VALUES(?1,?2,?3,?4)
             ON CONFLICT(category) DO UPDATE SET revoked=excluded.revoked, at_ms=excluded.at_ms, blob=excluded.blob",
            params![rev.category, rev.revoked as i64, rev.at_ms as i64, rev.encode()],
        )?;
        Ok(())
    }

    pub fn category_revocations(&self) -> R<Vec<CategoryRevocation>> {
        self.reachable()?;
        let c = self.c();
        let mut st = c.prepare("SELECT category, blob FROM category_revocations ORDER BY category")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (cat, blob) = row?;
            let rec = CategoryRevocation::decode(&blob)
                .map_err(|e| StoreError::Corrupt(format!("corrupt category revocation {cat}: {e}")))?;
            out.push(rec);
        }
        Ok(out)
    }

    pub fn record_hardware_approval(
        &self,
        approval_id: &str,
        assertion: &HardwareApprovalAssertion,
        verified_ms: u64,
    ) -> R<()> {
        self.reachable()?;
        self.c().execute(
            "INSERT INTO hardware_approvals(approval_id,key_id,verified_ms,assertion) VALUES(?1,?2,?3,?4)
             ON CONFLICT(approval_id) DO UPDATE SET key_id=excluded.key_id, verified_ms=excluded.verified_ms, assertion=excluded.assertion",
            params![approval_id, assertion.key_id.as_str(), verified_ms as i64, assertion.encode()],
        )?;
        Ok(())
    }

    pub fn has_hardware_approval(&self, approval_id: &str) -> R<bool> {
        self.reachable()?;
        let found: Option<i64> = self
            .c()
            .query_row("SELECT 1 FROM hardware_approvals WHERE approval_id=?1", [approval_id], |r| r.get(0))
            .optional()?;
        Ok(found.is_some())
    }
}

/// The trait is the engine's view of the store; each method is the inherent method of the same name.
impl GuardStore for SqliteStore {
    fn sqlite(&self) -> Option<&SqliteStore> {
        Some(self)
    }

    fn simulate_unavailable(&self, on: bool) {
        SqliteStore::simulate_unavailable(self, on)
    }

    fn free_bytes(&self) -> Option<u64> {
        SqliteStore::free_bytes(self)
    }

    fn schema_version(&self) -> R<i64> {
        SqliteStore::schema_version(self)
    }

    fn clock_high_water(&self) -> R<u64> {
        SqliteStore::clock_high_water(self)
    }

    fn retire_static(&self, kind: &str, subject: &str, token_sha256: &str, at_ms: u64) -> R<()> {
        SqliteStore::retire_static(self, kind, subject, token_sha256, at_ms)
    }

    fn static_retired_at(&self, token_sha256: &str) -> R<Option<u64>> {
        SqliteStore::static_retired_at(self, token_sha256)
    }

    fn expire_credential(&self, id: &str, at_ms: u64) -> R<bool> {
        SqliteStore::expire_credential(self, id, at_ms)
    }

    fn generation(&self) -> R<u64> {
        SqliteStore::generation(self)
    }

    fn active(&self) -> R<Option<Active>> {
        SqliteStore::active(self)
    }

    fn history(&self) -> R<Vec<(Digest, u64, String)>> {
        SqliteStore::history(self)
    }

    fn activate(&self, bundle: &PolicyBundle, action: &str, now_ms: u64) -> R<(u64, Digest)> {
        SqliteStore::activate(self, bundle, action, now_ms)
    }

    fn bundle_bytes(&self, d: &Digest) -> R<Option<Vec<u8>>> {
        SqliteStore::bundle_bytes(self, d)
    }

    fn kill(&self) -> R<(bool, String)> {
        SqliteStore::kill(self)
    }

    fn set_kill(&self, on: bool, reason: &str, now_ms: u64) -> R<u64> {
        SqliteStore::set_kill(self, on, reason, now_ms)
    }

    fn save_decision(&self, d: &GuardDecision, settled: bool, status: Option<u16>) -> R<()> {
        SqliteStore::save_decision(self, d, settled, status)
    }

    fn decisions(&self, limit: usize) -> R<Vec<GuardDecision>> {
        SqliteStore::decisions(self, limit)
    }
    fn decisions_after(&self, after_seq: u64, limit: usize) -> R<DecisionPage> {
        SqliteStore::decisions_after(self, after_seq, limit)
    }

    fn decision(&self, id: &str) -> R<Option<GuardDecision>> {
        SqliteStore::decision(self, id)
    }

    fn count_decisions(&self) -> R<u64> {
        SqliteStore::count_decisions(self)
    }

    fn in_flight(&self) -> R<Vec<GuardDecision>> {
        SqliteStore::in_flight(self)
    }

    fn pending_for(
        &self,
        tenant: &Id,
        principal: &Id,
        call: &Digest,
        policy: &Digest,
        now_ms: u64,
    ) -> R<Option<ApprovalRequest>> {
        SqliteStore::pending_for(self, tenant, principal, call, policy, now_ms)
    }

    fn denied_since(&self, tenant: &Id, principal: &Id, call: &Digest, since_ms: u64) -> R<Option<ApprovalRequest>> {
        SqliteStore::denied_since(self, tenant, principal, call, since_ms)
    }

    fn usable_approval(
        &self,
        tenant: &Id,
        principal: &Id,
        call: &Digest,
        policy: &Digest,
        now_ms: u64,
    ) -> R<Option<ApprovalRequest>> {
        SqliteStore::usable_approval(self, tenant, principal, call, policy, now_ms)
    }

    fn create_approval(&self, a: &ApprovalRequest, chain: &[Id]) -> R<()> {
        SqliteStore::create_approval(self, a, chain)
    }

    fn approval_chain(&self, id: &str) -> R<Vec<Id>> {
        SqliteStore::approval_chain(self, id)
    }

    fn escalate(&self, id: &str, to: &Id, now_ms: u64) -> R<bool> {
        SqliteStore::escalate(self, id, to, now_ms)
    }

    fn approval(&self, id: &str) -> R<Option<ApprovalRequest>> {
        SqliteStore::approval(self, id)
    }

    fn approvals(&self, state: Option<&str>, limit: usize) -> R<Vec<ApprovalRequest>> {
        SqliteStore::approvals(self, state, limit)
    }

    fn decide(&self, id: &str, approve: bool, approver: &Id, now_ms: u64) -> R<Result<ApprovalRequest, String>> {
        SqliteStore::decide(self, id, approve, approver, now_ms)
    }

    fn vote(&self, id: &str, vote: &ApprovalVote, now_ms: u64) -> R<Result<ApprovalRequest, String>> {
        SqliteStore::vote(self, id, vote, now_ms)
    }

    fn add_requesters(&self, id: &str, who: &[Id]) -> R<()> {
        SqliteStore::add_requesters(self, id, who)
    }

    fn revoke(&self, id: &str, approver: &Id, now_ms: u64) -> R<Result<ApprovalRequest, String>> {
        SqliteStore::revoke(self, id, approver, now_ms)
    }

    fn admit(&self, a: &Admission<'_>) -> Result<Admitted, AdmitError> {
        SqliteStore::admit(self, a)
    }

    fn settle_reservations(&self, decision: &str, to: ReservationState, guard: Option<FenceGuard<'_>>) -> R<()> {
        SqliteStore::settle_reservations(self, decision, to, guard)
    }

    fn usage(&self, key: &str) -> R<i64> {
        SqliteStore::usage(self, key)
    }

    fn shadow_add(&self, key: &str, amount: i64, cap: i64) -> R<(i64, bool)> {
        SqliteStore::shadow_add(self, key, amount, cap)
    }

    fn reservations(&self, decision: &str) -> R<Vec<Reservation>> {
        SqliteStore::reservations(self, decision)
    }

    fn intent(&self, ns: &str, tenant: &Id, intent: &Id) -> R<Option<IntentRow>> {
        SqliteStore::intent(self, ns, tenant, intent)
    }

    fn intent_by_effect(&self, ns: &str, effect: &str) -> R<Option<IntentRow>> {
        SqliteStore::intent_by_effect(self, ns, effect)
    }

    fn intents_to_reconcile(&self, cutoff_ms: u64, limit: usize) -> R<Vec<IntentRow>> {
        SqliteStore::intents_to_reconcile(self, cutoff_ms, limit)
    }

    fn claim_for_reconcile(&self, now_ms: u64, cutoff_ms: u64, limit: usize, lease_ms: u64) -> R<Vec<IntentRow>> {
        SqliteStore::claim_for_reconcile(self, now_ms, cutoff_ms, limit, lease_ms)
    }

    fn fenced_writes(&self, limit: usize) -> R<Vec<J>> {
        SqliteStore::fenced_writes(self, limit)
    }

    fn record_provider_event(&self, id: &str, kind: &str, now_ms: u64, effect: Option<&str>, outcome: &str) -> R<bool> {
        SqliteStore::record_provider_event(self, id, kind, now_ms, effect, outcome)
    }

    fn use_notify_nonce(&self, approver: &str, nonce: &str, at_ms: u64, now_ms: u64, keep_ms: u64) -> R<bool> {
        SqliteStore::use_notify_nonce(self, approver, nonce, at_ms, now_ms, keep_ms)
    }

    fn set_provider_event_outcome(&self, id: &str, outcome: &str) -> R<()> {
        SqliteStore::set_provider_event_outcome(self, id, outcome)
    }

    fn provider_events(&self, limit: usize) -> R<Vec<J>> {
        SqliteStore::provider_events(self, limit)
    }

    fn intents(&self, ns: &str, limit: usize) -> R<Vec<IntentRecord>> {
        SqliteStore::intents(self, ns, limit)
    }

    fn intent_transition(
        &self,
        ns: &str,
        tenant: &Id,
        intent: &Id,
        from: &[IntentState],
        to: IntentState,
        provider_effect: Option<&str>,
        detail: &str,
        response: Option<(u16, &[u8])>,
        by: Writer,
        now_ms: u64,
    ) -> R<bool> {
        SqliteStore::intent_transition(
            self,
            ns,
            tenant,
            intent,
            from,
            to,
            provider_effect,
            detail,
            response,
            by,
            now_ms,
        )
    }

    fn intent_settle(
        &self,
        ns: &str,
        tenant: &Id,
        intent: &Id,
        from: &[IntentState],
        to: IntentState,
        facts: Facts<'_>,
        detail: &str,
        response: Option<(u16, &[u8])>,
        by: Writer,
        now_ms: u64,
    ) -> R<bool> {
        SqliteStore::intent_settle(self, ns, tenant, intent, from, to, facts, detail, response, by, now_ms)
    }

    fn shadow_claim_intent(&self, i: &IntentClaim, decision: &Id, now_ms: u64) -> R<bool> {
        SqliteStore::shadow_claim_intent(self, i, decision, now_ms)
    }

    fn record_bypass(&self, b: &BypassRecord) -> R<()> {
        SqliteStore::record_bypass(self, b)
    }

    fn bypasses(&self, limit: usize) -> R<Vec<BypassRecord>> {
        SqliteStore::bypasses(self, limit)
    }

    fn put_role(&self, r: &ApproverRole, source: &str) -> R<()> {
        SqliteStore::put_role(self, r, source)
    }

    fn roles(&self) -> R<Vec<ApproverRole>> {
        SqliteStore::roles(self)
    }

    fn put_approver(&self, a: &Approver, source: &str) -> R<()> {
        SqliteStore::put_approver(self, a, source)
    }

    fn approver(&self, id: &str) -> R<Option<Approver>> {
        SqliteStore::approver(self, id)
    }

    fn approvers(&self) -> R<Vec<Approver>> {
        SqliteStore::approvers(self)
    }

    fn disable_approver(&self, id: &str, now_ms: u64) -> R<Option<Approver>> {
        SqliteStore::disable_approver(self, id, now_ms)
    }

    fn add_credential(&self, c: &GuardCredential, token_sha256: &str) -> R<()> {
        SqliteStore::add_credential(self, c, token_sha256)
    }

    fn credential_by_hash(&self, h: &str) -> R<Option<GuardCredential>> {
        SqliteStore::credential_by_hash(self, h)
    }

    fn credentials(&self) -> R<Vec<GuardCredential>> {
        SqliteStore::credentials(self)
    }

    fn revoke_credential(&self, id: &str, now_ms: u64) -> R<bool> {
        SqliteStore::revoke_credential(self, id, now_ms)
    }

    fn set_agent_kill(&self, agent: &str, on: bool, reason: &str, by: &str, now_ms: u64) -> R<()> {
        SqliteStore::set_agent_kill(self, agent, on, reason, by, now_ms)
    }

    fn agent_stopped(&self, agent: &str) -> R<Option<String>> {
        SqliteStore::agent_stopped(self, agent)
    }

    fn agent_kills(&self) -> R<Vec<J>> {
        SqliteStore::agent_kills(self)
    }

    fn add_exception(&self, e: &PolicyException) -> R<()> {
        SqliteStore::add_exception(self, e)
    }

    fn exceptions(&self) -> R<Vec<PolicyException>> {
        SqliteStore::exceptions(self)
    }

    fn live_exceptions(&self, tenant: &str, rule: &str, now_ms: u64) -> R<Vec<PolicyException>> {
        SqliteStore::live_exceptions(self, tenant, rule, now_ms)
    }

    fn revoke_exception(&self, id: &str, by: &Id, now_ms: u64) -> R<Option<PolicyException>> {
        SqliteStore::revoke_exception(self, id, by, now_ms)
    }

    fn set_tool_list_unverified(&self, on: bool) -> R<()> {
        SqliteStore::set_tool_list_unverified(self, on)
    }

    fn tool_list_unverified(&self) -> R<bool> {
        SqliteStore::tool_list_unverified(self)
    }

    fn pin_seen(
        &self,
        tool: &Id,
        name: &str,
        source: &str,
        digest: &Digest,
        def: &J,
        now_ms: u64,
    ) -> R<Option<ToolPin>> {
        SqliteStore::pin_seen(self, tool, name, source, digest, def, now_ms)
    }

    fn tool_pin(&self, name: &str) -> R<Option<ToolPin>> {
        SqliteStore::tool_pin(self, name)
    }

    fn tool_pins(&self) -> R<Vec<ToolPin>> {
        SqliteStore::tool_pins(self)
    }

    fn tool_def(&self, d: &Digest) -> R<Option<J>> {
        SqliteStore::tool_def(self, d)
    }

    fn review_pin(&self, name: &str, accept: bool, by: &Id, now_ms: u64) -> R<Result<ToolPin, String>> {
        SqliteStore::review_pin(self, name, accept, by, now_ms)
    }

    fn counts(&self) -> R<BTreeMap<String, u64>> {
        SqliteStore::counts(self)
    }

    fn register_authority_lease(&self, lease: &AuthorityLease, now_ms: u64) -> R<Result<(), String>> {
        SqliteStore::register_authority_lease(self, lease, now_ms)
    }

    fn authority_lease(&self, id: &str) -> R<Option<AuthorityLease>> {
        SqliteStore::authority_lease(self, id)
    }

    fn authority_leases(&self) -> R<Vec<AuthorityLease>> {
        SqliteStore::authority_leases(self)
    }

    fn revoke_authority_lease(&self, id: &str, now_ms: u64) -> R<Result<AuthorityLease, String>> {
        SqliteStore::revoke_authority_lease(self, id, now_ms)
    }

    fn check_or_charge_authority_lease(
        &self,
        charge: &AuthorityLeaseCharge,
        now_ms: u64,
        commit: bool,
    ) -> R<geo_rules::primitives::LeaseCheck> {
        SqliteStore::check_or_charge_authority_lease(self, charge, now_ms, commit)
    }

    fn set_category_revocation(&self, rev: &CategoryRevocation) -> R<()> {
        SqliteStore::set_category_revocation(self, rev)
    }

    fn category_revocations(&self) -> R<Vec<CategoryRevocation>> {
        SqliteStore::category_revocations(self)
    }

    fn record_hardware_approval(
        &self,
        approval_id: &str,
        assertion: &HardwareApprovalAssertion,
        verified_ms: u64,
    ) -> R<()> {
        SqliteStore::record_hardware_approval(self, approval_id, assertion, verified_ms)
    }

    fn has_hardware_approval(&self, approval_id: &str) -> R<bool> {
        SqliteStore::has_hardware_approval(self, approval_id)
    }
}

const CRED_COLS: &str = "id,kind,subject,issued_ms,expires_ms,revoked_ms,issued_by,note";

fn row_cred(r: &rusqlite::Row<'_>) -> rusqlite::Result<Option<GuardCredential>> {
    let (id, kind, subject): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
    let issued: i64 = r.get(3)?;
    let exp: Option<i64> = r.get(4)?;
    let rev: Option<i64> = r.get(5)?;
    let by: String = r.get(6)?;
    let note: String = r.get(7)?;
    Ok((|| {
        Some(GuardCredential {
            id: Id::new(id).ok()?,
            kind: CredentialKind::parse(&kind)?,
            subject: Id::new(subject).ok()?,
            issued_ms: issued as u64,
            expires_ms: exp.map(|e| e as u64),
            revoked_ms: rev.map(|e| e as u64),
            issued_by: Id::new(by).ok()?,
            note,
        })
    })())
}

const PIN_COLS: &str = "tool,name,source,digest,state,pending,first_seen_ms,changed_ms,reviewed_by,reviewed_ms,summary";

fn row_pin(r: &rusqlite::Row<'_>) -> rusqlite::Result<Option<ToolPin>> {
    let (tool, name, source, digest, state): (String, String, String, String, String) =
        (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
    let pending: Option<String> = r.get(5)?;
    let first: i64 = r.get(6)?;
    let changed: Option<i64> = r.get(7)?;
    let by: Option<String> = r.get(8)?;
    let at: Option<i64> = r.get(9)?;
    let summary: String = r.get(10)?;
    Ok((|| {
        Some(ToolPin {
            tool: Id::new(tool).ok()?,
            name,
            source,
            digest: Digest::parse(&digest)?,
            state: ToolPinState::parse(&state)?,
            pending: pending.and_then(|p| Digest::parse(&p)),
            first_seen_ms: first as u64,
            changed_ms: changed.map(|c| c as u64),
            reviewed_by: by.and_then(|b| Id::new(b).ok()),
            reviewed_ms: at.map(|a| a as u64),
            summary,
        })
    })())
}

const INTENT_COLS: &str = "intent,tenant,tool,operation,call,state,attempts,decision,provider_effect,detail,status,response,updated_ms,effect,confirmed_by,first_dispatch_ms,idem_key,key_epoch,lease_until";

fn row_intent(r: &rusqlite::Row<'_>) -> rusqlite::Result<Option<IntentRow>> {
    let (intent, t, tool, op, call, state): (String, String, String, String, String, String) =
        (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?);
    let attempts: i64 = r.get(6)?;
    let dec: String = r.get(7)?;
    let eff: Option<String> = r.get(8)?;
    let detail: String = r.get(9)?;
    let status: Option<i64> = r.get(10)?;
    let resp: Option<Vec<u8>> = r.get(11)?;
    let updated: i64 = r.get(12)?;
    let effect: Option<String> = r.get(13)?;
    let confirmed_by: Option<String> = r.get(14)?;
    let first: Option<i64> = r.get(15)?;
    let key: Option<String> = r.get(16)?;
    let epoch: Option<i64> = r.get(17)?;
    let lease: i64 = r.get(18)?;
    Ok((|| {
        Some(IntentRow {
            record: IntentRecord {
                intent: Id::new(intent).ok()?,
                tenant: Id::new(t).ok()?,
                tool: Id::new(tool).ok()?,
                operation: op,
                call: Digest::parse(&call)?,
                state: IntentState::parse(&state)?,
                attempts: attempts as u32,
                decision: Id::new(dec).ok()?,
                provider_effect: eff,
                detail,
                effect: effect.and_then(|e| EffectStatus::parse(&e)),
                confirmed_by,
                first_dispatch_ms: first.map(|f| f as u64),
                idempotency_key: key,
                key_epoch: epoch.map(|e| e as u32),
            },
            response: status.zip(resp).map(|(s, b)| (s as u16, b)),
            updated_ms: updated as u64,
            fence: attempts as u64,
            lease_until_ms: lease as u64,
        })
    })())
}

fn row_approval(r: &rusqlite::Row<'_>) -> rusqlite::Result<Option<ApprovalRequest>> {
    let get = |i: usize| r.get::<_, String>(i);
    let (id, tenant, principal, tool, op, call, policy, state) =
        (get(0)?, get(1)?, get(2)?, get(3)?, get(4)?, get(5)?, get(6)?, get(7)?);
    let (req, exp): (i64, i64) = (r.get(8)?, r.get(9)?);
    let approver: Option<String> = r.get(10)?;
    let decided: Option<i64> = r.get(11)?;
    let consumed: Option<String> = r.get(12)?;
    let summary: String = r.get(13)?;
    let rule: Option<String> = r.get(14)?;
    let rule_digest: Option<String> = r.get(15)?;
    let args: Option<Vec<u8>> = r.get(16)?;
    let amount: Option<String> = r.get(17)?;
    let pv: Option<i64> = r.get(18)?;
    let role: Option<String> = r.get(19)?;
    let esc: Option<i64> = r.get(20)?;
    let requested_by: Option<String> = r.get(21)?;
    let needed: Option<i64> = r.get(22)?;
    let votes: Option<String> = r.get(23)?;
    Ok((|| {
        Some(ApprovalRequest {
            id: Id::new(id).ok()?,
            tenant: Id::new(tenant).ok()?,
            principal: Id::new(principal).ok()?,
            tool: Id::new(tool).ok()?,
            operation: op,
            call: Digest::parse(&call)?,
            policy: Digest::parse(&policy)?,
            state: approval_state(&state),
            requested_at_ms: req as u64,
            expires_at_ms: exp as u64,
            approver: approver.and_then(|a| Id::new(a).ok()),
            decided_at_ms: decided.map(|d| d as u64),
            consumed_by: consumed,
            summary,
            rule: rule.and_then(|r| Id::new(r).ok()),
            rule_digest: rule_digest.and_then(|d| Digest::parse(&d)),
            arguments: args.and_then(|b| match Value::decode(&b) {
                Ok(Value::Map(m)) => Some(m),
                _ => None,
            }),
            amount: amount.and_then(|a| Value::decode(a.as_bytes()).ok()),
            policy_version: pv.map(|v| v as u64),
            role: role.and_then(|r| Id::new(r).ok()),
            escalated_ms: esc.map(|e| e as u64),
            requested_by: super::ids_from(requested_by),
            approvals_needed: needed.map(|n| n as u32),
            votes: super::votes_from(votes),
        })
    })())
}

const APPROVAL_COLS: &str = "id,tenant,principal,tool,operation,call,policy,state,requested_at_ms,expires_at_ms,approver,decided_at_ms,consumed_by,summary,rule,rule_digest,args,amount,policy_version,role,escalated_ms,requested_by,needed,votes";

fn save_decision(c: &Connection, d: &GuardDecision, settled: bool, status: Option<u16>) -> R<()> {
    c.execute(
        "INSERT OR REPLACE INTO decisions(id,at_ms,tenant,principal,tool,operation,call,mode,outcome,enforced,dispatched,prevented,settled,provider_status,blob) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
        params![
            d.id.as_str(),
            d.at_ms as i64,
            d.principal.tenant.as_ref().map_or("", |t| t.as_str()),
            d.principal.workload.as_str(),
            d.tool.as_str(),
            d.operation,
            d.call.as_str(),
            match d.mode { GuardMode::Shadow => "shadow", GuardMode::Enforce => "enforce" },
            d.outcome.as_str(),
            d.enforced as i64,
            d.dispatched as i64,
            d.prevented as i64,
            settled as i64,
            status.map(|s| s as i64),
            d.encode()
        ],
    )?;
    Ok(())
}

fn read_roles(c: &Connection) -> rusqlite::Result<Vec<ApproverRole>> {
    let mut st = c.prepare("SELECT spec FROM roles ORDER BY id")?;
    let rows = st.query_map([], |r| r.get::<_, Vec<u8>>(0))?;
    Ok(rows.filter_map(|b| b.ok()).filter_map(|b| ApproverRole::decode(&b).ok()).collect())
}

fn read_approver(c: &Connection, id: &str) -> rusqlite::Result<Option<Approver>> {
    let b: Option<Vec<u8>> = c.query_row("SELECT spec FROM approvers WHERE id=?1", [id], |r| r.get(0)).optional()?;
    Ok(b.and_then(|b| Approver::decode(&b).ok()))
}

/// Inside an admission: may the approver who approved this request still approve it?
fn recheck_authority(tx: &rusqlite::Transaction<'_>, approval: &str) -> Result<(), String> {
    let db = |e: rusqlite::Error| e.to_string();
    let row = tx
        .query_row(&format!("SELECT {APPROVAL_COLS} FROM approvals WHERE id=?1"), [approval], row_approval)
        .optional()
        .map_err(db)?
        .flatten()
        .ok_or("the approval disappeared")?;
    let roles = read_roles(tx).map_err(db)?;
    let mut people = BTreeMap::new();
    for by in super::approving(&row) {
        let ap = read_approver(tx, by.as_str()).map_err(db)?;
        people.insert(by.to_string(), ap);
    }
    super::recheck(&row, &people, &roles)
}

/// Does the writer's fence still stand for this intent? When it does not (a newer attempt took the intent, or a
/// non-owner writes while the lease is live) the refused write is recorded and `false` is returned.
fn fence_stands(tx: &rusqlite::Transaction<'_>, g: &FenceGuard<'_>, to: &str) -> R<bool> {
    let now_ms = g.now_ms;
    let row: Option<(i64, i64)> = tx
        .query_row(
            "SELECT attempts, lease_until FROM intents WHERE ns=?1 AND tenant=?2 AND intent=?3",
            params![g.ns, g.tenant.as_str(), g.intent.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((fence, lease)) = row else { return Ok(true) };
    let wrong_fence = fence as u64 != g.by.fence();
    let live_lease = matches!(g.by, Writer::Takeover(_)) && lease as u64 >= now_ms;
    if !(wrong_fence || live_lease) {
        return Ok(true);
    }
    tx.execute(
        "INSERT INTO fenced_writes(ns,tenant,intent,writer,expected_fence,current_fence,lease_until,at_ms,to_state,reason) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![
            g.ns,
            g.tenant.as_str(),
            g.intent.as_str(),
            g.by.name(),
            g.by.fence() as i64,
            fence,
            lease,
            now_ms as i64,
            to,
            if wrong_fence { "a newer attempt holds this intent" } else { "the attempt's lease is still live" },
        ],
    )?;
    Ok(false)
}

/// Inside an admission transaction (ADR-0072): atomically verify and charge an
/// [`AuthorityLease`] so concurrent requests cannot double-spend vector budgets and any later
/// failure in `admit` rolls back the budget debit together with approvals, limits, and intents.
fn charge_lease_in_tx(
    tx: &rusqlite::Transaction<'_>,
    charge: &AuthorityLeaseCharge,
    now_ms: u64,
) -> Result<(), AdmitError> {
    let blob: Option<Vec<u8>> = tx
        .query_row("SELECT blob FROM authority_leases WHERE id=?1", [charge.lease_id.as_str()], |r| r.get(0))
        .optional()?;
    let lease = match blob {
        None => None,
        Some(b) => Some(AuthorityLease::decode(&b).map_err(|e| {
            AdmitError::Store(StoreError::Corrupt(format!("corrupt authority lease {}: {e}", charge.lease_id)))
        })?),
    };
    let check = super::evaluate_lease_charge(lease.as_ref(), charge, now_ms);
    match check.verdict {
        geo_rules::primitives::PrimitiveVerdict::Allow(_) => {
            if let Some(next) = &check.updated_lease {
                tx.execute(
                    "UPDATE authority_leases SET revoked_ms=?2, blob=?3 WHERE id=?1",
                    params![charge.lease_id.as_str(), next.revoked_ms.map(|v| v as i64), next.encode()],
                )?;
            }
            Ok(())
        }
        geo_rules::primitives::PrimitiveVerdict::Deny(reason) => Err(AdmitError::LeaseRejected {
            reason,
            budget_exhausted: check.budget_exhausted,
            stale_context: check.stale_context,
            unknown: false,
        }),
        geo_rules::primitives::PrimitiveVerdict::Unknown(reason) => Err(AdmitError::LeaseRejected {
            reason,
            budget_exhausted: check.budget_exhausted,
            stale_context: check.stale_context,
            unknown: true,
        }),
    }
}

fn claim_intent(tx: &rusqlite::Transaction<'_>, i: &IntentClaim, a: &Admission<'_>) -> Result<u64, AdmitError> {
    let now = a.now_ms as i64;
    // The attempt's lease: it holds until the provider's reply time (and a margin) has passed.
    let lease = a.now_ms.saturating_add(i.lease_ms) as i64;
    match &i.expect {
        IntentExpect::Absent => {
            let n = tx.execute(
                "INSERT OR IGNORE INTO intents(ns,tenant,intent,tool,operation,call,state,attempts,decision,provider_effect,detail,status,response,updated_ms,first_dispatch_ms,idem_key,key_epoch,lease_until) VALUES(?1,?2,?3,?4,?5,?6,'dispatched',1,?7,NULL,'dispatch published',NULL,NULL,?8,?8,?9,?10,?11)",
                params![i.ns, i.tenant.as_str(), i.intent.as_str(), i.tool.as_str(), i.operation, i.call.as_str(), a.decision.id.as_str(), now, i.key, i.epoch as i64, lease],
            )?;
            if n != 1 {
                return Err(AdmitError::IntentConflict("another attempt of this intent was admitted first".into()));
            }
            Ok(1)
        }
        IntentExpect::At(state, attempts) => {
            // A fresh key window (a new key epoch, or none before) restarts the window clock and
            // forgets the earlier attempt's provider record; a repeat with the same key keeps both.
            let n = tx.execute(
                "UPDATE intents SET state='dispatched', attempts=attempts+1, call=?1, decision=?2, detail='dispatch published', updated_ms=?3, lease_until=?12, idem_key=?9, key_epoch=?10, first_dispatch_ms=CASE WHEN ?11 THEN ?3 ELSE COALESCE(first_dispatch_ms, ?3) END, provider_effect=CASE WHEN ?11 THEN NULL ELSE provider_effect END, effect=CASE WHEN ?11 THEN NULL ELSE effect END, confirmed_by=NULL WHERE ns=?4 AND tenant=?5 AND intent=?6 AND state=?7 AND attempts=?8",
                params![i.call.as_str(), a.decision.id.as_str(), now, i.ns, i.tenant.as_str(), i.intent.as_str(), state.as_str(), *attempts as i64, i.key, i.epoch as i64, i.fresh_window, lease],
            )?;
            if n != 1 {
                return Err(AdmitError::IntentConflict(
                    "the intent changed while this attempt was being admitted".into(),
                ));
            }
            Ok(*attempts as u64 + 1)
        }
    }
}
