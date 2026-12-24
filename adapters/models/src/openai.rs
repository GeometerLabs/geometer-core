//! OpenAI-compatible chat completions over HTTP/1.1 (R18, ADR-0030): the customer's own
//! API (`openai:<model>@<base_url>`), a local server's `/v1` (Ollama, vLLM), and
//! Geometer's gateway (`geometer:<model>`). Plain `http` only on loopback; `https` uses
//! rustls with the ring provider and the system's trust roots, plus one extra CA file
//! when given (tests). One request per call, `Connection: close`, no redirects, no
//! streaming, bounded body and a deadline on every read and write.

use crate::keys::{self, KeySource, Secret};
use crate::*;
use rustls::pki_types::{ServerName, pem::PemObject};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// A parsed base URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Base {
    pub tls: bool,
    /// `host` or `[v6]`, as written, lower case.
    pub host: String,
    pub port: u16,
    /// Path prefix without a trailing slash (`/v1`, or empty).
    pub prefix: String,
    /// `host` or `host:port` when the port was written: the consent and key identity.
    pub label: String,
}

pub(crate) fn parse_base(url: &str) -> Result<Base, String> {
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("{url}: expected https://host/v1 (or http://127.0.0.1:port/v1 for a local server)"));
    };
    let (auth, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    if auth.is_empty() || auth.contains('@') || auth.contains(char::is_whitespace) || path.contains(['?', '#']) {
        return Err(format!("{url}: a base URL is scheme://host[:port][/path], without credentials or a query"));
    }
    let auth = auth.to_ascii_lowercase();
    let (host, port) = match auth.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(':') && !p.is_empty() && !p.contains(']') => {
            (h.to_string(), Some(p.parse::<u16>().map_err(|_| format!("{url}: bad port"))?))
        }
        _ => (auth.clone(), None),
    };
    let label = port.map_or_else(|| host.clone(), |p| format!("{host}:{p}"));
    Ok(Base {
        tls,
        host,
        port: port.unwrap_or(if tls { 443 } else { 80 }),
        prefix: format!("/{}", path.trim_matches('/')).trim_end_matches('/').to_string(),
        label,
    })
}

/// Reads and writes through a deadline: no single call may outlive it.
struct Limited {
    s: TcpStream,
    deadline: Instant,
}

impl Limited {
    fn left(&self) -> std::io::Result<Duration> {
        let d = self.deadline.saturating_duration_since(Instant::now());
        if d.is_zero() { Err(std::io::ErrorKind::TimedOut.into()) } else { Ok(d) }
    }
}

impl Read for Limited {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.s.set_read_timeout(Some(self.left()?))?;
        self.s.read(buf)
    }
}

impl Write for Limited {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.s.set_write_timeout(Some(self.left()?))?;
        self.s.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.s.flush()
    }
}

pub(crate) fn tls_config(ca_file: Option<&Path>) -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    roots.add_parsable_certificates(native.certs);
    if let Some(f) = ca_file {
        let pem = std::fs::read(f).map_err(|e| format!("cannot read the CA file {}: {e}", f.display()))?;
        let mut n = 0;
        for c in rustls::pki_types::CertificateDer::pem_slice_iter(&pem) {
            let c = c.map_err(|e| format!("{}: not a PEM certificate: {e}", f.display()))?;
            roots.add(c).map_err(|e| format!("{}: {e}", f.display()))?;
            n += 1;
        }
        if n == 0 {
            return Err(format!("{}: no certificate found", f.display()));
        }
    }
    if roots.is_empty() {
        return Err("no trusted certificate authorities are available on this system".into());
    }
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// Which face of the OpenAI-compatible backend this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    OpenAi,
    Geometer,
    OpenRouter,
    DeepInfra,
    Gemini,
    Vertex,
    Vllm,
    LmStudio,
}

impl Kind {
    pub(crate) fn backend_name(self) -> &'static str {
        match self {
            Kind::OpenAi => "openai",
            Kind::Geometer => "geometer",
            Kind::OpenRouter => "openrouter",
            Kind::DeepInfra => "deepinfra",
            Kind::Gemini => "gemini",
            Kind::Vertex => "vertex",
            Kind::Vllm => "vllm",
            Kind::LmStudio => "lmstudio",
        }
    }
}

