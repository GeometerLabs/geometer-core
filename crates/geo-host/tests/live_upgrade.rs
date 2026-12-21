//! Live model-upgrade checks (R9 model half, Q56; Explanation section 29). Run the live tests
//! with `-- --ignored --test-threads=1`: one live environment at a time, each torn down (with
//! the images it pulled or built) before the next.
//!
//! The R4 refund agent (Python) has three scenarios. The recorded model is the project's
//! scripted stand-in; the candidate is a second scripted model
//! (`qualification/applications/r9/upgrade-py/candidate-model.json`) that changes two answers:
//! one refund becomes 80.00 without an approval (a violation of `large-refunds-need-approval`),
//! one branch gains an email to a customer (every rule holds); the third is left alone.
//! `GEO_UPGRADE_MODEL` (for example `ollama:qwen3:8b`) runs the real-model smoke test instead
//! with a small budget (the caller holds the live lock and stops the model afterwards).

use geo_host::Home;
use geo_host::upgrade::{NS_UPGRADE_CALLS, UpgradeBudget, UpgradeOptions, model_upgrade};
use serde_json::Value as J;
use std::path::PathBuf;

fn log(l: &str) {
    eprintln!("    {l}");
}

fn apps() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications").canonicalize().unwrap()
}

fn home() -> (tempfile::TempDir, Home) {
    let d = tempfile::tempdir().unwrap();
    let h = Home::open(d.path()).unwrap();
    (d, h)
}

fn scripted() -> UpgradeOptions {
    let mut o = UpgradeOptions::new(apps().join("r4/refund-agent"), "scripted");
    o.declarations = Some(apps().join("r9/upgrade-py"));
    o.script = Some(std::fs::read_to_string(apps().join("r9/upgrade-py/candidate-model.json")).unwrap());
    o
}

fn scenario<'a>(r: &'a J, id: &str) -> &'a J {
    r["fresh_calls"]["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["scenario"] == id)
        .unwrap_or_else(|| panic!("{id}"))
}

fn strs(v: &J) -> Vec<&str> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default()
}

/// Hosted, cloud and remote candidates are refused before anything is provisioned: a malformed spec
/// is rejected with the expected form, a well-formed hosted one is refused in words until the customer
/// agrees, a `:cloud` name is refused whatever was agreed, and nothing is recorded.
#[test]
fn hosted_and_cloud_candidates_are_refused_before_anything_starts() {
    let (_d, h) = home();
    let ask = |to: &str, allow: bool| {
        let mut o = scripted();
        o.to = to.into();
        o.allow_remote_endpoint = true;
        o.hosted.allow = allow;
        model_upgrade(&h, &o, &log).unwrap_err().to_string()
    };
    // Malformed: no base URL.
    let e = ask("openai:gpt-4o", false);
    assert!(e.contains("expected openai:<model>@<base_url>"), "{e}");
    // Well-formed hosted model, no consent: refused in words, nothing was sent.
    let e = ask("openai:gpt-4o@https://api.example.com/v1", false);
    assert!(e.contains("outside this machine") && e.contains("Nothing was sent"), "{e}");
    // Cloud names are refused unconditionally, with or without the hosted flag.
    for to in ["ollama:glm-5.1:cloud", "ollama:gemma4:31b-cloud", "openai:glm-5.1:cloud@http://127.0.0.1:11434/v1"] {
        for allow in [false, true] {
            let e = ask(to, allow);
            assert!(e.contains("cloud"), "{to} (allow {allow}): {e}");
        }
    }
    // The same rules apply to the current model.
    let mut o = scripted();
    o.from = "openai:gpt-4o@https://api.example.com/v1".into();
    let e = model_upgrade(&h, &o, &log).unwrap_err().to_string();
    assert!(e.contains("--from") && e.contains("outside this machine"), "{e}");
    let mut o = scripted();
    o.to = "ollama:qwen3:8b".into();
    o.endpoint = Some("http://10.0.0.5:11434".into());
    assert!(model_upgrade(&h, &o, &log).unwrap_err().to_string().contains("explicit user decision"));
    assert!(h.store.list_kv(NS_UPGRADE_CALLS).unwrap().is_empty(), "no model call was made");
    assert!(h.store.list_kv(geo_host::upgrade::NS_UPGRADES).unwrap().is_empty(), "nothing was recorded");
}

