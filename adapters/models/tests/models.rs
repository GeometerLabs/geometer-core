//! The provider boundary without a real model: refusals (cloud names,
//! remote-host models, unlisted models and non-loopback endpoints),
//! budgets (prompt, output, cost, time), fallback when the server is not
//! running, and the exact request sent to a local Ollama server (a fake one
//! on loopback here).

use geo_models::*;
use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// A fake Ollama on loopback: answers tags/show/chat from the given values
/// and keeps the chat request bodies it received.
fn fake(tags: J, show: J, chat: J) -> (String, Arc<Mutex<Vec<J>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    let seen = Arc::new(Mutex::new(vec![]));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let mut r = BufReader::new(c.try_clone().unwrap());
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut len = 0;
            loop {
                let mut h = String::new();
                r.read_line(&mut h).unwrap();
                if h.trim().is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            let reply = match path.as_str() {
                "/api/tags" => tags.clone(),
                "/api/show" => show.clone(),
                _ => {
                    s2.lock().unwrap().push(serde_json::from_slice::<J>(&body).unwrap());
                    chat.clone()
                }
            };
            let b = reply.to_string();
            let mut w = c;
            let _ = write!(
                w,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}",
                b.len()
            );
        }
    });
    (addr, seen)
}

fn local_tags() -> J {
    json!({"models": [{"name": "qwen3:8b", "model": "qwen3:8b", "details": {"format": "gguf"}},
        {"name": "gemma4:31b-cloud", "model": "gemma4:31b-cloud", "remote_model": "gemma4:31b", "remote_host": "https://ollama.com:443"},
        {"name": "sneaky:latest", "model": "sneaky:latest", "remote_host": "https://example.com:443"}]})
}

fn req() -> Request {
    Request {
        system: "Propose rules as JSON.".into(),
        prompt: "tables: shop.orders(id, total)".into(),
        seed: Some(7),
        ..Request::default()
    }
}

#[test]
fn cloud_models_tls_and_remote_endpoints_are_refused_before_anything_is_sent() {
    for m in ["glm-5.1:cloud", "gemma4:31b-cloud", "x:cloud"] {
        assert!(Ollama::new(OLLAMA_DEFAULT, m, false).unwrap_err().contains("cloud"), "{m}");
        // Allowing a remote endpoint does not allow a cloud model.
        assert!(Ollama::new(OLLAMA_DEFAULT, m, true).is_err(), "{m}");
    }
    assert!(Ollama::new("https://ollama.com", "qwen3:8b", true).unwrap_err().contains("plain-HTTP and local"));
    assert!(Ollama::new("http://10.0.0.5:11434", "qwen3:8b", false).unwrap_err().contains("explicit user decision"));
    assert!(Ollama::new("http://10.0.0.5:11434", "qwen3:8b", true).is_ok());
    assert!(Ollama::new("http://localhost:11434", "qwen3:8b", false).is_ok());
    assert!(backend("gpt-4o", None, None, false).err().unwrap().contains("unknown model backend"));
}

#[test]
fn models_served_from_a_remote_host_or_not_listed_are_refused() {
    let (addr, seen) = fake(local_tags(), json!({"details": {"format": "gguf"}}), json!({}));
    // A cloud model whose name does not say so, as Ollama lists it.
    let o = Ollama::new(&addr, "sneaky:latest", false).unwrap().complete(&req(), &Budget::default());
    assert!(matches!(&o, Outcome::Refused { reason } if reason.contains("remote host")), "{o:?}");
    // A model the server does not list is never pulled.
    let o = Ollama::new(&addr, "llama9:70b", false).unwrap().complete(&req(), &Budget::default());
    assert!(matches!(&o, Outcome::Refused { reason } if reason.contains("not a model this server lists")), "{o:?}");
    assert!(seen.lock().unwrap().is_empty(), "no chat request was sent");
    // Weights that are not a local file (show without a format).
    let (addr, seen) = fake(local_tags(), json!({"details": {"format": ""}}), json!({}));
    let o = Ollama::new(&addr, "qwen3:8b", false).unwrap().complete(&req(), &Budget::default());
    assert!(matches!(&o, Outcome::Refused { reason } if reason.contains("not a local file")), "{o:?}");
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn a_server_that_is_not_running_is_a_fallback_not_an_error() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let o = Ollama::new(&format!("http://127.0.0.1:{port}"), "qwen3:8b", false)
        .unwrap()
        .complete(&req(), &Budget::default());
    assert!(matches!(&o, Outcome::Unavailable { reason } if reason.contains("unreachable")), "{o:?}");
}

