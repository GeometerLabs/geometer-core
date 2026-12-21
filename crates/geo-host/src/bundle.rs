//! The versioned adapter bundle (R13): the gateway that is placed into
//! sandboxes, the service recipes and the image catalog, with a manifest of
//! their digests.
//!
//! An installed candidate carries the bundle as files next to the program
//! (`<candidate>/adapters/`). The program also embeds the same artifacts, so at startup the host
//! checks three things agree: the candidate named in the manifest, each file's
//! digest against the manifest, and the manifest's digests against what this
//! program embeds. A mismatch is a dependency mismatch: the host refuses to
//! start checks and says what is wrong and how to fix it. A build that is not
//! installed (cargo, tests) has no bundle beside it and nothing is checked.
//!
//! `geo doctor` restores damaged bundle files from the embedded copies (safe:
//! the program is what defines them).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Set by the release script (`GEO_CANDIDATE`), `dev` for other builds.
pub const CANDIDATE: &str = match option_env!("GEO_CANDIDATE") {
    Some(v) => v,
    None => "dev",
};
/// Source commit the candidate was built from (`GEO_COMMIT`), if recorded.
pub const COMMIT: &str = match option_env!("GEO_COMMIT") {
    Some(v) => v,
    None => "unknown",
};

pub const MANIFEST_FILE: &str = "bundle.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Artifact {
    pub id: String,
    /// gateway | recipe | catalog | program
    pub kind: String,
    /// Path relative to the bundle directory.
    pub file: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub candidate: String,
    pub commit: String,
    pub gateway_target: String,
    pub artifacts: Vec<Artifact>,
}

pub fn sha256_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

/// What this program embeds, as (artifact, bytes).
fn embedded() -> Vec<(Artifact, Vec<u8>)> {
    let mut v = vec![];
    let gw = geo_gateway_embed::BINARY.to_vec();
    v.push((
        Artifact {
            id: "gateway".into(),
            kind: "gateway".into(),
            file: format!("geo-gateway-{}", geo_gateway_embed::TARGET),
            sha256: sha256_hex(&gw),
            bytes: gw.len() as u64,
        },
        gw,
    ));
    for (id, text) in geo_env::recipes::embedded_sources() {
        v.push((
            Artifact {
                id: format!("recipe:{id}"),
                kind: "recipe".into(),
                file: format!("recipes/{id}.toml"),
                sha256: sha256_hex(text.as_bytes()),
                bytes: text.len() as u64,
            },
            text.as_bytes().to_vec(),
        ));
    }
    v
}

/// The image catalog (source `recipes/images.toml`) is documentation of the
/// images discovery may pull; it ships beside the bundle and is checked as a
/// file only. `packaged` is its content when a packager supplies it.
fn catalog(packaged: Option<&[u8]>) -> Option<(Artifact, Vec<u8>)> {
    packaged.map(|b| {
        (
            Artifact {
                id: "images".into(),
                kind: "catalog".into(),
                file: "images.toml".into(),
                sha256: sha256_hex(b),
                bytes: b.len() as u64,
            },
            b.to_vec(),
        )
    })
}

/// The separate programs an installed candidate ships beside the host (Guard
/// and the standalone evidence verifier). They are listed in the manifest with
/// their digests and checked at startup like the rest, but they cannot be
/// embedded in the program that checks them: only a packager has their bytes.
pub const PROGRAMS: [&str; 2] = ["geo-guard", "geo-verify"];

/// Manifest id and bundle-relative path of a shipped program.
fn program_ids(name: &str) -> (String, String) {
    (format!("program:{name}"), format!("programs/{name}"))
}

/// Write the bundle this program defines into `dir` (release packaging).
pub fn emit(dir: &Path, images_catalog: Option<&Path>) -> anyhow::Result<Manifest> {
    emit_with(dir, images_catalog, &[])
}

