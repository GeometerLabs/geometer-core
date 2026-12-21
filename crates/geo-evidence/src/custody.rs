//! Key custody (plan 9.3 M6; architecture 20.2): where the ledger's secrets
//! live, behind one trait. The secrets are the signing seeds of the key log
//! and the key-encryption keys that wrap each tenant's payload data keys.
//!
//! - [`FileStore`] (the default): one 0600 file per secret in the ledger's
//!   `keys/` directory, hex text, the same names as before custody existed,
//!   so older ledgers keep finding their keys.
//! - [`KeychainStore`] (macOS, opt-in): a generic password in the login
//!   Keychain per secret (service `dev.geometer.evidence`, account
//!   `<ledger id>/<name>`). Chosen with `custody.json` in the ledger root or
//!   `GEO_EVIDENCE_KEY_STORE=keychain`; never the default, because a Guard runs
//!   headless and must not wait on a Keychain prompt.
//! - [`MemoryStore`]: tests and anything that must not touch the machine's
//!   real stores.
//!
//! Custody decides who can sign and who can decrypt. It is not a hardware key:
//! anyone who can read the store (the file, or the unlocked Keychain of this
//! user) holds the secret. Deleting a file is not secure erasure on every disk.

use crate::{EvidenceError, Result, write_atomic};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A secret's bytes, wiped from memory when dropped.
pub struct Secret(zeroize::Zeroizing<Vec<u8>>);

impl Secret {
    pub fn new(b: Vec<u8>) -> Secret {
        Secret(zeroize::Zeroizing::new(b))
    }
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// Where secrets are kept. Names are short ascii ids (`key-<hex>`, `kek-<hex>`).
pub trait SecretStore: Send + Sync {
    /// `file`, `keychain` or `memory`.
    fn kind(&self) -> &'static str;
    /// Plain words for status: where the secrets are.
    fn plain(&self) -> String;
    fn get(&self, name: &str) -> Result<Option<Secret>>;
    fn put(&self, name: &str, secret: &[u8]) -> Result<()>;
    /// Returns whether something was deleted.
    fn delete(&self, name: &str) -> Result<bool>;
}

fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(EvidenceError::Key(format!("not a secret name: {name:?}")));
    }
    Ok(())
}

/// One 0600 file per secret (hex text).
pub struct FileStore {
    dir: PathBuf,
}

impl FileStore {
    pub fn new(dir: &Path) -> FileStore {
        FileStore { dir: dir.to_path_buf() }
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.secret"))
    }
}

impl SecretStore for FileStore {
    fn kind(&self) -> &'static str {
        "file"
    }
    fn plain(&self) -> String {
        format!("private files in {}", self.dir.display())
    }
    fn get(&self, name: &str) -> Result<Option<Secret>> {
        check_name(name)?;
        match std::fs::read_to_string(self.path(name)) {
            Ok(t) => {
                let t = zeroize::Zeroizing::new(t);
                Ok(hex::decode(t.trim()).ok().map(Secret::new))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    fn put(&self, name: &str, secret: &[u8]) -> Result<()> {
        check_name(name)?;
        std::fs::create_dir_all(&self.dir)?;
        let text = zeroize::Zeroizing::new(hex::encode(secret));
        write_atomic(&self.path(name), text.as_bytes(), true)
    }
    fn delete(&self, name: &str) -> Result<bool> {
        check_name(name)?;
        let p = self.path(name);
        if !p.exists() {
            return Ok(false);
        }
        // Overwrite before removing; on a copy-on-write or flash disk the old blocks may survive.
        if let Ok(m) = std::fs::metadata(&p) {
            let _ = std::fs::write(&p, vec![b'0'; m.len() as usize]);
        }
        std::fs::remove_file(&p)?;
        Ok(true)
    }
}

/// Secrets in memory only (tests; nothing touches the machine's stores).
#[derive(Clone, Default)]
pub struct MemoryStore {
    map: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
}

impl MemoryStore {
    pub fn new() -> MemoryStore {
        MemoryStore::default()
    }
    /// Names held, for tests.
    pub fn names(&self) -> Vec<String> {
        self.map.lock().map(|m| m.keys().cloned().collect()).unwrap_or_default()
    }
}

impl SecretStore for MemoryStore {
    fn kind(&self) -> &'static str {
        "memory"
    }
    fn plain(&self) -> String {
        "memory only (nothing is kept when the program stops)".into()
    }
    fn get(&self, name: &str) -> Result<Option<Secret>> {
        check_name(name)?;
        Ok(self
            .map
            .lock()
            .map_err(|_| EvidenceError::Key("store poisoned".into()))?
            .get(name)
            .cloned()
            .map(Secret::new))
    }
    fn put(&self, name: &str, secret: &[u8]) -> Result<()> {
        check_name(name)?;
        self.map.lock().map_err(|_| EvidenceError::Key("store poisoned".into()))?.insert(name.into(), secret.to_vec());
        Ok(())
    }
    fn delete(&self, name: &str) -> Result<bool> {
        check_name(name)?;
        Ok(self.map.lock().map_err(|_| EvidenceError::Key("store poisoned".into()))?.remove(name).is_some())
    }
}

/// The macOS login Keychain (opt-in).
pub struct KeychainStore {
    ledger: String,
}

pub const KEYCHAIN_SERVICE: &str = "dev.geometer.evidence";

impl KeychainStore {
    pub fn new(ledger_id: &str) -> KeychainStore {
        KeychainStore { ledger: ledger_id.into() }
    }
    fn account(&self, name: &str) -> String {
        format!("{}/{name}", self.ledger)
    }
}

impl SecretStore for KeychainStore {
    fn kind(&self) -> &'static str {
        "keychain"
    }
    fn plain(&self) -> String {
        "the macOS Keychain of this user".into()
    }
    fn get(&self, name: &str) -> Result<Option<Secret>> {
        check_name(name)?;
        keychain::get(&self.account(name)).map(|o| o.map(Secret::new))
    }
    fn put(&self, name: &str, secret: &[u8]) -> Result<()> {
        check_name(name)?;
        keychain::set(&self.account(name), secret)
    }
    fn delete(&self, name: &str) -> Result<bool> {
        check_name(name)?;
        keychain::delete(&self.account(name))
    }
}

