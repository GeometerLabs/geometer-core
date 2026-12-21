//! What `geo mcp record` keeps, and where (ADR-0053 decision 7, slice M5): the recordings of a wrapped MCP server's
//! `tools/list` and `tools/call` traffic, or of the HTTP traffic of an internal REST service, and the twins learned
//! from them.
//!
//! - `<home>/mcp/recordings/<project>/<server>/<stamp>-<pid>.jsonl`: one JSON object per line. The first says what was
//!   recorded and until when; then one line per `tools/list` and `tools/call` (the arguments, the result or error, the
//!   time and how long it took), or per HTTP request (method, path, query, request and response bodies, status).
//! - `<home>/mcp/twins/<name>.json`: a twin ([`geo_infer::twin`]), pack data in the description format.
//!
//! Everything stays on this computer, under the Geometer home. Values that look like secrets are replaced **before**
//! anything is written: values under a key that names a credential, strings that look like keys or tokens, card
//! numbers (13 to 19 digits that pass the Luhn check) and email addresses. Headers are never kept.

use crate::mcp_state::{now_ms, write_atomic};
use anyhow::{Context, Result, bail};
use geo_contracts::redact::{is_secret_key, looks_like_credential, split_url_password};
use geo_gateway::http::{
    Request, Response, fetch, json_response, read_request, read_response, write_request, write_response,
};
use serde_json::{Value as J, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub const SECRET: &str = "[redacted: secret]";
pub const CARD: &str = "[redacted: card number]";
pub const EMAIL: &str = "[redacted: email]";
/// A recording stops growing here.
const MAX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_BODY_TEXT: usize = 64 * 1024;

// --------------------------------------------------------------------------------------------- redaction

fn luhn(digits: &[u8]) -> bool {
    let mut sum = 0u32;
    for (i, d) in digits.iter().rev().enumerate() {
        let mut n = u32::from(*d - b'0');
        if i % 2 == 1 {
            n *= 2;
            if n > 9 {
                n -= 9;
            }
        }
        sum += n;
    }
    sum.is_multiple_of(10)
}

fn is_card(s: &str) -> bool {
    let d: Vec<u8> = s.bytes().filter(u8::is_ascii_digit).collect();
    (13..=19).contains(&d.len()) && luhn(&d)
}

fn is_email(t: &str) -> bool {
    let Some((local, domain)) = t.split_once('@') else { return false };
    !local.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && local.chars().all(|c| c.is_ascii_alphanumeric() || "._%+-".contains(c))
        && domain.chars().all(|c| c.is_ascii_alphanumeric() || ".-".contains(c))
}

/// Card numbers inside free text: a run of digits that may be spaced or dashed.
fn redact_cards(s: &str) -> String {
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        if cs[i].is_ascii_digit() {
            let mut j = i;
            let mut last_digit = i;
            while j < cs.len() && (cs[j].is_ascii_digit() || ((cs[j] == ' ' || cs[j] == '-') && j > i)) {
                if cs[j].is_ascii_digit() {
                    last_digit = j;
                }
                j += 1;
            }
            let run: String = cs[i..=last_digit].iter().collect();
            if is_card(&run) {
                out.push_str(CARD);
                i = last_digit + 1;
            } else {
                let digits_end = (i..cs.len()).find(|k| !cs[*k].is_ascii_digit()).unwrap_or(cs.len());
                out.extend(&cs[i..digits_end]);
                i = digits_end;
            }
        } else {
            out.push(cs[i]);
            i += 1;
        }
    }
    out
}

/// A piece of text with secrets, card numbers and emails replaced.
pub fn redact_str(s: &str) -> String {
    if let Some((t, _)) = split_url_password(s, SECRET) {
        return t;
    }
    if looks_like_credential(s) {
        return SECRET.into();
    }
    let s = redact_cards(s);
    let mut out = String::new();
    let mut tok = String::new();
    let flush = |tok: &mut String, out: &mut String| {
        if tok.is_empty() {
            return;
        }
        let bare = tok.trim_matches(|c: char| ".:!?".contains(c));
        if looks_like_credential(bare) {
            out.push_str(&tok.replace(bare, SECRET));
        } else if is_email(bare) {
            out.push_str(&tok.replace(bare, EMAIL));
        } else {
            out.push_str(tok);
        }
        tok.clear();
    };
    for c in s.chars() {
        if c.is_whitespace() || "\",;()<>[]{}'".contains(c) {
            flush(&mut tok, &mut out);
            out.push(c);
        } else {
            tok.push(c);
        }
    }
    flush(&mut tok, &mut out);
    out
}

