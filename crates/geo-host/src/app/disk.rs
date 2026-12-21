//! Free-space gate before a check writes evidence. Ported from Workbench
//! (provenance/ports/workbench-disk-gate.json): `None` means "cannot tell",
//! never "plenty", so an unsupported platform cannot silently disable the gate.

use std::path::Path;

/// Free bytes available to an unprivileged process on the filesystem
/// holding `path`, or `None` if it cannot be determined.
#[cfg(unix)]
pub fn available_bytes(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs only writes the buffer on success; the return code is
    // checked before any field is read.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let block = if stat.f_frsize != 0 { stat.f_frsize as u64 } else { stat.f_bsize as u64 };
    Some((stat.f_bavail as u64).saturating_mul(block))
}

#[cfg(not(unix))]
pub fn available_bytes(_path: &Path) -> Option<u64> {
    None
}

/// Minimum free space before a check starts (`GEO_MIN_FREE_BYTES`, default 1 GiB).
pub fn minimum() -> u64 {
    std::env::var("GEO_MIN_FREE_BYTES").ok().and_then(|v| v.parse().ok()).unwrap_or(1 << 30)
}

/// `Err(message)` when the home's filesystem has less than [`minimum`] free.
/// An unknown amount does not block (and is not reported as enough).
pub fn gate(home_dir: &Path) -> Result<Option<u64>, String> {
    match available_bytes(home_dir) {
        Some(free) if free < minimum() => Err(format!(
            "The disk is full: only {} MB is free where Geometer keeps its records ({}), and a check needs at least {} MB. Free some space and try again. Nothing was started and nothing was lost.",
            free / (1 << 20),
            home_dir.display(),
            minimum() / (1 << 20)
        )),
        other => Ok(other),
    }
}

/// Size of the reserve file kept in the home.
const RESERVE_BYTES: usize = 4 << 20;

fn reserve_path(home_dir: &Path) -> std::path::PathBuf {
    home_dir.join("reserve")
}

/// Keep a small reserve file in the home (only when there is plenty of room).
/// When the disk fills up mid-check it is deleted, so the check's final record
/// ("stopped: the disk is full") can still be written.
pub fn ensure_reserve(home_dir: &Path) {
    let p = reserve_path(home_dir);
    if p.exists() || available_bytes(home_dir).is_none_or(|f| f < (RESERVE_BYTES as u64) * 8) {
        return;
    }
    let _ = std::fs::write(&p, vec![0u8; RESERVE_BYTES]);
}

/// Free the reserve; true if there was one to free.
pub fn release_reserve(home_dir: &Path) -> bool {
    std::fs::remove_file(reserve_path(home_dir)).is_ok()
}

/// A failure that means "no room" (a file write or SQLite said so).
pub fn is_disk_full_text(t: &str) -> bool {
    t.contains("No space left") || t.contains("database or disk is full") || t.contains("disk is full")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_real_directory_reports_free_space() {
        assert!(available_bytes(&std::env::temp_dir()).is_some_and(|b| b > 0));
    }

    #[test]
    fn a_missing_path_is_unknown_not_plenty() {
        assert_eq!(available_bytes(Path::new("/definitely/not/a/real/path/for/statvfs")), None);
    }
}
