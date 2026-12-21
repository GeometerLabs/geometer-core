//! The HTTP gateway: sits on the network aliases an application uses for a
//! tool or model endpoint (e.g. `payments.example`) and forwards to the
//! controlled double or recorded model. It reports each call as an attempt
//! (dispatched), then its outcome (completed, or unknown when the reply
//! never reached the caller), with redacted arguments.
//!
//! Model endpoints can be recorded (forward and keep a tape) or replayed
//! (answer from the tape only). Replay matches by request digest and
//! occurrence; an unmatched or incompletely recorded request is a reported
//! divergence and is never forwarded anywhere.

use crate::control::{Controller, Emitter, Faults, Permit, Traits};
use crate::http::{
    self, Relayed, Request, Response, header, json_response, read_request, read_request_max, relay_response,
    write_response,
};
use geo_contracts::json::{parse, to_canonical};
use geo_contracts::redact::{is_secret_key, looks_like_credential};
use geo_contracts::*;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::io::{BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    /// A tool: forward to the double, observe calls.
    Tool,
    /// A model: forward to `upstream` and keep a tape.
    Record,
    /// A model: answer only from the tape.
    Replay,
}

#[derive(Clone, Debug)]
pub struct Route {
    pub method: String,
    pub path: String,
    pub operation: String,
}

pub struct Config {
    pub listen: String,
    pub admin: String,
    pub upstream: Option<String>,
    pub service: String,
    pub mode: Mode,
    /// `METHOD /path -> operation`; `POST /mcp -> mcp` marks an MCP
    /// endpoint and `MCP <tool> -> operation` maps MCP tool names.
    pub routes: Vec<Route>,
    /// Per-call rules decided before dispatch (sandbox Guard prototype).
    pub guard: Vec<RuleVersion>,
    /// "shadow": record would-be decisions and forward; "enforce": deny.
    pub guard_mode: String,
}

/// A client connection the gateway serves: plain TCP, or TLS terminated here
/// (R11, ADR-0022). `close` ends it the way the fault paths need (nothing more
/// is delivered); the hooks let a TLS connection report a client that left
/// without asking for anything.
pub trait Stream: Read + Write {
    fn close(&mut self);
    fn served_request(&mut self) {}
    fn finished(&mut self, _requests: u64) {}
}

impl Stream for TcpStream {
    fn close(&mut self) {
        let _ = self.shutdown(Shutdown::Both);
    }
}

impl Stream for crate::tls::TlsStream {
    fn close(&mut self) {
        self.finish();
    }
    fn served_request(&mut self) {
        self.note_request();
    }
    fn finished(&mut self, requests: u64) {
        if requests == 0 {
            self.note_no_request();
        }
    }
}

/// A classified tool request.
struct Call {
    name: String,
    operation: Option<String>,
    args: BTreeMap<String, Value>,
    /// Query parameters (footprint keys of lookups; not reported as arguments).
    query: BTreeMap<String, Value>,
    rpc_id: Option<String>,
    method: Option<String>,
    cancels: Option<String>,
}

/// Request header that makes the recording double commit a strict prefix of a
/// multi-part call (set by the gateway for a permitted `+partial` only; any
/// caller-supplied value is removed).
pub const PARTIAL_HEADER: &str = "x-geo-partial";
/// Request header stamped by a pass-through hop (such as Guard with `stamp_actor_header = true`,
/// ADR-0052 Slice 16a) carrying the authenticated agent id. Believed ONLY when the request arrives
/// from a registered hop peer address.
pub const ACTOR_HEADER: &str = "x-geo-actor";

/// In-process tools (ADR-0042): the route marker (`INPROCESS * -> 1`) that makes this gateway the
/// tool world of an agent's own functions, reached by Geometer's hook inside the agent's process.
pub const INPROCESS_ROUTE: &str = "INPROCESS";
/// Response header telling the in-process hook which fault alternative the host permitted: the hook
/// enacts it (`lost-request`: fail before the tool runs; `lost-reply`: run it, then fail as a timeout).
/// The hook is Geometer's code, so the reply is delivered to it; what is lost is the tool's reply to the agent.
pub const INPROCESS_FAULT_HEADER: &str = "x-geo-inprocess-fault";
/// Paths the in-process hook reports on (hello, outcome): passed to the double unheld, as observation-channel activity.
pub const INPROCESS_REPORTS: &str = "/__geo/inprocess/";

/// A held call's decision material (controlled mode).
struct Point {
    op: String,
    footprints: Vec<Footprint>,
    effectful: bool,
    /// Declared by the operation: multi-part (a strict prefix can commit), acknowledgment.
    traits: Traits,
}

/// One recorded model exchange.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TapeEntry {
    /// Digest of the canonical request body.
    pub key: String,
    /// Occurrence of this key within the trial (from 1).
    pub occurrence: u64,
    pub path: String,
    pub request: J,
    pub status: u16,
    pub content_type: String,
    /// Decoded response body as text (JSON or an SSE stream).
    pub body: String,
    /// The provider delivered the whole response.
    pub complete: bool,
}

#[derive(Default)]
struct TapeState {
    entries: Vec<TapeEntry>,
    /// Precomputed normalized request key per entry (for D64 dynamic-field fallback replay).
    norm_keys: Vec<String>,
    seen: BTreeMap<String, u64>,
    seen_normalized: BTreeMap<String, u64>,
    normalized_matches: u64,
    generation: u64,
}

pub struct Gateway {
    cfg: Config,
    emitter: Arc<Emitter>,
    trial: Arc<Mutex<(Id, u64)>>,
    faults: Arc<Faults>,
    tape: Mutex<TapeState>,
    conns: AtomicU64,
    /// JSON-RPC request id -> attempt id (to link cancellations).
    rpc: Mutex<BTreeMap<String, (Id, String)>>,
    /// Controlled mode: tool calls are held until the host permits them.
    ctl: Option<Arc<Controller>>,
    /// Operation -> (access, entity key fields), from `FOOTPRINT <op>` routes.
    footprints: BTreeMap<String, (Access, Vec<String>)>,
    /// TLS termination for this gateway's listener (R11): set once, before `run`.
    tls: OnceLock<Arc<crate::tls::Acceptor>>,
    /// The tool world of an agent's in-process tools (ADR-0042).
    inprocess: bool,
    /// A model recorded over https: the client configuration (its roots are the caller's) and the upstream's
    /// `host[:port]`, which names the server in the handshake and replaces `Host` on the forwarded request.
    upstream_tls: OnceLock<(Arc<rustls::ClientConfig>, String)>,
}

/// A connection to an upstream, plain or TLS.
trait Duplex: Read + Write {}
impl<T: Read + Write> Duplex for T {}

fn id(s: String) -> Id {
    Id::new(s).expect("gateway ids are well-formed")
}

/// Canonical request key: whitespace and key order do not matter.
pub fn request_key(body: &[u8]) -> String {
    match parse(body) {
        Ok(j) => Digest::of(&to_canonical(&j)).to_string(),
        Err(_) => Digest::of(body).to_string(),
    }
}

