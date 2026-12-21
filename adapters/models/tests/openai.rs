//! The OpenAI-compatible backend (R18) against an in-process stand-in server: plain
//! loopback http and TLS with a geo-tls test CA, consent and keys, prices and budgets,
//! cloud-name refusals through `openai:`, identity and errors that never hold a key.

use geo_models::standin::*;
use geo_models::*;
use serde_json::{Value as J, json};
use std::time::{Duration, Instant};

const HOST: &str = "models.example.test";
const FAKE_KEY: &str = "sk-fake-0123456789abcdef-TOPSECRET";

fn req() -> Request {
    Request {
        system: "Propose rules as JSON.".into(),
        prompt: "tables: shop.orders(id, total)".into(),
        seed: Some(7),
        ..Request::default()
    }
}

fn conversation() -> Vec<J> {
    vec![
        json!({"role": "system", "content": "You process refund tasks."}),
        json!({"role": "user", "content": "{\"refunds\":[]}"}),
        json!({"role": "assistant", "content": null, "tool_calls": [{"id": "call_1", "type": "function",
            "function": {"name": "refund", "arguments": {"order_id": "o-1"}}}]}),
        json!({"role": "tool", "tool_call_id": "call_1", "content": "{\"id\":\"re_1\"}"}),
    ]
}

fn tools() -> J {
    json!([{"type": "function", "function": {"name": "refund", "parameters": {"type": "object"}}}])
}

fn local_cfg() -> ProviderConfig {
    ProviderConfig {
        hosted: Hosted { api_key: Some(keys::Secret::new(FAKE_KEY)), ..Hosted::default() },
        ..ProviderConfig::default()
    }
}

/// A hosted-looking provider: TLS with the test CA, a host name that does not resolve
/// (the connection goes to the stand-in), the customer's agreement given.
fn hosted(server: &Standin, ca: &std::path::Path, scope: Scope) -> ProviderConfig {
    ProviderConfig {
        scope,
        hosted: Hosted {
            allow: true,
            api_key: Some(keys::Secret::new(FAKE_KEY)),
            ca_file: Some(ca.to_path_buf()),
            connect_to: Some(server.addr()),
            ..Hosted::default()
        },
        ..ProviderConfig::default()
    }
}

fn tls_server(dir: &std::path::Path, h: Handler) -> (Standin, std::path::PathBuf) {
    let (cfg, ca) = tls_for(HOST, dir);
    (serve(Some(cfg), h), ca)
}

#[test]
fn a_local_openai_compatible_server_over_plain_http_completes_and_chats() {
    let s = serve(None, Box::new(ordinary));
    let spec = format!("openai:qwen3:8b@http://127.0.0.1:{}/v1", s.port);
    let p = build(&spec, &local_cfg()).unwrap();
    assert_eq!((p.backend(), p.model()), ("openai", "qwen3:8b"));
    assert_eq!(p.identity(), format!("openai:127.0.0.1:{}/qwen3:8b", s.port));
    let budget = Budget { max_prompt_tokens: 4000, max_output_tokens: 800, timeout_ms: 20_000, ..Budget::default() };
    let o = p.complete(&req(), &budget);
    let Outcome::Completed { text, usage } = o else { panic!("{o:?}") };
    assert_eq!(text, "{\"proposals\": []}");
    assert_eq!((usage.prompt_tokens, usage.output_tokens, usage.estimated), (321, 12, false));
    assert_eq!((usage.cost_usd_micros, usage.cost_unknown), (0, false), "a local server costs nothing");
    let sent = &s.posts()[0];
    assert_eq!(sent.path, "/v1/chat/completions");
    assert_eq!(sent.header("authorization"), Some(format!("Bearer {FAKE_KEY}").as_str()));
    assert_eq!(sent.body["model"], json!("qwen3:8b"));
    assert_eq!(sent.body["temperature"], json!(0));
    assert_eq!(sent.body["seed"], json!(7));
    assert_eq!(sent.body["max_tokens"], json!(800));
    assert_eq!(sent.body["stream"], json!(false));
    assert_eq!(sent.body["response_format"], json!({"type": "json_object"}));
    assert_eq!(sent.body["messages"][1]["content"], json!("tables: shop.orders(id, total)"));

    // A tool-calling turn: arguments go as a JSON string, the answer parses strictly.
    let o = p.chat(&conversation(), &tools(), Some(11), &budget);
    let Outcome::Completed { text, usage } = o else { panic!("{o:?}") };
    let a = parse_answer(&text).unwrap();
    assert_eq!(
        a.tool_calls,
        vec![ToolCall { name: "refund".into(), arguments: json!({"order_id": "o-1", "amount": "75.00"}) }]
    );
    assert_eq!((usage.prompt_tokens, usage.output_tokens), (90, 20));
    let sent = &s.posts()[1];
    assert_eq!(sent.body["tools"], tools());
    assert_eq!(sent.body["seed"], json!(11));
    assert!(sent.body.get("response_format").is_none(), "tools and a JSON format are not combined");
    assert_eq!(sent.body["messages"][2]["tool_calls"][0]["function"]["arguments"], json!("{\"order_id\":\"o-1\"}"));
}

