//! The model provider boundary for optional proposal assistance (plan R8b, R18,
//! architecture §12). A [`Provider`] turns one bounded [`Request`] into an
//! [`Outcome`] under a [`Budget`]; it never decides whether anything is true. No model
//! is ever required: every caller falls back to deterministic sources.
//!
//! # Backends (`backend spec`, see [`build`])
//! - `scripted`: a deterministic stand-in (not a language model) answering from a
//!   script; used by required cases and as the replay of persisted outputs.
//! - `ollama:<model>`: a local Ollama server (open-weight models such as `qwen3:8b`)
//!   over plain HTTP on loopback, with Ollama's own checks that the weights are local.
//! - `openai:<model>@<base_url>`: any OpenAI-compatible chat-completions API: the
//!   customer's own (`openai:gpt-x@https://api.example.com/v1`) or a local server's
//!   (`openai:qwen3:8b@http://127.0.0.1:11434/v1`). `https` uses rustls (ring) and the
//!   system trust roots; plain `http` only on loopback.
//! - `geometer:<model>`: Geometer's paid gateway (an OpenAI-compatible API we run). The
//!   base URL comes from [`Hosted::gateway_url`] or `GEO_MODEL_GATEWAY_URL`; there is no
//!   default, and without it the outcome is `unavailable` ("Geometer models are not
//!   available yet").
//!
//! # API note for callers (R18 streams)
//! - Build a provider with [`build`]`(spec, &`[`ProviderConfig`]`)`; an `Err` is a
//!   [`BackendError`] (refused or unavailable, in plain words) and becomes an
//!   [`Outcome`] with [`BackendError::outcome`]. [`backend`] is the older form with no
//!   home (so no stored consent or key).
//! - Consent ([`consent`]): [`consent::grant`], [`consent::revoke`], [`consent::list`],
//!   [`consent::check`] per [`consent::Scope`] (`Proposals`, `Check`) and provider host,
//!   stored in `<home>/model-consent.json`; per run `Hosted::allow`
//!   (`--allow-hosted-model`) or `GEO_MODEL_CONSENT=proposals,check`. Loopback servers
//!   need none; any other host does, for every call.
//! - Keys ([`keys`]): [`keys::store`], [`keys::load`], [`keys::delete`],
//!   [`keys::source`] by provider host: macOS Keychain, else a 0600 file in the home;
//!   env `GEO_MODEL_API_KEY` or `Hosted::key_env` for CI. A key never reaches a tape, a
//!   record, a log or an error message.
//! - Prices ([`Pricing`], [`pricing`]): USD micros per million tokens per direction,
//!   from [`Hosted::pricing`], `GEO_MODEL_PRICING=<in>,<out>`, `<home>/model-pricing.json`
//!   or the gateway's `GET /models` (`data[].pricing`, `max_tokens_cap`: the contract is
//!   Explanation section 32; the gateway's `x-geometer-cost-micro-usd` header is the call's cost). No price means
//!   [`Price::Unknown`]: the call needs [`Budget::max_total_tokens`], and its cost is
//!   reported as unknown (`Usage::cost_unknown`), never as 0. The default money budget
//!   is 0, so a priced backend does not run until a budget is set.
//! - Identity: [`Provider::identity`] is what a `ModelPin.model` records
//!   (`openai:<host>/<model>`); [`Provider::revision`] is `None` for a hosted model.
//!
//! Refusals (checked before anything is sent): model names ending in `:cloud` or
//! `-cloud` through every backend, unconditionally; any model Ollama lists with a
//! `remote_host` or `remote_model` (also behind `/v1`), or whose weights are not a local
//! file; hosted hosts without consent; plain `http` off loopback; Ollama endpoints that
//! are not loopback unless the caller passes `allow_remote_endpoint`. When the model
//! metadata cannot be read the Ollama call is not made (fail closed).
//!
//! Every failure is an [`Outcome`] value, never a panic or an error that stops the
//! caller. Budgets bound the estimated prompt tokens (before the call), output tokens,
//! wall time (a deadline on every socket read and write) and cost.
//!
//! Design ported from the workbench model boundary (provenance/ports/
//! workbench-model-boundary.json): a provider trait with a typed decline instead of
//! errors, bounded requests and responses, and per-call provenance.

pub mod consent;
pub mod http;
pub mod keys;
pub mod ledger;
mod openai;
pub mod pricing;
pub mod providers;
pub mod schema;
#[cfg(feature = "standin")]
pub mod standin;

pub use consent::Scope;
pub use ledger::{BenchmarkEntry, ModelPerformanceSummary, TrackedProvider};
pub use openai::OpenAi;
pub use pricing::{Price, Pricing};
pub use providers::{Anthropic, Bedrock, ProviderCatalogEntry, ProviderProbe};

use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Largest response body read from a provider.
pub const MAX_RESPONSE_BYTES: usize = 1 << 20;