/// Mask volatile fields inside a string (D64 dynamic-field tape normalization):
/// - ISO-8601 timestamps (`2026-12-13T15:35:44Z`, `2026-12-13T15:35:44.123+02:00`, `2026-12-13 15:35:44Z`)
/// - UUID strings (v4/v7 standard 8-4-4-4-12 hex)
/// - Volatile `req_` and `trace_` identifiers (e.g. `req_abc123def`, `trace_9f413b9f`)
pub fn mask_volatile_str(s: &str) -> String {
    let b = s.as_bytes();
    let len = b.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    fn is_hex(c: u8) -> bool {
        c.is_ascii_hexdigit()
    }
    fn is_word(c: u8) -> bool {
        c.is_ascii_alphanumeric() || c == b'_'
    }
    fn is_id_char(c: u8) -> bool {
        c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
    }

    while i < len {
        // 1. ISO-8601 timestamp: YYYY-MM-DD[T ]HH:MM:SS(.frac)?(Z|z|[+-]HH:?MM)?
        if i + 19 <= len
            && b[i..i + 4].iter().all(u8::is_ascii_digit)
            && b[i + 4] == b'-'
            && b[i + 5..i + 7].iter().all(u8::is_ascii_digit)
            && b[i + 7] == b'-'
            && b[i + 8..i + 10].iter().all(u8::is_ascii_digit)
            && (b[i + 10] == b'T' || b[i + 10] == b't' || b[i + 10] == b' ')
            && b[i + 11..i + 13].iter().all(u8::is_ascii_digit)
            && b[i + 13] == b':'
            && b[i + 14..i + 16].iter().all(u8::is_ascii_digit)
            && b[i + 16] == b':'
            && b[i + 17..i + 19].iter().all(u8::is_ascii_digit)
            && (i == 0 || !b[i - 1].is_ascii_digit())
        {
            let year: u16 = std::str::from_utf8(&b[i..i + 4]).ok().and_then(|x| x.parse().ok()).unwrap_or(0);
            let month: u8 = std::str::from_utf8(&b[i + 5..i + 7]).ok().and_then(|x| x.parse().ok()).unwrap_or(0);
            let day: u8 = std::str::from_utf8(&b[i + 8..i + 10]).ok().and_then(|x| x.parse().ok()).unwrap_or(0);
            let hour: u8 = std::str::from_utf8(&b[i + 11..i + 13]).ok().and_then(|x| x.parse().ok()).unwrap_or(99);
            let min: u8 = std::str::from_utf8(&b[i + 14..i + 16]).ok().and_then(|x| x.parse().ok()).unwrap_or(99);
            let sec: u8 = std::str::from_utf8(&b[i + 17..i + 19]).ok().and_then(|x| x.parse().ok()).unwrap_or(99);
            if (1900..=2999).contains(&year)
                && (1..=12).contains(&month)
                && (1..=31).contains(&day)
                && hour <= 23
                && min <= 59
                && sec <= 60
            {
                let mut end = i + 19;
                if end < len && b[end] == b'.' {
                    let frac_start = end + 1;
                    let mut f = frac_start;
                    while f < len && b[f].is_ascii_digit() {
                        f += 1;
                    }
                    if f > frac_start {
                        end = f;
                    }
                }
                if end < len && (b[end] == b'Z' || b[end] == b'z') {
                    end += 1;
                } else if end + 6 <= len
                    && (b[end] == b'+' || b[end] == b'-')
                    && b[end + 1..end + 3].iter().all(u8::is_ascii_digit)
                    && b[end + 3] == b':'
                    && b[end + 4..end + 6].iter().all(u8::is_ascii_digit)
                {
                    end += 6;
                } else if end + 5 <= len
                    && (b[end] == b'+' || b[end] == b'-')
                    && b[end + 1..end + 5].iter().all(u8::is_ascii_digit)
                {
                    end += 5;
                }
                out.push_str("<TIMESTAMP>");
                i = end;
                continue;
            }
        }

        // 2. UUID (8-4-4-4-12 hex, including v4/v7) bounded by non-hex characters.
        if i + 36 <= len
            && (i == 0 || !is_hex(b[i - 1]))
            && (i + 36 == len || !is_hex(b[i + 36]))
            && b[i + 8] == b'-'
            && b[i + 13] == b'-'
            && b[i + 18] == b'-'
            && b[i + 23] == b'-'
            && b[i..i + 8].iter().all(|c| is_hex(*c))
            && b[i + 9..i + 13].iter().all(|c| is_hex(*c))
            && b[i + 14..i + 18].iter().all(|c| is_hex(*c))
            && b[i + 19..i + 23].iter().all(|c| is_hex(*c))
            && b[i + 24..i + 36].iter().all(|c| is_hex(*c))
        {
            out.push_str("<UUID>");
            i += 36;
            continue;
        }

        // 3. Volatile `req_<id>` or `trace_<id>` (at least 6 identifier chars after prefix).
        if i == 0 || !is_word(b[i - 1]) {
            if b[i..].starts_with(b"req_") {
                let mut end = i + 4;
                while end < len && is_id_char(b[end]) {
                    end += 1;
                }
                if end - (i + 4) >= 6 {
                    out.push_str("<REQ_ID>");
                    i = end;
                    continue;
                }
            } else if b[i..].starts_with(b"trace_") {
                let mut end = i + 6;
                while end < len && is_id_char(b[end]) {
                    end += 1;
                }
                if end - (i + 6) >= 6 {
                    out.push_str("<TRACE_ID>");
                    i = end;
                    continue;
                }
            }
        }

        // Advance one UTF-8 character.
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Recursively mask volatile strings inside a JSON value for normalized tape matching (D64).
pub fn normalize_json(v: &J) -> J {
    match v {
        J::String(s) => J::String(mask_volatile_str(s)),
        J::Array(a) => J::Array(a.iter().map(normalize_json).collect()),
        J::Object(m) => J::Object(m.iter().map(|(k, x)| (k.clone(), normalize_json(x))).collect()),
        other => other.clone(),
    }
}

/// Canonical digest of a request body after masking volatile fields (ISO-8601 timestamps,
/// UUIDs, `req_`/`trace_` IDs).
pub fn normalized_request_key(body: &[u8]) -> String {
    match serde_json::from_slice::<J>(body) {
        Ok(v) => {
            let norm = normalize_json(&v);
            request_key(&serde_json::to_vec(&norm).unwrap_or_default())
        }
        Err(_) => {
            let text = String::from_utf8_lossy(body);
            Digest::of(mask_volatile_str(&text).as_bytes()).to_string()
        }
    }
}

/// Match a replay request against `entries`: exact canonical digest first, falling back to
/// normalized matching (volatile timestamps/UUIDs/`req_`/`trace_` IDs masked) when exact digest
/// differs. Returns `(entry, matched_via_normalization)`.
pub fn match_tape_entry<'a>(
    entries: &'a [TapeEntry],
    norm_keys: &[String],
    req_body: &[u8],
    seen_exact: &mut BTreeMap<String, u64>,
    seen_norm: &mut BTreeMap<String, u64>,
) -> Option<(&'a TapeEntry, bool)> {
    let key = request_key(req_body);
    let occ = {
        let c = seen_exact.entry(key.clone()).or_insert(0);
        *c += 1;
        *c
    };
    if let Some(e) = entries.iter().find(|e| e.key == key && e.occurrence == occ) {
        return Some((e, false));
    }
    let norm_key = normalized_request_key(req_body);
    let norm_occ = {
        let c = seen_norm.entry(norm_key.clone()).or_insert(0);
        *c += 1;
        *c
    };
    let mut seen_here = 0u64;
    for (idx, e) in entries.iter().enumerate() {
        let entry_norm = norm_keys
            .get(idx)
            .cloned()
            .unwrap_or_else(|| normalized_request_key(&serde_json::to_vec(&e.request).unwrap_or_default()));
        if entry_norm == norm_key {
            seen_here += 1;
            if seen_here == norm_occ {
                return Some((e, true));
            }
        }
    }
    None
}

/// Redact secret-named fields and credential-shaped strings in a payload.
pub fn redact_value(v: &Value) -> Value {
    match v {
        Value::Map(m) => Value::Map(
            m.iter()
                .map(|(k, x)| {
                    if is_secret_key(k) {
                        (k.clone(), Value::Str("${redacted}".into()))
                    } else {
                        (k.clone(), redact_value(x))
                    }
                })
                .collect(),
        ),
        Value::List(xs) => Value::List(xs.iter().map(redact_value).collect()),
        Value::Str(s) if looks_like_credential(s) => Value::Str("${redacted}".into()),
        other => other.clone(),
    }
}

fn body_value(body: &[u8]) -> Option<Value> {
    parse(body).ok().map(|j| redact_value(&Value::from_plain_json(&j)))
}

/// `FOOTPRINT <operation>` routes: `read|write[:field,field...]`. The fields
/// form the entity key of the tool namespace (one key shape per tool);
/// without them the scope is unknown.
fn footprint_specs(routes: &[Route]) -> BTreeMap<String, (Access, Vec<String>)> {
    routes
        .iter()
        .filter(|r| r.method == "FOOTPRINT")
        .filter_map(|r| {
            let (access, fields) = r.operation.split_once(':').unwrap_or((r.operation.as_str(), ""));
            let access = match access {
                "read" => Access::Read,
                "write" => Access::Write,
                _ => return None,
            };
            let fields = fields.split(',').map(str::trim).filter(|f| !f.is_empty()).map(String::from).collect();
            Some((r.path.clone(), (access, fields)))
        })
        .collect()
}

/// Query parameters of a request path (percent-decoded; `+` is a space).
fn query_params(path: &str) -> BTreeMap<String, Value> {
    let Some((_, q)) = path.split_once('?') else { return BTreeMap::new() };
    let decode = |s: &str| {
        let b = s.replace('+', " ").into_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%'
                && i + 2 < b.len()
                && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
            {
                out.push(v);
                i += 3;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    };
    q.split('&')
        .filter(|kv| !kv.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (decode(k), Value::Str(decode(v)))
        })
        .collect()
}

/// An operation name usable inside an alternative id (no `/`, spaces or `?`).
fn id_safe(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || "._:@+-".contains(c) { c } else { '_' }).collect()
}

/// What a settled call touched, as the gateway saw it: the declared
/// footprints, as reads when the provider made no effect (an error, a
/// replayed idempotency key, an MCP tool error).
fn observed(declared: &[Footprint], rel: &Relayed, mcp: bool) -> Vec<Footprint> {
    let replayed = header(&rel.headers, "idempotent-replayed").is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let tool_error = mcp
        && serde_json::from_slice::<J>(&rel.body)
            .ok()
            .is_some_and(|j| j["result"]["isError"] == true || !j["error"].is_null());
    let effect = (200..300).contains(&rel.status) && !replayed && !tool_error;
    declared.iter().map(|f| Footprint { access: if effect { f.access } else { Access::Read }, ..f.clone() }).collect()
}

