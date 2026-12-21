//! The connection to the tool provider (M3, ADR-0039): plain HTTP/1.1 as before, or TLS with the
//! certificate checked against the configured trust (a CA file, the system's roots, or both) and,
//! optionally, pinned to the provider's public key.
//!
//! The handshake is completed before any request byte is written, so a certificate, name or pin
//! failure is "not sent" (no effect is possible), never "outcome unknown". A pin mismatch is never
//! subject to a fail-open policy: there is no trustworthy provider to forward to.

use crate::config::UpstreamTls;
use geo_gateway::http;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, RootCertStore, SignatureScheme, StreamOwned};
use sha2::{Digest as _, Sha256};
use std::io::{self, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// How to reach the provider, built once from the configuration.
pub struct Upstream {
    pub addr: String,
    /// The name the provider's certificate must carry (TLS only).
    pub server_name: Option<String>,
    tls: Option<Arc<ClientConfig>>,
    pub timeout_ms: u64,
    /// Kept-alive provider connections (slice 12). `None`: a new connection per call, as before.
    pool: Option<crate::transport::client::Pool>,
}

/// What happened to one request sent to the provider.
pub enum Sent {
    /// Nothing reached the provider.
    NotSent(String),
    /// The request may or may not have been acted on.
    Unknown(String),
    /// A complete reply.
    Reply(http::Relayed),
    /// A reply that is a stream, to be passed on as it arrives (only when the caller allowed it).
    Stream(crate::transport::client::StreamHead),
}

/// One connection, plain or TLS (the handshake already done).
pub enum Conn {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Conn {
    pub fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        match self {
            Conn::Plain(s) => s.set_read_timeout(d),
            Conn::Tls(s) => s.sock.set_read_timeout(d),
        }
    }
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(s) => s.read(buf),
            Conn::Tls(s) => match s.read(buf) {
                // A provider that closes without close_notify after a complete reply is common; the
                // HTTP layer decides whether the reply was complete.
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
                r => r,
            },
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(s) => s.write(buf),
            Conn::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Conn::Plain(s) => s.flush(),
            Conn::Tls(s) => s.flush(),
        }
    }
}

/// Why a connection could not be made. Every variant means nothing was sent.
#[derive(Debug)]
pub enum ConnectError {
    /// The provider could not be reached at all.
    Unreachable(String),
    /// The provider answered but its certificate is not trusted, does not carry the expected
    /// name, or does not match the pinned key.
    Untrusted(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectError::Unreachable(m) => write!(f, "{m}"),
            ConnectError::Untrusted(m) => write!(f, "the provider's certificate was refused: {m}"),
        }
    }
}

impl Upstream {
    pub fn new(addr: &str, tls: Option<&UpstreamTls>, timeout_ms: u64) -> Result<Upstream, String> {
        Upstream::new_with(addr, tls, timeout_ms, None)
    }

    /// As [`Upstream::new`], presenting `client` to the provider when it asks for a certificate (TLS only).
    pub fn new_with(
        addr: &str,
        tls: Option<&UpstreamTls>,
        timeout_ms: u64,
        client: Option<&crate::config::ClientCert>,
    ) -> Result<Upstream, String> {
        if client.is_some() && tls.is_none() {
            return Err("upstream_client_cert needs upstream_tls".into());
        }
        let (server_name, tls) = match tls {
            None => (None, None),
            Some(t) => {
                let host = addr.rsplit_once(':').map_or(addr, |(h, _)| h).trim_matches(['[', ']']);
                let name = t.server_name.clone().unwrap_or_else(|| host.to_string());
                (Some(name), Some(client_config(t, client)?))
            }
        };
        Ok(Upstream { addr: addr.to_string(), server_name, tls, timeout_ms, pool: None })
    }

    /// Reuse provider connections (the hyper transport). Without it every call opens its own connection.
    pub fn with_pool(mut self) -> Upstream {
        // The pooled client offers HTTP/2 in the handshake and uses it when the provider chooses it.
        let tls = self.tls.as_ref().map(|c| {
            let mut c = (**c).clone();
            c.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
            Arc::new(c)
        });
        self.pool =
            Some(crate::transport::client::Pool::new(&self.addr, self.server_name.clone(), tls, self.timeout_ms));
        self
    }

    /// (connections opened, requests that reused one); `None` without a pool.
    pub fn pool_stats(&self) -> Option<(u64, u64)> {
        self.pool.as_ref().map(|p| p.stats())
    }

    /// Idle provider connections the pool still sees as open (`None` without a pool).
    pub fn pool_open_idle(&self) -> Option<usize> {
        self.pool.as_ref().map(|p| p.open_idle())
    }

    /// Send one request and read the whole reply, telling "nothing was sent" from "outcome unknown". A connection
    /// failure (including a refused certificate) is `NotSent`.
    pub fn send(&self, req: &http::Request) -> Sent {
        self.send_maybe_stream(req, false)
    }