/// One bounded request: already assembled, already bounded prompt text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Request {
    pub system: String,
    pub prompt: String,
    pub seed: Option<u64>,
    /// Optional JSON Schema constraining the model's structured output (e.g. Ollama
    /// GBNF `format` or OpenAI/vLLM `response_format: json_schema`).
    pub response_schema: Option<serde_json::Value>,
    /// Optional thinking-token control. `Some(false)` suppresses reasoning/thinking
    /// tokens on backends that support it (`think: false` on Ollama,
    /// `chat_template_kwargs.enable_thinking: false` on OpenAI/vLLM).
    pub allow_thinking: Option<bool>,
}

impl Request {
    /// Digest of what is sent (system, prompt, seed, plus optional response_schema and
    /// allow_thinking when set): the key persisted outputs are stored and replayed under.
    ///
    /// Backward compatibility: `response_schema` and `allow_thinking` are omitted from
    /// the canonical JSON object when `None` so pre-existing `Request` values retain
    /// their exact byte-identical digests.
    pub fn digest(&self) -> String {
        let mut v = json!({"system": self.system, "prompt": self.prompt, "seed": self.seed});
        if let Some(obj) = v.as_object_mut() {
            if let Some(schema) = &self.response_schema {
                obj.insert("response_schema".into(), schema.clone());
            }
            if let Some(allow_thinking) = self.allow_thinking {
                obj.insert("allow_thinking".into(), json!(allow_thinking));
            }
        }
        geo_contracts::Digest::of(v.to_string().as_bytes()).to_string()
    }
}

/// Explicit limits for one call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Budget {
    /// Estimated prompt tokens (characters / 4), checked before any call.
    pub max_prompt_tokens: u32,
    pub max_output_tokens: u32,
    /// Wall time for the whole call, in milliseconds.
    pub timeout_ms: u64,
    /// Cost ceiling in millionths of a US dollar (0: only free, local backends).
    pub max_cost_usd_micros: u64,
    /// Ceiling on prompt plus output tokens of one call. Required when the backend's
    /// price is unknown (the money budget cannot bound what the provider bills).
    #[serde(default)]
    pub max_total_tokens: Option<u32>,
}

impl Default for Budget {
    fn default() -> Budget {
        Budget {
            max_prompt_tokens: 12_000,
            max_output_tokens: 1_500,
            timeout_ms: 300_000,
            max_cost_usd_micros: 0,
            max_total_tokens: None,
        }
    }
}

/// Tokens, time and cost of one call.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: u32,
    pub output_tokens: u32,
    /// Counts are estimates (characters / 4), not the provider's.
    pub estimated: bool,
    pub wall_ms: u64,
    pub cost_usd_micros: u64,
    /// The provider's price is not known here: `cost_usd_micros` is 0 only because
    /// nothing could be computed, and the call is billed by the provider.
    #[serde(default)]
    pub cost_unknown: bool,
}

/// What one call produced.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Completed {
        text: String,
        usage: Usage,
    },
    /// The provider could not be reached or answered unusably.
    Unavailable {
        reason: String,
    },
    /// Refused before sending (hosted or cloud model, remote endpoint).
    Refused {
        reason: String,
    },
    /// A budget was exceeded: before the call (prompt, cost) or by the
    /// answer (output cut at the token limit, time out).
    OverBudget {
        reason: String,
        usage: Option<Usage>,
    },
}

impl Outcome {
    pub fn kind(&self) -> &'static str {
        match self {
            Outcome::Completed { .. } => "completed",
            Outcome::Unavailable { .. } => "unavailable",
            Outcome::Refused { .. } => "refused",
            Outcome::OverBudget { .. } => "over_budget",
        }
    }
}

/// A model backend behind the boundary.
pub trait Provider {
    /// Backend name (`scripted`, `ollama`).
    fn backend(&self) -> &str;
    /// Model identity as the backend names it.
    fn model(&self) -> &str;
    /// Where requests go, when anywhere.
    fn endpoint(&self) -> Option<&str>;
    /// Cost per million prompt and output tokens, in millionths of a dollar.
    fn price_usd_micros_per_mtok(&self) -> (u64, u64) {
        (0, 0)
    }
    /// What a call costs: free, priced, or not known (billed by the provider).
    fn price(&self) -> Price {
        match self.price_usd_micros_per_mtok() {
            (0, 0) => Price::Free,
            (input, output) => Price::PerMtok { input, output },
        }
    }
    /// What a `ModelPin.model` records for this backend and model. A hosted model
    /// has no verifiable version, so the provider host is part of its name.
    fn identity(&self) -> String {
        format!("{}:{}", self.backend(), self.model())
    }
    fn complete(&self, req: &Request, budget: &Budget) -> Outcome;
    /// The version the backend reports for its model (Ollama's digest of the
    /// weights; the script's digest for the stand-in), when it can be read.
    fn revision(&self) -> Option<String> {
        None
    }
    /// One turn of a tool-calling conversation (OpenAI-shaped `messages` and
    /// `tools`) under the same budgets, refusals and seed as `complete`. The
    /// completed text is the answer as JSON (see [`parse_answer`]). Backends
    /// without tool calling decline.
    fn chat(&self, _messages: &[J], _tools: &J, _seed: Option<u64>, _budget: &Budget) -> Outcome {
        Outcome::Unavailable { reason: format!("the {} backend does not support tool-calling chat", self.backend()) }
    }
}

/// An assistant answer: words, tool calls, or both.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub name: String,
    /// The arguments as an object.
    pub arguments: J,
}