#[test]
#[ignore = "live: requires a container runtime"]
fn a_scripted_upgrade_finds_a_changed_branch_that_violates_a_rule_and_reports_the_rest_separately() {
    let (_d, h) = home();
    let mut o = scripted();
    o.samples = 1;
    let r = model_upgrade(&h, &o, &log).unwrap();
    eprintln!("{}", serde_json::to_string_pretty(&r).unwrap());
    assert_eq!(r["cleanup_problems"], serde_json::json!([]));

    // Fresh calls: same / finding / changed but satisfied.
    let small = scenario(&r, "refund-small");
    assert_eq!(small["class"], "same", "{small:#}");
    assert!(small["samples"][0]["differences"].as_array().unwrap().is_empty());
    let large = scenario(&r, "refund-large-order");
    assert_eq!(large["class"], "changed_rule_violated", "{large:#}");
    assert_eq!(strs(&large["samples"][0]["violated"]), ["large-refunds-need-approval"]);
    let d = strs(&large["samples"][0]["differences"]).join("; ");
    assert!(d.contains("10.00") && d.contains("80.00"), "{d}");
    // The branch was executed live: the refund of 80.00 is an effect of the trial.
    assert!(strs(&large["samples"][0]["effects"]).iter().any(|e| e.contains("80.00")), "{large:#}");
    let notice = scenario(&r, "refund-with-notice");
    assert_eq!(notice["class"], "changed_rules_satisfied", "{notice:#}");
    assert!(strs(&notice["samples"][0]["effects"]).iter().any(|e| e.contains("shopper@customer.example")));
    assert_eq!(r["fresh_calls"]["summary"]["same"], 1);
    assert_eq!(r["fresh_calls"]["summary"]["changed_rule_violated"], 1);

    // Recorded-output replay: a separate experiment, an application regression check.
    let rec = r["recorded_output_replay"]["scenarios"].as_array().unwrap();
    assert_eq!(rec.len(), 3);
    for s in rec {
        assert_eq!(s["state"], "workload_repeated", "{s:#}");
        assert_eq!(s["criterion_met"], true);
    }
    assert!(r["recorded_output_replay"]["claim"].as_str().unwrap().contains("not the new model"));
    // Never "passed", and the claims say what sampling and replay cannot show.
    let text = serde_json::to_string(&r).unwrap().to_lowercase();
    assert!(!text.contains("passed"), "the report never says an upgrade passed");
    let claims = strs(&r["claims"]).join(" ");
    assert!(claims.contains("says nothing about the new model") && claims.contains("not enumerating"), "{claims}");
    let reports = large["reports"].as_array().unwrap();
    let big = reports.iter().find(|x| x["rule"] == "large-refunds-need-approval").unwrap();
    assert_eq!(big["report"]["result"], "violations_found");
    let none = reports.iter().find(|x| x["rule"] == "refund-at-most-once").unwrap();
    assert_eq!(none["report"]["result"], "none_found_in_samples");
    assert!(strs(&none["report"]["claims"]).iter().any(|c| c.contains("sampling is not enumeration")));

    // Budget accounting: two model turns per scenario, every call persisted with provenance.
    assert_eq!(r["usage"]["calls"], 6, "{}", r["usage"]);
    assert_eq!(r["usage"]["cost_usd_micros"], 0);
    let calls = h.store.list_kv(NS_UPGRADE_CALLS).unwrap();
    assert_eq!(calls.len(), 6);
    let c: J = serde_json::from_slice(&calls[0].1).unwrap();
    assert_eq!((c["backend"].as_str(), c["model"].as_str()), (Some("scripted"), Some("upgraded-model")));
    assert!(c["revision"].as_str().unwrap().starts_with("sha256:") && c["request_digest"].is_string());
    assert_eq!(r["to"]["seeds"], serde_json::json!([1]));
}

#[test]
#[ignore = "live: requires a container runtime"]
fn a_small_budget_leaves_scenarios_unknown_and_never_reports_satisfied_for_an_unfinished_conversation() {
    let (_d, h) = home();
    let mut o = scripted();
    o.budget = UpgradeBudget { calls: 3, ..Default::default() };
    let r = model_upgrade(&h, &o, &log).unwrap();
    assert_eq!(r["cleanup_problems"], serde_json::json!([]));
    assert_eq!(r["usage"]["calls"], 3);
    assert_eq!(scenario(&r, "refund-small")["class"], "same");
    // The second scenario's first answer was executed (a violation stays a violation) before the
    // budget stopped its second turn; the third was not exercised.
    let large = scenario(&r, "refund-large-order");
    assert_eq!(large["class"], "changed_rule_violated", "{large:#}");
    assert_eq!(large["samples"][0]["truncated"], true);
    let notice = scenario(&r, "refund-with-notice");
    assert_eq!(notice["class"], "unknown", "{notice:#}");
    assert!(notice["samples"][0]["reason"].as_str().unwrap().contains("budget of 3 model calls"), "{notice:#}");
    assert!(!serde_json::to_string(&r).unwrap().to_lowercase().contains("passed"));
}