    /// As [`Upstream::send`]; with `allow_stream` (and the hyper transport) a streaming reply comes back unread.
    pub fn send_maybe_stream(&self, req: &http::Request, allow_stream: bool) -> Sent {
        if let Some(p) = &self.pool {
            return match p.send(req, allow_stream) {
                crate::transport::client::Sent::Stream(h) => Sent::Stream(h),
                crate::transport::client::Sent::NotSent(m) => Sent::NotSent(m),
                crate::transport::client::Sent::Unknown(m) => Sent::Unknown(m),
                crate::transport::client::Sent::Reply(r) => Sent::Reply(http::Relayed {
                    status: r.status,
                    delivered: r.body.len(),
                    headers: r.headers,
                    body: r.body,
                    upstream_complete: true,
                }),
            };
        }
        match self.connect() {
            // Unreachable, or a certificate/name/pin that is refused: the handshake failed before any request byte
            // was written, so nothing was sent.
            Err(e) => Sent::NotSent(e.to_string()),
            Ok(mut s) => {
                let _ = s.set_read_timeout(Some(Duration::from_millis(self.timeout_ms)));
                match http::write_request(&mut s, req) {
                    Err(e) => Sent::Unknown(format!("the request may or may not have reached the provider: {e}")),
                    Ok(()) => match http::relay_response(&mut BufReader::new(s), &mut io::sink(), true, None) {
                        Ok(rel) if rel.upstream_complete => Sent::Reply(rel),
                        Ok(_) => Sent::Unknown("the provider's reply was cut off".into()),
                        Err(e) => Sent::Unknown(format!("no reply from the provider: {e}")),
                    },
                }
            }
        }
    }

    /// One request and its reply (lookups, plumbing). A failure of any kind is an error.
    pub fn fetch(&self, req: &http::Request) -> io::Result<http::Response> {
        if self.pool.is_some() {
            return match self.send(req) {
                Sent::Reply(r) => Ok(http::Response { status: r.status, headers: r.headers, body: r.body }),
                Sent::NotSent(m) | Sent::Unknown(m) => Err(io::Error::other(m)),
                Sent::Stream(_) => Err(io::Error::other("unexpected stream")),
            };
        }
        let mut s = self.connect().map_err(|e| io::Error::other(e.to_string()))?;
        http::write_request(&mut s, req)?;
        http::read_response(&mut BufReader::new(s))
    }

    /// The Host header a provider expects: its certificate name for TLS (with a non-default port).
    pub fn host_header(&self) -> Option<String> {
        let name = self.server_name.as_ref()?;
        let port = self.addr.rsplit_once(':').map(|(_, p)| p).unwrap_or("443");
        Some(if port == "443" { name.clone() } else { format!("{name}:{port}") })
    }

    /// Connect and, for TLS, finish the handshake (certificate, name and pin checked).
    pub fn connect(&self) -> Result<Conn, ConnectError> {
        let addr = self
            .addr
            .to_socket_addrs()
            .map_err(|e| ConnectError::Unreachable(e.to_string()))?
            .next()
            .ok_or_else(|| ConnectError::Unreachable("no address".into()))?;
        let s = TcpStream::connect_timeout(&addr, Duration::from_millis(self.timeout_ms.clamp(1, 5_000)))
            .map_err(|e| ConnectError::Unreachable(e.to_string()))?;
        let _ = s.set_read_timeout(Some(Duration::from_millis(self.timeout_ms.max(1))));
        let _ = s.set_write_timeout(Some(Duration::from_millis(self.timeout_ms.max(1))));
        let (Some(cfg), Some(name)) = (&self.tls, &self.server_name) else { return Ok(Conn::Plain(s)) };
        let sn = ServerName::try_from(name.clone())
            .map_err(|_| ConnectError::Untrusted(format!("{name} is not a valid name")))?;
        let conn = ClientConnection::new(cfg.clone(), sn).map_err(|e| ConnectError::Untrusted(e.to_string()))?;
        let mut stream = StreamOwned::new(conn, s);
        // Drive the handshake to completion before any request byte is written.
        while stream.conn.is_handshaking() {
            if let Err(e) = stream.conn.complete_io(&mut stream.sock) {
                let inner = e.get_ref().map(|i| i.to_string()).unwrap_or_else(|| e.to_string());
                return Err(if e.kind() == io::ErrorKind::InvalidData {
                    ConnectError::Untrusted(inner)
                } else {
                    ConnectError::Unreachable(format!("TLS handshake failed: {inner}"))
                });
            }
        }
        Ok(Conn::Tls(Box::new(stream)))
    }
}

