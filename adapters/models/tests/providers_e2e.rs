//! Offline end-to-end tests for plug-and-play multi-model providers
//! (OpenRouter, DeepInfra, Anthropic Claude, Google Gemini, GCP Vertex,
//! AWS Bedrock Converse w/ Bearer & SigV4) and Automatic Model Performance Ledger.

use geo_models::ledger::{TrackedProvider, ledger_path, load_entries, summarize_entries};
use geo_models::{Budget, Hosted, Outcome, Pricing, Provider, ProviderConfig, Request, build, keys};
use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

#[derive(Clone, Debug)]
struct CapturedReq {
    request_line: String,
    headers: Vec<(String, String)>,
    body: String,
}

fn spawn_mock_http(response_body: J) -> (String, Arc<Mutex<Vec<CapturedReq>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let cap_clone = Arc::clone(&captured);
    let body_str = response_body.to_string();
    thread::spawn(move || {
        // Loopback OpenAI adapters probe `/api/tags` once to rule out local cloud-proxied Ollama models.
        for stream in listener.incoming().flatten().take(4) {
            let mut stream = stream;
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            let _ = reader.read_line(&mut request_line);
            let mut headers = Vec::new();
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let trimmed = line.trim_end();
                if trimmed.is_empty() {
                    break;
                }
                if let Some((k, v)) = trimmed.split_once(':') {
                    let k_low = k.trim().to_ascii_lowercase();
                    let v_trim = v.trim().to_string();
                    if k_low == "content-length" {
                        content_len = v_trim.parse().unwrap_or(0);
                    }
                    headers.push((k_low, v_trim));
                }
            }
            let mut body_bytes = vec![0u8; content_len];
            if content_len > 0 {
                let _ = reader.read_exact(&mut body_bytes);
            }
            if request_line.starts_with("GET /api/tags") {
                let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                continue;
            }
            cap_clone.lock().unwrap().push(CapturedReq {
                request_line: request_line.trim().to_string(),
                headers,
                body: String::from_utf8_lossy(&body_bytes).to_string(),
            });
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            break;
        }
    });
    (format!("http://127.0.0.1:{}", addr.port()), captured)
}

#[test]
fn openrouter_and_deepinfra_and_gemini_and_vertex_complete_and_record_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let ledger_file = ledger_path(dir.path());

    for (prefix, model) in [
        ("openrouter", "meta-llama/llama-3.3-70b-instruct"),
        ("deepinfra", "Qwen/Qwen2.5-72B-Instruct"),
        ("gemini", "gemini-2.5-flash"),
        ("vertex", "google/gemini-2.5-flash"),
    ] {
        let (base_url, captured) = spawn_mock_http(json!({
            "choices": [{"finish_reason": "stop", "message": {"content": "{\"decision\":\"allow\"}"}}],
            "usage": {"prompt_tokens": 120, "completion_tokens": 24}
        }));
        let spec = format!("{prefix}:{model}@{base_url}/v1");
        let cfg = ProviderConfig {
            hosted: Hosted {
                allow: true,
                api_key: Some(keys::Secret::new("test-key-1234")),
                pricing: Some(Pricing { input_usd_micros_per_mtok: 200_000, output_usd_micros_per_mtok: 400_000 }),
                ..Hosted::default()
            },
            ..ProviderConfig::default()
        };
        let p = build(&spec, &cfg).expect(prefix);
        assert_eq!(p.backend(), prefix);
        let tracked = TrackedProvider::new(p, ledger_file.clone(), "devfactory.release-guard", "bench_live", "simulated");
        let budget = Budget { max_cost_usd_micros: 100_000, ..Budget::default() };
        let out = tracked.complete(
            &Request { system: "sys".into(), prompt: "check pr".into(), ..Request::default() },
            &budget,
        );
        match out {
            Outcome::Completed { text, usage } => {
                assert_eq!(text, "{\"decision\":\"allow\"}");
                assert_eq!(usage.prompt_tokens, 120);
                assert_eq!(usage.output_tokens, 24);
                assert!(usage.cost_usd_micros > 0);
            }
            other => panic!("{prefix} failed: {other:?}"),
        }
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].request_line.starts_with("POST /v1/chat/completions"));
        assert!(reqs[0].body.contains(model));
        if prefix == "openrouter" {
            assert!(reqs[0].headers.iter().any(|(k, v)| k == "http-referer" && v == "https://geometer.dev"));
        }
    }

    let entries = load_entries(&ledger_file);
    assert_eq!(entries.len(), 4);
    let summary = summarize_entries(&entries);
    assert_eq!(summary.len(), 4);
    assert!(summary.iter().all(|s| s.standing == "eligible" && s.confirmed_completions == 1));
}

