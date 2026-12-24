//! Provider API keys (R18, ADR-0030). A key is read only to build an
//! `Authorization` header. It never reaches tapes, evidence, logs, persisted requests or
//! answers, error messages or reports: [`Secret`] has no `Display`/`Serialize` and a
//! redacting `Debug`, and every provider failure string passes through [`scrub`].
//!
//! Where keys live:
//! - macOS: the login Keychain, a generic password with service [`SERVICE`] and the
//!   provider host as account.
//! - Other systems: a 0600 file `<home>/model-keys/<host>` (a documented gap: no
//!   Secret Service / Credential Manager yet, D33).
//! - CI and one-off runs: environment variables, never stored: the variable named with
//!   `--model-api-key-env`, else [`ENV_KEY`] (`GEO_MODEL_API_KEY`).
//!
//! `GEO_MODEL_KEY_STORE=file` forces the file store on macOS (tests, headless hosts).
//! Using a key never implies consent: a hosted call still needs [`crate::consent`].

use std::path::{Path, PathBuf};

pub const SERVICE: &str = "dev.geometer.model";
pub const ENV_KEY: &str = "GEO_MODEL_API_KEY";

/// A key's text. Deliberately not `Display`, `Serialize` or `Clone`-into-logs friendly.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Secret {
        Secret(s.into())
    }
    /// The key itself: only for the request header.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// Where a stored key is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Store {
    Keychain,
    File,
}

/// Where a key was found (never the key itself).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeySource {
    /// An environment variable, by name.
    Env(String),
    Stored(Store),
    Missing,
}

impl KeySource {
    /// For messages: where the key came from, in words.
    pub fn plain(&self) -> String {
        match self {
            KeySource::Env(v) => format!("the environment variable {v}"),
            KeySource::Stored(Store::Keychain) => "the macOS Keychain".into(),
            KeySource::Stored(Store::File) => "a private file in the Geometer home".into(),
            KeySource::Missing => "no key".into(),
        }
    }
}

/// The store this system uses by default.
pub fn default_store() -> Store {
    if cfg!(target_os = "macos") && std::env::var("GEO_MODEL_KEY_STORE").map(|v| v != "file").unwrap_or(true) {
        Store::Keychain
    } else {
        Store::File
    }
}

fn account(host: &str) -> String {
    host.trim().to_ascii_lowercase()
}

fn key_file(home: &Path, host: &str) -> PathBuf {
    let safe: String = account(host)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
        .collect();
    home.join("model-keys").join(safe)
}

/// Keep the key for a provider host in the default store. Returns where it went.
pub fn store(home: &Path, host: &str, key: &str) -> Result<Store, String> {
    store_with(default_store(), home, host, key)
}

/// [`store`] in a named store.
pub fn store_with(store: Store, home: &Path, host: &str, key: &str) -> Result<Store, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("the key is empty".into());
    }
    match store {
        Store::Keychain => {
            keychain::set(&account(host), key)
                .map_err(|e| format!("could not save the key in the Keychain: {}", scrub(&e, key)))?;
            Ok(Store::Keychain)
        }
        Store::File => {
            let f = key_file(home, host);
            std::fs::create_dir_all(f.parent().unwrap()).map_err(|e| format!("could not save the key: {e}"))?;
            write_private(&f, key.as_bytes()).map_err(|e| format!("could not save the key: {e}"))?;
            Ok(Store::File)
        }
    }
}

