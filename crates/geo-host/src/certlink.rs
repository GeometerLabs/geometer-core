//! Shareable certificate links (U22, docs/plans/certificate-links.md).
//!
//! A person may publish one certificate to a link service. Nothing is sent unless the person asks for it on
//! that certificate (`geo certificate publish`, or the Publish button): this module is the only place the host
//! sends a certificate anywhere, and every send goes through [`publish`] or [`unpublish`].
//!
//! What is published is the *public package* of the report ([`crate::assessment::public_package`]): the
//! redacted public copy, the evidence that may leave the computer, the signed status, the issuer's public key
//! and key log. The package is one JSON document built the same way every time; the link id is the SHA-256 of
//! those exact bytes, so the preview, the upload and the link are about the same bytes.
//!
//! Ownership has no account: a request is signed with the key that signed the certificate. The service checks
//! the signature, that the key is one of the certificate's signing keys, and (for a delete) that it is the key
//! stored at publish time. The service stores the package and does not check the certificate; it says so.

use crate::assessment::{self as asmt, Issued};
use crate::home::Home;
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use sha2::{Digest as _, Sha256};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Until the owner sets up hosting this is a placeholder on a reserved name that never resolves. Nothing is
/// sent to it: [`publish`] refuses before opening a connection.
pub const DEFAULT_SERVICE: &str = "https://links.geometer.invalid";
/// The most a package may hold. The service refuses more (and so does the preview).
pub const MAX_PACKAGE_BYTES: usize = 512 * 1024;
/// Records of what was published from this computer: link id to [`Published`].
pub const NS_LINKS: &str = "certificate-links";
/// The bytes every request signature covers start with this tag.
pub const DOMAIN: &str = "geo-certificate-link/1\n";
/// The package format name.
pub const FORMAT: &str = "geometer.certificate-link";

/// What this computer remembers about a published certificate, so that it can be removed later.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Published {
    /// The link id (URL-safe SHA-256 of the package).
    pub link: String,
    /// The report the person chose.
    pub assessment: String,
    /// The public copy that was uploaded (its own id).
    pub published_report: String,
    pub service: String,
    pub key: String,
    pub published_ms: u64,
    pub bytes: usize,
}

/// One HTTP exchange. Tests use an in-memory one; [`HttpTransport`] is the real one.
pub trait Transport {
    fn send(&self, method: &str, url: &str, body: Option<&[u8]>) -> Result<(u16, Vec<u8>)>;
}

/// The built package and what the preview shows about it.
pub struct Prepared {
    pub payload: Vec<u8>,
    pub id: String,
    pub row: Issued,
    pub key_id: String,
    pub public_key_hex: String,
    pub files: Vec<(String, usize)>,
    pub withheld: usize,
    pub summary: J,
}

pub fn link_id(payload: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(payload))
}

/// Build the package for a report. Pure with respect to the network.
pub fn prepare(home: &Home, assessment_id: &str) -> Result<Prepared> {
    let pkg = asmt::public_package(home, assessment_id)?;
    let mut files = vec![];
    let mut listed = vec![];
    for (path, bytes) in &pkg.files {
        listed.push((path.clone(), bytes.len()));
        files.push(json!({
            "path": path, "size": bytes.len(),
            "sha256": hex::encode(Sha256::digest(bytes)), "data_b64": STANDARD.encode(bytes),
        }));
    }
    let doc = json!({"format": FORMAT, "v": 1, "files": files});
    let payload = serde_json::to_vec(&doc)?;
    if payload.len() > MAX_PACKAGE_BYTES {
        bail!(
            "this certificate is too large to publish ({} KB; the limit is {} KB). Nothing was sent.",
            payload.len() / 1024,
            MAX_PACKAGE_BYTES / 1024
        );
    }
    let summary = asmt::public_summary(home, &pkg.row)?;
    Ok(Prepared {
        id: link_id(&payload),
        payload,
        key_id: pkg.key.key.to_string(),
        public_key_hex: hex::encode(&pkg.key.public_key.0),
        files: listed,
        withheld: pkg.withheld,
        row: pkg.row,
        summary,
    })
}

fn host_of(service: &str) -> &str {
    service.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("")
}

fn is_placeholder(service: &str) -> bool {
    host_of(service).rsplit_once(':').map_or(host_of(service), |(h, _)| h).ends_with(".invalid")
}