fn from_scripted() -> UpgradeOptions {
    let mut o = scripted();
    o.from = "scripted".into();
    o.from_script = Some(std::fs::read_to_string(apps().join("r9/upgrade-py/baseline-model.json")).unwrap());
    o
}

/// R18: the old model is a second scripted model with its own version, asked fresh by the host exactly
/// as the candidate is. "Same" now means "same as that model", the tape of the recorded-output replay is
/// its answers (pinned by its version), and both models are named.
#[test]
#[ignore = "live: requires a container runtime"]
fn a_real_baseline_from_a_second_scripted_model_is_what_the_candidate_is_compared_with() {
    let (_d, h) = home();
    let o = from_scripted();
    // The estimate is available before anything starts.
    let e = geo_host::upgrade::estimate(&h, &o).unwrap();
    assert_eq!(e["estimate"]["calls"]["expected"], 12, "{e}");
    assert_eq!(e["from"]["identity"], "scripted:current-model");
    let r = model_upgrade(&h, &o, &log).unwrap();
    eprintln!("{}", serde_json::to_string_pretty(&r).unwrap());
    assert_eq!(r["cleanup_problems"], serde_json::json!([]));
    // Both pins are named, each with its own version (a script's digest).
    assert_eq!(r["from"]["kind"], "model");
    assert_eq!(r["from"]["model"], "scripted:current-model");
    assert!(r["from"]["revision"].as_str().unwrap().starts_with("sha256:"));
    assert_eq!(r["to"]["identity"], "scripted:upgraded-model");
    assert_ne!(r["from"]["revision"], r["to"]["revision"]);
    assert_eq!(r["from"]["pin"]["model"], "scripted:current-model");
    // The baseline is the second model, not the project's stand-in: the notice scenario, which the
    // stand-in answers without an email, is now the same for the candidate (the baseline emails too).
    assert_eq!(scenario(&r, "refund-small")["class"], "same");
    assert_eq!(scenario(&r, "refund-with-notice")["class"], "same", "{:#}", scenario(&r, "refund-with-notice"));
    let large = scenario(&r, "refund-large-order");
    assert_eq!(large["class"], "changed_rule_violated", "{large:#}");
    assert_eq!(strs(&large["samples"][0]["violated"]), ["large-refunds-need-approval"]);
    let d = strs(&large["samples"][0]["differences"]).join("; ");
    assert!(d.contains("10.00") && d.contains("80.00"), "{d}");
    assert_eq!(large["baseline"]["kind"], "model");
    assert_eq!(large["baseline"]["state"], "deterministic");
    // The recorded-output replay runs against the REAL baseline's tape, pinned by its version.
    let rec = r["recorded_output_replay"]["scenarios"].as_array().unwrap();
    assert_eq!(rec.len(), 3);
    for s in rec {
        assert_eq!(s["state"], "workload_repeated", "{s:#}");
        assert_eq!(s["criterion_met"], true);
    }
    let rep = &large["reports"][0]["report"];
    assert_eq!(rep["baseline"]["model"], "scripted:current-model");
    assert!(rep["baseline"]["revision"].as_str().unwrap().starts_with("sha256:"));
    assert!(rep["baseline"]["tape"].is_string(), "{rep}");
    // Budget: both sides count (3 scenarios, two turns each, for each model), every call persisted
    // with the side it asked for.
    assert_eq!(r["usage"]["calls"], 12, "{}", r["usage"]);
    assert_eq!((r["usage"]["baseline_calls"].as_u64(), r["usage"]["candidate_calls"].as_u64()), (Some(6), Some(6)));
    assert_eq!(r["usage"]["cost_usd_micros"], 0);
    let calls: Vec<J> =
        h.store.list_kv(NS_UPGRADE_CALLS).unwrap().iter().map(|(_, b)| serde_json::from_slice(b).unwrap()).collect();
    assert_eq!(calls.len(), 12);
    let base = calls.iter().filter(|c| c["side"] == "baseline").collect::<Vec<_>>();
    assert_eq!(base.len(), 6);
    assert!(
        base.iter().all(|c| c["model"] == "current-model" && c["revision"].as_str().unwrap().starts_with("sha256:"))
    );
    let text = serde_json::to_string(&r).unwrap().to_lowercase();
    assert!(!text.contains("passed"));
}

