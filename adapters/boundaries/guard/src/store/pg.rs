//! The PostgreSQL implementation of [`GuardStore`](super::GuardStore) (ADR-0052 slices 8-9): the shared store that
//! several Guard replicas on several machines use, so one cap, one kill switch, one record per refund and one use per
//! approval hold across all of them.
//!
//! It does what the SQLite store does, in the same shapes:
//!
//! - **Admission** reads the one `control` row `FOR SHARE`; a rollout, a kill and a rollback take it `FOR UPDATE`. The
//!   conditional updates (approval consumption, limit reservation, intent claim) are single statements at read
//!   committed, so a row lock decides between two replicas. A deadlock is retried once.
//! - **Repeating Guard's own writes is safe.** A decision is keyed by its id; the admission insert is `ON CONFLICT DO
//!   NOTHING` inside one transaction. After a COMMIT whose answer was lost, the decision is read back by id and the
//!   call is sent only if the read finds it.
//! - **One clock.** The statements take `now_ms` from the caller, as SQLite does. In Postgres mode the engine's clock is
//!   disciplined to the database's (`PgStore::disciplined_clock`): the offset between this machine and the database
//!   is measured at start and again every few seconds, so expiries, windows, approval deadlines and leases compare on
//!   one clock to within the measurement error, not on each replica's own.
//! - **Migrations** are numbered and add-only first (see [`MIGRATIONS`]); the store records the oldest Guard version that
//!   may still write to it, and a Guard older than that refuses to open it.

use geo_contracts::*;
use postgres::types::ToSql;
use postgres::{Client, GenericClient, NoTls};
use serde_json::Value as J;
use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

use super::*;

type R<T> = Result<T, StoreError>;
type P<'a> = &'a (dyn ToSql + Sync);

/// How a database error is told to the engine. 53100 disk full; 40001 and 40P01 (serialization failure, deadlock) and
/// 57014 (statement timeout) are `Busy`; a lost connection or any error without a database code is `Unavailable`.
impl From<postgres::Error> for StoreError {
    fn from(e: postgres::Error) -> Self {
        let msg = e.as_db_error().map_or_else(|| e.to_string(), |d| d.message().to_string());
        match e.code().map(|c| c.code()) {
            Some("53100") | Some("53200") => StoreError::Full(msg),
            Some("40001") | Some("40P01") | Some("57014") | Some("55P03") => StoreError::Busy(msg),
            Some("XX001") | Some("XX002") => StoreError::Corrupt(msg),
            Some(c) if c.starts_with("08") || c.starts_with("57P") || c.starts_with("53") || c.starts_with("28") => {
                StoreError::Unavailable(msg)
            }
            Some(_) => StoreError::Other(msg),
            None => StoreError::Unavailable(format!("the database could not be reached: {msg}")),
        }
    }
}

impl From<postgres::Error> for AdmitError {
    fn from(e: postgres::Error) -> Self {
        AdmitError::Store(e.into())
    }
}

/// Whether an error means the outcome of a COMMIT is unknown: the connection broke with the commit in flight.
fn commit_unknown(e: &postgres::Error) -> bool {
    e.as_db_error().is_none()
}

fn deadlock(e: &StoreError) -> bool {
    matches!(e, StoreError::Busy(m) if m.contains("deadlock") || m.contains("could not serialize"))
}

// ------------------------------------------------------------------ the pool

struct Pool {
    url: String,
    statement_timeout_ms: u64,
    max: usize,
    state: Mutex<PoolState>,
    freed: Condvar,
}

struct PoolState {
    idle: Vec<Client>,
    /// Connections out or idle.
    total: usize,
}

struct Conn<'a> {
    pool: &'a Pool,
    client: Option<Client>,
}

impl std::ops::Deref for Conn<'_> {
    type Target = Client;
    fn deref(&self) -> &Client {
        self.client.as_ref().expect("connection present until drop")
    }
}
impl std::ops::DerefMut for Conn<'_> {
    fn deref_mut(&mut self) -> &mut Client {
        self.client.as_mut().expect("connection present until drop")
    }
}

impl Drop for Conn<'_> {
    fn drop(&mut self) {
        let Some(c) = self.client.take() else { return };
        let mut s = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
        if c.is_closed() {
            s.total -= 1;
        } else {
            s.idle.push(c);
        }
        drop(s);
        self.pool.freed.notify_one();
    }
}

impl Pool {
    fn connect(&self) -> R<Client> {
        // TLS as `sslmode` in the URL asks (A15; `store/pg_tls.rs`): encrypted unless it says `disable`.
        let plan = super::pg_tls::plan(&self.url).map_err(StoreError::Other)?;
        let mut cfg: postgres::Config = plan.url.parse().map_err(|e: postgres::Error| {
            StoreError::Other(format!("database_url is not a valid PostgreSQL URL: {e}"))
        })?;
        cfg.connect_timeout(Duration::from_secs(5));
        cfg.application_name("geo-guard");
        let mut c = match &plan.tls {
            None => cfg.connect(NoTls)?,
            Some((verify, root)) => {
                cfg.connect(super::pg_tls::connector(*verify, root.as_deref()).map_err(StoreError::Other)?)?
            }
        };
        c.batch_execute(&format!("SET statement_timeout = {}", self.statement_timeout_ms))?;
        Ok(c)
    }

    fn get(&self) -> R<Conn<'_>> {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            while let Some(c) = s.idle.pop() {
                if !c.is_closed() {
                    return Ok(Conn { pool: self, client: Some(c) });
                }
                s.total -= 1;
            }
            if s.total < self.max {
                s.total += 1;
                drop(s);
                return match self.connect() {
                    Ok(c) => Ok(Conn { pool: self, client: Some(c) }),
                    Err(e) => {
                        self.state.lock().unwrap_or_else(|x| x.into_inner()).total -= 1;
                        self.freed.notify_one();
                        Err(e)
                    }
                };
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(StoreError::Busy("all database connections are in use".into()));
            }
            s = self.freed.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

// ------------------------------------------------------------------ migrations

/// One numbered migration. `min_writer` is the oldest Guard version allowed to write to the store once this migration
/// has run: an add-only step keeps the earlier value (an older Guard goes on working), a step that removes or reshapes
/// something names the version that no longer needs it. Removing comes one release after adding.
pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
    pub min_writer: &'static str,
}

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "call path: policy, decisions, approvals, limits, intents",
        min_writer: "0.1.0-alpha.1",
        sql: "
CREATE TABLE control(id INTEGER PRIMARY KEY CHECK (id = 1), generation BIGINT NOT NULL, kill BOOLEAN NOT NULL, kill_reason TEXT NOT NULL, active_digest TEXT);
INSERT INTO control(id, generation, kill, kill_reason, active_digest) VALUES (1, 0, FALSE, '', NULL);
CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);
CREATE TABLE bundles(seq BIGSERIAL, digest TEXT PRIMARY KEY, version BIGINT NOT NULL, tenant TEXT NOT NULL, bytes BYTEA NOT NULL, added_ms BIGINT NOT NULL);
CREATE TABLE policy_log(gen BIGSERIAL PRIMARY KEY, digest TEXT, action TEXT NOT NULL, at_ms BIGINT NOT NULL, note TEXT NOT NULL);
CREATE SEQUENCE decisions_seq;
CREATE TABLE decisions(seq BIGINT NOT NULL DEFAULT nextval('decisions_seq'), id TEXT PRIMARY KEY, at_ms BIGINT NOT NULL, tenant TEXT NOT NULL, principal TEXT NOT NULL, tool TEXT NOT NULL, operation TEXT NOT NULL, call TEXT NOT NULL, mode TEXT NOT NULL, outcome TEXT NOT NULL, enforced BOOLEAN NOT NULL, dispatched BOOLEAN NOT NULL, prevented BOOLEAN NOT NULL, settled BOOLEAN NOT NULL, provider_status BIGINT, blob BYTEA NOT NULL);
CREATE INDEX decisions_at ON decisions(at_ms, seq);
CREATE TABLE approvals(seq BIGSERIAL, id TEXT PRIMARY KEY, tenant TEXT NOT NULL, principal TEXT NOT NULL, tool TEXT NOT NULL, operation TEXT NOT NULL, call TEXT NOT NULL, policy TEXT NOT NULL, state TEXT NOT NULL, requested_at_ms BIGINT NOT NULL, expires_at_ms BIGINT NOT NULL, approver TEXT, decided_at_ms BIGINT, consumed_by TEXT, summary TEXT NOT NULL, rule TEXT, rule_digest TEXT, args BYTEA, amount TEXT, policy_version BIGINT, role TEXT, escalated_ms BIGINT, chain TEXT);
CREATE TABLE consumptions(approval TEXT PRIMARY KEY, blob BYTEA NOT NULL);
CREATE TABLE usage(k TEXT PRIMARY KEY, used BIGINT NOT NULL);
CREATE TABLE reservations(id TEXT PRIMARY KEY, tenant TEXT NOT NULL, limit_id TEXT NOT NULL, k TEXT NOT NULL, amount BIGINT NOT NULL, cap BIGINT NOT NULL, amount_v TEXT NOT NULL, cap_v TEXT NOT NULL, state TEXT NOT NULL, decision TEXT NOT NULL);
CREATE INDEX reservations_decision ON reservations(decision);
CREATE TABLE intents(ns TEXT NOT NULL, tenant TEXT NOT NULL, intent TEXT NOT NULL, tool TEXT NOT NULL, operation TEXT NOT NULL, call TEXT NOT NULL, state TEXT NOT NULL, attempts BIGINT NOT NULL, decision TEXT NOT NULL, provider_effect TEXT, detail TEXT NOT NULL, status BIGINT, response BYTEA, updated_ms BIGINT NOT NULL, effect TEXT, confirmed_by TEXT, first_dispatch_ms BIGINT, idem_key TEXT, key_epoch BIGINT, PRIMARY KEY(ns, tenant, intent));
CREATE INDEX intents_effect ON intents(ns, provider_effect);
CREATE TABLE bypass(id TEXT PRIMARY KEY, decision TEXT, kind TEXT NOT NULL, detail TEXT NOT NULL, at_ms BIGINT NOT NULL);
CREATE TABLE tool_pins(name TEXT PRIMARY KEY, tool TEXT NOT NULL, source TEXT NOT NULL, digest TEXT NOT NULL, state TEXT NOT NULL, pending TEXT, first_seen_ms BIGINT NOT NULL, changed_ms BIGINT, reviewed_by TEXT, reviewed_ms BIGINT, summary TEXT NOT NULL);
CREATE TABLE tool_defs(digest TEXT PRIMARY KEY, def BYTEA NOT NULL);
CREATE TABLE provider_events(seq BIGSERIAL, id TEXT PRIMARY KEY, kind TEXT NOT NULL, received_ms BIGINT NOT NULL, effect TEXT, outcome TEXT NOT NULL);
CREATE TABLE roles(id TEXT PRIMARY KEY, spec BYTEA NOT NULL, source TEXT NOT NULL);
CREATE TABLE approvers(id TEXT PRIMARY KEY, spec BYTEA NOT NULL, source TEXT NOT NULL);
CREATE TABLE credentials(id TEXT PRIMARY KEY, kind TEXT NOT NULL, subject TEXT NOT NULL, token_sha256 TEXT NOT NULL UNIQUE, issued_ms BIGINT NOT NULL, expires_ms BIGINT, revoked_ms BIGINT, issued_by TEXT NOT NULL, note TEXT NOT NULL);
CREATE TABLE agent_kill(agent TEXT PRIMARY KEY, reason TEXT NOT NULL, at_ms BIGINT NOT NULL, by TEXT NOT NULL);
CREATE TABLE exceptions(id TEXT PRIMARY KEY, tenant TEXT NOT NULL, rule TEXT NOT NULL, until_ms BIGINT NOT NULL, revoked_ms BIGINT, spec BYTEA NOT NULL);
CREATE TABLE retired_static(token_sha256 TEXT PRIMARY KEY, kind TEXT NOT NULL, subject TEXT NOT NULL, at_ms BIGINT NOT NULL);
CREATE TABLE notify_nonces(approver TEXT NOT NULL, nonce TEXT NOT NULL, at_ms BIGINT NOT NULL, PRIMARY KEY(approver, nonce));
",
    },
    Migration {
        version: 2,
        name: "indexes for the approval lookup and the open-decision scan (add only)",
        min_writer: "0.1.0-alpha.1",
        sql: "
CREATE INDEX approvals_lookup ON approvals(tenant, principal, call, policy, state);
CREATE INDEX decisions_open ON decisions(at_ms) WHERE dispatched AND NOT settled;
",
    },
    Migration {
        version: 3,
        name: "leases and fencing tokens on intents; refused late writes (add only)",
        min_writer: "0.1.0-alpha.1",
        sql: "
ALTER TABLE intents ADD COLUMN fence BIGINT NOT NULL DEFAULT 0;
ALTER TABLE intents ADD COLUMN lease_until BIGINT NOT NULL DEFAULT 0;
ALTER TABLE intents ADD COLUMN reconcile_until BIGINT NOT NULL DEFAULT 0;
CREATE TABLE fenced_writes(id BIGSERIAL PRIMARY KEY, ns TEXT NOT NULL, tenant TEXT NOT NULL, intent TEXT NOT NULL, writer TEXT NOT NULL, expected_fence BIGINT NOT NULL, current_fence BIGINT NOT NULL, lease_until BIGINT NOT NULL, at_ms BIGINT NOT NULL, to_state TEXT NOT NULL, reason TEXT NOT NULL);
",
    },
    Migration {
        version: 4,
        name: "the evidence outbox: entries written with the decision, drained by one ledger writer (add only)",
        min_writer: "0.1.0-alpha.1",
        sql: "
CREATE TABLE evidence_outbox(id BIGSERIAL PRIMARY KEY, tenant TEXT NOT NULL, dedupe TEXT, entry TEXT NOT NULL, created_ms BIGINT NOT NULL, appended_seq BIGINT, appended_ms BIGINT);
CREATE UNIQUE INDEX evidence_outbox_dedupe ON evidence_outbox(tenant, dedupe) WHERE dedupe IS NOT NULL;
CREATE INDEX evidence_outbox_pending ON evidence_outbox(id) WHERE appended_seq IS NULL;
",
    },
    Migration {
        version: 5,
        // Add only, so the floor stays: an earlier Guard can still open the store. It does not know these columns,
        // so a replica of an earlier release must not decide or use a request that needs several approvals; upgrade
        // every replica before a role asks for more than one (ADR-0061).
        name: "approval by several named people: requesters, approvals needed, votes (B37, add only)",
        min_writer: "0.1.0-alpha.1",
        sql: "
ALTER TABLE approvals ADD COLUMN requested_by TEXT;
ALTER TABLE approvals ADD COLUMN needed BIGINT;
ALTER TABLE approvals ADD COLUMN votes TEXT;
",
    },
    Migration {
        version: 6,
        // Add only, preserving N / N+1 rolling upgrades (ADR-0052). Adds durable multi-dimensional
        // AuthorityLeases, category circuit breakers, and verified hardware approvals (ADR-0072).
        name: "durable authority leases, category circuit breakers, and hardware approvals (ADR-0072, add only)",
        min_writer: "0.1.0-alpha.1",
        sql: "
CREATE TABLE authority_leases(
    id TEXT PRIMARY KEY,
    parent_lease TEXT,
    tenant TEXT NOT NULL,
    subject TEXT NOT NULL,
    issued_ms BIGINT NOT NULL,
    expires_ms BIGINT NOT NULL,
    revoked_ms BIGINT,
    blob BYTEA NOT NULL
);
CREATE INDEX authority_leases_tenant ON authority_leases(tenant, expires_ms);
CREATE TABLE category_revocations(
    category TEXT PRIMARY KEY,
    revoked BOOLEAN NOT NULL,
    at_ms BIGINT NOT NULL,
    blob BYTEA NOT NULL
);
CREATE TABLE hardware_approvals(
    approval_id TEXT PRIMARY KEY,
    key_id TEXT NOT NULL,
    verified_ms BIGINT NOT NULL,
    assertion BYTEA NOT NULL
);
",
    },
];

