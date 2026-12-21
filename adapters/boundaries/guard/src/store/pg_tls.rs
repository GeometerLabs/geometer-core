//! TLS to PostgreSQL (A15): the shared store's connections are encrypted with rustls (the ring provider, as for the
//! provider), and `sslmode` in `database_url` is honoured as libpq honours it:
//!
//! - `disable`: no TLS.
//! - `allow`, `prefer` (the default): TLS when the server offers it, else plain. Like libpq, the server's certificate is
//!   not checked in these modes: the link is encrypted against someone listening, not against someone in the middle.
//! - `require`: TLS or no connection; the certificate is not checked (as in libpq without a root certificate).
//! - `verify-ca`: TLS, and the certificate must chain to a trusted authority.
//! - `verify-full`: as `verify-ca`, and the certificate must name the host in the URL. Use this one for a database
//!   reached over a network you do not control.
//!
//! The authorities are `sslrootcert` (a PEM file, or `system`) when given, else the system's. tokio-postgres knows only
//! `disable`, `prefer` and `require` and refuses options it does not know, so `verify-*` and `sslrootcert` are read
//! here and taken out of the URL before it is parsed.

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres_tls::{ChannelBinding, MakeTlsConnect, TlsConnect, TlsStream};

// `postgres` re-exports tokio-postgres's TLS traits; no other crate is needed.
use postgres::tls as tokio_postgres_tls;

/// How the server's certificate is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verify {
    /// Encrypted, certificate not checked (`prefer`, `require`).
    No,
    /// The chain only (`verify-ca`).
    Ca,
    /// The chain and the host name (`verify-full`).
    Full,
}

/// What `database_url` asks for: the URL to give tokio-postgres (its `sslmode` one it knows), and the TLS to use
/// (`None` for `sslmode=disable`).
#[derive(Debug)]
pub struct Plan {
    pub url: String,
    pub tls: Option<(Verify, Option<String>)>,
}

/// Read `sslmode` and `sslrootcert` from a URL (`postgres://...?sslmode=...`) or a key=value string.
pub fn plan(url: &str) -> Result<Plan, String> {
    let (mut mode, mut root) = (None::<String>, None::<String>);
    let keep = |k: &str| !matches!(k, "sslmode" | "sslrootcert");
    let rebuilt = if let Some((base, query)) = url.split_once('?').filter(|_| url.contains("://")) {
        let mut kept = vec![];
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            match k {
                "sslmode" => mode = Some(v.to_string()),
                "sslrootcert" => root = Some(percent_decode(v)),
                _ => kept.push(pair.to_string()),
            }
        }
        if kept.is_empty() { base.to_string() } else { format!("{base}?{}", kept.join("&")) }
    } else if url.contains("://") {
        url.to_string()
    } else {
        let mut kept = vec![];
        for tok in url.split_whitespace() {
            let (k, v) = tok.split_once('=').unwrap_or((tok, ""));
            match k {
                "sslmode" => mode = Some(v.trim_matches('\'').to_string()),
                "sslrootcert" => root = Some(v.trim_matches('\'').to_string()),
                _ if keep(k) => kept.push(tok.to_string()),
                _ => {}
            }
        }
        kept.join(" ")
    };
    let (pg_mode, tls) = match mode.as_deref().unwrap_or("prefer") {
        "disable" => ("disable", None),
        "allow" | "prefer" => ("prefer", Some(Verify::No)),
        "require" => ("require", Some(Verify::No)),
        "verify-ca" => ("require", Some(Verify::Ca)),
        "verify-full" => ("require", Some(Verify::Full)),
        other => {
            return Err(format!(
                "database_url: sslmode={other} is not one of disable, allow, prefer, require, verify-ca, verify-full"
            ));
        }
    };
    let sep = if rebuilt.contains("://") { if rebuilt.contains('?') { "&" } else { "?" } } else { " " };
    Ok(Plan { url: format!("{rebuilt}{sep}sslmode={pg_mode}"), tls: tls.map(|v| (v, root)) })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 3 <= b.len()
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
}