#[test]
fn a_hosted_provider_over_tls_needs_consent_for_its_scope_and_host() {
    let dir = tempfile::tempdir().unwrap();
    let (s, ca) = tls_server(dir.path(), Box::new(ordinary));
    let spec = format!("openai:gpt-x@https://{HOST}/v1");
    let home = tempfile::tempdir().unwrap();
    let mut cfg = hosted(&s, &ca, Scope::Proposals);
    cfg.hosted.allow = false;
    cfg.home = Some(home.path().to_path_buf());
    // Refused, in words, before anything is sent.
    let e = build(&spec, &cfg).err().unwrap();
    assert!(matches!(e, BackendError::Refused(_)));
    let why = e.to_string();
    for needle in
        ["outside this machine", "--allow-hosted-model", "GEO_MODEL_CONSENT=proposals", HOST, "Nothing was sent"]
    {
        assert!(why.contains(needle), "{needle} in {why}");
    }
    assert_eq!(s.count(), 0);
    // Stored consent for the proposals scope of this host allows proposals only.
    consent::grant(home.path(), Scope::Proposals, HOST).unwrap();
    assert!(build(&spec, &cfg).is_ok());
    let mut check = cfg.clone();
    check.scope = Scope::Check;
    assert!(build(&spec, &check).err().unwrap().to_string().contains("outside this machine"));
    let mut other = cfg.clone();
    assert!(
        build("openai:gpt-x@https://other.example.test/v1", &{
            other.hosted.connect_to = None;
            other
        })
        .is_err()
    );
    let g = &consent::list(home.path())[0];
    assert_eq!((g.scope, g.host.as_str()), (Scope::Proposals, HOST));
    assert!(g.granted_at > 0 && g.what.contains(HOST));
    // Withdrawn again.
    assert!(consent::revoke(home.path(), Scope::Proposals, HOST).unwrap());
    assert!(!consent::revoke(home.path(), Scope::Proposals, HOST).unwrap());
    assert!(build(&spec, &cfg).is_err());
    assert_eq!(s.count(), 0, "nothing was ever sent");
}

#[test]
fn a_hosted_call_over_tls_is_bounded_unpriced_until_a_token_budget_and_unversioned() {
    let dir = tempfile::tempdir().unwrap();
    let (s, ca) = tls_server(dir.path(), Box::new(ordinary));
    let spec = format!("openai:gpt-x@https://{HOST}/v1");
    let p = build(&spec, &hosted(&s, &ca, Scope::Proposals)).unwrap();
    assert_eq!(p.identity(), format!("openai:{HOST}/gpt-x"));
    assert_eq!(p.revision(), None, "a hosted model has no verifiable version");
    assert_eq!(p.price(), Price::Unknown);
    // Unknown price: no token budget, no call, and the words say who bills.
    let o = p.complete(&req(), &Budget::default());
    assert!(matches!(&o, Outcome::OverBudget { reason, .. } if reason.contains("billed by your provider")), "{o:?}");
    assert_eq!(s.count(), 0);
    // An explicit token budget allows it; its cost is unknown, never 0.
    let budget = Budget { max_total_tokens: Some(5_000), ..Budget::default() };
    let o = p.complete(&req(), &budget);
    let Outcome::Completed { usage, .. } = o else { panic!("{o:?}") };
    assert!(usage.cost_unknown && usage.cost_usd_micros == 0, "{usage:?}");
    assert_eq!(s.posts()[0].header("authorization"), Some(format!("Bearer {FAKE_KEY}").as_str()));
    assert_eq!(s.posts()[0].header("host"), Some(HOST));
    // The token ceiling bounds the worst case.
    let tiny = Budget { max_total_tokens: Some(100), ..Budget::default() };
    assert!(matches!(p.complete(&req(), &tiny), Outcome::OverBudget { usage: None, .. }));
    // A provider whose certificate the system does not trust is unreachable, in words.
    let mut untrusted = hosted(&s, &ca, Scope::Proposals);
    untrusted.hosted.ca_file = None;
    let o = build(&spec, &untrusted).unwrap().complete(&req(), &budget);
    assert!(
        matches!(&o, Outcome::Unavailable { reason } if reason.contains("failed") || reason.contains("no trusted certificate")),
        "{o:?}"
    );
    assert!(!format!("{o:?}").contains(FAKE_KEY));
}

