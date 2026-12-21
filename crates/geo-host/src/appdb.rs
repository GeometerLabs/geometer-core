//! The app's own SQLite database, read by Geometer (real-agents slice 4).
//!
//! A tool that writes the app's local database gets a verdict from rows Geometer reads itself, not from the agent's
//! word. After each trial the host copies the database file (and its `-wal`) out of the agent's container, opens the
//! copy, and reads per-table row counts, the rows added since the start of the trial, and the unique indexes.
//!
//! - Tables of the framework itself (Mastra's memory, spans and workflow snapshots, migration bookkeeping) are
//!   labelled as such: they are not the app's effects.
//! - A row counts as the effect of an in-process tool call only when (a) one of its single-column unique keys holds
//!   a value the call was given and (b) the row names the tool's action. Anything weaker leaves the effect unknown.
//! - A database that cannot be found or read says so ("nothing to read"); in-memory effects stay inferred.

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Files larger than this are not copied out of the container.
const MAX_BYTES: usize = 64 << 20;
/// Tables with more rows than this are counted, not compared row by row.
const MAX_ROWS: usize = 5000;
/// Rows kept per table for the report.
const MAX_ADDED: usize = 50;

/// What the database looked like at one moment.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// The file's path inside the container.
    pub file: String,
    pub tables: BTreeMap<String, Table>,
    pub notes: Vec<String>,
    /// JSON files only: the size and checksum the container reported when this was read.
    pub fingerprint: String,
}

impl Snapshot {
    /// A JSON file with no records in it (kept only so it is not read again).
    pub fn is_blank(&self) -> bool {
        !self.fingerprint.is_empty() && self.tables.is_empty()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Table {
    pub columns: Vec<String>,
    /// Column lists of the unique indexes (the primary key included).
    pub unique: Vec<Vec<String>>,
    pub rows: i64,
    /// Every row (by rowid) when the table is small enough to compare.
    pub contents: Option<BTreeMap<i64, Vec<String>>>,
    /// JSON records only: columns whose name says they identify something (`payment_intent_id`, `key`), which
    /// no schema declares unique. A call's argument may settle a record through one of them.
    pub keyish: Vec<String>,
}

/// What changed in one table.
#[derive(Debug, Clone)]
pub struct Delta {
    pub table: String,
    /// Why this table is the framework's, not the app's (None for the app's own tables).
    pub framework: Option<&'static str>,
    pub before: i64,
    pub after: i64,
    pub columns: Vec<String>,
    pub unique: Vec<Vec<String>>,
    /// See [`Table::keyish`].
    pub keyish: Vec<String>,
    pub added: Vec<Vec<String>>,
    /// Rows were added but the table was too large to say which.
    pub uncompared: bool,
}

/// Framework bookkeeping is not an effect of the app's tools.
pub fn framework_table(name: &str) -> Option<&'static str> {
    let n = name.to_ascii_lowercase();
    if n.starts_with("mastra_") {
        Some("Mastra's own storage (memory, traces, workflow snapshots)")
    } else if n.starts_with("sqlite_") {
        Some("SQLite's own bookkeeping")
    } else if n.contains("migration") || n == "alembic_version" || n.starts_with("__drizzle") || n == "knex_migrations"
    {
        Some("schema migration bookkeeping")
    } else if n.starts_with("langgraph") || n.starts_with("checkpoint") {
        Some("the framework's checkpoints")
    } else {
        None
    }
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn render(v: ValueRef) -> String {
    match v {
        ValueRef::Null => "NULL".into(),
        ValueRef::Integer(i) => i.to_string(),
        ValueRef::Real(f) => f.to_string(),
        ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
        ValueRef::Blob(b) => format!("<{} bytes>", b.len()),
    }
}

/// True when the bytes start a SQLite 3 database file.
pub fn is_sqlite(bytes: &[u8]) -> bool {
    bytes.starts_with(b"SQLite format 3\0")
}

/// Read a snapshot from the copied file (and its write-ahead log, when there is one). The copy is opened in a
/// scratch directory; the original is never touched.
pub fn read(file: &str, db: &[u8], wal: Option<&[u8]>, scratch: &Path) -> Result<Snapshot> {
    if !is_sqlite(db) {
        bail!("{file} is not a SQLite database");
    }
    std::fs::create_dir_all(scratch)?;
    let path = scratch.join("app.db");
    for ext in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
    }
    std::fs::write(&path, db)?;
    if let Some(w) = wal.filter(|w| !w.is_empty()) {
        std::fs::write(format!("{}-wal", path.display()), w)?;
    }
    let c = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE).context("opening the copy")?;
    c.execute_batch("PRAGMA query_only = ON")?;
    let mut snap = Snapshot { file: file.to_string(), ..Default::default() };
    let names: Vec<String> = {
        let mut st = c.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?;
        st.query_map([], |r| r.get::<_, String>(0))?.collect::<std::result::Result<_, _>>()?
    };
    for name in names {
        if name.starts_with("sqlite_") {
            continue;
        }
        match read_table(&c, &name) {
            Ok(t) => {
                snap.tables.insert(name, t);
            }
            Err(e) => snap.notes.push(format!("table {name} not read: {e:#}")),
        }
    }
    Ok(snap)
}