/// As [`emit`], also shipping `programs` (name, built file) with their digests.
pub fn emit_with(
    dir: &Path,
    images_catalog: Option<&Path>,
    programs: &[(String, PathBuf)],
) -> anyhow::Result<Manifest> {
    use std::os::unix::fs::PermissionsExt;
    let cat = images_catalog.map(std::fs::read).transpose()?;
    let mut arts = vec![];
    for (a, bytes) in embedded().into_iter().chain(catalog(cat.as_deref())) {
        let p = dir.join(&a.file);
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(&p, bytes)?;
        if a.kind == "gateway" {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))?;
        }
        arts.push(a);
    }
    for (name, src) in programs {
        let bytes = std::fs::read(src).map_err(|e| anyhow::anyhow!("{}: {e}", src.display()))?;
        let (id, file) = program_ids(name);
        let p = dir.join(&file);
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(&p, &bytes)?;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))?;
        arts.push(Artifact { id, kind: "program".into(), file, sha256: sha256_hex(&bytes), bytes: bytes.len() as u64 });
    }
    let m = Manifest {
        format: 1,
        candidate: CANDIDATE.into(),
        commit: COMMIT.into(),
        gateway_target: geo_gateway_embed::TARGET.into(),
        artifacts: arts,
    };
    std::fs::write(dir.join(MANIFEST_FILE), serde_json::to_vec_pretty(&m)?)?;
    Ok(m)
}

/// Where an installed program's bundle is, if it has one: `GEO_ADAPTER_BUNDLE`
/// (tests) or `<exe dir>/../adapters` (CLI install).
pub fn locate() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("GEO_ADAPTER_BUNDLE") {
        return Some(PathBuf::from(p));
    }
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let d = exe.parent()?;
    Some(d.join("../adapters")).filter(|p| p.join(MANIFEST_FILE).is_file())
}

/// A program shipped with an installed candidate, checked against the manifest
/// (candidate and digest) before it is used. `Ok(None)` when this program is
/// not installed (a development build: the caller looks in the build tree).
/// `Err` is a dependency mismatch in words, with the fix.
pub fn program(name: &str) -> Result<Option<PathBuf>, String> {
    let Some(dir) = locate() else { return Ok(None) };
    program_at(&dir, name).map(Some)
}

