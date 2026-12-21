//! TLS tool endpoints (R11, ADR-0022): the environment's test CA, the leaf
//! certificates of its TLS gateways, and the trust injected into application
//! containers.
//!
//! A tool or model binding on port 443 is a TLS endpoint: its hostnames are
//! network aliases of a gateway that terminates TLS with a leaf certificate
//! issued from this environment's CA ([`geo_tls`]), then behaves exactly like the
//! plain HTTP gateway (observation, footprints, faults, doubles, closed endpoint
//! policy: nothing is forwarded to a real upstream and other names get NXDOMAIN).
//!
//! Where the CA is trusted: **only** inside this environment's application
//! containers, at container creation, by file copy and environment variables:
//!
//! - the CA certificate replaces the container's system bundle files (the
//!   trial network has no egress, so public roots would never be used) and is
//!   added to `/usr/local/share/ca-certificates`;
//! - `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`,
//!   `GIT_SSL_CAINFO`, `AWS_CA_BUNDLE`, `DENO_CERT` point at `/geo-tls/ca.crt`.
//!
//! Nothing here touches a host trust store (no keychain, no `security` command,
//! no host file). The CA key stays in `<home>/tls/<instance>/ca.key` (0600) and
//! never enters a container, an image, an artifact or a log; gateways receive a
//! leaf certificate and its own key by `docker cp` (not through arguments or the
//! environment, which `docker inspect` shows).

use crate::runtime::{Env, dk};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use testcontainers::core::CopyDataSource;
use testcontainers::{ContainerRequest, GenericImage, ImageExt};

/// A binding on this port is a TLS endpoint (no schema change: the binding's port says so).
pub const TLS_PORT: u32 = 443;

pub fn is_tls_port(port: u32) -> bool {
    port == TLS_PORT
}

/// Where the CA certificate is placed inside application containers.
pub const CA_IN_CONTAINER: &str = "/geo-tls/ca.crt";

/// Where the CA certificate is written in a container (system bundles of Debian/Alpine and
/// RHEL images, the update-ca-certificates source directory, and our own path).
const CA_TARGETS: &[&str] = &[
    CA_IN_CONTAINER,
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/usr/local/share/ca-certificates/geometer-test-ca.crt",
];

/// Language and tool trust variables: each names the CA file.
pub const TRUST_VARS: &[&str] = &[
    "NODE_EXTRA_CA_CERTS",
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "GIT_SSL_CAINFO",
    "AWS_CA_BUNDLE",
    "DENO_CERT",
];

/// What a TLS gateway counted (`GET /__geo/tls` on its admin port).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TlsEvent {
    pub kind: String,
    #[serde(default)]
    pub sni: Option<String>,
    pub detail: String,
    pub count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TlsGatewayReport {
    pub service: String,
    pub hosts: Vec<String>,
    pub handshakes_completed: u64,
    /// Clients the gateway could not serve, reported and never worked around
    /// (pinned certificates, HTTP/2-only clients, mutual TLS, unserved names).
    pub events: Vec<TlsEvent>,
}

impl TlsGatewayReport {
    /// One plain sentence per unsupported client behaviour.
    pub fn unsupported(&self) -> Vec<String> {
        self.events
            .iter()
            .map(|e| {
                let name = e.sni.clone().unwrap_or_else(|| "(no name)".into());
                let what = match e.kind.as_str() {
                    "client_rejected_certificate" => {
                        "a client rejected the test certificate (certificate pinning or its own trust store)"
                    }
                    "h2_only" => "a client speaks only HTTP/2 (the gateway serves HTTP/1.1)",
                    "mutual_tls_presented" => "a client presented its own certificate (mutual TLS)",
                    "unserved_server_name" => "a client asked for a name the gateway has no certificate for",
                    "closed_after_handshake" => {
                        "a client closed after the handshake without a request (possible pinning check)"
                    }
                    _ => "a client handshake failed",
                };
                format!(
                    "{}: {what} at {name} ({}x): not intercepted, not worked around ({})",
                    self.service, e.count, e.detail
                )
            })
            .collect()
    }
}

impl Env {
    /// Hostnames of every TLS binding (tools and models).
    pub fn tls_hosts(&self) -> Vec<String> {
        let mut h: Vec<String> = self
            .spec
            .tools
            .iter()
            .filter(|t| is_tls_port(t.port))
            .flat_map(|t| t.hosts.clone())
            .chain(self.spec.models.iter().filter(|m| is_tls_port(m.port)).flat_map(|m| m.hosts.clone()))
            .map(|h| h.to_ascii_lowercase())
            .collect();
        h.sort();
        h.dedup();
        h
    }