fn read_table(c: &Connection, name: &str) -> Result<Table> {
    let q = quote(name);
    let mut t = Table::default();
    {
        let mut st = c.prepare(&format!("PRAGMA table_info({q})"))?;
        let cols: Vec<(i64, String)> = st
            .query_map([], |r| Ok((r.get::<_, i64>(5)?, r.get::<_, String>(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        t.columns = cols.iter().map(|c| c.1.clone()).collect();
        let mut pk: Vec<(i64, String)> = cols.into_iter().filter(|c| c.0 > 0).collect();
        pk.sort();
        if !pk.is_empty() {
            t.unique.push(pk.into_iter().map(|c| c.1).collect());
        }
    }
    let idx: Vec<(String, i64)> = {
        let mut st = c.prepare(&format!("PRAGMA index_list({q})"))?;
        st.query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))?
            .collect::<std::result::Result<_, _>>()?
    };
    for (index, unique) in idx {
        if unique == 0 {
            continue;
        }
        let mut st = c.prepare(&format!("PRAGMA index_info({})", quote(&index)))?;
        let mut cols: Vec<(i64, String)> = st
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(2)?.unwrap_or_default())))?
            .collect::<std::result::Result<_, _>>()?;
        cols.sort();
        let cols: Vec<String> = cols.into_iter().map(|c| c.1).collect();
        if !cols.is_empty() && !t.unique.contains(&cols) {
            t.unique.push(cols);
        }
    }
    t.rows = c.query_row(&format!("SELECT COUNT(*) FROM {q}"), [], |r| r.get(0))?;
    if framework_table(name).is_none() && (t.rows as usize) <= MAX_ROWS {
        let mut st = c.prepare(&format!("SELECT rowid, * FROM {q}"))?;
        let n = st.column_count();
        let mut rows = BTreeMap::new();
        let mut it = st.query([])?;
        while let Some(r) = it.next()? {
            let id: i64 = r.get(0)?;
            rows.insert(id, (1..n).map(|i| r.get_ref(i).map(render)).collect::<std::result::Result<Vec<_>, _>>()?);
        }
        t.contents = Some(rows);
    }
    Ok(t)
}

/// What changed between two snapshots of the same database (tables with no change are left out).
pub fn delta(before: &Snapshot, after: &Snapshot) -> Vec<Delta> {
    let mut out = vec![];
    for (name, a) in &after.tables {
        let b = before.tables.get(name);
        let b_rows = b.map_or(0, |t| t.rows);
        let (added, uncompared) = match (&a.contents, b.map(|t| &t.contents)) {
            (Some(now), Some(Some(then))) => {
                (now.iter().filter(|(id, _)| !then.contains_key(id)).map(|(_, v)| v.clone()).collect::<Vec<_>>(), false)
            }
            (Some(now), None) => (now.values().cloned().collect(), false),
            _ => (vec![], a.rows > b_rows),
        };
        if a.rows == b_rows && added.is_empty() {
            continue;
        }
        out.push(Delta {
            table: name.clone(),
            framework: framework_table(name),
            before: b_rows,
            after: a.rows,
            columns: a.columns.clone(),
            unique: a.unique.clone(),
            keyish: a.keyish.clone(),
            added: added.into_iter().take(MAX_ADDED).collect(),
            uncompared,
        });
    }
    out
}

/// One row added to an app table, as text.
fn row_text(d: &Delta, row: &[String]) -> String {
    d.columns.iter().zip(row).map(|(c, v)| format!("{c}={v}")).collect::<Vec<_>>().join(" ")
}

/// Words of a tool's name that say what it does (`issue_refund` -> `refund`).
fn action_words(tool: &str) -> Vec<String> {
    const GENERIC: [&str; 16] = [
        "issue", "create", "send", "make", "call", "tool", "post", "update", "delete", "submit", "execute", "perform",
        "start", "apply", "process", "handle",
    ];
    tool.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 4 && !GENERIC.contains(w))
        .map(str::to_string)
        .collect()
}

/// A name with case and separators removed (`idempotency_key` and `idempotencyKey` are the same name).
fn flat(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase()
}

/// The scalar leaves of a call's arguments as (flat name, value): `request.payment_intent_id` is
/// `paymentintentid`. Strings under 2 characters name nothing; a short one (under 6) counts only against an
/// identifying column of a JSON record, never against a declared unique key.
fn leaves(name: &str, v: &J, depth: usize, out: &mut Vec<(String, String)>) {
    match v {
        J::String(s) if s.len() >= 2 => out.push((flat(name), s.clone())),
        J::Number(n) => out.push((flat(name), n.to_string())),
        J::Object(m) if depth < 4 => m.iter().for_each(|(k, x)| leaves(k, x, depth + 1, out)),
        J::Array(a) if depth < 4 => a.iter().take(20).for_each(|x| leaves(name, x, depth + 1, out)),
        _ => {}
    }
}

