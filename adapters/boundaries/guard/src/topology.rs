//! The supported topology and the disk under the store (M5, ADR-0041).
//!
//! Supported: one host; one or more Guard processes on it sharing one SQLite store on a local disk.
//! A store on a network filesystem is refused with a plain message: SQLite's locking is not safe
//! there, so two hosts could both admit what only one may. Free space is checked before writing so
//! an exhausted disk follows the declared `ledger_full` policy instead of failing halfway.

use std::path::Path;

/// Filesystem type names (statfs `f_fstypename` on macOS, mount types on Linux) that are network
/// or remote filesystems.
const NETWORK_FS: &[&str] = &[
    "nfs",
    "nfs4",
    "smbfs",
    "smb",
    "smb2",
    "smb3",
    "cifs",
    "afpfs",
    "webdav",
    "ncpfs",
    "9p",
    "ceph",
    "glusterfs",
    "fuse.sshfs",
    "sshfs",
    "osxfuse",
    "macfuse",
    "davfs",
    "lustre",
    "gpfs",
    "afs",
];

/// Whether a filesystem type is a network or remote one.
pub fn is_network_fs(fs_type: &str) -> bool {
    let t = fs_type.to_ascii_lowercase();
    NETWORK_FS.iter().any(|n| t == *n || t.starts_with(&format!("{n}.")))
}

/// Refuse a store whose filesystem is a network one, in words.
pub fn check_fs_type(fs_type: &str, path: &Path) -> Result<(), String> {
    if is_network_fs(fs_type) {
        return Err(format!(
            "the Guard's store {} is on a network filesystem ({fs_type}). This is not supported: the store's locks are not reliable over a network, so two machines could both let through a call only one may. Put the store on this machine's own disk (the supported setup is one machine, see the Guard runbook)",
            path.display()
        ));
    }
    Ok(())
}

/// The filesystem type of the directory holding `path`.
#[cfg(target_os = "macos")]
pub fn fs_type(path: &Path) -> Option<String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let dir = existing_dir(path)?;
    let c = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `st` is a properly sized out-parameter.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let name: Vec<u8> = st.f_fstypename.iter().take_while(|b| **b != 0).map(|b| *b as u8).collect();
    Some(String::from_utf8_lossy(&name).into_owned())
}

/// The filesystem type of the directory holding `path` (from /proc/mounts: the longest mount
/// prefix of the path).
#[cfg(not(target_os = "macos"))]
pub fn fs_type(path: &Path) -> Option<String> {
    let dir = existing_dir(path)?.canonicalize().ok()?;
    let mounts = std::fs::read_to_string("/proc/mounts").ok()?;
    let mut best: Option<(usize, String)> = None;
    for l in mounts.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 3 {
            continue;
        }
        if dir.starts_with(f[1]) && best.as_ref().is_none_or(|(n, _)| f[1].len() > *n) {
            best = Some((f[1].len(), f[2].to_string()));
        }
    }
    best.map(|(_, t)| t)
}

fn existing_dir(path: &Path) -> Option<std::path::PathBuf> {
    let mut p = if path.is_dir() { path.to_path_buf() } else { path.parent()?.to_path_buf() };
    if p.as_os_str().is_empty() {
        p = std::path::PathBuf::from(".");
    }
    while !p.exists() {
        p = p.parent()?.to_path_buf();
    }
    Some(p)
}

/// Bytes free for this user on the filesystem holding `path`.
pub fn free_bytes(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let dir = existing_dir(path)?;
    let c = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_filesystems_are_refused_in_words_and_local_ones_pass() {
        let p = Path::new("/Volumes/share/guard/state.db");
        for t in ["nfs", "smbfs", "afpfs", "webdav", "cifs", "fuse.sshfs"] {
            let e = check_fs_type(t, p).unwrap_err();
            assert!(e.contains("network filesystem") && e.contains("one machine"), "{e}");
        }
        for t in ["apfs", "hfs", "ext4", "xfs", "btrfs", "tmpfs", "zfs"] {
            assert!(check_fs_type(t, p).is_ok(), "{t}");
        }
        let here = std::env::temp_dir();
        let t = fs_type(&here.join("x.db")).expect("the temp dir has a filesystem type");
        assert!(!is_network_fs(&t), "{t}");
        assert!(free_bytes(&here).unwrap() > 0);
    }
}