    /// Create this environment's CA if it has TLS bindings (once).
    pub(crate) fn ensure_tls_ca(&mut self, log: &dyn Fn(&str)) -> Result<()> {
        let hosts = self.tls_hosts();
        if hosts.is_empty() || self.state.tls.is_some() {
            return Ok(());
        }
        let root = self.opts.tls_dir.clone().unwrap_or_else(|| std::env::temp_dir().join("geo-tls"));
        let dir = geo_tls::dir_for(&root, &self.state.instance);
        let ca = geo_tls::Ca::create(&self.state.instance, &hosts, geo_tls::Validity::default())
            .context("creating the environment's test CA")?;
        ca.persist(&dir).context("storing the environment's test CA")?;
        log(&format!(
            "TLS: test CA {} (name-constrained to {}; valid 24 h) trusted inside application containers only",
            self.state.instance,
            hosts.join(", ")
        ));
        self.state.tls = Some(dir.to_string_lossy().into());
        Ok(())
    }

    /// The trust of an application container: the CA certificate (files) and the variables
    /// language runtimes read. No host trust store is involved.
    pub(crate) fn with_tls_trust(&self, mut req: ContainerRequest<GenericImage>) -> ContainerRequest<GenericImage> {
        let Some(dir) = &self.state.tls else { return req };
        let ca = PathBuf::from(dir).join("ca.crt");
        for t in CA_TARGETS {
            req = req.with_copy_to(*t, CopyDataSource::File(ca.clone()));
        }
        for v in TRUST_VARS {
            req = req.with_env_var(*v, CA_IN_CONTAINER);
        }
        req
    }

    /// Issue a leaf for `hosts` into a scratch directory laid out as `<dir>/tls/{leaf.pem,leaf.key}`
    /// (copied into the gateway container, then removed from the host).
    pub(crate) fn issue_gateway_leaf(&self, hosts: &[String]) -> Result<PathBuf> {
        use std::io::Write as _;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let ca_dir = self.state.tls.as_ref().context("no test CA")?;
        let ca = geo_tls::Ca::restore(std::path::Path::new(ca_dir))?;
        let lower: Vec<String> = hosts.iter().map(|h| h.to_ascii_lowercase()).collect();
        let leaf = ca.issue(&lower)?;
        let scratch = PathBuf::from(ca_dir).join(format!("gw-{}", std::process::id()));
        let d = scratch.join("tls");
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&d)?;
        std::fs::write(d.join("leaf.pem"), leaf.cert_pem)?;
        let mut f =
            std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(d.join("leaf.key"))?;
        f.write_all(leaf.key_pem.as_bytes())?;
        Ok(scratch)
    }

    /// Place the leaf material in a created (not yet started) gateway container.
    pub(crate) fn copy_gateway_leaf(&self, container: &str, scratch: &std::path::Path) -> Result<()> {
        let r = dk(&["cp", &scratch.join("tls").to_string_lossy(), &format!("{container}:/")]);
        let _ = std::fs::remove_dir_all(scratch);
        r.map(|_| ())
    }

    /// What each TLS gateway counted: clients it served, and clients it could not (with why).
    pub fn tls_report(&self) -> Result<Vec<TlsGatewayReport>> {
        let mut out = vec![];
        let bindings = self
            .spec
            .tools
            .iter()
            .filter(|t| is_tls_port(t.port))
            .map(|t| (t.tool.to_string(), t.hosts.clone()))
            .chain(
                self.spec.models.iter().filter(|m| is_tls_port(m.port)).map(|m| (m.id.to_string(), m.hosts.clone())),
            );
        for (svc, hosts) in bindings {
            let Some((gw, _)) = self.state.gateways.get(&svc) else { continue };
            let raw = self.fetch_in(gw, "GET", &format!("http://{}/__geo/tls", crate::tools::ADMIN), None)?;
            let v: serde_json::Value = serde_json::from_slice(&raw).context("TLS report")?;
            out.push(TlsGatewayReport {
                service: svc,
                hosts,
                handshakes_completed: v["handshakes_completed"].as_u64().unwrap_or(0),
                events: serde_json::from_value(v["events"].clone()).unwrap_or_default(),
            });
        }
        Ok(out)
    }
}