/// A JSON value with the same shape and secret-looking values replaced.
pub fn redact(v: &J) -> J {
    match v {
        J::String(s) => J::String(redact_str(s)),
        // A number is a card only at 15 digits or more: a 13-digit epoch in milliseconds is not one.
        J::Number(n)
            if n.to_string().len() >= 15 && is_card(&n.to_string()) && !n.to_string().contains(['.', 'e', '-']) =>
        {
            J::String(CARD.into())
        }
        J::Array(a) => J::Array(a.iter().map(redact).collect()),
        J::Object(o) => J::Object(
            o.iter()
                .map(|(k, x)| {
                    let hide = is_secret_key(k) && matches!(x, J::String(_) | J::Number(_));
                    (k.clone(), if hide { J::String(SECRET.into()) } else { redact(x) })
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

// ------------------------------------------------------------------------------------------------ time

/// (year, month, day, hour, minute, second) in UTC.
pub fn civil(ms: u64) -> (i64, u32, u32, u64, u64, u64) {
    let secs = ms / 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

pub fn stamp(ms: u64) -> String {
    let (y, mo, d, h, mi, s) = civil(ms);
    format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z")
}

pub fn today() -> String {
    let (y, m, d, ..) = civil(now_ms());
    format!("{y:04}-{m:02}-{d:02}")
}

// ----------------------------------------------------------------------------------------------- files

fn clean(s: &str) -> String {
    let f: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect();
    if f.is_empty() || f.starts_with('.') { format!("_{f}") } else { f }
}

/// `<home>/mcp/recordings/<project folder name>-<hash>`.
pub fn project_dir(home: &Path, project: &Path) -> PathBuf {
    let h = hex::encode(Sha256::digest(project.display().to_string().as_bytes()));
    let name = project.file_name().and_then(|n| n.to_str()).unwrap_or("project");
    home.join("mcp").join("recordings").join(format!("{}-{}", clean(name), &h[..8]))
}

#[derive(Clone, Debug)]
pub struct Rec {
    /// `<server>/<stamp>-<pid>`, what `--delete` and `geo mcp twin` take.
    pub id: String,
    pub server: String,
    pub path: PathBuf,
    pub calls: usize,
    pub bytes: u64,
}

fn count_calls(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .map(|t| t.lines().filter(|l| l.contains("\"kind\":\"tools/call\"") || l.contains("\"kind\":\"http\"")).count())
        .unwrap_or(0)
}

/// The recordings kept for a project, oldest first.
pub fn list(home: &Path, project: &Path) -> Vec<Rec> {
    let mut out = vec![];
    for s in std::fs::read_dir(project_dir(home, project)).into_iter().flatten().flatten() {
        let server = s.file_name().to_string_lossy().into_owned();
        for f in std::fs::read_dir(s.path()).into_iter().flatten().flatten() {
            let p = f.path();
            if p.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let stem = p.file_stem().and_then(|x| x.to_str()).unwrap_or("").to_string();
            out.push(Rec {
                id: format!("{server}/{stem}"),
                server: server.clone(),
                calls: count_calls(&p),
                bytes: std::fs::metadata(&p).map_or(0, |m| m.len()),
                path: p,
            });
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// Delete one recording by its id (`<server>/<stamp>-<pid>`).
pub fn delete(home: &Path, project: &Path, id: &str) -> Result<PathBuf> {
    let found = list(home, project).into_iter().find(|r| r.id == id).with_context(|| {
        format!("There is no recording {id} for this project. `geo mcp record --list` shows the ones there are.")
    })?;
    std::fs::remove_file(&found.path)?;
    if let Some(d) = found.path.parent() {
        let _ = std::fs::remove_dir(d);
    }
    Ok(found.path)
}

/// What a person typed for a recording: a recording id, a server name (all of its recordings), or a file.
pub fn resolve(home: &Path, project: &Path, arg: &str) -> Result<Vec<Rec>> {
    let all = list(home, project);
    if let Some(r) = all.iter().find(|r| r.id == arg) {
        return Ok(vec![r.clone()]);
    }
    let of_server: Vec<Rec> = all.into_iter().filter(|r| r.server == clean(arg)).collect();
    if !of_server.is_empty() {
        return Ok(of_server);
    }
    let p = PathBuf::from(arg);
    if p.is_file() {
        return Ok(vec![Rec {
            id: p.display().to_string(),
            server: p.file_stem().and_then(|s| s.to_str()).unwrap_or("recording").to_string(),
            calls: count_calls(&p),
            bytes: std::fs::metadata(&p).map_or(0, |m| m.len()),
            path: p,
        }]);
    }
    bail!("No recording called {arg} for this project. `geo mcp record --list` shows the ones there are.")
}

/// The lines of a recording that parse; a torn last line (the proxy was stopped) is ignored.
pub fn read(path: &Path) -> Result<Vec<J>> {
    Ok(std::fs::read_to_string(path)
        .with_context(|| path.display().to_string())?
        .lines()
        .filter_map(|l| serde_json::from_str::<J>(l).ok())
        .collect())
}

// ------------------------------------------------------------------------------------------------ tape

/// The writer of one recording. Created by a proxy in record mode, or by the HTTP forward proxy.
pub struct Tape {
    path: PathBuf,
    header: J,
    expires_ms: Option<u64>,
    state: Mutex<TapeState>,
}

#[derive(Default)]
struct TapeState {
    started: bool,
    ended: bool,
    bytes: u64,
    /// MCP requests waiting for their answer: id -> (method, params, when).
    pending: HashMap<String, (String, J, Instant)>,
}

impl Tape {
    pub fn new(home: &Path, project: &Path, server: &str, kind: &str, expires_ms: Option<u64>) -> Tape {
        let t = now_ms();
        let path =
            project_dir(home, project).join(clean(server)).join(format!("{}-{}.jsonl", stamp(t), std::process::id()));
        let header = json!({"kind": "start", "v": 1, "recording": kind, "server": server, "project": project.display().to_string(),
            "started_ms": t, "expires_ms": expires_ms,
            "redaction": "values under credential-like keys, keys and tokens, card numbers and emails are replaced before writing; headers are not kept"});
        Tape { path, header, expires_ms, state: Mutex::new(TapeState::default()) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// For a REST recording: the address that was forwarded to (`host:port`), kept so a check can find the service
    /// the twin stands in for.
    pub fn with_upstream(mut self, upstream: &str) -> Tape {
        self.header["upstream"] = json!(upstream);
        self
    }

    /// True once the time is up (or the file is full): nothing more is written.
    pub fn ended(&self) -> bool {
        self.stopped(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn stopped(&self, st: &mut TapeState) -> bool {
        if !st.ended && (self.expires_ms.is_some_and(|e| now_ms() >= e) || st.bytes > MAX_BYTES) {
            st.ended = true;
            st.pending.clear();
            eprintln!("geo mcp: recording ended, so nothing more is written. The server is back in pass mode.");
        }
        st.ended
    }

    fn append(&self, st: &mut TapeState, v: &J) {
        if self.stopped(st) {
            return;
        }
        let mut text = String::new();
        if !st.started {
            if let Some(d) = self.path.parent()
                && std::fs::create_dir_all(d).is_err()
            {
                return;
            }
            text.push_str(&self.header.to_string());
            text.push('\n');
            st.started = true;
        }
        text.push_str(&v.to_string());
        text.push('\n');
        let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.path) else { return };
        if f.write_all(text.as_bytes()).is_ok() {
            st.bytes += text.len() as u64;
        }
    }

    /// A line the client wrote to the server: remember `tools/list` and `tools/call` until they are answered.
    pub fn request(&self, line: &str) {
        if !(line.contains("tools/list") || line.contains("tools/call")) {
            return;
        }
        let Ok(v) = serde_json::from_str::<J>(line) else { return };
        let m = v["method"].as_str().unwrap_or("");
        if !matches!(m, "tools/list" | "tools/call") || v["id"].is_null() {
            return;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.pending.len() < 1000 {
            st.pending.insert(v["id"].to_string(), (m.to_string(), v["params"].clone(), Instant::now()));
        }
    }

    /// A line the server wrote: if it answers a remembered request, write the call.
    pub fn reply(&self, line: &str) {
        let Ok(v) = serde_json::from_str::<J>(line) else { return };
        if v.get("method").is_some() || v["id"].is_null() {
            return;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some((method, params, at)) = st.pending.remove(&v["id"].to_string()) else { return };
        let mut rec = json!({"kind": method, "t_ms": now_ms(), "ms": at.elapsed().as_millis() as u64});
        if method == "tools/call" {
            rec["tool"] = params["name"].clone();
            rec["arguments"] = redact(&params["arguments"]);
            if let Some(e) = v.get("error") {
                rec["error"] = redact(e);
            } else {
                rec["result"] = redact(&v["result"]);
            }
        } else if let Some(e) = v.get("error") {
            rec["error"] = redact(e);
        } else {
            rec["tools"] = redact(&v["result"]["tools"]);
        }
        self.append(&mut st, &rec);
    }

    /// One HTTP exchange.
    pub fn http(&self, method: &str, target: &str, req_body: &[u8], status: u16, resp_body: &[u8], ms: u64) {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let path: Vec<String> =
            path.split('/').map(|s| if looks_like_credential(s) { SECRET.into() } else { redact_str(s) }).collect();
        let query: Vec<String> = query
            .split('&')
            .filter(|s| !s.is_empty())
            .map(|kv| match kv.split_once('=') {
                Some((k, _)) if is_secret_key(k) => format!("{k}={SECRET}"),
                Some((k, v)) => format!("{k}={}", redact_str(v)),
                None => kv.to_string(),
            })
            .collect();
        let rec = json!({"kind": "http", "t_ms": now_ms(), "ms": ms, "method": method, "path": path.join("/"),
            "query": query.join("&"), "status": status, "request": body_value(req_body), "response": body_value(resp_body)});
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.append(&mut st, &rec);
    }
}

fn body_value(b: &[u8]) -> J {
    if b.is_empty() {
        return J::Null;
    }
    if let Ok(v) = serde_json::from_slice::<J>(b) {
        return redact(&v);
    }
    let t = String::from_utf8_lossy(&b[..b.len().min(MAX_BODY_TEXT)]);
    J::String(redact_str(&t))
}

// ------------------------------------------------------------------------------------ HTTP forward proxy

/// Parsed `--http <base-url>` target (`http://` or `https://`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpTarget {
    /// TCP `host:port` to connect to.
    pub upstream: String,
    /// Path prefix without a trailing slash (`""` or `"/api"`).
    pub prefix: String,
    /// `Some(authority)` (e.g. `"api.example.com"` or `"api.example.com:8443"`) when forwarding over TLS.
    pub tls: Option<String>,
}

/// Certificates trusted for `https://` upstreams besides the system roots (tests pass their test CA).
#[derive(Clone, Debug, Default)]
pub struct Trust {
    pub extra_ca_pem: Option<Vec<u8>>,
}

fn split_authority_port(authority: &str) -> (&str, Option<&str>) {
    match authority.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(':') && !p.is_empty() && !p.contains(']') && p.chars().all(|c| c.is_ascii_digit()) => {
            (h, Some(p))
        }
        _ => (authority, None),
    }
}

/// Parse `--http <base-url>`: accepts `http://host[:port][/prefix]` and `https://host[:port][/prefix]` (D66).
pub fn parse_target(base: &str) -> Result<HttpTarget> {
    let (https, rest) = match (base.strip_prefix("https://"), base.strip_prefix("http://")) {
        (Some(r), _) => (true, r),
        (None, Some(r)) => (false, r),
        _ => bail!("{base} is not an http or https address like http://127.0.0.1:8080 or https://api.example.com"),
    };
    let (authority, prefix) = rest.split_once('/').map_or((rest, ""), |(h, p)| (h, p));
    let (host, port) = split_authority_port(authority);
    anyhow::ensure!(!host.is_empty(), "{base} has no host");
    let upstream = match port {
        Some(_) => authority.to_string(),
        None => format!("{authority}:{}", if https { 443 } else { 80 }),
    };
    let prefix = if prefix.is_empty() { String::new() } else { format!("/{}", prefix.trim_end_matches('/')) };
    Ok(HttpTarget { upstream, prefix, tls: https.then(|| authority.to_string()) })
}

/// Where `--http <base-url>` forwards to: `(host:port, path prefix)`.
pub fn parse_base(base: &str) -> Result<(String, String)> {
    let t = parse_target(base)?;
    Ok((t.upstream, t.prefix))
}

/// TLS client configuration for `https://` upstreams, trusting the system's certificate authorities
/// (and `trust.extra_ca_pem`, in tests).
pub fn client_config(trust: &Trust) -> Result<Arc<rustls::ClientConfig>> {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if let Some(pem) = &trust.extra_ca_pem {
        for c in CertificateDer::pem_slice_iter(pem) {
            roots.add(c?)?;
        }
    }
    anyhow::ensure!(!roots.is_empty(), "no trusted certificate authorities are available on this system");
    let cfg =
        rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
    Ok(Arc::new(cfg))
}

fn fetch_upstream(
    target: &HttpTarget,
    tls_cfg: Option<&Arc<rustls::ClientConfig>>,
    req: &Request,
) -> std::io::Result<Response> {
    if let (Some(authority), Some(cfg)) = (&target.tls, tls_cfg) {
        let (host, _) = split_authority_port(authority);
        let sni = host.trim_start_matches('[').trim_end_matches(']');
        let server_name = rustls::pki_types::ServerName::try_from(sni.to_string())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("upstream name {sni}: {e}")))?;
        let tcp = TcpStream::connect(&target.upstream)?;
        let conn = rustls::ClientConnection::new(cfg.clone(), server_name).map_err(std::io::Error::other)?;
        let mut tls_stream = rustls::StreamOwned::new(conn, tcp);
        write_request(&mut tls_stream, req)?;
        read_response(&mut BufReader::new(tls_stream))
    } else {
        fetch(&target.upstream, req)
    }
}

fn serve_one(c: TcpStream, target: &HttpTarget, tls_cfg: Option<&Arc<rustls::ClientConfig>>, tape: &Tape) {
    let _ = c.set_nonblocking(false);
    let Ok(mut out) = c.try_clone() else { return };
    let mut r = BufReader::new(c);
    while let Ok(Some(mut req)) = read_request(&mut r) {
        let orig_target = req.path.clone();
        let started = Instant::now();
        req.path = format!("{}{}", target.prefix, req.path);
        // No compression, so what is recorded can be read; the client's Host is the upstream's.
        req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("accept-encoding") && !k.eq_ignore_ascii_case("host"));
        let host_header = target.tls.as_deref().unwrap_or(&target.upstream);
        req.headers.push(("Host".into(), host_header.to_string()));
        let resp = fetch_upstream(
            target,
            tls_cfg,
            &Request {
                method: req.method.clone(),
                path: req.path.clone(),
                headers: req.headers.clone(),
                body: req.body.clone(),
            },
        )
        .unwrap_or_else(|e| json_response(502, &json!({"error": format!("the service could not be reached: {e}")})));
        tape.http(&req.method, &orig_target, &req.body, resp.status, &resp.body, started.elapsed().as_millis() as u64);
        let resp = Response { status: resp.status, headers: resp.headers, body: resp.body };
        let close =
            req.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("connection") && v.eq_ignore_ascii_case("close"));
        if write_response(&mut out, &resp).is_err() || close {
            return;
        }
    }
}

/// Run the forward proxy for an [`HttpTarget`] (plain HTTP or HTTPS) until `stop` is set or the tape ends.
/// `listener` must be bound to a loopback address.
pub fn http_proxy_target(
    listener: TcpListener,
    target: &HttpTarget,
    tape: Arc<Tape>,
    stop: &AtomicBool,
) -> Result<()> {
    http_proxy_target_trusting(listener, target, &Trust::default(), tape, stop)
}

/// [`http_proxy_target`] with extra CA certificates trusted for `https://` upstreams (tests only).
pub fn http_proxy_target_trusting(
    listener: TcpListener,
    target: &HttpTarget,
    trust: &Trust,
    tape: Arc<Tape>,
    stop: &AtomicBool,
) -> Result<()> {
    anyhow::ensure!(
        listener.local_addr()?.ip().is_loopback(),
        "the recording proxy listens on the loopback address only"
    );
    let tls_cfg = if target.tls.is_some() { Some(client_config(trust)?) } else { None };
    listener.set_nonblocking(true)?;
    let target = target.clone();
    while !stop.load(Ordering::SeqCst) && !tape.ended() {
        match listener.accept() {
            Ok((c, peer)) if peer.ip().is_loopback() => {
                let (target, tls_cfg, tape) = (target.clone(), tls_cfg.clone(), tape.clone());
                std::thread::spawn(move || serve_one(c, &target, tls_cfg.as_ref(), &tape));
            }
            Ok(_) => {}
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
    Ok(())
}

/// Run the forward proxy until `stop` is set or the tape ends. `listener` must be bound to a loopback address.
pub fn http_proxy(
    listener: TcpListener,
    upstream: &str,
    prefix: &str,
    tape: Arc<Tape>,
    stop: &AtomicBool,
) -> Result<()> {
    let target = HttpTarget { upstream: upstream.to_string(), prefix: prefix.to_string(), tls: None };
    http_proxy_target(listener, &target, tape, stop)
}

// ------------------------------------------------------------------------------------------------ twins

pub fn twin_dir(home: &Path) -> PathBuf {
    home.join("mcp").join("twins")
}

pub fn save_twin(home: &Path, doc: &J) -> Result<PathBuf> {
    let name = doc["name"].as_str().context("a twin has a name")?;
    let p = twin_dir(home).join(format!("{}.json", clean(name)));
    write_atomic(&p, (serde_json::to_string_pretty(doc)? + "\n").as_bytes())?;
    Ok(p)
}

pub fn load_twin(home: &Path, name: &str) -> Result<J> {
    let name = name.strip_prefix("twin:").unwrap_or(name);
    let p = twin_dir(home).join(format!("{}.json", clean(name)));
    let t = std::fs::read_to_string(&p).with_context(|| {
        format!("There is no twin called {name}. `geo mcp twin --list` shows the ones there are, and `geo mcp twin <recording>` makes one.")
    })?;
    serde_json::from_str(&t).with_context(|| format!("{} is not a twin file", p.display()))
}

pub fn list_twins(home: &Path) -> Vec<J> {
    let mut v: Vec<J> = std::fs::read_dir(twin_dir(home))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|t| serde_json::from_str(&t).ok())
        .collect();
    v.sort_by_key(|t: &J| t["name"].as_str().unwrap_or("").to_string());
    v
}

/// The twins a person named for this run (`geo check --pack twin:<name>`), kept for the life of the process because the
/// check that reads them runs in this process.
static ASKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn ask_for(names: Vec<String>) {
    *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = names;
}

pub fn asked() -> Vec<String> {
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The text each twin was last registered from, so a twin learned again while the process lives is registered again.
static REGISTERED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

fn register_twin(doc: &J) -> Result<()> {
    let name = doc["pack"]["name"].as_str().unwrap_or_default().to_string();
    let text = doc.to_string();
    let mut reg = REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
    if reg.iter().any(|(n, t)| *n == name && *t == text) && geo_infer::packs::by_name(&name).is_some() {
        return Ok(());
    }
    geo_infer::twin::register(doc).map_err(anyhow::Error::msg)?;
    reg.retain(|(n, _)| *n != name);
    reg.push((name, text));
    Ok(())
}

fn strings(v: &J) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(String::from).collect()
}

/// Was a twin recorded in this project? Both sides are compared as real paths (`/tmp` and `/private/tmp` are one).
fn same_project(recorded: &str, root: &Path) -> bool {
    let a = Path::new(recorded);
    a == root || a.canonicalize().ok().is_some_and(|c| c == root.canonicalize().unwrap_or_else(|_| root.to_path_buf()))
}

/// The twins a check of `root` may use, registered for this process: the ones named (`twin:<name>`, which must exist),
/// and every twin learned from a recording of this project's own servers. Whether one answers a tool is for inference
/// to decide, from the tools the project calls.
pub fn twins_for(home: &Path, root: &Path, named: &[String]) -> Result<Vec<geo_infer::TwinUse>> {
    let mut out: Vec<geo_infer::TwinUse> = vec![];
    let mut take = |doc: &J, named: bool| -> Result<()> {
        register_twin(doc)?;
        let pack = doc["pack"]["name"].as_str().unwrap_or_default().to_string();
        if let Some(t) = out.iter_mut().find(|t| t.pack == pack) {
            t.named |= named;
            return Ok(());
        }
        out.push(geo_infer::TwinUse {
            pack,
            provider: doc["pack"]["providers"][0].as_str().unwrap_or_default().to_string(),
            label: doc["label"].as_str().unwrap_or_default().to_string(),
            named,
            rest: doc["rest"] == true,
            servers: strings(&doc["origin"]["servers"]),
            upstreams: strings(&doc["origin"]["upstreams"]),
        });
        Ok(())
    };
    for n in named {
        take(&load_twin(home, n)?, true)?;
    }
    for doc in list_twins(home) {
        if strings(&doc["origin"]["projects"]).iter().any(|p| same_project(p, root)) {
            take(&doc, false)?;
        }
    }
    Ok(out)
}

/// Make `twin:<name>` known to this process (a no-op for any other pack name).
pub fn ensure(home: &Path, pack: &str) -> Result<()> {
    if pack.starts_with("twin:") && geo_infer::packs::by_name(pack).is_none() {
        let doc = load_twin(home, pack)?;
        geo_infer::twin::register(&doc).map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_cards_and_emails_are_replaced_and_ordinary_values_are_not() {
        let v = json!({
            "api_key": "abc123", "Authorization": "Bearer abcdefgh", "note": "paid by 4242 4242 4242 4242 today",
            "contact": "write to ann@example.com, thanks", "order": "ord_1001", "total": 8000, "card": 4242424242424242u64,
            "ref": "1234 5678 9012 3456", "nested": {"token": "t", "list": ["sk_live_abc", "plain", "ghp_xyz"]},
            "url": "postgres://u:hunter2@db/x", "n": null, "ok": true});
        let r = redact(&v);
        assert_eq!(r["api_key"], SECRET);
        assert_eq!(r["Authorization"], SECRET);
        assert_eq!(r["note"], format!("paid by {CARD} today"));
        assert_eq!(r["contact"], format!("write to {EMAIL}, thanks"));
        assert_eq!(r["card"], CARD);
        assert_eq!(r["ref"], "1234 5678 9012 3456", "digits that fail the Luhn check are not a card");
        assert_eq!(r["nested"]["token"], SECRET);
        assert_eq!(r["nested"]["list"], json!([SECRET, "plain", SECRET]));
        assert!(!r["url"].as_str().unwrap().contains("hunter2"), "{}", r["url"]);
        for kept in ["order", "total", "n", "ok"] {
            assert_eq!(r[kept], v[kept], "{kept}");
        }
        assert!(!r.to_string().contains("ann@"));
        assert!(!r.to_string().contains("4242"));
    }

    #[test]
    fn dates_are_utc() {
        assert_eq!(stamp(1_793_145_600_000), "20261028T000000Z");
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil(951_782_400_000).0, 2000);
    }

    #[test]
    fn a_tape_keeps_calls_redacted_stops_at_its_time_and_a_recording_can_be_listed_and_deleted() {
        let d = tempfile::tempdir().unwrap();
        let proj = d.path().join("proj");
        let tape = Tape::new(d.path(), &proj, "orders", "mcp", Some(now_ms() + 60_000));
        tape.request(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#);
        tape.reply(r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"get_order"}]}}"#);
        tape.request(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_order","arguments":{"order_id":"o1","api_key":"k"}}}"#);
        tape.request(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        tape.reply(r#"{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"mail ann@example.com"}]}}"#);
        tape.reply(r#"{"jsonrpc":"2.0","id":9,"result":{}}"#);
        let lines = read(tape.path()).unwrap();
        assert_eq!(
            lines.iter().map(|l| l["kind"].as_str().unwrap()).collect::<Vec<_>>(),
            ["start", "tools/list", "tools/call"]
        );
        assert_eq!(lines[2]["arguments"], json!({"order_id": "o1", "api_key": SECRET}));
        assert!(lines[2]["result"].to_string().contains(EMAIL));
        assert!(lines[2]["t_ms"].as_u64().unwrap() > 0);
        let all = list(d.path(), &proj);
        assert_eq!((all.len(), all[0].calls, all[0].server.as_str()), (1, 1, "orders"));
        assert_eq!(resolve(d.path(), &proj, "orders").unwrap().len(), 1, "a server name stands for its recordings");
        assert!(resolve(d.path(), &proj, "nope").is_err());
        delete(d.path(), &proj, &all[0].id).unwrap();
        assert!(list(d.path(), &proj).is_empty());
        assert!(delete(d.path(), &proj, "orders/x").is_err());

        // Time's up: the line after the end is not written.
        let t = Tape::new(d.path(), &proj, "late", "mcp", Some(now_ms() + 30));
        t.request(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"a","arguments":{}}}"#);
        t.reply(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#);
        std::thread::sleep(std::time::Duration::from_millis(60));
        t.request(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"b","arguments":{}}}"#);
        t.reply(r#"{"jsonrpc":"2.0","id":2,"result":{}}"#);
        assert!(t.ended());
        let kept = read(t.path()).unwrap();
        assert_eq!(kept.iter().filter(|l| l["kind"] == "tools/call").count(), 1, "{kept:?}");
        assert_eq!(kept.last().unwrap()["tool"], "a");
    }

    #[test]
    fn parse_target_accepts_http_and_https_and_rejects_invalid_urls() {
        assert_eq!(
            parse_target("https://api.example.com").unwrap(),
            HttpTarget {
                upstream: "api.example.com:443".into(),
                prefix: String::new(),
                tls: Some("api.example.com".into()),
            }
        );
        assert_eq!(
            parse_target("https://x.internal:8443/v1/").unwrap(),
            HttpTarget {
                upstream: "x.internal:8443".into(),
                prefix: "/v1".into(),
                tls: Some("x.internal:8443".into()),
            }
        );
        assert_eq!(
            parse_target("http://10.0.0.5:8080/api/").unwrap(),
            HttpTarget { upstream: "10.0.0.5:8080".into(), prefix: "/api".into(), tls: None }
        );
        assert_eq!(parse_base("https://x.internal/api").unwrap(), ("x.internal:443".into(), "/api".into()));
        assert!(parse_target("ftp://x.internal").unwrap_err().to_string().contains("not an http or https address"));
        assert!(parse_target("https://").unwrap_err().to_string().contains("has no host"));

        // Tape HTTP redaction keeps secrets, query params, and emails redacted without needing a socket.
        let d = tempfile::tempdir().unwrap();
        let tape = Tape::new(d.path(), Path::new("/p"), "https-svc", "http", Some(now_ms() + 60_000));
        tape.http(
            "POST",
            "/orders/sk_live_abc123?api_key=zz&page=2",
            br#"{"password":"p","note":"card 4242 4242 4242 4242"}"#,
            201,
            br#"{"email":"bo@example.com","id":7}"#,
            12,
        );
        let lines = read(tape.path()).unwrap();
        assert_eq!(lines[1]["path"], format!("/orders/{SECRET}"));
        assert_eq!(lines[1]["query"], format!("api_key={SECRET}&page=2"));
        assert_eq!(lines[1]["request"]["password"], SECRET);
        assert_eq!(lines[1]["request"]["note"], format!("card {CARD}"));
        assert_eq!(lines[1]["response"]["email"], EMAIL);

        // TLS client config builds with a test CA PEM.
        let (_, ca_path) = geo_models::standin::tls_for("localhost", d.path());
        let trust = Trust { extra_ca_pem: Some(std::fs::read(&ca_path).unwrap()) };
        assert!(client_config(&trust).is_ok());
    }

    #[test]
    fn the_http_proxy_forwards_records_redacted_over_http_and_https() {
        assert_eq!(parse_base("http://10.0.0.5:8080/api/").unwrap(), ("10.0.0.5:8080".to_string(), "/api".to_string()));
        let up = TcpListener::bind("127.0.0.1:0").unwrap();
        let up_addr = up.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            while let Ok((c, _)) = up.accept() {
                let mut out = c.try_clone().unwrap();
                let mut r = BufReader::new(c);
                if let Ok(Some(req)) = read_request(&mut r) {
                    let _ = write_response(
                        &mut out,
                        &json_response(201, &json!({"path": req.path, "email": "bo@example.com", "id": 7})),
                    );
                }
            }
        });
        let d = tempfile::tempdir().unwrap();
        let tape = Arc::new(Tape::new(d.path(), Path::new("/p"), "svc", "http", Some(now_ms() + 60_000)));
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let (t2, s2, u2) = (tape.clone(), stop.clone(), up_addr.clone());
        let h = std::thread::spawn(move || http_proxy(l, &u2, "/api", t2, &s2));
        let r = fetch(
            &addr,
            &Request {
                method: "POST".into(),
                path: "/orders?api_key=zz&page=2".into(),
                headers: vec![("Authorization".into(), "Bearer abcdefghij".into())],
                body: br#"{"note":"hi","password":"p"}"#.to_vec(),
            },
        )
        .unwrap();
        assert_eq!(r.status, 201);
        assert!(String::from_utf8_lossy(&r.body).contains("/api/orders"), "the prefix is added on the way out");
        stop.store(true, Ordering::SeqCst);
        h.join().unwrap().unwrap();
        let lines = read(tape.path()).unwrap();
        let rec = &lines[1];
        assert_eq!(
            (rec["method"].as_str(), rec["path"].as_str(), rec["status"].as_u64()),
            (Some("POST"), Some("/orders"), Some(201))
        );
        assert_eq!(rec["query"], format!("api_key={SECRET}&page=2"));
        assert_eq!(rec["request"]["password"], SECRET);
        assert_eq!(rec["response"]["email"], EMAIL);
        assert!(!lines.iter().any(|l| l.to_string().contains("abcdefghij")), "headers are never kept");

        // HTTPS upstream forwarding (D66): forwards over TLS with trusted CA and redacts secrets.
        let (srv_cfg, ca_path) = geo_models::standin::tls_for("localhost", d.path());
        let server = geo_models::standin::serve(
            Some(srv_cfg),
            Box::new(|s| (200, json!({"path": s.path, "email": "alice@example.com", "ok": true}))),
        );
        let https_target = parse_target(&format!("https://localhost:{}/v2", server.port)).unwrap();
        let https_tape = Arc::new(Tape::new(d.path(), Path::new("/p"), "https-svc", "http", Some(now_ms() + 60_000)));
        let hl = TcpListener::bind("127.0.0.1:0").unwrap();
        let haddr = hl.local_addr().unwrap().to_string();
        let hstop = Arc::new(AtomicBool::new(false));
        let trust = Trust { extra_ca_pem: Some(std::fs::read(&ca_path).unwrap()) };
        let (ht2, hs2, tg2) = (https_tape.clone(), hstop.clone(), https_target.clone());
        let hh = std::thread::spawn(move || http_proxy_target_trusting(hl, &tg2, &trust, ht2, &hs2));
        let hr = fetch(
            &haddr,
            &Request {
                method: "POST".into(),
                path: "/refunds?token=secret123".into(),
                headers: vec![("Authorization".into(), "Bearer sk-top-secret".into())],
                body: br#"{"order_id":"o-1","api_key":"k-secret"}"#.to_vec(),
            },
        )
        .unwrap();
        assert_eq!(hr.status, 200);
        assert!(String::from_utf8_lossy(&hr.body).contains("/v2/refunds"));
        hstop.store(true, Ordering::SeqCst);
        hh.join().unwrap().unwrap();
        let hlines = read(https_tape.path()).unwrap();
        assert_eq!(hlines[1]["request"]["api_key"], SECRET);
        assert_eq!(hlines[1]["response"]["email"], EMAIL);
        assert!(!hlines.iter().any(|l| l.to_string().contains("sk-top-secret")));
    }

    #[test]
    fn a_check_finds_the_twins_learned_from_its_own_project_and_the_ones_named_and_refuses_a_missing_one() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let proj = d.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let proj = proj.canonicalize().unwrap();
        let rec = |server: &str, project: &Path| {
            vec![
                json!({"kind": "start", "recording": "mcp", "server": server, "project": project.display().to_string()}),
                json!({"kind": "tools/call", "tool": "get_order", "arguments": {"order_id": "o1"},
                    "result": {"structuredContent": {"id": "o1", "status": "paid"}}}),
            ]
        };
        let mine = geo_infer::twin::learn("mine", &[("a".into(), rec("orders", &proj))], "2026-10-29").unwrap();
        let other = geo_infer::twin::learn(
            "other",
            &[("a".into(), rec("billing", Path::new("/somewhere/else")))],
            "2026-10-29",
        )
        .unwrap();
        save_twin(&home, &mine).unwrap();
        save_twin(&home, &other).unwrap();
        let t = twins_for(&home, &proj, &[]).unwrap();
        assert_eq!(t.iter().map(|x| (x.pack.as_str(), x.named)).collect::<Vec<_>>(), [("twin:mine", false)]);
        assert_eq!(t[0].servers, ["orders"]);
        assert_eq!(t[0].label, "learned from 1 recorded call on 2026-10-29");
        // Named: the other project's twin too, and a twin that does not exist is a plain error.
        let t = twins_for(&home, &proj, &["twin:other".to_string(), "twin:mine".to_string()]).unwrap();
        assert_eq!(
            t.iter().map(|x| (x.pack.as_str(), x.named)).collect::<Vec<_>>(),
            [("twin:other", true), ("twin:mine", true)]
        );
        let e = twins_for(&home, &proj, &["twin:nope".to_string()]).unwrap_err().to_string();
        assert!(e.contains("There is no twin called nope"), "{e}");
        // The same folder spelled through a symbolic link is the same project.
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&proj, &link).unwrap();
        assert!(same_project(&link.display().to_string(), &proj));
    }
}