/// Parse a chat outcome's text: `{"content": .., "tool_calls": [{"name", "arguments"}]}`
/// (arguments as an object or as a JSON string). Anything else is an error, so an
/// unusable answer is reported, never guessed at.
pub fn parse_answer(text: &str) -> Result<Answer, String> {
    let v: J = serde_json::from_str(text).map_err(|e| format!("not a tool-calling answer: {e}"))?;
    if !v.is_object() {
        return Err("not a tool-calling answer: expected a JSON object".into());
    }
    let mut a: Answer = serde_json::from_value(v).map_err(|e| format!("not a tool-calling answer: {e}"))?;
    for c in &mut a.tool_calls {
        if let J::String(s) = &c.arguments {
            c.arguments = serde_json::from_str(s).map_err(|e| format!("arguments of {} are not JSON: {e}", c.name))?;
        }
        if !c.arguments.is_object() {
            return Err(format!("arguments of {} are not an object", c.name));
        }
        if c.name.is_empty() {
            return Err("a tool call has no name".into());
        }
    }
    Ok(a)
}

pub fn estimate_tokens(text: &str) -> u32 {
    (text.chars().count() as u32).div_ceil(4)
}

/// Budget checks that need no call: prompt size, token ceiling, cost ceiling.
pub fn precheck(p: &dyn Provider, req: &Request, budget: &Budget) -> Option<Outcome> {
    let prompt = estimate_tokens(&req.system) + estimate_tokens(&req.prompt);
    if prompt > budget.max_prompt_tokens {
        return Some(Outcome::OverBudget {
            reason: format!("prompt is about {prompt} tokens, over the budget of {}", budget.max_prompt_tokens),
            usage: None,
        });
    }
    let worst_tokens = prompt as u64 + budget.max_output_tokens as u64;
    if let Some(total) = budget.max_total_tokens
        && worst_tokens > total as u64
    {
        return Some(Outcome::OverBudget {
            reason: format!("a call could use up to {worst_tokens} tokens, over the budget of {total}"),
            usage: None,
        });
    }
    match p.price() {
        Price::Free => None,
        Price::Unknown if budget.max_total_tokens.is_none() => Some(Outcome::OverBudget {
            reason: format!(
                "the price of {} is not known here (billed by your provider): set a token budget to allow it",
                p.model()
            ),
            usage: None,
        }),
        Price::Unknown => None,
        Price::PerMtok { input, output } => {
            let worst = (prompt as u64 * input + budget.max_output_tokens as u64 * output).div_ceil(1_000_000);
            (worst > budget.max_cost_usd_micros).then(|| Outcome::OverBudget {
                reason: format!(
                    "worst-case cost {worst} micro-USD exceeds the budget of {}",
                    budget.max_cost_usd_micros
                ),
                usage: None,
            })
        }
    }
}

// ------------------------------------------------------------------ scripted

/// One canned output: used when the prompt contains `contains` (or always,
/// when it is empty).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptEntry {
    #[serde(default)]
    pub contains: String,
    pub text: String,
    /// Output tokens to report (default: the estimate of `text`); lets a
    /// script exceed an output budget deterministically.
    #[serde(default)]
    pub output_tokens: Option<u32>,
}

/// The deterministic stand-in: first matching entry wins; no match is an
/// unavailable model.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scripted {
    #[serde(default = "scripted_name")]
    pub model: String,
    pub responses: Vec<ScriptEntry>,
}

fn scripted_name() -> String {
    "script".into()
}

impl Scripted {
    pub fn parse(text: &str) -> Result<Scripted, String> {
        serde_json::from_str(text).map_err(|e| format!("model script: {e}"))
    }
}