impl Gateway {
    pub fn new(cfg: Config, emitter: Arc<Emitter>, trial: Arc<Mutex<(Id, u64)>>, faults: Arc<Faults>) -> Arc<Self> {
        Self::build(cfg, emitter, trial, faults, None)
    }

    /// A tool gateway in controlled mode: every tool call (REST, or an MCP
    /// `tools/call`) is held and offered through `ctl` before dispatch; MCP
    /// session messages and model calls pass through.
    pub fn controlled(
        cfg: Config,
        emitter: Arc<Emitter>,
        trial: Arc<Mutex<(Id, u64)>>,
        faults: Arc<Faults>,
        ctl: Arc<Controller>,
    ) -> Arc<Self> {
        Self::build(cfg, emitter, trial, faults, Some(ctl))
    }

    fn build(
        cfg: Config,
        emitter: Arc<Emitter>,
        trial: Arc<Mutex<(Id, u64)>>,
        faults: Arc<Faults>,
        ctl: Option<Arc<Controller>>,
    ) -> Arc<Self> {
        let footprints = footprint_specs(&cfg.routes);
        let inprocess = cfg.routes.iter().any(|r| r.method == INPROCESS_ROUTE);
        Arc::new(Gateway {
            cfg,
            emitter,
            trial,
            faults,
            tape: Mutex::new(TapeState::default()),
            conns: AtomicU64::new(0),
            rpc: Mutex::new(BTreeMap::new()),
            ctl,
            footprints,
            tls: OnceLock::new(),
            inprocess,
            upstream_tls: OnceLock::new(),
        })
    }

    /// Register a pass-through hop address (such as Guard, ADR-0052 Slice 16a).
    pub fn add_hop(&self, name: &str, peer: &str) {
        if let Some(ctl) = &self.ctl {
            ctl.register_hop(name, peer);
        }
    }

    /// Terminate TLS on this gateway's listener (R11, ADR-0022): the same
    /// observation, faults and doubles behind an `https://` name.
    pub fn set_tls(&self, acceptor: Arc<crate::tls::Acceptor>) {
        let _ = self.tls.set(acceptor);
    }

    /// Reach the model upstream over TLS (record mode): `authority` is `host[:port]` of the provider. The caller's
    /// `config` decides which certificates are trusted. The request's headers (the person's key among them) are
    /// forwarded as they came and are never kept; only the request body and the reply go on the tape.
    pub fn set_upstream_tls(&self, config: Arc<rustls::ClientConfig>, authority: String) {
        let _ = self.upstream_tls.set((config, authority));
    }

