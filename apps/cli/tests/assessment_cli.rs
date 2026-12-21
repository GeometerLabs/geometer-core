//! `geo assessment` and the standalone `geo-verify assessment` (ADR-0046):
//! the CLI and the host library (which the workspace, Desktop and `geo ci`
//! call) give the same report id and the same results; an exported folder is
//! checked by the standalone verifier with a key file the reader chose; a
//! changed file fails it; a key that only came with the folder is not
//! trusted. Needs `cargo build -p geo-verify` first (the case builds it). The
//! finished check is synthetic (no container ran). Implementer-written.

#[path = "../../../crates/geo-host/tests/support/assessment_fixture.rs"]
mod fixture;

use fixture::*;
use geo_host::app::jobs;
use geo_host::assessment as asmt;
use serde_json::Value as J;
use std::path::{Path, PathBuf};
use std::process::Command;

fn verifier() -> PathBuf {
    if let Ok(p) = std::env::var("GEO_VERIFY_BIN") {
        return PathBuf::from(p);
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    target.join(if cfg!(debug_assertions) { "debug" } else { "release" }).join("geo-verify")
}

fn geo(home: &Path, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_geo")).arg("--home").arg(home).args(args).output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into(),
        String::from_utf8_lossy(&o.stderr).into(),
    )
}

fn json(s: &str) -> J {
    serde_json::from_str(s).unwrap_or_else(|e| panic!("{e}: {s}"))
}

/// What must agree across surfaces: the id and the substantive results, not the time of reading.
fn substance(v: &J) -> J {
    serde_json::json!({
        "id": v["id"], "outcome": v["outcome"], "headline": v["headline"], "version": v["version"],
        "rules": v["rules"], "limits": v["limits"], "signed": v["signed"],
        "integrity": v["axes"]["integrity"], "applicability": v["axes"]["applicability"],
    })
}

