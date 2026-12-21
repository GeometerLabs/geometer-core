//! `geo prove` end to end with the real binaries, and the standalone
//! `geo-verify` (needs `cargo build -p geo-verify` first; the case builds it):
//! status, export, anchor, verify, keys and payload removal, on a home whose
//! evidence was written through the ledger. Tampering is caught with the
//! anchor and with no Geometer running at all.

use geo_contracts::EvidenceKind;
use geo_evidence::{Ledger, NewEntry};
use serde_json::Value as J;
use std::path::{Path, PathBuf};
use std::process::Command;

fn geo() -> &'static str {
    env!("CARGO_BIN_EXE_geo")
}

fn verifier() -> PathBuf {
    if let Ok(p) = std::env::var("GEO_VERIFY_BIN") {
        return PathBuf::from(p);
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    target.join(if cfg!(debug_assertions) { "debug" } else { "release" }).join("geo-verify")
}

fn run(home: &Path, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(geo()).arg("--home").arg(home).args(args).output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).to_string(),
        String::from_utf8_lossy(&o.stderr).to_string(),
    )
}

fn standalone(args: &[&str]) -> (i32, String) {
    let o = Command::new(verifier()).args(args).output().expect("build geo-verify first (cargo build -p geo-verify)");
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).to_string())
}

fn seeded() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().to_path_buf();
    let l = Ledger::open(&home.join("evidence")).unwrap();
    for i in 1..=6 {
        let mut e = NewEntry::new(EvidenceKind::ObservedFact, &format!("act-{i}"), "Note", format!("{{\"n\":{i}}}"));
        if i == 2 {
            e = e.payload(b"{\"order\":\"o-1\"}".to_vec());
        }
        l.append("acme", e).unwrap();
    }
    (d, home)
}

#[test]
fn status_export_verify_and_tampering_through_the_cli_and_the_standalone_verifier() {
    let d0 = tempfile::tempdir().unwrap();
    let (code, out, _) = run(d0.path(), &["prove", "status"]);
    assert_eq!(code, 0);
    assert!(out.contains("Nothing is recorded yet"), "{out}");

    let (_d, home) = seeded();
    let (_, out, _) = run(&home, &["prove", "status"]);
    assert!(out.contains("no copy has been saved") && out.contains("You have not saved a copy elsewhere yet"), "{out}");
    assert!(out.contains("does not show that what was recorded is true"), "{out}");
    let dest = home.join("out");
    let (code, out, err) = run(&home, &["prove", "export", "--out", dest.to_str().unwrap()]);
    assert_eq!(code, 0, "{out} {err}");
    let (pack, anchor) = (dest.join("evidence-acme.json"), dest.join("evidence-acme.anchor.json"));
    for f in ["evidence-acme.csv", "evidence-acme.trace.json", "README.txt"] {
        assert!(dest.join(f).exists(), "{f}");
    }
    // The CLI verifier and the standalone binary agree.
    let (code, out, _) = run(&home, &["prove", "verify", pack.to_str().unwrap(), "--anchor", anchor.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("VERIFIED"), "{out}");
    let (code, out) = standalone(&[pack.to_str().unwrap(), "--anchor", anchor.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    // No anchor: unverifiable (exit 3), never "valid".
    let (code, out) = standalone(&[pack.to_str().unwrap()]);
    assert_eq!(code, 3, "{out}");
    assert!(out.contains("UNVERIFIABLE"), "{out}");
    // Tamper with the pack file: an edited entry, a deleted entry, a truncated tail.
    let original = std::fs::read_to_string(&pack).unwrap();
    let mut j: J = serde_json::from_str(&original).unwrap();
    j["entries"][2]["body"] = J::String("{\"n\":999}".into());
    std::fs::write(&pack, serde_json::to_vec(&j).unwrap()).unwrap();
    let (code, out) = standalone(&[pack.to_str().unwrap(), "--anchor", anchor.to_str().unwrap(), "--json"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("\"edited\""), "{out}");
    let mut j: J = serde_json::from_str(&original).unwrap();
    j["entries"].as_array_mut().unwrap().remove(3);
    std::fs::write(&pack, serde_json::to_vec(&j).unwrap()).unwrap();
    assert_eq!(standalone(&[pack.to_str().unwrap(), "--anchor", anchor.to_str().unwrap()]).0, 1);
    let mut j: J = serde_json::from_str(&original).unwrap();
    j["entries"].as_array_mut().unwrap().truncate(4);
    j["to_seq"] = J::String("4".into());
    j["checkpoints"] = J::Array(vec![]);
    std::fs::write(&pack, serde_json::to_vec(&j).unwrap()).unwrap();
    let (code, out) = standalone(&[pack.to_str().unwrap(), "--anchor", anchor.to_str().unwrap()]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("tail was cut"), "{out}");
    // Not a pack at all.
    std::fs::write(&pack, "{}").unwrap();
    assert_eq!(standalone(&[pack.to_str().unwrap()]).0, 64);
    // After the export the status compares with the saved copy.
    let (_, out, _) = run(&home, &["prove", "status"]);
    assert!(out.contains("matches the copy you saved"), "{out}");
}

#[test]
fn keys_rotate_revoke_and_payloads_are_removed_with_a_tombstone() {
    let (_d, home) = seeded();
    let (code, out, _) = run(&home, &["prove", "keys", "list"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        serde_json::from_str::<J>(&out).unwrap()["keys"].as_array().unwrap().len(),
        0,
        "no key exists before the first checkpoint: {out}"
    );
    let anchor1 = home.join("a1.json");
    assert_eq!(run(&home, &["prove", "anchor", "--out", anchor1.to_str().unwrap()]).0, 0);
    let a: J = serde_json::from_slice(&std::fs::read(&anchor1).unwrap()).unwrap();
    let old = a["checkpoint"]["key"].as_str().unwrap().to_string();
    let (code, out, err) = run(&home, &["prove", "keys", "rotate"]);
    assert_eq!(code, 0, "{out} {err}");
    let (code, _, err) = run(&home, &["prove", "keys", "revoke", &old]);
    assert_eq!(code, 0, "{err}");
    let (_, out, _) = run(&home, &["prove", "keys", "list"]);
    let v: J = serde_json::from_str(&out).unwrap();
    let keys = v["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 2);
    assert!(keys.iter().any(|k| k["id"] == old.as_str() && k["revoked"].is_object()));
    // Remove the payload of entry 2; the record keeps it, the standalone check still verifies.
    let (code, out, err) = run(&home, &["prove", "forget", "2", "--reason", "customer request"]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(out.contains("anything that needed it can no longer be replayed"), "{out}");
    let dest = home.join("out2");
    assert_eq!(run(&home, &["prove", "export", "--out", dest.to_str().unwrap()]).0, 0);
    let (code, out) = standalone(&[
        dest.join("evidence-acme.json").to_str().unwrap(),
        "--anchor",
        dest.join("evidence-acme.anchor.json").to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("payloads no longer available for entries [2]"), "{out}");
    // The anchor saved before the rotation and revocation still verifies the newer pack.
    let (code, out) =
        standalone(&[dest.join("evidence-acme.json").to_str().unwrap(), "--anchor", anchor1.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
}