    fn connect_upstream(&self, up: &str) -> std::io::Result<Box<dyn Duplex>> {
        let s = TcpStream::connect(up)?;
        let Some((config, authority)) = self.upstream_tls.get() else { return Ok(Box::new(s)) };
        let name = authority
            .rsplit_once(':')
            .filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit()))
            .map_or(authority.as_str(), |(h, _)| h);
        let name = rustls::pki_types::ServerName::try_from(name.to_string())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("upstream name {name}: {e}")))?;
        let conn = rustls::ClientConnection::new(config.clone(), name).map_err(std::io::Error::other)?;
        Ok(Box::new(rustls::StreamOwned::new(conn, s)))
    }

    pub fn run(self: &Arc<Self>) -> std::io::Result<()> {
        let admin = TcpListener::bind(&self.cfg.admin)?;
        let me = self.clone();
        std::thread::spawn(move || {
            for c in admin.incoming().flatten() {
                me.admin(c);
            }
        });
        let listener = TcpListener::bind(&self.cfg.listen)?;
        for c in listener.incoming() {
            let Ok(c) = c else { continue };
            let conn = self.conns.fetch_add(1, Ordering::Relaxed) + 1;
            let me = self.clone();
            match self.tls.get().cloned() {
                None => {
                    let peer = c.peer_addr().map(|a| a.ip().to_string()).unwrap_or_default();
                    std::thread::spawn(move || me.session(c, peer, conn));
                }
                Some(acceptor) => {
                    std::thread::spawn(move || {
                        // A refused client is counted in the acceptor's report (`/__geo/tls`).
                        let peer = c.peer_addr().map(|a| a.ip().to_string()).unwrap_or_default();
                        if let Ok(s) = acceptor.accept(c) {
                            me.session(s, peer, conn);
                        }
                    });
                }
            }
        }
        Ok(())
    }

    fn context(&self) -> ExecutionContext {
        crate::control::test_context(&self.trial.lock().unwrap())
    }

    /// A new trial generation restarts the model replay cursor and, when
    /// recording, the tape.
    fn sync_generation(&self) {
        let g = self.trial.lock().unwrap().1;
        let mut t = self.tape.lock().unwrap();
        if t.generation != g {
            t.seen.clear();
            t.seen_normalized.clear();
            t.normalized_matches = 0;
            if self.cfg.mode == Mode::Record {
                t.entries.clear();
                t.norm_keys.clear();
            }
            t.generation = g;
        }
    }

    fn admin(&self, c: TcpStream) {
        let Ok(mut w) = c.try_clone() else { return };
        let mut r = BufReader::new(c);
        // A tape put back for replay can be far larger than any one request the agent sends.
        while let Ok(Some(req)) = read_request_max(&mut r, http::MAX_TAPE_BODY) {
            let resp = match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/__geo/tls") => match self.tls.get() {
                    Some(a) => json_response(200, &a.report.json()),
                    None => json_response(404, &json!({"error": "this gateway does not terminate TLS"})),
                },
                ("GET", "/__geo/tape") => {
                    let t = self.tape.lock().unwrap();
                    let lines: String = t.entries.iter().map(|e| serde_json::to_string(e).unwrap() + "\n").collect();
                    Response { status: 200, headers: vec![], body: lines.into_bytes() }
                }
                ("GET", "/__geo/replay_stats") => {
                    let t = self.tape.lock().unwrap();
                    json_response(200, &json!({"normalized_matches": t.normalized_matches}))
                }
                ("PUT", "/__geo/tape") => {
                    let text = String::from_utf8_lossy(&req.body).into_owned();
                    let parsed: Result<Vec<TapeEntry>, _> =
                        text.lines().filter(|l| !l.trim().is_empty()).map(serde_json::from_str).collect();
                    match parsed {
                        Ok(entries) => {
                            let norm_keys: Vec<String> = entries
                                .iter()
                                .map(|e| normalized_request_key(&serde_json::to_vec(&e.request).unwrap_or_default()))
                                .collect();
                            let mut t = self.tape.lock().unwrap();
                            t.entries = entries;
                            t.norm_keys = norm_keys;
                            t.seen.clear();
                            t.seen_normalized.clear();
                            t.normalized_matches = 0;
                            json_response(200, &json!({"entries": t.entries.len()}))
                        }
                        Err(e) => json_response(400, &json!({"error": e.to_string()})),
                    }
                }
                _ => json_response(404, &json!({"error": "no route"})),
            };
            if write_response(&mut w, &resp).is_err() {
                return;
            }
        }
    }

    fn operation(&self, req: &Request) -> Option<String> {
        // Hook (stream D, recording double): templated routes (`/repos/{owner}/...`)
        // resolve with the double's own matcher, so the gateway names the operation
        // the double records; literal routes keep the exact-or-prefix rule.
        crate::double::resolve(
            self.cfg.routes.iter().map(|r| (r.method.as_str(), r.path.as_str(), r.operation.as_str())),
            &req.method,
            &req.path,
        )
    }

    fn observation(&self, oid: Id, phase: Phase, name: String, conn: u64, attempt: &Id) -> Observation {
        Observation {
            id: oid,
            context: self.context(),
            seq: 0,
            phase,
            source: id(format!("http-gateway.{}", self.cfg.service)),
            actor: Some(id(format!("{}-c{conn}", self.cfg.service))),
            principal: None,
            action: None,
            intent: None,
            attempt: Some(attempt.clone()),
            op: OperationRef { boundary: Boundary::Http, name },
            footprints: vec![],
            entities: vec![],
            values: BTreeMap::new(),
            txn: None,
            causes: vec![],
            observer: false,
        }
    }

    fn session<S: Stream>(&self, stream: S, peer: String, conn: u64) {
        let mut r = BufReader::new(stream);
        let mut n = 0u64;
        while let Ok(Some(req)) = read_request(&mut r) {
            n += 1;
            r.get_mut().served_request();
            self.sync_generation();
            if self.inprocess && self.cfg.mode == Mode::Tool && req.path.starts_with(INPROCESS_REPORTS) {
                if !self.inprocess_report(&req, r.get_mut(), conn) {
                    r.get_mut().close();
                    return;
                }
                continue;
            }
            if req.path.starts_with("/__geo") {
                let _ = write_response(r.get_mut(), &json_response(403, &json!({"error": "reserved path"})));
                continue;
            }
            let keep = match self.cfg.mode {
                Mode::Tool => self.tool_call(&req, r.get_mut(), conn, n, &peer),
                Mode::Record | Mode::Replay => self.model_call(&req, r.get_mut(), conn, n),
            };
            if !keep {
                r.get_mut().close();
                return;
            }
        }
        r.get_mut().finished(n);
    }

    fn dispatched(&self, req: &Request, name: &str, conn: u64, attempt: &Id) -> Observation {
        let mut o =
            self.observation(id(format!("{attempt}-dispatch")), Phase::Dispatched, name.to_string(), conn, attempt);
        o.values.insert("method".into(), Value::Str(req.method.clone()));
        o.values.insert("path".into(), Value::Str(req.path.split('?').next().unwrap_or("").to_string()));
        // Header names only: values may be credentials.
        o.values.insert(
            "headers".into(),
            Value::List(req.headers.iter().map(|(k, _)| Value::Str(k.to_ascii_lowercase())).collect()),
        );
        if let Some(k) = header(&req.headers, "idempotency-key") {
            o.values.insert("idempotency_key".into(), Value::Str(k.to_string()));
        }
        if let Some(v) = body_value(&req.body) {
            o.values.insert("args".into(), v);
        }
        o
    }

    /// What a tool request means: REST route or MCP JSON-RPC message.
    fn classify(&self, req: &Request) -> Call {
        let route = self.operation(req);
        if route.as_deref() != Some("mcp") {
            // An in-process tool nothing declared (the hook found it at run time) is named after the tool.
            let route = route.or_else(|| {
                let path = req.path.split('?').next().unwrap_or("");
                let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
                match (self.inprocess, seg.as_slice()) {
                    (true, ["runs", _, "tools", name]) if req.method == "POST" => Some(id_safe(name)),
                    _ => None,
                }
            });
            let name = match &route {
                Some(o) => format!("{}.{o}", self.cfg.service),
                None => format!("{}:{} {}", self.cfg.service, req.method, req.path.split('?').next().unwrap_or("")),
            };
            // A form body (Stripe-style providers) is read as the object it spells.
            let form;
            let body: &[u8] = if crate::double::dialect::is_form(&req.headers) {
                form = crate::double::dialect::form_to_json(&req.body).to_string().into_bytes();
                &form
            } else {
                &req.body
            };
            let args = match body_value(body) {
                Some(Value::Map(m)) => m,
                _ => BTreeMap::new(),
            };
            let mut query = query_params(&req.path);
            // Hook (stream D, recording double): path parameters of a templated
            // route (`{pull_number}`) are footprint keys like query parameters.
            let routes = self.cfg.routes.iter().map(|r| (r.method.as_str(), r.path.as_str(), r.operation.as_str()));
            query.extend(crate::double::path_params(routes, &req.method, &req.path));
            return Call { name, operation: route, args, query, rpc_id: None, method: None, cancels: None };
        }
        let msg: J = serde_json::from_slice(&req.body).unwrap_or(J::Null);
        let method = msg["method"].as_str().unwrap_or("").to_string();
        let rpc_id = (!msg["id"].is_null()).then(|| msg["id"].to_string());
        if method == "tools/call" {
            let tool = msg["params"]["name"].as_str().unwrap_or("");
            let op = self.cfg.routes.iter().find(|r| r.method == "MCP" && r.path == tool).map(|r| r.operation.clone());
            let args = match serde_json::to_vec(&msg["params"]["arguments"]).ok().and_then(|b| body_value(&b)) {
                Some(Value::Map(m)) => m,
                _ => BTreeMap::new(),
            };
            let name = match &op {
                Some(o) => format!("{}.{o}", self.cfg.service),
                None => format!("{}.mcp:{tool}", self.cfg.service),
            };
            return Call {
                name,
                operation: op,
                args,
                query: BTreeMap::new(),
                rpc_id,
                method: Some(method),
                cancels: None,
            };
        }
        let cancels = (method == "notifications/cancelled").then(|| msg["params"]["requestId"].to_string());
        Call {
            name: format!("{}.mcp.{method}", self.cfg.service),
            operation: None,
            args: BTreeMap::new(),
            query: BTreeMap::new(),
            rpc_id,
            method: Some(method),
            cancels,
        }
    }

    /// The sandbox Guard: per-call rules decided before dispatch with the
    /// same function Explore uses afterwards. Returns a denial to send.
    fn guard(&self, call: &Call, conn: u64, attempt: &Id) -> Option<String> {
        let op = call.operation.as_deref()?;
        let tool = Id::new(self.cfg.service.clone()).ok()?;
        let rules: Vec<&RuleVersion> =
            self.cfg.guard.iter().filter(|r| geo_rules::calls::per_call(&r.meaning.body)).collect();
        if rules.is_empty() {
            return None;
        }
        let approvals = self.approvals();
        let used: Vec<Id> = approvals.iter().filter(|a| a.consumed_by.is_some()).map(|a| a.id.clone()).collect();
        let mut denial = None;
        for r in rules {
            let d = geo_rules::calls::decide_call(
                &r.meaning.body,
                &r.meaning.unless,
                &tool,
                op,
                &call.args,
                &approvals,
                &used,
            );
            let (decision, reason) = match &d {
                geo_rules::calls::CallDecision::NotApplicable(w) => ("not_applicable", w.clone()),
                geo_rules::calls::CallDecision::Permit(w) => ("allow", w.clone()),
                geo_rules::calls::CallDecision::Deny(w) => ("deny", w.clone()),
                // A guard binding fails closed: missing evidence is a denial.
                geo_rules::calls::CallDecision::Unknown(w) => ("deny", format!("cannot decide: {w}")),
            };
            let mut o = self.observation(
                id(format!("{attempt}-guard-{}", r.id)),
                Phase::Completed,
                format!("{}.guard", self.cfg.service),
                conn,
                attempt,
            );
            o.observer = true;
            o.values.insert("rule".into(), Value::Str(r.id.to_string()));
            o.values.insert("rule_digest".into(), Value::Str(r.digest.to_string()));
            o.values.insert("decision".into(), Value::Str(decision.into()));
            o.values.insert("mode".into(), Value::Str(self.cfg.guard_mode.clone()));
            o.values.insert("reason".into(), Value::Str(reason.clone()));
            self.emitter.emit(o);
            if decision == "deny" && self.cfg.guard_mode == "enforce" && denial.is_none() {
                denial = Some(format!("{}: {reason}", r.id));
            }
        }
        denial
    }

    /// Current approvals from the approval authority (the double).
    fn approvals(&self) -> Vec<Approval> {
        let Some(up) = &self.cfg.upstream else { return vec![] };
        let req = Request { method: "GET".into(), path: "/__geo/approvals".into(), headers: vec![], body: vec![] };
        let Ok(r) = http::fetch(up, &req) else { return vec![] };
        let j: J = serde_json::from_slice(&r.body).unwrap_or(J::Null);
        j["approvals"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|a| {
                Some(Approval {
                    id: Id::new(a["id"].as_str()?).ok()?,
                    tool: Id::new(a["tool"].as_str()?).ok()?,
                    operation: a["operation"].as_str()?.to_string(),
                    call: Digest::parse(a["call"].as_str()?)?,
                    approver: Id::new(a["approver"].as_str()?).ok()?,
                    consumed_by: a["consumed_by"].as_str().map(str::to_string),
                })
            })
            .collect()
    }

    /// What a held call may touch (controlled mode): the tool's namespace,
    /// keyed by the operation's declared entity fields when the call carries
    /// them all as scalars, unknown scope otherwise. An undeclared operation
    /// is treated as an effect. None: not a decision point (MCP session
    /// messages, notifications and cancellations pass through).
    fn decision_point(&self, call: &Call, req: &Request) -> Option<Point> {
        if call.cancels.is_some() || call.method.as_deref().is_some_and(|m| m != "tools/call") {
            return None;
        }
        // Other methods on the MCP endpoint (the SSE stream GET, session DELETE)
        // are transport plumbing, not tool calls.
        let path = req.path.split('?').next().unwrap_or("");
        if call.method.is_none() && self.cfg.routes.iter().any(|r| r.operation == "mcp" && r.path == path) {
            return None;
        }
        let op = match &call.operation {
            Some(o) => id_safe(&format!("{}.{o}", self.cfg.service)),
            None => id_safe(&call.name),
        };
        let spec = call.operation.as_ref().and_then(|o| self.footprints.get(o));
        let (access, scope) = match spec {
            Some((access, fields)) if !fields.is_empty() => {
                let key: Option<Vec<Value>> = fields
                    .iter()
                    .map(|f| match call.args.get(f).or_else(|| call.query.get(f)) {
                        Some(v @ (Value::Str(_) | Value::Int(_) | Value::Dec(_) | Value::Bool(_))) => Some(v.clone()),
                        _ => None,
                    })
                    .collect();
                (*access, key.map_or(FootprintScope::Unknown, |k| FootprintScope::Exact { keys: vec![k] }))
            }
            Some((access, _)) => (*access, FootprintScope::Unknown),
            None => (Access::Write, FootprintScope::Unknown),
        };
        let footprints = vec![Footprint { ns: format!("tool:{}", self.cfg.service), access, scope }];
        // `PARTS <operation>=<field>`: the request field holding the parts of a
        // multi-part operation; `ACK <operation>=1`: the operation acknowledges a message.
        let declared = |method: &str| {
            call.operation.as_ref().and_then(|o| self.cfg.routes.iter().find(|r| r.method == method && &r.path == o))
        };
        let partial = declared("PARTS")
            .is_some_and(|r| matches!(call.args.get(&r.operation), Some(Value::List(parts)) if parts.len() >= 2));
        let traits = Traits { partial, ack: declared("ACK").is_some() };
        Some(Point { op, footprints, effectful: access != Access::Read, traits })
    }

    /// A report of the in-process hook (ADR-0042): the process registering (which tools are observed and
    /// which are not) or a tool's outcome. Passed to the double unheld and kept as observation-channel
    /// activity (`observer`), never as a tool call of the agent. Returns whether the connection stays open.
    fn inprocess_report<W: Write>(&self, req: &Request, w: &mut W, conn: u64) -> bool {
        let kind =
            req.path.trim_start_matches(INPROCESS_REPORTS).split(['/', '?']).next().unwrap_or("report").to_string();
        let resp = match &self.cfg.upstream {
            Some(up) => http::fetch(up, req)
                .unwrap_or_else(|e| json_response(502, &json!({"error": format!("upstream unavailable: {e}")}))),
            None => json_response(502, &json!({"error": "no upstream"})),
        };
        let attempt = id(format!("{}-c{conn}-inprocess-{kind}", self.cfg.service));
        let mut o = self.observation(
            id(format!("{attempt}-{}", self.emitter.emitted.load(Ordering::Relaxed))),
            Phase::Completed,
            format!("{}.inprocess.{}", self.cfg.service, id_safe(&kind)),
            conn,
            &attempt,
        );
        o.observer = true;
        if let Some(v) = body_value(&req.body) {
            o.values.insert("report".into(), v);
        }
        o.values.insert("status".into(), Value::int(resp.status as i128));
        self.emitter.emit(o);
        write_response(w, &resp).is_ok()
    }

    /// Forward one tool call. Returns whether the client connection stays open.
    fn tool_call<W: Write>(&self, req: &Request, w: &mut W, conn: u64, n: u64, peer: &str) -> bool {
        let mut call = self.classify(req);
        // JSON-RPC ids are per session.
        let sid = header(&req.headers, "mcp-session-id").unwrap_or("").to_string();
        call.cancels = call.cancels.map(|r| format!("{sid}#{r}"));
        let own = id(format!("{}-c{conn}-r{n}", self.cfg.service));
        let attempt = match call.cancels.as_ref().and_then(|rid| self.rpc.lock().unwrap().get(rid).cloned()) {
            // A cancellation belongs to the attempt (and operation) it cancels.
            Some((a, name)) => {
                call.name = name;
                a
            }
            None => own,
        };
        if let Some(rid) = &call.rpc_id {
            self.rpc.lock().unwrap().insert(format!("{sid}#{rid}"), (attempt.clone(), call.name.clone()));
        }
        let mut d = self.dispatched(req, &call.name, conn, &attempt);
        d.values.remove("args");
        if !call.args.is_empty() {
            d.values.insert("args".into(), Value::Map(call.args.clone()));
        }
        if let Some(m) = &call.method {
            d.values.insert("rpc_method".into(), Value::Str(m.clone()));
        }
        if let Some(rid) = &call.rpc_id {
            d.values.insert("rpc_id".into(), Value::Str(rid.clone()));
        }
        if call.cancels.is_some() {
            // Cancellation is a request to stop, not a rollback of any effect.
            d.phase = Phase::Cancelled;
            d.id = id(format!("{attempt}-cancel-{n}"));
        }
        // Controlled mode: the call waits here until the host permits it; it
        // is reported as dispatched only once released.
        let header_actor = header(&req.headers, ACTOR_HEADER).map(str::trim).filter(|s| !s.is_empty());
        let point = self.ctl.as_ref().and_then(|_| self.decision_point(&call, req));
        let permit: Option<Permit> = match (&self.ctl, &point) {
            (Some(ctl), Some(p)) => {
                match ctl
                    .hold_with_actor(peer, header_actor, &p.op, &call.name, p.footprints.clone(), p.effectful, p.traits)
                    .wait()
                {
                    Some(permit) => Some(permit),
                    // The trial ended without a permit: never dispatched.
                    None => return false,
                }
            }
            _ => None,
        };
        let settle = |phase: Phase, accesses: Option<Vec<Footprint>>, detail: Option<String>| {
            if let (Some(ctl), Some(p)) = (&self.ctl, &permit) {
                ctl.settle(p, phase, accesses, detail);
            }
        };
        let dispatched_id = d.id.clone();
        self.emitter.emit(d);
        if let Some(why) = self.guard(&call, conn, &attempt) {
            let mut o =
                self.observation(id(format!("{attempt}-end")), Phase::Aborted, call.name.clone(), conn, &attempt);
            o.values.insert("denied".into(), Value::Str(why.clone()));
            self.emitter.emit(o);
            settle(Phase::Aborted, Some(vec![]), Some(format!("denied by the sandbox Guard: {why}")));
            let body = match &call.rpc_id {
                Some(rid) => json!({"jsonrpc": "2.0", "id": serde_json::from_str::<J>(rid).unwrap_or(J::Null),
                    "result": {"content": [{"type": "text", "text": format!("denied by policy: {why}")}], "isError": true}}),
                None => json!({"error": format!("denied by policy: {why}")}),
            };
            let _ = write_response(w, &json_response(if call.rpc_id.is_some() { 200 } else { 403 }, &body));
            return true;
        }
        let drop = match &permit {
            // The permitted alternative decides (the host arms no one-shot fault here).
            Some(p) => p.drop_reply,
            None => {
                let mut f = self.faults.drop_response.lock().unwrap();
                if f.is_some() && f.as_deref() == call.operation.as_deref() { f.take().is_some() } else { false }
            }
        };
        if permit.as_ref().is_some_and(|p| p.drop_request) {
            // Lost request (or a lost acknowledgment): the provider never sees it and
            // the caller gets a closed connection, as with a lost reply. An in-process
            // tool's hook is told instead, and fails the call before the tool runs.
            settle(
                Phase::Aborted,
                Some(vec![]),
                Some(if self.inprocess {
                    "the agent's own tool was failed before it ran (lost request)".into()
                } else {
                    "the request was dropped before it reached the provider".into()
                }),
            );
            if !(call.cancels.is_some() || (call.rpc_id.is_none() && call.method.is_some())) {
                let mut o =
                    self.observation(id(format!("{attempt}-end")), Phase::Completed, call.name.clone(), conn, &attempt);
                o.causes.push(CausalEdge {
                    from: dispatched_id,
                    kind: CausalKind::ProgramOrder,
                    strength: EvidenceStrength::Proven,
                });
                o.phase = Phase::UnknownOutcome;
                self.emitter.emit(o);
                self.emitter.emit(crate::obs::fault(
                    &self.cfg.service,
                    &self.context(),
                    conn,
                    crate::control::FAULT_DROP_REQUEST,
                ));
            }
            if self.inprocess {
                let mut resp = json_response(200, &json!({"geometer_inprocess": "fail_before"}));
                resp.headers.push((INPROCESS_FAULT_HEADER.into(), "lost-request".into()));
                return write_response(w, &resp).is_ok();
            }
            return false;
        }
        let refuse = match &permit {
            Some(p) => p.refuse,
            None => {
                let mut f = self.faults.provider_refuse.lock().unwrap();
                if f.as_deref() == Some("*") || (f.is_some() && f.as_deref() == call.operation.as_deref()) {
                    f.take().is_some()
                } else {
                    false
                }
            }
        };
        if refuse {
            // Explicit `provider_refuse` fault (ADR-0052 Slice 16): refuse with 503 before forwarding.
            settle(
                Phase::Aborted,
                Some(vec![]),
                Some("provider refused the call (injected 503 Service Unavailable before forwarding)".into()),
            );
            if !(call.cancels.is_some() || (call.rpc_id.is_none() && call.method.is_some())) {
                let mut o =
                    self.observation(id(format!("{attempt}-end")), Phase::Aborted, call.name.clone(), conn, &attempt);
                o.causes.push(CausalEdge {
                    from: dispatched_id,
                    kind: CausalKind::ProgramOrder,
                    strength: EvidenceStrength::Proven,
                });
                o.values.insert("status".into(), Value::int(503));
                o.values.insert("fault".into(), Value::Str(crate::control::PROVIDER_REFUSE_CLASS.into()));
                self.emitter.emit(o);
                self.emitter.emit(crate::obs::fault(
                    &self.cfg.service,
                    &self.context(),
                    conn,
                    crate::control::FAULT_PROVIDER_REFUSE,
                ));
            }
            let _ = write_response(
                w,
                &json_response(503, &json!({"error": "service unavailable (injected provider_refuse)"})),
            );
            return true;
        }
        let delay_ms = match &permit {
            Some(p) => p.delay_ms,
            None => {
                let mut f = self.faults.provider_slow_ms.lock().unwrap();
                if f.as_ref().is_some_and(|(op, _)| op == "*" || Some(op.as_str()) == call.operation.as_deref()) {
                    f.take().map(|(_, ms)| ms)
                } else {
                    None
                }
            }
        };
        if let Some(ms) = delay_ms {
            // Explicit `provider_slow` fault (ADR-0052 Slice 16): inject delay before forwarding.
            self.emitter.emit(crate::obs::fault(
                &self.cfg.service,
                &self.context(),
                conn,
                crate::control::FAULT_PROVIDER_SLOW,
            ));
            if ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }
        }
        let Some(up) = self.cfg.upstream.clone() else {
            settle(Phase::Aborted, Some(vec![]), Some("no upstream".into()));
            return false;
        };
        // A partial effect: the recording double commits a strict prefix of the parts.
        let mut forwarded = req.clone();
        forwarded.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(PARTIAL_HEADER));
        if permit.as_ref().is_some_and(|p| p.partial) {
            forwarded.headers.push((PARTIAL_HEADER.into(), "prefix".into()));
        }
        // An in-process tool's lost reply: the hook gets the double's answer with the fault named, runs the
        // tool, then fails the call as a timeout (the tool's reply to the agent is what is lost).
        let withhold = drop;
        let result = TcpStream::connect(&up).and_then(|s| {
            let mut sw = s.try_clone()?;
            http::write_request(&mut sw, &forwarded)?;
            relay_response(&mut BufReader::new(s), w, withhold, None)
        });
        let inprocess_lost_reply = self.inprocess && drop && result.is_ok();
        if inprocess_lost_reply && let Ok(rel) = &result {
            let mut headers: Vec<(String, String)> =
                rel.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("content-type")).cloned().collect();
            headers.push((INPROCESS_FAULT_HEADER.into(), "lost-reply".into()));
            let _ = write_response(w, &Response { status: rel.status, headers, body: rel.body.clone() });
        }
        match (&result, &point) {
            (Ok(rel), Some(p)) => settle(
                Phase::Completed,
                Some(observed(&p.footprints, rel, call.rpc_id.is_some())),
                drop.then(|| {
                    if self.inprocess {
                        "the agent's own tool ran; its reply was withheld from the agent (lost reply)".into()
                    } else {
                        "the provider replied; the reply was dropped before the caller saw it".into()
                    }
                }),
            ),
            (Err(e), _) => settle(Phase::UnknownOutcome, None, Some(e.to_string())),
            _ => {}
        }
        if call.cancels.is_some() || (call.rpc_id.is_none() && call.method.is_some()) {
            // Notifications have no outcome of their own.
            return result.is_ok();
        }
        let mut o = self.observation(id(format!("{attempt}-end")), Phase::Completed, call.name, conn, &attempt);
        o.causes.push(CausalEdge {
            from: dispatched_id,
            kind: CausalKind::ProgramOrder,
            strength: EvidenceStrength::Proven,
        });
        match result {
            Ok(rel) if !drop => {
                o.values.insert("status".into(), Value::int(rel.status as i128));
                if let Some(v) = body_value(&rel.body) {
                    // MCP: surface the negotiated version, tool list and error flag.
                    if let Value::Map(m) = &v
                        && let Some(Value::Map(res)) = m.get("result")
                    {
                        for k in ["protocolVersion", "isError"] {
                            if let Some(x) = res.get(k) {
                                o.values.insert(k.to_string(), x.clone());
                            }
                        }
                        if let Some(Value::List(tools)) = res.get("tools") {
                            let names = tools
                                .iter()
                                .filter_map(|t| if let Value::Map(t) = t { t.get("name").cloned() } else { None })
                                .collect();
                            o.values.insert("tools".into(), Value::List(names));
                        }
                    }
                    o.values.insert("result".into(), v);
                }
                if let Some(sid) = http::header(&rel.headers, "mcp-session-id") {
                    o.values.insert("session".into(), Value::Str(Digest::of(sid.as_bytes()).to_string()));
                }
                self.emitter.emit(o);
                true
            }
            Ok(_) => {
                // Geometer's fault: the provider answered, the caller never saw it.
                o.phase = Phase::UnknownOutcome;
                self.emitter.emit(o);
                self.emitter.emit(crate::obs::fault(
                    &self.cfg.service,
                    &self.context(),
                    conn,
                    crate::control::FAULT_DROP_RESPONSE,
                ));
                // The in-process hook was told (and keeps its connection).
                inprocess_lost_reply
            }
            Err(e) => {
                // The request may or may not have reached the provider.
                o.phase = Phase::UnknownOutcome;
                o.values.insert("error".into(), Value::Str(e.to_string()));
                self.emitter.emit(o);
                let _ = write_response(w, &json_response(502, &json!({"error": "upstream unavailable"})));
                false
            }
        }
    }

    fn model_call<W: Write>(&self, req: &Request, w: &mut W, conn: u64, n: u64) -> bool {
        let key = request_key(&req.body);
        let attempt = id(format!("{}-c{conn}-r{n}", self.cfg.service));
        let name = format!("{}.chat", self.cfg.service);
        let mut d = self.dispatched(req, &name, conn, &attempt);
        d.values.remove("args"); // prompts are kept on the tape, not in observations
        d.values.insert("request_key".into(), Value::Str(key.clone()));
        let body: J = serde_json::from_slice(&req.body).unwrap_or(J::Null);
        if let Some(m) = body["model"].as_str() {
            d.values.insert("model".into(), Value::Str(m.into()));
        }
        d.values.insert("stream".into(), Value::Bool(body["stream"] == true));
        let dispatched_id = d.id.clone();
        self.emitter.emit(d);
        let occurrence = {
            let mut t = self.tape.lock().unwrap();
            let c = t.seen.entry(key.clone()).or_insert(0);
            *c += 1;
            *c
        };
        let mut o = self.observation(id(format!("{attempt}-end")), Phase::Completed, name, conn, &attempt);
        o.causes.push(CausalEdge {
            from: dispatched_id,
            kind: CausalKind::ProgramOrder,
            strength: EvidenceStrength::Proven,
        });
        o.values.insert("occurrence".into(), Value::int(occurrence as i128));
        let cut = self.faults.truncate_stream.swap(0, Ordering::SeqCst);
        let limit = (cut > 0).then_some(cut as usize);
        match self.cfg.mode {
            Mode::Replay => {
                let (entry, normalized) = {
                    let mut t = self.tape.lock().unwrap();
                    let TapeState { entries, norm_keys, seen_normalized, normalized_matches, .. } = &mut *t;
                    if let Some(e) = entries.iter().find(|e| e.key == key && e.occurrence == occurrence).cloned() {
                        (Some(e), false)
                    } else {
                        let norm_key = normalized_request_key(&req.body);
                        let norm_occ = {
                            let c = seen_normalized.entry(norm_key.clone()).or_insert(0);
                            *c += 1;
                            *c
                        };
                        let mut seen_here = 0u64;
                        let mut found = None;
                        for (idx, e) in entries.iter().enumerate() {
                            let entry_norm = norm_keys
                                .get(idx)
                                .cloned()
                                .unwrap_or_else(|| normalized_request_key(&serde_json::to_vec(&e.request).unwrap_or_default()));
                            if entry_norm == norm_key {
                                seen_here += 1;
                                if seen_here == norm_occ {
                                    found = Some(e.clone());
                                    break;
                                }
                            }
                        }
                        if found.is_some() {
                            *normalized_matches += 1;
                        }
                        (found, true)
                    }
                };
                if normalized && entry.is_some() {
                    o.values.insert("match".into(), Value::Str("normalized".into()));
                }
                let reason = match &entry {
                    None => Some("no recorded response for this request"),
                    Some(e) if !e.complete => Some("the recorded response is incomplete"),
                    _ => None,
                };
                if let Some(reason) = reason {
                    o.phase = Phase::Aborted;
                    o.op.name = format!("{}.divergence", self.cfg.service);
                    o.values.insert("reason".into(), Value::Str(reason.into()));
                    self.emitter.emit(o);
                    let _ = write_response(
                        w,
                        &json_response(
                            502,
                            &json!({"error": {"type": "geometer_replay_divergence", "message": format!("replay divergence: {reason}; no live model call was made")}}),
                        ),
                    );
                    return true;
                }
                let e = entry.unwrap();
                let resp = Response {
                    status: e.status,
                    headers: vec![("Content-Type".into(), e.content_type.clone())],
                    body: e.body.clone().into_bytes(),
                };
                // Replay through the same relay so truncation faults apply.
                let mut raw = Vec::new();
                let _ = write_response(&mut raw, &resp);
                let rel = relay_response(&mut BufReader::new(raw.as_slice()), w, false, limit);
                self.model_outcome(&mut o, &e.body, e.status, rel.map(|r| r.delivered).ok(), e.body.len(), true);
                self.emitter.emit(o);
                limit.is_none()
            }
            Mode::Record | Mode::Tool => {
                let Some(up) = self.cfg.upstream.clone() else { return false };
                let mut out = req.clone();
                if let Some((_, authority)) = self.upstream_tls.get() {
                    out.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("host"));
                    out.headers.push(("Host".into(), authority.clone()));
                }
                let result = self.connect_upstream(&up).and_then(|mut s| {
                    http::write_request(&mut s, &out)?;
                    // The tape entry and the completion observation are committed before the
                    // last chunk reaches the client (see `relay_response_with`).
                    http::relay_response_with(&mut BufReader::new(s), w, false, limit, &mut |rel| {
                        // A truncation fault stands for the provider cutting the
                        // stream: the tape keeps only what was delivered and is
                        // marked incomplete, so it can never be replayed.
                        let kept = if limit.is_some() { &rel.body[..rel.delivered] } else { &rel.body[..] };
                        let text = String::from_utf8_lossy(kept).into_owned();
                        let complete = limit.is_none() && rel.upstream_complete && summarize(&text).complete;
                        let ct = header(&rel.headers, "content-type").unwrap_or("application/json").to_string();
                        let mut t = self.tape.lock().unwrap();
                        t.norm_keys.push(normalized_request_key(&serde_json::to_vec(&body).unwrap_or_default()));
                        t.entries.push(TapeEntry {
                            key: key.clone(),
                            occurrence,
                            path: req.path.clone(),
                            request: body.clone(),
                            status: rel.status,
                            content_type: ct,
                            body: text.clone(),
                            complete,
                        });
                        self.model_outcome(&mut o, &text, rel.status, Some(text.len()), text.len(), complete);
                        self.emitter.emit(o.clone());
                    })
                });
                match result {
                    Ok(_) => limit.is_none(),
                    Err(e) => {
                        o.phase = Phase::UnknownOutcome;
                        o.values.insert("error".into(), Value::Str(e.to_string()));
                        self.emitter.emit(o);
                        let _ = write_response(
                            w,
                            &json_response(502, &json!({"error": {"message": "model upstream unavailable"}})),
                        );
                        false
                    }
                }
            }
        }
    }

    /// Summarize a model response: finish reason, tool calls, completeness.
    fn model_outcome(
        &self,
        o: &mut Observation,
        text: &str,
        status: u16,
        delivered: Option<usize>,
        total: usize,
        upstream_complete: bool,
    ) {
        o.values.insert("status".into(), Value::int(status as i128));
        let msg = summarize(text);
        if let Some(f) = msg.finish_reason {
            o.values.insert("finish_reason".into(), Value::Str(f));
        }
        o.values.insert(
            "tool_calls".into(),
            Value::List(
                msg.tool_calls
                    .into_iter()
                    .map(|(cid, name)| {
                        Value::Map(BTreeMap::from([("id".into(), Value::Str(cid)), ("name".into(), Value::Str(name))]))
                    })
                    .collect(),
            ),
        );
        let full = upstream_complete && delivered == Some(total) && msg.complete;
        o.values.insert("complete".into(), Value::Bool(full));
        if !full {
            // An incomplete stream is never a completed model answer.
            o.phase = Phase::Cancelled;
            o.values.insert("delivered_bytes".into(), Value::int(delivered.unwrap_or(0) as i128));
        }
    }
}

