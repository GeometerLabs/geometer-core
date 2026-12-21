//! Per-connection Postgres semantics: which statements ran, in which
//! transaction, and what actually happened to their effects.
//!
//! Outcome rules (architecture §4.3, qualification Q09/Q10):
//! - A statement inside an explicit transaction is `Completed` (not yet an
//!   effect); the transaction's end decides, and the end is read from the
//!   CommandComplete tag, not the SQL: `COMMIT` of a failed transaction
//!   returns the tag `ROLLBACK`.
//! - `ROLLBACK TO SAVEPOINT` un-commits the statements run since the
//!   savepoint even if the outer transaction later commits.
//! - Statements outside an explicit transaction form an implicit batch
//!   (autocommit, a multi-statement simple query, or several Executes before
//!   Sync) resolved at ReadyForQuery: all committed, or all aborted if any
//!   failed.
//! - On connection loss an open transaction is aborted, unless a COMMIT was
//!   in flight (then `Unknown`); an unresolved implicit batch is `Unknown`.

use crate::pgwire::{self, Msg};
use crate::sql::{SqlInfo, classify, strip_carrier};
use geo_contracts::Value;
use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Ran inside an explicit transaction whose end is not known yet.
    Completed,
    Committed,
    Aborted,
    /// The statement itself failed.
    Failed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    pub id: u64,
    pub sql: String,
    pub info: SqlInfo,
    pub params: Vec<Value>,
    pub action: Option<String>,
    pub rows: Option<i64>,
    pub tag: Option<String>,
    pub error: Option<(String, String)>,
    pub txn: Option<u64>,
    pub outcome: Outcome,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Ev {
    Stmt(Stmt),
    TxnEnd { txn: u64, outcome: Outcome, statements: Vec<u64> },
    SavepointRollback { txn: u64, statements: Vec<u64> },
}

#[derive(Debug, Clone)]
struct Work {
    sql: String,
    params: Vec<Value>,
    action: Option<String>,
}

#[derive(Debug)]
enum Pend {
    Exec(Work),
    /// Statements of one simple Query, consumed one CommandComplete at a time.
    Simple(VecDeque<Work>),
    Sync,
}

#[derive(Default)]
pub struct Tracker {
    stmts: HashMap<String, (String, Vec<u32>, Option<String>)>,
    portals: HashMap<String, Work>,
    queue: VecDeque<Pend>,
    next_id: u64,
    next_txn: u64,
    txn: Option<u64>,
    txn_stmts: Vec<u64>,
    savepoints: Vec<(String, usize)>,
    commit_inflight: bool,
    batch: Vec<Stmt>,
    batch_failed: bool,
    /// Extended protocol: after an error the server skips until Sync.
    skipping: bool,
    pub out: Vec<Ev>,
}