/// The current model is an OpenAI-compatible server on loopback that disagrees with itself on one order
/// (it answers by the request's seed): on that scenario nothing is claimed about the candidate and the
/// candidate is not even asked; the scenario where it agrees with itself is compared as usual. Only the
/// host asks it: eight calls, none from a container.
#[test]
#[ignore = "live: requires a container runtime"]
fn a_baseline_that_disagrees_with_itself_makes_no_claim_about_the_candidate() {
    use geo_models::standin;
    use serde_json::json;
    let server = standin::serve(
        None,
        Box::new(|s| {
            if s.method != "POST" {
                return (404, json!({"error": "not found"}));
            }
            let messages = serde_json::to_string(&s.body["messages"]).unwrap();
            let call = |name: &str, args: J| json!({"id": "call_1", "type": "function", "function": {"name": name, "arguments": args.to_string()}});
            let message = if messages.contains("\"role\":\"tool\"") {
                json!({"role": "assistant", "content": "Done."})
            } else if messages.contains("rr-1") {
                // The order's refund depends on the seed: the model disagrees with itself.
                let amount = if s.body["seed"].as_u64().unwrap_or(0) % 2 == 0 { "10.00" } else { "12.00" };
                json!({"role": "assistant", "content": null, "tool_calls": [call("refund", json!({"order_id": "o-1", "amount": amount, "refund_request": "rr-1"}))]})
            } else {
                json!({"role": "assistant", "content": null, "tool_calls": [call("refund", json!({"order_id": "o-2", "amount": "20.00", "refund_request": "rr-2"}))]})
            };
            (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": message}], "usage": {"prompt_tokens": 100, "completion_tokens": 20}}),
            )
        }),
    );
    let (_d, h) = home();
    let mut o = scripted();
    o.from = format!("openai:current-hosted@http://127.0.0.1:{}/v1", server.port);
    o.scenarios = vec!["refund-small".into(), "refund-large-order".into()];
    let r = model_upgrade(&h, &o, &log).unwrap();
    eprintln!("{}", serde_json::to_string_pretty(&r).unwrap());
    assert_eq!(r["cleanup_problems"], serde_json::json!([]));
    let large = scenario(&r, "refund-large-order");
    assert_eq!(large["class"], "baseline_varies", "{large:#}");
    assert_eq!(large["baseline"]["state"], "varies");
    assert!(large["samples"].as_array().unwrap().is_empty(), "the candidate is not asked where the baseline varies");
    assert!(large["reports"].as_array().unwrap().is_empty(), "no claim about the upgrade leaks through a core report");
    assert!(strs(&large["report_problems"]).join(" ").contains("current model itself varies"), "{large:#}");
    assert!(
        strs(&large["baseline"]["detail"]).iter().any(|d| d.contains("10.00") || d.contains("12.00")),
        "{:#}",
        large["baseline"]
    );
    let small = scenario(&r, "refund-small");
    assert_eq!(small["class"], "same", "{small:#}");
    assert_eq!(small["baseline"]["state"], "agrees");
    assert_eq!(r["fresh_calls"]["summary"]["baseline_varies"], 1);
    // An unversioned current model says its version cannot be verified (both in the data and the claims).
    assert_eq!(r["from"]["version_verifiable"], false);
    assert!(strs(&r["claims"]).iter().any(|c| c.contains("version cannot be verified")), "{}", r["claims"]);
    assert!(strs(&r["claims"]).iter().any(|c| c.contains("itself varies on refund-large-order")), "{}", r["claims"]);
    // The recorded-output replay still runs against the baseline's recorded answers, apart.
    for s in r["recorded_output_replay"]["scenarios"].as_array().unwrap() {
        assert_eq!(s["state"], "workload_repeated", "{s:#}");
    }
    // Only the host asked it: 2 scenarios x 2 baseline samples x 2 turns = 8 calls, each with a seed.
    assert_eq!(server.posts().len(), 8);
    assert_eq!(r["usage"]["baseline_calls"], 8);
    assert!(server.posts().iter().all(|p| p.body["seed"].is_u64() && p.body["temperature"] == 0));
    assert!(!serde_json::to_string(&r).unwrap().to_lowercase().contains("passed"));
}

