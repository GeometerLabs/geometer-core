//! `geo ci` reports progress, not only failures (plan section 9): after the run its summary says what Guard
//! does with each action and what the next step is, in the text and in `--json`, and the exit code is the one the run decided.
//! A project with nothing to check needs no container runtime, so the run ends at once with exit 2. The per-action
//! wording is covered by unit tests in `src/status.rs`. Implementer-written.

use serde_json::Value as J;
use std::path::Path;
use std::process::Command;

fn geo(home: &Path, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_geo")).arg("--home").arg(home).args(args).output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into(),
        String::from_utf8_lossy(&o.stderr).into(),
    )
}

fn project() -> tempfile::TempDir {
    let p = tempfile::tempdir().unwrap();
    std::fs::write(p.path().join("README.md"), "# nothing to run here\n").unwrap();
    p
}

#[test]
fn ci_prints_the_autonomy_map_progress_and_keeps_its_exit_code() {
    let (home, proj) = (tempfile::tempdir().unwrap(), project());
    let (code, out, err) = geo(home.path(), &["ci", proj.path().to_str().unwrap()]);
    assert_eq!(code, 2, "nothing to check is missing evidence\n{out}\n{err}");
    assert!(out.contains("outcome nothing_to_check (exit 2)"), "{out}");
    for want in [
        "what Guard does with each action after this run:",
        "nothing for Guard to watch yet",
        "  next: ",
        "  command: geo ",
    ] {
        assert!(out.contains(want), "{want}\n{out}");
    }
    assert!(!out.contains('%') && !out.to_lowercase().contains("safe"), "{out}");
    // The progress comes before the outcome line, which stays last.
    assert!(
        out.find("what Guard does with each action after").unwrap() < out.find("outcome nothing_to_check").unwrap()
    );
}

#[test]
fn ci_json_carries_the_progress_and_the_same_exit_code() {
    let (home, proj) = (tempfile::tempdir().unwrap(), project());
    let report = home.path().join("ci-report.json");
    let (code, out, err) =
        geo(home.path(), &["ci", proj.path().to_str().unwrap(), "--json", "--report", report.to_str().unwrap()]);
    assert_eq!(code, 2, "{err}");
    let j: J = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!((j["outcome"].as_str(), j["exit_code"].as_i64()), (Some("nothing_to_check"), Some(2)));
    let p = &j["autonomy_progress"];
    assert!(p["actions"].is_array() && p["error"].is_null(), "{p}");
    assert!(p["next"]["kind"].is_string() && p["next"]["command"].as_str().unwrap().starts_with("geo "), "{p}");
    // The report file written for CI has it too.
    let saved: J = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert_eq!(saved["autonomy_progress"], *p);
}
