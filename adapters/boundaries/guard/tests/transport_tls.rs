//! ADR-0052 slice 13: TLS in, optional mutual TLS, HTTP/2, certificate rotation, a client certificate and HTTP/2 to the
//! provider, and an identity header that only the configured local front may set. These need the hyper transport (the
//! default); under `GEO_GUARD_TRANSPORT=threads` they are skipped.

mod harness;
use bytes::Bytes;
use geo_guard::config::{Agent, ClientCert, ListenTls, TrustedFront, UpstreamTls};
use harness::*;
use http_body_util::{BodyExt, Full};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, SanType,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn skip() -> bool {
    std::env::var("GEO_GUARD_TRANSPORT").is_ok_and(|v| v == "threads")
}

fn rt() -> &'static tokio::runtime::Runtime {
    geo_guard::transport::runtime()
}

// ------------------------------------------------------------------ certificates

struct Ca {
    params: CertificateParams,
    key: KeyPair,
    pem: String,
}

fn ca(name: &str) -> Ca {
    let mut p = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, name);
    p.distinguished_name = dn;
    p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let key = KeyPair::generate().unwrap();
    let cert = p.self_signed(&key).unwrap();
    Ca { params: p, key, pem: cert.pem() }
}

/// (certificate PEM, key PEM)
fn leaf(ca: &Ca, cn: &str, server: bool) -> (String, String) {
    let mut p = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, cn);
    p.distinguished_name = dn;
    if server {
        p.subject_alt_names =
            vec![SanType::DnsName("localhost".try_into().unwrap()), SanType::IpAddress("127.0.0.1".parse().unwrap())];
    }
    p.extended_key_usages =
        vec![if server { ExtendedKeyUsagePurpose::ServerAuth } else { ExtendedKeyUsagePurpose::ClientAuth }];
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    p.use_authority_key_identifier_extension = true;
    let key = KeyPair::generate().unwrap();
    let issuer = Issuer::from_params(&ca.params, &ca.key);
    let cert = p.signed_by(&key, &issuer).unwrap();
    (cert.pem(), key.serialize_pem())
}

fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p
}

// ------------------------------------------------------------------ a TLS client

struct Reply {
    status: u16,
    body: Vec<u8>,
    alpn: Option<Vec<u8>>,
    server_cert: Vec<u8>,
}

#[allow(clippy::too_many_arguments)]
fn call(
    addr: &str,
    ca_pem: &str,
    client: Option<&(String, String)>,
    h2: bool,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&serde_json::Value>,
) -> Result<Reply, String> {
    let mut roots = rustls::RootCertStore::empty();
    for c in CertificateDer::pem_slice_iter(ca_pem.as_bytes()) {
        roots.add(c.unwrap()).unwrap();
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let b = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots);
    let mut cfg = match client {
        None => b.with_no_client_auth(),
        Some((c, k)) => b
            .with_client_auth_cert(
                CertificateDer::pem_slice_iter(c.as_bytes()).collect::<Result<Vec<_>, _>>().unwrap(),
                PrivateKeyDer::from_pem_slice(k.as_bytes()).unwrap(),
            )
            .unwrap(),
    };
    cfg.alpn_protocols = vec![if h2 { b"h2".to_vec() } else { b"http/1.1".to_vec() }];
    let (method, path, body) = (method.to_string(), path.to_string(), body.cloned());
    let (addr, hdrs): (String, Vec<(String, String)>) =
        (addr.to_string(), headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect());
    rt().block_on(async move {
        let tcp = tokio::net::TcpStream::connect(&addr).await.map_err(|e| e.to_string())?;
        let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg))
            .connect(ServerName::try_from("localhost").unwrap(), tcp)
            .await
            .map_err(|e| format!("handshake: {e}"))?;
        let alpn = tls.get_ref().1.alpn_protocol().map(|a| a.to_vec());
        let server_cert = tls.get_ref().1.peer_certificates().unwrap()[0].as_ref().to_vec();
        let uri = if h2 { format!("https://localhost{path}") } else { path.clone() };
        let mut r = hyper::Request::builder().method(method.as_str()).uri(uri);
        if !h2 {
            r = r.header("host", "localhost");
        }
        r = r.header("content-type", "application/json");
        for (k, v) in &hdrs {
            r = r.header(k.as_str(), v.as_str());
        }
        let req = r
            .body(Full::new(Bytes::from(body.map(|b| b.to_string()).unwrap_or_default())))
            .map_err(|e| e.to_string())?;
        let resp = if h2 {
            let (mut s, c) = hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tls))
                .await
                .map_err(|e| e.to_string())?;
            tokio::spawn(async move {
                let _ = c.await;
            });
            s.send_request(req).await.map_err(|e| format!("request: {e}"))?
        } else {
            let (mut s, c) =
                hyper::client::conn::http1::handshake(TokioIo::new(tls)).await.map_err(|e| e.to_string())?;
            tokio::spawn(async move {
                let _ = c.await;
            });
            s.send_request(req).await.map_err(|e| format!("request: {e}"))?
        };
        let status = resp.status().as_u16();
        let body = resp.into_body().collect().await.map_err(|e| e.to_string())?.to_bytes().to_vec();
        Ok(Reply { status, body, alpn, server_cert })
    })
}