pub fn program_at(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let (id, _) = program_ids(name);
    let m: Manifest = std::fs::read(dir.join(MANIFEST_FILE))
        .map_err(|e| e.to_string())
        .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
        .map_err(|e| format!("Geometer's adapter bundle at {} cannot be read ({e}). {FIX}", dir.display()))?;
    if m.candidate != CANDIDATE {
        return Err(format!(
            "{name} is for Geometer {} but this is Geometer {CANDIDATE}, so it was not started. {FIX}",
            m.candidate
        ));
    }
    let Some(a) = m.artifacts.iter().find(|a| a.id == id) else {
        return Err(format!(
            "This install does not include {name}, so it was not started. Install Geometer again with its installer."
        ));
    };
    let path = dir.join(&a.file);
    match std::fs::read(&path) {
        Err(_) => {
            Err(format!("{name} is missing from this install ({}), so it was not started. {FIX}", path.display()))
        }
        Ok(b) if sha256_hex(&b) != a.sha256 => Err(format!(
            "{name} has been changed or damaged (its fingerprint does not match the one this Geometer shipped with), so it was not started. Install Geometer again with its installer."
        )),
        Ok(_) => Ok(path),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    /// No bundle beside this program (a development build): nothing to check.
    NotInstalled,
    Ok {
        candidate: String,
        artifacts: usize,
    },
    /// A dependency mismatch, in words, with the fix.
    Refused {
        what: String,
        fix: String,
    },
}

impl Status {
    pub fn message(&self) -> Option<String> {
        match self {
            Status::Refused { what, fix } => Some(format!("{what} {fix}")),
            _ => None,
        }
    }
}

const FIX: &str = "Run `geo doctor` to restore it, or install Geometer again with its installer.";

/// Check the bundle at `dir` against this program.
pub fn verify_at(dir: &Path) -> Status {
    let refused = |what: String| Status::Refused { what, fix: FIX.into() };
    let m: Manifest = match std::fs::read(dir.join(MANIFEST_FILE))
        .map_err(|e| e.to_string())
        .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
    {
        Ok(m) => m,
        Err(e) => {
            return refused(format!(
                "Geometer's adapter bundle at {} cannot be read ({e}), so no check was started.",
                dir.display()
            ));
        }
    };
    if m.candidate != CANDIDATE {
        return Status::Refused {
            what: format!(
                "This Geometer is version {CANDIDATE} but the adapter bundle beside it is for version {}, so no check \
                 was started to avoid running with the wrong pieces.",
                m.candidate
            ),
            fix: FIX.into(),
        };
    }
    let emb = embedded();
    for a in &m.artifacts {
        match std::fs::read(dir.join(&a.file)) {
            Err(_) => {
                return refused(format!(
                    "The adapter bundle is missing {} ({}), so no check was started.",
                    a.id, a.file
                ));
            }
            Ok(b) if sha256_hex(&b) != a.sha256 => {
                return refused(format!(
                    "The adapter bundle's {} ({}) has been changed or damaged (its fingerprint does not match), so no \
                     check was started.",
                    a.id, a.file
                ));
            }
            Ok(_) => {}
        }
        if let Some((e, _)) = emb.iter().find(|(e, _)| e.id == a.id)
            && e.sha256 != a.sha256
        {
            return refused(format!(
                "The adapter bundle's {} does not match the one built into this Geometer, so no check was started.",
                a.id
            ));
        }
    }
    for (e, _) in &emb {
        if !m.artifacts.iter().any(|a| a.id == e.id) {
            return refused(format!("The adapter bundle does not list {}, so no check was started.", e.id));
        }
    }
    Status::Ok { candidate: m.candidate, artifacts: m.artifacts.len() }
}

/// Startup check for the installed program (see the module docs).
pub fn verify() -> Status {
    match locate() {
        None => Status::NotInstalled,
        Some(d) => verify_at(&d),
    }
}

/// Restore the bundle files from what this program embeds. Returns what was
/// rewritten. The catalog is left alone (only a packager has its content).
pub fn repair(dir: &Path) -> anyhow::Result<Vec<String>> {
    let mut fixed = vec![];
    let old: Option<Manifest> =
        std::fs::read(dir.join(MANIFEST_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok());
    // Programs cannot be rebuilt from this program: their entries stay listed, so damage to one keeps being refused.
    let programs: Vec<Artifact> =
        old.as_ref().map(|m| m.artifacts.iter().filter(|a| a.kind == "program").cloned().collect()).unwrap_or_default();
    let cat = old.as_ref().and_then(|m| m.artifacts.iter().find(|a| a.kind == "catalog").cloned());
    let cat_bytes = cat.as_ref().and_then(|a| std::fs::read(dir.join(&a.file)).ok());
    let cat_ok = cat.as_ref().zip(cat_bytes.as_ref()).is_some_and(|(a, b)| sha256_hex(b) == a.sha256);
    let mut arts = vec![];
    for (a, bytes) in embedded() {
        let p = dir.join(&a.file);
        let ok = std::fs::read(&p).is_ok_and(|b| sha256_hex(&b) == a.sha256);
        if !ok {
            std::fs::create_dir_all(p.parent().unwrap())?;
            std::fs::write(&p, bytes)?;
            if a.kind == "gateway" {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))?;
            }
            fixed.push(a.id.clone());
        }
        arts.push(a);
    }
    if cat_ok && let Some(a) = cat {
        arts.push(a);
    }
    arts.extend(programs);
    let m = Manifest {
        format: 1,
        candidate: CANDIDATE.into(),
        commit: COMMIT.into(),
        gateway_target: geo_gateway_embed::TARGET.into(),
        artifacts: arts,
    };
    let stale_manifest = old.as_ref().is_none_or(|o| o.candidate != m.candidate || o.artifacts != m.artifacts);
    if stale_manifest {
        std::fs::write(dir.join(MANIFEST_FILE), serde_json::to_vec_pretty(&m)?)?;
        fixed.push("manifest".into());
    }
    Ok(fixed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_bundle_verifies_and_damage_is_named() {
        let d = tempfile::tempdir().unwrap();
        emit(d.path(), None).unwrap();
        assert!(matches!(verify_at(d.path()), Status::Ok { .. }));
        std::fs::write(d.path().join("recipes/redis.toml"), "tampered").unwrap();
        let Status::Refused { what, fix } = verify_at(d.path()) else { panic!("expected refusal") };
        assert!(what.contains("recipe:redis"), "{what}");
        assert!(fix.contains("geo doctor"));
        assert_eq!(repair(d.path()).unwrap(), vec!["recipe:redis".to_string()]);
        assert!(matches!(verify_at(d.path()), Status::Ok { .. }));
    }

    #[test]
    fn shipped_programs_are_listed_checked_and_never_silently_replaced() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("built-guard");
        std::fs::write(&src, b"#!/bin/sh\nexit 0\n").unwrap();
        let b = d.path().join("bundle");
        let m = emit_with(&b, None, &[("geo-guard".into(), src)]).unwrap();
        assert!(m.artifacts.iter().any(|a| a.id == "program:geo-guard" && a.kind == "program"));
        assert!(matches!(verify_at(&b), Status::Ok { .. }));
        assert!(program_at(&b, "geo-guard").unwrap().ends_with("programs/geo-guard"));
        // Not shipped: refused in words.
        assert!(program_at(&b, "geo-verify").unwrap_err().contains("does not include geo-verify"));
        // Damaged: the startup check and the program lookup both refuse; repair cannot invent it.
        std::fs::write(b.join("programs/geo-guard"), "tampered").unwrap();
        let Status::Refused { what, .. } = verify_at(&b) else { panic!("expected refusal") };
        assert!(what.contains("program:geo-guard"), "{what}");
        assert!(program_at(&b, "geo-guard").unwrap_err().contains("changed or damaged"));
        repair(&b).unwrap();
        assert!(matches!(verify_at(&b), Status::Refused { .. }), "a damaged program stays refused");
    }

    #[test]
    fn a_bundle_from_another_candidate_is_a_mismatch() {
        let d = tempfile::tempdir().unwrap();
        let mut m = emit(d.path(), None).unwrap();
        m.candidate = "some-other-candidate".into();
        std::fs::write(d.path().join(MANIFEST_FILE), serde_json::to_vec(&m).unwrap()).unwrap();
        let Status::Refused { what, .. } = verify_at(d.path()) else { panic!("expected refusal") };
        assert!(what.contains("some-other-candidate"), "{what}");
        assert!(!repair(d.path()).unwrap().is_empty());
        assert!(matches!(verify_at(d.path()), Status::Ok { .. }));
    }

    #[test]
    fn a_manifest_that_disagrees_with_the_program_is_a_mismatch() {
        let d = tempfile::tempdir().unwrap();
        let mut m = emit(d.path(), None).unwrap();
        // A consistent but different gateway: files and manifest agree with each
        // other, not with this program.
        std::fs::write(d.path().join(&m.artifacts[0].file), b"a different gateway").unwrap();
        m.artifacts[0].sha256 = sha256_hex(b"a different gateway");
        std::fs::write(d.path().join(MANIFEST_FILE), serde_json::to_vec(&m).unwrap()).unwrap();
        let Status::Refused { what, .. } = verify_at(d.path()) else { panic!("expected refusal") };
        assert!(what.contains("built into this Geometer"), "{what}");
    }
}
