//! R18: a hosted-shaped current model for the model-upgrade check, against an in-process
//! OpenAI-compatible stand-in server over TLS (a test CA, a host that does not resolve): consent for
//! scope `check`, a key kept host-side (`GEO_MODEL_KEY_STORE=file`), an unknown price that needs a token
//! budget and a known one that needs a money budget, and no key anywhere a customer's files, tapes,
//! evidence, reports or errors could carry it. Its own test binary: it sets an environment variable.
//! Run with `-- --ignored --test-threads=1` (needs a container runtime).

use geo_host::Home;
use geo_host::models::{Hosted, Pricing, Scope, consent, keys, standin};
use geo_host::upgrade::{NS_UPGRADE_CALLS, UpgradeBudget, UpgradeOptions, model_upgrade};
use serde_json::{Value as J, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const HOST: &str = "models.example.test";
const KEY: &str = "sk-fake-r18-check-5d4c3b2a19-TOPSECRET";

fn log(l: &str) {
    eprintln!("    {l}");
}

fn apps() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications").canonicalize().unwrap()
}

fn walk(dir: &std::path::Path) -> Vec<(PathBuf, Vec<u8>)> {
    let (mut out, mut stack) = (vec![], vec![dir.to_path_buf()]);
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

/// Nothing outside the key's own file holds the key (that file is where a customer's key is kept).
fn assert_no_key_anywhere(home: &std::path::Path, extra: &[String]) {
    for (p, b) in walk(home) {
        if p.starts_with(home.join("model-keys")) {
            continue;
        }
        assert!(!String::from_utf8_lossy(&b).contains("TOPSECRET"), "{}", p.display());
    }
    for t in extra {
        assert!(!t.contains("TOPSECRET"), "{t}");
    }
}

#[test]
#[ignore = "live: requires a container runtime"]
fn a_hosted_shaped_current_model_needs_consent_a_key_and_a_budget_and_leaves_no_key_behind() {
    // SAFETY: this binary has one test; nothing else reads the environment meanwhile.
    unsafe {
        std::env::set_var("GEO_MODEL_KEY_STORE", "file");
        std::env::remove_var("GEO_MODEL_CONSENT");
        std::env::remove_var("GEO_MODEL_API_KEY");
    }
    let (hd, tls) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let home = Home::open(hd.path()).unwrap();
    let (cfg, ca) = standin::tls_for(HOST, tls.path());
    let auth = Arc::new(Mutex::new(vec![]));
    let a2 = auth.clone();
    let server = standin::serve(
        Some(cfg),
        Box::new(move |s| {
            a2.lock().unwrap().push((s.method.clone(), s.header("authorization").map(String::from)));
            if s.method != "POST" {
                return (404, json!({"error": "not found"}));
            }
            let messages = serde_json::to_string(&s.body["messages"]).unwrap();
            let message = if messages.contains("\"role\":\"tool\"") {
                json!({"role": "assistant", "content": "Done."})
            } else {
                json!({"role": "assistant", "content": null, "tool_calls": [{"id": "call_1", "type": "function",
                    "function": {"name": "refund", "arguments": json!({"order_id": "o-1", "amount": "10.00", "refund_request": "rr-1"}).to_string()}}]})
            };
            // An error path would echo the key; a completed call does not need to.
            (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": message}], "usage": {"prompt_tokens": 100, "completion_tokens": 20}}),
            )
        }),
    );
    let options = || {
        let mut o = UpgradeOptions::new(apps().join("r4/refund-agent"), "scripted");
        o.declarations = Some(apps().join("r9/upgrade-py"));
        o.script = Some(std::fs::read_to_string(apps().join("r9/upgrade-py/candidate-model.json")).unwrap());
        o.scenarios = vec!["refund-large-order".into()];
        o.from = format!("openai:current-hosted@https://{HOST}/v1");
        o.hosted = Hosted { ca_file: Some(ca.clone()), connect_to: Some(server.addr()), ..Default::default() };
        o
    };
    let mut errors = vec![];
    // 1. No consent: refused in words, before any container, nothing sent.
    let e = model_upgrade(&home, &options(), &log).unwrap_err().to_string();
    assert!(e.contains("--from") && e.contains("outside this machine") && e.contains("Nothing was sent"), "{e}");
    errors.push(e);
    assert_eq!(server.count(), 0);
    // 2. Consent for scope check, but no key: unavailable in words.
    consent::grant(hd.path(), Scope::Check, HOST).unwrap();
    let e = model_upgrade(&home, &options(), &log).unwrap_err().to_string();
    assert!(e.contains("no API key"), "{e}");
    errors.push(e);
    // Consent for another scope does not count for a check.
    consent::revoke(hd.path(), Scope::Check, HOST).unwrap();
    consent::grant(hd.path(), Scope::Proposals, HOST).unwrap();
    let e = model_upgrade(&home, &options(), &log).unwrap_err().to_string();
    assert!(e.contains("outside this machine"), "{e}");
    consent::grant(hd.path(), Scope::Check, HOST).unwrap();
    // 3. A key in the file store (never the macOS Keychain here), a price that is not known: a token budget is needed.
    keys::store_with(keys::Store::File, hd.path(), HOST, KEY).unwrap();
    let e = model_upgrade(&home, &options(), &log).unwrap_err().to_string();
    assert!(e.contains("not known here") && e.contains("token budget"), "{e}");
    errors.push(e);
    assert_eq!(server.count(), 0, "nothing was sent before the budget was set");
    let mut o = options();
    o.budget = UpgradeBudget { tokens_explicit: true, ..Default::default() };
    let est = geo_host::upgrade::estimate(&home, &o).unwrap();
    assert_eq!(est["estimate"]["cost_unknown"], true);
    assert_eq!(est["estimate"]["cost_usd_micros"], J::Null, "unknown, never 0: {est}");
    let r = model_upgrade(&home, &o, &log).unwrap();
    eprintln!("{}", serde_json::to_string_pretty(&r).unwrap());
    assert_eq!(r["cleanup_problems"], json!([]));
    assert_eq!(r["from"]["kind"], "model");
    assert_eq!(r["from"]["model"], format!("openai:{HOST}/current-hosted"));
    assert_eq!(r["from"]["revision"], J::Null);
    assert_eq!(r["from"]["version_verifiable"], false);
    let claims = r["claims"].as_array().unwrap().iter().filter_map(|c| c.as_str()).collect::<Vec<_>>().join(" ");
    assert!(claims.contains("current model's version cannot be verified"), "{claims}");
    // Cost unknown, never 0; both sides' calls are counted (two baseline samples of two turns, two candidate turns).
    assert_eq!(r["usage"]["cost_unknown"], true);
    assert_eq!(r["usage"]["cost_usd_micros"], J::Null);
    assert_eq!(r["usage"]["baseline_calls"], 4);
    let large = &r["fresh_calls"]["scenarios"][0];
    assert_eq!(large["class"], "changed_rule_violated", "{large:#}");
    assert_eq!(large["baseline"]["state"], "agrees");
    // The key was sent by the host to the provider only, on every call.
    let posts: Vec<_> = auth.lock().unwrap().iter().filter(|(m, _)| m == "POST").cloned().collect();
    assert_eq!(posts.len(), 4);
    assert!(posts.iter().all(|(_, a)| a.as_deref() == Some(format!("Bearer {KEY}").as_str())));
    // The recorded-output replay used the hosted model's recorded answers, apart from the new model.
    assert_eq!(r["recorded_output_replay"]["scenarios"][0]["state"], "workload_repeated");
    // Every persisted call record names the side and the provider identity, never the key.
    for (_, b) in home.store.list_kv(NS_UPGRADE_CALLS).unwrap() {
        let c: J = serde_json::from_slice(&b).unwrap();
        assert!(c["side"] == "baseline" || c["side"] == "candidate");
        assert_eq!(c["usage"]["cost_usd_micros"].is_null(), c["side"] == "baseline");
    }
    errors.push(serde_json::to_string(&r).unwrap());
    assert_no_key_anywhere(hd.path(), &errors);
    // 4. A price that is known needs a money budget, and then the cost is counted for the baseline too.
    let mut o = options();
    o.hosted.pricing = Some(Pricing { input_usd_micros_per_mtok: 1_000_000, output_usd_micros_per_mtok: 2_000_000 });
    let e = model_upgrade(&home, &o, &log).unwrap_err().to_string();
    assert!(e.contains("billed") && e.contains("money budget"), "{e}");
    errors.push(e);
    o.budget.cost_usd_micros = 1_000_000;
    let r = model_upgrade(&home, &o, &log).unwrap();
    assert_eq!(r["cleanup_problems"], json!([]));
    assert_eq!(r["usage"]["cost_unknown"], false);
    let cost = r["usage"]["cost_usd_micros"].as_u64().unwrap();
    // 4 baseline calls of 100 prompt and 20 output tokens at 1 and 2 USD per million tokens: 140 micro-USD each.
    assert!(cost >= 4 * 140, "{}", r["usage"]);
    errors.push(serde_json::to_string(&r).unwrap());
    assert_no_key_anywhere(hd.path(), &errors);
    assert!(!errors.iter().any(|t| t.to_lowercase().contains("passed")));
}