/// The newest schema this Guard writes.
pub fn schema_version() -> i64 {
    MIGRATIONS.last().map_or(0, |m| m.version)
}

// ------------------------------------------------------------------ the store

/// Which Guard build is opening the store: its version (checked against the store's oldest allowed writer) and the
/// newest schema it knows. The defaults are this build; the migration tests open as an older one.
#[derive(Clone, Debug)]
pub struct Build {
    pub version: String,
    pub max_schema: i64,
}

impl Default for Build {
    fn default() -> Self {
        Build { version: env!("CARGO_PKG_VERSION").to_string(), max_schema: schema_version() }
    }
}

/// Advisory-lock key of the ledger writer (migrations use 7240001).
const WRITER_LOCK_KEY: i64 = 7240002;

/// One outbox row as the ledger writer reads it.
#[derive(Debug, Clone)]
pub struct OutboxRecord {
    pub id: i64,
    pub tenant: String,
    pub row: OutboxRow,
}

/// The ledger writer's hold on its role (see [`PgStore::try_writer_lock`]).
pub struct WriterLock {
    client: Client,
}

impl WriterLock {
    /// Whether the connection (and so the lock) is still there. A writer that sees `false` stops appending.
    pub fn held(&mut self) -> bool {
        !self.client.is_closed() && self.client.simple_query("SELECT 1").is_ok()
    }
}

pub struct PgStore {
    pool: Pool,
    unavailable: std::sync::atomic::AtomicBool,
}

/// What a caller may choose when opening (the defaults are what the Guard uses).
#[derive(Clone, Debug)]
pub struct PgOptions {
    pub statement_timeout_ms: u64,
    pub pool_size: usize,
}

impl Default for PgOptions {
    fn default() -> Self {
        PgOptions { statement_timeout_ms: 2_000, pool_size: 16 }
    }
}

fn approval_state(s: &str) -> ApprovalState {
    ApprovalState::parse(s).unwrap_or(ApprovalState::Revoked)
}

/// Retry a database step once after a deadlock.
fn retry_once<T>(mut f: impl FnMut() -> Result<T, AdmitError>) -> Result<T, AdmitError> {
    match f() {
        Err(AdmitError::Store(e)) if deadlock(&e) => f(),
        r => r,
    }
}

fn retry_store_once<T>(mut f: impl FnMut() -> R<T>) -> R<T> {
    match f() {
        Err(e) if deadlock(&e) => f(),
        r => r,
    }
}

impl PgStore {
    pub fn open(url: &str, o: &PgOptions) -> R<PgStore> {
        PgStore::open_as(url, o, &Build::default())
    }

    pub fn open_as(url: &str, o: &PgOptions, build: &Build) -> R<PgStore> {
        let s = PgStore {
            pool: Pool {
                url: url.to_string(),
                statement_timeout_ms: o.statement_timeout_ms.max(1),
                max: o.pool_size.max(1),
                state: Mutex::new(PoolState { idle: vec![], total: 0 }),
                freed: Condvar::new(),
            },
            unavailable: Default::default(),
        };
        s.migrate(build)?;
        Ok(s)
    }

