//! Image hygiene: every image Geometer pulls (because it was not already
//! present) is appended to a pull ledger at pull time, so the images a run
//! introduced can be removed after the run, and `geo gc` can remove the
//! leftovers of crashed or failed runs. Images that were present before
//! Geometer needed them are never recorded and never removed.

use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn docker() -> Command {
    Command::new(std::env::var("GEO_DOCKER").unwrap_or_else(|_| "docker".into()))
}

pub fn present(image: &str) -> bool {
    docker()
        .args(["image", "inspect", image])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Make `image` available locally. Returns true if the image is Geometer's
/// to remove after use: it was absent (and is pulled and recorded now) or it
/// is already in the ledger. A pre-existing image of the user's returns false
/// and is never recorded.
pub fn ensure(image: &str, ledger: Option<&Path>) -> Result<bool> {
    if present(image) {
        return Ok(ledger.is_some_and(|l| ledger_entries(l).iter().any(|e| e == image)));
    }
    if let Some(l) = ledger {
        // Record before pulling: a crash during the pull still leaves a record.
        record(l, image)?;
    }
    let out = docker()
        .args(["pull", "-q", image])
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("pulling {image}"))?;
    if !out.status.success() {
        bail!("pulling {image}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(true)
}

/// Re-record an owned image once a container uses it. Container creation
/// pulls a missing image implicitly (docker create, Testcontainers on 404),
/// so if a concurrent run removed the image between `ensure` and the create,
/// the implicit re-pull would otherwise go unrecorded (measured leak).
pub fn reassert(image: &str, ledger: Option<&Path>) -> Result<()> {
    if let Some(l) = ledger
        && !ledger_entries(l).iter().any(|e| e == image)
    {
        record(l, image)?;
    }
    Ok(())
}

/// Exclusive lock on the ledger for the duration of `f`. Several geo
/// processes update one ledger concurrently; unlocked read-modify-write lost
/// entries (measured: images left behind after concurrent test hosts).
fn locked<T>(ledger: &Path, f: impl FnOnce() -> T) -> Result<T> {
    if let Some(p) = ledger.parent() {
        std::fs::create_dir_all(p)?;
    }
    let lock =
        std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(ledger.with_extension("lock"))?;
    lock.lock()?;
    let out = f();
    lock.unlock()?;
    Ok(out)
}

pub fn record(ledger: &Path, image: &str) -> Result<()> {
    locked(ledger, || -> Result<()> {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(ledger)?;
        writeln!(f, "{image}")?;
        Ok(())
    })?
}

pub fn ledger_entries(ledger: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_to_string(ledger)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    v.sort();
    v.dedup();
    v
}

/// Remove pulled images that no container uses. Returns (removed, kept-in-use).
/// Images still in use (e.g. by a concurrent run) stay in the ledger.
pub fn remove_pulled(images: &[String], ledger: Option<&Path>) -> (Vec<String>, Vec<String>) {
    let (mut removed, mut kept) = (vec![], vec![]);
    for img in images {
        if !present(img) {
            removed.push(img.clone());
            continue;
        }
        let ok = docker()
            .args(["rmi", img])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok { removed.push(img.clone()) } else { kept.push(img.clone()) }
    }
    if let Some(l) = ledger {
        let _ = locked(l, || {
            let remaining: Vec<String> = ledger_entries(l).into_iter().filter(|e| !removed.contains(e)).collect();
            std::fs::write(l, remaining.iter().map(|e| format!("{e}\n")).collect::<String>())
        });
    }
    (removed, kept)
}

/// Free space below which images pulled for a run are removed when it ends (`GEO_IMAGE_FLOOR_BYTES`,
/// default 15 GiB, the free space the README asks for).
pub fn keep_floor() -> u64 {
    std::env::var("GEO_IMAGE_FLOOR_BYTES").ok().and_then(|v| v.parse().ok()).unwrap_or(15 << 30)
}

/// Whether images pulled for a run stay for the next one: yes unless `GEO_KEEP_IMAGES=0`, or the disk
/// holding `near` (the host home) has less than [`keep_floor`] free, or that cannot be measured.
/// Kept images stay in the ledger, so `geo gc` still removes them.
pub fn keep_after_run(near: Option<&Path>) -> bool {
    let off = std::env::var("GEO_KEEP_IMAGES").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("false"));
    keep_decision(off, near.and_then(available_bytes), keep_floor())
}

/// [`keep_after_run`] without the environment: free space that cannot be measured means remove.
fn keep_decision(off: bool, free: Option<u64>, floor: u64) -> bool {
    !off && free.is_some_and(|f| f >= floor)
}

/// At the end of a run: keep the images it pulled for the next run ([`keep_after_run`]) or remove them
/// as [`remove_pulled`] does. Returns (removed, still owned).
pub fn release_after_run(images: &[String], ledger: Option<&Path>) -> (Vec<String>, Vec<String>) {
    if keep_after_run(ledger.and_then(Path::parent)) {
        return (vec![], images.to_vec());
    }
    remove_pulled(images, ledger)
}

#[cfg(unix)]
fn available_bytes(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs only writes the buffer on success; the return code is checked before any field is read.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    let block = if stat.f_frsize != 0 { stat.f_frsize as u64 } else { stat.f_bsize as u64 };
    Some((stat.f_bavail as u64).saturating_mul(block))
}

#[cfg(not(unix))]
fn available_bytes(_path: &Path) -> Option<u64> {
    None
}

/// Default ledger location for a host home.
pub fn ledger_path(home: &Path) -> PathBuf {
    home.join("pulled-images")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulled_images_are_kept_only_with_room_to_spare() {
        let gib = 1u64 << 30;
        assert!(keep_decision(false, Some(40 * gib), 15 * gib));
        assert!(!keep_decision(false, Some(10 * gib), 15 * gib), "below the floor: removed");
        assert!(!keep_decision(false, None, 15 * gib), "cannot tell: removed");
        assert!(!keep_decision(true, Some(40 * gib), 15 * gib), "GEO_KEEP_IMAGES=0: removed");
        assert!(available_bytes(Path::new("/")).is_some());
    }
}
