use super::*;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection};
use std::sync::Arc;

fn hosts(h: &[&str]) -> Vec<String> {
    h.iter().map(|s| s.to_string()).collect()
}

fn server(leaf: &Leaf) -> Arc<ServerConfig> {
    let chain: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(leaf.cert_pem.as_bytes()).map(|c| c.unwrap()).collect();
    let key = PrivateKeyDer::from_pem_slice(leaf.key_pem.as_bytes()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Arc::new(
        ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .unwrap(),
    )
}

fn client(ca_pem: &str) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    for c in CertificateDer::pem_slice_iter(ca_pem.as_bytes()) {
        roots.add(c.unwrap()).unwrap();
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Arc::new(
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

/// A handshake in memory: Ok when the client accepted the server's certificate for `name`.
fn handshake(server_cfg: Arc<ServerConfig>, client_cfg: Arc<ClientConfig>, name: &str) -> Result<(), rustls::Error> {
    let mut c = ClientConnection::new(client_cfg, ServerName::try_from(name.to_string()).unwrap()).unwrap();
    let mut s = ServerConnection::new(server_cfg).unwrap();
    for _ in 0..20 {
        let mut buf = vec![];
        while c.wants_write() {
            c.write_tls(&mut buf).unwrap();
        }
        if !buf.is_empty() {
            s.read_tls(&mut buf.as_slice()).unwrap();
            s.process_new_packets()?;
        }
        let mut buf = vec![];
        while s.wants_write() {
            s.write_tls(&mut buf).unwrap();
        }
        if !buf.is_empty() {
            c.read_tls(&mut buf.as_slice()).unwrap();
            c.process_new_packets()?;
        }
        if !c.is_handshaking() && !s.is_handshaking() {
            return Ok(());
        }
    }
    panic!("handshake did not finish")
}

#[test]
fn a_leaf_issued_for_a_host_is_accepted_for_that_host_only() {
    let ca = Ca::create("e-test", &hosts(&["api.github.com", "api.openai.com"]), Validity::default()).unwrap();
    let leaf = ca.issue(&hosts(&["api.github.com"])).unwrap();
    handshake(server(&leaf), client(ca.cert_pem()), "api.github.com").expect("the name it was issued for");
    // A certificate is only good for its own names.
    assert!(handshake(server(&leaf), client(ca.cert_pem()), "api.openai.com").is_err());
}

#[test]
fn a_leaf_can_cover_several_hosts_and_subdomains_of_a_constrained_name() {
    let ca = Ca::create("e-test", &hosts(&["stripe.com"]), Validity::default()).unwrap();
    let leaf = ca.issue(&hosts(&["api.stripe.com", "mcp.stripe.com"])).unwrap();
    for n in ["api.stripe.com", "mcp.stripe.com"] {
        handshake(server(&leaf), client(ca.cert_pem()), n).unwrap_or_else(|e| panic!("{n}: {e}"));
    }
}

#[test]
fn the_ca_refuses_names_outside_its_constraints() {
    let ca = Ca::create("e-test", &hosts(&["api.github.com"]), Validity::default()).unwrap();
    assert!(ca.issue(&hosts(&["evil.example"])).is_err());
    assert!(ca.issue(&hosts(&["notapi.github.com.evil.example"])).is_err());
    assert!(ca.issue(&hosts(&[])).is_err());
    assert!(ca.issue(&hosts(&["127.0.0.1"])).is_err());
}

#[test]
fn verifiers_enforce_the_name_constraint_even_if_the_key_signs_another_name() {
    // The CA's own check is bypassed: its key signs a certificate for a name it is not
    // constrained to. A client that trusts the CA still refuses it (the constraint is in the
    // CA certificate, not only in this crate).
    let ca = Ca::create("narrow", &hosts(&["api.github.com"]), Validity::default()).unwrap();
    let forged = ca.sign(&hosts(&["evil.example"])).unwrap();
    assert!(handshake(server(&forged), client(ca.cert_pem()), "evil.example").is_err());
    // Control: the same path for a permitted name is accepted.
    let fine = ca.sign(&hosts(&["api.github.com"])).unwrap();
    handshake(server(&fine), client(ca.cert_pem()), "api.github.com").unwrap();
}

#[test]
fn another_environments_ca_is_not_trusted() {
    let a = Ca::create("env-a", &hosts(&["api.github.com"]), Validity::default()).unwrap();
    let b = Ca::create("env-b", &hosts(&["api.github.com"]), Validity::default()).unwrap();
    let leaf = a.issue(&hosts(&["api.github.com"])).unwrap();
    assert!(handshake(server(&leaf), client(b.cert_pem()), "api.github.com").is_err());
    assert_ne!(a.cert_pem(), b.cert_pem());
    assert_ne!(a.key_pem(), b.key_pem());
}

#[test]
fn an_expired_ca_is_refused() {
    let v = Validity { backdate: Duration::from_secs(7200), lifetime: Duration::ZERO };
    let ca = Ca::create("old", &hosts(&["api.github.com"]), v).unwrap();
    let leaf = ca.issue(&hosts(&["api.github.com"])).unwrap();
    // "now" is the end of its validity: verifiers see it as expired (or about to be) once a second passes.
    std::thread::sleep(Duration::from_millis(1200));
    assert!(handshake(server(&leaf), client(ca.cert_pem()), "api.github.com").is_err());
}

#[test]
fn the_start_is_backdated_for_clock_drift() {
    let ca = Ca::create("drift", &hosts(&["api.github.com"]), Validity::default()).unwrap();
    assert!(ca.not_before < OffsetDateTime::now_utc() - time::Duration::minutes(30));
    assert!(ca.not_after > OffsetDateTime::now_utc() + time::Duration::hours(20));
}

#[test]
fn persisted_ca_key_is_private_and_a_restored_ca_issues_the_same_chain() {
    let d = tempfile::tempdir().unwrap();
    let dir = dir_for(d.path(), "e1");
    let ca = Ca::create("e1", &hosts(&["api.github.com"]), Validity::default()).unwrap();
    ca.persist(&dir).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(dir.join("ca.key")).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    let back = Ca::restore(&dir).unwrap();
    let leaf = back.issue(&hosts(&["api.github.com"])).unwrap();
    // Issued by the restored CA, trusted by the original certificate.
    handshake(server(&leaf), client(ca.cert_pem()), "api.github.com").unwrap();
    remove(&dir);
    assert!(!dir.exists());
}

#[test]
fn only_the_certificate_is_public() {
    let ca = Ca::create("e2", &hosts(&["api.github.com"]), Validity::default()).unwrap();
    assert!(ca.cert_pem().contains("BEGIN CERTIFICATE") && !ca.cert_pem().contains("PRIVATE KEY"));
    let leaf = ca.issue(&hosts(&["api.github.com"])).unwrap();
    assert!(!leaf.cert_pem.contains("PRIVATE KEY"));
    // A leaf key is not the CA key.
    assert_ne!(leaf.key_pem, ca.key_pem());
}
