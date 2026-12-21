//! Model proposals through the host (plan R8b) with the scripted stand-in,
//! statically (nothing starts, no real model): a model call is recorded
//! with its digests, usage and outcome and its proposals become candidates;
//! later proposals, reviews and Explore replay the stored answer and never
//! call a model; a changed source makes the stored answer stale; a server
//! that is not running, a refused cloud model and an exceeded budget all
//! fall back to the deterministic candidates.

use geo_contracts::*;
use geo_host::Home;
use geo_host::rules::{self, Decision, ModelBudget, ModelOptions};
use serde_json::json;
use std::path::{Path, PathBuf};

fn project() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let w = |rel: &str, text: &str| {
        let p = d.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    w(
        "compose.yaml",
        "services:\n  db:\n    image: postgres:16-alpine\n    volumes:\n      - ./db:/docker-entrypoint-initdb.d\n",
    );
    w(
        "db/01-schema.sql",
        "CREATE TABLE coupons (code TEXT PRIMARY KEY, used BOOLEAN NOT NULL DEFAULT false);\n\
         CREATE TABLE redemptions (id SERIAL PRIMARY KEY, code TEXT NOT NULL);\n",
    );
    w(
        "test/redeem.test.ts",
        "it('redeems a coupon once', async () => {\n  await redeem('SAVE10');\n  await expect(redeem('SAVE10')).rejects.toThrow('already redeemed');\n});\n",
    );
    let root = d.path().canonicalize().unwrap();
    (d, root)
}

fn spec(root: &Path) -> EnvironmentSpec {
    let graph = geo_discover::discover(root, &Default::default()).unwrap();
    geo_env::plan::plan_with_secrets(root, &graph).unwrap().spec
}

const UNIQUE: &str = "candidate.db.redemptions.unique.code";

fn script() -> String {
    json!({"model": "fixture-script", "responses": [{"contains": "EXCERPTS", "text": json!({"proposals": [
        {"family": "unique_key", "table": "db.redemptions", "columns": ["code"],
         "citations": [{"path": "test/redeem.test.ts", "start_line": 3, "end_line": 3}], "rationale": "redeemed once"},
        {"family": "not_null", "table": "db.redemptions", "column": "coupon", "citations": [{"path": "test/redeem.test.ts", "start_line": 1, "end_line": 1}]}
    ]}).to_string()}]})
    .to_string()
}

fn opts(backend: &str) -> ModelOptions {
    ModelOptions {
        backend: backend.into(),
        script: Some(script()),
        endpoint: None,
        allow_remote_endpoint: false,
        budget: ModelBudget::default(),
        seed: Some(1),
        hosted: Default::default(),
    }
}

fn ids(p: &rules::Proposed) -> Vec<String> {
    p.proposals.candidates.iter().map(|c| c.rule.id.to_string()).collect()
}