fn check_service(service: &str) -> Result<String> {
    let s = service.trim().trim_end_matches('/').to_string();
    if is_placeholder(&s) {
        bail!(
            "Certificate links are not switched on yet: no service is set up. Nothing was sent. If you run your own service, pass its address with --to."
        );
    }
    let loopback =
        matches!(host_of(&s).rsplit_once(':').map_or(host_of(&s), |(h, _)| h), "127.0.0.1" | "localhost" | "[::1]");
    if !(s.starts_with("https://") || (s.starts_with("http://") && loopback)) {
        bail!("{s}: the service address must start with https:// (http:// is only for this computer)");
    }
    Ok(s)
}

/// Exactly what Publish will do, in words and numbers. Reads the package; sends nothing.
pub fn preview(p: &Prepared, service: &str) -> J {
    let m = &p.summary;
    let total: usize = p.files.iter().map(|f| f.1).sum();
    let svc = service.trim().trim_end_matches('/');
    json!({
        "service": svc,
        "ready": !is_placeholder(svc),
        "link_id": p.id,
        "link": format!("{svc}/c/{}#k={}", p.id, p.key_id),
        "digest": p.id,
        "report": p.row.id,
        "files": p.files.iter().map(|(n, s)| json!({"path": n, "bytes": s})).collect::<Vec<_>>(),
        "bytes": p.payload.len(),
        "files_bytes": total,
        "withheld": p.withheld,
        "title": m["headline"],
        "outcome": m["outcome_words"],
        "rules": m["rules"].as_array().into_iter().flatten().map(|r| json!({"rule": r["rule"], "statement": r["statement"]})).collect::<Vec<_>>(),
        "code_version": p.row.subject,
        "key_id": p.key_id,
        "key_fingerprint": crate::certificate::fingerprint_of(&p.key_id),
        "sentences": [
            "Anyone with the link can read this certificate.",
            "It stays online until you remove it with the same key; copies others saved cannot be recalled.",
            "Geometer stores it and did not check it. It is published by you, the builder.",
        ],
        "also_included": "Your public key and key log, the times of the certificate and its status, and a random id of this computer in the signed status entries (it cannot be left out without breaking their signatures). No name, email or address.",
        "not_uploaded": "Private evidence, your project folder, file paths on this computer, the Prove record, and your secret key.",
    })
}

fn nonce() -> Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow!("no randomness: {e}"))?;
    Ok(hex::encode(b))
}

/// The bytes a request signature covers.
pub fn signed_message(action: &str, id: &str, ts: u64, nonce: &str, key_id: &str) -> Vec<u8> {
    format!("{DOMAIN}{action}\n{id}\n{ts}\n{nonce}\n{key_id}").into_bytes()
}

fn now_ms() -> u64 {
    crate::app::jobs::now_ms()
}

/// Publish a certificate. `digest` (from the preview) makes the call refuse if the package changed since.
/// Returns the link. The caller has already shown the preview and been told yes.
pub fn publish(home: &Home, assessment_id: &str, service: &str, digest: Option<&str>, t: &dyn Transport) -> Result<J> {
    let svc = check_service(service)?;
    let p = prepare(home, assessment_id)?;
    if let Some(d) = digest
        && d != p.id
    {
        bail!("the certificate changed since you looked at the preview. Look at the preview again. Nothing was sent.");
    }
    let (ts, nonce) = (now_ms(), nonce()?);
    let (kid, sig) = asmt::sign_for_link(home, &signed_message("publish", &p.id, ts, &nonce, &p.key_id))?;
    if kid.as_str() != p.key_id {
        bail!("this computer's signing key changed while publishing. Nothing was sent.");
    }
    let req = json!({
        "v": 1, "action": "publish", "id": p.id, "ts": ts, "nonce": nonce,
        "key": {"id": p.key_id, "public_key": p.public_key_hex},
        "sig": hex::encode(sig), "payload_b64": STANDARD.encode(&p.payload),
    });
    let (code, body) = t.send("POST", &format!("{svc}/publish"), Some(&serde_json::to_vec(&req)?))?;
    let reply: J = serde_json::from_slice(&body).unwrap_or(J::Null);
    if !(200..300).contains(&code) {
        bail!(
            "the service refused it ({code}): {}. Nothing is published.",
            reply["error"].as_str().unwrap_or("no reason given")
        );
    }
    if reply["id"].as_str() != Some(p.id.as_str()) {
        bail!("the service answered with a different link id than the one sent. Treat it as not published.");
    }
    let rec = Published {
        link: p.id.clone(),
        assessment: assessment_id.to_string(),
        published_report: p.row.id.clone(),
        service: svc.clone(),
        key: p.key_id.clone(),
        published_ms: ts,
        bytes: p.payload.len(),
    };
    home.store.put_kv(NS_LINKS, &p.id, &serde_json::to_vec(&rec)?)?;
    let link = format!("{svc}/c/{}#k={}", p.id, p.key_id);
    let _ = crate::decisions::record(
        home,
        Some(&p.row.project),
        geo_contracts::LifecycleKind::PublishAssessment,
        &crate::rules::default_reviewer(),
        assessment_id,
        None,
        crate::decisions::args(&[("assessment", assessment_id), ("link", link.as_str()), ("service", svc.as_str())]),
        vec![p.row.id.clone()],
        None,
        None,
        "the person published the public part of this certificate to a link service; Geometer stores it there and did not check it",
    );
    Ok(json!({"published": true, "link": link, "link_id": p.id, "service": svc, "bytes": p.payload.len(),
        "headline": "Published by you. Geometer stores it and did not check it."}))
}

