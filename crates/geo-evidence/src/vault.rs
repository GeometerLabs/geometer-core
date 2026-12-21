//! Payload encryption at rest (plan 9.3 M6; architecture 20.2), a control
//! separate from redaction: redaction decides what is kept, encryption who can
//! read what is kept.
//!
//! - Each tenant has data keys (32 random bytes, a new one every
//!   `data_key_rotate_days`). A payload is sealed with XChaCha20-Poly1305
//!   (RustCrypto `chacha20poly1305`, a random 24-byte nonce) under the
//!   tenant's current data key. The associated data binds the ciphertext to
//!   its tenant, sequence and commitment, so a payload file cannot be moved to
//!   another entry or tenant without failing to open.
//! - Data keys are stored only wrapped (sealed) by the ledger's key-encryption
//!   key, which lives in custody ([`crate::custody`]): files by default, the
//!   macOS Keychain when chosen. A copy of the ledger directory without the
//!   key-encryption key does not reveal payloads.
//! - Crypto-shredding: destroying a data key makes every payload sealed under
//!   it unreadable, including copies in backups; the payload files are deleted
//!   too and a tombstone entry records what went.
//!
//! Layout under a tenant: `vault/dek-<id>.json` (`{v, tenant, dek, kek,
//! created_ms, nonce, wrapped}`); under the ledger root: `vault/keks.json` (the
//! key-encryption key ids, no secrets). Payloads written before encryption
//! (version 1 files, plain) stay readable and are re-sealed by
//! [`crate::Ledger::maintain`].

use crate::custody::SecretStore;
use crate::{EvidenceError, Result, random_hex, write_atomic};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};

pub const ALG: &str = "xchacha20poly1305";

fn rand_bytes(n: usize) -> Result<Vec<u8>> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).map_err(|e| EvidenceError::Io(format!("no randomness: {e}")))?;
    Ok(b)
}

fn seal(key: &[u8], aad: &[u8], plain: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let c = XChaCha20Poly1305::new_from_slice(key).map_err(|_| EvidenceError::Key("bad key length".into()))?;
    let nonce = rand_bytes(24)?;
    let ct = c
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: plain, aad })
        .map_err(|_| EvidenceError::Key("could not encrypt".into()))?;
    Ok((nonce, ct))
}

fn open(key: &[u8], aad: &[u8], nonce: &[u8], ct: &[u8]) -> Option<zeroize::Zeroizing<Vec<u8>>> {
    let c = XChaCha20Poly1305::new_from_slice(key).ok()?;
    if nonce.len() != 24 {
        return None;
    }
    c.decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad }).ok().map(zeroize::Zeroizing::new)
}

fn dek_aad(tenant: &str, dek: &str) -> Vec<u8> {
    format!("geo-dek/1\n{tenant}\n{dek}").into_bytes()
}

/// What a payload's ciphertext is bound to.
pub fn payload_aad(tenant: &str, seq: u64, commitment: &str) -> Vec<u8> {
    format!("geo-payload/1\n{tenant}\n{seq}\n{commitment}").into_bytes()
}

/// Why a sealed payload cannot be opened, in words a person can act on.
#[derive(Debug, Clone, PartialEq)]
pub enum Locked {
    /// The data key was destroyed on purpose (retention or deletion), and a tombstone says so.
    Shredded,
    /// The data key's file is gone and nothing records why.
    DataKeyLost,
    /// The key-encryption key is not in this machine's custody.
    KeyUnavailable(String),
    /// The ciphertext or its key does not open: altered, moved or wrong key.
    DoesNotOpen,
}

impl Locked {
    pub fn plain(&self) -> String {
        match self {
            Locked::Shredded => "its key was destroyed on purpose, so it can never be read again".into(),
            Locked::DataKeyLost => {
                "its key is missing and nothing records why: it was lost or removed outside Geometer".into()
            }
            Locked::KeyUnavailable(k) => format!("the key that unlocks it ({k}) is not available on this machine"),
            Locked::DoesNotOpen => "it does not open with its key: it was altered, moved, or the key is wrong".into(),
        }
    }
}

pub struct Vault<'a> {
    root: &'a Path,
    store: &'a dyn SecretStore,
}