/// An OpenAI-compatible chat-completions server (OpenAI, OpenRouter, DeepInfra,
/// Gemini OpenAI-compat, GCP Vertex OpenAI-compat, vLLM, LM Studio, Ollama `/v1`,
/// or Geometer's gateway).
pub struct OpenAi {
    pub(crate) kind: Kind,
    pub(crate) model: String,
    pub(crate) base: Base,
    pub(crate) url: String,
    pub(crate) key: Option<Secret>,
    pub(crate) key_source: KeySource,
    pub(crate) extra_headers: Vec<(String, String)>,
    pub(crate) ca_file: Option<PathBuf>,
    pub(crate) connect_to: Option<String>,
    pub(crate) configured: Option<Pricing>,
    /// The gateway's own prices (`GET /models`, `pricing`), fetched once.
    pub(crate) listed: OnceLock<Listed>,
    pub(crate) tls: OnceLock<Result<Arc<rustls::ClientConfig>, String>>,
    pub(crate) local_revision: OnceLock<Option<String>>,
}

impl std::fmt::Debug for OpenAi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAi")
            .field("model", &self.model)
            .field("url", &self.url)
            .field("key", &self.key_source)
            .finish()
    }
}

impl OpenAi {
    fn scrub(&self, s: &str) -> String {
        match &self.key {
            Some(k) => keys::scrub(s, k.expose()),
            None => s.to_string(),
        }
    }

    pub(crate) fn is_local(&self) -> bool {
        loopback(&self.base.host)
    }

    /// One HTTP exchange: status and body.
    fn exchange_http(&self, method: &str, path: &str, body: Option<&J>, deadline: Instant) -> Result<Resp, String> {
        let payload = body.map(|b| b.to_string());
        let mut headers = self.extra_headers.clone();
        if let Some(k) = &self.key {
            headers.push(("Authorization".into(), format!("Bearer {}", k.expose())));
        }
        let res = http_exchange_raw(
            &self.base,
            self.connect_to.as_deref(),
            self.ca_file.as_deref(),
            &self.tls,
            method,
            path,
            &headers,
            payload.as_deref(),
            deadline,
        );
        res.map_err(|e| self.scrub(&e))
    }

    /// The gateway's `GET /models` entry for this model, fetched once.
    fn listed(&self) -> Listed {
        if self.kind != Kind::Geometer {
            return Listed::default();
        }
        self.listed
            .get_or_init(|| {
                let Ok(r) = self.exchange_http(
                    "GET",
                    &format!("{}/models", self.base.prefix),
                    None,
                    Instant::now() + Duration::from_secs(5),
                ) else {
                    return Listed::default();
                };
                let Some(v) = serde_json::from_slice::<J>(&r.body).ok().filter(|_| r.code < 300) else {
                    return Listed::default();
                };
                let Some(m) = v["data"].as_array().and_then(|d| d.iter().find(|m| m["id"] == self.model.as_str()))
                else {
                    return Listed::default();
                };
                let mut l = Listed {
                    max_tokens_cap: m["max_tokens_cap"].as_u64().map(|c| c.min(u32::MAX as u64) as u32),
                    ..Listed::default()
                };
                if m["pricing"].is_object() {
                    match m["pricing"]["currency"].as_str() {
                        Some("USD") => {
                            l.pricing = usd_to_micros(&m["pricing"]["prompt_usd_per_million_tokens"])
                                .zip(usd_to_micros(&m["pricing"]["completion_usd_per_million_tokens"]))
                                .map(|(i, o)| Pricing { input_usd_micros_per_mtok: i, output_usd_micros_per_mtok: o });
                        }
                        other => l.bad_currency = Some(other.unwrap_or("none").to_string()),
                    }
                }
                l
            })
            .clone()
    }

    /// Prices: configured, else the gateway's `GET /models`, else unknown (loopback is free).
    fn price_now(&self) -> Price {
        if let Some(p) = self.configured {
            return Price::PerMtok { input: p.input_usd_micros_per_mtok, output: p.output_usd_micros_per_mtok };
        }
        if let Some(p) = self.listed().pricing {
            return Price::PerMtok { input: p.input_usd_micros_per_mtok, output: p.output_usd_micros_per_mtok };
        }
        if self.is_local() { Price::Free } else { Price::Unknown }
    }

    /// The server's own model list, when it is an Ollama (`/api/tags` at the root).
    fn ollama_tags(&self, deadline: Instant) -> Option<J> {
        if !self.is_local() {
            return None;
        }
        let limit = deadline.min(Instant::now() + Duration::from_secs(3));
        let r = self.exchange_http("GET", "/api/tags", None, limit).ok()?;
        serde_json::from_slice::<J>(&r.body).ok().filter(|v| r.code == 200 && v["models"].is_array())
    }

