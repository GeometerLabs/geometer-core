//! Dependency cache for test runs (Explanation 27, ADR-0027).
//!
//! A `geo run` installs a project's dependencies in a fresh sandbox, and
//! every fresh Geometer home (evaluations, CI) repeats that download. The
//! cache keeps what the install steps *changed* in the sandbox (files newer
//! than a marker taken just before the installs) as a tar, keyed by the
//! sandbox image digest, the install recipe (targets, working directories,
//! commands) and the project revision digest. The same revision and recipe
//! restore the tar instead of installing. It lives outside any home
//! (`GEO_CACHE_DIR`, else the user's cache directory), holds no images, and
//! `geo gc` prunes it by age and size.
//!
//! Limits, stated: installs are assumed additive (a file an install deletes
//! is not deleted on restore); dependencies resolved without a lockfile are
//! frozen at the first install until the entry ages out; `GEO_DEP_CACHE=0`
//! turns it off.

use anyhow::{Result, bail};
use sha2::{Digest as _, Sha256};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// Entries unused for this long are pruned.
pub const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
/// The cache is pruned oldest-first beyond this many bytes.
pub const MAX_BYTES: u64 = 4 << 30;
/// One entry larger than this is not stored.
pub const MAX_ENTRY: u64 = 2 << 30;

pub fn enabled() -> bool {
    std::env::var("GEO_DEP_CACHE").map(|v| v != "0").unwrap_or(true)
}

pub fn root() -> PathBuf {
    if let Some(d) = std::env::var_os("GEO_CACHE_DIR") {
        return PathBuf::from(d);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    if cfg!(target_os = "macos") {
        home.join("Library/Caches/dev.geometer/deps")
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".cache"))
            .join("geometer/deps")
    }
}

/// Content key of one group's install phase.
pub fn key(image_digest: &str, recipe: &[String], revision: &str) -> String {
    let mut h = Sha256::new();
    for part in std::iter::once(image_digest).chain(recipe.iter().map(String::as_str)).chain([revision]) {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    hex::encode(h.finalize())
}

fn tar_path(key: &str) -> PathBuf {
    root().join(format!("{key}.tar"))
}

/// The cached tar for `key`, marking it used.
pub fn lookup(key: &str) -> Option<(PathBuf, u64)> {
    let p = tar_path(key);
    let len = std::fs::metadata(&p).ok()?.len();
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&p) {
        let _ = f.set_modified(SystemTime::now());
    }
    Some((p, len))
}

/// Move a finished tar into the cache (atomically) and prune.
pub fn store(key: &str, tmp: &std::path::Path) -> Result<u64> {
    let len = std::fs::metadata(tmp)?.len();
    if len > MAX_ENTRY {
        bail!("{len} bytes exceeds the entry limit {MAX_ENTRY}");
    }
    std::fs::create_dir_all(root())?;
    let dest = tar_path(key);
    std::fs::rename(tmp, &dest).or_else(|_| std::fs::copy(tmp, &dest).map(|_| ()))?;
    prune(MAX_AGE, MAX_BYTES, false);
    Ok(len)
}

/// Remove entries older than `max_age`, then oldest-first until the cache fits
/// `max_bytes`. Returns (entries, bytes) removed (or that would be, on a dry run).
pub fn prune(max_age: Duration, max_bytes: u64, dry_run: bool) -> (usize, u64) {
    let Ok(rd) = std::fs::read_dir(root()) else { return (0, 0) };
    let mut items: Vec<(PathBuf, u64, SystemTime)> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "tar" || x == "part"))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((e.path(), m.len(), m.modified().ok()?))
        })
        .collect();
    items.sort_by_key(|i| i.2);
    let now = SystemTime::now();
    let mut total: u64 = items.iter().map(|i| i.1).sum();
    let (mut n, mut freed) = (0, 0);
    for (p, len, at) in items {
        let old = now.duration_since(at).unwrap_or_default() > max_age;
        if old || total > max_bytes {
            if !dry_run {
                let _ = std::fs::remove_file(&p);
            }
            total = total.saturating_sub(len);
            n += 1;
            freed += len;
        }
    }
    (n, freed)
}

/// A temporary path for a tar being written (pruned like an entry if abandoned).
pub fn temp_path(key: &str) -> PathBuf {
    root().join(format!("{key}.{}.part", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_depend_on_every_part_and_are_unambiguous() {
        let a = key("img", &["install a".into(), "b".into()], "rev");
        assert_ne!(a, key("img2", &["install a".into(), "b".into()], "rev"));
        assert_ne!(a, key("img", &["install a".into(), "b".into()], "rev2"));
        assert_ne!(a, key("img", &["install ab".into()], "rev"));
        assert_eq!(a, key("img", &["install a".into(), "b".into()], "rev"));
    }
}