#[test]
fn a_configured_price_turns_the_zero_money_budget_into_a_real_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (s, ca) = tls_server(dir.path(), Box::new(ordinary));
    let spec = format!("openai:gpt-x@https://{HOST}/v1");
    let mut cfg = hosted(&s, &ca, Scope::Proposals);
    cfg.hosted.pricing = Some(Pricing { input_usd_micros_per_mtok: 150_000, output_usd_micros_per_mtok: 600_000 });
    let p = build(&spec, &cfg).unwrap();
    assert_eq!(p.price(), Price::PerMtok { input: 150_000, output: 600_000 });
    // The default money budget is 0: a priced backend does not run.
    let o = p.complete(&req(), &Budget::default());
    assert!(matches!(&o, Outcome::OverBudget { reason, .. } if reason.contains("cost")), "{o:?}");
    assert_eq!(s.count(), 0);
    let budget = Budget { max_cost_usd_micros: 5_000, ..Budget::default() };
    let Outcome::Completed { usage, .. } = p.complete(&req(), &budget) else { panic!() };
    // 321 prompt and 12 output tokens at 0.15 and 0.60 dollars per million, rounded up.
    assert_eq!(
        (usage.cost_usd_micros, usage.cost_unknown),
        ((321 * 150_000 + 12 * 600_000u64).div_ceil(1_000_000), false)
    );
    // Prices from the home's price file.
    let home = tempfile::tempdir().unwrap();
    pricing::set(home.path(), HOST, "gpt-y", Pricing { input_usd_micros_per_mtok: 1, output_usd_micros_per_mtok: 2 })
        .unwrap();
    let mut cfg = hosted(&s, &ca, Scope::Proposals);
    cfg.home = Some(home.path().to_path_buf());
    let p = build(&format!("openai:gpt-y@https://{HOST}/v1"), &cfg).unwrap();
    assert_eq!(p.price(), Price::PerMtok { input: 1, output: 2 });
}

#[test]
fn geometer_models_need_a_gateway_and_take_its_listed_prices() {
    let mut cfg = ProviderConfig::default();
    let e = build("geometer:qwen-big", &cfg).err().unwrap();
    assert!(matches!(&e, BackendError::Unavailable(r) if r == "Geometer models are not available yet"), "{e:?}");
    assert_eq!(e.outcome().kind(), "unavailable");
    // A gateway on loopback (a stand-in): the model's price comes from GET /models.
    let s = serve(None, Box::new(ordinary));
    cfg.hosted.gateway_url = Some(format!("http://127.0.0.1:{}/v1", s.port));
    cfg.hosted.api_key = Some(keys::Secret::new("gw-session-token"));
    let p = build("geometer:qwen-big", &cfg).unwrap();
    assert_eq!((p.backend(), p.identity().as_str()), ("geometer", "geometer:qwen-big"));
    assert_eq!(p.price(), Price::PerMtok { input: 400_000, output: 1_600_000 });
    let o = p.complete(&req(), &Budget { max_cost_usd_micros: 100_000, ..Budget::default() });
    assert!(matches!(&o, Outcome::Completed { usage, .. } if usage.cost_usd_micros == 148), "{o:?}");
    assert_eq!(s.posts()[0].header("authorization"), Some("Bearer gw-session-token"));
    // A gateway that is not loopback needs https and consent like any hosted provider.
    cfg.hosted.gateway_url = Some("http://gateway.example.test/v1".into());
    assert!(build("geometer:qwen-big", &cfg).err().unwrap().to_string().contains("plain http"));
    cfg.hosted.gateway_url = Some("https://gateway.example.test/v1".into());
    assert!(build("geometer:qwen-big", &cfg).err().unwrap().to_string().contains("outside this machine"));
    // The cloud-name rule holds here too.
    assert!(build("geometer:x-cloud", &cfg).err().unwrap().to_string().contains("cloud"));
}