#[test]
fn a_model_call_is_recorded_and_its_proposals_are_ordinary_candidates() {
    let (_d, root) = project();
    let spec = spec(&root);
    let rules_file = root.join(".geometer/rules.toml");
    let h = tempfile::tempdir().unwrap();
    let home = Home::open(h.path()).unwrap();
    let det = rules::propose_with(&root, &spec, &rules_file).unwrap();
    assert!(!ids(&det).contains(&UNIQUE.to_string()), "the schema alone does not state it");

    let p = rules::propose_with_model(&home, &root, &spec, &rules_file, &opts("scripted")).unwrap();
    let m = p.model.clone().unwrap();
    assert_eq!(
        (m["outcome"].as_str(), m["backend"].as_str(), m["replayed"].as_bool()),
        (Some("completed"), Some("scripted"), Some(false))
    );
    assert!(m["request_digest"].as_str().unwrap().starts_with("sha256:"));
    assert!(m["response_digest"].as_str().unwrap().starts_with("sha256:"));
    assert_eq!(m["usage"]["estimated"], json!(true));
    assert_eq!(m["usage"]["cost_usd_micros"], json!(0));
    assert_eq!(m["proposals_read"], json!(2));
    // Every deterministic candidate is still there; the model adds one.
    for id in ids(&det) {
        assert!(ids(&p).contains(&id), "{id}");
    }
    let c = p.proposals.candidates.iter().find(|c| c.rule.id.as_str() == UNIQUE).unwrap();
    assert_eq!(c.rule.intent, IntentLevel::CandidateRule);
    assert_eq!(c.sources[0].basis, RuleBasis::ModelProposal);
    assert_eq!(c.sources[0].analyzer, "model:scripted/fixture-script");
    // The invented column is a counted rejection.
    assert!(
        p.proposals
            .rejections
            .iter()
            .any(|r| r.source.basis == RuleBasis::ModelProposal && r.class == RejectionClass::UnknownColumn)
    );
    let report = rules::report(Some(&home), &root, &p).unwrap();
    assert_eq!(report["model"]["model_only_candidates"], json!([UNIQUE]));
    assert_eq!(report["model"]["decides_correctness"], json!(false));
    assert!(report["model"].get("response").is_none(), "the answer stays in the store");
    assert_eq!(report["counts"]["model_rejections"], json!(1));

    // Replayed without a model (the scripted backend is not even configured).
    let again = rules::propose_persisted(&home, &root, &spec, &rules_file).unwrap();
    assert_eq!(ids(&again), ids(&p));
    assert_eq!(again.model.as_ref().unwrap()["replayed"], json!(true));

    // Review per digest, then Explore runs it as a candidate until CI-enabled.
    rules::review(&home, &again, UNIQUE, Decision::Accept, "maria", "a coupon is redeemed once").unwrap();
    let r = rules::review(&home, &again, UNIQUE, Decision::EnableCi, "maria", "").unwrap();
    assert_eq!(r["gates_ci"], json!(true));
    let explore = rules::explore_rules_with(&home, &root, &spec, &rules_file).unwrap();
    let run = explore.iter().find(|x| x.id.as_str() == UNIQUE).unwrap();
    assert_eq!(run.intent, IntentLevel::ApprovedRule);

    // A changed source changes the prompt: the stored answer is stale and unused.
    std::fs::write(root.join("test/redeem.test.ts"), "it('redeems', () => {});\n").unwrap();
    let stale = rules::propose_persisted(&home, &root, &spec, &rules_file).unwrap();
    assert!(!ids(&stale).contains(&UNIQUE.to_string()));
    assert!(
        stale.proposals.notes.iter().any(|n| n.contains("model proposals are stale")),
        "{:?}",
        stale.proposals.notes
    );
    assert!(
        rules::explore_rules_with(&home, &root, &spec, &rules_file).unwrap().iter().all(|x| x.id.as_str() != UNIQUE)
    );
}

#[test]
fn unavailable_refused_and_over_budget_models_fall_back_to_deterministic_candidates() {
    let (_d, root) = project();
    let spec = spec(&root);
    let rules_file = root.join(".geometer/rules.toml");
    let h = tempfile::tempdir().unwrap();
    let home = Home::open(h.path()).unwrap();
    let det = ids(&rules::propose_with(&root, &spec, &rules_file).unwrap());
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cases = [
        (
            ModelOptions { endpoint: Some(format!("http://127.0.0.1:{closed}")), ..opts("ollama:qwen3:8b") },
            "unavailable",
        ),
        (opts("ollama:glm-5.1:cloud"), "refused"),
        (ModelOptions { endpoint: Some("http://192.0.2.1:11434".into()), ..opts("ollama:qwen3:8b") }, "refused"),
        (
            ModelOptions {
                budget: ModelBudget { max_prompt_tokens: 50, ..ModelBudget::default() },
                ..opts("scripted")
            },
            "over_budget",
        ),
    ];
    for (o, want) in cases {
        let p = rules::propose_with_model(&home, &root, &spec, &rules_file, &o).unwrap();
        let m = p.model.as_ref().unwrap();
        assert_eq!(m["outcome"].as_str(), Some(want), "{m}");
        assert_eq!(ids(&p), det, "fallback: deterministic candidates only ({want})");
        assert!(p.proposals.notes.iter().any(|n| n.contains("fallback: deterministic candidates only")));
    }
}

/// Every file under `dir`, as bytes, to search for a secret.
fn everything(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(b) = std::fs::read(&p) {
                out.push((p, b));
            }
        }
    }
    out
}

const HOST: &str = "models.example.test";
const KEY: &str = "sk-fake-host-test-9f8e7d6c5b4a-TOPSECRET";