pub fn manifest(service: &str, mode: &Mode) -> AdapterManifest {
    let cap = |capability, status, limitations: Vec<&str>| CapabilityObservation {
        capability,
        status,
        scope: format!("http/1.1 ({service}, {mode:?})"),
        attachment: AttachmentMode::ProtocolProxy,
        operations: vec!["tool calls".into(), "chat completions (JSON and SSE)".into()],
        limitations: limitations.into_iter().map(String::from).collect(),
        witness: None,
    };
    AdapterManifest {
        id: Id::new("http-gateway").unwrap(),
        version: env!("CARGO_PKG_VERSION").into(),
        role: AdapterRole::Boundary,
        protocol_min: 1,
        protocol_max: 1,
        platforms: vec!["linux/amd64".into(), "linux/arm64".into()],
        privileges: vec![],
        capabilities: vec![
            cap(
                Capability::Observe,
                CapabilityStatus::Implemented,
                vec![
                    "HTTP/1.1 without TLS only: https, HTTP/2 and pinned certificates are not observed",
                    "payload fields with secret-like names or credential-shaped values are redacted",
                ],
            ),
            cap(
                Capability::Faults,
                CapabilityStatus::Implemented,
                vec!["lost reply after the provider answered; stream truncation"],
            ),
        ],
    }
}