#[cfg(unix)]
fn write_private(f: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut o = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(f)?;
    o.write_all(bytes)?;
    std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn write_private(f: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(f, bytes)
}

/// The stored key for a provider host in a named store (never the environment).
pub fn load_stored(store: Store, home: Option<&Path>, host: &str) -> Option<(Secret, Store)> {
    match store {
        Store::Keychain => {
            let s = keychain::get(&account(host))?;
            (!s.trim().is_empty()).then(|| (Secret::new(s.trim()), Store::Keychain))
        }
        Store::File => {
            let s = std::fs::read_to_string(key_file(home?, host)).ok()?;
            (!s.trim().is_empty()).then(|| (Secret::new(s.trim()), Store::File))
        }
    }
}

/// The key for a provider host: the environment variable `env_var` (from
/// `--model-api-key-env`), else `GEO_MODEL_API_KEY`, else the stored key.
pub fn load(home: Option<&Path>, host: &str, env_var: Option<&str>) -> Option<(Secret, KeySource)> {
    load_with_env_candidates(home, host, env_var, &[])
}

/// The key for a provider host, checking an explicit override env var first, then
/// provider-native environment variables (e.g. `OPENROUTER_API_KEY`, `DEEPINFRA_API_KEY`,
/// `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`), then `GEO_MODEL_API_KEY`, and finally the
/// stored Keychain / 0600 file entry for `host`.
pub fn load_with_env_candidates(
    home: Option<&Path>,
    host: &str,
    env_var: Option<&str>,
    provider_envs: &[&str],
) -> Option<(Secret, KeySource)> {
    for v in env_var.into_iter().chain(provider_envs.iter().copied()).chain([ENV_KEY]) {
        if let Ok(k) = std::env::var(v)
            && !k.trim().is_empty()
        {
            return Some((Secret::new(k.trim()), KeySource::Env(v.to_string())));
        }
    }
    load_stored(default_store(), home, host).map(|(k, s)| (k, KeySource::Stored(s)))
}

/// Where the key for `host` would come from, without returning it.
pub fn source(home: Option<&Path>, host: &str, env_var: Option<&str>) -> KeySource {
    load(home, host, env_var).map_or(KeySource::Missing, |(_, s)| s)
}

/// Where the key for `host` would come from considering provider-specific env vars.
pub fn source_with_env_candidates(
    home: Option<&Path>,
    host: &str,
    env_var: Option<&str>,
    provider_envs: &[&str],
) -> KeySource {
    load_with_env_candidates(home, host, env_var, provider_envs)
        .map_or(KeySource::Missing, |(_, s)| s)
}

/// Forget the stored key for a provider host; whether there was one. (An environment
/// variable is the customer's own and is left alone.)
pub fn delete(home: &Path, host: &str) -> Result<bool, String> {
    delete_with(default_store(), home, host)
}

/// [`delete`] in a named store.
pub fn delete_with(store: Store, home: &Path, host: &str) -> Result<bool, String> {
    match store {
        Store::Keychain => {
            keychain::delete(&account(host)).map_err(|e| format!("could not remove the key from the Keychain: {e}"))
        }
        Store::File => match std::fs::remove_file(key_file(home, host)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("could not remove the key: {e}")),
        },
    }
}

/// Remove every occurrence of `key` from a message.
pub fn scrub(text: &str, key: &str) -> String {
    if key.len() < 4 { text.to_string() } else { text.replace(key, "***") }
}

#[cfg(target_os = "macos")]
mod keychain {
    use super::SERVICE;
    use security_framework::passwords as pw;

    pub fn set(account: &str, key: &str) -> Result<(), String> {
        pw::set_generic_password(SERVICE, account, key.as_bytes()).map_err(|e| e.to_string())
    }
    pub fn get(account: &str) -> Option<String> {
        String::from_utf8(pw::get_generic_password(SERVICE, account).ok()?).ok()
    }
    pub fn delete(account: &str) -> Result<bool, String> {
        match pw::delete_generic_password(SERVICE, account) {
            Ok(()) => Ok(true),
            Err(e) if e.code() == -25300 => Ok(false), // errSecItemNotFound
            Err(e) => Err(e.to_string()),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod keychain {
    pub fn set(_: &str, _: &str) -> Result<(), String> {
        Err("there is no keychain on this system".into())
    }
    pub fn get(_: &str) -> Option<String> {
        None
    }
    pub fn delete(_: &str) -> Result<bool, String> {
        Ok(false)
    }
}
