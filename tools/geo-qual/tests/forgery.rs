//! The gate checker must not accept evidence it cannot re-derive: a
//! hand-written manifest, tampered raw logs, a failing raw log behind a
//! "pass" manifest, or evidence whose inputs changed since it was produced.

use std::path::Path;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_geo-qual")
}

fn sh(dir: &Path, cmd: &str) {
    assert!(Command::new("/bin/sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success(), "{cmd}");
}

fn setup() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    std::fs::create_dir_all(d.join("qualification/cases")).unwrap();
    std::fs::create_dir_all(d.join("src")).unwrap();
    std::fs::write(d.join("src/input.txt"), "v1").unwrap();
    std::fs::write(
        d.join("qualification/cases/c.toml"),
        r#"[[case]]
id = "T-case"
gate = "R0"
title = "t"
class = "contract_vectors"
run = "echo 'test result: ok. 2 passed; 0 failed; 0 ignored'"
parser = "cargo-test"
inputs = ["src"]
"#,
    )
    .unwrap();
    std::fs::write(
        d.join("qualification/status.toml"),
        "[gates.R0]\nstatus = \"locally_verified\"\ntitle = \"t\"\nrequired_cases = [\"T-case\"]\n",
    )
    .unwrap();
    sh(d, "git init -q && git add -A && git -c user.email=t@t -c user.name=t commit -qm init");
    t
}

fn check(d: &Path) -> (bool, String) {
    let o = Command::new(bin()).args(["--root", d.to_str().unwrap(), "check"]).output().unwrap();
    (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned())
}

fn run_dir(d: &Path) -> std::path::PathBuf {
    let base = d.join("qualification/evidence/T-case");
    std::fs::read_dir(base).unwrap().next().unwrap().unwrap().path()
}

#[test]
fn no_evidence_is_unsupported() {
    let t = setup();
    let (ok, out) = check(t.path());
    assert!(!ok, "{out}");
    assert!(out.contains("no evidence"), "{out}");
}

#[test]
fn real_run_supports_claim() {
    let t = setup();
    assert!(Command::new(bin()).args(["--root", t.path().to_str().unwrap(), "run"]).status().unwrap().success());
    let (ok, out) = check(t.path());
    assert!(ok, "{out}");
}

#[test]
fn hand_written_manifest_is_rejected() {
    let t = setup();
    let dir = t.path().join("qualification/evidence/T-case/29990101T000000.000Z");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("manifest.json"), r#"{"producer":"human","derived":{"outcome":"pass"}}"#).unwrap();
    let (ok, _) = check(t.path());
    assert!(!ok);
}

#[test]
fn tampered_log_is_rejected() {
    let t = setup();
    Command::new(bin()).args(["--root", t.path().to_str().unwrap(), "run"]).status().unwrap();
    std::fs::write(run_dir(t.path()).join("stdout.txt"), "test result: ok. 9 passed; 0 failed").unwrap();
    let (ok, out) = check(t.path());
    assert!(!ok);
    assert!(out.contains("hash mismatch"), "{out}");
}

#[test]
fn failing_raw_log_behind_pass_manifest_is_rejected() {
    let t = setup();
    Command::new(bin()).args(["--root", t.path().to_str().unwrap(), "run"]).status().unwrap();
    let dir = run_dir(t.path());
    // Replace the raw log with a failing one and fix up the hash, keeping the
    // manifest's recorded "pass": re-derivation must catch the lie.
    let bad = "test result: FAILED. 1 passed; 1 failed; 0 ignored";
    std::fs::write(dir.join("stdout.txt"), bad).unwrap();
    let mut m: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    for f in m["files"].as_array_mut().unwrap() {
        if f["path"] == "stdout.txt" {
            use sha2::Digest;
            f["sha256"] = hex::encode(sha2::Sha256::digest(bad.as_bytes())).into();
            f["bytes"] = bad.len().into();
        }
    }
    std::fs::write(dir.join("manifest.json"), serde_json::to_vec(&m).unwrap()).unwrap();
    let (ok, out) = check(t.path());
    assert!(!ok);
    assert!(out.contains("does not re-derive"), "{out}");
}

#[test]
fn changed_inputs_make_evidence_stale() {
    let t = setup();
    Command::new(bin()).args(["--root", t.path().to_str().unwrap(), "run"]).status().unwrap();
    std::fs::write(t.path().join("src/input.txt"), "v2").unwrap();
    let (ok, out) = check(t.path());
    assert!(!ok);
    assert!(out.contains("stale"), "{out}");
}

#[test]
fn prune_keeps_only_the_latest_run_and_check_still_passes() {
    let t = setup();
    for _ in 0..3 {
        Command::new(bin()).args(["--root", t.path().to_str().unwrap(), "run"]).status().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let o = Command::new(bin()).args(["--root", t.path().to_str().unwrap(), "prune"]).output().unwrap();
    assert!(String::from_utf8_lossy(&o.stdout).contains("deleted 2"), "{}", String::from_utf8_lossy(&o.stdout));
    assert_eq!(std::fs::read_dir(t.path().join("qualification/evidence/T-case")).unwrap().count(), 1);
    let (ok, out) = check(t.path());
    assert!(ok, "{out}");
}