#[test]
fn a_local_call_is_bounded_and_accounted() {
    let chat = json!({"message": {"role": "assistant", "content": "{\"proposals\": []}"}, "done_reason": "stop",
        "prompt_eval_count": 321, "eval_count": 12});
    let (addr, seen) = fake(local_tags(), json!({"details": {"format": "gguf"}}), chat);
    let budget = Budget {
        max_prompt_tokens: 4000,
        max_output_tokens: 800,
        timeout_ms: 20_000,
        max_cost_usd_micros: 0,
        max_total_tokens: None,
    };
    let o = Ollama::new(&addr, "qwen3:8b", false).unwrap().complete(&req(), &budget);
    let Outcome::Completed { text, usage } = o else { panic!("{o:?}") };
    assert_eq!(text, "{\"proposals\": []}");
    assert_eq!((usage.prompt_tokens, usage.output_tokens, usage.estimated, usage.cost_usd_micros), (321, 12, false, 0));
    let sent = seen.lock().unwrap()[0].clone();
    assert_eq!(sent["think"], json!(false));
    assert_eq!(sent["keep_alive"], json!(0));
    assert_eq!(sent["format"], json!("json"));
    assert_eq!(sent["options"]["num_predict"], json!(800));
    assert_eq!(sent["options"]["num_ctx"], json!(5120));
    assert_eq!(sent["options"]["seed"], json!(7));
    assert_eq!(sent["messages"][1]["content"], json!("tables: shop.orders(id, total)"));
}

#[test]
fn budgets_bound_prompt_output_and_cost() {
    // The prompt budget is checked before any connection: a closed port is never tried.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let tight = Budget { max_prompt_tokens: 5, ..Budget::default() };
    let o = Ollama::new(&format!("http://127.0.0.1:{port}"), "qwen3:8b", false).unwrap().complete(&req(), &tight);
    assert!(matches!(&o, Outcome::OverBudget { usage: None, .. }), "{o:?}");
    // Output cut at the limit.
    let chat = json!({"message": {"content": "{\"proposals\": ["}, "done_reason": "length", "prompt_eval_count": 10, "eval_count": 50});
    let (addr, _) = fake(local_tags(), json!({"details": {"format": "gguf"}}), chat);
    let o = Ollama::new(&addr, "qwen3:8b", false)
        .unwrap()
        .complete(&req(), &Budget { max_output_tokens: 50, ..Budget::default() });
    assert!(matches!(&o, Outcome::OverBudget { usage: Some(u), .. } if u.output_tokens == 50), "{o:?}");
    // A priced backend exceeds a zero cost budget before it is called.
    struct Priced;
    impl Provider for Priced {
        fn backend(&self) -> &str {
            "priced"
        }
        fn model(&self) -> &str {
            "m"
        }
        fn endpoint(&self) -> Option<&str> {
            None
        }
        fn price_usd_micros_per_mtok(&self) -> (u64, u64) {
            (150_000, 600_000)
        }
        fn complete(&self, req: &Request, budget: &Budget) -> Outcome {
            precheck(self, req, budget).unwrap_or(Outcome::Unavailable { reason: "would call".into() })
        }
    }
    let o = Priced.complete(&req(), &Budget::default());
    assert!(matches!(&o, Outcome::OverBudget { reason, .. } if reason.contains("cost")), "{o:?}");
}

#[test]
fn the_scripted_stand_in_is_deterministic() {
    let s = Scripted::parse(
        &json!({"model": "fixture-script", "responses": [
            {"contains": "shop.orders", "text": "{\"proposals\": []}"},
            {"contains": "huge", "text": "x", "output_tokens": 99999}
        ]})
        .to_string(),
    )
    .unwrap();
    let a = s.complete(&req(), &Budget::default());
    assert_eq!(a, s.complete(&req(), &Budget::default()));
    assert!(matches!(&a, Outcome::Completed { usage, .. } if usage.estimated && usage.cost_usd_micros == 0));
    let other = Request { prompt: "tables: bank.accounts".into(), ..req() };
    assert!(matches!(s.complete(&other, &Budget::default()), Outcome::Unavailable { .. }));
    let huge = Request { prompt: "huge".into(), ..req() };
    assert!(matches!(s.complete(&huge, &Budget::default()), Outcome::OverBudget { .. }));
    // The request digest covers system, prompt and seed.
    assert_ne!(req().digest(), Request { seed: Some(8), ..req() }.digest());
}

