//! TLS termination for tool and model gateways (R11, ADR-0022).
//!
//! A gateway that serves a hostname the application calls over `https://` (a
//! library default such as `api.github.com`, or a constant) terminates TLS with
//! a leaf certificate the host issued from the environment's private CA. The
//! CA key never reaches this process: it holds only the leaf certificate and
//! its key, which are valid for one environment's provider hostnames.
//!
//! Only what the gateway can serve faithfully is served: HTTP/1.1 over TLS
//! (ALPN `http/1.1`). Everything else is *reported, never worked around*:
//!
//! - a client that rejects the certificate (pinning, a private trust store,
//!   a name that is not served) ends the handshake with an alert or a close;
//! - a client that offers only `h2` cannot negotiate `http/1.1`;
//! - a client that presents a certificate of its own (mutual TLS) is refused,
//!   because the double cannot verify or honour an identity it never issued.
//!
//! Each of those is counted in a [`Report`] the host reads from the gateway's
//! admin endpoint (`GET /__geo/tls`).

use rustls::crypto::ring as provider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{
    AlertDescription, DigitallySignedStruct, DistinguishedName, Error, ServerConfig, ServerConnection, SignatureScheme,
    StreamOwned,
};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Event kinds in a [`Report`].
pub const REJECTED_CERTIFICATE: &str = "client_rejected_certificate";
pub const H2_ONLY: &str = "h2_only";
pub const MUTUAL_TLS: &str = "mutual_tls_presented";
pub const UNKNOWN_NAME: &str = "unserved_server_name";
pub const CLOSED_AFTER_HANDSHAKE: &str = "closed_after_handshake";
pub const HANDSHAKE_FAILED: &str = "handshake_failed";

/// One kind of thing that stopped a client from being served, with the name it asked for.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Event {
    pub kind: String,
    /// The server name (SNI) the client asked for, if it sent one.
    pub sni: Option<String>,
    pub detail: String,
    pub count: u64,
}

#[derive(Default)]
pub struct Report {
    served: Mutex<u64>,
    events: Mutex<BTreeMap<(String, Option<String>), Event>>,
}

impl Report {
    pub fn note(&self, kind: &str, sni: Option<&str>, detail: &str) {
        let mut e = self.events.lock().unwrap();
        e.entry((kind.to_string(), sni.map(String::from))).and_modify(|x| x.count += 1).or_insert(Event {
            kind: kind.into(),
            sni: sni.map(String::from),
            detail: detail.into(),
            count: 1,
        });
    }

    pub fn json(&self) -> serde_json::Value {
        let events: Vec<Event> = self.events.lock().unwrap().values().cloned().collect();
        serde_json::json!({ "handshakes_completed": *self.served.lock().unwrap(), "events": events })
    }
}

/// Serves one leaf certificate for the names it was issued for and remembers
/// what name each client asked for, so refusals are attributed.
struct Resolver {
    key: Arc<CertifiedKey>,
    names: Vec<String>,
    report: Arc<Report>,
}

impl std::fmt::Debug for Resolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Resolver({:?})", self.names)
    }
}

impl ResolvesServerCert for Resolver {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        match hello.server_name() {
            Some(n) if self.names.iter().any(|h| h.eq_ignore_ascii_case(n)) => Some(self.key.clone()),
            other => {
                // Refuse a name this gateway was not issued a certificate for: no
                // certificate for another name is ever presented.
                self.report.note(
                    UNKNOWN_NAME,
                    other,
                    "the client asked for a name this gateway has no certificate for",
                );
                None
            }
        }
    }
}

/// Asks every client for a certificate (optionally) so mutual TLS is detected;
/// a presented certificate is never verified, the connection is refused instead.
#[derive(Debug)]
struct OfferClientAuth;

impl ClientCertVerifier for OfferClientAuth {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        Ok(ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _m: &[u8],
        _c: &CertificateDer<'_>,
        _d: &DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _m: &[u8],
        _c: &CertificateDer<'_>,
        _d: &DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        provider::default_provider().signature_verification_algorithms.supported_schemes()
    }
    fn client_auth_mandatory(&self) -> bool {
        false
    }
    fn offer_client_auth(&self) -> bool {
        true
    }
}

pub struct Acceptor {
    config: Arc<ServerConfig>,
    pub report: Arc<Report>,
}