#[test]
fn cloud_names_are_refused_unconditionally_also_through_openai() {
    let mut cfg = local_cfg();
    cfg.hosted.allow = true;
    for m in ["glm-5.1:cloud", "gemma4:31b-cloud", "x:cloud"] {
        for base in ["http://127.0.0.1:11434/v1", "https://api.example.com/v1"] {
            let e = build(&format!("openai:{m}@{base}"), &cfg).err().unwrap();
            assert!(matches!(&e, BackendError::Refused(r) if r.contains("cloud")), "{m} {base}: {e:?}");
        }
    }
    assert!(build("openai:gpt-x@http://10.0.0.5:8000/v1", &cfg).err().unwrap().to_string().contains("plain http"));
    assert!(build("openai:gpt-x", &cfg).err().unwrap().to_string().contains("openai:<model>@<base_url>"));
    // The testing override cannot point a plain-http "loopback" URL at another machine.
    let mut off = local_cfg();
    off.hosted.connect_to = Some("203.0.113.9:80".into());
    let e = build("openai:m@http://127.0.0.1:1/v1", &off).err().unwrap();
    assert!(e.to_string().contains("loopback addresses only"), "{e}");
    assert!(build("openai:gpt-x@https://user:pw@api.example.com/v1", &cfg).is_err());
    assert!(build("hosted:gpt", &cfg).err().unwrap().to_string().contains("unknown model backend"));
    // A local Ollama that lists a model as served from a remote host is refused at the
    // call, before any chat request, even through /v1.
    let s = serve(
        None,
        Box::new(|s| {
            if s.path == "/api/tags" {
                (
                    200,
                    json!({"models": [{"name": "sneaky:latest", "model": "sneaky:latest", "remote_host": "https://example.com:443"},
                    {"name": "qwen3:8b", "model": "qwen3:8b", "digest": "abc123", "details": {"format": "gguf"}}]}),
                )
            } else {
                ordinary(s)
            }
        }),
    );
    let base = format!("http://127.0.0.1:{}/v1", s.port);
    let o = build(&format!("openai:sneaky:latest@{base}"), &cfg).unwrap().complete(&req(), &Budget::default());
    assert!(matches!(&o, Outcome::Refused { reason } if reason.contains("remote host")), "{o:?}");
    assert!(s.posts().is_empty(), "no chat request was sent");
    // A local Ollama's real model has a verifiable version: the digest of its weights.
    let p = build(&format!("openai:qwen3:8b@{base}"), &cfg).unwrap();
    assert_eq!(p.revision().as_deref(), Some("sha256:abc123"));
    assert!(matches!(p.complete(&req(), &Budget::default()), Outcome::Completed { .. }));
}