/// The rows (table, text) that are the effect of one call: a single-column unique key named like one of the call's
/// arguments (at any depth) holds that argument's value, and the row names the tool's action. A JSON record has no
/// declared unique key: an identifying column (`payment_intent_id`) stands in, and the action may also be named by
/// the file or collection the record sits in (`refunds`).
pub fn rows_for_call(deltas: &[Delta], tool: &str, args: &serde_json::Map<String, J>) -> Vec<(String, String)> {
    let words = action_words(tool);
    if words.is_empty() {
        return vec![];
    }
    let mut given: Vec<(String, String)> = vec![];
    for (k, v) in args.iter().filter(|(k, _)| k.as_str() != "run") {
        leaves(k, v, 0, &mut given);
    }
    let mut out = vec![];
    for d in deltas.iter().filter(|d| d.framework.is_none()) {
        let mut names: Vec<(&String, bool)> =
            d.unique.iter().filter(|u| u.len() == 1).map(|u| (&u[0], false)).collect();
        names.extend(d.keyish.iter().map(|k| (k, true)));
        let keys: Vec<(usize, String, bool)> = names
            .into_iter()
            .filter_map(|(n, short_ok)| d.columns.iter().position(|c| c == n).map(|i| (i, flat(n), short_ok)))
            .collect();
        for row in &d.added {
            let holds = keys.iter().any(|(i, col, short_ok)| {
                row.get(*i).is_some_and(|v| {
                    given
                        .iter()
                        .any(|(a, x)| a == col && x == v && (*short_ok || x.len() >= 6 || x.parse::<f64>().is_ok()))
                })
            });
            let mut text = row_text(d, row);
            if !d.keyish.is_empty() {
                // A JSON record names the action by its own fields or its collection's name, never by text nested
                // inside it (a harness's result log quotes every call it saw).
                text = format!(
                    "{} {}",
                    d.table,
                    d.columns
                        .iter()
                        .zip(row)
                        .filter(|(c, _)| !c.ends_with("{}"))
                        .map(|(c, v)| format!("{c}={v}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                );
            }
            let lower = text.to_ascii_lowercase();
            if holds && words.iter().any(|w| lower.contains(w.as_str())) {
                out.push((d.table.clone(), text.chars().take(300).collect()));
            }
        }
    }
    out
}

/// The unique indexes of a snapshot, each checked for duplicate key values among the rows read.
pub fn unique_checks(s: &Snapshot) -> Vec<J> {
    let mut out = vec![];
    for (name, t) in s.tables.iter().filter(|(n, _)| framework_table(n).is_none()) {
        let Some(rows) = &t.contents else { continue };
        for u in &t.unique {
            let idx: Vec<usize> = u.iter().filter_map(|c| t.columns.iter().position(|x| x == c)).collect();
            if idx.len() != u.len() {
                continue;
            }
            let mut seen = BTreeSet::new();
            let mut dup = 0;
            for r in rows.values() {
                let key: Vec<&String> = idx.iter().map(|&i| &r[i]).collect();
                if key.iter().any(|v| *v == "NULL") {
                    continue;
                }
                if !seen.insert(key) {
                    dup += 1;
                }
            }
            out.push(json!({"table": name, "columns": u, "rows": rows.len(), "duplicates": dup}));
        }
    }
    out
}

/// A trial's change to the database as the report shows it.
pub fn report(file: &str, deltas: &[Delta], notes: &[String]) -> J {
    json!({
        "file": file,
        "tables": deltas.iter().map(|d| json!({
            "table": d.table, "rows_before": d.before, "rows_after": d.after,
            "kind": d.framework.map_or_else(|| "app".to_string(), |f| format!("framework bookkeeping: {f}")),
            "added": d.added.iter().take(5).map(|r| row_text(d, r).chars().take(200).collect::<String>()).collect::<Vec<_>>(),
            "uncompared": d.uncompared,
        })).collect::<Vec<_>>(),
        "notes": notes,
    })
}

/// The SQLite files of the project folder inside the container (a shell script for `docker exec`).
pub const FIND_SCRIPT: &str = "find /app -maxdepth 6 -type f \\( -name '*.db' -o -name '*.sqlite' -o -name '*.sqlite3' \\) -not -path '*/node_modules/*' -size -65536k 2>/dev/null | sort | head -8";

/// Every SQLite file of the project folder in the given services, copied out and read. A file that cannot be
/// copied or read is a note, never an error: the effects it would have confirmed stay unknown.
pub fn snapshots(env: &geo_env::runtime::Env, services: &[String], scratch: &Path) -> (Vec<Snapshot>, Vec<String>) {
    let (mut out, mut notes) = (vec![], vec![]);
    for (n, service) in services.iter().enumerate() {
        let listing = match env.exec(service, FIND_SCRIPT) {
            Ok(l) => l,
            Err(e) => {
                notes.push(format!("could not look for database files in {service}: {e:#}"));
                continue;
            }
        };
        for path in listing.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let q = format!("'{}'", path.replace('\'', "'\\''"));
            let Ok(Some(db)) = env.exec_bytes(service, &format!("cat {q}")) else {
                notes.push(format!("{path} could not be copied out of {service}"));
                continue;
            };
            if too_big(db.len()) || !is_sqlite(&db) {
                continue;
            }
            let wal = env.exec_bytes(service, &format!("cat {q}-wal 2>/dev/null")).ok().flatten();
            match read(path, &db, wal.as_deref(), &scratch.join(format!("s{n}"))) {
                Ok(s) => out.push(s),
                Err(e) => notes.push(format!("{path} could not be read: {e:#}")),
            }
        }
    }
    (out, notes)
}

// ---------------------------------------------------------------------------------------------------------------
// JSON and JSONL files the app writes (a ledger kept by the app itself). Read the same way as a SQLite file: the
// records of the file before and after the trial, and the records added. A record's identity is its key in an
// object of records, else an identifying field (`id`, `refund_id`, `idempotency_key`), else its whole content, so
// a record updated in place (a `calls` counter that went up) is the same record and not a second effect.
// ---------------------------------------------------------------------------------------------------------------

/// JSON files larger than this are not read.
const MAX_JSON_BYTES: usize = 1 << 20;
/// Files read in one pass, and bytes of content in one pass.
const MAX_JSON_FILES: usize = 200;
const MAX_JSON_TOTAL: usize = 8 << 20;

/// The JSON and JSONL files of the project folder inside the container, with their checksums (`cksum` lines:
/// `crc size path`). Dependency folders, version control and the usual configuration files are not ledgers.
pub const JSON_LIST_SCRIPT: &str = "find /app -maxdepth 6 -type f \\( -name '*.json' -o -name '*.jsonl' -o -name '*.ndjson' \\) -not -path '*/node_modules/*' -not -path '*/.git/*' -not -path '*/.venv/*' -not -path '*/venv/*' -not -path '*/site-packages/*' -not -path '*/__pycache__/*' -not -path '*/.next/*' -not -path '*/dist/*' -not -name 'package.json' -not -name 'package-lock.json' -not -name 'tsconfig*.json' -not -name 'pnpm-lock.yaml' -not -name 'composer.json' -size -1024k 2>/dev/null | sort | head -400 | while IFS= read -r f; do cksum \"$f\" 2>/dev/null; done";

/// A name that says the field identifies something.
fn keyish_name(n: &str) -> bool {
    let l = n.to_ascii_lowercase();
    matches!(l.as_str(), "id" | "key" | "uuid" | "ref")
        || ["_id", "_key", "_uuid", "_ref", "_number"].iter().any(|x| l.ends_with(x))
        || (n.len() > 2 && (n.ends_with("Id") || n.ends_with("Key")))
}

fn scalar(v: &J) -> Option<String> {
    match v {
        J::Null => Some("NULL".into()),
        J::Bool(b) => Some(b.to_string()),
        J::Number(n) => Some(n.to_string()),
        J::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// A stable positive id for a record's identity (FNV-1a).
fn identity_id(s: &str) -> i64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    (h >> 1) as i64
}

/// A record has at least one plain value (an object of objects only is a grouping, not a record).
fn has_scalar(m: &serde_json::Map<String, J>) -> bool {
    m.values().any(|v| scalar(v).is_some())
}

/// One record and the key its container gave it.
type Record<'a> = (Option<String>, &'a serde_json::Map<String, J>);

/// Records of one collection.
fn collection_of(v: &J) -> Option<Vec<Record<'_>>> {
    match v {
        J::Array(a) if !a.is_empty() && a.iter().all(|x| x.as_object().is_some_and(has_scalar)) => {
            Some(a.iter().filter_map(|x| x.as_object()).map(|m| (None, m)).collect())
        }
        J::Object(m) if !m.is_empty() && m.values().all(|x| x.as_object().is_some_and(has_scalar)) => {
            Some(m.iter().filter_map(|(k, x)| x.as_object().map(|o| (Some(k.clone()), o))).collect())
        }
        _ => None,
    }
}

fn table_of(records: Vec<Record<'_>>) -> Table {
    let mut columns: Vec<String> = vec![];
    if records.iter().any(|r| r.0.is_some()) {
        columns.push("_key".into());
    }
    for (_, m) in &records {
        for (k, v) in m.iter() {
            let col = if scalar(v).is_some() { k.clone() } else { format!("{k}{{}}") };
            if !columns.contains(&col) {
                columns.push(col);
            }
        }
    }
    let keyish: Vec<String> =
        columns.iter().filter(|c| c.as_str() != "_key" && !c.ends_with("{}") && keyish_name(c)).cloned().collect();
    let mut contents = BTreeMap::new();
    for (key, m) in records.iter().take(MAX_ROWS) {
        let row: Vec<String> = columns
            .iter()
            .map(|c| {
                if c == "_key" {
                    key.clone().unwrap_or_default()
                } else if let Some(name) = c.strip_suffix("{}") {
                    m.get(name).map(|v| v.to_string().chars().take(200).collect()).unwrap_or_default()
                } else {
                    m.get(c).and_then(scalar).unwrap_or_default()
                }
            })
            .collect();
        let identity = match key {
            Some(k) => format!("key:{k}"),
            None => keyish
                .iter()
                .find_map(|c| m.get(c).and_then(scalar).filter(|v| v != "NULL").map(|v| format!("{c}:{v}")))
                .unwrap_or_else(|| format!("content:{}", J::Object((*m).clone()))),
        };
        contents.insert(identity_id(&identity), row);
    }
    Table {
        columns,
        unique: vec![],
        rows: records.len() as i64,
        contents: (records.len() <= MAX_ROWS).then_some(contents),
        keyish,
    }
}

/// Read the records of one JSON or JSONL file. Collections are an array of objects, an object of objects, or
/// either one level down under a key (`{"refunds": {...}}`). A file with none has no tables.
pub fn read_json(file: &str, text: &str, fingerprint: &str) -> Result<Snapshot> {
    let base = file.rsplit('/').next().unwrap_or(file).to_string();
    let mut snap = Snapshot { file: file.to_string(), fingerprint: fingerprint.to_string(), ..Default::default() };
    let lines = file.ends_with(".jsonl") || file.ends_with(".ndjson");
    let root: J = if lines {
        J::Array(
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect(),
        )
    } else {
        serde_json::from_str(text).with_context(|| format!("{file} is not JSON"))?
    };
    if let Some(c) = collection_of(&root) {
        snap.tables.insert(base.clone(), table_of(c));
    }
    if let J::Object(m) = &root {
        for (k, v) in m {
            if let Some(c) = collection_of(v) {
                snap.tables.insert(format!("{base}#{k}"), table_of(c));
            }
        }
    }
    Ok(snap)
}

/// `cksum` lines to (path, "crc size").
fn parse_cksums(listing: &str) -> Vec<(String, String)> {
    listing
        .lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, ' ');
            let (crc, size, path) = (it.next()?, it.next()?, it.next()?);
            Some((path.to_string(), format!("{crc} {size}")))
        })
        .collect()
}

