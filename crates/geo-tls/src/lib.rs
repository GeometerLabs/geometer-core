//! The per-environment test CA and the leaf certificates behind TLS tool
//! endpoints (R11, ADR-0022).
//!
//! An environment that intercepts `https://` provider hostnames (a library
//! default such as `api.github.com`, or a constant) creates one CA at
//! provisioning. The CA:
//!
//! - is unique to the environment (its name carries the instance id) and lives
//!   hours, not years (`Validity`), so a leaked certificate is worthless soon
//!   and a later environment never trusts an earlier one;
//! - is *name constrained* to exactly the hostnames the environment serves, so
//!   even a client that trusts it accepts no certificate for any other name
//!   (enforced by OpenSSL, Node, Go and webpki alike);
//! - signs one leaf certificate per gateway, covering that gateway's hostnames.
//!
//! The CA *certificate* is the only part injected into containers (their trust
//! only, never a host trust store). The CA *key* stays on the host: it is
//! written, mode 0600, under the Geometer home for the life of the environment
//! and removed at teardown ([`Ca::persist`], [`Ca::restore`], [`remove`]); the
//! gateways receive a leaf certificate and its key, nothing else.

use anyhow::{Context, Result, bail};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, GeneralSubtree, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, NameConstraints, SanType,
};
use std::path::{Path, PathBuf};
use std::time::Duration;
use time::OffsetDateTime;

/// How long a certificate is valid. The start is backdated because a Docker VM's
/// clock drifts from the host's; a certificate that is "not yet valid" in the
/// container is a failure that looks like pinning.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Validity {
    pub backdate: Duration,
    pub lifetime: Duration,
}

impl Default for Validity {
    fn default() -> Self {
        Validity { backdate: Duration::from_secs(3600), lifetime: Duration::from_secs(24 * 3600) }
    }
}

/// A leaf certificate for a gateway, and its private key.
pub struct Leaf {
    /// The leaf certificate (PEM). Clients trust the CA directly, so no chain is sent.
    pub cert_pem: String,
    pub key_pem: String,
    pub hosts: Vec<String>,
}

pub struct Ca {
    id: String,
    hosts: Vec<String>,
    validity: Validity,
    not_before: OffsetDateTime,
    not_after: OffsetDateTime,
    cert_pem: String,
    key: KeyPair,
}

fn window(now: OffsetDateTime, v: Validity) -> (OffsetDateTime, OffsetDateTime) {
    (now - v.backdate, now + v.lifetime)
}

fn ca_params(id: &str, hosts: &[String], not_before: OffsetDateTime, not_after: OffsetDateTime) -> CertificateParams {
    let mut p = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, format!("Geometer test CA {id}"));
    dn.push(DnType::OrganizationName, "Geometer (test environment only)");
    p.distinguished_name = dn;
    p.not_before = not_before;
    p.not_after = not_after;
    // No intermediates, ever.
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    p.name_constraints = Some(NameConstraints {
        permitted_subtrees: hosts.iter().map(|h| GeneralSubtree::DnsName(h.clone())).collect(),
        excluded_subtrees: vec![],
    });
    p
}

fn check_hosts(hosts: &[String]) -> Result<()> {
    if hosts.is_empty() {
        bail!("a certificate needs at least one hostname");
    }
    for h in hosts {
        let ok = !h.is_empty()
            && h.len() <= 253
            && !h.starts_with('.')
            && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
            && h.parse::<std::net::IpAddr>().is_err();
        if !ok {
            bail!("{h:?} is not a DNS hostname a certificate can carry");
        }
    }
    Ok(())
}

impl Ca {
    /// A new CA, constrained to `hosts`, valid for `validity` from now.
    pub fn create(id: &str, hosts: &[String], validity: Validity) -> Result<Ca> {
        check_hosts(hosts)?;
        let (not_before, not_after) = window(OffsetDateTime::now_utc(), validity);
        let key = KeyPair::generate().context("generating the CA key")?;
        let params = ca_params(id, hosts, not_before, not_after);
        let cert = params.self_signed(&key).context("signing the CA certificate")?;
        Ok(Ca { id: id.into(), hosts: hosts.to_vec(), validity, not_before, not_after, cert_pem: cert.pem(), key })
    }

    /// The CA certificate (PEM): the only CA material a container receives.
    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    pub fn hosts(&self) -> &[String] {
        &self.hosts
    }