    fn ollama_entry(&self, deadline: Instant) -> Option<J> {
        self.ollama_tags(deadline)?["models"]
            .as_array()?
            .iter()
            .find(|m| m["name"] == self.model.as_str() || m["model"] == self.model.as_str())
            .cloned()
    }

    /// Refuse a local Ollama's cloud-backed model even when reached through `/v1`. Says
    /// whether the server is an Ollama (which then also gets no thinking tokens).
    fn local_ollama_check(&self, deadline: Instant) -> Result<bool, String> {
        let Some(tags) = self.ollama_tags(deadline) else { return Ok(false) };
        let entry = tags["models"]
            .as_array()
            .and_then(|ms| ms.iter().find(|m| m["name"] == self.model.as_str() || m["model"] == self.model.as_str()));
        if entry.is_some_and(|m| {
            m.get("remote_host").is_some_and(|v| !v.is_null()) || m.get("remote_model").is_some_and(|v| !v.is_null())
        }) {
            return Err(format!("refusing {}: Ollama serves it from a remote host (a cloud model)", self.model));
        }
        Ok(true)
    }

    fn body(&self, budget: &Budget, seed: Option<u64>) -> J {
        // The gateway lists a cap per model; never ask for more.
        let max = self.listed().max_tokens_cap.map_or(budget.max_output_tokens, |c| c.min(budget.max_output_tokens));
        let mut b = json!({"model": self.model, "temperature": 0, "max_tokens": max, "stream": false});
        if let Some(s) = seed {
            b["seed"] = json!(s);
        }
        b
    }

    /// The call, its refusals, errors in plain words, and usage with cost.
    fn call(&self, mut body: J, est_prompt: u32, budget: &Budget) -> Result<(J, Usage), Outcome> {
        let start = Instant::now();
        let deadline = start + Duration::from_millis(budget.timeout_ms);
        if let Some(c) = self.listed().bad_currency {
            return Err(Outcome::Refused {
                reason: format!(
                    "{} lists prices in {c}, not USD: refusing to guess what a call costs",
                    self.base.label
                ),
            });
        }
        let ollama = self.local_ollama_check(deadline).map_err(|reason| Outcome::Refused { reason })?;
        if ollama {
            // Ollama's /v1 thinks by default and spends the output budget on it.
            body["reasoning_effort"] = json!("none");
        }
        let path = format!("{}/chat/completions", self.base.prefix);
        let mut attempt = self.exchange_http("POST", &path, Some(&body), deadline);
        // Some servers reject `chat_template_kwargs` (non-vLLM hosted OpenAI APIs); retry without it.
        if let Ok(r) = &attempt
            && matches!(r.code, 400 | 422)
            && body.get("chat_template_kwargs").is_some()
            && String::from_utf8_lossy(&r.body).contains("chat_template_kwargs")
        {
            body.as_object_mut().map(|o| o.remove("chat_template_kwargs"));
            attempt = self.exchange_http("POST", &path, Some(&body), deadline);
        }
        // Some servers reject `response_format`; the prompt asks for JSON anyway.
        if let Ok(r) = &attempt
            && matches!(r.code, 400 | 422)
            && body.get("response_format").is_some()
            && String::from_utf8_lossy(&r.body).contains("response_format")
        {
            body.as_object_mut().map(|o| o.remove("response_format"));
            attempt = self.exchange_http("POST", &path, Some(&body), deadline);
        }
        let resp = match attempt {
            Ok(x) => x,
            Err(e) if Instant::now() >= deadline => {
                return Err(Outcome::OverBudget {
                    reason: format!("no answer within {} ms ({e})", budget.timeout_ms),
                    usage: None,
                });
            }
            Err(e) => return Err(Outcome::Unavailable { reason: self.scrub(&e) }),
        };
        let code = resp.code;
        let v: Result<J, _> = serde_json::from_slice(&resp.body);
        if !(200..300).contains(&code) {
            return Err(self.status_outcome(&resp, v.ok().as_ref()));
        }
        let v = v.map_err(|_| Outcome::Unavailable { reason: format!("status {code}: response is not JSON") })?;
        let (pt, ct) = (v["usage"]["prompt_tokens"].as_u64(), v["usage"]["completion_tokens"].as_u64());
        let text_len = v["choices"][0]["message"]["content"].as_str().map_or(0, estimate_tokens);
        let mut usage = Usage {
            prompt_tokens: pt.map_or(est_prompt, |n| n as u32),
            output_tokens: ct.map_or(text_len, |n| n as u32),
            estimated: pt.is_none() || ct.is_none(),
            wall_ms: start.elapsed().as_millis() as u64,
            cost_usd_micros: 0,
            cost_unknown: false,
        };
        // The gateway meters the call itself: its figure is the cost.
        let metered = resp.header("x-geometer-cost-micro-usd").and_then(|c| c.parse::<u64>().ok());
        if resp.header("x-geometer-usage-estimated") == Some("true") {
            usage.estimated = true;
        }
        match (metered, self.price_now()) {
            (Some(c), _) => usage.cost_usd_micros = c,
            (None, Price::Free) => {}
            (None, Price::PerMtok { input, output }) => {
                usage.cost_usd_micros =
                    (usage.prompt_tokens as u64 * input + usage.output_tokens as u64 * output).div_ceil(1_000_000)
            }
            (None, Price::Unknown) => usage.cost_unknown = true,
        }
        Ok((v, usage))
    }