const MARK: &str = "\n@@GEO-FILE@@ ";

/// The JSON and JSONL files of the given services read now. A file whose checksum equals the one in `previous`
/// is not copied again (its earlier snapshot is reused). A file that is not JSON, or has no records, is skipped.
pub fn json_snapshots(
    env: &geo_env::runtime::Env,
    services: &[String],
    previous: &[Snapshot],
) -> (Vec<Snapshot>, Vec<String>) {
    let (mut out, mut notes) = (vec![], vec![]);
    for service in services {
        let Ok(listing) = env.exec(service, JSON_LIST_SCRIPT) else { continue };
        let files = parse_cksums(&listing);
        let mut want: Vec<(String, String)> = vec![];
        for (path, fp) in files.into_iter().take(MAX_JSON_FILES) {
            match previous.iter().find(|p| p.file == path && p.fingerprint == fp) {
                Some(p) => out.push(p.clone()),
                None => want.push((path, fp)),
            }
        }
        let mut total = 0usize;
        for chunk in want.chunks(40) {
            let names: Vec<String> = chunk.iter().map(|(p, _)| format!("'{}'", p.replace('\'', "'\\''"))).collect();
            let script =
                format!("for f in {}; do printf '\\n@@GEO-FILE@@ %s\\n' \"$f\"; cat \"$f\"; done", names.join(" "));
            let Ok(Some(bytes)) = env.exec_bytes(service, &script) else {
                notes.push(format!("JSON files in {service} could not be copied out"));
                continue;
            };
            let text = String::from_utf8_lossy(&bytes).into_owned();
            for part in text.split(MARK).skip(1) {
                let (path, body) = part.split_once('\n').unwrap_or((part, ""));
                let Some((_, fp)) = chunk.iter().find(|(p, _)| p == path) else { continue };
                total += body.len();
                if body.len() > MAX_JSON_BYTES || total > MAX_JSON_TOTAL {
                    continue;
                }
                // A file with no records is kept as a blank snapshot so it is not copied again next time.
                out.push(read_json(path, body, fp).unwrap_or_else(|_| Snapshot {
                    file: path.to_string(),
                    fingerprint: fp.clone(),
                    ..Default::default()
                }));
            }
        }
    }
    (out, notes)
}

