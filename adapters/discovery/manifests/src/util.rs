use crate::{MAX_DEPTH, MAX_FILES, SKIP_DIRS};
use geo_contracts::{Digest, ProjectRevision, VcsRef};
use sha2::{Digest as _, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

fn git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    // core.fsmonitor/hooksPath disabled: a repository's own git config must
    // not be able to run commands during read-only discovery.
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null"])
        .args(args)
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// Files in the source snapshot, relative to `root`, sorted. Uses git's view
/// (tracked + untracked-not-ignored) when `root` is a git work tree,
/// otherwise a bounded walk that skips generated/vendor trees.
pub fn snapshot_files(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let inside = git(root, &["rev-parse", "--is-inside-work-tree"]).is_some_and(|o| o.starts_with(b"true"));
    let mut files: Vec<PathBuf> = if inside {
        let out = git(root, &["ls-files", "-co", "--exclude-standard", "-z", "--", "."]).unwrap_or_default();
        out.split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| PathBuf::from(String::from_utf8_lossy(s).into_owned()))
            .collect()
    } else {
        let mut v = Vec::new();
        walk(root, root, 0, &mut v, false);
        v
    };
    // Symlinks are recorded but not followed; directories are not files.
    files.retain(|f| root.join(f).symlink_metadata().map(|m| m.is_file()).unwrap_or(false));
    files.sort();
    anyhow::ensure!(files.len() <= MAX_FILES * 4, "snapshot has {} files; exceeds bound", files.len());
    Ok(files)
}

fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<PathBuf>, manifests_only: bool) {
    if depth > MAX_DEPTH || out.len() >= MAX_FILES {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            walk(root, &e.path(), depth + 1, out, manifests_only);
        } else if ft.is_file() && (!manifests_only || is_manifest(&name)) {
            out.push(e.path().strip_prefix(root).unwrap().to_path_buf());
        }
    }
}

pub fn is_manifest(name: &str) -> bool {
    matches!(
        name,
        "package.json"
            | "pyproject.toml"
            | "setup.py"
            | "setup.cfg"
            | "go.mod"
            | "build.gradle"
            | "build.gradle.kts"
            | "settings.gradle"
            | "settings.gradle.kts"
            | "pom.xml"
            | "Cargo.toml"
            | "CMakeLists.txt"
            | "Makefile"
            | "GNUmakefile"
            | "Gemfile"
            | "composer.json"
            | "geometer.toml"
            | "meson.build"
    ) || name.ends_with(".csproj")
        || name.ends_with(".sln")
        || (name.starts_with("requirements") && name.ends_with(".txt"))
}

/// Manifest files (relative), found by a bounded walk that skips vendor and
/// generated directories (independent of git, so ignored-but-present
/// manifests in nested projects are still seen).
pub fn manifest_files(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut v = Vec::new();
    walk(root, root, 0, &mut v, true);
    Ok(v)
}

/// Content digest of the snapshot: sha256 over (path, sha256(content)) pairs.
/// The host computes the same digest over the copy it places in a sandbox.
pub fn snapshot_revision(root: &Path, files: &[PathBuf]) -> anyhow::Result<ProjectRevision> {
    let mut h = Sha256::new();
    for f in files {
        let bytes = std::fs::read(root.join(f))?;
        // An MCP configuration is hashed as it was before `geo mcp wrap` (ADR-0053): wrapping leaves the revision alone.
        let bytes = crate::mcp_wrap::unwrapped(f, &bytes).unwrap_or(bytes);
        h.update(f.to_string_lossy().as_bytes());
        h.update([0]);
        h.update(hex::encode(Sha256::digest(&bytes)).as_bytes());
        h.update([b'\n']);
    }
    let digest = Digest::parse(&format!("sha256:{}", hex::encode(h.finalize()))).unwrap();
    let vcs = git(root, &["rev-parse", "HEAD"]).map(|head| {
        let dirty = git(root, &["status", "--porcelain"]).is_some_and(|s| !s.is_empty());
        VcsRef { system: "git".into(), revision: String::from_utf8_lossy(&head).trim().to_string(), dirty }
    });
    Ok(ProjectRevision { digest, vcs, inputs: vec![".".into()] })
}

/// Line number (1-based) of the first line containing `needle`.
pub fn line_of(text: &str, needle: &str) -> Option<u32> {
    text.lines().position(|l| l.contains(needle)).map(|i| i as u32 + 1)
}

/// Lower bound (major, minor) of a version requirement such as ">=3.9",
/// "^18.2.0", "~3.10", "18.x", ">=16 <21", "3.11", "v20".
pub fn lower_bound(spec: &str) -> Option<(u32, u32)> {
    let s = spec.trim();
    // Pick the first comparator that is not an upper bound.
    for part in s.split([',', ' ', '|']).filter(|p| !p.is_empty()) {
        if part.starts_with('<') || part.starts_with("!=") {
            continue;
        }
        let digits: String = part
            .trim_start_matches(['>', '=', '^', '~', 'v', '*'])
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let mut it = digits.split('.').filter(|x| !x.is_empty());
        if let Some(maj) = it.next().and_then(|m| m.parse().ok()) {
            let min = it.next().and_then(|m| m.parse().ok()).unwrap_or(0);
            return Some((maj, min));
        }
    }
    None
}

/// Upper bound exclusive (major, minor) if the spec states one ("<3.12", "<21").
pub fn upper_bound(spec: &str) -> Option<(u32, u32)> {
    let part = spec.split([',', ' ']).find(|p| p.starts_with('<'))?;
    let inclusive = part.starts_with("<=");
    let digits: String =
        part.trim_start_matches(['<', '=']).chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let mut it = digits.split('.');
    let maj: u32 = it.next()?.parse().ok()?;
    let min: u32 = it.next().and_then(|m| m.parse().ok()).unwrap_or(0);
    Some(if inclusive { (maj, min + 1) } else { (maj, min) })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounds() {
        assert_eq!(lower_bound(">=3.9"), Some((3, 9)));
        assert_eq!(lower_bound("^18.2.0"), Some((18, 2)));
        assert_eq!(lower_bound(">=16 <21"), Some((16, 0)));
        assert_eq!(lower_bound("<4,>=3.10"), Some((3, 10)));
        assert_eq!(lower_bound("v20"), Some((20, 0)));
        assert_eq!(upper_bound(">=3.8,<3.12"), Some((3, 12)));
        assert_eq!(upper_bound(">=16 <=20"), Some((20, 1)));
        assert_eq!(lower_bound("*"), None);
    }
}