#[test]
fn anthropic_claude_native_messages_and_tool_chat_work_offline() {
    let (base_url, captured) = spawn_mock_http(json!({
        "id": "msg_01",
        "type": "message",
        "stop_reason": "tool_use",
        "content": [
            {"type": "text", "text": "Requesting approval check."},
            {"type": "tool_use", "id": "tu_1", "name": "deploy_staging", "input": {"env": "staging"}}
        ],
        "usage": {"input_tokens": 90, "output_tokens": 35}
    }));
    let spec = format!("anthropic:claude-sonnet-4-5@{base_url}/v1");
    let cfg = ProviderConfig {
        hosted: Hosted {
            allow: true,
            api_key: Some(keys::Secret::new("sk-ant-secret")),
            pricing: Some(Pricing { input_usd_micros_per_mtok: 3_000_000, output_usd_micros_per_mtok: 15_000_000 }),
            ..Hosted::default()
        },
        ..ProviderConfig::default()
    };
    let p = build(&spec, &cfg).unwrap();
    assert_eq!(p.backend(), "anthropic");
    let msgs = vec![
        json!({"role": "system", "content": "Follow the charter."}),
        json!({"role": "user", "content": "Deploy PR #42 to staging"}),
    ];
    let tools = json!([{
        "type": "function",
        "function": {
            "name": "deploy_staging",
            "description": "Deploy verified build to staging",
            "parameters": {"type": "object", "properties": {"env": {"type": "string"}}}
        }
    }]);
    let budget = Budget { max_cost_usd_micros: 1_000_000, ..Budget::default() };
    match p.chat(&msgs, &tools, None, &budget) {
        Outcome::Completed { text, usage } => {
            let ans = geo_models::parse_answer(&text).unwrap();
            assert_eq!(ans.content.as_deref(), Some("Requesting approval check."));
            assert_eq!(ans.tool_calls.len(), 1);
            assert_eq!(ans.tool_calls[0].name, "deploy_staging");
            assert_eq!(ans.tool_calls[0].arguments["env"], "staging");
            assert_eq!(usage.prompt_tokens, 90);
            assert_eq!(usage.output_tokens, 35);
        }
        other => panic!("anthropic chat failed: {other:?}"),
    }
    let reqs = captured.lock().unwrap();
    assert_eq!(reqs[0].request_line, "POST /v1/messages HTTP/1.1");
    assert!(reqs[0].headers.iter().any(|(k, v)| k == "x-api-key" && v == "sk-ant-secret"));
    assert!(reqs[0].headers.iter().any(|(k, v)| k == "anthropic-version" && v == "2023-06-01"));
}

#[test]
fn aws_bedrock_converse_complete_and_tool_chat_work_offline() {
    let (base_url, captured) = spawn_mock_http(json!({
        "stopReason": "tool_use",
        "output": {
            "message": {
                "role": "assistant",
                "content": [
                    {"text": "Checking refund policy."},
                    {"toolUse": {"toolUseId": "br_1", "name": "refund_order", "input": {"amount": 40}}}
                ]
            }
        },
        "usage": {"inputTokens": 80, "outputTokens": 28}
    }));
    let spec = format!("bedrock:amazon.nova-pro-v1:0@{base_url}");
    let cfg = ProviderConfig {
        hosted: Hosted {
            allow: true,
            api_key: Some(keys::Secret::new("bedrock-api-key")),
            pricing: Some(Pricing { input_usd_micros_per_mtok: 800_000, output_usd_micros_per_mtok: 3_200_000 }),
            ..Hosted::default()
        },
        ..ProviderConfig::default()
    };
    let p = build(&spec, &cfg).unwrap();
    assert_eq!(p.backend(), "bedrock");
    let msgs = vec![json!({"role": "user", "content": "Refund $40 for order 99"})];
    let tools = json!([{
        "type": "function",
        "function": {"name": "refund_order", "description": "Issue refund", "parameters": {"type": "object"}}
    }]);
    let budget = Budget { max_cost_usd_micros: 1_000_000, ..Budget::default() };
    match p.chat(&msgs, &tools, None, &budget) {
        Outcome::Completed { text, usage } => {
            let ans = geo_models::parse_answer(&text).unwrap();
            assert_eq!(ans.tool_calls.len(), 1);
            assert_eq!(ans.tool_calls[0].name, "refund_order");
            assert_eq!(usage.prompt_tokens, 80);
            assert_eq!(usage.output_tokens, 28);
        }
        other => panic!("bedrock chat failed: {other:?}"),
    }
    let reqs = captured.lock().unwrap();
    assert!(reqs[0].request_line.starts_with("POST /model/amazon.nova-pro-v1%3A0/converse"));
    assert!(reqs[0].headers.iter().any(|(k, v)| k == "authorization" && v == "Bearer bedrock-api-key"));
}