    /// An error status as an outcome. Geometer's gateway has its own documented codes
    /// (Explanation section 32); any other server gets the generic words.
    fn status_outcome(&self, r: &Resp, v: Option<&J>) -> Outcome {
        let code = v.and_then(|v| v["error"]["code"].as_str()).unwrap_or("");
        if self.kind == Kind::Geometer {
            let w = |s: &str| self.scrub(s);
            match (r.code, code) {
                (429, "spend_cap_reached") => {
                    return Outcome::OverBudget {
                        reason: "your Geometer plan's monthly limit is reached".into(),
                        usage: None,
                    };
                }
                (429, "rate_limit_exceeded") => {
                    let after = r.header("retry-after").and_then(|a| a.parse::<u64>().ok());
                    return Outcome::Unavailable {
                        reason: w(&match after {
                            Some(s) => format!("Geometer is rate limiting this account; retry in {s} s"),
                            None => "Geometer is rate limiting this account; try again shortly".into(),
                        }),
                    };
                }
                (401, _) => {
                    return Outcome::Refused {
                        reason: "Geometer did not accept your sign-in (missing, invalid or revoked token): sign in again in Model settings".into(),
                    };
                }
                (403, "account_disabled") => {
                    return Outcome::Refused { reason: "your Geometer account is disabled".into() };
                }
                (403, "model_not_allowed") => {
                    return Outcome::Refused {
                        reason: w(&format!("your Geometer plan does not include {}", self.model)),
                    };
                }
                (403, _) => return Outcome::Refused { reason: "Geometer refused this account".into() },
                _ => {}
            }
        }
        Outcome::Unavailable { reason: self.status_words(r.code, v) }
    }

    fn status_words(&self, code: u16, v: Option<&J>) -> String {
        let said = v
            .and_then(|v| {
                v["error"]["message"].as_str().or_else(|| v["error"].as_str()).or_else(|| v["message"].as_str())
            })
            .map(|m| m.chars().take(160).collect::<String>());
        let words = match code {
            401 | 403 => {
                format!("{} rejected the key (status {code}); check the key in Model settings", self.base.label)
            }
            402 => format!("{} says payment is required (status 402); check your account there", self.base.label),
            404 => format!("{} has no such endpoint or model (status 404)", self.base.label),
            429 => format!("{} is rate limiting or out of credit (status 429)", self.base.label),
            300..=399 => {
                format!("{} answered with a redirect (status {code}); redirects are not followed", self.base.label)
            }
            500.. => format!("{} had an internal error (status {code})", self.base.label),
            _ => format!("{} refused the request (status {code})", self.base.label),
        };
        self.scrub(&match said {
            Some(m) if !matches!(code, 401 | 403) => format!("{words}: {m}"),
            _ => words,
        })
    }
}

/// Drop a reasoning model's `<think>` block from its answer.
fn strip_think(s: &str) -> String {
    if let (Some(a), Some(b)) = (s.find("<think>"), s.find("</think>"))
        && a < b
    {
        return format!("{}{}", &s[..a], &s[b + 8..]).trim().to_string();
    }
    s.trim().to_string()
}