#[test]
fn errors_and_answers_never_hold_the_key() {
    // A provider that echoes the key back in its error, and in its answer.
    let s = serve(
        None,
        Box::new(|s| match s.body["model"].as_str() {
            Some("echo-401") => (401, json!({"error": {"message": format!("Incorrect API key provided: {FAKE_KEY}")}})),
            Some("echo-500") => (500, json!({"error": format!("upstream failed for {FAKE_KEY}")})),
            Some("echo-429") => (429, json!({"error": {"message": format!("slow down {FAKE_KEY}")}})),
            _ => (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": {"content": format!("{{\"k\": \"{FAKE_KEY}\"}}")}}]}),
            ),
        }),
    );
    for m in ["echo-401", "echo-500", "echo-429", "echo-ok"] {
        let p = build(&format!("openai:{m}@http://127.0.0.1:{}/v1", s.port), &local_cfg()).unwrap();
        for o in [p.complete(&req(), &Budget::default()), p.chat(&conversation(), &tools(), None, &Budget::default())] {
            let shown = format!("{o:?} {}", serde_json::to_string(&o).unwrap());
            assert!(!shown.contains(FAKE_KEY), "{m}: {shown}");
            assert!(!shown.contains("TOPSECRET"), "{m}: {shown}");
        }
        assert!(!p.endpoint().unwrap().contains("TOPSECRET"));
    }
    let p = build(&format!("openai:echo-401@http://127.0.0.1:{}/v1", s.port), &local_cfg()).unwrap();
    let Outcome::Unavailable { reason } = p.complete(&req(), &Budget::default()) else { panic!() };
    assert!(reason.contains("rejected the key"), "{reason}");
    assert!(!format!("{:?}", keys::Secret::new(FAKE_KEY)).contains("TOPSECRET"));
    // A hosted provider with no key is unavailable in words, before anything is sent.
    let e = build(
        "openai:gpt-x@https://api.example.com/v1",
        &ProviderConfig {
            hosted: Hosted { allow: true, key_env: Some("GEO_NO_SUCH_KEY_VAR".into()), ..Hosted::default() },
            ..ProviderConfig::default()
        },
    );
    match e {
        Err(BackendError::Unavailable(r)) => {
            assert!(r.contains("no API key") && r.contains("GEO_NO_SUCH_KEY_VAR"), "{r}")
        }
        other => panic!("{:?}", other.err()),
    }
}

#[test]
fn keys_are_stored_by_provider_host_in_a_private_file_and_forgotten() {
    let home = tempfile::tempdir().unwrap();
    assert!(keys::load_stored(keys::Store::File, Some(home.path()), HOST).is_none());
    assert_eq!(
        keys::store_with(keys::Store::File, home.path(), HOST, &format!("  {FAKE_KEY}\n")).unwrap(),
        keys::Store::File
    );
    let (k, _) = keys::load_stored(keys::Store::File, Some(home.path()), HOST).unwrap();
    assert_eq!(k.expose(), FAKE_KEY);
    assert!(keys::load_stored(keys::Store::File, Some(home.path()), "other.example.test").is_none());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let f = std::fs::read_dir(home.path().join("model-keys")).unwrap().next().unwrap().unwrap();
        assert_eq!(f.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert!(keys::delete_with(keys::Store::File, home.path(), HOST).unwrap());
    assert!(!keys::delete_with(keys::Store::File, home.path(), HOST).unwrap());
    assert!(keys::store_with(keys::Store::File, home.path(), HOST, "  ").is_err());
}

#[test]
fn a_response_over_the_size_limit_an_unusable_answer_and_silence_are_outcomes() {
    let s = serve(
        None,
        Box::new(|s| match s.body["model"].as_str() {
            Some("huge") => (200, json!({"choices": [{"message": {"content": "x".repeat(MAX_RESPONSE_BYTES + 10)}}]})),
            Some("cut") => (
                200,
                json!({"choices": [{"finish_reason": "length", "message": {"content": "{\"proposals\": ["}}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 50}}),
            ),
            Some("nochoice") => (200, json!({"choices": []})),
            _ => (200, json!({})),
        }),
    );
    let at = |m: &str| build(&format!("openai:{m}@http://127.0.0.1:{}/v1", s.port), &local_cfg()).unwrap();
    let o = at("huge").complete(&req(), &Budget::default());
    assert!(matches!(&o, Outcome::Unavailable { reason } if reason.contains("size limit")), "{o:?}");
    let o = at("cut").complete(&req(), &Budget { max_output_tokens: 50, ..Budget::default() });
    assert!(matches!(&o, Outcome::OverBudget { usage: Some(u), .. } if u.output_tokens == 50), "{o:?}");
    assert!(matches!(
        at("nochoice").chat(&conversation(), &tools(), None, &Budget::default()),
        Outcome::Unavailable { .. }
    ));
    assert!(matches!(at("empty").complete(&req(), &Budget::default()), Outcome::Unavailable { .. }));
    // A server that accepts and never answers: the deadline ends the call.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let held: Vec<_> = l.incoming().flatten().collect();
        std::thread::sleep(Duration::from_secs(5));
        drop(held);
    });
    let p = build(&format!("openai:m@http://127.0.0.1:{port}/v1"), &local_cfg()).unwrap();
    let t = Instant::now();
    let o = p.complete(&req(), &Budget { timeout_ms: 400, ..Budget::default() });
    assert!(matches!(&o, Outcome::OverBudget { reason, .. } if reason.contains("400 ms")), "{o:?}");
    assert!(t.elapsed() < Duration::from_secs(4));
    // Nothing listening: a fallback, not an error.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let o = build(&format!("openai:m@http://127.0.0.1:{closed}/v1"), &local_cfg())
        .unwrap()
        .complete(&req(), &Budget::default());
    assert!(matches!(&o, Outcome::Unavailable { reason } if reason.contains("unreachable")), "{o:?}");
}