fn refund_call(
    addr: &str,
    ca: &str,
    client: Option<&(String, String)>,
    h2: bool,
    token: Option<&str>,
    req: &str,
) -> Result<Reply, String> {
    let auth = token.map(|t| format!("Bearer {t}"));
    let h: Vec<(&str, &str)> = auth.as_deref().map(|a| ("authorization", a)).into_iter().collect();
    call(addr, ca, client, h2, "POST", "/v1/refunds", &h, Some(&refund("o-1", "1.00", req)))
}

// ------------------------------------------------------------------ the Guard under test

struct Setup {
    g: G,
    ca: Ca,
    ca_file: PathBuf,
    cert_file: PathBuf,
    key_file: PathBuf,
    d: String,
    _dir: tempfile::TempDir,
}

fn guard_with_tls(client_auth: Option<&str>) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let ca = ca("test CA");
    let (cert, key) = leaf(&ca, "guard", true);
    let cert_file = write(dir.path(), "server.crt", &cert);
    let key_file = write(dir.path(), "server.key", &key);
    let ca_file = write(dir.path(), "ca.crt", &ca.pem);
    let d = double();
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts { rules: vec![allowlist_rule()], ..Default::default() }));
    let (c, k, f) = (cert_file.clone(), key_file.clone(), ca_file.clone());
    let ca_for = client_auth.map(str::to_string);
    o.tweak = Some(Box::new(move |cfg| {
        cfg.listen_tls = Some(ListenTls {
            cert_file: c.clone(),
            key_file: k.clone(),
            client_ca_file: ca_for.as_ref().map(|_| f.clone()),
            client_auth: ca_for.clone().filter(|a| a != "required"),
            reload_check_ms: Some(50),
        });
        cfg.agents.push(Agent {
            id: "agent-cert".into(),
            token_sha256: String::new(),
            tenant: "acme".into(),
            delegated_user: None,
            operations: vec![],
            cert_subject: Some("agent-cert".into()),
        });
    }));
    Setup { g: start(o), ca, ca_file, cert_file, key_file, d, _dir: dir }
}

#[test]
fn agents_reach_guard_over_tls_with_http1_and_http2() {
    if skip() {
        return;
    }
    let s = guard_with_tls(None);
    for (h2, req) in [(false, "t-1"), (true, "t-2")] {
        let r = refund_call(&s.g.proxy, &s.ca.pem, None, h2, Some("tok-py"), req).unwrap();
        assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
        assert_eq!(r.alpn.as_deref(), Some(if h2 { &b"h2"[..] } else { &b"http/1.1"[..] }));
    }
    assert_eq!(effects(&s.d), 2);
    // The admin port is TLS too.
    let r = call(
        &s.g.admin,
        &s.ca.pem,
        None,
        true,
        "GET",
        "/admin/status",
        &[("authorization", &format!("Bearer {ADMIN}"))],
        None,
    )
    .unwrap();
    assert_eq!(r.status, 200);
    // A client that does not trust the CA cannot connect.
    let other = ca("another CA");
    assert!(refund_call(&s.g.proxy, &other.pem, None, false, Some("tok-py"), "t-3").is_err());
    // Plain HTTP to the TLS port gets nothing.
    assert!(send(&s.g.proxy, "GET", "/v1/refunds", &[], None).is_err());
}