    fn c(&self) -> R<Conn<'_>> {
        self.reachable()?;
        self.pool.get()
    }

    fn reachable(&self) -> R<()> {
        if self.unavailable.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(StoreError::Unavailable("the store cannot be reached (simulated)".into()));
        }
        Ok(())
    }

    /// Apply the migrations this Guard knows, once, under an advisory lock so that replicas starting together do not
    /// race. The Guard refuses a store whose oldest allowed writer is newer than this Guard.
    fn migrate(&self, build: &Build) -> R<()> {
        let mut c = self.pool.get()?;
        let mut tx = c.transaction()?;
        tx.batch_execute("SELECT pg_advisory_xact_lock(7240001)")?;
        tx.batch_execute("CREATE TABLE IF NOT EXISTS schema_migrations(version BIGINT PRIMARY KEY, name TEXT NOT NULL, min_writer TEXT NOT NULL)")?;
        let have: i64 = tx.query_one("SELECT COALESCE(max(version), 0) FROM schema_migrations", &[])?.get(0);
        let floor: Option<String> = tx
            .query_opt("SELECT min_writer FROM schema_migrations ORDER BY version DESC LIMIT 1", &[])?
            .map(|r| r.get(0));
        if let Some(f) = floor
            && version_lt(&build.version, &f)
        {
            return Err(StoreError::Other(format!(
                "this Guard store no longer accepts writes from Guard {} (it needs {f} or newer): it is not opened. Upgrade this Guard",
                build.version
            )));
        }
        for m in MIGRATIONS.iter().filter(|m| m.version > have && m.version <= build.max_schema) {
            tx.batch_execute(m.sql)?;
            // An add-only step keeps the earlier floor.
            let floor = if m.min_writer.is_empty() { None } else { Some(m.min_writer) };
            let prev: Option<String> = tx
                .query_opt("SELECT min_writer FROM schema_migrations ORDER BY version DESC LIMIT 1", &[])?
                .map(|r| r.get(0));
            let keep = match (prev, floor) {
                (Some(p), Some(f)) if version_lt(&p, f) => f.to_string(),
                (Some(p), _) => p,
                (None, Some(f)) => f.to_string(),
                (None, None) => build.version.clone(),
            };
            tx.execute(
                "INSERT INTO schema_migrations(version, name, min_writer) VALUES($1,$2,$3)",
                &[&m.version, &m.name, &keep],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Test hook (M5): simulate a store that cannot be reached.
    pub fn simulate_unavailable(&self, on: bool) {
        self.unavailable.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// The database's clock, in milliseconds since the epoch.
    pub fn db_now_ms(&self) -> R<u64> {
        let r = self.c()?.query_one("SELECT (extract(epoch FROM clock_timestamp()) * 1000)::bigint", &[])?;
        Ok(r.get::<_, i64>(0) as u64)
    }

    /// `base`, moved by the measured offset between this machine and the database, re-measured every `every`. The
    /// offset is taken at the midpoint of the round trip. A database that cannot be asked leaves the last offset.
    pub fn disciplined_clock(self: &Arc<Self>, base: crate::util::Clock, every: Duration) -> crate::util::Clock {
        let offset = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let measure = |s: &PgStore, base: &crate::util::Clock| -> Option<i64> {
            let (t0, d, t1) = (base(), s.db_now_ms().ok()?, base());
            Some(d as i64 - ((t0 + t1) / 2) as i64)
        };
        if let Some(o) = measure(self, &base) {
            offset.store(o, std::sync::atomic::Ordering::SeqCst);
        }
        let (weak, off, b) = (Arc::downgrade(self), offset.clone(), base.clone());
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(every);
                let Some(s): Option<Arc<PgStore>> = Weak::upgrade(&weak) else { return };
                if let Some(o) = measure(&s, &b) {
                    off.store(o, std::sync::atomic::Ordering::SeqCst);
                }
            }
        });
        Arc::new(move || (base() as i64 + offset.load(std::sync::atomic::Ordering::SeqCst)).max(0) as u64)
    }

    // ------------------------------------------------------------ policy

    pub fn generation(&self) -> R<u64> {
        let r = self.c()?.query_one("SELECT generation FROM control WHERE id=1", &[])?;
        Ok(r.get::<_, i64>(0) as u64)
    }

    pub fn active(&self) -> R<Option<Active>> {
        let mut c = self.c()?;
        let r = c.query_one("SELECT generation, active_digest FROM control WHERE id=1", &[])?;
        let (gn, digest): (i64, Option<String>) = (r.get(0), r.get(1));
        let Some(digest) = digest else { return Ok(None) };
        let bytes: Vec<u8> = c.query_one("SELECT bytes FROM bundles WHERE digest=$1", &[&digest])?.get(0);
        let bundle = PolicyBundle::decode(&bytes).map_err(|e| StoreError::Other(format!("stored bundle: {e}")))?;
        let activated: Option<i64> =
            c.query_one("SELECT max(at_ms) FROM policy_log WHERE digest=$1", &[&digest])?.get(0);
        Ok(Some(Active {
            generation: gn as u64,
            digest: Digest::parse(&digest).ok_or_else(|| StoreError::Other("stored digest".into()))?,
            bundle,
            activated_ms: activated.unwrap_or(0) as u64,
        }))
    }

    pub fn history(&self) -> R<Vec<(Digest, u64, String)>> {
        let rows = self.c()?.query("SELECT digest, version, tenant FROM bundles ORDER BY seq DESC", &[])?;
        Ok(rows
            .iter()
            .filter_map(|r| Some((Digest::parse(&r.get::<_, String>(0))?, r.get::<_, i64>(1) as u64, r.get(2))))
            .collect())
    }

    pub fn activate(&self, bundle: &PolicyBundle, action: &str, now_ms: u64) -> R<(u64, Digest)> {
        let digest = geo_rules::guard::digest(bundle);
        let mut c = self.c()?;
        let mut tx = c.transaction()?;
        let ctl = tx.query_one("SELECT generation, active_digest FROM control WHERE id=1 FOR UPDATE", &[])?;
        let (gen0, active): (i64, Option<String>) = (ctl.get(0), ctl.get(1));
        if active.as_deref() == Some(digest.as_str()) {
            return Ok((gen0 as u64, digest));
        }
        let known = tx.query_opt("SELECT 1 FROM bundles WHERE digest=$1", &[&digest.as_str()])?.is_some();
        if let Some(a) = &active {
            let row = tx.query_one("SELECT tenant, version FROM bundles WHERE digest=$1", &[a])?;
            let (at, av): (String, i64) = (row.get(0), row.get(1));
            if at != bundle.tenant.as_str() {
                return Err(StoreError::Other(format!(
                    "bundle is for tenant {}, this store serves {at}",
                    bundle.tenant
                )));
            }
            let is_rollback = action == "rollback" && known;
            if !is_rollback && (bundle.version as i64) <= av {
                return Err(StoreError::Other(format!(
                    "stale deployment refused: bundle version {} is not newer than the active version {av}",
                    bundle.version
                )));
            }
        }
        tx.execute(
            "INSERT INTO bundles(digest, version, tenant, bytes, added_ms) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
            &[&digest.as_str(), &(bundle.version as i64), &bundle.tenant.as_str(), &bundle.encode(), &(now_ms as i64)],
        )?;
        let gn: i64 = tx
            .query_one(
                "INSERT INTO policy_log(digest, action, at_ms, note) VALUES($1,$2,$3,$4) RETURNING gen",
                &[&digest.as_str(), &action, &(now_ms as i64), &format!("version {}", bundle.version)],
            )?
            .get(0);
        tx.execute("UPDATE control SET generation=$1, active_digest=$2 WHERE id=1", &[&gn, &digest.as_str()])?;
        tx.commit()?;
        Ok((gn as u64, digest))
    }

    pub fn bundle_bytes(&self, d: &Digest) -> R<Option<Vec<u8>>> {
        Ok(self.c()?.query_opt("SELECT bytes FROM bundles WHERE digest=$1", &[&d.as_str()])?.map(|r| r.get(0)))
    }

    pub fn kill(&self) -> R<(bool, String)> {
        let r = self.c()?.query_one("SELECT kill, kill_reason FROM control WHERE id=1", &[])?;
        Ok((r.get(0), r.get(1)))
    }

    pub fn set_kill(&self, on: bool, reason: &str, now_ms: u64) -> R<u64> {
        let mut c = self.c()?;
        let mut tx = c.transaction()?;
        tx.query_one("SELECT generation FROM control WHERE id=1 FOR UPDATE", &[])?;
        let gn: i64 = tx
            .query_one(
                "INSERT INTO policy_log(digest, action, at_ms, note) VALUES(NULL,$1,$2,$3) RETURNING gen",
                &[&if on { "kill_on" } else { "kill_off" }, &(now_ms as i64), &reason],
            )?
            .get(0);
        tx.execute("UPDATE control SET generation=$1, kill=$2, kill_reason=$3 WHERE id=1", &[&gn, &on, &reason])?;
        tx.commit()?;
        Ok(gn as u64)
    }

    // --------------------------------------------------------- decisions

    pub fn save_decision(&self, d: &GuardDecision, settled: bool, status: Option<u16>) -> R<()> {
        save_decision(&mut *self.c()?, d, settled, status)
    }

    /// The decision and its evidence entries commit together (or neither does).
    pub fn save_decision_with(
        &self,
        d: &GuardDecision,
        settled: bool,
        status: Option<u16>,
        tenant: &str,
        rows: &[OutboxRow],
        now_ms: u64,
    ) -> R<()> {
        let mut c = self.c()?;
        let mut tx = c.transaction()?;
        save_decision(&mut tx, d, settled, status)?;
        insert_outbox(&mut tx, tenant, rows, now_ms)?;
        tx.commit()?;
        Ok(())
    }

    pub fn outbox_append(&self, tenant: &str, rows: &[OutboxRow], now_ms: u64) -> R<()> {
        let mut c = self.c()?;
        let mut tx = c.transaction()?;
        insert_outbox(&mut tx, tenant, rows, now_ms)?;
        tx.commit()?;
        Ok(())
    }

    // ------------------------------------------------ the ledger writer's side of the outbox

    /// Take the ledger writer's lock: a session advisory lock on a connection of its own that never returns to the
    /// pool. `None` when another writer holds it. The lock is released if that connection is lost.
    pub fn try_writer_lock(&self) -> R<Option<WriterLock>> {
        self.reachable()?;
        let mut client = self.pool.connect()?;
        let got: bool = client.query_one("SELECT pg_try_advisory_lock($1)", &[&WRITER_LOCK_KEY])?.get(0);
        Ok(got.then_some(WriterLock { client }))
    }

    /// Entries not yet appended to the ledger, oldest id first. Never `id > last`: ids commit out of order, and a row
    /// that commits late is found here when it appears.
    pub fn outbox_pending(&self, limit: usize) -> R<Vec<OutboxRecord>> {
        let rows = self.c()?.query(
            "SELECT id, tenant, entry FROM evidence_outbox WHERE appended_seq IS NULL ORDER BY id LIMIT $1",
            &[&(limit as i64)],
        )?;
        Ok(rows
            .iter()
            .map(|r| OutboxRecord { id: r.get(0), tenant: r.get(1), row: OutboxRow { dedupe: None, entry: r.get(2) } })
            .collect())
    }

    /// The row is in the ledger at `seq`. Rows stay (marked) so their dedupe keys keep a repeat out; `prune` removes
    /// old ones.
    pub fn outbox_mark(&self, id: i64, seq: u64, now_ms: u64) -> R<bool> {
        let n = self.c()?.execute(
            "UPDATE evidence_outbox SET appended_seq=$1, appended_ms=$2 WHERE id=$3 AND appended_seq IS NULL",
            &[&(seq as i64), &(now_ms as i64), &id],
        )?;
        Ok(n == 1)
    }

    /// (waiting, appended) rows.
    pub fn outbox_counts(&self) -> R<(u64, u64)> {
        let r = self.c()?.query_one(
            "SELECT count(*) FILTER (WHERE appended_seq IS NULL), count(*) FILTER (WHERE appended_seq IS NOT NULL) FROM evidence_outbox",
            &[],
        )?;
        Ok((r.get::<_, i64>(0) as u64, r.get::<_, i64>(1) as u64))
    }

    /// Forget appended rows older than `before_ms`. A row forgotten can no longer stop a repeat of the same entry, so
    /// keep them for longer than any decision stays open.
    pub fn outbox_prune(&self, before_ms: u64) -> R<u64> {
        Ok(self.c()?.execute(
            "DELETE FROM evidence_outbox WHERE appended_seq IS NOT NULL AND appended_ms < $1",
            &[&(before_ms as i64)],
        )?)
    }

    pub fn decisions(&self, limit: usize) -> R<Vec<GuardDecision>> {
        let rows =
            self.c()?.query("SELECT blob FROM decisions ORDER BY at_ms DESC, seq DESC LIMIT $1", &[&(limit as i64)])?;
        Ok(rows.iter().filter_map(|r| GuardDecision::decode(&r.get::<_, Vec<u8>>(0)).ok()).collect())
    }

    pub fn decisions_after(&self, after_seq: u64, limit: usize) -> R<DecisionPage> {
        let limit = limit.clamp(1, 2000);
        if after_seq > i64::MAX as u64 {
            return Ok(DecisionPage { decisions: vec![], has_more: false, next_after_seq: after_seq });
        }
        let rows = self.c()?.query(
            "SELECT seq, blob FROM decisions WHERE seq > $1 ORDER BY seq ASC LIMIT $2",
            &[&(after_seq as i64), &((limit + 1) as i64)],
        )?;
        let mut items: Vec<(u64, GuardDecision)> = vec![];
        for r in &rows {
            let seq = r.get::<_, i64>(0) as u64;
            let blob = r.get::<_, Vec<u8>>(1);
            if let Ok(d) = GuardDecision::decode(&blob) {
                items.push((seq, d));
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
        let r = self.c()?.query_opt("SELECT blob FROM decisions WHERE id=$1", &[&id])?;
        Ok(r.and_then(|r| GuardDecision::decode(&r.get::<_, Vec<u8>>(0)).ok()))
    }

    pub fn count_decisions(&self) -> R<u64> {
        Ok(self.c()?.query_one("SELECT count(*) FROM decisions", &[])?.get::<_, i64>(0) as u64)
    }

    pub fn in_flight(&self) -> R<Vec<GuardDecision>> {
        let rows =
            self.c()?.query("SELECT blob FROM decisions WHERE dispatched AND NOT settled ORDER BY at_ms, seq", &[])?;
        Ok(rows.iter().filter_map(|r| GuardDecision::decode(&r.get::<_, Vec<u8>>(0)).ok()).collect())
    }

    // --------------------------------------------------------- approvals

    pub fn pending_for(
        &self,
        tenant: &Id,
        principal: &Id,
        call: &Digest,
        policy: &Digest,
        now_ms: u64,
    ) -> R<Option<ApprovalRequest>> {
        let r = self.c()?.query_opt(
            "SELECT id FROM approvals WHERE tenant=$1 AND principal=$2 AND call=$3 AND policy=$4 AND state='pending' AND expires_at_ms>$5 ORDER BY requested_at_ms DESC, seq DESC LIMIT 1",
            &[&tenant.as_str(), &principal.as_str(), &call.as_str(), &policy.as_str(), &(now_ms as i64)],
        )?;
        match r {
            Some(r) => self.approval(&r.get::<_, String>(0)),
            None => Ok(None),
        }
    }

    /// The newest denial of exactly this call decided after `since_ms` (the policy is not part of it: a person's no is about
    /// the call). See [`GuardStore::denied_since`]. The `approvals_lookup` index covers tenant, principal and call.
    pub fn denied_since(
        &self,
        tenant: &Id,
        principal: &Id,
        call: &Digest,
        since_ms: u64,
    ) -> R<Option<ApprovalRequest>> {
        let r = self.c()?.query_opt(
            "SELECT id FROM approvals WHERE tenant=$1 AND principal=$2 AND call=$3 AND state='denied' AND decided_at_ms>$4 ORDER BY decided_at_ms DESC, seq DESC LIMIT 1",
            &[&tenant.as_str(), &principal.as_str(), &call.as_str(), &(since_ms as i64)],
        )?;
        match r {
            Some(r) => self.approval(&r.get::<_, String>(0)),
            None => Ok(None),
        }
    }

    pub fn usable_approval(
        &self,
        tenant: &Id,
        principal: &Id,
        call: &Digest,
        policy: &Digest,
        now_ms: u64,
    ) -> R<Option<ApprovalRequest>> {
        let r = self.c()?.query_opt(
            "SELECT id FROM approvals WHERE tenant=$1 AND principal=$2 AND call=$3 AND policy=$4 AND state='approved' AND expires_at_ms>$5 ORDER BY decided_at_ms, seq LIMIT 1",
            &[&tenant.as_str(), &principal.as_str(), &call.as_str(), &policy.as_str(), &(now_ms as i64)],
        )?;
        match r {
            Some(r) => self.approval(&r.get::<_, String>(0)),
            None => Ok(None),
        }
    }

    pub fn create_approval(&self, a: &ApprovalRequest, chain: &[Id]) -> R<()> {
        let args = a.arguments.as_ref().map(|m| Value::Map(m.clone()).encode());
        let amount = a.amount.as_ref().map(|v| String::from_utf8_lossy(&v.encode()).into_owned());
        let chain = serde_json::to_string(&chain.iter().map(|c| c.as_str()).collect::<Vec<_>>()).unwrap_or_default();
        self.c()?.execute(
            "INSERT INTO approvals(id,tenant,principal,tool,operation,call,policy,state,requested_at_ms,expires_at_ms,approver,decided_at_ms,consumed_by,summary,rule,rule_digest,args,amount,policy_version,role,escalated_ms,chain,requested_by,needed,votes) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,NULL,NULL,NULL,$11,$12,$13,$14,$15,$16,$17,NULL,$18,$19,$20,$21)",
            &[
                &a.id.as_str(),
                &a.tenant.as_str(),
                &a.principal.as_str(),
                &a.tool.as_str(),
                &a.operation,
                &a.call.as_str(),
                &a.policy.as_str(),
                &a.state.as_str(),
                &(a.requested_at_ms as i64),
                &(a.expires_at_ms as i64),
                &a.summary,
                &a.rule.as_ref().map(|r| r.as_str()),
                &a.rule_digest.as_ref().map(|d| d.as_str()),
                &args,
                &amount,
                &a.policy_version.map(|v| v as i64),
                &a.role.as_ref().map(|r| r.as_str()),
                &chain,
                &super::ids_text(&a.requested_by),
                &a.approvals_needed.map(|n| n as i64),
                &super::votes_text(&a.votes),
            ],
        )?;
        Ok(())
    }

    pub fn approval_chain(&self, id: &str) -> R<Vec<Id>> {
        let t: Option<Option<String>> =
            self.c()?.query_opt("SELECT chain FROM approvals WHERE id=$1", &[&id])?.map(|r| r.get(0));
        let names: Vec<String> = t.flatten().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Ok(names.into_iter().filter_map(|n| Id::new(n).ok()).collect())
    }

    pub fn escalate(&self, id: &str, to: &Id, now_ms: u64) -> R<bool> {
        let n = self.c()?.execute(
            "UPDATE approvals SET role=$1, escalated_ms=$2 WHERE id=$3 AND state='pending'",
            &[&to.as_str(), &(now_ms as i64), &id],
        )?;
        Ok(n == 1)
    }

    pub fn approval(&self, id: &str) -> R<Option<ApprovalRequest>> {
        let r = self.c()?.query_opt(&format!("SELECT {APPROVAL_COLS} FROM approvals WHERE id=$1"), &[&id])?;
        Ok(r.and_then(|r| row_approval(&r)))
    }

    pub fn approvals(&self, state: Option<&str>, limit: usize) -> R<Vec<ApprovalRequest>> {
        let rows = self.c()?.query(
            &format!("SELECT {APPROVAL_COLS} FROM approvals WHERE ($1::text IS NULL OR state=$1::text) ORDER BY requested_at_ms DESC, seq DESC LIMIT $2"),
            &[&state, &(limit as i64)],
        )?;
        Ok(rows.iter().filter_map(row_approval).collect())
    }

    pub fn decide(&self, id: &str, approve: bool, approver: &Id, now_ms: u64) -> R<Result<ApprovalRequest, String>> {
        let n = self.c()?.execute(
            "UPDATE approvals SET state=$1, approver=$2, decided_at_ms=$3 WHERE id=$4 AND state='pending' AND expires_at_ms>$3",
            &[&if approve { "approved" } else { "denied" }, &approver.as_str(), &(now_ms as i64), &id],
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

    /// B37: one approver's vote; the row is locked while it is read and written (see [`super::apply_vote`]).
    pub fn vote(&self, id: &str, v: &ApprovalVote, now_ms: u64) -> R<Result<ApprovalRequest, String>> {
        let mut c = self.c()?;
        let mut tx = c.transaction()?;
        let Some(a) = tx
            .query_opt(&format!("SELECT {APPROVAL_COLS} FROM approvals WHERE id=$1 FOR UPDATE"), &[&id])?
            .and_then(|r| row_approval(&r))
        else {
            return Ok(Err(format!("no approval {id}")));
        };
        let out = match super::apply_vote(&a, v, now_ms) {
            Ok(out) => out,
            Err(m) => return Ok(Err(m)),
        };
        tx.execute(
            "UPDATE approvals SET state=$1, approver=$2, decided_at_ms=$3, votes=$4 WHERE id=$5 AND state='pending'",
            &[
                &out.state.as_str(),
                &out.approver.as_ref().map(|x| x.as_str()),
                &out.decided_at_ms.map(|d| d as i64),
                &super::votes_text(&out.votes),
                &id,
            ],
        )?;
        tx.commit()?;
        Ok(Ok(out))
    }

    /// B37: add requesters to a pending request (the row is locked while it is read and written).
    pub fn add_requesters(&self, id: &str, who: &[Id]) -> R<()> {
        let mut c = self.c()?;
        let mut tx = c.transaction()?;
        let Some(r) =
            tx.query_opt("SELECT requested_by FROM approvals WHERE id=$1 AND state='pending' FOR UPDATE", &[&id])?
        else {
            return Ok(());
        };
        if let Some(all) = super::with_requesters(&super::ids_from(r.get(0)), who) {
            tx.execute(
                "UPDATE approvals SET requested_by=$1 WHERE id=$2 AND state='pending'",
                &[&super::ids_text(&Some(all)), &id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn revoke(&self, id: &str, approver: &Id, now_ms: u64) -> R<Result<ApprovalRequest, String>> {
        let n = self.c()?.execute(
            "UPDATE approvals SET state='revoked', approver=$1, decided_at_ms=$2 WHERE id=$3 AND state IN ('pending','approved')",
            &[&approver.as_str(), &(now_ms as i64), &id],
        )?;
        let a = self.approval(id)?;
        Ok(match (n, a) {
            (1, Some(a)) => Ok(a),
            (_, None) => Err(format!("no approval {id}")),
            (_, Some(a)) => Err(format!("approval {id} is already {}", a.state.as_str())),
        })
    }

    // -------------------------------------------------------- admission

    pub fn admit(&self, a: &Admission<'_>) -> Result<Admitted, AdmitError> {
        self.reachable()?;
        retry_once(|| self.admit_once(a))
    }

    fn admit_once(&self, a: &Admission<'_>) -> Result<Admitted, AdmitError> {
        let mut c = self.pool.get()?;
        let mut tx = c.transaction()?;
        // The control row is read FOR SHARE: admissions share it, a rollout, a kill or a rollback (FOR UPDATE) waits
        // for them and then fences every call evaluated before it.
        let ctl = tx.query_one("SELECT generation, kill, kill_reason FROM control WHERE id=1 FOR SHARE", &[])?;
        let (gn, kill, why): (i64, bool, String) = (ctl.get(0), ctl.get(1), ctl.get(2));
        if gn as u64 != a.generation {
            return Err(AdmitError::Fenced { evaluated: a.generation, current: gn as u64 });
        }
        if kill {
            return Err(AdmitError::KillSwitch(why));
        }
        let agent = a.decision.principal.workload.as_str();
        if let Some(r) = tx.query_opt("SELECT reason FROM agent_kill WHERE agent=$1", &[&agent])? {
            let reason: String = r.get(0);
            return Err(AdmitError::KillSwitch(format!(
                "agent {agent} is stopped{}",
                if reason.is_empty() { String::new() } else { format!(": {reason}") }
            )));
        }
        let now = a.now_ms as i64;
        if let Some(u) = &a.approval {
            let n = tx.execute(
                "UPDATE approvals SET state='consumed', consumed_by=$1 WHERE id=$2 AND state='approved' AND expires_at_ms>$3 AND tenant=$4 AND principal=$5 AND tool=$6 AND operation=$7 AND call=$8 AND policy=$9",
                &[&a.decision.id.as_str(), &u.id.as_str(), &now, &u.tenant.as_str(), &u.principal.as_str(), &u.tool.as_str(), &u.operation, &u.call.as_str(), &u.policy.as_str()],
            )?;
            if n == 1 {
                if let Err(w) = recheck_authority(&mut tx, u.id.as_str()) {
                    return Err(AdmitError::ApprovalUnusable(w));
                }
            } else {
                let st: Option<String> =
                    tx.query_opt("SELECT state FROM approvals WHERE id=$1", &[&u.id.as_str()])?.map(|r| r.get(0));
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
                "INSERT INTO consumptions(approval, blob) VALUES($1,$2) ON CONFLICT DO NOTHING",
                &[&u.id.as_str(), &cons.encode()],
            )?;
        }
        let mut reservations = vec![];
        for l in &a.limits {
            tx.execute("INSERT INTO usage(k, used) VALUES($1, 0) ON CONFLICT DO NOTHING", &[&l.key])?;
            // The row lock makes this the arbiter between replicas: one conditional update, never a read then a write.
            let n = tx.execute(
                "UPDATE usage SET used = used + $1 WHERE k=$2 AND used + $1 <= $3",
                &[&l.amount_micros, &l.key, &l.cap_micros],
            )?;
            if n != 1 {
                let used: i64 = tx.query_one("SELECT used FROM usage WHERE k=$1", &[&l.key])?.get(0);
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
                "INSERT INTO reservations(id,tenant,limit_id,k,amount,cap,amount_v,cap_v,state,decision) VALUES($1,$2,$3,$4,$5,$6,$7,$8,'reserved',$9) ON CONFLICT DO NOTHING",
                &[&rid.as_str(), &a.decision.principal.tenant.as_ref().map_or("", |t| t.as_str()), &l.limit.as_str(), &l.key, &l.amount_micros, &l.cap_micros,
                    &String::from_utf8_lossy(&l.value.encode()).to_string(), &String::from_utf8_lossy(&l.cap.encode()).to_string(), &a.decision.id.as_str()],
            )?;
            reservations.push(rid);
        }
        // ADR-0072: lock the lease row FOR UPDATE inside the same admission transaction so
        // concurrent Guard replicas cannot double-spend a shared AuthorityLease, and any later
        // failure (intent conflict / fence / limit) rolls back the budget debit atomically.
        if let Some(charge) = &a.authority_lease {
            charge_lease_in_tx(&mut tx, charge, a.now_ms)?;
        }
        let fence = match &a.intent {
            Some(i) => Some(claim_intent(&mut tx, i, a)?),
            None => None,
        };
        let mut d = a.decision.clone();
        d.reservations = reservations.clone();
        insert_decision_once(&mut tx, &d)?;
        insert_outbox(&mut tx, a.decision.principal.tenant.as_ref().map_or("", |t| t.as_str()), &a.outbox, a.now_ms)?;
        match tx.commit() {
            Ok(()) => Ok(Admitted { reservations, fence }),
            Err(e) if commit_unknown(&e) => {
                // The connection broke with the COMMIT in flight: it may or may not have been applied. Read the
                // decision back by id on a fresh connection; with no record, the call is not sent.
                match self.read_back_admission(a.decision.id.as_str()) {
                    Ok(true) => Ok(Admitted { reservations, fence }),
                    Ok(false) => Err(AdmitError::Store(StoreError::Unavailable(
                        "the database connection was lost while committing, and the admission was not recorded: nothing was sent".into(),
                    ))),
                    Err(_) => Err(AdmitError::Store(StoreError::Unavailable(
                        "the database connection was lost while committing, and the result could not be read back: nothing was sent".into(),
                    ))),
                }
            }
            Err(e) => Err(e.into()),
        }
    }

    /// After a commit with an unknown result: is the admission's decision there, dispatched?
    fn read_back_admission(&self, decision: &str) -> R<bool> {
        let mut last = StoreError::Unavailable("no connection".into());
        for _ in 0..3 {
            match self.pool.connect() {
                Ok(mut c) => {
                    return match c.query_opt("SELECT 1 FROM decisions WHERE id=$1", &[&decision]) {
                        Ok(r) => Ok(r.is_some()),
                        Err(e) => Err(e.into()),
                    };
                }
                Err(e) => {
                    last = e;
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        Err(last)
    }

    pub fn settle_reservations(&self, decision: &str, to: ReservationState, guard: Option<FenceGuard<'_>>) -> R<()> {
        let mut c = self.c()?;
        let mut tx = c.transaction()?;
        if let Some(g) = guard
            && !fence_stands(&mut tx, &g, to.as_str())?
        {
            tx.commit()?;
            return Ok(());
        }
        let rows = tx.query(
            "SELECT id, k, amount FROM reservations WHERE decision=$1 AND state IN ('reserved','unknown') ORDER BY k FOR UPDATE",
            &[&decision],
        )?;
        for r in rows {
            let (id, k, amount): (String, String, i64) = (r.get(0), r.get(1), r.get(2));
            let n = tx.execute(
                "UPDATE reservations SET state=$1 WHERE id=$2 AND state IN ('reserved','unknown')",
                &[&to.as_str(), &id],
            )?;
            if n == 1 && to == ReservationState::Released {
                tx.execute("UPDATE usage SET used = used - $1 WHERE k=$2", &[&amount, &k])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn usage(&self, key: &str) -> R<i64> {
        Ok(self.c()?.query_opt("SELECT used FROM usage WHERE k=$1", &[&key])?.map_or(0, |r| r.get(0)))
    }

    pub fn shadow_add(&self, key: &str, amount: i64, cap: i64) -> R<(i64, bool)> {
        let mut c = self.c()?;
        let mut tx = c.transaction()?;
        tx.execute("INSERT INTO usage(k, used) VALUES($1, 0) ON CONFLICT DO NOTHING", &[&key])?;
        let before: i64 = tx.query_one("SELECT used FROM usage WHERE k=$1 FOR UPDATE", &[&key])?.get(0);
        tx.execute("UPDATE usage SET used = used + $1 WHERE k=$2", &[&amount, &key])?;
        tx.commit()?;
        Ok((before, before + amount > cap))
    }

    pub fn reservations(&self, decision: &str) -> R<Vec<Reservation>> {
        let rows = self.c()?.query(
            "SELECT id,tenant,limit_id,k,amount_v,cap_v,state,decision FROM reservations WHERE decision=$1 ORDER BY id",
            &[&decision],
        )?;
        let mut out = vec![];
        for r in rows {
            let g = |i: usize| r.get::<_, String>(i);
            let (Ok(id), Ok(tenant), Ok(limit), Ok(decision), Ok(amount), Ok(cap), Some(state)) = (
                Id::new(g(0)),
                Id::new(g(1)),
                Id::new(g(2)),
                Id::new(g(7)),
                Value::decode(g(4).as_bytes()),
                Value::decode(g(5).as_bytes()),
                ReservationState::parse(&g(6)),
            ) else {
                continue;
            };
            out.push(Reservation { id, tenant, limit, key: g(3), amount, cap, state, decision });
        }
        Ok(out)
    }

    // ----------------------------------------------------------- intents

    pub fn intent(&self, ns: &str, tenant: &Id, intent: &Id) -> R<Option<IntentRow>> {
        let r = self.c()?.query_opt(
            &format!("SELECT {INTENT_COLS} FROM intents WHERE ns=$1 AND tenant=$2 AND intent=$3"),
            &[&ns, &tenant.as_str(), &intent.as_str()],
        )?;
        Ok(r.and_then(|r| row_intent(&r)))
    }

    pub fn intent_by_effect(&self, ns: &str, effect: &str) -> R<Option<IntentRow>> {
        let r = self.c()?.query_opt(
            &format!(
                "SELECT {INTENT_COLS} FROM intents WHERE ns=$1 AND provider_effect=$2 ORDER BY updated_ms DESC LIMIT 1"
            ),
            &[&ns, &effect],
        )?;
        Ok(r.and_then(|r| row_intent(&r)))
    }

    pub fn intents_to_reconcile(&self, cutoff_ms: u64, limit: usize) -> R<Vec<IntentRow>> {
        let rows = self.c()?.query(
            &format!("SELECT {INTENT_COLS} FROM intents WHERE ns='enforce' AND state IN ('dispatched','outcome_unknown','acknowledged') AND updated_ms<=$1 ORDER BY updated_ms LIMIT $2"),
            &[&(cutoff_ms as i64), &(limit as i64)],
        )?;
        Ok(rows.iter().filter_map(row_intent).collect())
    }

    pub fn claim_for_reconcile(&self, now_ms: u64, cutoff_ms: u64, limit: usize, lease_ms: u64) -> R<Vec<IntentRow>> {
        let mut c = self.c()?;
        let mut tx = c.transaction()?;
        // Rows another replica is reconciling right now are skipped, not waited for.
        let rows = tx.query(
            &format!("SELECT {INTENT_COLS} FROM intents WHERE ns='enforce' AND state IN ('dispatched','outcome_unknown','acknowledged') AND updated_ms<=$1 AND lease_until<$2 AND reconcile_until<$2 ORDER BY updated_ms LIMIT $3 FOR UPDATE SKIP LOCKED"),
            &[&(cutoff_ms as i64), &(now_ms as i64), &(limit as i64)],
        )?;
        let out: Vec<IntentRow> = rows.iter().filter_map(row_intent).collect();
        for r in &out {
            tx.execute(
                "UPDATE intents SET reconcile_until=$1 WHERE ns='enforce' AND tenant=$2 AND intent=$3",
                &[&(now_ms.saturating_add(lease_ms) as i64), &r.record.tenant.as_str(), &r.record.intent.as_str()],
            )?;
        }
        tx.commit()?;
        Ok(out)
    }

    pub fn fenced_writes(&self, limit: usize) -> R<Vec<J>> {
        let rows = self.c()?.query(
            "SELECT ns, tenant, intent, writer, expected_fence, current_fence, lease_until, at_ms, to_state, reason FROM fenced_writes ORDER BY id DESC LIMIT $1",
            &[&(limit as i64)],
        )?;
        Ok(rows
            .iter()
            .map(|r| {
                serde_json::json!({"ns": r.get::<_, String>(0), "tenant": r.get::<_, String>(1), "intent": r.get::<_, String>(2),
                "writer": r.get::<_, String>(3), "expected_fence": r.get::<_, i64>(4), "current_fence": r.get::<_, i64>(5),
                "lease_until_ms": r.get::<_, i64>(6).to_string(), "at_ms": r.get::<_, i64>(7).to_string(),
                "to_state": r.get::<_, String>(8), "reason": r.get::<_, String>(9)})
            })
            .collect())
    }

    pub fn record_provider_event(
        &self,
        id: &str,
        kind: &str,
        now_ms: u64,
        effect: Option<&str>,
        outcome: &str,
    ) -> R<bool> {
        let n = self.c()?.execute(
            "INSERT INTO provider_events(id, kind, received_ms, effect, outcome) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
            &[&id, &kind, &(now_ms as i64), &effect, &outcome],
        )?;
        Ok(n == 1)
    }

    pub fn use_notify_nonce(&self, approver: &str, nonce: &str, at_ms: u64, now_ms: u64, keep_ms: u64) -> R<bool> {
        let mut c = self.c()?;
        c.execute("DELETE FROM notify_nonces WHERE at_ms < $1", &[&(now_ms.saturating_sub(keep_ms) as i64)])?;
        let n = c.execute(
            "INSERT INTO notify_nonces(approver, nonce, at_ms) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
            &[&approver, &nonce, &(at_ms as i64)],
        )?;
        Ok(n == 1)
    }

    pub fn set_provider_event_outcome(&self, id: &str, outcome: &str) -> R<()> {
        self.c()?.execute("UPDATE provider_events SET outcome=$1 WHERE id=$2", &[&outcome, &id])?;
        Ok(())
    }

    pub fn provider_events(&self, limit: usize) -> R<Vec<J>> {
        let rows = self.c()?.query(
            "SELECT id, kind, received_ms, effect, outcome FROM provider_events ORDER BY received_ms DESC, seq DESC LIMIT $1",
            &[&(limit as i64)],
        )?;
        Ok(rows
            .iter()
            .map(|r| {
                serde_json::json!({"id": r.get::<_, String>(0), "kind": r.get::<_, String>(1),
                "received_ms": r.get::<_, i64>(2).to_string(), "effect": r.get::<_, Option<String>>(3), "outcome": r.get::<_, String>(4)})
            })
            .collect())
    }

    pub fn intents(&self, ns: &str, limit: usize) -> R<Vec<IntentRecord>> {
        let rows = self.c()?.query(
            &format!("SELECT {INTENT_COLS} FROM intents WHERE ns=$1 ORDER BY updated_ms DESC LIMIT $2"),
            &[&ns, &(limit as i64)],
        )?;
        Ok(rows.iter().filter_map(row_intent).map(|r| r.record).collect())
    }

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
        let froms: Vec<&str> = from.iter().map(|s| s.as_str()).collect();
        let mut c = self.c()?;
        let mut tx = c.transaction()?;
        // The attempt's owner writes with its own fence and ends the lease; anyone else writes with the fence they read
        // and only once the lease has run out. The state condition stays as it was.
        let n = tx.execute(
            "UPDATE intents SET state=$1, provider_effect=COALESCE($2, provider_effect), detail=$3, status=COALESCE($4, status), response=COALESCE($5, response), updated_ms=$6, effect=COALESCE($10, effect), confirmed_by=COALESCE($11, confirmed_by), lease_until=CASE WHEN $13 THEN 0 ELSE lease_until END WHERE ns=$7 AND tenant=$8 AND intent=$9 AND state = ANY($12) AND GREATEST(fence, attempts)=$14 AND ($13 OR lease_until<$6)",
            &[&to.as_str(), &facts.provider_effect, &detail, &response.map(|r| r.0 as i64), &response.map(|r| r.1.to_vec()), &(now_ms as i64), &ns, &tenant.as_str(), &intent.as_str(), &facts.effect.map(|e| e.as_str()), &facts.confirmed_by, &froms, &!matches!(by, Writer::Takeover(_)), &(by.fence() as i64)],
        )?;
        if n == 0 {
            // Refused for its fence or its lease (not just its state)? Then it is recorded as a late write.
            let state: Option<String> = tx
                .query_opt(
                    "SELECT state FROM intents WHERE ns=$1 AND tenant=$2 AND intent=$3",
                    &[&ns, &tenant.as_str(), &intent.as_str()],
                )?
                .map(|r| r.get(0));
            if state.is_some_and(|st| from.iter().any(|f| f.as_str() == st)) {
                let g = FenceGuard { ns, tenant, intent, by, now_ms };
                fence_stands(&mut tx, &g, to.as_str())?;
            }
        }
        tx.commit()?;
        Ok(n == 1)
    }

    pub fn shadow_claim_intent(&self, i: &IntentClaim, decision: &Id, now_ms: u64) -> R<bool> {
        let n = self.c()?.execute(
            "INSERT INTO intents(ns,tenant,intent,tool,operation,call,state,attempts,decision,provider_effect,detail,status,response,updated_ms) VALUES($1,$2,$3,$4,$5,$6,'dispatched',1,$7,NULL,'shadow: forwarded',NULL,NULL,$8) ON CONFLICT DO NOTHING",
            &[&i.ns, &i.tenant.as_str(), &i.intent.as_str(), &i.tool.as_str(), &i.operation, &i.call.as_str(), &decision.as_str(), &(now_ms as i64)],
        )?;
        Ok(n == 1)
    }

    // ------------------------------------------------------------ bypass

    pub fn record_bypass(&self, b: &BypassRecord) -> R<()> {
        self.c()?.execute(
            "INSERT INTO bypass(id, decision, kind, detail, at_ms) VALUES($1,$2,$3,$4,$5) ON CONFLICT (id) DO UPDATE SET decision=EXCLUDED.decision, kind=EXCLUDED.kind, detail=EXCLUDED.detail, at_ms=EXCLUDED.at_ms",
            &[&b.id.as_str(), &b.decision.as_ref().map(|d| d.as_str()), &b.kind.as_str(), &b.detail, &(b.at_ms as i64)],
        )?;
        Ok(())
    }

    pub fn bypasses(&self, limit: usize) -> R<Vec<BypassRecord>> {
        let rows = self.c()?.query(
            "SELECT id, decision, kind, detail, at_ms FROM bypass ORDER BY at_ms DESC LIMIT $1",
            &[&(limit as i64)],
        )?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                Some(BypassRecord {
                    id: Id::new(r.get::<_, String>(0)).ok()?,
                    decision: r.get::<_, Option<String>>(1).and_then(|d| Id::new(d).ok()),
                    kind: BypassKind::parse(&r.get::<_, String>(2))?,
                    detail: r.get(3),
                    recorded_in: "ledger".into(),
                    at_ms: r.get::<_, i64>(4) as u64,
                })
            })
            .collect())
    }

    // ------------------------------------------------- approver directory (M4)

    pub fn put_role(&self, r: &ApproverRole, source: &str) -> R<()> {
        self.c()?.execute(
            "INSERT INTO roles(id, spec, source) VALUES($1,$2,$3) ON CONFLICT (id) DO UPDATE SET spec=EXCLUDED.spec, source=EXCLUDED.source",
            &[&r.id.as_str(), &r.encode(), &source],
        )?;
        Ok(())
    }

    pub fn roles(&self) -> R<Vec<ApproverRole>> {
        read_roles(&mut *self.c()?)
    }

    pub fn put_approver(&self, a: &Approver, source: &str) -> R<()> {
        self.c()?.execute(
            "INSERT INTO approvers(id, spec, source) VALUES($1,$2,$3) ON CONFLICT (id) DO UPDATE SET spec=EXCLUDED.spec, source=EXCLUDED.source",
            &[&a.id.as_str(), &a.encode(), &source],
        )?;
        Ok(())
    }

    pub fn approver(&self, id: &str) -> R<Option<Approver>> {
        read_approver(&mut *self.c()?, id)
    }

    pub fn approvers(&self) -> R<Vec<Approver>> {
        let rows = self.c()?.query("SELECT spec FROM approvers ORDER BY id", &[])?;
        Ok(rows.iter().filter_map(|r| Approver::decode(&r.get::<_, Vec<u8>>(0)).ok()).collect())
    }

    pub fn disable_approver(&self, id: &str, now_ms: u64) -> R<Option<Approver>> {
        let Some(mut a) = self.approver(id)? else { return Ok(None) };
        if a.disabled_ms.is_none() {
            a.disabled_ms = Some(now_ms);
            let mut c = self.c()?;
            let mut tx = c.transaction()?;
            tx.execute("UPDATE approvers SET spec=$1 WHERE id=$2", &[&a.encode(), &id])?;
            tx.execute(
                "UPDATE credentials SET revoked_ms=$1 WHERE kind='approver' AND subject=$2 AND revoked_ms IS NULL",
                &[&(now_ms as i64), &id],
            )?;
            tx.commit()?;
        }
        Ok(Some(a))
    }

    pub fn add_credential(&self, c: &GuardCredential, token_sha256: &str) -> R<()> {
        self.c()?.execute(
            "INSERT INTO credentials(id, kind, subject, token_sha256, issued_ms, expires_ms, revoked_ms, issued_by, note) VALUES($1,$2,$3,$4,$5,$6,NULL,$7,$8)",
            &[&c.id.as_str(), &c.kind.as_str(), &c.subject.as_str(), &token_sha256, &(c.issued_ms as i64), &c.expires_ms.map(|e| e as i64), &c.issued_by.as_str(), &c.note],
        )?;
        Ok(())
    }

    pub fn credential_by_hash(&self, h: &str) -> R<Option<GuardCredential>> {
        let r = self.c()?.query_opt(&format!("SELECT {CRED_COLS} FROM credentials WHERE token_sha256=$1"), &[&h])?;
        Ok(r.and_then(|r| row_cred(&r)))
    }

    pub fn credentials(&self) -> R<Vec<GuardCredential>> {
        let rows = self.c()?.query(&format!("SELECT {CRED_COLS} FROM credentials ORDER BY issued_ms DESC, id"), &[])?;
        Ok(rows.iter().filter_map(row_cred).collect())
    }

    pub fn revoke_credential(&self, id: &str, now_ms: u64) -> R<bool> {
        let n = self.c()?.execute(
            "UPDATE credentials SET revoked_ms=$1 WHERE id=$2 AND revoked_ms IS NULL",
            &[&(now_ms as i64), &id],
        )?;
        Ok(n == 1)
    }

    pub fn retire_static(&self, kind: &str, subject: &str, token_sha256: &str, at_ms: u64) -> R<()> {
        self.c()?.execute(
            "INSERT INTO retired_static(token_sha256, kind, subject, at_ms) VALUES($1,$2,$3,$4) ON CONFLICT (token_sha256) DO UPDATE SET kind=EXCLUDED.kind, subject=EXCLUDED.subject, at_ms=EXCLUDED.at_ms",
            &[&token_sha256, &kind, &subject, &(at_ms as i64)],
        )?;
        Ok(())
    }

    pub fn static_retired_at(&self, token_sha256: &str) -> R<Option<u64>> {
        let r = self.c()?.query_opt("SELECT at_ms FROM retired_static WHERE token_sha256=$1", &[&token_sha256])?;
        Ok(r.map(|r| r.get::<_, i64>(0) as u64))
    }

    pub fn expire_credential(&self, id: &str, at_ms: u64) -> R<bool> {
        let n = self.c()?.execute(
            "UPDATE credentials SET expires_ms=CASE WHEN expires_ms IS NULL OR expires_ms>$1 THEN $1 ELSE expires_ms END WHERE id=$2 AND revoked_ms IS NULL",
            &[&(at_ms as i64), &id],
        )?;
        Ok(n == 1)
    }

    pub fn set_agent_kill(&self, agent: &str, on: bool, reason: &str, by: &str, now_ms: u64) -> R<()> {
        let mut c = self.c()?;
        if on {
            c.execute(
                "INSERT INTO agent_kill(agent, reason, at_ms, by) VALUES($1,$2,$3,$4) ON CONFLICT (agent) DO UPDATE SET reason=EXCLUDED.reason, at_ms=EXCLUDED.at_ms, by=EXCLUDED.by",
                &[&agent, &reason, &(now_ms as i64), &by],
            )?;
        } else {
            c.execute("DELETE FROM agent_kill WHERE agent=$1", &[&agent])?;
        }
        Ok(())
    }

    pub fn agent_stopped(&self, agent: &str) -> R<Option<String>> {
        Ok(self.c()?.query_opt("SELECT reason FROM agent_kill WHERE agent=$1", &[&agent])?.map(|r| r.get(0)))
    }

    pub fn agent_kills(&self) -> R<Vec<J>> {
        let rows = self.c()?.query("SELECT agent, reason, at_ms, by FROM agent_kill ORDER BY agent", &[])?;
        Ok(rows
            .iter()
            .map(|r| {
                serde_json::json!({"agent": r.get::<_, String>(0), "reason": r.get::<_, String>(1),
                "at_ms": r.get::<_, i64>(2).to_string(), "by": r.get::<_, String>(3)})
            })
            .collect())
    }

    pub fn add_exception(&self, e: &PolicyException) -> R<()> {
        self.c()?.execute(
            "INSERT INTO exceptions(id, tenant, rule, until_ms, revoked_ms, spec) VALUES($1,$2,$3,$4,NULL,$5)",
            &[&e.id.as_str(), &e.tenant.as_str(), &e.rule.as_str(), &(e.until_ms as i64), &e.encode()],
        )?;
        Ok(())
    }

    pub fn exceptions(&self) -> R<Vec<PolicyException>> {
        let rows = self.c()?.query("SELECT spec FROM exceptions ORDER BY until_ms DESC", &[])?;
        Ok(rows.iter().filter_map(|r| PolicyException::decode(&r.get::<_, Vec<u8>>(0)).ok()).collect())
    }

    pub fn live_exceptions(&self, tenant: &str, rule: &str, now_ms: u64) -> R<Vec<PolicyException>> {
        let rows = self.c()?.query(
            "SELECT spec FROM exceptions WHERE tenant=$1 AND rule=$2 AND until_ms>$3 AND revoked_ms IS NULL",
            &[&tenant, &rule, &(now_ms as i64)],
        )?;
        Ok(rows.iter().filter_map(|r| PolicyException::decode(&r.get::<_, Vec<u8>>(0)).ok()).collect())
    }

    pub fn revoke_exception(&self, id: &str, by: &Id, now_ms: u64) -> R<Option<PolicyException>> {
        let mut c = self.c()?;
        let mut tx = c.transaction()?;
        let b: Option<Vec<u8>> =
            tx.query_opt("SELECT spec FROM exceptions WHERE id=$1 FOR UPDATE", &[&id])?.map(|r| r.get(0));
        let Some(mut e) = b.and_then(|b| PolicyException::decode(&b).ok()) else { return Ok(None) };
        if e.revoked_ms.is_none() {
            e.revoked_ms = Some(now_ms);
            e.revoked_by = Some(by.clone());
            tx.execute(
                "UPDATE exceptions SET revoked_ms=$1, spec=$2 WHERE id=$3",
                &[&(now_ms as i64), &e.encode(), &id],
            )?;
        }
        tx.commit()?;
        Ok(Some(e))
    }

    // --------------------------------------------------------- tool pins (M3)

    pub fn set_tool_list_unverified(&self, on: bool) -> R<()> {
        self.c()?.execute(
            "INSERT INTO meta(k,v) VALUES('tool_list_unverified', $1) ON CONFLICT (k) DO UPDATE SET v=EXCLUDED.v",
            &[&if on { "1" } else { "0" }],
        )?;
        Ok(())
    }

    pub fn tool_list_unverified(&self) -> R<bool> {
        let v: Option<String> =
            self.c()?.query_opt("SELECT v FROM meta WHERE k='tool_list_unverified'", &[])?.map(|r| r.get(0));
        Ok(v.as_deref() == Some("1"))
    }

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
        let mut c = self.c()?;
        let mut tx = c.transaction()?;
        tx.execute(
            "INSERT INTO tool_defs(digest, def) VALUES($1, $2) ON CONFLICT DO NOTHING",
            &[&digest.as_str(), &serde_json::to_vec(def).unwrap_or_default()],
        )?;
        // Serialize the replicas that see the same tool at the same time.
        tx.batch_execute("SELECT pg_advisory_xact_lock(7240002)")?;
        let cur = tx
            .query_opt(&format!("SELECT {PIN_COLS} FROM tool_pins WHERE name=$1"), &[&name])?
            .and_then(|r| row_pin(&r));
        let out = match cur {
            None => {
                tx.execute(
                    "INSERT INTO tool_pins(name, tool, source, digest, state, pending, first_seen_ms, changed_ms, reviewed_by, reviewed_ms, summary) VALUES($1,$2,$3,$4,'unreviewed',NULL,$5,NULL,NULL,NULL,'first seen; nobody has reviewed it yet')",
                    &[&name, &tool.as_str(), &source, &digest.as_str(), &(now_ms as i64)],
                )?;
                None
            }
            Some(p) if &p.digest == digest => {
                if p.state == ToolPinState::Changed {
                    let back = if p.reviewed_by.is_some() { "reviewed" } else { "unreviewed" };
                    tx.execute(
                        "UPDATE tool_pins SET state=$1, pending=NULL, summary='changed back to the pinned definition' WHERE name=$2",
                        &[&back, &name],
                    )?;
                }
                None
            }
            Some(p) if p.pending.as_ref() == Some(digest) => None,
            Some(p) => {
                let old: Option<J> = tx
                    .query_opt("SELECT def FROM tool_defs WHERE digest=$1", &[&p.digest.as_str()])?
                    .and_then(|r| serde_json::from_slice(&r.get::<_, Vec<u8>>(0)).ok());
                let summary = if source == "tool_contract" {
                    "changed what Geometer knows about how it works".to_string()
                } else {
                    crate::pins::summarize_change(old.as_ref(), def)
                };
                tx.execute(
                    "UPDATE tool_pins SET state='changed', pending=$1, changed_ms=$2, summary=$3 WHERE name=$4",
                    &[&digest.as_str(), &(now_ms as i64), &summary, &name],
                )?;
                tx.query_opt(&format!("SELECT {PIN_COLS} FROM tool_pins WHERE name=$1"), &[&name])?
                    .and_then(|r| row_pin(&r))
            }
        };
        tx.commit()?;
        Ok(out)
    }

    pub fn tool_pin(&self, name: &str) -> R<Option<ToolPin>> {
        Ok(self
            .c()?
            .query_opt(&format!("SELECT {PIN_COLS} FROM tool_pins WHERE name=$1"), &[&name])?
            .and_then(|r| row_pin(&r)))
    }

    pub fn tool_pins(&self) -> R<Vec<ToolPin>> {
        let rows = self.c()?.query(&format!("SELECT {PIN_COLS} FROM tool_pins ORDER BY name"), &[])?;
        Ok(rows.iter().filter_map(row_pin).collect())
    }

    pub fn tool_def(&self, d: &Digest) -> R<Option<J>> {
        let r = self.c()?.query_opt("SELECT def FROM tool_defs WHERE digest=$1", &[&d.as_str()])?;
        Ok(r.and_then(|r| serde_json::from_slice(&r.get::<_, Vec<u8>>(0)).ok()))
    }

    pub fn review_pin(&self, name: &str, accept: bool, by: &Id, now_ms: u64) -> R<Result<ToolPin, String>> {
        let Some(p) = self.tool_pin(name)? else { return Ok(Err(format!("no tool {name} is pinned"))) };
        let mut c = self.c()?;
        if accept {
            let digest = p.pending.clone().unwrap_or(p.digest.clone());
            c.execute(
                "UPDATE tool_pins SET digest=$1, pending=NULL, state='reviewed', reviewed_by=$2, reviewed_ms=$3, summary=$4 WHERE name=$5",
                &[&digest.as_str(), &by.as_str(), &(now_ms as i64), &format!("accepted by {by}"), &name],
            )?;
        } else {
            c.execute(
                "UPDATE tool_pins SET state='rejected', reviewed_by=$1, reviewed_ms=$2, summary=$3 WHERE name=$4",
                &[&by.as_str(), &(now_ms as i64), &format!("refused by {by}; calls stay refused"), &name],
            )?;
        }
        drop(c);
        Ok(self.tool_pin(name)?.ok_or_else(|| format!("no tool {name} is pinned")))
    }

    pub fn counts(&self) -> R<BTreeMap<String, u64>> {
        let mut c = self.c()?;
        let mut out = BTreeMap::new();
        for (name, sql) in [
            ("decisions", "SELECT count(*) FROM decisions"),
            ("pending_approvals", "SELECT count(*) FROM approvals WHERE state='pending'"),
            ("bypasses", "SELECT count(*) FROM bypass"),
            (
                "unknown_intents",
                "SELECT count(*) FROM intents WHERE ns='enforce' AND state IN ('dispatched','outcome_unknown')",
            ),
            ("acknowledged_intents", "SELECT count(*) FROM intents WHERE ns='enforce' AND state='acknowledged'"),
            ("changed_tools", "SELECT count(*) FROM tool_pins WHERE state='changed'"),
            ("stopped_agents", "SELECT count(*) FROM agent_kill"),
            (
                "escalated_approvals",
                "SELECT count(*) FROM approvals WHERE state='pending' AND escalated_ms IS NOT NULL",
            ),
        ] {
            out.insert(name.to_string(), c.query_one(sql, &[])?.get::<_, i64>(0) as u64);
        }
        Ok(out)
    }

    // ---------------------------------------------------------------- ADR-0072 durable primitives

    /// Durably register a root or strictly attenuated child [`AuthorityLease`] inside a Postgres
    /// transaction. Locks any parent lease row `FOR UPDATE` so concurrent delegations verify
    /// against the exact committed parent headroom, and refuses duplicate ids.
    pub fn register_authority_lease(&self, lease: &AuthorityLease, now_ms: u64) -> R<Result<(), String>> {
        self.reachable()?;
        if let Err(why) = geo_rules::primitives::validate_lease(lease) {
            return Ok(Err(why));
        }
        retry_store_once(|| {
            let mut c = self.pool.get()?;
            let mut tx = c.transaction()?;
            if tx.query_opt("SELECT 1 FROM authority_leases WHERE id=$1", &[&lease.id.as_str()])?.is_some() {
                return Ok(Err(format!("authority lease {} is already registered", lease.id)));
            }
            if let Some(parent_id) = &lease.parent_lease {
                let row = tx.query_opt(
                    "SELECT blob FROM authority_leases WHERE id=$1 FOR UPDATE",
                    &[&parent_id.as_str()],
                )?;
                let Some(row) = row else {
                    return Ok(Err(format!("parent lease {parent_id} is not registered")));
                };
                let blob: Vec<u8> = row.get(0);
                let parent = AuthorityLease::decode(&blob)
                    .map_err(|e| StoreError::Corrupt(format!("corrupt parent lease {parent_id}: {e}")))?;
                if let Err(why) = geo_rules::primitives::check_attenuation(&parent, lease, now_ms) {
                    return Ok(Err(why));
                }
            }
            let parent_str = lease.parent_lease.as_ref().map(|p| p.as_str());
            let issued = lease.issued_ms as i64;
            let expires = lease.expires_ms as i64;
            let revoked = lease.revoked_ms.map(|v| v as i64);
            let blob = lease.encode();
            let n = tx.execute(
                "INSERT INTO authority_leases(id,parent_lease,tenant,subject,issued_ms,expires_ms,revoked_ms,blob) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(id) DO NOTHING",
                &[&lease.id.as_str(), &parent_str, &lease.tenant.as_str(), &lease.subject.as_str(), &issued, &expires, &revoked, &blob],
            )?;
            if n != 1 {
                return Ok(Err(format!("authority lease {} is already registered", lease.id)));
            }
            tx.commit()?;
            Ok(Ok(()))
        })
    }

    pub fn authority_lease(&self, id: &str) -> R<Option<AuthorityLease>> {
        self.reachable()?;
        retry_store_once(|| {
            let row = self.c()?.query_opt("SELECT blob FROM authority_leases WHERE id=$1", &[&id])?;
            match row {
                None => Ok(None),
                Some(r) => {
                    let blob: Vec<u8> = r.get(0);
                    AuthorityLease::decode(&blob)
                        .map(Some)
                        .map_err(|e| StoreError::Corrupt(format!("corrupt authority lease {id}: {e}")))
                }
            }
        })
    }

    pub fn authority_leases(&self) -> R<Vec<AuthorityLease>> {
        self.reachable()?;
        retry_store_once(|| {
            let rows = self.c()?.query("SELECT id, blob FROM authority_leases ORDER BY id", &[])?;
            let mut out = Vec::with_capacity(rows.len());
            for r in rows {
                let id: String = r.get(0);
                let blob: Vec<u8> = r.get(1);
                out.push(
                    AuthorityLease::decode(&blob)
                        .map_err(|e| StoreError::Corrupt(format!("corrupt authority lease {id}: {e}")))?,
                );
            }
            Ok(out)
        })
    }

    pub fn revoke_authority_lease(&self, id: &str, now_ms: u64) -> R<Result<AuthorityLease, String>> {
        self.reachable()?;
        retry_store_once(|| {
            let mut c = self.pool.get()?;
            let mut tx = c.transaction()?;
            let row = tx.query_opt("SELECT blob FROM authority_leases WHERE id=$1 FOR UPDATE", &[&id])?;
            let Some(row) = row else {
                return Ok(Err(format!("no such lease {id}")));
            };
            let blob: Vec<u8> = row.get(0);
            let mut lease = AuthorityLease::decode(&blob)
                .map_err(|e| StoreError::Corrupt(format!("corrupt authority lease {id}: {e}")))?;
            if lease.revoked_ms.is_none() {
                lease.revoked_ms = Some(now_ms);
                let rev_i64 = now_ms as i64;
                let next_blob = lease.encode();
                tx.execute(
                    "UPDATE authority_leases SET revoked_ms=$2, blob=$3 WHERE id=$1",
                    &[&id, &rev_i64, &next_blob],
                )?;
            }
            tx.commit()?;
            Ok(Ok(lease))
        })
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
        retry_store_once(|| {
            let mut c = self.pool.get()?;
            let mut tx = c.transaction()?;
            let row = tx.query_opt(
                "SELECT blob FROM authority_leases WHERE id=$1 FOR UPDATE",
                &[&charge.lease_id.as_str()],
            )?;
            let lease = match row {
                None => None,
                Some(r) => {
                    let blob: Vec<u8> = r.get(0);
                    Some(AuthorityLease::decode(&blob).map_err(|e| {
                        StoreError::Corrupt(format!("corrupt authority lease {}: {e}", charge.lease_id))
                    })?)
                }
            };
            let check = super::evaluate_lease_charge(lease.as_ref(), charge, now_ms);
            if matches!(check.verdict, geo_rules::primitives::PrimitiveVerdict::Allow(_))
                && let Some(next) = &check.updated_lease
            {
                let rev_i64 = next.revoked_ms.map(|v| v as i64);
                let next_blob = next.encode();
                tx.execute(
                    "UPDATE authority_leases SET revoked_ms=$2, blob=$3 WHERE id=$1",
                    &[&charge.lease_id.as_str(), &rev_i64, &next_blob],
                )?;
            }
            tx.commit()?;
            Ok(check)
        })
    }

    pub fn set_category_revocation(&self, rev: &CategoryRevocation) -> R<()> {
        self.reachable()?;
        retry_store_once(|| {
            let at = rev.at_ms as i64;
            let blob = rev.encode();
            self.c()?.execute(
                "INSERT INTO category_revocations(category,revoked,at_ms,blob) VALUES($1,$2,$3,$4)
                 ON CONFLICT(category) DO UPDATE SET revoked=EXCLUDED.revoked, at_ms=EXCLUDED.at_ms, blob=EXCLUDED.blob",
                &[&rev.category, &rev.revoked, &at, &blob],
            )?;
            Ok(())
        })
    }

    pub fn category_revocations(&self) -> R<Vec<CategoryRevocation>> {
        self.reachable()?;
        retry_store_once(|| {
            let rows = self.c()?.query("SELECT category, blob FROM category_revocations ORDER BY category", &[])?;
            let mut out = Vec::with_capacity(rows.len());
            for r in rows {
                let cat: String = r.get(0);
                let blob: Vec<u8> = r.get(1);
                out.push(
                    CategoryRevocation::decode(&blob)
                        .map_err(|e| StoreError::Corrupt(format!("corrupt category revocation {cat}: {e}")))?,
                );
            }
            Ok(out)
        })
    }

    pub fn record_hardware_approval(
        &self,
        approval_id: &str,
        assertion: &HardwareApprovalAssertion,
        verified_ms: u64,
    ) -> R<()> {
        self.reachable()?;
        retry_store_once(|| {
            let at = verified_ms as i64;
            let blob = assertion.encode();
            self.c()?.execute(
                "INSERT INTO hardware_approvals(approval_id,key_id,verified_ms,assertion) VALUES($1,$2,$3,$4)
                 ON CONFLICT(approval_id) DO UPDATE SET key_id=EXCLUDED.key_id, verified_ms=EXCLUDED.verified_ms, assertion=EXCLUDED.assertion",
                &[&approval_id, &assertion.key_id.as_str(), &at, &blob],
            )?;
            Ok(())
        })
    }

    pub fn has_hardware_approval(&self, approval_id: &str) -> R<bool> {
        self.reachable()?;
        retry_store_once(|| {
            Ok(self
                .c()?
                .query_opt("SELECT 1 FROM hardware_approvals WHERE approval_id=$1", &[&approval_id])?
                .is_some())
        })
    }
}

// ------------------------------------------------------------------ helpers

/// `a` is an older Guard version than `b`: the numeric core first, then a prerelease number (`0.1.0-alpha.1`); a
/// release is newer than any prerelease of the same core.
pub fn version_lt(a: &str, b: &str) -> bool {
    fn key(v: &str) -> ([u64; 3], bool, u64) {
        let (core, pre) = v.split_once('-').map_or((v, None), |(c, p)| (c, Some(p)));
        let mut n = [0u64; 3];
        for (i, p) in core.split('.').take(3).enumerate() {
            n[i] = p.parse().unwrap_or(0);
        }
        let pre_n = pre.and_then(|p| p.rsplit('.').next()).and_then(|x| x.parse().ok()).unwrap_or(0);
        (n, pre.is_none(), pre_n)
    }
    key(a) < key(b)
}

/// The values of one decision row, owned for the length of the statement.
struct DecisionBind<'a> {
    id: &'a str,
    at: i64,
    tenant: &'a str,
    principal: &'a str,
    tool: &'a str,
    operation: &'a str,
    call: &'a str,
    mode: &'static str,
    outcome: &'static str,
    enforced: bool,
    dispatched: bool,
    prevented: bool,
    settled: bool,
    status: Option<i64>,
    blob: Vec<u8>,
}

impl<'a> DecisionBind<'a> {
    fn new(d: &'a GuardDecision, settled: bool, status: Option<u16>) -> Self {
        DecisionBind {
            id: d.id.as_str(),
            at: d.at_ms as i64,
            tenant: d.principal.tenant.as_ref().map_or("", |t| t.as_str()),
            principal: d.principal.workload.as_str(),
            tool: d.tool.as_str(),
            operation: &d.operation,
            call: d.call.as_str(),
            mode: match d.mode {
                GuardMode::Shadow => "shadow",
                GuardMode::Enforce => "enforce",
            },
            outcome: d.outcome.as_str(),
            enforced: d.enforced,
            dispatched: d.dispatched,
            prevented: d.prevented,
            settled,
            status: status.map(|s| s as i64),
            blob: d.encode(),
        }
    }

    fn params(&self) -> [P<'_>; 15] {
        [
            &self.id,
            &self.at,
            &self.tenant,
            &self.principal,
            &self.tool,
            &self.operation,
            &self.call,
            &self.mode,
            &self.outcome,
            &self.enforced,
            &self.dispatched,
            &self.prevented,
            &self.settled,
            &self.status,
            &self.blob,
        ]
    }
}

const DECISION_INSERT: &str = "INSERT INTO decisions(id,at_ms,tenant,principal,tool,operation,call,mode,outcome,enforced,dispatched,prevented,settled,provider_status,blob) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)";

fn save_decision(c: &mut impl GenericClient, d: &GuardDecision, settled: bool, status: Option<u16>) -> R<()> {
    let b = DecisionBind::new(d, settled, status);
    c.execute(
        &format!("{DECISION_INSERT} ON CONFLICT (id) DO UPDATE SET at_ms=EXCLUDED.at_ms, tenant=EXCLUDED.tenant, principal=EXCLUDED.principal, tool=EXCLUDED.tool, operation=EXCLUDED.operation, call=EXCLUDED.call, mode=EXCLUDED.mode, outcome=EXCLUDED.outcome, enforced=EXCLUDED.enforced, dispatched=EXCLUDED.dispatched, prevented=EXCLUDED.prevented, settled=EXCLUDED.settled, provider_status=EXCLUDED.provider_status, blob=EXCLUDED.blob, seq=nextval('decisions_seq')"),
        &b.params(),
    )?;
    Ok(())
}

/// Evidence entries into the outbox, inside whatever transaction the caller holds. A row with a dedupe key that is
/// already there (another replica, or this one before a restart, wrote it) is skipped.
fn insert_outbox(c: &mut impl GenericClient, tenant: &str, rows: &[OutboxRow], now_ms: u64) -> R<()> {
    for r in rows {
        c.execute(
            "INSERT INTO evidence_outbox(tenant, dedupe, entry, created_ms) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
            &[&tenant, &r.dedupe, &r.entry, &(now_ms as i64)],
        )?;
    }
    Ok(())
}

/// The admission's own insert: keyed by the decision id, a repeat does nothing.
fn insert_decision_once(c: &mut impl GenericClient, d: &GuardDecision) -> R<()> {
    let b = DecisionBind::new(d, false, None);
    c.execute(&format!("{DECISION_INSERT} ON CONFLICT (id) DO NOTHING"), &b.params())?;
    Ok(())
}

fn read_roles(c: &mut impl GenericClient) -> R<Vec<ApproverRole>> {
    let rows = c.query("SELECT spec FROM roles ORDER BY id", &[])?;
    Ok(rows.iter().filter_map(|r| ApproverRole::decode(&r.get::<_, Vec<u8>>(0)).ok()).collect())
}

fn read_approver(c: &mut impl GenericClient, id: &str) -> R<Option<Approver>> {
    let r = c.query_opt("SELECT spec FROM approvers WHERE id=$1", &[&id])?;
    Ok(r.and_then(|r| Approver::decode(&r.get::<_, Vec<u8>>(0)).ok()))
}

/// Inside an admission: may the approver who approved this request still approve it?
fn recheck_authority(tx: &mut impl GenericClient, approval: &str) -> Result<(), String> {
    let db = |e: postgres::Error| e.to_string();
    let row = tx
        .query_opt(&format!("SELECT {APPROVAL_COLS} FROM approvals WHERE id=$1"), &[&approval])
        .map_err(db)?
        .and_then(|r| row_approval(&r))
        .ok_or("the approval disappeared")?;
    let roles = read_roles(tx).map_err(|e| e.to_string())?;
    let mut people = BTreeMap::new();
    for by in super::approving(&row) {
        let ap = read_approver(tx, by.as_str()).map_err(|e| e.to_string())?;
        people.insert(by.to_string(), ap);
    }
    super::recheck(&row, &people, &roles)
}

/// Does the writer's fence still stand for this intent? The row is locked while it is checked. When it does not (a
/// newer attempt took the intent, or a non-owner writes while the lease is live) the refused write is recorded and
/// `false` is returned.
fn fence_stands(tx: &mut impl GenericClient, g: &FenceGuard<'_>, to: &str) -> R<bool> {
    let row = tx.query_opt(
        "SELECT GREATEST(fence, attempts), lease_until FROM intents WHERE ns=$1 AND tenant=$2 AND intent=$3 FOR SHARE",
        &[&g.ns, &g.tenant.as_str(), &g.intent.as_str()],
    )?;
    let Some(row) = row else { return Ok(true) };
    let (fence, lease): (i64, i64) = (row.get(0), row.get(1));
    let wrong_fence = fence as u64 != g.by.fence();
    let live_lease = matches!(g.by, Writer::Takeover(_)) && lease as u64 >= g.now_ms;
    if !(wrong_fence || live_lease) {
        return Ok(true);
    }
    tx.execute(
        "INSERT INTO fenced_writes(ns,tenant,intent,writer,expected_fence,current_fence,lease_until,at_ms,to_state,reason) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
        &[
            &g.ns,
            &g.tenant.as_str(),
            &g.intent.as_str(),
            &g.by.name(),
            &(g.by.fence() as i64),
            &fence,
            &lease,
            &(g.now_ms as i64),
            &to,
            &if wrong_fence { "a newer attempt holds this intent" } else { "the attempt's lease is still live" },
        ],
    )?;
    Ok(false)
}

/// Inside an admission transaction (ADR-0072): lock the targeted AuthorityLease row `FOR UPDATE`,
/// verify scope/expiry/freshness/vector budgets using Layer-0 `evaluate_lease_charge`, and commit
/// the updated `used` counters in the same transaction as fence/approvals/limits/intents.
fn charge_lease_in_tx(
    tx: &mut impl GenericClient,
    charge: &AuthorityLeaseCharge,
    now_ms: u64,
) -> Result<(), AdmitError> {
    let row = tx.query_opt(
        "SELECT blob FROM authority_leases WHERE id=$1 FOR UPDATE",
        &[&charge.lease_id.as_str()],
    )?;
    let lease = match row {
        None => None,
        Some(r) => {
            let blob: Vec<u8> = r.get(0);
            Some(AuthorityLease::decode(&blob).map_err(|e| {
                AdmitError::Store(StoreError::Corrupt(format!("corrupt authority lease {}: {e}", charge.lease_id)))
            })?)
        }
    };
    let check = super::evaluate_lease_charge(lease.as_ref(), charge, now_ms);
    match check.verdict {
        geo_rules::primitives::PrimitiveVerdict::Allow(_) => {
            if let Some(next) = &check.updated_lease {
                let rev_i64 = next.revoked_ms.map(|v| v as i64);
                let next_blob = next.encode();
                tx.execute(
                    "UPDATE authority_leases SET revoked_ms=$2, blob=$3 WHERE id=$1",
                    &[&charge.lease_id.as_str(), &rev_i64, &next_blob],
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

fn claim_intent(tx: &mut impl GenericClient, i: &IntentClaim, a: &Admission<'_>) -> Result<u64, AdmitError> {
    let now = a.now_ms as i64;
    // The attempt's lease: it holds until the provider's reply time (and a margin) has passed, on the store's clock.
    let lease = a.now_ms.saturating_add(i.lease_ms) as i64;
    match &i.expect {
        IntentExpect::Absent => {
            let n = tx.execute(
                "INSERT INTO intents(ns,tenant,intent,tool,operation,call,state,attempts,decision,provider_effect,detail,status,response,updated_ms,first_dispatch_ms,idem_key,key_epoch,fence,lease_until) VALUES($1,$2,$3,$4,$5,$6,'dispatched',1,$7,NULL,'dispatch published',NULL,NULL,$8,$8,$9,$10,1,$11) ON CONFLICT DO NOTHING",
                &[&i.ns, &i.tenant.as_str(), &i.intent.as_str(), &i.tool.as_str(), &i.operation, &i.call.as_str(), &a.decision.id.as_str(), &now, &i.key, &(i.epoch as i64), &lease],
            )?;
            if n != 1 {
                return Err(AdmitError::IntentConflict("another attempt of this intent was admitted first".into()));
            }
            Ok(1)
        }
        IntentExpect::At(state, attempts) => {
            let row = tx.query_opt(
                "UPDATE intents SET state='dispatched', attempts=attempts+1, fence=GREATEST(fence, attempts)+1, lease_until=$12, call=$1, decision=$2, detail='dispatch published', updated_ms=$3, idem_key=$9, key_epoch=$10, first_dispatch_ms=CASE WHEN $11 THEN $3 ELSE COALESCE(first_dispatch_ms, $3) END, provider_effect=CASE WHEN $11 THEN NULL ELSE provider_effect END, effect=CASE WHEN $11 THEN NULL ELSE effect END, confirmed_by=NULL WHERE ns=$4 AND tenant=$5 AND intent=$6 AND state=$7 AND attempts=$8 RETURNING fence",
                &[&i.call.as_str(), &a.decision.id.as_str(), &now, &i.ns, &i.tenant.as_str(), &i.intent.as_str(), &state.as_str(), &(*attempts as i64), &i.key, &(i.epoch as i64), &i.fresh_window, &lease],
            )?;
            let Some(row) = row else {
                return Err(AdmitError::IntentConflict(
                    "the intent changed while this attempt was being admitted".into(),
                ));
            };
            Ok(row.get::<_, i64>(0) as u64)
        }
    }
}

const CRED_COLS: &str = "id,kind,subject,issued_ms,expires_ms,revoked_ms,issued_by,note";

fn row_cred(r: &postgres::Row) -> Option<GuardCredential> {
    Some(GuardCredential {
        id: Id::new(r.get::<_, String>(0)).ok()?,
        kind: CredentialKind::parse(&r.get::<_, String>(1))?,
        subject: Id::new(r.get::<_, String>(2)).ok()?,
        issued_ms: r.get::<_, i64>(3) as u64,
        expires_ms: r.get::<_, Option<i64>>(4).map(|e| e as u64),
        revoked_ms: r.get::<_, Option<i64>>(5).map(|e| e as u64),
        issued_by: Id::new(r.get::<_, String>(6)).ok()?,
        note: r.get(7),
    })
}

const PIN_COLS: &str = "tool,name,source,digest,state,pending,first_seen_ms,changed_ms,reviewed_by,reviewed_ms,summary";

fn row_pin(r: &postgres::Row) -> Option<ToolPin> {
    Some(ToolPin {
        tool: Id::new(r.get::<_, String>(0)).ok()?,
        name: r.get(1),
        source: r.get(2),
        digest: Digest::parse(&r.get::<_, String>(3))?,
        state: ToolPinState::parse(&r.get::<_, String>(4))?,
        pending: r.get::<_, Option<String>>(5).and_then(|p| Digest::parse(&p)),
        first_seen_ms: r.get::<_, i64>(6) as u64,
        changed_ms: r.get::<_, Option<i64>>(7).map(|c| c as u64),
        reviewed_by: r.get::<_, Option<String>>(8).and_then(|b| Id::new(b).ok()),
        reviewed_ms: r.get::<_, Option<i64>>(9).map(|a| a as u64),
        summary: r.get(10),
    })
}

const INTENT_COLS: &str = "intent,tenant,tool,operation,call,state,attempts,decision,provider_effect,detail,status,response,updated_ms,effect,confirmed_by,first_dispatch_ms,idem_key,key_epoch,GREATEST(fence, attempts),lease_until";

fn row_intent(r: &postgres::Row) -> Option<IntentRow> {
    let status: Option<i64> = r.get(10);
    let resp: Option<Vec<u8>> = r.get(11);
    Some(IntentRow {
        record: IntentRecord {
            intent: Id::new(r.get::<_, String>(0)).ok()?,
            tenant: Id::new(r.get::<_, String>(1)).ok()?,
            tool: Id::new(r.get::<_, String>(2)).ok()?,
            operation: r.get(3),
            call: Digest::parse(&r.get::<_, String>(4))?,
            state: IntentState::parse(&r.get::<_, String>(5))?,
            attempts: r.get::<_, i64>(6) as u32,
            decision: Id::new(r.get::<_, String>(7)).ok()?,
            provider_effect: r.get(8),
            detail: r.get(9),
            effect: r.get::<_, Option<String>>(13).and_then(|e| EffectStatus::parse(&e)),
            confirmed_by: r.get(14),
            first_dispatch_ms: r.get::<_, Option<i64>>(15).map(|f| f as u64),
            idempotency_key: r.get(16),
            key_epoch: r.get::<_, Option<i64>>(17).map(|e| e as u32),
        },
        response: status.zip(resp).map(|(s, b)| (s as u16, b)),
        updated_ms: r.get::<_, i64>(12) as u64,
        fence: r.get::<_, i64>(18) as u64,
        lease_until_ms: r.get::<_, i64>(19) as u64,
    })
}

const APPROVAL_COLS: &str = "id,tenant,principal,tool,operation,call,policy,state,requested_at_ms,expires_at_ms,approver,decided_at_ms,consumed_by,summary,rule,rule_digest,args,amount,policy_version,role,escalated_ms,requested_by,needed,votes";

fn row_approval(r: &postgres::Row) -> Option<ApprovalRequest> {
    let g = |i: usize| r.get::<_, String>(i);
    Some(ApprovalRequest {
        id: Id::new(g(0)).ok()?,
        tenant: Id::new(g(1)).ok()?,
        principal: Id::new(g(2)).ok()?,
        tool: Id::new(g(3)).ok()?,
        operation: g(4),
        call: Digest::parse(&g(5))?,
        policy: Digest::parse(&g(6))?,
        state: approval_state(&g(7)),
        requested_at_ms: r.get::<_, i64>(8) as u64,
        expires_at_ms: r.get::<_, i64>(9) as u64,
        approver: r.get::<_, Option<String>>(10).and_then(|a| Id::new(a).ok()),
        decided_at_ms: r.get::<_, Option<i64>>(11).map(|d| d as u64),
        consumed_by: r.get(12),
        summary: g(13),
        rule: r.get::<_, Option<String>>(14).and_then(|r| Id::new(r).ok()),
        rule_digest: r.get::<_, Option<String>>(15).and_then(|d| Digest::parse(&d)),
        arguments: r.get::<_, Option<Vec<u8>>>(16).and_then(|b| match Value::decode(&b) {
            Ok(Value::Map(m)) => Some(m),
            _ => None,
        }),
        amount: r.get::<_, Option<String>>(17).and_then(|a| Value::decode(a.as_bytes()).ok()),
        policy_version: r.get::<_, Option<i64>>(18).map(|v| v as u64),
        role: r.get::<_, Option<String>>(19).and_then(|r| Id::new(r).ok()),
        escalated_ms: r.get::<_, Option<i64>>(20).map(|e| e as u64),
        requested_by: super::ids_from(r.get(21)),
        approvals_needed: r.get::<_, Option<i64>>(22).map(|n| n as u32),
        votes: super::votes_from(r.get(23)),
    })
}

// ------------------------------------------------------------------ the trait

impl GuardStore for PgStore {
    fn sqlite(&self) -> Option<&SqliteStore> {
        None
    }

    fn outbox_enabled(&self) -> bool {
        true
    }

    fn outbox_append(&self, tenant: &str, rows: &[OutboxRow], now_ms: u64) -> R<()> {
        PgStore::outbox_append(self, tenant, rows, now_ms)
    }

    fn save_decision_with(
        &self,
        d: &GuardDecision,
        settled: bool,
        status: Option<u16>,
        tenant: &str,
        rows: &[OutboxRow],
        now_ms: u64,
    ) -> R<()> {
        PgStore::save_decision_with(self, d, settled, status, tenant, rows, now_ms)
    }

    fn simulate_unavailable(&self, on: bool) {
        PgStore::simulate_unavailable(self, on)
    }

    fn free_bytes(&self) -> Option<u64> {
        None
    }

    fn schema_version(&self) -> R<i64> {
        Ok(self.c()?.query_one("SELECT COALESCE(max(version), 0) FROM schema_migrations", &[])?.get(0))
    }

    fn clock_high_water(&self) -> R<u64> {
        // Each replica keeps its own backward-clock check; the shared mark is not used with Postgres.
        Ok(0)
    }

    fn retire_static(&self, kind: &str, subject: &str, token_sha256: &str, at_ms: u64) -> R<()> {
        PgStore::retire_static(self, kind, subject, token_sha256, at_ms)
    }

    fn static_retired_at(&self, token_sha256: &str) -> R<Option<u64>> {
        PgStore::static_retired_at(self, token_sha256)
    }

    fn expire_credential(&self, id: &str, at_ms: u64) -> R<bool> {
        PgStore::expire_credential(self, id, at_ms)
    }

    fn generation(&self) -> R<u64> {
        PgStore::generation(self)
    }

    fn active(&self) -> R<Option<Active>> {
        PgStore::active(self)
    }

    fn history(&self) -> R<Vec<(Digest, u64, String)>> {
        PgStore::history(self)
    }

    fn activate(&self, bundle: &PolicyBundle, action: &str, now_ms: u64) -> R<(u64, Digest)> {
        PgStore::activate(self, bundle, action, now_ms)
    }

    fn bundle_bytes(&self, d: &Digest) -> R<Option<Vec<u8>>> {
        PgStore::bundle_bytes(self, d)
    }

    fn kill(&self) -> R<(bool, String)> {
        PgStore::kill(self)
    }

    fn set_kill(&self, on: bool, reason: &str, now_ms: u64) -> R<u64> {
        PgStore::set_kill(self, on, reason, now_ms)
    }

    fn save_decision(&self, d: &GuardDecision, settled: bool, status: Option<u16>) -> R<()> {
        PgStore::save_decision(self, d, settled, status)
    }

    fn decisions(&self, limit: usize) -> R<Vec<GuardDecision>> {
        PgStore::decisions(self, limit)
    }
    fn decisions_after(&self, after_seq: u64, limit: usize) -> R<DecisionPage> {
        PgStore::decisions_after(self, after_seq, limit)
    }

    fn decision(&self, id: &str) -> R<Option<GuardDecision>> {
        PgStore::decision(self, id)
    }

    fn count_decisions(&self) -> R<u64> {
        PgStore::count_decisions(self)
    }

    fn in_flight(&self) -> R<Vec<GuardDecision>> {
        PgStore::in_flight(self)
    }

    fn pending_for(
        &self,
        tenant: &Id,
        principal: &Id,
        call: &Digest,
        policy: &Digest,
        now_ms: u64,
    ) -> R<Option<ApprovalRequest>> {
        PgStore::pending_for(self, tenant, principal, call, policy, now_ms)
    }

    fn denied_since(&self, tenant: &Id, principal: &Id, call: &Digest, since_ms: u64) -> R<Option<ApprovalRequest>> {
        PgStore::denied_since(self, tenant, principal, call, since_ms)
    }

    fn usable_approval(
        &self,
        tenant: &Id,
        principal: &Id,
        call: &Digest,
        policy: &Digest,
        now_ms: u64,
    ) -> R<Option<ApprovalRequest>> {
        PgStore::usable_approval(self, tenant, principal, call, policy, now_ms)
    }

    fn create_approval(&self, a: &ApprovalRequest, chain: &[Id]) -> R<()> {
        PgStore::create_approval(self, a, chain)
    }

    fn approval_chain(&self, id: &str) -> R<Vec<Id>> {
        PgStore::approval_chain(self, id)
    }

    fn escalate(&self, id: &str, to: &Id, now_ms: u64) -> R<bool> {
        PgStore::escalate(self, id, to, now_ms)
    }

    fn approval(&self, id: &str) -> R<Option<ApprovalRequest>> {
        PgStore::approval(self, id)
    }

    fn approvals(&self, state: Option<&str>, limit: usize) -> R<Vec<ApprovalRequest>> {
        PgStore::approvals(self, state, limit)
    }

    fn decide(&self, id: &str, approve: bool, approver: &Id, now_ms: u64) -> R<Result<ApprovalRequest, String>> {
        PgStore::decide(self, id, approve, approver, now_ms)
    }

    fn vote(&self, id: &str, vote: &ApprovalVote, now_ms: u64) -> R<Result<ApprovalRequest, String>> {
        PgStore::vote(self, id, vote, now_ms)
    }

    fn add_requesters(&self, id: &str, who: &[Id]) -> R<()> {
        PgStore::add_requesters(self, id, who)
    }

    fn revoke(&self, id: &str, approver: &Id, now_ms: u64) -> R<Result<ApprovalRequest, String>> {
        PgStore::revoke(self, id, approver, now_ms)
    }

    fn admit(&self, a: &Admission<'_>) -> Result<Admitted, AdmitError> {
        PgStore::admit(self, a)
    }

    fn settle_reservations(&self, decision: &str, to: ReservationState, guard: Option<FenceGuard<'_>>) -> R<()> {
        PgStore::settle_reservations(self, decision, to, guard)
    }

    fn usage(&self, key: &str) -> R<i64> {
        PgStore::usage(self, key)
    }

    fn shadow_add(&self, key: &str, amount: i64, cap: i64) -> R<(i64, bool)> {
        PgStore::shadow_add(self, key, amount, cap)
    }

    fn reservations(&self, decision: &str) -> R<Vec<Reservation>> {
        PgStore::reservations(self, decision)
    }

    fn intent(&self, ns: &str, tenant: &Id, intent: &Id) -> R<Option<IntentRow>> {
        PgStore::intent(self, ns, tenant, intent)
    }

    fn intent_by_effect(&self, ns: &str, effect: &str) -> R<Option<IntentRow>> {
        PgStore::intent_by_effect(self, ns, effect)
    }

    fn intents_to_reconcile(&self, cutoff_ms: u64, limit: usize) -> R<Vec<IntentRow>> {
        PgStore::intents_to_reconcile(self, cutoff_ms, limit)
    }

    fn claim_for_reconcile(&self, now_ms: u64, cutoff_ms: u64, limit: usize, lease_ms: u64) -> R<Vec<IntentRow>> {
        PgStore::claim_for_reconcile(self, now_ms, cutoff_ms, limit, lease_ms)
    }

    fn fenced_writes(&self, limit: usize) -> R<Vec<J>> {
        PgStore::fenced_writes(self, limit)
    }

    fn record_provider_event(&self, id: &str, kind: &str, now_ms: u64, effect: Option<&str>, outcome: &str) -> R<bool> {
        PgStore::record_provider_event(self, id, kind, now_ms, effect, outcome)
    }

    fn use_notify_nonce(&self, approver: &str, nonce: &str, at_ms: u64, now_ms: u64, keep_ms: u64) -> R<bool> {
        PgStore::use_notify_nonce(self, approver, nonce, at_ms, now_ms, keep_ms)
    }

    fn set_provider_event_outcome(&self, id: &str, outcome: &str) -> R<()> {
        PgStore::set_provider_event_outcome(self, id, outcome)
    }

    fn provider_events(&self, limit: usize) -> R<Vec<J>> {
        PgStore::provider_events(self, limit)
    }

    fn intents(&self, ns: &str, limit: usize) -> R<Vec<IntentRecord>> {
        PgStore::intents(self, ns, limit)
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
        PgStore::intent_settle(self, ns, tenant, intent, from, to, facts, detail, response, by, now_ms)
    }

    fn shadow_claim_intent(&self, i: &IntentClaim, decision: &Id, now_ms: u64) -> R<bool> {
        PgStore::shadow_claim_intent(self, i, decision, now_ms)
    }

    fn record_bypass(&self, b: &BypassRecord) -> R<()> {
        PgStore::record_bypass(self, b)
    }

    fn bypasses(&self, limit: usize) -> R<Vec<BypassRecord>> {
        PgStore::bypasses(self, limit)
    }

    fn put_role(&self, r: &ApproverRole, source: &str) -> R<()> {
        PgStore::put_role(self, r, source)
    }

    fn roles(&self) -> R<Vec<ApproverRole>> {
        PgStore::roles(self)
    }

    fn put_approver(&self, a: &Approver, source: &str) -> R<()> {
        PgStore::put_approver(self, a, source)
    }

    fn approver(&self, id: &str) -> R<Option<Approver>> {
        PgStore::approver(self, id)
    }

    fn approvers(&self) -> R<Vec<Approver>> {
        PgStore::approvers(self)
    }

    fn disable_approver(&self, id: &str, now_ms: u64) -> R<Option<Approver>> {
        PgStore::disable_approver(self, id, now_ms)
    }

    fn add_credential(&self, c: &GuardCredential, token_sha256: &str) -> R<()> {
        PgStore::add_credential(self, c, token_sha256)
    }

    fn credential_by_hash(&self, h: &str) -> R<Option<GuardCredential>> {
        PgStore::credential_by_hash(self, h)
    }

    fn credentials(&self) -> R<Vec<GuardCredential>> {
        PgStore::credentials(self)
    }

    fn revoke_credential(&self, id: &str, now_ms: u64) -> R<bool> {
        PgStore::revoke_credential(self, id, now_ms)
    }

    fn set_agent_kill(&self, agent: &str, on: bool, reason: &str, by: &str, now_ms: u64) -> R<()> {
        PgStore::set_agent_kill(self, agent, on, reason, by, now_ms)
    }

    fn agent_stopped(&self, agent: &str) -> R<Option<String>> {
        PgStore::agent_stopped(self, agent)
    }

    fn agent_kills(&self) -> R<Vec<J>> {
        PgStore::agent_kills(self)
    }

    fn add_exception(&self, e: &PolicyException) -> R<()> {
        PgStore::add_exception(self, e)
    }

    fn exceptions(&self) -> R<Vec<PolicyException>> {
        PgStore::exceptions(self)
    }

    fn live_exceptions(&self, tenant: &str, rule: &str, now_ms: u64) -> R<Vec<PolicyException>> {
        PgStore::live_exceptions(self, tenant, rule, now_ms)
    }

    fn revoke_exception(&self, id: &str, by: &Id, now_ms: u64) -> R<Option<PolicyException>> {
        PgStore::revoke_exception(self, id, by, now_ms)
    }

    fn set_tool_list_unverified(&self, on: bool) -> R<()> {
        PgStore::set_tool_list_unverified(self, on)
    }

    fn tool_list_unverified(&self) -> R<bool> {
        PgStore::tool_list_unverified(self)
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
        PgStore::pin_seen(self, tool, name, source, digest, def, now_ms)
    }

    fn tool_pin(&self, name: &str) -> R<Option<ToolPin>> {
        PgStore::tool_pin(self, name)
    }

    fn tool_pins(&self) -> R<Vec<ToolPin>> {
        PgStore::tool_pins(self)
    }

    fn tool_def(&self, d: &Digest) -> R<Option<J>> {
        PgStore::tool_def(self, d)
    }

    fn review_pin(&self, name: &str, accept: bool, by: &Id, now_ms: u64) -> R<Result<ToolPin, String>> {
        PgStore::review_pin(self, name, accept, by, now_ms)
    }

    fn counts(&self) -> R<BTreeMap<String, u64>> {
        PgStore::counts(self)
    }

    fn register_authority_lease(&self, lease: &AuthorityLease, now_ms: u64) -> R<Result<(), String>> {
        PgStore::register_authority_lease(self, lease, now_ms)
    }

    fn authority_lease(&self, id: &str) -> R<Option<AuthorityLease>> {
        PgStore::authority_lease(self, id)
    }

    fn authority_leases(&self) -> R<Vec<AuthorityLease>> {
        PgStore::authority_leases(self)
    }

    fn revoke_authority_lease(&self, id: &str, now_ms: u64) -> R<Result<AuthorityLease, String>> {
        PgStore::revoke_authority_lease(self, id, now_ms)
    }

    fn check_or_charge_authority_lease(
        &self,
        charge: &AuthorityLeaseCharge,
        now_ms: u64,
        commit: bool,
    ) -> R<geo_rules::primitives::LeaseCheck> {
        PgStore::check_or_charge_authority_lease(self, charge, now_ms, commit)
    }

    fn set_category_revocation(&self, rev: &CategoryRevocation) -> R<()> {
        PgStore::set_category_revocation(self, rev)
    }

    fn category_revocations(&self) -> R<Vec<CategoryRevocation>> {
        PgStore::category_revocations(self)
    }

    fn record_hardware_approval(
        &self,
        approval_id: &str,
        assertion: &HardwareApprovalAssertion,
        verified_ms: u64,
    ) -> R<()> {
        PgStore::record_hardware_approval(self, approval_id, assertion, verified_ms)
    }

    fn has_hardware_approval(&self, approval_id: &str) -> R<bool> {
        PgStore::has_hardware_approval(self, approval_id)
    }
}

#[cfg(test)]
mod tests {
    use super::version_lt;

    #[test]
    fn versions_compare_by_number_and_a_release_beats_its_prerelease() {
        assert!(version_lt("0.1.0-alpha.1", "0.1.0-alpha.2"));
        assert!(version_lt("0.1.0-alpha.9", "0.1.0"));
        assert!(version_lt("0.1.9", "0.2.0"));
        assert!(version_lt("0.9.0", "1.0.0"));
        assert!(!version_lt("0.2.0", "0.2.0"));
        assert!(!version_lt("0.2.0", "0.1.9"));
    }
}