impl Acceptor {
    /// From a PEM chain (leaf first) and its PEM private key. `names` are the
    /// hostnames the certificate covers (the server names this gateway serves).
    pub fn from_pem(chain_pem: &[u8], key_pem: &[u8], names: Vec<String>) -> Result<Acceptor, String> {
        let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(chain_pem)
            .collect::<Result<_, _>>()
            .map_err(|e| format!("certificate chain: {e}"))?;
        if chain.is_empty() {
            return Err("certificate chain is empty".into());
        }
        let key = PrivateKeyDer::from_pem_slice(key_pem).map_err(|e| format!("private key: {e}"))?;
        let signing = provider::sign::any_supported_type(&key).map_err(|e| format!("private key: {e}"))?;
        let report = Arc::new(Report::default());
        let resolver = Resolver { key: Arc::new(CertifiedKey::new(chain, signing)), names, report: report.clone() };
        let mut config = ServerConfig::builder_with_provider(Arc::new(provider::default_provider()))
            .with_protocol_versions(rustls::ALL_VERSIONS)
            .map_err(|e| e.to_string())?
            .with_client_cert_verifier(Arc::new(OfferClientAuth))
            .with_cert_resolver(Arc::new(resolver));
        // The gateway speaks HTTP/1.1 only: a client that offers only h2 gets no_application_protocol.
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Acceptor { config: Arc::new(config), report })
    }

    pub fn from_files(cert: &str, key: &str, names: Vec<String>) -> Result<Acceptor, String> {
        let c = std::fs::read(cert).map_err(|e| format!("{cert}: {e}"))?;
        let k = std::fs::read(key).map_err(|e| format!("{key}: {e}"))?;
        Acceptor::from_pem(&c, &k, names)
    }

    /// Complete the handshake, or report why the client was not served.
    pub fn accept(&self, mut sock: TcpStream) -> Result<TlsStream, String> {
        let _ = sock.set_read_timeout(Some(Duration::from_secs(15)));
        let _ = sock.set_write_timeout(Some(Duration::from_secs(15)));
        let mut conn = ServerConnection::new(self.config.clone()).map_err(|e| e.to_string())?;
        while conn.is_handshaking() {
            if let Err(e) = conn.complete_io(&mut sock) {
                let sni = conn.server_name().map(String::from);
                let (kind, detail) = classify(&e);
                // A bare connect-and-leave (a TCP health probe) sent no hello: nothing to report.
                let probe = sni.is_none() && rustls_error(&e).is_none();
                // A refused name is already noted by the resolver.
                let refused_name = matches!(rustls_error(&e), Some(Error::NoCertificatesPresented))
                    || detail.contains("no server certificate");
                if !probe && !refused_name {
                    self.report.note(kind, sni.as_deref(), &detail);
                }
                return Err(format!("{kind}: {detail}"));
            }
        }
        let sni = conn.server_name().map(String::from);
        if conn.peer_certificates().is_some_and(|c| !c.is_empty()) {
            self.report.note(
                MUTUAL_TLS,
                sni.as_deref(),
                "the client presented a certificate of its own (mutual TLS); Geometer's double cannot verify or honour it",
            );
            conn.send_close_notify();
            let _ = conn.complete_io(&mut sock);
            let _ = sock.shutdown(Shutdown::Both);
            return Err("mutual TLS presented".into());
        }
        *self.report.served.lock().unwrap() += 1;
        let _ = sock.set_read_timeout(None);
        let _ = sock.set_write_timeout(None);
        Ok(TlsStream { inner: StreamOwned::new(conn, sock), sni, requests: 0, report: self.report.clone() })
    }
}

fn rustls_error(e: &io::Error) -> Option<&Error> {
    e.get_ref().and_then(|i| i.downcast_ref::<Error>())
}

fn classify(e: &io::Error) -> (&'static str, String) {
    match rustls_error(e) {
        Some(Error::AlertReceived(a)) => match a {
            AlertDescription::BadCertificate
            | AlertDescription::UnknownCA
            | AlertDescription::CertificateUnknown
            | AlertDescription::CertificateExpired
            | AlertDescription::CertificateRevoked
            | AlertDescription::UnsupportedCertificate
            | AlertDescription::AccessDenied => (
                REJECTED_CERTIFICATE,
                format!("the client rejected the certificate ({a:?}): certificate pinning, or a trust store the environment's CA is not in"),
            ),
            other => (HANDSHAKE_FAILED, format!("the client ended the handshake with alert {other:?}")),
        },
        Some(Error::NoApplicationProtocol) => (
            H2_ONLY,
            "the client offered no application protocol the gateway serves (it speaks HTTP/1.1 only; the client needs HTTP/2)".into(),
        ),
        Some(other) => (HANDSHAKE_FAILED, other.to_string()),
        None if e.kind() == io::ErrorKind::UnexpectedEof || e.kind() == io::ErrorKind::ConnectionReset => (
            REJECTED_CERTIFICATE,
            "the client closed the connection during the handshake without an alert (a client that rejects the certificate can do this)".into(),
        ),
        None => (HANDSHAKE_FAILED, e.to_string()),
    }
}

/// A served TLS connection.
pub struct TlsStream {
    inner: StreamOwned<ServerConnection, TcpStream>,
    pub sni: Option<String>,
    requests: u64,
    report: Arc<Report>,
}

impl TlsStream {
    /// A client that completed a handshake and left without a request (some
    /// pinning implementations check the certificate only after connecting).
    pub fn note_no_request(&self) {
        if self.requests == 0 {
            self.report.note(
                CLOSED_AFTER_HANDSHAKE,
                self.sni.as_deref(),
                "the client completed the handshake and closed without sending a request (a check after connecting, such as pinning, or a probe)",
            );
        }
    }

    pub fn note_request(&mut self) {
        self.requests += 1;
    }
}

impl Read for TlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for TlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl TlsStream {
    pub fn finish(&mut self) {
        self.inner.conn.send_close_notify();
        let _ = self.inner.conn.complete_io(&mut self.inner.sock);
        let _ = self.inner.sock.shutdown(Shutdown::Both);
    }
}