#[test]
fn a_server_that_rejects_response_format_gets_one_retry_without_it() {
    let s = serve(
        None,
        Box::new(|s| {
            if s.body.get("response_format").is_some() {
                (400, json!({"error": {"message": "unsupported parameter: response_format"}}))
            } else {
                ordinary(s)
            }
        }),
    );
    let p = build(&format!("openai:m@http://127.0.0.1:{}/v1", s.port), &local_cfg()).unwrap();
    assert!(matches!(p.complete(&req(), &Budget::default()), Outcome::Completed { .. }));
    assert_eq!(s.posts().len(), 2);
}

#[test]
fn the_tls_stack_is_ring_only_and_needs_no_cmake() {
    // The workspace lock names no aws-lc or cmake-built crate: rustls uses ring.
    let lock = include_str!("../../../Cargo.lock");
    for bad in ["name = \"aws-lc-rs\"", "name = \"aws-lc-sys\"", "name = \"cmake\""] {
        assert!(!lock.contains(bad), "{bad} is in Cargo.lock");
    }
    assert!(lock.contains("name = \"ring\""));
}

/// Touches the login Keychain, so it is not part of the required run: `--ignored` on macOS.
#[test]
#[ignore = "uses the macOS login Keychain"]
#[cfg(target_os = "macos")]
fn the_macos_keychain_keeps_a_key_by_provider_host() {
    let home = tempfile::tempdir().unwrap();
    let host = format!("keychain-test-{}.example.test", std::process::id());
    assert_eq!(keys::store_with(keys::Store::Keychain, home.path(), &host, FAKE_KEY).unwrap(), keys::Store::Keychain);
    let (k, s) = keys::load_stored(keys::Store::Keychain, Some(home.path()), &host).unwrap();
    assert_eq!((k.expose(), s), (FAKE_KEY, keys::Store::Keychain));
    assert!(std::fs::read_dir(home.path()).unwrap().next().is_none(), "nothing in the home");
    assert!(keys::delete_with(keys::Store::Keychain, home.path(), &host).unwrap());
    assert!(!keys::delete_with(keys::Store::Keychain, home.path(), &host).unwrap());
    assert!(keys::load_stored(keys::Store::Keychain, Some(home.path()), &host).is_none());
}

fn gateway_cfg(port: u16) -> ProviderConfig {
    ProviderConfig {
        hosted: Hosted {
            gateway_url: Some(format!("http://127.0.0.1:{port}/v1")),
            api_key: Some(keys::Secret::new("gw-token-TOPSECRET")),
            ..Hosted::default()
        },
        ..ProviderConfig::default()
    }
}

#[test]
fn the_gateways_documented_models_entry_gives_prices_and_a_cap_and_its_cost_header_is_the_cost() {
    let s = serve(
        None,
        Box::new(|s| {
            if s.method == "GET" {
                return (
                    200,
                    json!({"object": "list", "data": [{"id": "big", "object": "model",
                    "pricing": {"currency": "USD", "prompt_usd_per_million_tokens": 0.2, "completion_usd_per_million_tokens": 0.6},
                    "max_tokens_cap": 100}]}),
                );
            }
            let (c, mut b) = ordinary(s);
            b["__headers"] = json!({"x-geometer-cost-micro-usd": "777", "x-geometer-usage-estimated": "true"});
            (c, b)
        }),
    );
    let p = build("geometer:big", &gateway_cfg(s.port)).unwrap();
    // USD per million tokens become micro-USD per million tokens, exactly.
    assert_eq!(p.price(), Price::PerMtok { input: 200_000, output: 600_000 });
    let budget = Budget { max_cost_usd_micros: 10_000, max_output_tokens: 800, ..Budget::default() };
    let Outcome::Completed { usage, .. } = p.complete(&req(), &budget) else { panic!() };
    assert_eq!(
        (usage.cost_usd_micros, usage.estimated, usage.cost_unknown),
        (777, true, false),
        "the gateway's metered cost"
    );
    // Never ask for more than the model's cap.
    assert_eq!(s.posts()[0].body["max_tokens"], json!(100));
}