fn wire_messages(messages: &[J]) -> Vec<J> {
    messages
        .iter()
        .map(|m| {
            let mut m = m.clone();
            // The API wants tool-call arguments as a JSON string.
            if let Some(calls) = m.get_mut("tool_calls").and_then(|c| c.as_array_mut()) {
                for c in calls {
                    if let Some(a) = c["function"].get_mut("arguments")
                        && !a.is_string()
                    {
                        *a = J::String(a.to_string());
                    }
                }
            }
            m
        })
        .collect()
}

impl Provider for OpenAi {
    fn backend(&self) -> &str {
        self.kind.backend_name()
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn endpoint(&self) -> Option<&str> {
        Some(&self.url)
    }
    fn identity(&self) -> String {
        match self.kind {
            Kind::Geometer => format!("geometer:{}", self.model),
            other => format!("{}:{}/{}", other.backend_name(), self.base.label, self.model),
        }
    }
    fn price(&self) -> Price {
        self.price_now()
    }
    /// A hosted model has no verifiable version. A local Ollama behind `/v1` does:
    /// the digest of its weights.
    fn revision(&self) -> Option<String> {
        self.local_revision
            .get_or_init(|| {
                self.ollama_entry(Instant::now() + Duration::from_secs(5))
                    .and_then(|m| m["digest"].as_str().map(|d| format!("sha256:{d}")))
            })
            .clone()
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
        let mut body = self.body(budget, seed);
        body["messages"] = J::from(wire_messages(messages));
        if tools.as_array().is_some_and(|t| !t.is_empty()) {
            body["tools"] = tools.clone();
        }
        match self.call(body, estimate_tokens(&est.prompt), budget) {
            Ok((v, usage)) => {
                let choice = &v["choices"][0];
                if choice.is_null() {
                    return Outcome::Unavailable { reason: "the answer has no choices".into() };
                }
                if choice["finish_reason"] == "length" {
                    return Outcome::OverBudget {
                        reason: format!("output stopped at the limit of {} tokens", budget.max_output_tokens),
                        usage: Some(usage),
                    };
                }
                let msg = &choice["message"];
                let content = msg["content"].as_str().map(strip_think).filter(|c| !c.is_empty());
                let calls: Vec<J> = msg["tool_calls"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| json!({"name": c["function"]["name"], "arguments": c["function"]["arguments"]}))
                    .collect();
                Outcome::Completed {
                    text: self.scrub(&json!({"content": content, "tool_calls": calls}).to_string()),
                    usage,
                }
            }
            Err(o) => o,
        }
    }
    fn complete(&self, req: &Request, budget: &Budget) -> Outcome {
        if let Some(o) = precheck(self, req, budget) {
            return o;
        }
        let mut body = self.body(budget, req.seed);
        body["response_format"] = match &req.response_schema {
            Some(schema) => json!({
                "type": "json_schema",
                "json_schema": {
                    "name": "geometer_response",
                    "strict": true,
                    "schema": schema
                }
            }),
            None => json!({"type": "json_object"}),
        };
        if req.allow_thinking == Some(false) {
            body["chat_template_kwargs"] = json!({"enable_thinking": false});
        }
        body["messages"] = json!([{"role": "system", "content": req.system}, {"role": "user", "content": req.prompt}]);
        match self.call(body, estimate_tokens(&req.system) + estimate_tokens(&req.prompt), budget) {
            Ok((v, usage)) => {
                let choice = &v["choices"][0];
                if choice["finish_reason"] == "length" {
                    return Outcome::OverBudget {
                        reason: format!("output stopped at the limit of {} tokens", budget.max_output_tokens),
                        usage: Some(usage),
                    };
                }
                match choice["message"]["content"].as_str() {
                    Some(t) => Outcome::Completed { text: self.scrub(&strip_think(t)), usage },
                    None => Outcome::Unavailable { reason: "the answer has no text".into() },
                }
            }
            Err(o) => o,
        }
    }
}

/// Shared HTTP/1.1 + rustls transport used across all hosted & local model adapters.
/// Enforces strict wall-time deadlines, bounded response sizes (`MAX_RESPONSE_BYTES`),
/// `Connection: close`, and no redirect following.
#[allow(clippy::too_many_arguments)]
pub(crate) fn http_exchange_raw(
    base: &Base,
    connect_to: Option<&str>,
    ca_file: Option<&Path>,
    tls_cell: &OnceLock<Result<Arc<rustls::ClientConfig>, String>>,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    payload: Option<&str>,
    deadline: Instant,
) -> Result<Resp, String> {
    if deadline <= Instant::now() {
        return Err("time budget exhausted".into());
    }
    let target = connect_to
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}:{}", base.host.trim_matches(['[', ']']), base.port));
    let addrs: Vec<SocketAddr> =
        target.to_socket_addrs().map_err(|e| format!("{} unreachable: {e}", base.label))?.collect();
    let mut last = format!("{}: no address", base.label);
    let mut tcp = None;
    for addr in addrs {
        let left = deadline.saturating_duration_since(Instant::now());
        match TcpStream::connect_timeout(&addr, left.min(Duration::from_secs(10))) {
            Ok(t) => {
                tcp = Some(t);
                break;
            }
            Err(e) => last = format!("{} unreachable: {e}", base.label),
        }
    }
    let tcp = tcp.ok_or(last)?;
    let io = Limited { s: tcp, deadline };
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: geometer\r\nAccept: application/json\r\nConnection: close\r\n",
        base.label
    );
    let mut has_content_type = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("content-type") {
            has_content_type = true;
        }
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(p) = payload {
        if !has_content_type {
            head.push_str("Content-Type: application/json\r\n");
        }
        head.push_str(&format!("Content-Length: {}\r\n", p.len()));
    }
    head.push_str("\r\n");
    let send = |w: &mut dyn Write| -> std::io::Result<()> {
        w.write_all(head.as_bytes())?;
        if let Some(p) = payload {
            w.write_all(p.as_bytes())?;
        }
        w.flush()
    };
    let map_io = |e: std::io::Error| {
        if Instant::now() >= deadline {
            return "time budget exhausted".into();
        }
        let inner = e.get_ref().map(|i| i.to_string()).unwrap_or_else(|| e.to_string());
        format!("connection to {} failed: {inner}", base.label)
    };
    if base.tls {
        let cfg = tls_cell.get_or_init(|| tls_config(ca_file)).clone()?;
        let name = ServerName::try_from(base.host.trim_matches(['[', ']']).to_string())
            .map_err(|_| format!("{}: not a valid host name", base.label))?;
        let conn = rustls::ClientConnection::new(cfg, name).map_err(|e| e.to_string())?;
        let mut s = rustls::StreamOwned::new(conn, io);
        send(&mut s).map_err(map_io)?;
        read_http(&mut s)
    } else {
        let mut io = io;
        send(&mut io).map_err(map_io)?;
        read_http(&mut io)
    }
}

