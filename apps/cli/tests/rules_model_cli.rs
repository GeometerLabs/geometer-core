//! `geo rules propose --model` (R8b) with the scripted stand-in, statically:
//! the model section records the call; a plain `geo rules propose` and
//! `geo rules review` replay the stored answer without a model; cloud models
//! are refused and the command still lists the deterministic candidates.

use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};
use std::process::Command;

fn geo(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_geo"));
    c.arg("--home").arg(home);
    c
}

fn project(d: &Path) -> PathBuf {
    let w = |rel: &str, text: &str| {
        let p = d.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    w(
        "app/compose.yaml",
        "services:\n  db:\n    image: postgres:16-alpine\n    volumes:\n      - ./db:/docker-entrypoint-initdb.d\n",
    );
    w("app/db/01.sql", "CREATE TABLE redemptions (id SERIAL PRIMARY KEY, code TEXT NOT NULL);\n");
    w(
        "app/test/redeem.test.ts",
        "it('redeems once', async () => {\n  await expect(redeem('A')).rejects.toThrow('already redeemed');\n});\n",
    );
    let answer = json!({"proposals": [{"family": "unique_key", "table": "db.redemptions", "columns": ["code"],
        "citations": [{"path": "test/redeem.test.ts", "start_line": 2, "end_line": 2}]}]});
    w("script.json", &json!({"responses": [{"text": answer.to_string()}]}).to_string());
    d.join("app")
}

fn run(home: &Path, args: &[&str], root: &Path) -> J {
    let out = geo(home).args(args).arg(root).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn a_scripted_model_call_is_recorded_replayed_and_reviewable() {
    let (d, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = project(d.path());
    let script = d.path().join("script.json");
    let r = run(
        home.path(),
        &[
            "rules",
            "propose",
            "--json",
            "--model",
            "scripted",
            "--model-script",
            script.to_str().unwrap(),
            "--seed",
            "3",
        ],
        &root,
    );
    assert_eq!(r["model"]["outcome"], "completed");
    assert_eq!(r["model"]["seed"], 3);
    assert_eq!(r["model"]["model_only_candidates"], json!(["candidate.db.redemptions.unique.code"]));
    let replay = run(home.path(), &["rules", "propose", "--json"], &root);
    assert_eq!(replay["model"]["replayed"], true);
    assert_eq!(replay["counts"]["model_only_candidates"], 1);
    let out = geo(home.path())
        .args(["rules", "review", "candidate.db.redemptions.unique.code", "--accept", "--reviewer", "dev-1", "--json"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let review: J = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(review["to"], "intent_reviewed");
}

#[test]
fn a_cloud_model_is_refused_and_deterministic_candidates_remain() {
    let (d, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = project(d.path());
    let r = run(home.path(), &["rules", "propose", "--json", "--model", "ollama:gemma4:31b-cloud"], &root);
    assert_eq!(r["model"]["outcome"], "refused");
    assert!(r["model"]["reason"].as_str().unwrap().contains("cloud"));
    assert_eq!(r["counts"]["model_only_candidates"], 0);
    assert!(r["counts"]["candidates"].as_u64().unwrap() >= 1);
}

const HOST: &str = "models.example.test";
const KEY: &str = "sk-fake-cli-test-1a2b3c4d5e-TOPSECRET";

/// A hosted provider (TLS, the test CA, a name that does not resolve) that answers with
/// the fixture's proposal and counts what it receives.
fn hosted_provider(dir: &Path) -> (geo_models::standin::Standin, PathBuf) {
    let (cfg, ca) = geo_models::standin::tls_for(HOST, dir);
    let answer = json!({"proposals": [{"family": "unique_key", "table": "db.redemptions", "columns": ["code"],
        "citations": [{"path": "test/redeem.test.ts", "start_line": 2, "end_line": 2}]}]});
    let s = geo_models::standin::serve(
        Some(cfg),
        Box::new(move |_| {
            (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": {"content": answer.to_string()}}],
                "usage": {"prompt_tokens": 400, "completion_tokens": 30}}),
            )
        }),
    );
    (s, ca)
}

fn spec() -> String {
    format!("openai:gpt-x@https://{HOST}/v1")
}

#[test]
fn a_hosted_model_is_refused_without_consent_and_allowed_with_the_flag_or_the_environment() {
    let (d, home, tls) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = project(d.path());
    let (server, ca) = hosted_provider(tls.path());
    let (spec, connect) = (spec(), server.addr());
    let common = [
        "rules",
        "propose",
        "--json",
        "--model",
        &spec,
        "--model-ca",
        ca.to_str().unwrap(),
        "--model-connect-to",
        &connect,
        "--model-api-key-env",
        "GEO_CLI_TEST_KEY",
        "--max-total-tokens",
        "20000",
    ];
    let go = |extra: &[&str], env: &[(&str, &str)]| -> J {
        let mut c = geo(home.path());
        c.args(common).args(extra).arg(&root).env_remove("GEO_MODEL_CONSENT").env("GEO_CLI_TEST_KEY", KEY);
        for (k, v) in env {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(!String::from_utf8_lossy(&out.stdout).contains("TOPSECRET"));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("TOPSECRET"));
        serde_json::from_slice(&out.stdout).unwrap()
    };
    // No consent: refused in plain words, nothing sent, deterministic candidates remain.
    let r = go(&[], &[]);
    assert_eq!(r["model"]["outcome"], "refused");
    let why = r["model"]["reason"].as_str().unwrap();
    assert!(why.contains("outside this machine") && why.contains("--allow-hosted-model"), "{why}");
    assert_eq!(server.count(), 0);
    assert!(r["counts"]["candidates"].as_u64().unwrap() >= 1);
    // The flag allows this run (scope: proposals).
    let r = go(&["--allow-hosted-model"], &[]);
    assert_eq!(r["model"]["outcome"], "completed", "{r}");
    assert_eq!(r["model"]["model_only_candidates"], json!(["candidate.db.redemptions.unique.code"]));
    assert_eq!(server.count(), 1);
    // So does GEO_MODEL_CONSENT for the proposals scope, but `check` alone does not.
    assert_eq!(go(&[], &[("GEO_MODEL_CONSENT", "check")])["model"]["outcome"], "refused");
    assert_eq!(go(&[], &[("GEO_MODEL_CONSENT", "proposals,check")])["model"]["outcome"], "completed");
    // No key: unavailable in words, never a guess.
    let out = geo(home.path())
        .args(common)
        .arg("--allow-hosted-model")
        .arg(&root)
        .env_remove("GEO_CLI_TEST_KEY")
        .env_remove("GEO_MODEL_API_KEY")
        .output()
        .unwrap();
    let r: J = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["model"]["outcome"], "unavailable");
    assert!(r["model"]["reason"].as_str().unwrap().contains("no API key"));
    // The key reached no file in the home.
    let mut stack = vec![home.path().to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(b) = std::fs::read(&p) {
                assert!(!String::from_utf8_lossy(&b).contains("TOPSECRET"), "{}", p.display());
            }
        }
    }
}

#[test]
fn geometer_models_say_they_are_not_available_yet() {
    let (d, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = project(d.path());
    let out = geo(home.path())
        .args(["rules", "propose", "--json", "--model", "geometer:big"])
        .arg(&root)
        .env_remove("GEO_MODEL_GATEWAY_URL")
        .output()
        .unwrap();
    let r: J = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["model"]["outcome"], "unavailable");
    assert_eq!(r["model"]["reason"], "Geometer models are not available yet");
}
