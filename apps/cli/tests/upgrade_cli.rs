//! `geo model-upgrade` (Q56, R18) without a container runtime: cloud names, remote endpoints and
//! hosted models without the customer's consent are refused before anything is provisioned; with
//! consent a hosted candidate gets past that gate. The "from" model may name any backend.
//! The live flow is `crates/geo-host/tests/live_upgrade.rs`.

use std::path::Path;
use std::process::{Command, Output};

fn geo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_geo")).arg("--home").arg(home).args(args).output().unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn cloud_remote_and_unconsented_hosted_candidates_are_refused_before_anything_starts() {
    let (home, project) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let p = project.path().to_str().unwrap();
    for (to, needle) in [
        ("ollama:glm-5.1:cloud", "cloud"),
        ("ollama:gemma4:31b-cloud", "cloud"),
        // A cloud name is refused through every backend, consent or not.
        ("openai:glm-5.1:cloud@http://127.0.0.1:11434/v1", "cloud"),
        ("openai:x-cloud@https://api.example.com/v1", "cloud"),
        ("gpt-4o", "unknown model backend"),
        // A hosted model needs the customer's consent for model-change checks.
        ("openai:gpt-x@https://api.example.com/v1", "outside this machine"),
        ("geometer:big", "not available yet"),
    ] {
        // --allow-remote-endpoint never allows a cloud model.
        let o = geo(home.path(), &["model-upgrade", p, "--to", to, "--allow-remote-endpoint"]);
        let o = if needle == "cloud" {
            // The flag that allows hosted models never allows a cloud name.
            geo(home.path(), &["model-upgrade", p, "--to", to, "--allow-hosted-model"])
        } else {
            o
        };
        assert_eq!(o.status.code(), Some(3), "{to}: {}", stderr(&o));
        assert!(stderr(&o).contains(needle), "{to}: {}", stderr(&o));
    }
    let o =
        geo(home.path(), &["model-upgrade", p, "--to", "ollama:qwen3:8b", "--model-endpoint", "http://10.0.0.5:11434"]);
    assert_eq!(o.status.code(), Some(3));
    assert!(stderr(&o).contains("explicit user decision"), "{}", stderr(&o));
    // Any backend may be the "from" model: it is checked like a candidate (a hosted one
    // needs consent and a key) before any container starts.
    let o = geo(home.path(), &["model-upgrade", p, "--to", "ollama:qwen3:8b", "--from", "gpt-4o"]);
    assert_eq!(o.status.code(), Some(3));
    assert!(stderr(&o).contains("--from gpt-4o") && stderr(&o).contains("unknown model backend"), "{}", stderr(&o));
    let o = geo(
        home.path(),
        &["model-upgrade", p, "--to", "ollama:qwen3:8b", "--from", "openai:gpt-x@https://api.example.com/v1"],
    );
    assert!(stderr(&o).contains("outside this machine"), "{}", stderr(&o));
    let o = geo(
        home.path(),
        &[
            "model-upgrade",
            p,
            "--to",
            "ollama:qwen3:8b",
            "--from",
            "openai:gpt-x@https://api.example.com/v1",
            "--allow-hosted-model",
            "--model-api-key-env",
            "GEO_UP_KEY",
        ],
    );
    assert!(stderr(&o).contains("no API key"), "{}", stderr(&o));
    // Nothing was recorded: no upgrade and no model call.
    assert!(!home.path().join("model-upgrades").exists());
}

#[test]
fn a_project_without_scenarios_says_so_before_starting_containers() {
    let (home, project) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let script = project.path().join("s.json");
    std::fs::write(&script, r#"{"responses": []}"#).unwrap();
    let o = geo(
        home.path(),
        &[
            "model-upgrade",
            project.path().to_str().unwrap(),
            "--to",
            "scripted",
            "--model-script",
            script.to_str().unwrap(),
        ],
    );
    assert_eq!(o.status.code(), Some(3), "{}", stderr(&o));
    assert!(stderr(&o).contains("declares no scenario"), "{}", stderr(&o));
}

#[test]
fn a_consented_hosted_candidate_passes_the_gate_and_an_unpriced_one_needs_a_token_budget() {
    let (home, project, tls) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let p = project.path().to_str().unwrap();
    let (_cfg, ca) = geo_models::standin::tls_for("models.example.test", tls.path());
    let run = |extra: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_geo"));
        c.arg("--home")
            .arg(home.path())
            .args(["model-upgrade", p, "--to", "openai:gpt-x@https://models.example.test/v1"])
            .args(["--model-ca", ca.to_str().unwrap(), "--model-api-key-env", "GEO_UP_KEY"])
            .args(extra)
            .env("GEO_UP_KEY", "sk-fake-up-TOPSECRET")
            .env_remove("GEO_MODEL_CONSENT");
        c.output().unwrap()
    };
    // Without consent: refused, in words.
    let o = run(&[]);
    assert!(stderr(&o).contains("outside this machine"), "{}", stderr(&o));
    // With consent but no token budget: the price is unknown, so a token budget is required.
    let o = run(&["--allow-hosted-model"]);
    assert_eq!(o.status.code(), Some(3));
    assert!(
        stderr(&o).contains("billed by your provider") && stderr(&o).contains("--max-total-tokens"),
        "{}",
        stderr(&o)
    );
    // With both, it reaches the project (which declares no scenario): nothing started before.
    let o = run(&["--allow-hosted-model", "--max-total-tokens", "20000"]);
    assert!(stderr(&o).contains("declares no scenario"), "{}", stderr(&o));
    assert!(!stderr(&o).contains("TOPSECRET"));
}