#[test]
fn a_hosted_model_is_refused_without_consent_and_allowed_with_it_and_its_key_is_never_stored() {
    use geo_models::standin;
    let (_d, root) = project();
    let spec = spec(&root);
    let rules_file = root.join(".geometer/rules.toml");
    let h = tempfile::tempdir().unwrap();
    let home = Home::open(h.path()).unwrap();
    let det = ids(&rules::propose_with(&root, &spec, &rules_file).unwrap());
    // The provider answers with the fixture's proposals and would echo the key on an error.
    let answer = json!({"proposals": [
        {"family": "unique_key", "table": "db.redemptions", "columns": ["code"],
         "citations": [{"path": "test/redeem.test.ts", "start_line": 3, "end_line": 3}], "rationale": "redeemed once"}]});
    let seen_key = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let seen_body = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let sk = seen_key.clone();
    let sb = seen_body.clone();
    let tls_dir = tempfile::tempdir().unwrap();
    let (cfg, ca) = standin::tls_for(HOST, tls_dir.path());
    let server = standin::serve(
        Some(cfg),
        Box::new(move |s| {
            sk.lock().unwrap().push(s.header("authorization").map(String::from));
            sb.lock().unwrap().push(s.body.clone());
            (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": {"content": answer.to_string()}}],
                "usage": {"prompt_tokens": 500, "completion_tokens": 40}}),
            )
        }),
    );
    let hosted_opts = |allow: bool| ModelOptions {
        backend: format!("openai:gpt-x@https://{HOST}/v1"),
        budget: ModelBudget { max_total_tokens: Some(20_000), ..ModelBudget::default() },
        hosted: geo_host::models::Hosted {
            allow,
            api_key: Some(geo_host::models::keys::Secret::new(KEY)),
            ca_file: Some(ca.clone()),
            connect_to: Some(server.addr()),
            ..Default::default()
        },
        ..opts("scripted")
    };
    // Without consent: refused in words, nothing sent, deterministic candidates only.
    let p = rules::propose_with_model(&home, &root, &spec, &rules_file, &hosted_opts(false)).unwrap();
    let m = p.model.as_ref().unwrap();
    assert_eq!(m["outcome"].as_str(), Some("refused"), "{m}");
    let why = m["reason"].as_str().unwrap();
    assert!(why.contains("outside this machine") && why.contains("--allow-hosted-model"), "{why}");
    assert_eq!(ids(&p), det);
    assert_eq!(server.count(), 0, "nothing was sent");
    // Stored consent for the proposals scope of this host is enough.
    geo_host::models::consent::grant(h.path(), geo_host::models::Scope::Proposals, HOST).unwrap();
    let p = rules::propose_with_model(&home, &root, &spec, &rules_file, &hosted_opts(false)).unwrap();
    let m = p.model.as_ref().unwrap();
    assert_eq!(m["outcome"].as_str(), Some("completed"), "{m}");
    assert_eq!(m["identity"].as_str(), Some("openai:models.example.test/gpt-x"));
    assert_eq!(m["usage"]["cost_unknown"], json!(true), "the price is unknown, never 0");
    assert!(ids(&p).contains(&UNIQUE.to_string()));
    assert_eq!(seen_key.lock().unwrap().last().unwrap().as_deref(), Some(format!("Bearer {KEY}").as_str()));
    // Constrained decoding: rule-proposal requests carry closed-enum json_schema and disable thinking.
    let wire = seen_body.lock().unwrap().last().cloned().unwrap();
    assert_eq!(wire["response_format"]["type"], "json_schema");
    assert_eq!(wire["response_format"]["json_schema"]["strict"], true);
    assert_eq!(wire["chat_template_kwargs"]["enable_thinking"], false);
    assert!(wire["response_format"]["json_schema"]["schema"].to_string().contains("db.redemptions"));
    // The key is in no persisted file, no record and no report.
    for (path, bytes) in everything(h.path()) {
        assert!(!String::from_utf8_lossy(&bytes).contains("TOPSECRET"), "{}", path.display());
    }
    let shown = serde_json::to_string(&rules::report(Some(&home), &root, &p).unwrap()).unwrap();
    assert!(!shown.contains("TOPSECRET"));
    // Replaying the stored answer needs neither consent nor a provider.
    geo_host::models::consent::revoke(h.path(), geo_host::models::Scope::Proposals, HOST).unwrap();
    let again = rules::propose_persisted(&home, &root, &spec, &rules_file).unwrap();
    assert_eq!(again.model.as_ref().unwrap()["replayed"], json!(true));
    assert!(ids(&again).contains(&UNIQUE.to_string()));
}

#[test]
fn geometer_models_are_unavailable_without_a_gateway_and_the_fallback_holds() {
    let (_d, root) = project();
    let spec = spec(&root);
    let rules_file = root.join(".geometer/rules.toml");
    let h = tempfile::tempdir().unwrap();
    let home = Home::open(h.path()).unwrap();
    let det = ids(&rules::propose_with(&root, &spec, &rules_file).unwrap());
    let p = rules::propose_with_model(&home, &root, &spec, &rules_file, &opts("geometer:big")).unwrap();
    let m = p.model.as_ref().unwrap();
    assert_eq!(m["outcome"].as_str(), Some("unavailable"), "{m}");
    assert_eq!(m["reason"].as_str(), Some("Geometer models are not available yet"));
    assert_eq!(ids(&p), det);
}