#[test]
fn curl_http2_works_through_guard() {
    if skip() {
        return;
    }
    let v = std::process::Command::new("curl").arg("-V").output();
    let Ok(v) = v else { return };
    if !String::from_utf8_lossy(&v.stdout).contains("HTTP2") {
        eprintln!("curl has no HTTP/2: skipped");
        return;
    }
    let s = guard_with_tls(None);
    let port = s.g.proxy.rsplit(':').next().unwrap();
    let out = std::process::Command::new("curl")
        .args(["--http2", "-s", "--cacert"])
        .arg(&s.ca_file)
        .args(["--resolve", &format!("localhost:{port}:127.0.0.1")])
        .args(["-H", "authorization: Bearer tok-py", "-H", "content-type: application/json", "-d"])
        .arg(refund("o-2", "1.00", "curl-1").to_string())
        .args(["-w", "\\n%{http_version} %{http_code}", &format!("https://localhost:{port}/v1/refunds")])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(text.trim_end().ends_with("2 200"), "curl --http2 said: {text} {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(effects(&s.d), 1);
}

#[test]
fn a_client_certificate_is_an_identity_and_a_wrong_one_is_refused() {
    if skip() {
        return;
    }
    let s = guard_with_tls(Some("required"));
    let mine = leaf(&s.ca, "agent-cert", false);
    // The agent has no token: the certificate says who it is.
    let r = refund_call(&s.g.proxy, &s.ca.pem, Some(&mine), true, None, "m-1").unwrap();
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(s.g.last().principal.workload.as_str(), "agent-cert");
    // No certificate at all: refused (required).
    assert!(refund_call(&s.g.proxy, &s.ca.pem, None, false, Some("tok-py"), "m-2").is_err());
    // A certificate from another CA: refused, and nothing reached the provider.
    let evil = ca("evil CA");
    let forged = leaf(&evil, "agent-cert", false);
    assert!(refund_call(&s.g.proxy, &s.ca.pem, Some(&forged), false, None, "m-3").is_err());
    // A good certificate for a name no agent claims: connected, but not an agent.
    let stranger = leaf(&s.ca, "somebody-else", false);
    let r = refund_call(&s.g.proxy, &s.ca.pem, Some(&stranger), false, None, "m-4").unwrap();
    assert_eq!(r.status, 401);
    // A token agent that presents the certificate of another agent is still its token's agent.
    let r = refund_call(&s.g.proxy, &s.ca.pem, Some(&mine), false, Some("tok-py"), "m-5").unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(s.g.last().principal.workload.as_str(), "agent-py");
    assert_eq!(effects(&s.d), 2);
}

#[test]
fn optional_client_certificates_let_token_agents_connect_without_one() {
    if skip() {
        return;
    }
    let s = guard_with_tls(Some("optional"));
    assert_eq!(refund_call(&s.g.proxy, &s.ca.pem, None, false, Some("tok-py"), "o-1").unwrap().status, 200);
    // The certificate-only agent without its certificate is not an agent.
    assert_eq!(refund_call(&s.g.proxy, &s.ca.pem, None, false, None, "o-2").unwrap().status, 401);
}

#[test]
fn a_rotated_server_certificate_is_used_without_a_restart() {
    if skip() {
        return;
    }
    let s = guard_with_tls(None);
    let before = refund_call(&s.g.proxy, &s.ca.pem, None, false, Some("tok-py"), "r-1").unwrap();
    // A bad file does not replace the working certificate.
    std::fs::write(&s.cert_file, "not a certificate").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        refund_call(&s.g.proxy, &s.ca.pem, None, false, Some("tok-py"), "r-2").unwrap().server_cert,
        before.server_cert
    );
    let (cert, key) = leaf(&s.ca, "guard-2", true);
    std::fs::write(&s.key_file, key).unwrap();
    std::fs::write(&s.cert_file, cert).unwrap();
    let mut after = None;
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(100));
        let r = refund_call(&s.g.proxy, &s.ca.pem, None, false, Some("tok-py"), &format!("r-n{}", rand_tag())).unwrap();
        if r.server_cert != before.server_cert {
            after = Some(r);
            break;
        }
    }
    let after = after.expect("the new certificate was never picked up");
    assert_eq!(after.status, 200);
}

fn rand_tag() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