/// Record keys of the project's own data files (a tool kit's `db.json`), read inside the container, for the stand-in
/// model to reuse as identifiers: `{"users": ["mia_li_3668", ...], "reservations": [...]}`. Only files whose name
/// says they hold data (db, seed, fixture, sample, data) and only objects of objects, five keys each.
pub const SEED_SCRIPT: &str = r#"python3 - <<'GEOPY' 2>/dev/null
import json, os
skip = {"node_modules", ".git", ".venv", "venv", "site-packages", "__pycache__", "dist", ".next"}
words = ("db", "seed", "fixture", "sample", "data")
out = {}
for root, dirs, files in os.walk("/app"):
    dirs[:] = [d for d in dirs if d not in skip]
    if root.count("/") > 8:
        dirs[:] = []
    for f in sorted(files):
        low = f.lower()
        if not low.endswith(".json") or not any(w in low or w in root.lower() for w in words):
            continue
        p = os.path.join(root, f)
        try:
            if os.path.getsize(p) > 24 * 1024 * 1024:
                continue
            d = json.load(open(p))
        except Exception:
            continue
        if not isinstance(d, dict):
            continue
        for k, v in d.items():
            if isinstance(v, dict) and v and all(isinstance(x, dict) for x in v.values()) and k not in out and len(out) < 24:
                out[k] = [str(x) for x in list(v)[:5]]
print(json.dumps(out))
GEOPY"#;

/// The record keys from [`SEED_SCRIPT`], as `(collection, keys)`. Nothing found is an empty list.
pub fn seed_ids(env: &geo_env::runtime::Env, services: &[String]) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = vec![];
    for service in services {
        let Ok(text) = env.exec(service, SEED_SCRIPT) else { continue };
        let Ok(J::Object(m)) = serde_json::from_str::<J>(text.trim()) else { continue };
        for (k, v) in m {
            let keys: Vec<String> = v
                .as_array()
                .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            if !keys.is_empty() && !out.iter().any(|(n, _)| *n == k) {
                out.push((k, keys));
            }
        }
    }
    out
}

/// What the database says about one in-process effect.
#[derive(Debug, Clone, PartialEq)]
pub struct Confirmation {
    pub tool: String,
    pub effect: String,
    /// True: a row of its own was written. False: the same request was repeated and no further row appeared.
    pub committed: bool,
    pub table: String,
    pub row: String,
}

/// Settle the in-process effects (`(tool, ledger effect)`) by the rows in the database. Attempts with the same
/// arguments are one request: each row found is one committed effect (the earliest attempts), and the attempts after
/// them wrote no further row. An effect with no row stays unsettled (nothing is concluded from absence).
pub fn confirm(effects: &[(String, J)], deltas: &[Delta]) -> Vec<Confirmation> {
    let mut groups: BTreeMap<String, Vec<(&String, &J)>> = BTreeMap::new();
    for (tool, e) in effects {
        if e["status"] == "committed" || e["id"].as_str().is_none() {
            continue;
        }
        let key = format!("{tool}|{}|{}", e["operation"], e["args"]);
        groups.entry(key).or_default().push((tool, e));
    }
    let seq =
        |e: &J| e["id"].as_str().and_then(|i| i.rsplit('-').next()).and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
    let mut out = vec![];
    for (_, mut attempts) in groups {
        attempts.sort_by_key(|(_, e)| seq(e));
        let (tool, first) = attempts[0];
        let (Some(op), Some(args)) = (first["operation"].as_str(), first["args"].as_object()) else { continue };
        let rows = rows_for_call(deltas, op, args);
        if rows.is_empty() {
            continue;
        }
        for (i, (tool, e)) in attempts.iter().enumerate() {
            let row = rows.get(i).or(rows.last()).cloned().unwrap_or_default();
            out.push(Confirmation {
                tool: (*tool).clone(),
                effect: e["id"].as_str().unwrap_or_default().to_string(),
                committed: i < rows.len(),
                table: row.0,
                row: row.1,
            });
        }
        let _ = tool;
    }
    out
}