/// Everything this computer published, newest first.
pub fn list(home: &Home) -> Result<Vec<Published>> {
    let mut v: Vec<Published> =
        home.store.list_kv(NS_LINKS)?.into_iter().filter_map(|(_, b)| serde_json::from_slice(&b).ok()).collect();
    v.sort_by_key(|b| std::cmp::Reverse(b.published_ms));
    Ok(v)
}

/// Remove a published certificate: a signed delete to the service it was published to. `which` is the
/// certificate id (the one you chose, or its public copy) or the link id.
pub fn unpublish(home: &Home, which: &str, t: &dyn Transport) -> Result<J> {
    let rec = list(home)?
        .into_iter()
        .find(|r| r.link == which || r.assessment == which || r.published_report == which)
        .with_context(|| format!("{which} was not published from this computer"))?;
    let svc = check_service(&rec.service)?;
    let (ts, nonce) = (now_ms(), nonce()?);
    let (kid, sig) = asmt::sign_for_link(home, &signed_message("delete", &rec.link, ts, &nonce, &rec.key))?;
    if kid.as_str() != rec.key {
        bail!(
            "this computer's signing key is not the one the link was published with. Nothing was sent. Ask hello@geometer.dev to remove it."
        );
    }
    let req = json!({"v": 1, "action": "delete", "id": rec.link, "ts": ts, "nonce": nonce, "key_id": rec.key, "sig": hex::encode(sig)});
    let (code, body) = t.send("DELETE", &format!("{svc}/c/{}", rec.link), Some(&serde_json::to_vec(&req)?))?;
    let reply: J = serde_json::from_slice(&body).unwrap_or(J::Null);
    // Already gone counts as removed.
    if !(200..300).contains(&code) && code != 404 && code != 410 {
        bail!(
            "the service refused it ({code}): {}. The link may still be online.",
            reply["error"].as_str().unwrap_or("no reason given")
        );
    }
    home.store.delete_kv(NS_LINKS, &rec.link)?;
    Ok(json!({"removed": true, "link_id": rec.link, "service": svc,
        "headline": "Removed. Copies already saved by others cannot be recalled, and a cached copy may show for a few minutes."}))
}

// ------------------------------------------------------------------ the real transport

/// HTTP/1.1 over TCP, with TLS for https. One request, `Connection: close`, a deadline on everything, no
/// redirects, bounded reply. Plain http only on this computer.
pub struct HttpTransport {
    pub timeout: Duration,
}

impl Default for HttpTransport {
    fn default() -> Self {
        HttpTransport { timeout: Duration::from_secs(30) }
    }
}

struct Limited {
    s: TcpStream,
    deadline: Instant,
}

impl Limited {
    fn left(&self) -> std::io::Result<Duration> {
        let d = self.deadline.saturating_duration_since(Instant::now());
        if d.is_zero() { Err(std::io::ErrorKind::TimedOut.into()) } else { Ok(d) }
    }
}

impl Read for Limited {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.s.set_read_timeout(Some(self.left()?))?;
        self.s.read(buf)
    }
}

impl Write for Limited {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.s.set_write_timeout(Some(self.left()?))?;
        self.s.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.s.flush()
    }
}

const MAX_REPLY: usize = 256 * 1024;

fn tls_config() -> Result<Arc<rustls::ClientConfig>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if roots.is_empty() {
        bail!("no trusted certificate authorities are available on this system");
    }
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