impl Provider for Scripted {
    fn backend(&self) -> &str {
        "scripted"
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn endpoint(&self) -> Option<&str> {
        None
    }
    fn revision(&self) -> Option<String> {
        Some(geo_contracts::Digest::of(serde_json::to_string(self).ok()?.as_bytes()).to_string())
    }
    fn chat(&self, messages: &[J], tools: &J, _seed: Option<u64>, budget: &Budget) -> Outcome {
        let req = Request {
            system: String::new(),
            prompt: format!("{}\n{}", J::from(messages.to_vec()), tools),
            seed: None,
            ..Request::default()
        };
        if let Some(o) = precheck(self, &req, budget) {
            return o;
        }
        // Entries match against the conversation's messages as JSON (tools excluded).
        let whole = J::from(messages.to_vec()).to_string();
        let Some(e) = self.responses.iter().find(|e| e.contains.is_empty() || whole.contains(&e.contains)) else {
            return Outcome::Unavailable { reason: "the script has no output for this conversation".into() };
        };
        let usage = Usage {
            prompt_tokens: estimate_tokens(&req.prompt),
            output_tokens: e.output_tokens.unwrap_or_else(|| estimate_tokens(&e.text)),
            estimated: true,
            wall_ms: 0,
            cost_usd_micros: 0,
            cost_unknown: false,
        };
        if usage.output_tokens > budget.max_output_tokens {
            return Outcome::OverBudget {
                reason: format!(
                    "output of {} tokens reached the limit of {}",
                    usage.output_tokens, budget.max_output_tokens
                ),
                usage: Some(usage),
            };
        }
        Outcome::Completed { text: e.text.clone(), usage }
    }
    fn complete(&self, req: &Request, budget: &Budget) -> Outcome {
        if let Some(o) = precheck(self, req, budget) {
            return o;
        }
        let whole = format!("{}\n{}", req.system, req.prompt);
        let Some(e) = self.responses.iter().find(|e| e.contains.is_empty() || whole.contains(&e.contains)) else {
            return Outcome::Unavailable { reason: "the script has no output for this prompt".into() };
        };
        let usage = Usage {
            prompt_tokens: estimate_tokens(&whole),
            output_tokens: e.output_tokens.unwrap_or_else(|| estimate_tokens(&e.text)),
            estimated: true,
            wall_ms: 0,
            cost_usd_micros: 0,
            cost_unknown: false,
        };
        if usage.output_tokens > budget.max_output_tokens {
            return Outcome::OverBudget {
                reason: format!(
                    "output of {} tokens reached the limit of {}",
                    usage.output_tokens, budget.max_output_tokens
                ),
                usage: Some(usage),
            };
        }
        Outcome::Completed { text: e.text.clone(), usage }
    }
}

// -------------------------------------------------------------------- ollama

/// A local Ollama server. Construct with [`Ollama::new`], which refuses
/// cloud models and non-loopback or TLS endpoints.
#[derive(Clone, Debug)]
pub struct Ollama {
    endpoint: String,
    host: String,
    port: u16,
    model: String,
}

pub const OLLAMA_DEFAULT: &str = "http://127.0.0.1:11434";

fn loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") || host.starts_with("127.")
}

/// Whether a model name names a cloud model by its tag.
pub fn cloud_name(model: &str) -> bool {
    let tag = model.rsplit_once(':').map_or("", |(_, t)| t);
    model.ends_with(":cloud") || model.ends_with("-cloud") || tag == "cloud" || tag.ends_with("-cloud")
}

impl Ollama {
    pub fn new(endpoint: &str, model: &str, allow_remote_endpoint: bool) -> Result<Ollama, String> {
        if cloud_name(model) {
            return Err(format!(
                "refusing {model}: a cloud model sends repository text off this machine and may be paid (use a local model)"
            ));
        }
        if endpoint.starts_with("https://") {
            return Err(format!(
                "refusing {endpoint}: the ollama backend is plain-HTTP and local; for a hosted API use openai:<model>@<base_url>"
            ));
        }
        let rest = endpoint
            .strip_prefix("http://")
            .ok_or_else(|| format!("{endpoint}: expected http://host:port"))?
            .trim_end_matches('/');
        if rest.contains('/') {
            return Err(format!("{endpoint}: expected http://host:port without a path"));
        }
        let (host, port) = match rest.rsplit_once(':') {
            Some((h, p)) if !h.ends_with(':') => {
                (h.to_string(), p.parse::<u16>().map_err(|_| format!("{endpoint}: bad port"))?)
            }
            _ => (rest.to_string(), 80),
        };
        if !loopback(&host) && !allow_remote_endpoint {
            return Err(format!(
                "refusing {endpoint}: not a loopback address; a remote endpoint needs an explicit user decision (--allow-remote-endpoint)"
            ));
        }
        Ok(Ollama { endpoint: endpoint.trim_end_matches('/').to_string(), host, port, model: model.to_string() })
    }

    fn post(&self, path: &str, body: &J, deadline: Instant) -> Result<J, String> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("time budget exhausted".into());
        }
        let addr = (self.host.trim_matches(['[', ']']), self.port)
            .to_socket_addrs()
            .map_err(|e| format!("{}: {e}", self.endpoint))?
            .next()
            .ok_or_else(|| format!("{}: no address", self.endpoint))?;
        let mut s = TcpStream::connect_timeout(&addr, left.min(Duration::from_secs(5)))
            .map_err(|e| format!("{} unreachable: {e}", self.endpoint))?;
        s.set_read_timeout(Some(left)).map_err(|e| e.to_string())?;
        s.set_write_timeout(Some(left)).map_err(|e| e.to_string())?;
        let b = body.to_string();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.host,
            self.port,
            b.len()
        );
        s.write_all(head.as_bytes()).and_then(|_| s.write_all(b.as_bytes())).map_err(|e| e.to_string())?;
        read_json_response(s)
    }

    /// Whether the model is local weights served by this server; `Err`
    /// explains a refusal or why it cannot be established (fail closed).
    fn local_model(&self, deadline: Instant) -> Result<(), (bool, String)> {
        let tags = self.get("/api/tags", deadline).map_err(|e| (false, e))?;
        let entry = tags["models"]
            .as_array()
            .and_then(|ms| ms.iter().find(|m| m["name"] == self.model.as_str() || m["model"] == self.model.as_str()))
            .cloned()
            .ok_or_else(|| {
                (true, format!("{} is not a model this server lists (it is never pulled automatically)", self.model))
            })?;
        if entry.get("remote_host").is_some_and(|v| !v.is_null())
            || entry.get("remote_model").is_some_and(|v| !v.is_null())
        {
            return Err((
                true,
                format!("refusing {}: Ollama serves it from a remote host (a cloud model)", self.model),
            ));
        }
        let show = self.post("/api/show", &json!({"model": self.model}), deadline).map_err(|e| (false, e))?;
        if show.get("remote_host").is_some_and(|v| !v.is_null())
            || show["details"]["format"].as_str().unwrap_or("").is_empty()
        {
            return Err((true, format!("refusing {}: its weights are not a local file", self.model)));
        }
        Ok(())
    }

    fn get(&self, path: &str, deadline: Instant) -> Result<J, String> {
        let left = deadline.saturating_duration_since(Instant::now());
        let addr = (self.host.trim_matches(['[', ']']), self.port)
            .to_socket_addrs()
            .map_err(|e| format!("{}: {e}", self.endpoint))?
            .next()
            .ok_or_else(|| format!("{}: no address", self.endpoint))?;
        let mut s = TcpStream::connect_timeout(&addr, left.min(Duration::from_secs(5)))
            .map_err(|e| format!("{} unreachable: {e}", self.endpoint))?;
        s.set_read_timeout(Some(left.max(Duration::from_millis(1)))).map_err(|e| e.to_string())?;
        let head = format!("GET {path} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n\r\n", self.host, self.port);
        s.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
        read_json_response(s)
    }
}

