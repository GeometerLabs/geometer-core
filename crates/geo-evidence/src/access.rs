//! Authenticated access to evidence (plan 9.3 M6): a local role model with
//! credentials, checked before export, payload access and publication.
//!
//! Roles:
//! - **operator**: everything, for every tenant (status, export, payloads,
//!   deletion, publication of copies, keys, access).
//! - **export-only reader**: status and export of the tenants it was given,
//!   nothing else: no payloads, no deletion, no publication, no keys.
//!
//! A credential is a token `geo-ev-<principal>.<secret>` shown once when it is
//! made. The ledger keeps only `sha256(salt || secret)` in
//! `access/principals.json`; tokens can expire and be revoked. The operator's
//! own token is kept in custody (see [`crate::custody`]).
//!
//! What this protects and what it does not: the roles are enforced by
//! Geometer's own code paths (the library, the CLI and the workspace). Someone
//! who can read the ledger directory directly bypasses them; payload
//! encryption, with the key-encryption key held in custody, is what keeps
//! payloads from that person. Code that holds the ledger files in process uses
//! [`Access::Operator`] (it already owns the store).

use crate::{EvidenceError, Result, random_hex, write_atomic};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};

/// What a caller wants to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Status,
    Export,
    ReadPayload,
    ForgetPayload,
    /// Copying the record's state somewhere else (anchors to a second location or a service).
    Publish,
    ManageKeys,
    ManageAccess,
}

impl Action {
    pub fn plain(&self) -> &'static str {
        match self {
            Action::Status => "see what is recorded",
            Action::Export => "export evidence",
            Action::ReadPayload => "read retained call details",
            Action::ForgetPayload => "remove retained call details",
            Action::Publish => "publish copies of the record's state",
            Action::ManageKeys => "manage signing keys",
            Action::ManageAccess => "manage who has access",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Operator,
    ExportReader,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Role::Operator => "operator",
            Role::ExportReader => "export_reader",
        }
    }
    fn parse(s: &str) -> Option<Role> {
        match s {
            "operator" => Some(Role::Operator),
            "export_reader" => Some(Role::ExportReader),
            _ => None,
        }
    }
    pub fn permits(&self, a: Action) -> bool {
        match self {
            Role::Operator => true,
            Role::ExportReader => matches!(a, Action::Status | Action::Export),
        }
    }
}

/// An authenticated caller.
#[derive(Debug, Clone, PartialEq)]
pub struct Grant {
    pub principal: String,
    pub role: Role,
    /// Tenants this caller may act on; empty means every tenant (operator only).
    pub tenants: Vec<String>,
}

/// A credential as listed (never the token).
#[derive(Debug, Clone)]
pub struct Principal {
    pub id: String,
    pub role: Role,
    pub tenants: Vec<String>,
    pub label: String,
    pub created_ms: u64,
    pub expires_ms: Option<u64>,
    pub revoked_ms: Option<u64>,
}

pub(crate) const OPERATOR_SECRET: &str = "access-operator";

fn file(root: &Path) -> PathBuf {
    root.join("access").join("principals.json")
}

fn load(root: &Path) -> Vec<J> {
    std::fs::read(file(root))
        .ok()
        .and_then(|b| serde_json::from_slice::<J>(&b).ok())
        .and_then(|v| v["principals"].as_array().cloned())
        .unwrap_or_default()
}

fn save(root: &Path, list: &[J]) -> Result<()> {
    std::fs::create_dir_all(root.join("access"))?;
    write_atomic(&file(root), serde_json::to_vec_pretty(&json!({"v": 1, "principals": list}))?.as_slice(), true)
}

fn lock(root: &Path) -> Result<std::fs::File> {
    std::fs::create_dir_all(root.join("access"))?;
    let f =
        std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(root.join("access").join("lock"))?;
    f.lock()?;
    Ok(f)
}

fn digest(salt: &str, secret: &str) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest([salt.as_bytes(), secret.as_bytes()].concat()))
}