fn parse_reply(raw: &[u8]) -> Result<(u16, Vec<u8>)> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").context("the service sent a malformed reply")?;
    let head = String::from_utf8_lossy(&raw[..end]).to_string();
    let code: u16 = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).context("malformed status line")?;
    let chunked = head.to_ascii_lowercase().contains("transfer-encoding: chunked");
    let body = &raw[end + 4..];
    if !chunked {
        return Ok((code, body.to_vec()));
    }
    let (mut out, mut rest) = (vec![], body);
    loop {
        let nl = rest.windows(2).position(|w| w == b"\r\n").context("bad chunk")?;
        let n = usize::from_str_radix(String::from_utf8_lossy(&rest[..nl]).split(';').next().unwrap_or("0").trim(), 16)
            .map_err(|_| anyhow!("bad chunk size"))?;
        rest = &rest[nl + 2..];
        if n == 0 {
            return Ok((code, out));
        }
        if rest.len() < n + 2 {
            bail!("the reply was cut short");
        }
        out.extend_from_slice(&rest[..n]);
        rest = &rest[n + 2..];
    }
}

impl Transport for HttpTransport {
    fn send(&self, method: &str, url: &str, body: Option<&[u8]>) -> Result<(u16, Vec<u8>)> {
        let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = url.strip_prefix("http://") {
            (false, r)
        } else {
            bail!("{url}: not an http(s) address");
        };
        let (auth, path) = rest.split_once('/').map_or((rest, String::new()), |(a, p)| (a, format!("/{p}")));
        let (host, port) = match auth.rsplit_once(':') {
            Some((h, p)) if !p.contains(']') => (h.to_string(), p.parse::<u16>().context("bad port")?),
            _ => (auth.to_string(), if tls { 443 } else { 80 }),
        };
        let plain_host = host.trim_matches(['[', ']']).to_string();
        if !tls && !matches!(plain_host.as_str(), "127.0.0.1" | "localhost" | "::1") {
            bail!("plain http is only allowed for this computer");
        }
        let deadline = Instant::now() + self.timeout;
        let addrs: Vec<SocketAddr> = (plain_host.as_str(), port)
            .to_socket_addrs()
            .with_context(|| format!("{host} could not be found"))?
            .collect();
        let mut tcp = None;
        let mut last = anyhow!("{host}: no address");
        for a in addrs {
            match TcpStream::connect_timeout(
                &a,
                deadline.saturating_duration_since(Instant::now()).min(Duration::from_secs(10)),
            ) {
                Ok(t) => {
                    tcp = Some(t);
                    break;
                }
                Err(e) => last = anyhow!("{host} is unreachable: {e}"),
            }
        }
        let io = Limited { s: tcp.ok_or(last)?, deadline };
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {auth}\r\nUser-Agent: geometer\r\nAccept: application/json\r\nConnection: close\r\n"
        );
        if let Some(b) = body {
            head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len()));
        }
        head.push_str("\r\n");
        let mut raw = vec![];
        let mut run = |s: &mut dyn ReadWrite| -> std::io::Result<()> {
            s.write_all(head.as_bytes())?;
            if let Some(b) = body {
                s.write_all(b)?;
            }
            s.flush()?;
            match s.take_read(MAX_REPLY + 1, &mut raw) {
                Ok(()) => Ok(()),
                // A TLS peer that closes without close_notify: what arrived is judged below.
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(()),
                Err(e) => Err(e),
            }
        };
        if tls {
            let name = rustls::pki_types::ServerName::try_from(plain_host.clone())
                .map_err(|_| anyhow!("{host}: not a valid host name"))?;
            let conn = rustls::ClientConnection::new(tls_config()?, name)?;
            let mut s = rustls::StreamOwned::new(conn, io);
            run(&mut s).map_err(|e| {
                anyhow!(
                    "the connection to {host} failed: {}",
                    e.get_ref().map(|i| i.to_string()).unwrap_or_else(|| e.to_string())
                )
            })?;
        } else {
            let mut s = io;
            run(&mut s).map_err(|e| anyhow!("the connection to {host} failed: {e}"))?;
        }
        if raw.len() > MAX_REPLY {
            bail!("the service's reply was too large");
        }
        parse_reply(&raw)
    }
}

trait ReadWrite: Write {
    fn take_read(&mut self, max: usize, out: &mut Vec<u8>) -> std::io::Result<()>;
}

impl<T: Read + Write> ReadWrite for T {
    fn take_read(&mut self, max: usize, out: &mut Vec<u8>) -> std::io::Result<()> {
        Read::by_ref(self).take(max as u64).read_to_end(out).map(|_| ())
    }
}