/// Read one HTTP/1.1 response (Content-Length, chunked or close-delimited),
/// bounded, and parse its JSON body.
fn read_json_response(s: TcpStream) -> Result<J, String> {
    let mut r = BufReader::new(s);
    let mut status = String::new();
    r.read_line(&mut status).map_err(|e| format!("reading response: {e}"))?;
    let code: u16 = status.split_whitespace().nth(1).and_then(|c| c.parse().ok()).ok_or("malformed status line")?;
    let (mut len, mut chunked) = (None, false);
    loop {
        let mut l = String::new();
        r.read_line(&mut l).map_err(|e| e.to_string())?;
        let l = l.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
            if k == "content-length" {
                len = v.parse::<usize>().ok();
            } else if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        }
    }
    let mut body = vec![];
    if chunked {
        loop {
            let mut size = String::new();
            r.read_line(&mut size).map_err(|e| e.to_string())?;
            let n = usize::from_str_radix(size.trim().split(';').next().unwrap_or("0"), 16).map_err(|_| "bad chunk")?;
            if n == 0 {
                break;
            }
            if body.len() + n > MAX_RESPONSE_BYTES {
                return Err("response exceeds the size limit".into());
            }
            let mut chunk = vec![0; n + 2];
            r.read_exact(&mut chunk).map_err(|e| e.to_string())?;
            body.extend_from_slice(&chunk[..n]);
        }
    } else if let Some(n) = len {
        if n > MAX_RESPONSE_BYTES {
            return Err("response exceeds the size limit".into());
        }
        body.resize(n, 0);
        r.read_exact(&mut body).map_err(|e| e.to_string())?;
    } else {
        r.take(MAX_RESPONSE_BYTES as u64 + 1).read_to_end(&mut body).map_err(|e| e.to_string())?;
        if body.len() > MAX_RESPONSE_BYTES {
            return Err("response exceeds the size limit".into());
        }
    }
    let v: J = serde_json::from_slice(&body).map_err(|_| format!("status {code}: response is not JSON"))?;
    if code >= 400 {
        return Err(format!("status {code}: {}", v["error"].as_str().unwrap_or("error")));
    }
    Ok(v)
}

