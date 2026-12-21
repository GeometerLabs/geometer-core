//! TLS for the agent and admin ports (ADR-0052 slice 13): the certificate and key are read from files and read again
//! when either changes (a rotated certificate is used by the next connection, with no restart); a client CA turns
//! on optional or required client certificates; HTTP/2 is offered in the handshake.

use crate::config::ListenTls;
use rustls::RootCertStore;
use rustls::ServerConfig;
use rustls::crypto::ring as provider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ResolvesServerCert, WebPkiClientVerifier};
use rustls::sign::CertifiedKey;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

fn load(cert: &Path, key: &Path) -> Result<CertifiedKey, String> {
    let certs = CertificateDer::pem_file_iter(cert)
        .map_err(|e| format!("{}: {e}", cert.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("{}: {e}", cert.display()))?;
    if certs.is_empty() {
        return Err(format!("{}: no certificate found", cert.display()));
    }
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| format!("{}: {e}", key.display()))?;
    let signer = provider::sign::any_supported_type(&key).map_err(|e| format!("{}: {e}", cert.display()))?;
    let ck = CertifiedKey::new(certs, signer);
    ck.keys_match().map_err(|e| format!("the certificate and key do not match: {e}"))?;
    Ok(ck)
}

struct Reloadable(RwLock<Arc<CertifiedKey>>);

impl std::fmt::Debug for Reloadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Reloadable")
    }
}

impl ResolvesServerCert for Reloadable {
    fn resolve(&self, _: rustls::server::ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.read().unwrap_or_else(|e| e.into_inner()).clone())
    }
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Build the server configuration and start the thread that watches the certificate files until `stop`.
pub fn server_config(t: &ListenTls, stop: Arc<AtomicBool>) -> Result<Arc<ServerConfig>, String> {
    let first = load(&t.cert_file, &t.key_file)?;
    let resolver = Arc::new(Reloadable(RwLock::new(Arc::new(first))));
    let p = Arc::new(provider::default_provider());
    let builder = ServerConfig::builder_with_provider(p.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    let builder = match &t.client_ca_file {
        None => builder.with_no_client_auth(),
        Some(f) => {
            let mut roots = RootCertStore::empty();
            let mut n = 0;
            for c in CertificateDer::pem_file_iter(f).map_err(|e| format!("{}: {e}", f.display()))? {
                roots
                    .add(c.map_err(|e| format!("{}: {e}", f.display()))?)
                    .map_err(|e| format!("{}: {e}", f.display()))?;
                n += 1;
            }
            if n == 0 {
                return Err(format!("{}: no certificate found", f.display()));
            }
            let mut v = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), p);
            match t.client_auth.as_deref().unwrap_or("required") {
                "required" => {}
                "optional" => v = v.allow_unauthenticated(),
                other => {
                    return Err(format!("listen_tls.client_auth is \"{other}\"; use \"required\" or \"optional\""));
                }
            }
            builder.with_client_cert_verifier(v.build().map_err(|e| e.to_string())?)
        }
    };
    let mut cfg = builder.with_cert_resolver(resolver.clone());
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    // Read the files again when either changes. A bad new file keeps the certificate that works.
    let (cert, key) = (t.cert_file.clone(), t.key_file.clone());
    let every = Duration::from_millis(t.reload_check_ms.unwrap_or(1000).max(50));
    std::thread::spawn(move || {
        let mut seen = (mtime(&cert), mtime(&key));
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(every);
            let now = (mtime(&cert), mtime(&key));
            if now != seen
                && let Ok(ck) = load(&cert, &key)
            {
                *resolver.0.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(ck);
                seen = now;
            }
        }
    });
    Ok(Arc::new(cfg))
}

/// Who the client certificate says the client is: its common name, or the whole subject when it has none.
pub fn subject_of(der: &CertificateDer<'_>) -> Option<String> {
    let (_, cert) = x509_parser::parse_x509_certificate(der.as_ref()).ok()?;
    let cn = cert.subject().iter_common_name().next().and_then(|c| c.as_str().ok()).map(str::to_string);
    cn.or_else(|| Some(cert.subject().to_string()))
}