#[test]
fn a_forwarded_identity_header_is_believed_only_from_the_configured_local_front() {
    if skip() {
        return;
    }
    let d = double();
    let run = |front: &str| {
        let mut o =
            Opts::new("enforce", &d, bundle(BundleOpts { rules: vec![allowlist_rule()], ..Default::default() }));
        let front = front.to_string();
        o.tweak = Some(Box::new(move |c| {
            c.trusted_front = Some(TrustedFront { address: front.clone(), identity_header: "X-Client-Cert-Cn".into() });
            c.agents.push(Agent {
                id: "agent-cert".into(),
                token_sha256: String::new(),
                tenant: "acme".into(),
                delegated_user: None,
                operations: vec![],
                cert_subject: Some("agent-cert".into()),
            });
        }));
        start(o)
    };
    let via = |g: &G, h: &[(&str, &str)], req: &str| {
        send(&g.proxy, "POST", "/v1/refunds", h, Some(&refund("o-1", "1.00", req))).unwrap()
    };
    let local = run("127.0.0.1");
    assert_eq!(via(&local, &[("X-Client-Cert-Cn", "agent-cert")], "f-1").status, 200);
    assert_eq!(local.last().principal.workload.as_str(), "agent-cert");
    // The Guard's own marker cannot be sent by a client, even from the front.
    assert_eq!(via(&local, &[("X-Geo-Verified-Subject", "agent-cert")], "f-2").status, 401);
    // The same header from anywhere that is not the front is ignored.
    let elsewhere = run("10.200.200.200");
    assert_eq!(via(&elsewhere, &[("X-Client-Cert-Cn", "agent-cert")], "f-3").status, 401);
    assert_eq!(via(&elsewhere, &[("X-Geo-Verified-Subject", "agent-cert")], "f-4").status, 401);
    assert_eq!(effects(&d), 1);
}

#[test]
fn the_admin_port_off_loopback_needs_tls_under_the_production_profile() {
    use geo_guard::config::Config;
    let mut c = Config {
        listen: "0.0.0.0:8080".into(),
        admin_listen: "0.0.0.0:8081".into(),
        mode: "enforce".into(),
        profile: Some("production".into()),
        admins: vec![geo_guard::config::Admin { id: "o".into(), token_sha256: "x".into() }],
        ..Default::default()
    };
    let e = c.validate().unwrap_err();
    assert!(e.contains("listen_tls") && e.contains("admin"), "{e}");
    c.admin_listen = "127.0.0.1:8081".into();
    c.validate().unwrap();
    c.admin_listen = "0.0.0.0:8081".into();
    c.listen_tls = Some(ListenTls::default());
    c.validate().unwrap();
    // A certificate identity needs something that can verify it.
    c.listen_tls = None;
    c.admin_listen = "127.0.0.1:8081".into();
    c.agents = vec![Agent {
        id: "a".into(),
        token_sha256: String::new(),
        tenant: "t".into(),
        delegated_user: None,
        operations: vec![],
        cert_subject: Some("a".into()),
    }];
    assert!(c.validate().unwrap_err().contains("client certificate"));
}

// ------------------------------------------------------------------ the provider side

#[test]
fn guard_presents_a_client_certificate_and_speaks_http2_to_a_provider_that_chooses_it() {
    if skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ca = ca("provider CA");
    let (scert, skey) = leaf(&ca, "provider", true);
    let (ccert, ckey) = leaf(&ca, "guard-client", false);
    let ca_file = write(dir.path(), "ca.crt", &ca.pem);
    let (cc, ck) = (write(dir.path(), "c.crt", &ccert), write(dir.path(), "c.key", &ckey));
    // The provider: HTTP/2 only, client certificate required.
    type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;
    let seen: Seen = Arc::new(Mutex::new(vec![]));
    let provider = {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(CertificateDer::from_pem_slice(ca.pem.as_bytes()).unwrap()).unwrap();
        let p = Arc::new(rustls::crypto::ring::default_provider());
        let verifier =
            rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), p.clone()).build().unwrap();
        let mut cfg = rustls::ServerConfig::builder_with_provider(p)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(
                CertificateDer::pem_slice_iter(scert.as_bytes()).collect::<Result<Vec<_>, _>>().unwrap(),
                PrivateKeyDer::from_pem_slice(skey.as_bytes()).unwrap(),
            )
            .unwrap();
        cfg.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
        let std_l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std_l.set_nonblocking(true).unwrap();
        let addr = std_l.local_addr().unwrap().to_string();
        let seen = seen.clone();
        let _g = rt().enter();
        let l = tokio::net::TcpListener::from_std(std_l).unwrap();
        rt().spawn(async move {
            loop {
                let Ok((sock, _)) = l.accept().await else { continue };
                let (acceptor, seen) = (acceptor.clone(), seen.clone());
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(sock).await else { return };
                    let cn =
                        tls.get_ref().1.peer_certificates().and_then(|c| c.first()).and_then(|c| x509_cn(c.as_ref()));
                    let svc = hyper::service::service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                        let (seen, cn) = (seen.clone(), cn.clone());
                        async move {
                            seen.lock().unwrap().push((format!("{:?}", req.version()), cn));
                            let _ = req.into_body().collect().await;
                            Ok::<_, std::convert::Infallible>(
                                hyper::Response::builder()
                                    .header("content-type", "application/json")
                                    .body(Full::new(Bytes::from_static(b"{\"id\":\"re_1\"}")))
                                    .unwrap(),
                            )
                        }
                    });
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(tls), svc)
                        .await;
                });
            }
        });
        addr
    };
    let mut o =
        Opts::new("enforce", &provider, bundle(BundleOpts { rules: vec![allowlist_rule()], ..Default::default() }));
    let tweak_ca = ca_file.clone();
    o.tweak = Some(Box::new(move |c| {
        c.upstream_tls = Some(UpstreamTls {
            server_name: Some("localhost".into()),
            ca_file: Some(tweak_ca.clone()),
            system_roots: Some(false),
            pins: vec![],
        });
        c.upstream_client_cert = Some(ClientCert { cert_file: cc.clone(), key_file: ck.clone() });
    }));
    let g = start(o);
    for i in 0..3 {
        let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "1.00", &format!("p-{i}")));
        assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
        assert_eq!(body(&r)["id"], json!("re_1"));
    }
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3);
    assert!(seen.iter().all(|(v, cn)| v.contains("HTTP/2") && cn.as_deref() == Some("guard-client")), "{seen:?}");
    if let Some((connects, reuses)) = g.guard.upstream.pool_stats() {
        assert_eq!(connects, 1, "one HTTP/2 connection carried every call");
        assert_eq!(reuses, 2);
    }
}