#[test]
fn the_cli_and_the_host_agree_and_the_standalone_verifier_checks_an_export() {
    let w = world();
    let chk = finished_check(&w, "cli1", "refund rr-1 committed twice", jobs::CheckState::Completed);
    let home = w.home_path.clone();
    let (code, out, err) = geo(&home, &["assessment", "create", &chk, "--json"]);
    assert_eq!(code, 0, "{err}");
    let created = json(&out);
    let id = created["id"].as_str().unwrap().to_string();
    // The library call the workspace and `geo ci` make returns the same report.
    let lib = asmt::create(&w.home, &chk).unwrap();
    assert_eq!(lib["id"], id.as_str());
    assert_eq!(substance(&lib), substance(&created));
    // Creating from the project folder picks the same finished check.
    let (code, out, _) = geo(&home, &["assessment", "create", "--path", &w.project.root, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(json(&out)["id"], id.as_str());
    let (_, out, _) = geo(&home, &["assessment", "list", &w.project.root, "--json"]);
    let listed = json(&out);
    assert_eq!(listed["reports"].as_array().unwrap().len(), 1);
    assert_eq!(substance(&listed["reports"][0]), substance(&created));
    let (_, out, _) = geo(&home, &["assessment", "show", &id]);
    assert!(out.contains("Is it unchanged since it was signed?") && out.contains("Does it still apply"), "{out}");
    assert!(out.contains("refund-at-most-once: Broken"), "{out}");
    // The stored page, byte for byte.
    let (_, html, _) = geo(&home, &["assessment", "show", &id, "--html"]);
    assert_eq!(html.as_bytes(), asmt::page(&w.home, &id, "html").unwrap());
    // Export, and this computer's key file for the reader.
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().join("report");
    let (code, _, err) = geo(&home, &["assessment", "export", &id, "--out", d.to_str().unwrap(), "--include-private"]);
    assert_eq!(code, 0, "{err}");
    let key = dir.path().join("issuer.json");
    let (code, _, _) = geo(&home, &["assessment", "key", "--out", key.to_str().unwrap()]);
    assert_eq!(code, 0);
    // The standalone verifier, no Geometer home: unchanged and signed by the key the reader chose.
    let sv = |args: &[&str]| {
        let o = Command::new(verifier())
            .arg("assessment")
            .args(args)
            .output()
            .expect("build geo-verify first (cargo build -p geo-verify)");
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).to_string())
    };
    let log = dir.path().join("issuer.log.jsonl");
    let (code, out) =
        sv(&[d.to_str().unwrap(), "--trust-key", key.to_str().unwrap(), "--key-log", log.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "{out}");
    let v = json(&out);
    assert_eq!(v["assessment"], id.as_str());
    assert_eq!(v["standing"]["integrity"], "verified_against_trusted_inputs");
    assert_eq!(v["standing"]["outcome"], "violation_found");
    // Without a key it is unverifiable, even though the folder carries one.
    let (code, out) = sv(&[d.to_str().unwrap()]);
    assert_eq!(code, 3, "{out}");
    // The same check through `geo assessment verify` with the chosen key.
    let (code, out, _) =
        geo(&home, &["assessment", "verify", d.to_str().unwrap(), "--trust-key", key.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Is it unchanged since it was signed? Yes"), "{out}");
    // A changed report fails both.
    let b = d.join("bundle.json");
    let text = std::fs::read_to_string(&b).unwrap().replacen("Broken in", "Fixed in", 1);
    std::fs::write(&b, text).unwrap();
    let (code, out) = sv(&[d.to_str().unwrap(), "--trust-key", key.to_str().unwrap()]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("FAILED"), "{out}");
    let (code, _, _) = geo(&home, &["assessment", "verify", d.to_str().unwrap(), "--trust-key", key.to_str().unwrap()]);
    assert_eq!(code, 1);
    // Status, withdrawal and the verifier's view of it.
    let st = dir.path().join("status.json");
    let (code, _, _) = geo(&home, &["assessment", "withdraw", &id, "--reason", "no longer stands behind it"]);
    assert_eq!(code, 0);
    let (code, _, _) = geo(&home, &["assessment", "status", &id, "--out", st.to_str().unwrap()]);
    assert_eq!(code, 0);
    let fresh = dir.path().join("fresh");
    geo(&home, &["assessment", "export", &id, "--out", fresh.to_str().unwrap()]);
    let (code, out) = sv(&[
        fresh.to_str().unwrap(),
        "--trust-key",
        key.to_str().unwrap(),
        "--status",
        st.to_str().unwrap(),
        "--json",
        "--require-current",
    ]);
    assert_eq!(code, 2, "verified but no longer applying: {out}");
    assert_eq!(json(&out)["standing"]["applicability"], "withdrawn");
}

/// `geo assessment create --profile hybrid` (C4, ADR-0038): the report is signed with ed25519 and ML-DSA-65; the
/// standalone verifier, trusting the issuer's key file and key log (which vouches for the ML-DSA-65 key), accepts it
/// under `--require-profile hybrid`, and refuses a classical report under the same requirement (exit 3).
#[test]
fn a_hybrid_report_from_the_cli_and_a_verifier_that_requires_hybrid() {
    let sv = |args: &[&str]| {
        let o = Command::new(verifier())
            .arg("assessment")
            .args(args)
            .output()
            .expect("build geo-verify first (cargo build -p geo-verify)");
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).to_string())
    };
    for (profile, expect) in [("hybrid", 0), ("classical", 3)] {
        let w = world();
        let chk =
            finished_check(&w, &format!("cli-{profile}"), "refund rr-1 committed twice", jobs::CheckState::Completed);
        let home = w.home_path.clone();
        let (code, out, err) = geo(&home, &["assessment", "create", &chk, "--profile", profile]);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out.contains("Signed twice"), profile == "hybrid", "{out}");
        let (_, out, _) = geo(&home, &["assessment", "list", &w.project.root, "--json"]);
        let id = json(&out)["reports"][0]["id"].as_str().unwrap().to_string();
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("report");
        let (code, _, err) = geo(&home, &["assessment", "export", &id, "--out", d.to_str().unwrap()]);
        assert_eq!(code, 0, "{err}");
        let key = dir.path().join("issuer.json");
        let (code, _, _) = geo(&home, &["assessment", "key", "--out", key.to_str().unwrap()]);
        assert_eq!(code, 0);
        let log = dir.path().join("issuer.log.jsonl");
        let (k, l) = (key.to_str().unwrap(), log.to_str().unwrap());
        let (code, out) = sv(&[d.to_str().unwrap(), "--trust-key", k, "--key-log", l]);
        assert_eq!(code, 0, "as recorded, {profile}: {out}");
        let (code, out) = sv(&[d.to_str().unwrap(), "--trust-key", k, "--key-log", l, "--require-profile", "hybrid"]);
        assert_eq!(code, expect, "requiring hybrid, {profile}: {out}");
    }
    let empty = tempfile::tempdir().unwrap();
    let (code, _, err) = geo(empty.path(), &["assessment", "create", "x", "--profile", "pq"]);
    assert_eq!(code, 2, "clap refuses an unknown profile: {err}");
}