/// Compare without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn principal(v: &J) -> Option<Principal> {
    Some(Principal {
        id: v["id"].as_str()?.to_string(),
        role: Role::parse(v["role"].as_str()?)?,
        tenants: v["tenants"]
            .as_array()
            .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        label: v["label"].as_str().unwrap_or("").to_string(),
        created_ms: v["created_ms"].as_u64().unwrap_or(0),
        expires_ms: v["expires_ms"].as_u64(),
        revoked_ms: v["revoked_ms"].as_u64(),
    })
}

/// Make a credential; returns it and its token (shown once, never stored).
pub(crate) fn add(
    root: &Path,
    role: Role,
    tenants: &[String],
    label: &str,
    expires_ms: Option<u64>,
    now: u64,
) -> Result<(Principal, String)> {
    if role == Role::ExportReader && tenants.is_empty() {
        return Err(EvidenceError::Invalid("an export-only reader needs at least one tenant".into()));
    }
    for t in tenants {
        geo_contracts::Id::new(t).map_err(|e| EvidenceError::Invalid(format!("tenant: {e}")))?;
    }
    let _l = lock(root)?;
    let id = format!("p{}", random_hex(6)?);
    let secret = random_hex(32)?;
    let salt = random_hex(16)?;
    let mut list = load(root);
    let rec = json!({"id": id, "role": role.as_str(), "tenants": tenants, "label": label, "created_ms": now,
        "expires_ms": expires_ms, "salt": salt, "secret_sha256": digest(&salt, &secret)});
    list.push(rec.clone());
    save(root, &list)?;
    Ok((principal(&rec).expect("valid record"), format!("geo-ev-{id}.{secret}")))
}

pub(crate) fn revoke(root: &Path, id: &str, now: u64) -> Result<()> {
    let _l = lock(root)?;
    let mut list = load(root);
    let Some(p) = list.iter_mut().find(|p| p["id"].as_str() == Some(id)) else {
        return Err(EvidenceError::Invalid(format!("no credential {id}")));
    };
    if p["revoked_ms"].is_null() {
        p["revoked_ms"] = json!(now);
    }
    save(root, &list)
}

pub(crate) fn list(root: &Path) -> Vec<Principal> {
    load(root).iter().filter_map(principal).collect()
}

/// Check a token. Unknown and wrong tokens get the same answer.
pub(crate) fn authenticate(root: &Path, token: &str, now: u64) -> Result<Grant> {
    let bad = || EvidenceError::Denied("this is not a valid evidence credential".into());
    let rest = token.trim().strip_prefix("geo-ev-").ok_or_else(bad)?;
    let (id, secret) = rest.split_once('.').ok_or_else(bad)?;
    let list = load(root);
    let rec = list.iter().find(|p| p["id"].as_str() == Some(id)).ok_or_else(bad)?;
    if !same(&digest(rec["salt"].as_str().unwrap_or(""), secret), rec["secret_sha256"].as_str().unwrap_or("")) {
        return Err(bad());
    }
    let p = principal(rec).ok_or_else(bad)?;
    if p.revoked_ms.is_some() {
        return Err(EvidenceError::Denied("this evidence credential was revoked".into()));
    }
    if p.expires_ms.is_some_and(|e| now >= e) {
        return Err(EvidenceError::Denied("this evidence credential has expired".into()));
    }
    Ok(Grant { principal: p.id, role: p.role, tenants: p.tenants })
}

impl Grant {
    pub fn allow(&self, action: Action, tenant: &str) -> Result<()> {
        if !self.role.permits(action) {
            return Err(EvidenceError::Denied(format!(
                "credential {} ({}) may not {}",
                self.principal,
                if self.role == Role::Operator { "operator" } else { "export-only reader" },
                action.plain()
            )));
        }
        let all = self.role == Role::Operator && self.tenants.is_empty();
        if !all && !self.tenants.iter().any(|t| t == tenant) {
            return Err(EvidenceError::Denied(format!(
                "credential {} does not include tenant {tenant}",
                self.principal
            )));
        }
        Ok(())
    }
}