impl<'a> Vault<'a> {
    pub fn new(root: &'a Path, store: &'a dyn SecretStore) -> Vault<'a> {
        Vault { root, store }
    }

    fn keks_path(&self) -> PathBuf {
        self.root.join("vault").join("keks.json")
    }

    fn keks(&self) -> Vec<J> {
        std::fs::read(self.keks_path())
            .ok()
            .and_then(|b| serde_json::from_slice::<J>(&b).ok())
            .and_then(|v| v["keks"].as_array().cloned())
            .unwrap_or_default()
    }

    /// Custody names of every key-encryption key this ledger has used.
    pub fn kek_names(&self) -> Vec<String> {
        self.keks().iter().filter_map(|k| k["id"].as_str().map(str::to_string)).collect()
    }

    /// The current key-encryption key (created on first use, or when the
    /// previous one is not in custody any more: payloads it wrapped stay
    /// locked until it is restored, and new payloads are not held back).
    fn current_kek(&self, now: u64) -> Result<(String, crate::custody::Secret)> {
        let keks = self.keks();
        if let Some(id) = keks.last().and_then(|k| k["id"].as_str())
            && let Some(s) = self.store.get(id)?
        {
            return Ok((id.to_string(), s));
        }
        let id = format!("kek-{}", random_hex(8)?);
        let secret = crate::custody::Secret::new(rand_bytes(32)?);
        self.store.put(&id, secret.bytes())?;
        let mut list = keks;
        list.push(json!({"id": id, "created_ms": now, "store": self.store.kind(),
            "note": if list.is_empty() { "first key-encryption key" } else { "the previous key-encryption key is not in custody; payloads it protects stay locked until it is restored" }}));
        std::fs::create_dir_all(self.root.join("vault"))?;
        write_atomic(&self.keks_path(), serde_json::to_vec_pretty(&json!({"v": 1, "keks": list}))?.as_slice(), false)?;
        Ok((id, secret))
    }

    fn dek_dir(tenant_dir: &Path) -> PathBuf {
        tenant_dir.join("vault")
    }

    fn is_valid_dek_id(dek: &str) -> bool {
        let Some(hex_part) = dek.strip_prefix("dek-") else {
            return false;
        };
        !hex_part.is_empty() && hex_part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }

    fn dek_path(tenant_dir: &Path, dek: &str) -> Result<PathBuf> {
        if !Self::is_valid_dek_id(dek) {
            return Err(EvidenceError::Invalid(format!("invalid data key id {dek:?}")));
        }
        Ok(Self::dek_dir(tenant_dir).join(format!("{dek}.json")))
    }

    /// The data keys of a tenant as stored (wrapped), oldest first.
    pub fn deks(tenant_dir: &Path) -> Vec<J> {
        let mut v: Vec<J> = std::fs::read_dir(Self::dek_dir(tenant_dir))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("dek-"))
            .filter_map(|e| std::fs::read(e.path()).ok())
            .filter_map(|b| serde_json::from_slice::<J>(&b).ok())
            .collect();
        v.sort_by_key(|d| d["created_ms"].as_u64().unwrap_or(0));
        v
    }

    /// The tenant's current data key, unwrapped; a new one when there is none
    /// or the newest is older than `rotate_ms`.
    fn current_dek(
        &self,
        tenant: &str,
        tenant_dir: &Path,
        now: u64,
        rotate_ms: Option<u64>,
    ) -> Result<(String, zeroize::Zeroizing<Vec<u8>>)> {
        if let Some(d) = Self::deks(tenant_dir).last()
            && rotate_ms.is_none_or(|r| now.saturating_sub(d["created_ms"].as_u64().unwrap_or(0)) < r)
            && let Ok(k) = self.unwrap_dek(tenant, d)
        {
            return Ok((d["dek"].as_str().unwrap_or("").to_string(), k));
        }
        let (kek_id, kek) = self.current_kek(now)?;
        let dek = format!("dek-{}", random_hex(8)?);
        let key = zeroize::Zeroizing::new(rand_bytes(32)?);
        let (nonce, wrapped) = seal(kek.bytes(), &dek_aad(tenant, &dek), &key)?;
        std::fs::create_dir_all(Self::dek_dir(tenant_dir))?;
        let doc = json!({"v": 1, "tenant": tenant, "dek": dek, "kek": kek_id, "alg": ALG, "created_ms": now,
            "nonce": hex::encode(nonce), "wrapped": hex::encode(wrapped)});
        write_atomic(&Self::dek_path(tenant_dir, &dek)?, doc.to_string().as_bytes(), true)?;
        Ok((dek, key))
    }

    fn unwrap_dek(&self, tenant: &str, d: &J) -> std::result::Result<zeroize::Zeroizing<Vec<u8>>, Locked> {
        let kek_id = d["kek"].as_str().unwrap_or("");
        let dek = d["dek"].as_str().unwrap_or("");
        let kek = match self.store.get(kek_id) {
            Ok(Some(k)) => k,
            _ => return Err(Locked::KeyUnavailable(kek_id.to_string())),
        };
        let nonce = hex::decode(d["nonce"].as_str().unwrap_or("")).unwrap_or_default();
        let ct = hex::decode(d["wrapped"].as_str().unwrap_or("")).unwrap_or_default();
        open(kek.bytes(), &dek_aad(tenant, dek), &nonce, &ct).ok_or(Locked::DoesNotOpen)
    }

    /// Seal a payload document for one entry. Returns the file document.
    #[allow(clippy::too_many_arguments)]
    pub fn seal_payload(
        &self,
        tenant: &str,
        tenant_dir: &Path,
        seq: u64,
        commitment: &str,
        plain: &[u8],
        now: u64,
        rotate_ms: Option<u64>,
    ) -> Result<J> {
        let (dek, key) = self.current_dek(tenant, tenant_dir, now, rotate_ms)?;
        let (nonce, ct) = seal(&key, &payload_aad(tenant, seq, commitment), plain)?;
        Ok(json!({"v": 2, "seq": seq, "state": "present", "alg": ALG, "dek": dek, "at_ms": now,
            "nonce": hex::encode(nonce), "ct": hex::encode(ct)}))
    }

    /// Open a sealed payload document. `shredded` says whether a tombstone
    /// records that its data key was destroyed.
    pub fn open_payload(
        &self,
        tenant: &str,
        tenant_dir: &Path,
        doc: &J,
        commitment: &str,
        shredded: bool,
    ) -> std::result::Result<zeroize::Zeroizing<Vec<u8>>, Locked> {
        let dek = doc["dek"].as_str().unwrap_or("");
        let Ok(path) = Self::dek_path(tenant_dir, dek) else {
            return Err(Locked::DoesNotOpen);
        };
        let Some(d) = std::fs::read(path).ok().and_then(|b| serde_json::from_slice::<J>(&b).ok()) else {
            return Err(if shredded { Locked::Shredded } else { Locked::DataKeyLost });
        };
        let key = self.unwrap_dek(tenant, &d)?;
        let seq = doc["seq"].as_u64().unwrap_or(0);
        let nonce = hex::decode(doc["nonce"].as_str().unwrap_or("")).unwrap_or_default();
        let ct = hex::decode(doc["ct"].as_str().unwrap_or("")).unwrap_or_default();
        open(&key, &payload_aad(tenant, seq, commitment), &nonce, &ct).ok_or(Locked::DoesNotOpen)
    }

    /// Destroy a data key (crypto-shredding). The caller deletes the payload
    /// files and records the tombstone.
    pub fn destroy_dek(tenant_dir: &Path, dek: &str) -> Result<bool> {
        let p = Self::dek_path(tenant_dir, dek)?;
        if !p.exists() {
            return Ok(false);
        }
        if let Ok(m) = std::fs::metadata(&p) {
            let _ = std::fs::write(&p, vec![b'0'; m.len() as usize]);
        }
        std::fs::remove_file(&p)?;
        Ok(true)
    }

    /// Re-wrap every data key of a tenant under the current key-encryption key
    /// (after a new one is made, or keys move between stores).
    pub fn rewrap(&self, tenant: &str, tenant_dir: &Path, now: u64) -> Result<usize> {
        let (kek_id, kek) = self.current_kek(now)?;
        let mut n = 0;
        for d in Self::deks(tenant_dir) {
            if d["kek"].as_str() == Some(kek_id.as_str()) {
                continue;
            }
            let Ok(key) = self.unwrap_dek(tenant, &d) else { continue };
            let dek = d["dek"].as_str().unwrap_or("").to_string();
            let (nonce, wrapped) = seal(kek.bytes(), &dek_aad(tenant, &dek), &key)?;
            let mut nd = d.clone();
            nd["kek"] = json!(kek_id);
            nd["nonce"] = json!(hex::encode(nonce));
            nd["wrapped"] = json!(hex::encode(wrapped));
            write_atomic(&Self::dek_path(tenant_dir, &dek)?, nd.to_string().as_bytes(), true)?;
            n += 1;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dek_path_rejects_traversal_and_malformed_ids() {
        let base = Path::new("/tmp/tenant");
        for bad in [
            "",
            "dek-",
            "../evil",
            "dek-../evil",
            "dek-0123/4567",
            "dek-0123\\4567",
            "dek-ABCDEF01",
            "dek-0123zz",
            "kek-0123abcd",
        ] {
            assert!(Vault::dek_path(base, bad).is_err(), "expected rejection for {bad:?}");
            assert!(Vault::destroy_dek(base, bad).is_err(), "expected destroy_dek rejection for {bad:?}");
        }
        let ok = Vault::dek_path(base, "dek-0123456789abcdef").unwrap();
        assert_eq!(ok, base.join("vault").join("dek-0123456789abcdef.json"));
    }
}