fn conversation() -> Vec<J> {
    vec![
        json!({"role": "system", "content": "You process refund tasks."}),
        json!({"role": "user", "content": "{\"refunds\":[]}"}),
        json!({"role": "assistant", "content": null, "tool_calls": [{"id": "call_1", "type": "function",
            "function": {"name": "refund", "arguments": "{\"order_id\":\"o-1\",\"amount\":\"10.00\"}"}}]}),
        json!({"role": "tool", "tool_call_id": "call_1", "content": "{\"id\":\"re_1\"}"}),
    ]
}

fn tools() -> J {
    json!([{"type": "function", "function": {"name": "refund", "parameters": {"type": "object"}}}])
}

#[test]
fn a_tool_calling_turn_is_sent_natively_bounded_seeded_and_parsed() {
    let chat = json!({"message": {"role": "assistant", "content": "", "tool_calls": [
        {"function": {"name": "refund", "arguments": {"order_id": "o-1", "amount": "75.00"}}}]},
        "done_reason": "stop", "prompt_eval_count": 90, "eval_count": 20});
    let tags = json!({"models": [{"name": "qwen3:8b", "model": "qwen3:8b", "digest": "abc123",
        "details": {"format": "gguf"}}]});
    let (addr, seen) = fake(tags, json!({"details": {"format": "gguf"}}), chat);
    let m = Ollama::new(&addr, "qwen3:8b", false).unwrap();
    assert_eq!(m.revision().as_deref(), Some("sha256:abc123"));
    let budget = Budget {
        max_prompt_tokens: 4000,
        max_output_tokens: 500,
        timeout_ms: 20_000,
        max_cost_usd_micros: 0,
        max_total_tokens: None,
    };
    let o = m.chat(&conversation(), &tools(), Some(11), &budget);
    let Outcome::Completed { text, usage } = o else { panic!("{o:?}") };
    let a = parse_answer(&text).unwrap();
    assert_eq!(a.content, None);
    assert_eq!(
        a.tool_calls,
        vec![ToolCall { name: "refund".into(), arguments: json!({"order_id": "o-1", "amount": "75.00"}) }]
    );
    assert_eq!((usage.prompt_tokens, usage.output_tokens, usage.cost_usd_micros), (90, 20, 0));
    let sent = seen.lock().unwrap()[0].clone();
    assert_eq!((sent["think"].clone(), sent["keep_alive"].clone()), (json!(false), json!(0)));
    assert!(sent.get("format").is_none(), "tools and a JSON format are not combined");
    assert_eq!(sent["options"]["seed"], json!(11));
    assert_eq!(sent["options"]["temperature"], json!(0));
    assert_eq!(sent["tools"], tools());
    // History is converted to Ollama's shape: object arguments, a named tool result.
    assert_eq!(sent["messages"][2]["tool_calls"][0]["function"]["arguments"]["amount"], json!("10.00"));
    assert_eq!(sent["messages"][3]["tool_name"], json!("refund"));
}

#[test]
fn a_tool_calling_turn_keeps_every_refusal_and_budget() {
    let (addr, seen) = fake(local_tags(), json!({"details": {"format": "gguf"}}), json!({}));
    let budget = Budget::default();
    let o = Ollama::new(&addr, "sneaky:latest", false).unwrap().chat(&conversation(), &tools(), None, &budget);
    assert!(matches!(&o, Outcome::Refused { reason } if reason.contains("remote host")), "{o:?}");
    assert!(Ollama::new(&addr, "glm-5.1:cloud", false).is_err());
    let tiny = Budget { max_prompt_tokens: 10, ..Budget::default() };
    let o = Ollama::new(&addr, "qwen3:8b", false).unwrap().chat(&conversation(), &tools(), None, &tiny);
    assert!(matches!(&o, Outcome::OverBudget { reason, .. } if reason.contains("prompt")), "{o:?}");
    assert!(seen.lock().unwrap().is_empty(), "nothing was sent");
}

