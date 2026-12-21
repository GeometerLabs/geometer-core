//! An optional smoke run (not required, local): the OpenAI-compatible backend against the
//! Ollama already installed on this machine, through its `/v1` API. It never pulls a
//! model; it stops the model afterwards (`ollama stop`) because `/v1` has no `keep_alive`.
//! Run with `cargo test -p geo-models --test local_ollama -- --ignored`.

use geo_models::*;
use serde_json::json;

fn model() -> String {
    std::env::var("GEO_OPENAI_LOCAL_MODEL").unwrap_or_else(|_| "qwen3:8b".into())
}

#[test]
#[ignore = "needs a local Ollama with the model installed"]
fn r18_a_local_ollama_answers_through_its_openai_compatible_api() {
    let m = model();
    let spec = format!("openai:{m}@http://127.0.0.1:11434/v1");
    let p = build(&spec, &ProviderConfig::default()).unwrap();
    // Free, local and verifiable: no key, no consent, the digest of the weights as version.
    assert_eq!(p.price(), Price::Free);
    let rev = p.revision().expect("the model must be installed locally (it is never pulled)");
    assert!(rev.starts_with("sha256:"), "{rev}");
    let budget = Budget { max_prompt_tokens: 2_000, max_output_tokens: 600, timeout_ms: 240_000, ..Budget::default() };
    let o = p.complete(
        &Request {
            system: "Answer with a JSON object only.".into(),
            prompt: "Reply with {\"proposals\": []} and nothing else.".into(),
            seed: Some(1),
            ..Request::default()
        },
        &budget,
    );
    let Outcome::Completed { text, usage } = &o else { panic!("{o:?}") };
    assert!(serde_json::from_str::<serde_json::Value>(text).is_ok(), "{text}");
    assert!(!usage.estimated && usage.cost_usd_micros == 0 && !usage.cost_unknown, "{usage:?}");
    println!(
        "complete: {text} ({} prompt + {} output tokens, {} ms)",
        usage.prompt_tokens, usage.output_tokens, usage.wall_ms
    );
    // A tool-calling turn: the answer parses strictly, as words, calls, or both.
    let tools = json!([{"type": "function", "function": {"name": "refund", "description": "Refund an order",
        "parameters": {"type": "object", "properties": {"order_id": {"type": "string"}, "amount": {"type": "string"}},
        "required": ["order_id", "amount"]}}}]);
    let o = p.chat(
        &[
            json!({"role": "system", "content": "You process refunds with the refund tool."}),
            json!({"role": "user", "content": "Refund order o-1 for 10.00 USD."}),
        ],
        &tools,
        Some(1),
        &budget,
    );
    let Outcome::Completed { text, usage } = &o else { panic!("{o:?}") };
    let a = parse_answer(text).unwrap();
    assert!(a.content.is_some() || !a.tool_calls.is_empty(), "{text}");
    println!(
        "chat: {text} ({} prompt + {} output tokens, {} ms)",
        usage.prompt_tokens, usage.output_tokens, usage.wall_ms
    );
    // The owner's standing rule holds here too: a cloud-named model is never used.
    assert!(build("openai:gemma4:31b-cloud@http://127.0.0.1:11434/v1", &ProviderConfig::default()).is_err());
    // Unload the weights.
    let _ = std::process::Command::new("ollama").args(["stop", &m]).output();
}
