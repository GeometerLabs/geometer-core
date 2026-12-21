//! The ledger writer (ADR-0052 slice 10). With a shared store every replica writes its evidence entries to the store's
//! outbox, in the same transaction as the decision. One writer, chosen by a Postgres advisory lock, drains the outbox
//! into the ordinary geo-evidence ledger on its own volume: one hash-linked chain per tenant, in the format a single
//! Guard has always written, with signed checkpoints and an export that `geo-verify` checks against an anchor.
//!
//! - **Order.** Rows are appended in id order among those not yet appended. Ids commit out of order, so a row that
//!   commits late is appended when it appears: the chain shows the order of appending, not of deciding.
//! - **No gap, no repeat across a takeover.** Each ledger entry carries a link naming its outbox row. A writer that
//!   takes over (or restarts) reads the ledger's last entry; if its row is still unmarked in the store, the previous
//!   writer died between the append and the mark, so the row is marked and not appended again.
//! - **One writer at a time.** The lock is held on a connection of its own. If that connection is lost the lock is
//!   gone and the writer stops appending until it holds the lock again. The ledger directory must follow the role:
//!   one volume, mounted by one writer at a time.

use crate::config::Config;
use crate::store::pg::{PgOptions, PgStore, WriterLock};
use geo_contracts::{Canon, Digest, EvidenceLink, Id};
use geo_evidence::{Access, Ledger};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The link relation that names an entry's outbox row.
pub const OUTBOX_REL: &str = "outbox";

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

pub struct Writer {
    store: PgStore,
    pub ledger: Arc<Ledger>,
    root: PathBuf,
    lock: Option<WriterLock>,
    /// Tenants whose ledger head has been compared with the outbox since this writer took the lock.
    checked: HashSet<String>,
    /// Test hook: die between appending an entry and marking its row (the window the takeover rule closes).
    #[cfg(feature = "test-hooks")]
    pub crash_before_mark: bool,
}

pub fn evidence_root(cfg: &Config) -> PathBuf {
    cfg.evidence_dir.clone().unwrap_or_else(|| {
        cfg.state.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new(".")).join("evidence")
    })
}