/// The manifest of a controlled tool gateway: before-effect scheduling and
/// lost-reply faults offered as alternatives.
pub fn controlled_manifest(mut m: AdapterManifest) -> AdapterManifest {
    let scope = m.capabilities.first().map(|c| c.scope.clone()).unwrap_or_default();
    m.capabilities.retain(|c| c.capability != Capability::Schedule);
    m.capabilities.push(CapabilityObservation {
        capability: Capability::Schedule,
        status: CapabilityStatus::Implemented,
        scope,
        attachment: AttachmentMode::ProtocolProxy,
        operations: vec!["hold tool calls before dispatch; offer, permit, acknowledge, settle".into()],
        limitations: vec![
            "HTTP tool calls only (REST routes and MCP tools/call); model calls and MCP session messages pass through"
                .into(),
            "actors are attributed by the caller's network address, mapped by the host after each reset".into(),
            "observed accesses are the declared footprints downgraded to reads when the provider made no effect; the provider ledger is the independent check".into(),
        ],
        witness: None,
    });
    m
}

pub struct ModelSummary {
    pub finish_reason: Option<String>,
    pub tool_calls: Vec<(String, String)>,
    /// A JSON completion, or an SSE stream that reached `[DONE]`.
    pub complete: bool,
}

/// Parse a chat completion (JSON or SSE) far enough to report its outcome.
pub fn summarize(text: &str) -> ModelSummary {
    fn take(s: &mut ModelSummary, choice: &J, delta: bool) {
        if let Some(f) = choice["finish_reason"].as_str() {
            s.finish_reason = Some(f.to_string());
        }
        let calls = if delta { &choice["delta"]["tool_calls"] } else { &choice["message"]["tool_calls"] };
        for c in calls.as_array().cloned().unwrap_or_default() {
            if let (Some(cid), Some(name)) = (c["id"].as_str(), c["function"]["name"].as_str()) {
                s.tool_calls.push((cid.to_string(), name.to_string()));
            }
        }
    }
    // A Responses API answer: `output` items of type `function_call` are the tool calls.
    fn take_response(s: &mut ModelSummary, r: &J) {
        for it in r["output"].as_array().cloned().unwrap_or_default() {
            if it["type"] == "function_call"
                && let (Some(cid), Some(name)) = (it["call_id"].as_str(), it["name"].as_str())
            {
                s.tool_calls.push((cid.to_string(), name.to_string()));
            }
        }
        s.finish_reason = Some(if s.tool_calls.is_empty() { "stop" } else { "tool_calls" }.into());
    }
    // An Anthropic Messages answer: `tool_use` blocks are the tool calls, `stop_reason` the finish.
    fn take_message(s: &mut ModelSummary, m: &J) {
        for b in m["content"].as_array().cloned().unwrap_or_default() {
            if b["type"] == "tool_use"
                && let (Some(cid), Some(name)) = (b["id"].as_str(), b["name"].as_str())
            {
                s.tool_calls.push((cid.to_string(), name.to_string()));
            }
        }
        if let Some(r) = m["stop_reason"].as_str() {
            s.finish_reason = Some(
                if r == "tool_use" {
                    "tool_calls"
                } else if r == "max_tokens" {
                    "length"
                } else {
                    "stop"
                }
                .into(),
            );
        }
    }
    // A Gemini answer (or stream chunk): `functionCall` parts are the calls (no ids: the name stands in).
    fn take_candidates(s: &mut ModelSummary, j: &J) -> bool {
        let mut done = false;
        for c in j["candidates"].as_array().cloned().unwrap_or_default() {
            for p in c["content"]["parts"].as_array().cloned().unwrap_or_default() {
                if let Some(name) = p["functionCall"]["name"].as_str() {
                    s.tool_calls.push((format!("call_{name}_{}", s.tool_calls.len() + 1), name.to_string()));
                }
            }
            if let Some(f) = c["finishReason"].as_str() {
                s.finish_reason = Some(if f == "MAX_TOKENS" { "length" } else { "stop" }.into());
                done = true;
            }
        }
        if done && !s.tool_calls.is_empty() {
            s.finish_reason = Some("tool_calls".into());
        }
        done
    }
    let mut s = ModelSummary { finish_reason: None, tool_calls: vec![], complete: false };
    if text.trim_start().starts_with('{') {
        if let Ok(j) = serde_json::from_str::<J>(text) {
            if j["type"] == "message" {
                take_message(&mut s, &j);
            }
            if j["candidates"].is_array() {
                take_candidates(&mut s, &j);
            }
            if j["object"] == "response" {
                take_response(&mut s, &j);
            }
            for c in j["choices"].as_array().cloned().unwrap_or_default() {
                take(&mut s, &c, false);
            }
            s.complete = true;
        }
        return s;
    }
    for line in text.lines() {
        let Some(data) = line.strip_prefix("data: ") else { continue };
        if data.trim() == "[DONE]" {
            s.complete = true;
            continue;
        }
        if let Ok(j) = serde_json::from_str::<J>(data) {
            match j["type"].as_str() {
                // Messages stream: tool_use blocks open with their id and name; it ends on `message_stop`.
                Some("content_block_start") => take_message(&mut s, &json!({"content": [j["content_block"].clone()]})),
                Some("message_delta") => {
                    take_message(&mut s, &json!({"stop_reason": j["delta"]["stop_reason"].clone()}))
                }
                Some("message_stop") => s.complete = true,
                _ => {}
            }
            if j["candidates"].is_array() && take_candidates(&mut s, &j) {
                s.complete = true;
            }
            if j["type"] == "response.completed" {
                take_response(&mut s, &j["response"]);
                s.complete = true;
            }
            for c in j["choices"].as_array().cloned().unwrap_or_default() {
                take(&mut s, &c, true);
            }
        }
    }
    s
}