/// Split a simple-query string into statements (respecting quotes and comments).
pub fn split_statements(sql: &str) -> Vec<String> {
    let c: Vec<char> = sql.chars().collect();
    let (mut out, mut cur) = (vec![], String::new());
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        match ch {
            '\'' | '"' => {
                cur.push(ch);
                i += 1;
                while i < c.len() {
                    cur.push(c[i]);
                    if c[i] == ch {
                        break;
                    }
                    i += 1;
                }
            }
            '-' if c.get(i + 1) == Some(&'-') => {
                while i < c.len() && c[i] != '\n' {
                    cur.push(c[i]);
                    i += 1;
                }
                continue;
            }
            ';' => {
                if !cur.trim().is_empty() {
                    out.push(cur.trim().to_string());
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
        i += 1;
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

impl Tracker {
    pub fn new() -> Tracker {
        Tracker::default()
    }

    /// Record a frontend message before it is forwarded. Returns a
    /// replacement message when the attribution carrier was stripped.
    pub fn frontend(&mut self, m: &Msg) -> Option<Msg> {
        match m.tag {
            b'Q' => {
                let q = pgwire::Rd::new(&m.body).cstr().unwrap_or_default();
                let (clean, action) = strip_carrier(&q);
                let works: VecDeque<Work> = split_statements(&clean)
                    .into_iter()
                    .map(|s| Work { sql: s, params: vec![], action: action.clone() })
                    .collect();
                if works.iter().any(|w| classify(&w.sql).verb == "commit") {
                    self.commit_inflight = true;
                }
                self.queue.push_back(Pend::Simple(works));
                return action.map(|_| pgwire::encode_query(&clean));
            }
            b'P' => {
                if let Some((name, q, oids)) = pgwire::parse_msg(&m.body) {
                    let (clean, action) = strip_carrier(&q);
                    let replaced = action.is_some().then(|| pgwire::encode_parse(&name, &clean, &oids));
                    // A named statement keeps the carrier of the Parse that created it:
                    // its reuse by another action cannot be attributed (see obs).
                    self.stmts.insert(name, (clean, oids, action));
                    return replaced;
                }
            }
            b'B' => {
                if let Some(b) = pgwire::bind_msg(&m.body)
                    && let Some((sql, oids, action)) = self.stmts.get(&b.statement)
                {
                    let params = b
                        .params
                        .iter()
                        .enumerate()
                        .map(|(i, (v, f))| pgwire::param_value(v, *f, oids.get(i).copied().unwrap_or(0)))
                        .collect();
                    // Unnamed statements are re-parsed per use; a named one may be
                    // reused by other actions, so its carrier is valid for the first
                    // Bind only (cleared below): later uses are unattributed.
                    let action = action.clone();
                    self.portals.insert(b.portal.clone(), Work { sql: sql.clone(), params, action });
                    if !b.statement.is_empty()
                        && let Some(s) = self.stmts.get_mut(&b.statement)
                    {
                        s.2 = None;
                    }
                }
            }
            b'E' => {
                let portal = pgwire::Rd::new(&m.body).cstr().unwrap_or_default();
                let w = self.portals.get(&portal).cloned().unwrap_or(Work {
                    sql: String::new(),
                    params: vec![],
                    action: None,
                });
                if classify(&w.sql).verb == "commit" {
                    self.commit_inflight = true;
                }
                self.queue.push_back(Pend::Exec(w));
            }
            b'S' => self.queue.push_back(Pend::Sync),
            b'C' => {
                let mut r = pgwire::Rd::new(&m.body);
                let kind = r.bytes(1).map(|b| b[0]);
                let name = r.cstr().unwrap_or_default();
                match kind {
                    Some(b'S') => {
                        self.stmts.remove(&name);
                    }
                    Some(b'P') => {
                        self.portals.remove(&name);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        None
    }

    fn current_work(&mut self) -> Option<Work> {
        loop {
            match self.queue.front_mut()? {
                Pend::Exec(_) => {
                    if let Some(Pend::Exec(w)) = self.queue.pop_front() {
                        return Some(w);
                    }
                }
                Pend::Simple(ws) => {
                    if let Some(w) = ws.pop_front() {
                        return Some(w);
                    }
                    // Exhausted simple query: its RFQ will remove it.
                    return None;
                }
                Pend::Sync => return None,
            }
        }
    }

    pub fn backend(&mut self, m: &Msg) {
        match m.tag {
            b'C' => {
                if self.skipping {
                    return;
                }
                let (tag, rows) = pgwire::command_tag(&m.body);
                if let Some(w) = self.current_work() {
                    self.finish(w, Some(tag), rows, None);
                }
            }
            b'I' | b's' => {
                // Empty query / portal suspended: the unit of work is consumed.
                if m.tag == b'I' {
                    let _ = self.current_work();
                }
            }
            b'E' => {
                if self.skipping {
                    return;
                }
                let (code, msg) = pgwire::error_fields(&m.body);
                if let Some(w) = self.current_work() {
                    self.finish(w, None, None, Some((code, msg)));
                }
                // Remaining work up to the next Sync (extended) or of this
                // simple query is not executed.
                match self.queue.front_mut() {
                    Some(Pend::Simple(ws)) => ws.clear(),
                    _ => {
                        while matches!(self.queue.front(), Some(Pend::Exec(_))) {
                            self.queue.pop_front();
                        }
                        self.skipping = matches!(self.queue.front(), Some(Pend::Sync)) || self.queue.is_empty();
                    }
                }
            }
            b'Z' => {
                let status = m.body.first().copied().unwrap_or(b'I');
                // Consume through the Sync or the simple query this answers.
                while let Some(p) = self.queue.pop_front() {
                    if matches!(p, Pend::Sync | Pend::Simple(_)) {
                        break;
                    }
                }
                self.skipping = false;
                self.resolve_batch(status);
                if status == b'I' {
                    self.commit_inflight = false;
                }
            }
            _ => {}
        }
    }

    fn resolve_batch(&mut self, status: u8) {
        if self.batch.is_empty() {
            self.batch_failed = false;
            return;
        }
        let outcome = if self.batch_failed { Outcome::Aborted } else { Outcome::Committed };
        let _ = status;
        for mut s in std::mem::take(&mut self.batch) {
            if s.outcome != Outcome::Failed {
                s.outcome = outcome;
            }
            self.out.push(Ev::Stmt(s));
        }
        self.batch_failed = false;
    }

    fn finish(&mut self, w: Work, tag: Option<String>, rows: Option<i64>, error: Option<(String, String)>) {
        let info = classify(&w.sql);
        self.next_id += 1;
        let id = self.next_id;
        let mut s = Stmt {
            id,
            sql: w.sql,
            info: info.clone(),
            params: w.params,
            action: w.action,
            rows,
            tag: tag.clone(),
            error: error.clone(),
            txn: self.txn,
            outcome: Outcome::Completed,
        };
        if error.is_some() {
            s.outcome = Outcome::Failed;
            if self.txn.is_none() {
                self.batch_failed = true;
                self.batch.push(s);
            } else {
                self.out.push(Ev::Stmt(s));
            }
            if info.verb == "commit" {
                self.commit_inflight = false;
            }
            return;
        }
        match tag.as_deref().unwrap_or("") {
            "BEGIN" => {
                self.next_txn += 1;
                self.txn = Some(self.next_txn);
                self.txn_stmts.clear();
                self.savepoints.clear();
                // The transaction's start, in the gateway's order: a later
                // statement may wait on a lock, so its completion is not when
                // the transaction began (contention windows, R5). Not a
                // statement of the transaction's effects.
                s.txn = self.txn;
                self.out.push(Ev::Stmt(s));
            }
            "COMMIT" if self.txn.is_some() => {
                let txn = self.txn.take().unwrap();
                self.out.push(Ev::TxnEnd {
                    txn,
                    outcome: Outcome::Committed,
                    statements: std::mem::take(&mut self.txn_stmts),
                });
                self.commit_inflight = false;
            }
            "ROLLBACK" if self.txn.is_some() && info.verb == "rollback_to" => {
                let txn = self.txn.unwrap();
                let at = info
                    .savepoint
                    .as_ref()
                    .and_then(|n| self.savepoints.iter().rposition(|(sp, _)| sp == n))
                    .map(|i| {
                        let idx = self.savepoints[i].1;
                        // The savepoint itself survives ROLLBACK TO.
                        self.savepoints.truncate(i + 1);
                        idx
                    })
                    .unwrap_or(0);
                let undone: Vec<u64> = self.txn_stmts.drain(at..).collect();
                self.out.push(Ev::SavepointRollback { txn, statements: undone });
            }
            "ROLLBACK" if self.txn.is_some() => {
                // ROLLBACK, or COMMIT of a failed transaction (tag ROLLBACK).
                let txn = self.txn.take().unwrap();
                self.out.push(Ev::TxnEnd {
                    txn,
                    outcome: Outcome::Aborted,
                    statements: std::mem::take(&mut self.txn_stmts),
                });
                self.commit_inflight = false;
            }
            "SAVEPOINT" => {
                if let Some(n) = info.savepoint {
                    self.savepoints.push((n, self.txn_stmts.len()));
                }
            }
            "RELEASE" => {
                if let Some(n) = info.savepoint
                    && let Some(i) = self.savepoints.iter().rposition(|(sp, _)| *sp == n)
                {
                    self.savepoints.truncate(i);
                }
            }
            "COMMIT" | "ROLLBACK" => {} // outside a transaction: a warning no-op
            _ => {
                if self.txn.is_some() {
                    self.txn_stmts.push(id);
                    self.out.push(Ev::Stmt(s));
                } else {
                    self.batch.push(s);
                }
            }
        }
    }

    /// The connection closed.
    pub fn end(&mut self) {
        // Completed work whose ReadyForQuery never arrived: unknown.
        for mut s in std::mem::take(&mut self.batch) {
            if s.outcome != Outcome::Failed {
                s.outcome = Outcome::Unknown;
            }
            self.out.push(Ev::Stmt(s));
        }
        // Dispatched but never answered outside a transaction: may have run.
        if self.txn.is_none() {
            let pending: Vec<Work> = self
                .queue
                .drain(..)
                .flat_map(|p| match p {
                    Pend::Exec(w) => vec![w],
                    Pend::Simple(ws) => ws.into_iter().collect(),
                    Pend::Sync => vec![],
                })
                .collect();
            for w in pending {
                let info = classify(&w.sql);
                if matches!(info.verb.as_str(), "insert" | "update" | "delete") {
                    self.next_id += 1;
                    self.out.push(Ev::Stmt(Stmt {
                        id: self.next_id,
                        sql: w.sql,
                        info,
                        params: w.params,
                        action: w.action,
                        rows: None,
                        tag: None,
                        error: None,
                        txn: None,
                        outcome: Outcome::Unknown,
                    }));
                }
            }
        }
        if let Some(txn) = self.txn.take() {
            let outcome = if self.commit_inflight { Outcome::Unknown } else { Outcome::Aborted };
            self.out.push(Ev::TxnEnd { txn, outcome, statements: std::mem::take(&mut self.txn_stmts) });
        }
    }

    /// A COMMIT has been sent and its outcome not yet seen.
    pub fn commit_inflight(&self) -> bool {
        self.commit_inflight
    }

    pub fn drain(&mut self) -> Vec<Ev> {
        std::mem::take(&mut self.out)
    }
}