impl Writer {
    pub fn open(cfg: &Config) -> Result<Writer, String> {
        let url =
            cfg.database_url.as_deref().ok_or("ledger-writer needs database_url: it serves a Guard on PostgreSQL")?;
        let store = PgStore::open(
            url,
            &PgOptions { statement_timeout_ms: cfg.statement_timeout_ms.unwrap_or(2_000), pool_size: 4 },
        )
        .map_err(|e| e.to_string())?;
        let root = evidence_root(cfg);
        std::fs::create_dir_all(&root).map_err(|e| format!("{}: {e}", root.display()))?;
        let ledger = Ledger::open(&root).map_err(|e| format!("{}: {e}", root.display()))?;
        Ok(Writer {
            store,
            ledger: Arc::new(ledger),
            root,
            lock: None,
            checked: HashSet::new(),
            #[cfg(feature = "test-hooks")]
            crash_before_mark: false,
        })
    }

    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// Try to become the writer. `Ok(false)`: another writer holds the role.
    pub fn take_over(&mut self) -> Result<bool, String> {
        if self.lock.is_some() {
            return Ok(true);
        }
        match self.store.try_writer_lock().map_err(|e| e.to_string())? {
            Some(l) => {
                self.lock = Some(l);
                self.checked.clear();
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Whether this writer still holds the role.
    pub fn holds(&mut self) -> bool {
        let ok = self.lock.as_mut().is_some_and(|l| l.held());
        if !ok {
            self.lock = None;
        }
        ok
    }

    /// Drop the role (the lock goes with the connection).
    pub fn release(&mut self) {
        self.lock = None;
    }

    /// Append up to `max` waiting entries. Returns how many were appended. Stops at the first failure.
    pub fn drain(&mut self, max: usize) -> Result<usize, String> {
        if !self.holds() {
            return Err("this writer does not hold the ledger-writer lock".into());
        }
        let rows = self.store.outbox_pending(max).map_err(|e| e.to_string())?;
        let mut n = 0;
        for r in rows {
            if !self.checked.contains(&r.tenant) {
                // The previous writer may have died between appending the head and marking its row.
                if let Some(h) = self.ledger.head(&r.tenant).map_err(|e| e.to_string())?
                    && let Some(l) = h.links.iter().find(|l| l.rel == OUTBOX_REL)
                    && l.seq as i64 == r.id
                {
                    self.store.outbox_mark(r.id, h.seq, now()).map_err(|e| e.to_string())?;
                    self.checked.insert(r.tenant.clone());
                    continue;
                }
                self.checked.insert(r.tenant.clone());
            }
            let mut e = crate::evidence::decode_entry(&r.row.entry)?;
            e = e.link(EvidenceLink {
                rel: OUTBOX_REL.into(),
                ledger: "guard-outbox".into(),
                tenant: Id::new(r.tenant.clone()).map_err(|e| e.to_string())?,
                seq: r.id as u64,
                hash: Digest::of(r.row.entry.as_bytes()),
            });
            // A lost lock between the check above and the append is a window of one append; the takeover rule closes it
            // (the new writer sees this entry as the head).
            let entry = self.ledger.append(&r.tenant, e).map_err(|e| e.to_string())?;
            #[cfg(feature = "test-hooks")]
            if self.crash_before_mark {
                self.lock = None;
                return Err("test hook: the writer died after appending and before marking".into());
            }
            self.store.outbox_mark(r.id, entry.seq, now()).map_err(|e| e.to_string())?;
            n += 1;
        }
        Ok(n)
    }

    /// (waiting, appended) rows in the outbox.
    pub fn counts(&self) -> Result<(u64, u64), String> {
        self.store.outbox_counts().map_err(|e| e.to_string())
    }

    /// Forget appended rows older than `keep_ms` (their dedupe keys stop guarding against a repeat).
    pub fn prune(&self, keep_ms: u64) -> Result<u64, String> {
        self.store.outbox_prune(now().saturating_sub(keep_ms)).map_err(|e| e.to_string())
    }
}

/// `GET /export` (an evidence pack signed at the head) and `GET /anchor`, for the operator (a bearer token whose hash
/// is one of the configuration's `admins`).
pub fn serve(cfg: &Config, ledger: Arc<Ledger>, addr: &str) -> Result<std::net::SocketAddr, String> {
    use geo_gateway::http;
    let l = std::net::TcpListener::bind(addr).map_err(|e| format!("{addr}: {e}"))?;
    let bound = l.local_addr().map_err(|e| e.to_string())?;
    let tenant = cfg.tenant.clone();
    let admins: Vec<String> = cfg.admins.iter().map(|a| a.token_sha256.clone()).collect();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let (ledger, tenant, admins) = (ledger.clone(), tenant.clone(), admins.clone());
            std::thread::spawn(move || {
                let mut w = match c.try_clone() {
                    Ok(w) => w,
                    Err(_) => return,
                };
                let mut r = std::io::BufReader::new(c);
                let Ok(Some(req)) = http::read_request(&mut r) else { return };
                let token = http::header(&req.headers, "authorization")
                    .and_then(|h| h.strip_prefix("Bearer "))
                    .map(crate::util::sha256_hex)
                    .unwrap_or_default();
                let resp = if !admins.contains(&token) {
                    http::json_response(401, &serde_json::json!({"error": "an operator token is required"}))
                } else {
                    let path = req.path.split('?').next().unwrap_or("");
                    match (req.method.as_str(), path) {
                        ("GET", "/export") => {
                            match geo_evidence::export::pack_signed(
                                &ledger,
                                &Access::Operator,
                                &tenant,
                                &geo_evidence::export::ExportOptions { from_seq: None, to_seq: None },
                            ) {
                                Ok(p) => http::Response {
                                    status: 200,
                                    headers: vec![("Content-Type".into(), "application/json".into())],
                                    body: p.encode(),
                                },
                                Err(e) => http::json_response(500, &serde_json::json!({"error": e.to_string()})),
                            }
                        }
                        ("GET", "/anchor") => match ledger.anchor(&tenant, "taken from the ledger writer") {
                            Ok(a) => http::Response {
                                status: 200,
                                headers: vec![("Content-Type".into(), "application/json".into())],
                                body: a.encode(),
                            },
                            Err(e) => http::json_response(500, &serde_json::json!({"error": e.to_string()})),
                        },
                        _ => http::json_response(404, &serde_json::json!({"error": "GET /export or GET /anchor"})),
                    }
                };
                let _ = http::write_response(&mut w, &resp);
            });
        }
    });
    Ok(bound)
}

/// `geo-guard ledger-writer --config guard.toml`: wait for the role, then drain until told to stop.
pub fn run(cfg: &Config, stop: &AtomicBool) -> i32 {
    let mut w = match Writer::open(cfg) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("ledger-writer: {e}");
            return 1;
        }
    };
    if let Some(addr) = &cfg.ledger_listen {
        match serve(cfg, w.ledger.clone(), addr) {
            Ok(a) => println!("geo-guard ledger-writer export={a} evidence={}", w.root().display()),
            Err(e) => {
                eprintln!("ledger-writer: {e}");
                return 1;
            }
        }
    } else {
        println!("geo-guard ledger-writer evidence={}", w.root().display());
    }
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let mut last_prune = std::time::Instant::now();
    while !stop.load(Ordering::SeqCst) {
        let busy = match w.take_over() {
            Ok(true) => match w.drain(200) {
                Ok(n) => n > 0,
                Err(e) => {
                    eprintln!("ledger-writer: {e}");
                    w.release();
                    false
                }
            },
            Ok(false) => false,
            Err(e) => {
                eprintln!("ledger-writer: {e}");
                false
            }
        };
        if last_prune.elapsed() > std::time::Duration::from_secs(3600) {
            last_prune = std::time::Instant::now();
            let _ = w.prune(7 * 24 * 3600 * 1000);
        }
        if !busy {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
    0
}