#[cfg(target_os = "macos")]
mod keychain {
    use super::KEYCHAIN_SERVICE;
    use crate::{EvidenceError, Result};
    use security_framework::passwords as pw;

    const NOT_FOUND: i32 = -25300; // errSecItemNotFound

    pub fn get(account: &str) -> Result<Option<Vec<u8>>> {
        match pw::get_generic_password(KEYCHAIN_SERVICE, account) {
            Ok(b) => Ok(hex::decode(String::from_utf8_lossy(&b).trim()).ok()),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(EvidenceError::Key(format!("the Keychain refused: {e}"))),
        }
    }
    pub fn set(account: &str, secret: &[u8]) -> Result<()> {
        let text = zeroize::Zeroizing::new(hex::encode(secret));
        pw::set_generic_password(KEYCHAIN_SERVICE, account, text.as_bytes())
            .map_err(|e| EvidenceError::Key(format!("could not save in the Keychain: {e}")))
    }
    pub fn delete(account: &str) -> Result<bool> {
        match pw::delete_generic_password(KEYCHAIN_SERVICE, account) {
            Ok(()) => Ok(true),
            Err(e) if e.code() == NOT_FOUND => Ok(false),
            Err(e) => Err(EvidenceError::Key(format!("the Keychain refused: {e}"))),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod keychain {
    use crate::{EvidenceError, Result};
    pub fn get(_: &str) -> Result<Option<Vec<u8>>> {
        Err(EvidenceError::Key("there is no Keychain on this system".into()))
    }
    pub fn set(_: &str, _: &[u8]) -> Result<()> {
        Err(EvidenceError::Key("there is no Keychain on this system".into()))
    }
    pub fn delete(_: &str) -> Result<bool> {
        Err(EvidenceError::Key("there is no Keychain on this system".into()))
    }
}

/// The store a ledger root is configured for: `custody.json`
/// (`{"store": "file" | "keychain"}`), else `GEO_EVIDENCE_KEY_STORE`, else files.
pub fn configured(root: &Path, ledger_id: &str) -> Arc<dyn SecretStore> {
    let from_file = std::fs::read(root.join("custody.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v["store"].as_str().map(str::to_string));
    let choice = from_file.or_else(|| std::env::var("GEO_EVIDENCE_KEY_STORE").ok()).unwrap_or_default();
    match choice.as_str() {
        "keychain" if cfg!(target_os = "macos") => Arc::new(KeychainStore::new(ledger_id)),
        _ => Arc::new(FileStore::new(&root.join("keys"))),
    }
}

/// Record the store a ledger root uses from now on.
pub fn set_configured(root: &Path, kind: &str) -> Result<()> {
    if !matches!(kind, "file" | "keychain") {
        return Err(EvidenceError::Invalid(format!("unknown key store {kind}: use file or keychain")));
    }
    if kind == "keychain" && !cfg!(target_os = "macos") {
        return Err(EvidenceError::Invalid("the Keychain exists only on macOS".into()));
    }
    write_atomic(&root.join("custody.json"), serde_json::json!({"v": 1, "store": kind}).to_string().as_bytes(), false)
}

/// Copy the named secrets from one store to another, check each copy, then
/// delete the originals. Stops at the first failure, leaving the originals.
pub fn migrate(from: &dyn SecretStore, to: &dyn SecretStore, names: &[String]) -> Result<usize> {
    let mut moved = vec![];
    for n in names {
        let Some(s) = from.get(n)? else { continue };
        to.put(n, s.bytes())?;
        match to.get(n)? {
            Some(c) if c.bytes() == s.bytes() => moved.push(n.clone()),
            _ => return Err(EvidenceError::Key(format!("the copy of {n} in the new store does not read back"))),
        }
    }
    for n in &moved {
        from.delete(n)?;
    }
    Ok(moved.len())
}