/// Live (Docker): `geo ci --assessment` on the real refund-agent sample. The check really runs (agent containers,
/// tool doubles, the recorded stand-in model) and finds the lost-reply double refund; CI writes the report and
/// prints its id; in later processes (a restart) `geo assessment list` and `show` give the same id and results and
/// the same page bytes; the standalone verifier checks the folder with the key file the reader chose; the page runs
/// nothing. Run with `-- --ignored` while holding the live lock.
#[test]
#[ignore]
fn live_geo_ci_writes_a_report_the_cli_and_the_verifier_agree_on() {
    let sample = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications/r4/refund-agent");
    let home = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let report = out.path().join("report");
    let ci = Command::new(env!("CARGO_BIN_EXE_geo"))
        .arg("--home")
        .arg(home.path())
        .args(["ci", sample.to_str().unwrap(), "--json", "--budget", "420", "--assessment", report.to_str().unwrap()])
        .output()
        .unwrap();
    let j = json(&String::from_utf8_lossy(&ci.stdout));
    eprintln!("{}", String::from_utf8_lossy(&ci.stderr).lines().rev().take(15).collect::<Vec<_>>().join("\n"));
    assert_eq!(j["outcome"], "confirmed_failure", "{j}");
    assert_eq!(ci.status.code(), Some(1));
    let a = &j["assessment"];
    assert!(a["error"].is_null(), "{a}");
    let id = a["id"].as_str().unwrap().to_string();
    assert!(report.join("report.html").exists() && report.join("bundle.json").exists());
    // Later processes: the same report, the same results, the same page.
    let (_, listed, _) = geo(home.path(), &["assessment", "list", sample.to_str().unwrap(), "--json"]);
    let listed = json(&listed);
    assert_eq!(listed["reports"][0]["id"], id.as_str());
    assert_eq!(listed["reports"][0]["outcome"], a["outcome"]);
    let (_, shown, _) = geo(home.path(), &["assessment", "show", &id, "--json"]);
    let shown = json(&shown);
    assert_eq!(substance(&shown), substance(&listed["reports"][0]));
    assert!(
        shown["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["rule"] == "refund-at-most-once" && r["outcome"] == "violation_found"),
        "{shown}"
    );
    let (_, html, _) = geo(home.path(), &["assessment", "show", &id, "--html"]);
    assert_eq!(
        html.as_bytes(),
        std::fs::read(report.join("report.html")).unwrap(),
        "the exported page is the stored page"
    );
    assert!(!html.contains("<script") && html.contains("default-src 'none'"));
    // Creating again (as the workspace's Create report would) returns the same report.
    let (_, again, _) = geo(home.path(), &["assessment", "create", shown["check"].as_str().unwrap(), "--json"]);
    assert_eq!(json(&again)["id"], id.as_str());
    // The standalone verifier, with the key file the reader chose.
    let key = out.path().join("issuer.json");
    geo(home.path(), &["assessment", "key", "--out", key.to_str().unwrap()]);
    let o = Command::new(verifier())
        .args(["assessment", report.to_str().unwrap(), "--trust-key", key.to_str().unwrap(), "--json"])
        .output()
        .expect("build geo-verify first");
    let v = json(&String::from_utf8_lossy(&o.stdout));
    assert_eq!(o.status.code(), Some(0), "{v}");
    assert_eq!(v["assessment"], id.as_str());
    assert_eq!(v["standing"]["integrity"], "verified_against_trusted_inputs");
    // Clean up what this home created (containers, networks, images it built).
    let _ = geo(home.path(), &["gc"]);
}