/// Read one HTTP/1.1 response: the status and the bounded body.
pub(crate) struct Resp {
    pub code: u16,
    /// Header names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Resp {
    fn header(&self, k: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }
}

/// What the gateway's `GET /models` says about one model (ADR-0032 / Explanation section 32).
#[derive(Clone, Debug, Default)]
pub(crate) struct Listed {
    pub pricing: Option<Pricing>,
    pub max_tokens_cap: Option<u32>,
    /// The price list is in another currency: the model is refused rather than misread.
    pub bad_currency: Option<String>,
}

/// USD per million tokens, as a decimal number, to micro-USD per million tokens, exactly
/// (a decimal with up to six places is an integer number of micro-USD).
fn usd_to_micros(v: &J) -> Option<u64> {
    let x = v.as_f64()?;
    (x.is_finite() && x >= 0.0).then(|| (x * 1e6).round() as u64)
}

fn read_http<R: Read>(r: R) -> Result<Resp, String> {
    use std::io::{BufRead, BufReader};
    let mut r = BufReader::new(r);
    let mut status = String::new();
    r.read_line(&mut status).map_err(|e| format!("reading response: {e}"))?;
    let code: u16 = status.split_whitespace().nth(1).and_then(|c| c.parse().ok()).ok_or("malformed status line")?;
    let (mut len, mut chunked, mut headers) = (None, false, vec![]);
    loop {
        let mut l = String::new();
        r.read_line(&mut l).map_err(|e| e.to_string())?;
        let l = l.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
            headers.push((k.clone(), v.to_string()));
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
        // Close-delimited. A TLS peer that closes without close_notify is an
        // unexpected EOF: the JSON parse below catches a cut body.
        match r.by_ref().take(MAX_RESPONSE_BYTES as u64 + 1).read_to_end(&mut body) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {}
            Err(e) => return Err(e.to_string()),
        }
        if body.len() > MAX_RESPONSE_BYTES {
            return Err("response exceeds the size limit".into());
        }
    }
    Ok(Resp { code, headers, body })
}