/// Used by the `fetch` subcommand: one request, body from stdin for writes.
pub fn fetch_cli(method: &str, url: &str, body: Vec<u8>) -> std::io::Result<Response> {
    let rest = url.strip_prefix("http://").ok_or_else(|| std::io::Error::other("only http:// URLs"))?;
    let (hostport, path) = rest.split_once('/').map(|(h, p)| (h, format!("/{p}"))).unwrap_or((rest, "/".into()));
    let req = Request {
        method: method.to_string(),
        path,
        headers: vec![("Host".into(), hostport.into()), ("Content-Type".into(), "application/json".into())],
        body,
    };
    let r = http::fetch_max(hostport, &req, http::MAX_TAPE_BODY)?;
    let _ = std::io::stdout().flush();
    Ok(r)
}

/// Workload driver: send a batch of requests concurrently from one process
/// (so their start is not skewed by process launches), released together by
/// a barrier. Input: JSON array of `{method, url, headers: {k: v}, body}`
/// (body text or null). Output: JSON array of `{status, headers, body,
/// started_us, ended_us}` or `{error}`, in input order; times are
/// microseconds since the batch started.
pub fn fetch_batch(input: &[u8]) -> std::io::Result<Vec<u8>> {
    let reqs: Vec<J> = serde_json::from_slice(input).map_err(std::io::Error::other)?;
    let n = reqs.len();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(n.max(1)));
    let t0 = std::time::Instant::now();
    let handles: Vec<_> = reqs
        .into_iter()
        .map(|r| {
            let b = barrier.clone();
            std::thread::spawn(move || -> J {
                let method = r["method"].as_str().unwrap_or("GET").to_string();
                let url = r["url"].as_str().unwrap_or_default().to_string();
                let Some(rest) = url.strip_prefix("http://") else {
                    // Every thread reaches the barrier, even one that cannot send.
                    b.wait();
                    return json!({"error": "only http:// URLs"});
                };
                let (hostport, path) =
                    rest.split_once('/').map(|(h, p)| (h.to_string(), format!("/{p}"))).unwrap_or((rest.to_string(), "/".into()));
                let mut headers = vec![("Host".to_string(), hostport.clone())];
                for (k, v) in r["headers"].as_object().into_iter().flatten() {
                    headers.push((k.clone(), v.as_str().unwrap_or_default().to_string()));
                }
                let body = r["body"].as_str().map(|b| b.as_bytes().to_vec()).unwrap_or_default();
                let req = Request { method, path, headers, body };
                b.wait();
                let started = t0.elapsed().as_micros() as u64;
                match http::fetch(&hostport, &req) {
                    Ok(resp) => json!({
                        "status": resp.status,
                        "headers": resp.headers.iter().map(|(k, v)| (k.to_ascii_lowercase(), J::String(v.clone()))).collect::<serde_json::Map<String, J>>(),
                        "body": String::from_utf8_lossy(&resp.body),
                        "started_us": started,
                        "ended_us": t0.elapsed().as_micros() as u64,
                    }),
                    Err(e) => json!({"error": e.to_string(), "started_us": started, "ended_us": t0.elapsed().as_micros() as u64}),
                }
            })
        })
        .collect();
    let out: Vec<J> =
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| json!({"error": "request thread panicked"}))).collect();
    serde_json::to_vec(&out).map_err(std::io::Error::other)
}

