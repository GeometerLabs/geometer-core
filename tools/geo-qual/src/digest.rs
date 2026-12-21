use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::process::Command;

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Digest of the tracked and untracked-but-not-ignored files under `inputs`, and, when the case names `crates`, of
/// what those crates compile (crates.rs, ADR-0066). Content-based, so it is identical for a dirty tree and the
/// commit that later records the same content. Without `crates` it is exactly the digest of `inputs` alone.
pub fn inputs_digest(root: &Path, inputs: &[String], crates: &[String]) -> Result<String> {
    if crates.is_empty() {
        return files_digest(root, inputs, &[]);
    }
    let ws = crate::crates::workspace(root)?;
    with_crates(root, inputs, crates, &ws)
}

/// As `inputs_digest`, reading the workspace afresh (for tests that edit it between digests).
#[cfg(test)]
pub fn inputs_digest_uncached(root: &Path, inputs: &[String], crates: &[String]) -> Result<String> {
    with_crates(root, inputs, crates, &crate::crates::Workspace::load(root)?)
}

fn with_crates(root: &Path, inputs: &[String], crates: &[String], ws: &crate::crates::Workspace) -> Result<String> {
    let c = ws.closure(crates)?;
    let mut specs = inputs.to_vec();
    specs.extend(ws.paths(&c));
    files_digest(root, &specs, &ws.fingerprint(&c)?)
}

fn files_digest(root: &Path, inputs: &[String], extra: &[String]) -> Result<String> {
    let mut args = vec!["ls-files", "-co", "--exclude-standard", "--"];
    args.extend(inputs.iter().map(String::as_str));
    let out = Command::new("git").current_dir(root).args(&args).output().context("git ls-files")?;
    anyhow::ensure!(out.status.success(), "git ls-files failed: {}", String::from_utf8_lossy(&out.stderr));
    let mut files: Vec<String> = String::from_utf8(out.stdout)?.lines().map(str::to_owned).collect();
    files.sort();
    files.dedup();
    let mut h = Sha256::new();
    let mut n = 0usize;
    for f in &files {
        let p = root.join(f);
        // A file listed by the index but deleted in the working tree is absent.
        let content = match std::fs::read(&p) {
            Ok(c) => c,
            Err(_) => continue,
        };
        h.update(f.as_bytes());
        h.update([0]);
        h.update(sha256_hex(&content).as_bytes());
        h.update([b'\n']);
        n += 1;
    }
    anyhow::ensure!(n > 0, "inputs {:?} match no files", inputs);
    if !extra.is_empty() {
        h.update(b"crates\0");
        for l in extra {
            h.update(l.as_bytes());
            h.update([b'\n']);
        }
    }
    Ok(hex::encode(h.finalize()))
}

pub fn git_head(root: &Path) -> (Option<String>, bool) {
    let head = Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    let dirty = Command::new("git")
        .current_dir(root)
        .args(["status", "--porcelain"])
        .output()
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(true);
    (head, dirty)
}