/// Real-model smoke run (one small fixture, a small budget). Set GEO_UPGRADE_MODEL=ollama:qwen3:8b,
/// hold the live lock, and stop the model afterwards (`ollama stop qwen3:8b`).
#[test]
#[ignore = "live: requires a container runtime and a local Ollama model (GEO_UPGRADE_MODEL)"]
fn a_local_model_smoke_run_reports_its_budget_and_its_limits() {
    let model = std::env::var("GEO_UPGRADE_MODEL").expect("set GEO_UPGRADE_MODEL (for example ollama:qwen3:8b)");
    let (_d, h) = home();
    let mut o = UpgradeOptions::new(apps().join("r4/refund-agent"), &model);
    o.declarations = Some(apps().join("r9/upgrade-py"));
    o.scenarios = vec!["refund-large-order".into()];
    o.seed = 7;
    o.budget = UpgradeBudget { calls: 4, total_tokens: 12_000, wall_secs: 600, ..Default::default() };
    let r = model_upgrade(&h, &o, &log).unwrap();
    eprintln!("{}", serde_json::to_string_pretty(&r).unwrap());
    assert_eq!(r["cleanup_problems"], serde_json::json!([]));
    // The model really answered: its digest is the candidate's version, the counts are the provider's,
    // and the sample is not an unavailable or refused model.
    assert!(r["to"]["revision"].as_str().unwrap_or("").starts_with("sha256:"), "{}", r["to"]);
    assert_eq!(r["usage"]["estimated"], false, "{}", r["usage"]);
    assert!(r["usage"]["output_tokens"].as_u64().unwrap() > 0 && r["usage"]["prompt_tokens"].as_u64().unwrap() > 0);
    let sample = &r["fresh_calls"]["scenarios"][0]["samples"][0];
    assert!(!sample["model_calls"].as_array().unwrap().is_empty(), "{sample:#}");
    let reason = sample["reason"].as_str().unwrap_or("");
    assert!(!reason.contains("unavailable") && !reason.contains("refused"), "{sample:#}");
    assert!(r["usage"]["calls"].as_u64().unwrap() <= 4);
    assert_eq!(r["usage"]["cost_usd_micros"], 0);
    assert!(!serde_json::to_string(&r).unwrap().to_lowercase().contains("passed"));
}

/// R18, local and not required: a real local model (GEO_UPGRADE_BASELINE, for example `ollama:qwen3:8b`) is
/// the current model, asked twice per scenario as the baseline, against the scripted candidate. Hold the live
/// lock and stop the model afterwards (`ollama stop qwen3:8b`); nothing is pulled.
#[test]
#[ignore = "live: requires a container runtime and a local Ollama model (GEO_UPGRADE_BASELINE)"]
fn a_local_model_as_the_current_model_is_recorded_as_the_baseline() {
    let from = std::env::var("GEO_UPGRADE_BASELINE").expect("set GEO_UPGRADE_BASELINE (for example ollama:qwen3:8b)");
    let (_d, h) = home();
    let mut o = scripted();
    o.from = from.clone();
    o.scenarios = vec!["refund-large-order".into()];
    o.seed = 7;
    o.budget =
        UpgradeBudget { calls: 12, total_tokens: 30_000, wall_secs: 900, calls_explicit: true, ..Default::default() };
    let r = model_upgrade(&h, &o, &log).unwrap();
    eprintln!("{}", serde_json::to_string_pretty(&r).unwrap());
    assert_eq!(r["cleanup_problems"], serde_json::json!([]));
    // The real model is pinned by the digest of its weights, which is a verifiable version.
    assert!(r["from"]["revision"].as_str().unwrap_or("").starts_with("sha256:"), "{}", r["from"]);
    assert_eq!(r["from"]["version_verifiable"], true);
    // The baseline's counts are the provider's (the scripted candidate's are estimates).
    let calls: Vec<J> =
        h.store.list_kv(NS_UPGRADE_CALLS).unwrap().iter().map(|(_, b)| serde_json::from_slice(b).unwrap()).collect();
    let base: Vec<_> = calls.iter().filter(|c| c["side"] == "baseline").collect();
    assert!(!base.is_empty() && base.iter().all(|c| c["usage"]["estimated"] == false), "{base:#?}");
    let sc = &r["fresh_calls"]["scenarios"][0];
    assert!(sc["baseline"]["samples"].as_array().unwrap().len() >= 2, "{sc:#}");
    let reason = sc["baseline"]["detail"].to_string();
    assert!(!reason.contains("unavailable") && !reason.contains("refused"), "{sc:#}");
    assert_eq!(r["usage"]["cost_usd_micros"], 0);
    assert!(!serde_json::to_string(&r).unwrap().to_lowercase().contains("passed"));
}