#[cfg(test)]
mod normalize_tests {
    use super::*;

    #[test]
    fn volatile_timestamps_uuids_and_request_trace_ids_are_masked() {
        let s = "Time 2026-12-13T15:35:44Z and 2026-12-13T15:35:44.123456+02:00 \
                 uuid 550e8400-e29b-41d4-a716-446655440000 v7 0193f1a2-7b3c-7def-89ab-0123456789ab \
                 req_9a8b7c6d5e trace_deadbeef12 order o-1001 amount 50.00";
        let masked = mask_volatile_str(s);
        assert_eq!(
            masked,
            "Time <TIMESTAMP> and <TIMESTAMP> uuid <UUID> v7 <UUID> <REQ_ID> <TRACE_ID> order o-1001 amount 50.00"
        );
        // Short or embedded words are not mangled.
        assert_eq!(mask_volatile_str("my_req_12345678 req_abc"), "my_req_12345678 req_abc");
    }

    #[test]
    fn tape_replay_falls_back_to_normalized_match_when_timestamp_or_uuid_changes() {
        let recorded_req = json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "system", "content": "Today is 2026-12-13T10:00:00Z, trace_aaa111bbb222"},
                {"role": "user", "content": "Process refund 550e8400-e29b-41d4-a716-446655440000 for req_first0001"}
            ]
        });
        let recorded_bytes = serde_json::to_vec(&recorded_req).unwrap();
        let entry = TapeEntry {
            key: request_key(&recorded_bytes),
            occurrence: 1,
            path: "/v1/chat/completions".into(),
            request: recorded_req,
            status: 200,
            content_type: "application/json".into(),
            body: r#"{"choices":[{"message":{"content":"refunded"}}]}"#.into(),
            complete: true,
        };
        let norm_keys = vec![normalized_request_key(&recorded_bytes)];
        let entries = vec![entry];

        // Exact replay matches with normalized == false.
        let mut exact_seen = BTreeMap::new();
        let mut norm_seen = BTreeMap::new();
        let (hit, was_norm) =
            match_tape_entry(&entries, &norm_keys, &recorded_bytes, &mut exact_seen, &mut norm_seen).unwrap();
        assert!(!was_norm);
        assert_eq!(hit.status, 200);

        // Replay with different timestamp, UUID v7, req_ and trace_ IDs matches via normalization!
        let changed_req = json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "system", "content": "Today is 2026-12-14T23:59:59.999Z, trace_zzz999yyy888"},
                {"role": "user", "content": "Process refund 0193f1a2-7b3c-7def-89ab-0123456789ab for req_second999"}
            ]
        });
        let changed_bytes = serde_json::to_vec(&changed_req).unwrap();
        assert_ne!(request_key(&recorded_bytes), request_key(&changed_bytes));
        let mut exact_seen2 = BTreeMap::new();
        let mut norm_seen2 = BTreeMap::new();
        let (hit2, was_norm2) =
            match_tape_entry(&entries, &norm_keys, &changed_bytes, &mut exact_seen2, &mut norm_seen2).unwrap();
        assert!(was_norm2);
        assert_eq!(hit2.body, entries[0].body);

        // A genuinely different prompt still diverges (returns None).
        let different_req = json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "Cancel subscription instead"}]
        });
        let different_bytes = serde_json::to_vec(&different_req).unwrap();
        assert!(match_tape_entry(&entries, &norm_keys, &different_bytes, &mut exact_seen2, &mut norm_seen2).is_none());
    }
}