    /// The private key (PEM). Host only: never placed in a container, an artifact or a log.
    pub fn key_pem(&self) -> String {
        self.key.serialize_pem()
    }

    /// A leaf certificate for `hosts` (all must be within the CA's name constraints).
    pub fn issue(&self, hosts: &[String]) -> Result<Leaf> {
        check_hosts(hosts)?;
        if let Some(h) = hosts.iter().find(|h| !self.allows(h)) {
            bail!("{h} is outside this CA's name constraints");
        }
        self.sign(hosts)
    }

    /// Sign without the constraint check (tests prove verifiers enforce the constraint themselves).
    fn sign(&self, hosts: &[String]) -> Result<Leaf> {
        let v = self.validity;
        let now = OffsetDateTime::now_utc();
        let mut p = CertificateParams::default();
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, hosts[0].clone());
        p.distinguished_name = dn;
        let (nb, na) = window(now, v);
        // Never outlive the CA.
        p.not_before = nb.max(self.not_before);
        p.not_after = na.min(self.not_after);
        p.subject_alt_names = hosts.iter().map(|h| SanType::DnsName(h.clone().try_into().unwrap())).collect();
        p.is_ca = IsCa::ExplicitNoCa;
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        // Authority key identifier: strict X.509 verifiers (Python 3.13) require it.
        p.use_authority_key_identifier_extension = true;
        let key = KeyPair::generate().context("generating a leaf key")?;
        let issuer_params = ca_params(&self.id, &self.hosts, self.not_before, self.not_after);
        let issuer = Issuer::from_params(&issuer_params, &self.key);
        let cert = p.signed_by(&key, &issuer).context("signing a leaf certificate")?;
        Ok(Leaf { cert_pem: cert.pem(), key_pem: key.serialize_pem(), hosts: hosts.to_vec() })
    }

    fn allows(&self, host: &str) -> bool {
        // DNS name constraints match the name and any subdomain.
        self.hosts.iter().any(|h| {
            host.eq_ignore_ascii_case(h) || host.to_ascii_lowercase().ends_with(&format!(".{}", h.to_ascii_lowercase()))
        })
    }

    /// Write the CA to `dir`: `ca.crt` (public), `ca.key` (0600) and `ca.json` (what it was made for).
    pub fn persist(&self, dir: &Path) -> Result<()> {
        use std::io::Write as _;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        std::fs::write(dir.join("ca.crt"), &self.cert_pem)?;
        let mut f =
            std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(dir.join("ca.key"))?;
        f.write_all(self.key_pem().as_bytes())?;
        let meta = format!(
            "{{\"id\":{:?},\"hosts\":{:?},\"not_before\":{},\"not_after\":{},\"backdate\":{},\"lifetime\":{}}}",
            self.id,
            self.hosts,
            self.not_before.unix_timestamp(),
            self.not_after.unix_timestamp(),
            self.validity.backdate.as_secs(),
            self.validity.lifetime.as_secs()
        );
        std::fs::write(dir.join("ca.json"), meta)?;
        Ok(())
    }

    /// Read back a CA written by [`Ca::persist`] (to issue a leaf after a restart).
    pub fn restore(dir: &Path) -> Result<Ca> {
        let key = KeyPair::from_pem(&std::fs::read_to_string(dir.join("ca.key")).context("reading ca.key")?)?;
        let cert_pem = std::fs::read_to_string(dir.join("ca.crt"))?;
        let meta: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("ca.json"))?)?;
        let hosts: Vec<String> =
            meta["hosts"].as_array().context("hosts")?.iter().filter_map(|h| h.as_str().map(String::from)).collect();
        let secs = |k: &str| meta[k].as_i64().with_context(|| k.to_string());
        Ok(Ca {
            id: meta["id"].as_str().context("id")?.into(),
            hosts,
            validity: Validity {
                backdate: Duration::from_secs(secs("backdate")? as u64),
                lifetime: Duration::from_secs(secs("lifetime")? as u64),
            },
            not_before: OffsetDateTime::from_unix_timestamp(secs("not_before")?)?,
            not_after: OffsetDateTime::from_unix_timestamp(secs("not_after")?)?,
            cert_pem,
            key,
        })
    }
}

/// Where an environment's CA lives under `root` (the Geometer home's `tls` directory).
pub fn dir_for(root: &Path, instance: &str) -> PathBuf {
    root.join(instance)
}

/// Remove an environment's CA (key included). Best effort: a missing directory is fine.
pub fn remove(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(test)]
mod tests;