fn client_config(t: &UpstreamTls, client: Option<&crate::config::ClientCert>) -> Result<Arc<ClientConfig>, String> {
    let mut roots = RootCertStore::empty();
    let system = t.system_roots.unwrap_or(t.ca_file.is_none());
    if system {
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    }
    if let Some(f) = &t.ca_file {
        let n = add_pem_file(&mut roots, f)?;
        if n == 0 {
            return Err(format!("{}: no certificate found", f.display()));
        }
    }
    if roots.is_empty() {
        return Err(
            "no trusted certificate authority for the provider (set upstream_tls.ca_file or system_roots)".into()
        );
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let webpki = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .map_err(|e| e.to_string())?;
    let pins = t.pins.iter().map(|p| parse_pin(p)).collect::<Result<Vec<_>, _>>()?;
    let verifier = Arc::new(Pinned { inner: webpki, pins });
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(verifier);
    let cfg = match client {
        None => builder.with_no_client_auth(),
        Some(c) => {
            let certs = CertificateDer::pem_file_iter(&c.cert_file)
                .map_err(|e| format!("{}: {e}", c.cert_file.display()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("{}: {e}", c.cert_file.display()))?;
            let key = rustls::pki_types::PrivateKeyDer::from_pem_file(&c.key_file)
                .map_err(|e| format!("{}: {e}", c.key_file.display()))?;
            builder.with_client_auth_cert(certs, key).map_err(|e| format!("upstream_client_cert: {e}"))?
        }
    };
    Ok(Arc::new(cfg))
}

fn add_pem_file(roots: &mut RootCertStore, f: &Path) -> Result<usize, String> {
    let pem = std::fs::read(f).map_err(|e| format!("cannot read the CA file {}: {e}", f.display()))?;
    let mut n = 0;
    for c in CertificateDer::pem_slice_iter(&pem) {
        let c = c.map_err(|e| format!("{}: not a PEM certificate: {e}", f.display()))?;
        roots.add(c).map_err(|e| format!("{}: {e}", f.display()))?;
        n += 1;
    }
    Ok(n)
}

/// A pin is `sha256:<64 hex>` of the certificate's SubjectPublicKeyInfo (it survives a renewal
/// that keeps the key).
fn parse_pin(p: &str) -> Result<[u8; 32], String> {
    let h = p.strip_prefix("sha256:").unwrap_or(p);
    let b = hex::decode(h).map_err(|_| format!("pin {p} is not sha256:<hex>"))?;
    b.try_into().map_err(|_| format!("pin {p} is not 32 bytes"))
}

/// The SPKI pin of a DER certificate, as `sha256:<hex>`.
pub fn spki_pin(der: &CertificateDer<'_>) -> Result<String, String> {
    let ee = webpki::EndEntityCert::try_from(der).map_err(|e| format!("not a certificate: {e:?}"))?;
    let spki = ee.subject_public_key_info();
    Ok(format!("sha256:{}", hex::encode(Sha256::digest(spki.as_ref()))))
}

/// The SPKI pin of the first certificate in a PEM file or string (`geo-guard pin <cert.pem>`).
pub fn spki_pin_of_pem(pem: &[u8]) -> Result<String, String> {
    let c = CertificateDer::pem_slice_iter(pem).next().ok_or("no certificate found")?.map_err(|e| e.to_string())?;
    spki_pin(&c)
}

#[derive(Debug)]
struct Pinned {
    inner: Arc<WebPkiServerVerifier>,
    pins: Vec<[u8; 32]>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        // The ordinary checks first (chain, name, validity); a pin narrows them, never replaces them.
        let ok = self.inner.verify_server_cert(end_entity, intermediates, server_name, ocsp, now)?;
        if self.pins.is_empty() {
            return Ok(ok);
        }
        let got = spki_pin(end_entity).map_err(rustls::Error::General)?;
        let got_b = parse_pin(&got).map_err(rustls::Error::General)?;
        if self.pins.contains(&got_b) {
            Ok(ok)
        } else {
            Err(rustls::Error::General(format!(
                "the provider's public key ({got}) does not match the pinned key: nothing was sent"
            )))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// The provider connection as the engine holds it: a reload (certificates, trust, timeout, client certificate) builds a
/// new [`Upstream`] and swaps it in; a call that already took the old one finishes with it.
pub struct SharedUpstream(std::sync::RwLock<Arc<Upstream>>);

impl SharedUpstream {
    pub fn new(u: Upstream) -> SharedUpstream {
        SharedUpstream(std::sync::RwLock::new(Arc::new(u)))
    }

    pub fn current(&self) -> Arc<Upstream> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn replace(&self, u: Upstream) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(u);
    }

    pub fn host_header(&self) -> Option<String> {
        self.current().host_header()
    }

    pub fn pool_stats(&self) -> Option<(u64, u64)> {
        self.current().pool_stats()
    }

    pub fn pool_open_idle(&self) -> Option<usize> {
        self.current().pool_open_idle()
    }

    pub fn send_maybe_stream(&self, req: &http::Request, allow_stream: bool) -> Sent {
        self.current().send_maybe_stream(req, allow_stream)
    }

    pub fn fetch(&self, req: &http::Request) -> io::Result<http::Response> {
        self.current().fetch(req)
    }
}