#[test]
fn the_scripted_stand_in_answers_a_conversation_and_answers_are_parsed_strictly() {
    let s = Scripted::parse(
        r#"{"model": "upgraded", "responses": [
        {"contains": "re_1", "text": "{\"content\": \"done\", \"tool_calls\": []}"},
        {"contains": "rr-1", "text": "{\"tool_calls\": [{\"name\": \"refund\", \"arguments\": \"{\\\"amount\\\":\\\"80.00\\\"}\"}]}"}]}"#,
    )
    .unwrap();
    let mut c = vec![json!({"role": "user", "content": "task rr-1"})];
    let o = s.chat(&c, &tools(), Some(1), &Budget::default());
    let Outcome::Completed { text, .. } = o else { panic!("{o:?}") };
    let a = parse_answer(&text).unwrap();
    assert_eq!(a.tool_calls[0].arguments, json!({"amount": "80.00"}), "string arguments are parsed");
    c.push(json!({"role": "tool", "content": "{\"id\":\"re_1\"}"}));
    let Outcome::Completed { text, .. } = s.chat(&c, &tools(), Some(1), &Budget::default()) else { panic!() };
    assert_eq!(parse_answer(&text).unwrap().content.as_deref(), Some("done"));
    assert!(s.revision().unwrap().starts_with("sha256:"));
    assert!(matches!(
        s.chat(&[json!({"role": "user", "content": "other"})], &tools(), None, &Budget::default()),
        Outcome::Unavailable { .. }
    ));
    assert!(parse_answer("[]").is_err());
    assert!(parse_answer(r#"{"tool_calls": [{"name": "x", "arguments": 3}]}"#).is_err());
    assert!(parse_answer(r#"{"tool_calls": [{"name": "", "arguments": {}}]}"#).is_err());
}

#[test]
fn request_digest_is_backward_compatible_when_optional_fields_are_none() {
    let base = req();
    let legacy = geo_contracts::Digest::of(
        json!({"system": base.system, "prompt": base.prompt, "seed": base.seed}).to_string().as_bytes(),
    )
    .to_string();
    assert_eq!(base.digest(), legacy, "None fields must not change legacy digest");

    let with_think = Request { allow_thinking: Some(false), ..base.clone() };
    assert_ne!(with_think.digest(), base.digest());

    let schema = schema::build_rule_proposal_schema(&schema::RuleProposalSchemaInput::from_discovered(
        [("stripe".into(), "create_refund".into())],
        [("shop.orders".into(), vec!["id".into(), "total".into()])],
        vec!["test/orders.test.ts".into()],
        vec![],
    ));
    let with_schema = Request { response_schema: Some(schema), ..base.clone() };
    assert_ne!(with_schema.digest(), base.digest());
    assert_ne!(with_schema.digest(), with_think.digest());
}

#[test]
fn ollama_wires_response_schema_as_format_and_allow_thinking_as_think() {
    let chat = json!({"message": {"role": "assistant", "content": "{\"proposals\": []}"}, "done_reason": "stop",
        "prompt_eval_count": 120, "eval_count": 10});
    let (addr, seen) = fake(local_tags(), json!({"details": {"format": "gguf"}}), chat);
    let schema = schema::build_rule_proposal_schema(&schema::RuleProposalSchemaInput::from_discovered(
        [("stripe".into(), "create_refund".into())],
        [("shop.orders".into(), vec!["id".into(), "total".into()])],
        vec!["test/orders.test.ts".into()],
        vec![],
    ));
    let r = Request { response_schema: Some(schema.clone()), allow_thinking: Some(false), ..req() };
    let o = Ollama::new(&addr, "qwen3:8b", false).unwrap().complete(&r, &Budget::default());
    assert!(matches!(o, Outcome::Completed { .. }), "{o:?}");
    let sent = seen.lock().unwrap()[0].clone();
    assert_eq!(sent["format"], schema);
    assert_eq!(sent["think"], json!(false));

    // Explicit allow_thinking: Some(true) forwards think: true.
    let r_think = Request { allow_thinking: Some(true), ..req() };
    let o2 = Ollama::new(&addr, "qwen3:8b", false).unwrap().complete(&r_think, &Budget::default());
    assert!(matches!(o2, Outcome::Completed { .. }), "{o2:?}");
    let sent2 = seen.lock().unwrap()[1].clone();
    assert_eq!(sent2["think"], json!(true));
    assert_eq!(sent2["format"], json!("json"));
}
