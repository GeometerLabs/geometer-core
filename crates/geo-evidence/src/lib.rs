//! Evidence ledger (plan R16; architecture 20; qualification Q63 to Q66, Q70).
//!
//! - [`Ledger`]: an append-only, per-tenant, sequenced record kept as segment
//!   files. Each entry hash-links to the previous one and carries one kind
//!   (observed fact, guard decision, approval, provider receipt, inferred
//!   explanation, tombstone or gap); kinds are never merged, and a held or
//!   blocked request is a decision, not an effect. Appends are serialized across
//!   processes with a file lock, so the Guard runtime, the host and a replica
//!   can share one ledger.
//! - [`keys`]: a local ed25519 signing key in the ledger's directory (created on
//!   first use, no setup) and a hash-linked key log with rotation, revocation
//!   and recovery. Checkpoints are signed statements of the chain head.
//! - Anchors: [`Ledger::anchor`] produces a signed checkpoint as a small file
//!   the person keeps somewhere the store's owner cannot rewrite. Without one,
//!   the chain proves nothing against someone who controls the store. A chain
//!   proves integrity relative to an anchor; it does not prove that what was
//!   recorded is true, that every action was recorded, or that an explanation
//!   was the real reason.
//! - Payloads: the authorized replay payload of an entry is stored apart, under
//!   a salted commitment. Deleting or redacting it appends a tombstone and
//!   keeps the commitment: the entry still verifies, and any claim that needed
//!   the payload is reduced explicitly. Nothing is rewritten.
//! - Exports: [`export::pack`] builds an [`geo_contracts::EvidencePack`]
//!   (JSON), a CSV and a trace-shaped JSON. The standalone `geo-verify` binary
//!   checks a pack against an anchor; the primitives are `geo_verify`'s, so the
//!   writer and the verifier share one definition of every hash and signature.
//!
//! Known limits (docs/Deferred.md D24): a local key file is not a hardware
//! key; the anchor is a file, not a hosted service; access control is by the
//! caller's declared tenant, not an authenticated identity; a lost tail with
//! no retained checkpoint or anchor cannot be detected.

pub mod access;
pub mod anchors;
pub mod custody;
pub mod export;
pub mod keys;
pub mod ledger;
pub mod maintain;
pub mod policy;
mod retention;
pub mod suite;
pub mod vault;

pub use ledger::{Access, Ledger, NewEntry, PayloadView, RetryPolicy, Scan};
pub use policy::Policy;

/// Milliseconds since the Unix epoch; replaceable in tests of schedules and retention.
pub type Clock = std::sync::Arc<dyn Fn() -> u64 + Send + Sync>;

use std::fmt;

#[derive(Debug)]
pub enum EvidenceError {
    Io(String),
    Denied(String),
    Key(String),
    Invalid(String),
}

impl fmt::Display for EvidenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EvidenceError::Io(m) | EvidenceError::Denied(m) | EvidenceError::Key(m) | EvidenceError::Invalid(m) => {
                f.write_str(m)
            }
        }
    }
}

impl std::error::Error for EvidenceError {}

impl From<std::io::Error> for EvidenceError {
    fn from(e: std::io::Error) -> Self {
        EvidenceError::Io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, EvidenceError>;

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub(crate) fn random_hex(n: usize) -> Result<String> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).map_err(|e| EvidenceError::Io(format!("no randomness: {e}")))?;
    Ok(hex::encode(b))
}

/// Write a file by rename so a reader never sees half of it.
pub(crate) fn write_atomic(path: &std::path::Path, bytes: &[u8], secret: bool) -> Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", random_hex(4)?));
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if secret {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = secret;
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}
