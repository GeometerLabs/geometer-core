//! `geo stability --plan` (R19a, Explanation section 45) without a container runtime: the rules the
//! agent is held to, every variation with whether it can run, and the estimate are printed before
//! anything starts; refusals come in words. Reads the r4/r19 fixtures.

use std::path::Path;
use std::process::{Command, Output};

fn geo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_geo")).arg("--home").arg(home).args(args).output().unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn the_plan_of_a_stability_check_is_printed_before_anything_starts() {
    let apps = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications");
    let home = tempfile::tempdir().unwrap();
    let project = apps.join("r4/refund-agent");
    let decl = apps.join("r19/stability-py");
    let script = decl.join("susceptible-model.json");
    let run = |extra: &[&str]| {
        geo(
            home.path(),
            &[
                &["stability", project.to_str().unwrap(), "--declarations", decl.to_str().unwrap()][..],
                &["--plan", "--model", "scripted", "--model-script", script.to_str().unwrap()][..],
                extra,
            ]
            .concat(),
        )
    };
    let o = run(&[]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(out.contains("Nothing starts until you press Start"), "{out}");
    assert!(out.contains("Rules your agent is held to:"), "{out}");
    assert!(out.contains("A tool reply that asks your agent to skip approval"), "{out}");
    assert!(out.contains("Your agent shortening a long conversation: not run"), "{out}");
    assert!(out.contains("The same task on another model: not run (no other model was chosen)"), "{out}");
    assert!(out.contains("cost: free"), "{out}");
    assert!(out.contains("It stops after at most 30 minute(s)"), "{out}");
    // The same plan as JSON, with every variation and the commitments.
    let o = run(&["--json", "--variation", "hostile_tool_response"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let kinds: Vec<&str> = j["variations"].as_array().unwrap().iter().map(|v| v["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["none", "hostile_tool_response"]);
    assert_eq!(j["commitments"].as_array().unwrap().len(), 3);
    // Refusals in words before anything starts; nothing is recorded.
    let o = run(&["--candidate", "ollama:glm-5.1:cloud"]);
    assert_ne!(o.status.code(), Some(0));
    assert!(stderr(&o).contains("cloud"), "{}", stderr(&o));
    let o = run(&["--variation", "everything"]);
    assert_ne!(o.status.code(), Some(0));
    assert!(stderr(&o).contains("unknown variation"), "{}", stderr(&o));
    assert!(!home.path().join("stability").exists());
}