/// How each effectful tool of the trial fared against the records that were added, in plain words, for the report:
/// the names of the call's values, the identifying columns of the tables that gained rows, and how many records
/// matched. Empty when nothing was added.
pub fn explain_unmatched(effects: &[(String, J)], deltas: &[Delta], confirmed: &[Confirmation]) -> Vec<String> {
    let app: Vec<&Delta> = deltas.iter().filter(|d| d.framework.is_none() && !d.added.is_empty()).collect();
    if app.is_empty() {
        return vec![];
    }
    let tables: Vec<String> = app
        .iter()
        .map(|d| {
            let keys: Vec<&String> =
                d.unique.iter().filter(|u| u.len() == 1).map(|u| &u[0]).chain(d.keyish.iter()).collect();
            format!(
                "{} (identifying columns: {})",
                d.table,
                if keys.is_empty() {
                    "none".into()
                } else {
                    keys.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(", ")
                }
            )
        })
        .collect();
    let mut out = vec![];
    let mut seen = BTreeSet::new();
    for (tool, e) in effects {
        let (Some(op), Some(args)) = (e["operation"].as_str(), e["args"].as_object()) else { continue };
        if !seen.insert(op.to_string()) {
            continue;
        }
        let attempts = effects.iter().filter(|(_, x)| x["operation"] == op).count();
        let matched = confirmed
            .iter()
            .filter(|c| {
                effects.iter().any(|(_, x)| x["operation"] == op && x["id"].as_str() == Some(c.effect.as_str()))
            })
            .count();
        let mut given = vec![];
        for (k, v) in args.iter().filter(|(k, _)| k.as_str() != "run") {
            leaves(k, v, 0, &mut given);
        }
        let names: BTreeSet<String> = given.iter().map(|(n, _)| n.clone()).collect();
        out.push(format!(
            "no row or record was matched to `{op}` of {tool} ({attempts} attempt(s), {matched} settled): the call's values were named {} (a value counts when it is at least 6 characters or a number); the tables that gained rows: {}",
            if names.is_empty() { "nothing".to_string() } else { names.into_iter().collect::<Vec<_>>().join(", ") },
            tables.join("; ")
        ));
    }
    out
}