impl Provider for Ollama {
    fn backend(&self) -> &str {
        "ollama"
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn endpoint(&self) -> Option<&str> {
        Some(&self.endpoint)
    }
    fn revision(&self) -> Option<String> {
        let tags = self.get("/api/tags", Instant::now() + Duration::from_secs(5)).ok()?;
        tags["models"]
            .as_array()?
            .iter()
            .find(|m| m["name"] == self.model.as_str() || m["model"] == self.model.as_str())
            .and_then(|m| m["digest"].as_str())
            .map(|d| format!("sha256:{d}"))
    }
    fn chat(&self, messages: &[J], tools: &J, seed: Option<u64>, budget: &Budget) -> Outcome {
        let est = Request {
            system: String::new(),
            prompt: format!("{}\n{}", J::from(messages.to_vec()), tools),
            seed,
            ..Request::default()
        };
        if let Some(o) = precheck(self, &est, budget) {
            return o;
        }
        let mut wire = vec![];
        for m in messages {
            wire.push(to_ollama_message(m, messages));
        }
        let mut body = self.body(budget, seed);
        body["messages"] = J::from(wire);
        if tools.as_array().is_some_and(|t| !t.is_empty()) {
            body["tools"] = tools.clone();
        }
        match self.exchange(&body, budget) {
            Ok((v, usage)) => {
                let content = v["message"]["content"].as_str().filter(|c| !c.is_empty()).map(String::from);
                let calls: Vec<J> = v["message"]["tool_calls"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| json!({"name": c["function"]["name"], "arguments": c["function"]["arguments"]}))
                    .collect();
                if v["done_reason"] == "length" || usage.output_tokens >= budget.max_output_tokens {
                    return Outcome::OverBudget {
                        reason: format!("output stopped at the limit of {} tokens", budget.max_output_tokens),
                        usage: Some(usage),
                    };
                }
                Outcome::Completed { text: json!({"content": content, "tool_calls": calls}).to_string(), usage }
            }
            Err(o) => o,
        }
    }
    fn complete(&self, req: &Request, budget: &Budget) -> Outcome {
        if let Some(o) = precheck(self, req, budget) {
            return o;
        }
        // No thinking tokens by default (or explicit `allow_thinking: Some(false)`),
        // structured JSON / GBNF schema output, and unload right after the call
        // (keep_alive 0) so the weights do not stay resident.
        let mut body = self.body(budget, req.seed);
        body["format"] = match &req.response_schema {
            Some(schema) => schema.clone(),
            None => json!("json"),
        };
        if let Some(allow) = req.allow_thinking {
            body["think"] = json!(allow);
        }
        body["messages"] = json!([{"role": "system", "content": req.system}, {"role": "user", "content": req.prompt}]);
        match self.exchange(&body, budget) {
            Ok((v, usage)) => {
                let text = v["message"]["content"].as_str().unwrap_or("").to_string();
                if v["done_reason"] == "length" || usage.output_tokens >= budget.max_output_tokens {
                    return Outcome::OverBudget {
                        reason: format!("output stopped at the limit of {} tokens", budget.max_output_tokens),
                        usage: Some(usage),
                    };
                }
                Outcome::Completed { text, usage }
            }
            Err(o) => o,
        }
    }
}

impl Ollama {
    fn body(&self, budget: &Budget, seed: Option<u64>) -> J {
        let mut options = json!({"temperature": 0, "num_predict": budget.max_output_tokens,
            "num_ctx": (budget.max_prompt_tokens + budget.max_output_tokens).next_multiple_of(1024)});
        if let Some(s) = seed {
            options["seed"] = json!(s);
        }
        json!({"model": self.model, "stream": false, "think": false, "keep_alive": 0, "options": options})
    }

    /// The refusal checks (every call), the request and its accounting.
    fn exchange(&self, body: &J, budget: &Budget) -> Result<(J, Usage), Outcome> {
        let start = Instant::now();
        let deadline = start + Duration::from_millis(budget.timeout_ms);
        match self.local_model(deadline) {
            Ok(()) => {}
            Err((true, reason)) => return Err(Outcome::Refused { reason }),
            Err((false, reason)) => {
                return Err(Outcome::Unavailable { reason: format!("model metadata unreadable: {reason}") });
            }
        }
        let v = match self.post("/api/chat", body, deadline) {
            Ok(v) => v,
            Err(e) if Instant::now() >= deadline => {
                return Err(Outcome::OverBudget {
                    reason: format!("no answer within {} ms ({e})", budget.timeout_ms),
                    usage: None,
                });
            }
            Err(e) => return Err(Outcome::Unavailable { reason: e }),
        };
        let usage = Usage {
            prompt_tokens: v["prompt_eval_count"].as_u64().unwrap_or(0) as u32,
            output_tokens: v["eval_count"].as_u64().unwrap_or(0) as u32,
            estimated: false,
            wall_ms: start.elapsed().as_millis() as u64,
            cost_usd_micros: 0,
            cost_unknown: false,
        };
        Ok((v, usage))
    }
}

/// One OpenAI-shaped message in Ollama's shape: tool call arguments are objects, and a
/// tool result names its tool (found from the call id it answers).
fn to_ollama_message(m: &J, all: &[J]) -> J {
    let role = m["role"].as_str().unwrap_or("user");
    let content = m["content"].as_str().unwrap_or("").to_string();
    match role {
        "assistant" => {
            let calls: Vec<J> = m["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    let args = match &c["function"]["arguments"] {
                        J::String(s) => serde_json::from_str(s).unwrap_or(json!({})),
                        other => other.clone(),
                    };
                    json!({"function": {"name": c["function"]["name"], "arguments": args}})
                })
                .collect();
            let mut o = json!({"role": "assistant", "content": content});
            if !calls.is_empty() {
                o["tool_calls"] = J::from(calls);
            }
            o
        }
        "tool" => {
            let name = all
                .iter()
                .flat_map(|a| a["tool_calls"].as_array().into_iter().flatten())
                .find(|c| c["id"] == m["tool_call_id"])
                .and_then(|c| c["function"]["name"].as_str().map(String::from));
            let mut o = json!({"role": "tool", "content": content});
            if let Some(n) = name {
                o["tool_name"] = json!(n);
            }
            o
        }
        r => json!({"role": r, "content": content}),
    }
}

/// Settings for a hosted (or remote) backend. Everything defaults to off.
#[derive(Clone, Debug, Default)]
pub struct Hosted {
    /// The customer's agreement for this run (`--allow-hosted-model`).
    pub allow: bool,
    /// An environment variable holding the API key (`--model-api-key-env`).
    pub key_env: Option<String>,
    /// The key itself, when the caller already holds it (highest priority).
    pub api_key: Option<keys::Secret>,
    /// An extra trusted CA certificate file (PEM), for tests.
    pub ca_file: Option<PathBuf>,
    /// Geometer gateway base URL, else `GEO_MODEL_GATEWAY_URL`. There is no default.
    pub gateway_url: Option<String>,
    /// The model's price, else the environment, the home's price file, the gateway's list.
    pub pricing: Option<Pricing>,
    /// Testing only: connect to this `host:port` while the URL's host is still used for
    /// TLS names, consent and keys.
    pub connect_to: Option<String>,
}