/// The rustls configuration for one `database_url`.
pub fn connector(verify: Verify, root: Option<&str>) -> Result<MakeRustls, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier: Arc<dyn ServerCertVerifier> = match verify {
        Verify::No => Arc::new(EncryptOnly(provider.clone())),
        Verify::Ca | Verify::Full => {
            let mut roots = RootCertStore::empty();
            match root {
                Some(f) if f != "system" => {
                    let pem =
                        std::fs::read(f).map_err(|e| format!("database_url: cannot read sslrootcert {f}: {e}"))?;
                    for c in CertificateDer::pem_slice_iter(&pem) {
                        let c = c.map_err(|e| format!("database_url: sslrootcert {f}: {e}"))?;
                        roots.add(c).map_err(|e| format!("database_url: sslrootcert {f}: {e}"))?;
                    }
                }
                _ => {
                    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
                }
            }
            if roots.is_empty() {
                return Err("database_url: no trusted certificate authority to check the database's certificate (set sslrootcert)".into());
            }
            let inner = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                .build()
                .map_err(|e| e.to_string())?;
            Arc::new(Chain { inner, check_name: verify == Verify::Full })
        }
    };
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(MakeRustls { cfg: Arc::new(cfg) })
}

/// Checks the handshake signatures (so the link is really encrypted to the holder of the certificate's key) but not
/// who the certificate names or who issued it: libpq's `prefer` and `require`.
#[derive(Debug)]
struct EncryptOnly(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for EncryptOnly {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// The ordinary chain check; for `verify-ca`, a certificate for another name still passes.
#[derive(Debug)]
struct Chain {
    inner: Arc<WebPkiServerVerifier>,
    check_name: bool,
}

impl ServerCertVerifier for Chain {
    fn verify_server_cert(
        &self,
        ee: &CertificateDer<'_>,
        im: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self.inner.verify_server_cert(ee, im, name, ocsp, now) {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) if !self.check_name => Ok(ServerCertVerified::assertion()),
            r => r,
        }
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(m, c, d)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(m, c, d)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// tokio-postgres's TLS hook, made from a rustls configuration.
#[derive(Clone)]
pub struct MakeRustls {
    cfg: Arc<ClientConfig>,
}

impl<S> MakeTlsConnect<S> for MakeRustls
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = RustlsStream<S>;
    type TlsConnect = RustlsConnect;
    type Error = rustls::Error;

    fn make_tls_connect(&mut self, domain: &str) -> Result<RustlsConnect, rustls::Error> {
        let name = ServerName::try_from(domain.to_string())
            .map_err(|_| rustls::Error::General(format!("{domain} is not a valid server name")))?;
        Ok(RustlsConnect { cfg: self.cfg.clone(), name })
    }
}

pub struct RustlsConnect {
    cfg: Arc<ClientConfig>,
    name: ServerName<'static>,
}

impl<S> TlsConnect<S> for RustlsConnect
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = RustlsStream<S>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<RustlsStream<S>>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        Box::pin(async move {
            tokio_rustls::TlsConnector::from(self.cfg).connect(self.name, stream).await.map(RustlsStream)
        })
    }
}

pub struct RustlsStream<S>(tokio_rustls::client::TlsStream<S>);

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for RustlsStream<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for RustlsStream<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> TlsStream for RustlsStream<S> {
    fn channel_binding(&self) -> ChannelBinding {
        ChannelBinding::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sslmode_is_read_and_given_to_tokio_postgres_in_words_it_knows() {
        let p = plan("postgres://u:p@db:5432/g").unwrap();
        assert_eq!(p.url, "postgres://u:p@db:5432/g?sslmode=prefer");
        assert_eq!(p.tls, Some((Verify::No, None)));
        let p = plan("postgres://u:p@db/g?application_name=x&sslmode=verify-full&sslrootcert=%2Fetc%2Fca.pem").unwrap();
        assert_eq!(p.url, "postgres://u:p@db/g?application_name=x&sslmode=require");
        assert_eq!(p.tls, Some((Verify::Full, Some("/etc/ca.pem".into()))));
        assert_eq!(plan("postgres://db/g?sslmode=disable").unwrap().tls, None);
        assert_eq!(plan("postgres://db/g?sslmode=verify-ca").unwrap().tls, Some((Verify::Ca, None)));
        let p = plan("host=db dbname=g sslmode=require").unwrap();
        assert_eq!((p.url.as_str(), p.tls), ("host=db dbname=g sslmode=require", Some((Verify::No, None))));
        assert!(plan("postgres://db/g?sslmode=sometimes").is_err());
        for u in ["postgres://u:p@db/g?sslmode=verify-full", "host=db sslmode=verify-ca sslrootcert=/x"] {
            let p = plan(u).unwrap();
            assert!(p.url.parse::<postgres::Config>().is_ok(), "{}", p.url);
        }
    }
}