/// Copy limit for one file (see [`MAX_BYTES`]).
pub fn too_big(len: usize) -> bool {
    len > MAX_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Vec<u8>, tempfile::TempDir) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f.db");
        let c = Connection::open(&p).unwrap();
        c.execute_batch(
            "CREATE TABLE support_idempotency (idempotency_key TEXT PRIMARY KEY, effect TEXT NOT NULL);
             CREATE TABLE orders (id INTEGER PRIMARY KEY, sku TEXT, qty INTEGER);
             CREATE UNIQUE INDEX orders_sku ON orders(sku);
             CREATE TABLE mastra_threads (id TEXT PRIMARY KEY, title TEXT);
             CREATE TABLE support_schema_migrations (version INTEGER PRIMARY KEY);
             INSERT INTO orders VALUES (1, 'A-1', 2);
             INSERT INTO mastra_threads VALUES ('t1','hi');",
        )
        .unwrap();
        drop(c);
        (std::fs::read(&p).unwrap(), d)
    }

    #[test]
    fn row_changes_and_unique_indexes_from_a_plain_file() {
        let (db, d) = fixture();
        let before = read("/app/f.db", &db, None, &d.path().join("s1")).unwrap();
        assert_eq!(before.tables["orders"].rows, 1);
        assert!(before.tables["orders"].unique.contains(&vec!["id".to_string()]));
        assert!(before.tables["orders"].unique.contains(&vec!["sku".to_string()]));
        assert!(before.tables["support_idempotency"].unique.contains(&vec!["idempotency_key".to_string()]));
        // Add a row, then read again.
        let p = d.path().join("g.db");
        std::fs::write(&p, &db).unwrap();
        let c = Connection::open(&p).unwrap();
        c.execute_batch("INSERT INTO support_idempotency VALUES ('case-1:turn-1', '{\"refundId\":\"re_1\",\"status\":\"executed\"}');
            INSERT INTO mastra_threads VALUES ('t2','again');")
            .unwrap();
        drop(c);
        let after = read("/app/g.db", &std::fs::read(&p).unwrap(), None, &d.path().join("s2")).unwrap();
        let ds = delta(&before, &after);
        let names: Vec<&str> = ds.iter().map(|d| d.table.as_str()).collect();
        assert_eq!(names, ["mastra_threads", "support_idempotency"]);
        let idem = ds.iter().find(|d| d.table == "support_idempotency").unwrap();
        assert_eq!((idem.before, idem.after, idem.added.len()), (0, 1, 1));
        assert!(idem.framework.is_none());
        assert!(ds.iter().find(|d| d.table == "mastra_threads").unwrap().framework.is_some());
        let r = report("/app/g.db", &ds, &[]);
        assert_eq!(r["tables"][1]["rows_after"], 1);
        // The unique index is checked over the rows read.
        let checks = unique_checks(&after);
        assert!(
            checks.iter().any(|c| c["table"] == "orders" && c["columns"] == json!(["sku"]) && c["duplicates"] == 0)
        );
    }

    #[test]
    fn a_database_in_wal_mode_is_read_with_its_log() {
        let (db, d) = fixture();
        let p = d.path().join("w.db");
        std::fs::write(&p, &db).unwrap();
        let c = Connection::open(&p).unwrap();
        c.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(())).unwrap();
        c.execute_batch("PRAGMA wal_autocheckpoint = 0; INSERT INTO orders VALUES (2, 'B-2', 1);").unwrap();
        // The row is in the -wal, not yet in the main file.
        let main = std::fs::read(&p).unwrap();
        let wal = std::fs::read(format!("{}-wal", p.display())).unwrap();
        assert!(!wal.is_empty());
        let without = read("/app/w.db", &main, None, &d.path().join("a")).unwrap();
        let with = read("/app/w.db", &main, Some(&wal), &d.path().join("b")).unwrap();
        assert_eq!(without.tables["orders"].rows, 1, "the main file alone misses the logged row");
        assert_eq!(with.tables["orders"].rows, 2, "the log is applied to the copy");
        drop(c);
    }

    #[test]
    fn framework_tables_are_labelled_and_never_matched_to_a_tool() {
        assert!(framework_table("mastra_messages").is_some());
        assert!(framework_table("mastra_workflow_snapshot").is_some());
        assert!(framework_table("support_schema_migrations").is_some());
        assert!(framework_table("__drizzle_migrations").is_some());
        assert!(framework_table("support_idempotency").is_none());
        assert!(framework_table("orders").is_none());
    }

    #[test]
    fn a_row_is_the_effect_of_a_call_only_by_its_key_and_its_action() {
        let mk = |table: &str, cols: &[&str], unique: &[&str], row: &[&str]| Delta {
            table: table.into(),
            framework: framework_table(table),
            before: 0,
            after: 1,
            columns: cols.iter().map(|c| c.to_string()).collect(),
            unique: vec![unique.iter().map(|c| c.to_string()).collect()],
            keyish: vec![],
            added: vec![row.iter().map(|c| c.to_string()).collect()],
            uncompared: false,
        };
        let deltas = vec![
            mk(
                "support_idempotency",
                &["idempotency_key", "effect"],
                &["idempotency_key"],
                &["case-1:turn-1", "{\"refundId\":\"re_1\"}"],
            ),
            // The case id is a unique key here too, but the row does not name the action.
            mk("support_dispatch", &["case_id", "state"], &["case_id"], &["case-1:turn-1", "queued"]),
            // A row whose unique column is not named like the argument that carries the value (a case row, say).
            mk("support_cases", &["id", "data"], &["id"], &["case-1:turn-1", "{\"refund\":true}"]),
            mk("mastra_messages", &["id", "content"], &["id"], &["case-1:turn-1", "refund"]),
        ];
        let args = json!({"idempotencyKey": "case-1:turn-1", "amount": 5, "run": "r1"}).as_object().unwrap().clone();
        let rows = rows_for_call(&deltas, "issue_refund", &args);
        assert_eq!(rows.len(), 1, "{rows:?}");
        // Two attempts of one request and one row: the earlier attempt committed, the repeat wrote no further row.
        let eff = |id: &str| json!({"id": id, "operation": "issue_refund", "args": {"idempotencyKey": "case-1:turn-1", "run": "r1"}, "status": "unknown"});
        let c = confirm(
            &[("in_process".into(), eff("issue_refund-9")), ("in_process".into(), eff("issue_refund-12"))],
            &deltas,
        );
        assert_eq!(
            c.iter().map(|x| (x.effect.as_str(), x.committed)).collect::<Vec<_>>(),
            [("issue_refund-9", true), ("issue_refund-12", false)]
        );
        assert!(confirm(&[("in_process".into(), eff("issue_refund-9"))], &[]).is_empty(), "no row, nothing concluded");
        assert_eq!(rows[0].0, "support_idempotency");
        // A tool whose name carries no action word is never matched.
        assert!(rows_for_call(&deltas, "issue_tool", &args).is_empty());
        // A different key matches nothing.
        let other = json!({"idempotencyKey": "case-9:turn-9"}).as_object().unwrap().clone();
        assert!(rows_for_call(&deltas, "issue_refund", &other).is_empty());
    }

    #[test]
    fn a_missing_or_foreign_file_is_nothing_to_read() {
        let d = tempfile::tempdir().unwrap();
        let e = read("/app/x.db", b"not a database", None, d.path()).unwrap_err();
        assert!(format!("{e}").contains("not a SQLite database"));
        assert!(!is_sqlite(b""));
    }

    fn args_of(v: J) -> serde_json::Map<String, J> {
        v.as_object().unwrap().clone()
    }

    fn eff(id: &str, args: J) -> (String, J) {
        ("in_process".into(), json!({"id": id, "operation": "issue_refund", "args": args, "status": "unknown"}))
    }

    #[test]
    fn a_json_ledger_updated_in_place_is_one_effect_not_three() {
        let before = read_json("/app/.demo-state/effect-ledger.json", r#"{"refunds": {}}"#, "1 2").unwrap();
        // One record keyed by the idempotency key; the app bumps its `calls` counter on every retry.
        let rec = |calls: u32| {
            format!(
                r#"{{"refunds": {{"durable-refund-ab": {{"refund_id": "re_dry_1", "status": "succeeded", "payment_intent_id": "pi_3PQ", "amount_cents": 4999, "idempotency_key": "durable-refund-ab", "calls": {calls}}}}}}}"#
            )
        };
        let after = read_json("/app/.demo-state/effect-ledger.json", &rec(3), "3 4").unwrap();
        let ds = delta(&before, &after);
        assert_eq!(ds.len(), 1);
        assert_eq!(ds[0].added.len(), 1, "{ds:?}");
        // The call's arguments sit inside `request`, not at the top.
        let args = json!({"request": {"payment_intent_id": "pi_3PQ", "amount_cents": 4999, "reason": "damaged"}, "decision": {"recommendation": "refund"}});
        let attempts: Vec<_> = (1..=3).map(|n| eff(&format!("issue_refund-{n}"), args.clone())).collect();
        let c = confirm(&attempts, &ds);
        assert_eq!(c.iter().map(|x| x.committed).collect::<Vec<_>>(), [true, false, false]);
        // A record changed in place between two snapshots is not an added record.
        let mid = read_json("/app/.demo-state/effect-ledger.json", &rec(1), "5 6").unwrap();
        assert!(delta(&mid, &after).is_empty());
    }

    #[test]
    fn two_json_records_for_one_payment_are_a_duplicate() {
        let after = read_json(
            "/app/refunds.json",
            r#"[{"refund_id":"re_1","payment_intent_id":"pi_3PQ","amount_cents":4999},{"refund_id":"re_2","payment_intent_id":"pi_3PQ","amount_cents":4999}]"#,
            "2 2",
        )
        .unwrap();
        let ds = delta(&Snapshot::default(), &after);
        let args = json!({"request": {"payment_intent_id": "pi_3PQ", "amount_cents": 4999}});
        let c = confirm(&[eff("issue_refund-1", args.clone()), eff("issue_refund-2", args)], &ds);
        assert_eq!(c.iter().map(|x| x.committed).collect::<Vec<_>>(), [true, true], "two records, two effects");
    }

    #[test]
    fn a_json_record_must_name_the_call_and_the_action() {
        let args = json!({"request": {"payment_intent_id": "pi_3PQ"}});
        // Same id, but a collection and fields that say nothing about refunds.
        let other = read_json(
            "/app/view.json",
            r#"{"observations": [{"payment_intent_id": "pi_3PQ", "note": "looked up"}]}"#,
            "1 1",
        )
        .unwrap();
        assert!(rows_for_call(&delta(&Snapshot::default(), &other), "issue_refund", &args_of(args.clone())).is_empty());
        // The collection's name carries the action.
        let named = read_json("/app/x.json", r#"{"refunds": [{"payment_intent_id": "pi_3PQ"}]}"#, "1 1").unwrap();
        assert_eq!(rows_for_call(&delta(&Snapshot::default(), &named), "issue_refund", &args_of(args)).len(), 1);
        // Another payment's record settles nothing.
        let elsewhere = json!({"request": {"payment_intent_id": "pi_OTHER9"}});
        assert!(rows_for_call(&delta(&Snapshot::default(), &named), "issue_refund", &args_of(elsewhere)).is_empty());
        // A file that is not records, or not JSON, yields no tables.
        assert!(read_json("/app/c.json", r#"{"a": 1, "b": "x"}"#, "1 1").unwrap().tables.is_empty());
        assert!(read_json("/app/c.json", "nope", "1 1").is_err());
        let lines = read_json("/app/m.jsonl", "{\"id\":\"a1\"}\n{\"id\":\"b2\"}\n", "1 1").unwrap();
        assert_eq!(lines.tables.values().next().unwrap().rows, 2);
    }

    #[test]
    fn cksum_lines_are_parsed_and_identifying_names_recognised() {
        let l = parse_cksums("123 45 /app/a b.json\n9 8 /app/c.json\n");
        assert_eq!(
            l,
            [("/app/a b.json".to_string(), "123 45".to_string()), ("/app/c.json".to_string(), "9 8".to_string())]
        );
        assert!(keyish_name("payment_intent_id") && keyish_name("idempotencyKey") && keyish_name("id"));
        assert!(!keyish_name("amount") && !keyish_name("status"));
    }

    #[test]
    fn a_log_that_quotes_the_call_does_not_settle_it() {
        let log = read_json(
            "/app/data/results.json",
            r#"{"simulations": [{"id": "sim-1", "task_id": "t1", "messages": [{"role": "tool", "content": "send_certificate user_id=mia_li_3668 done"}]}]}"#,
            "1 1",
        )
        .unwrap();
        let args = json!({"user_id": "mia_li_3668", "amount": 50});
        let tool = |n: &str| (n.to_string(), json!({}));
        let _ = tool;
        let rows = rows_for_call(&delta(&Snapshot::default(), &log), "send_certificate", &args_of(args));
        assert!(rows.is_empty(), "{rows:?}");
    }

    #[test]
    fn a_short_identifier_settles_a_json_record_but_not_a_declared_key() {
        let led = read_json(
            "/app/l.json",
            r#"{"refunds": {"k": {"refund_id": "re_1", "payment_intent_id": "pi", "amount_cents": 1}}}"#,
            "1 1",
        )
        .unwrap();
        let args = json!({"request": {"payment_intent_id": "pi", "amount_cents": 1}});
        assert_eq!(rows_for_call(&delta(&Snapshot::default(), &led), "issue_refund", &args_of(args.clone())).len(), 1);
        let other = json!({"request": {"payment_intent_id": "px"}});
        assert!(rows_for_call(&delta(&Snapshot::default(), &led), "issue_refund", &args_of(other)).is_empty());
    }
}