/// Everything [`build`] needs besides the backend spec.
#[derive(Clone, Debug, Default)]
pub struct ProviderConfig {
    /// The scripted backend's script (JSON text).
    pub script: Option<String>,
    /// The Ollama backend's endpoint (default `http://127.0.0.1:11434`).
    pub endpoint: Option<String>,
    /// A non-loopback Ollama endpoint: an explicit user decision.
    pub allow_remote_endpoint: bool,
    /// The Geometer home: stored consent, keys and prices.
    pub home: Option<PathBuf>,
    /// What the model is for: consent is per scope.
    pub scope: Scope,
    pub hosted: Hosted,
}

/// Why a backend was not built: refused (a rule or no consent) or unavailable (not
/// configured, no key). Both are plain words meant for the customer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackendError {
    Refused(String),
    Unavailable(String),
}

impl BackendError {
    pub fn reason(&self) -> &str {
        match self {
            BackendError::Refused(r) | BackendError::Unavailable(r) => r,
        }
    }
    /// The outcome a caller records for it.
    pub fn outcome(&self) -> Outcome {
        match self {
            BackendError::Refused(reason) => Outcome::Refused { reason: reason.clone() },
            BackendError::Unavailable(reason) => Outcome::Unavailable { reason: reason.clone() },
        }
    }
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason())
    }
}

impl std::error::Error for BackendError {}

fn refused_cloud(model: &str) -> BackendError {
    BackendError::Refused(format!(
        "refusing {model}: a cloud model sends repository text off this machine and may be paid (use a local model)"
    ))
}

