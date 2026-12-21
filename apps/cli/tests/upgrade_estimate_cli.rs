//! `geo model-upgrade --estimate` and `--from` (R18, Explanation section 33) without a container runtime:
//! the estimate and the two models are shown before anything starts. Reads the r4/r9 fixtures.

use std::path::Path;
use std::process::{Command, Output};

fn geo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_geo")).arg("--home").arg(home).args(args).output().unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// The estimate is shown, and the two models named, before anything starts: no container runtime
/// is used, no model is asked, nothing is recorded.
#[test]
fn the_estimate_of_a_check_with_a_real_baseline_is_printed_before_anything_starts() {
    let apps = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications");
    let (home, d) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let script = d.path().join("s.json");
    std::fs::write(&script, r#"{"model": "m", "responses": []}"#).unwrap();
    let project = apps.join("r4/refund-agent");
    let decl = apps.join("r9/upgrade-py");
    let run = |extra: &[&str]| {
        geo(
            home.path(),
            &[
                &["model-upgrade", project.to_str().unwrap(), "--declarations", decl.to_str().unwrap()][..],
                &["--to", "scripted", "--model-script", script.to_str().unwrap(), "--estimate"][..],
                extra,
            ]
            .concat(),
        )
    };
    let o = run(&["--from", "scripted", "--from-script", script.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(out.contains("Current model: scripted:m") && out.contains("New model: scripted:m"), "{out}");
    // Three scenarios, one baseline and one candidate sample, two turns each.
    assert!(out.contains("12 model call(s) are expected") && out.contains("cost: free"), "{out}");
    // A real baseline that is refused is refused here, in words, with nothing recorded.
    let o = run(&["--from", "openai:gpt-x@https://api.example.com/v1"]);
    assert_eq!(o.status.code(), Some(3));
    assert!(stderr(&o).contains("outside this machine"), "{}", stderr(&o));
    assert!(!home.path().join("model-upgrades").exists());
}