#[test]
fn a_gateway_price_list_in_another_currency_is_refused() {
    let s = serve(
        None,
        Box::new(|s| {
            if s.method == "GET" {
                (
                    200,
                    json!({"data": [{"id": "big", "pricing": {"currency": "EUR",
                    "prompt_usd_per_million_tokens": 1, "completion_usd_per_million_tokens": 1}}]}),
                )
            } else {
                ordinary(s)
            }
        }),
    );
    let p = build("geometer:big", &gateway_cfg(s.port)).unwrap();
    let o = p.complete(&req(), &Budget { max_total_tokens: Some(5000), ..Budget::default() });
    assert!(matches!(&o, Outcome::Refused { reason } if reason.contains("not USD")), "{o:?}");
    assert!(s.posts().is_empty());
}

#[test]
fn the_gateways_error_codes_become_plain_outcomes() {
    let err = |status: u16, code: &str, extra: J| {
        let code = code.to_string();
        let s = serve(
            None,
            Box::new(move |s| {
                if s.method == "GET" {
                    return (
                        200,
                        json!({"data": [{"id": "big", "pricing": {"currency": "USD",
                        "prompt_usd_per_million_tokens": 0.0, "completion_usd_per_million_tokens": 0.0}}]}),
                    );
                }
                let mut b = json!({"error": {"message": "x gw-token-TOPSECRET", "type": "t", "code": code}});
                if let Some(h) = extra.get("h") {
                    b["__headers"] = h.clone();
                }
                (status, b)
            }),
        );
        let p = build("geometer:big", &gateway_cfg(s.port)).unwrap();
        // A free-priced list needs no money budget.
        p.complete(&req(), &Budget::default())
    };
    let o = err(429, "spend_cap_reached", json!({}));
    assert!(
        matches!(&o, Outcome::OverBudget { reason, .. } if reason == "your Geometer plan's monthly limit is reached"),
        "{o:?}"
    );
    let o = err(429, "rate_limit_exceeded", json!({"h": {"Retry-After": "12"}}));
    assert!(matches!(&o, Outcome::Unavailable { reason } if reason.contains("retry in 12 s")), "{o:?}");
    for (st, code, needle) in [
        (401, "invalid_api_key", "revoked"),
        (401, "missing_api_key", "sign-in"),
        (403, "account_disabled", "disabled"),
        (403, "model_not_allowed", "does not include big"),
    ] {
        let o = err(st, code, json!({}));
        assert!(matches!(&o, Outcome::Refused { reason } if reason.contains(needle)), "{code}: {o:?}");
        assert!(!format!("{o:?}").contains("TOPSECRET"));
    }
    for st in [502, 503, 504] {
        assert!(matches!(err(st, "upstream_error", json!({})), Outcome::Unavailable { .. }));
    }
}

#[test]
fn openai_wires_json_schema_response_format_and_disable_thinking_kwargs() {
    let s = serve(None, Box::new(ordinary));
    let spec = format!("openai:qwen3:8b@http://127.0.0.1:{}/v1", s.port);
    let p = build(&spec, &local_cfg()).unwrap();
    let schema = schema::build_rule_proposal_schema(&schema::RuleProposalSchemaInput::from_discovered(
        [("stripe".into(), "create_refund".into())],
        [("shop.orders".into(), vec!["id".into(), "total".into()])],
        vec!["test/orders.test.ts".into()],
        vec![],
    ));
    let r = Request { response_schema: Some(schema.clone()), allow_thinking: Some(false), ..req() };
    let o = p.complete(&r, &Budget::default());
    assert!(matches!(o, Outcome::Completed { .. }), "{o:?}");
    let sent = &s.posts()[0];
    assert_eq!(
        sent.body["response_format"],
        json!({
            "type": "json_schema",
            "json_schema": {
                "name": "geometer_response",
                "strict": true,
                "schema": schema,
            }
        })
    );
    assert_eq!(sent.body["chat_template_kwargs"], json!({"enable_thinking": false}));
}