/// A backend from its specification (see the crate documentation and [`providers`]).
pub fn build(spec: &str, cfg: &ProviderConfig) -> Result<Box<dyn Provider>, BackendError> {
    use BackendError::{Refused, Unavailable};
    if spec == "scripted" {
        let text = cfg
            .script
            .as_deref()
            .ok_or_else(|| Refused("the scripted backend needs a script (--model-script)".into()))?;
        return Ok(Box::new(Scripted::parse(text).map_err(Refused)?));
    }
    if let Some(rest) = spec.strip_prefix("ollama:") {
        let (model, explicit_url) = providers::split_model_and_url(rest);
        let e = explicit_url.or(cfg.endpoint.as_deref()).unwrap_or(OLLAMA_DEFAULT);
        return Ok(Box::new(Ollama::new(e, model, cfg.allow_remote_endpoint).map_err(Refused)?));
    }
    if let Some(rest) = spec.strip_prefix("anthropic:").or_else(|| spec.strip_prefix("claude:")) {
        return providers::build_anthropic(rest, cfg);
    }
    if let Some(rest) = spec.strip_prefix("bedrock:") {
        return providers::build_bedrock(rest, cfg);
    }

    let (kind, model, base_url, provider_envs, extra_headers): (
        openai::Kind,
        String,
        String,
        &[&str],
        Vec<(String, String)>,
    ) = if let Some(rest) = spec.strip_prefix("openai:") {
        let at = rest.find("@https://").or_else(|| rest.find("@http://")).ok_or_else(|| {
            Refused(format!(
                "{spec}: expected openai:<model>@<base_url>, for example openai:gpt-x@https://api.example.com/v1 (or use gpt:<model> for api.openai.com)"
            ))
        })?;
        (openai::Kind::OpenAi, rest[..at].to_string(), rest[at + 1..].to_string(), &["OPENAI_API_KEY"], vec![])
    } else if let Some(rest) = spec.strip_prefix("gpt:") {
        let (m, explicit_url) = providers::split_model_and_url(rest);
        let url = explicit_url.unwrap_or(providers::DEFAULT_OPENAI_URL).to_string();
        (openai::Kind::OpenAi, m.to_string(), url, &["OPENAI_API_KEY"], vec![])
    } else if let Some(rest) = spec.strip_prefix("openrouter:") {
        let (m, explicit_url) = providers::split_model_and_url(rest);
        let url = explicit_url.unwrap_or(providers::DEFAULT_OPENROUTER_URL).to_string();
        (
            openai::Kind::OpenRouter,
            m.to_string(),
            url,
            &["OPENROUTER_API_KEY"],
            vec![
                ("HTTP-Referer".into(), "https://geometer.dev".into()),
                ("X-Title".into(), "Geometer".into()),
            ],
        )
    } else if let Some(rest) = spec.strip_prefix("deepinfra:") {
        let (m, explicit_url) = providers::split_model_and_url(rest);
        let url = explicit_url.unwrap_or(providers::DEFAULT_DEEPINFRA_URL).to_string();
        (openai::Kind::DeepInfra, m.to_string(), url, &["DEEPINFRA_API_KEY"], vec![])
    } else if let Some(rest) = spec.strip_prefix("gemini:") {
        let (m, explicit_url) = providers::split_model_and_url(rest);
        let url = explicit_url.unwrap_or(providers::DEFAULT_GEMINI_URL).to_string();
        (openai::Kind::Gemini, m.to_string(), url, &["GEMINI_API_KEY", "GOOGLE_API_KEY"], vec![])
    } else if let Some(rest) = spec.strip_prefix("vertex:") {
        let (m, url) = providers::resolve_vertex_spec(rest)?;
        (
            openai::Kind::Vertex,
            m,
            url,
            &["GOOGLE_VERTEX_ACCESS_TOKEN", "VERTEX_ACCESS_TOKEN"],
            vec![],
        )
    } else if let Some(rest) = spec.strip_prefix("vllm:") {
        let (m, explicit_url) = providers::split_model_and_url(rest);
        let url = explicit_url.unwrap_or(providers::DEFAULT_VLLM_URL).to_string();
        (openai::Kind::Vllm, m.to_string(), url, &["VLLM_API_KEY"], vec![])
    } else if let Some(rest) = spec.strip_prefix("lmstudio:") {
        let (m, explicit_url) = providers::split_model_and_url(rest);
        let url = explicit_url.unwrap_or(providers::DEFAULT_LMSTUDIO_URL).to_string();
        (openai::Kind::LmStudio, m.to_string(), url, &["LMSTUDIO_API_KEY"], vec![])
    } else if let Some(model) = spec.strip_prefix("geometer:") {
        let url = cfg
            .hosted
            .gateway_url
            .clone()
            .or_else(|| std::env::var("GEO_MODEL_GATEWAY_URL").ok())
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| Unavailable("Geometer models are not available yet".into()))?;
        (openai::Kind::Geometer, model.to_string(), url, &[], vec![])
    } else {
        return Err(Refused(format!(
            "unknown model backend {spec} (scripted, ollama:<model>, openrouter:<model>, deepinfra:<model>, anthropic:<model>, gemini:<model>, openai:<model>, bedrock:<model>, vertex:<model>, vllm:<model>, lmstudio:<model>, geometer:<model>)"
        )));
    };
    if model.trim().is_empty() {
        return Err(Refused(format!("{spec}: no model name")));
    }
    if cloud_name(&model) {
        return Err(refused_cloud(&model));
    }
    if let Some(c) = &cfg.hosted.connect_to {
        // A testing override must not turn a consented-looking URL into a remote connection.
        let host = c.rsplit_once(':').map_or(c.as_str(), |(h, _)| h).trim_matches(['[', ']']);
        if !loopback(host) {
            return Err(Refused(format!(
                "refusing to connect to {c}: the testing override is for loopback addresses only"
            )));
        }
    }
    let base = openai::parse_base(base_url.trim()).map_err(Refused)?;
    let local = loopback(&base.host);
    if !base.tls && !local {
        return Err(Refused(format!(
            "refusing {base_url}: plain http is only allowed for a server on this machine; use https"
        )));
    }
    if !local && consent::check(cfg.home.as_deref(), cfg.scope, &base.label, cfg.hosted.allow).is_none() {
        return Err(Refused(consent::refusal(cfg.scope, &base.label, &model)));
    }
    let home = cfg.home.as_deref();
    let (key, key_source) = match (
        &cfg.hosted.api_key,
        keys::load_with_env_candidates(home, &base.label, cfg.hosted.key_env.as_deref(), provider_envs),
    ) {
        (Some(k), _) => (Some(k.clone()), keys::KeySource::Env("(given by the caller)".into())),
        (None, Some((k, s))) => (Some(k), s),
        (None, None) => (None, keys::KeySource::Missing),
    };
    if key.is_none() && !local {
        let hint_env = cfg
            .hosted
            .key_env
            .as_deref()
            .or_else(|| provider_envs.first().copied())
            .unwrap_or(keys::ENV_KEY);
        return Err(Unavailable(format!(
            "there is no API key for {}: add it in Geometer Studio (Model settings), or set {hint_env} for this run",
            base.label
        )));
    }
    let scheme = if base.tls { "https" } else { "http" };
    Ok(Box::new(OpenAi {
        kind,
        configured: cfg.hosted.pricing.or_else(|| pricing::configured(home, &base.label, &model)),
        model,
        url: format!("{scheme}://{}{}", base.label, base.prefix),
        base,
        key,
        key_source,
        extra_headers,
        ca_file: cfg.hosted.ca_file.clone(),
        connect_to: cfg.hosted.connect_to.clone(),
        listed: Default::default(),
        tls: Default::default(),
        local_revision: Default::default(),
    }))
}

/// A backend from its command-line form, without a home (so no stored consent, key or
/// price): `scripted` (with a script), `ollama:<model>`, or a hosted spec that is then
/// refused for lack of consent. Prefer [`build`].
pub fn backend(
    spec: &str,
    script: Option<&str>,
    endpoint: Option<&str>,
    allow_remote_endpoint: bool,
) -> Result<Box<dyn Provider>, String> {
    let cfg = ProviderConfig {
        script: script.map(str::to_string),
        endpoint: endpoint.map(str::to_string),
        allow_remote_endpoint,
        ..ProviderConfig::default()
    };
    build(spec, &cfg).map_err(|e| e.to_string())
}
