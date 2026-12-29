//! Bounded, synchronous HTTP/1.1 + rustls transport helper for Layer-3 CLI
//! drivers (`geo bench` live providers & HTTP-agent targets, BYOC health probes).
//!
//! Reuses the same `rustls` (ring) + native trust roots, `Connection: close`,
//! no-redirect, wall-time deadline, and `MAX_RESPONSE_BYTES` bounds used by the
//! model provider adapters.

use crate::openai::{Base, http_exchange_raw};
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Parsed HTTP/HTTPS endpoint URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUrl {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    /// `host` or `host:port` when explicitly specified.
    pub host_header: String,
    /// Request target starting with `/` (including any query string).
    pub target: String,
}

/// Bounded HTTP response returned by [`exchange`].
#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    /// Lowercase header names and raw values.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Returns `true` for loopback hosts (`127.0.0.1`, `localhost`, `::1`, `127.*`).
pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    matches!(h.as_str(), "127.0.0.1" | "localhost" | "::1") || h.starts_with("127.")
}

/// Parses an `http://` or `https://` URL (supporting optional query strings,
/// rejecting embedded credentials, whitespace, and fragments).
pub fn parse_url(url: &str) -> Result<ParsedUrl, String> {
    let trimmed = url.trim();
    let (tls, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("{trimmed}: expected https://... or http://127.0.0.1:..."));
    };
    if rest.contains('#') || rest.contains(char::is_whitespace) {
        return Err(format!("{trimmed}: URL must not contain whitespace or '#' fragment"));
    }
    let (auth, path_and_query) = match rest.find(['/', '?']) {
        Some(idx) => {
            let (a, p) = rest.split_at(idx);
            if p.starts_with('?') {
                (a, format!("/{p}"))
            } else {
                (a, p.to_string())
            }
        }
        None => (rest, "/".to_string()),
    };
    if auth.is_empty() || auth.contains('@') {
        return Err(format!("{trimmed}: URL authority must be host[:port] without embedded credentials"));
    }
    let auth_lower = auth.to_ascii_lowercase();
    let (host, explicit_port) = if auth_lower.starts_with('[') {
        let Some(end) = auth_lower.find(']') else {
            return Err(format!("{trimmed}: unclosed IPv6 bracket"));
        };
        let h = auth_lower[..=end].to_string();
        let after = &auth_lower[end + 1..];
        let p = if after.is_empty() {
            None
        } else if let Some(port_str) = after.strip_prefix(':') {
            Some(port_str.parse::<u16>().map_err(|_| format!("{trimmed}: invalid port"))?)
        } else {
            return Err(format!("{trimmed}: invalid IPv6 host authority"));
        };
        (h, p)
    } else {
        match auth_lower.rsplit_once(':') {
            Some((h, p)) if !p.is_empty() => (
                h.to_string(),
                Some(p.parse::<u16>().map_err(|_| format!("{trimmed}: invalid port"))?),
            ),
            _ => (auth_lower.clone(), None),
        }
    };
    let port = explicit_port.unwrap_or(if tls { 443 } else { 80 });
    let host_header = explicit_port.map_or_else(|| host.clone(), |p| format!("{host}:{p}"));
    Ok(ParsedUrl {
        tls,
        host,
        port,
        host_header,
        target: path_and_query,
    })
}

/// Joins a base URL (e.g. `http://127.0.0.1:8080/v1`) and a relative endpoint
/// path (e.g. `/chat/completions`).
pub fn join_url(base_url: &str, suffix: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let suf = suffix.trim_start_matches('/');
    format!("{base}/{suf}")
}

/// Executes one bounded HTTP/HTTPS request with a strict wall-time timeout.
pub fn exchange(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    payload: Option<&str>,
    timeout_ms: u64,
    ca_file: Option<&Path>,
) -> Result<HttpResponse, String> {
    let parsed = parse_url(url)?;
    let base = Base {
        tls: parsed.tls,
        host: parsed.host,
        port: parsed.port,
        prefix: String::new(),
        label: parsed.host_header,
    };
    let tls_cell = OnceLock::new();
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(100));
    let resp = http_exchange_raw(
        &base,
        None,
        ca_file,
        &tls_cell,
        method,
        &parsed.target,
        headers,
        payload,
        deadline,
    )?;
    Ok(HttpResponse {
        status: resp.code,
        headers: resp.headers,
        body: resp.body,
    })
}