fn x509_cn(der: &[u8]) -> Option<String> {
    geo_guard::transport::tls::subject_of(&CertificateDer::from(der.to_vec()))
}

// ------------------------------------------------------------------ the MCP TypeScript SDK

/// The SDK installed once under the target dir (the same directory and marker as tests/agents.rs).
fn sdk_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("guard-ts-agent");
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../qualification/applications/r4/refund-agent/ts");
        if !(dir.join(".installed").exists() && dir.join("node_modules/@modelcontextprotocol").exists()) {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            for f in ["agent.mjs", "package.json", "package-lock.json"] {
                std::fs::copy(src.join(f), dir.join(f)).unwrap();
            }
            let out = std::process::Command::new("npm")
                .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
                .current_dir(&dir)
                .output()
                .expect("npm is needed for the MCP SDK test");
            assert!(out.status.success(), "npm ci: {}", String::from_utf8_lossy(&out.stderr));
            std::fs::write(dir.join(".installed"), "ok").unwrap();
        }
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_sdk_probe.mjs"),
            dir.join("mcp_sdk_probe.mjs"),
        )
        .unwrap();
        dir
    })
    .clone()
}

#[test]
fn the_mcp_typescript_sdk_works_through_guard_over_tls() {
    if skip() || std::process::Command::new("node").arg("-v").output().is_err() {
        return;
    }
    let s = guard_with_tls_mcp();
    let port = s.g.proxy.rsplit(':').next().unwrap();
    let out = std::process::Command::new("node")
        .arg("mcp_sdk_probe.mjs")
        .arg(format!("https://localhost:{port}/mcp"))
        .arg("tok-ts")
        .env("NODE_EXTRA_CA_CERTS", &s.ca_file)
        .current_dir(sdk_dir())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success(), "{text} {}", String::from_utf8_lossy(&out.stderr));
    let j: serde_json::Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    assert_eq!(j["tools"].as_array().unwrap().len(), 2, "{j}");
    assert_eq!(j["isError"], json!(false));
    assert_eq!(s.g.last().principal.workload.as_str(), "agent-ts");
}

fn guard_with_tls_mcp() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let ca = ca("test CA");
    let (cert, key) = leaf(&ca, "guard", true);
    let cert_file = write(dir.path(), "server.crt", &cert);
    let key_file = write(dir.path(), "server.key", &key);
    let ca_file = write(dir.path(), "ca.crt", &ca.pem);
    let d = double();
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    let (c, k) = (cert_file.clone(), key_file.clone());
    o.tweak = Some(Box::new(move |cfg| {
        cfg.listen_tls = Some(ListenTls { cert_file: c.clone(), key_file: k.clone(), ..Default::default() });
    }));
    Setup { g: start(o), ca, ca_file, cert_file, key_file, d, _dir: dir }
}
