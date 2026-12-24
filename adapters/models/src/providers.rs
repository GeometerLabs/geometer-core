//! Plug-and-play model provider adapters and provider catalog.
//!
//! Supports open-weight aggregators, cloud enterprise endpoints, proprietary model
//! APIs, and local servers under the same explicit consent, budget, deadline,
//! secret-scrubbing, and zero-external-dependency guarantees as [`crate::OpenAi`]:
//!
//! - **OpenRouter** (`openrouter:<model>`) — open & proprietary models via `https://openrouter.ai/api/v1`
//! - **DeepInfra** (`deepinfra:<model>`) — open-weight models via `https://api.deepinfra.com/v1/openai`
//! - **OpenAI GPT** (`openai:<model>` or `openai:<model>@<base_url>`) — `https://api.openai.com/v1`
//! - **Anthropic Claude** (`anthropic:<model>` or `claude:<model>`) — native `/v1/messages` API
//! - **Google Gemini** (`gemini:<model>`) — `https://generativelanguage.googleapis.com/v1beta/openai`
//! - **GCP Vertex AI** (`vertex:<model>` or `vertex:<model>@<project>/<location>`) — Vertex OpenAI-compat endpoint
//! - **AWS Bedrock** (`bedrock:<model>` or `bedrock:<model>@<region>`) — native Converse API with Bedrock API Key or pure-Rust AWS SigV4
//! - **Local open-weight** (`ollama:<model>`, `vllm:<model>`, `lmstudio:<model>`)

use crate::keys::{self, KeySource, Secret};
use crate::openai::{Base, Resp, http_exchange_raw, parse_base};
use crate::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use sha2::{Digest as Sha2Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const ANTHROPIC_VERSION: &str = "2023-06-01";
pub const DEFAULT_OPENAI_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_OPENROUTER_URL: &str = "https://openrouter.ai/api/v1";
pub const DEFAULT_DEEPINFRA_URL: &str = "https://api.deepinfra.com/v1/openai";
pub const DEFAULT_ANTHROPIC_URL: &str = "https://api.anthropic.com/v1";
pub const DEFAULT_GEMINI_URL: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
pub const DEFAULT_VLLM_URL: &str = "http://127.0.0.1:8000/v1";
pub const DEFAULT_LMSTUDIO_URL: &str = "http://127.0.0.1:1234/v1";
pub const DEFAULT_AWS_REGION: &str = "us-east-1";
pub const DEFAULT_GCP_LOCATION: &str = "us-central1";

/// Descriptor for a supported plug-and-play model provider.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProviderCatalogEntry {
    pub id: String,
    pub name: String,
    /// `"open_weights"`, `"proprietary"`, `"cloud_enterprise"`, or `"local"`.
    pub category: String,
    pub spec_prefix: String,
    pub default_host: String,
    pub env_vars: Vec<String>,
    pub starter_models: Vec<String>,
    pub protocol: String,
}

/// Runtime readiness probe for one provider (never exposes secret material).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProviderProbe {
    pub provider: ProviderCatalogEntry,
    pub key_configured: bool,
    pub key_source: String,
    pub consent_check_granted: bool,
    pub consent_proposals_granted: bool,
    pub local_no_consent_needed: bool,
}

/// Complete catalog of built-in plug-and-play model providers.
pub fn catalog() -> Vec<ProviderCatalogEntry> {
    vec![
        ProviderCatalogEntry {
            id: "openrouter".into(),
            name: "OpenRouter".into(),
            category: "open_weights".into(),
            spec_prefix: "openrouter:<model>".into(),
            default_host: "openrouter.ai".into(),
            env_vars: vec!["OPENROUTER_API_KEY".into()],
            starter_models: vec![
                "openrouter:meta-llama/llama-3.3-70b-instruct".into(),
                "openrouter:qwen/qwen-2.5-72b-instruct".into(),
                "openrouter:anthropic/claude-sonnet-4".into(),
                "openrouter:google/gemini-2.5-flash".into(),
            ],
            protocol: "OpenAI-compatible HTTPS".into(),
        },
        ProviderCatalogEntry {
            id: "deepinfra".into(),
            name: "DeepInfra".into(),
            category: "open_weights".into(),
            spec_prefix: "deepinfra:<model>".into(),
            default_host: "api.deepinfra.com".into(),
            env_vars: vec!["DEEPINFRA_API_KEY".into()],
            starter_models: vec![
                "deepinfra:meta-llama/Llama-3.3-70B-Instruct".into(),
                "deepinfra:Qwen/Qwen2.5-72B-Instruct".into(),
                "deepinfra:deepseek-ai/DeepSeek-V3".into(),
            ],
            protocol: "OpenAI-compatible HTTPS".into(),
        },
        ProviderCatalogEntry {
            id: "anthropic".into(),
            name: "Anthropic Claude".into(),
            category: "proprietary".into(),
            spec_prefix: "anthropic:<model>".into(),
            default_host: "api.anthropic.com".into(),
            env_vars: vec!["ANTHROPIC_API_KEY".into()],
            starter_models: vec![
                "anthropic:claude-sonnet-4-5".into(),
                "anthropic:claude-haiku-4-5".into(),
            ],
            protocol: "Anthropic Messages API".into(),
        },
        ProviderCatalogEntry {
            id: "gemini".into(),
            name: "Google Gemini".into(),
            category: "proprietary".into(),
            spec_prefix: "gemini:<model>".into(),
            default_host: "generativelanguage.googleapis.com".into(),
            env_vars: vec!["GEMINI_API_KEY".into(), "GOOGLE_API_KEY".into()],
            starter_models: vec![
                "gemini:gemini-2.5-flash".into(),
                "gemini:gemini-2.5-pro".into(),
            ],
            protocol: "Gemini OpenAI-compatible HTTPS".into(),
        },
        ProviderCatalogEntry {
            id: "openai".into(),
            name: "OpenAI GPT".into(),
            category: "proprietary".into(),
            spec_prefix: "gpt:<model>".into(),
            default_host: "api.openai.com".into(),
            env_vars: vec!["OPENAI_API_KEY".into()],
            starter_models: vec![
                "gpt:gpt-4.1-mini".into(),
                "gpt:gpt-4.1".into(),
                "gpt:o4-mini".into(),
            ],
            protocol: "OpenAI Chat Completions HTTPS".into(),
        },
        ProviderCatalogEntry {
            id: "bedrock".into(),
            name: "AWS Bedrock".into(),
            category: "cloud_enterprise".into(),
            spec_prefix: "bedrock:<model>@<region>".into(),
            default_host: format!("bedrock-runtime.{}.amazonaws.com", env_aws_region()),
            env_vars: vec![
                "AWS_BEARER_TOKEN_BEDROCK".into(),
                "AWS_ACCESS_KEY_ID".into(),
                "AWS_SECRET_ACCESS_KEY".into(),
                "AWS_REGION".into(),
            ],
            starter_models: vec![
                "bedrock:us.anthropic.claude-3-7-sonnet-20250219-v1:0".into(),
                "bedrock:amazon.nova-pro-v1:0".into(),
                "bedrock:meta.llama3-3-70b-instruct-v1:0".into(),
            ],
            protocol: "AWS Bedrock Converse (Bearer or SigV4)".into(),
        },
        ProviderCatalogEntry {
            id: "vertex".into(),
            name: "GCP Vertex AI".into(),
            category: "cloud_enterprise".into(),
            spec_prefix: "vertex:<model>@<project>/<location>".into(),
            default_host: format!("{}-aiplatform.googleapis.com", env_gcp_location()),
            env_vars: vec![
                "GOOGLE_VERTEX_ACCESS_TOKEN".into(),
                "GOOGLE_CLOUD_PROJECT".into(),
                "GOOGLE_CLOUD_LOCATION".into(),
            ],
            starter_models: vec![
                "vertex:google/gemini-2.5-flash".into(),
                "vertex:google/gemini-2.5-pro".into(),
                "vertex:meta/llama-3.3-70b-instruct-maas".into(),
            ],
            protocol: "Vertex AI OpenAPI HTTPS".into(),
        },
        ProviderCatalogEntry {
            id: "ollama".into(),
            name: "Ollama (Local)".into(),
            category: "local".into(),
            spec_prefix: "ollama:<model>".into(),
            default_host: "127.0.0.1:11434".into(),
            env_vars: vec![],
            starter_models: vec![
                "ollama:qwen3:8b".into(),
                "ollama:llama3.2:latest".into(),
            ],
            protocol: "Local loopback HTTP".into(),
        },
        ProviderCatalogEntry {
            id: "vllm".into(),
            name: "vLLM / LM Studio (Local)".into(),
            category: "local".into(),
            spec_prefix: "vllm:<model>@http://127.0.0.1:8000/v1".into(),
            default_host: "127.0.0.1:8000".into(),
            env_vars: vec![],
            starter_models: vec![
                "vllm:Qwen/Qwen2.5-32B-Instruct".into(),
                "lmstudio:local-model".into(),
            ],
            protocol: "Local OpenAI-compatible HTTP".into(),
        },
    ]
}

/// Inspect credential & consent readiness across all built-in providers without exposing secrets.
pub fn probe_providers(home: Option<&Path>) -> Vec<ProviderProbe> {
    catalog()
        .into_iter()
        .map(|entry| {
            let local = entry.category == "local";
            let env_refs: Vec<&str> = entry.env_vars.iter().map(String::as_str).collect();
            let (key_configured, key_source) = if local {
                (true, "local loopback (no API key needed)".into())
            } else if entry.id == "bedrock" {
                if let Some((_, src)) = keys::load_with_env_candidates(
                    home,
                    &entry.default_host,
                    None,
                    &["AWS_BEARER_TOKEN_BEDROCK"],
                ) {
                    (true, src.plain())
                } else if aws_sigv4_env_credentials().is_some() {
                    (true, "AWS SigV4 (AWS_ACCESS_KEY_ID + AWS_SECRET_ACCESS_KEY)".into())
                } else {
                    (false, "no key or AWS SigV4 credentials".into())
                }
            } else {
                let src = keys::source_with_env_candidates(home, &entry.default_host, None, &env_refs);
                let ok = !matches!(src, KeySource::Missing);
                (ok, src.plain())
            };
            let consent_check_granted =
                local || consent::check(home, Scope::Check, &entry.default_host, false).is_some();
            let consent_proposals_granted =
                local || consent::check(home, Scope::Proposals, &entry.default_host, false).is_some();
            ProviderProbe {
                provider: entry,
                key_configured,
                key_source,
                consent_check_granted,
                consent_proposals_granted,
                local_no_consent_needed: local,
            }
        })
        .collect()
}

/// Default provider host for a named provider prefix (used by CLI & Studio key/consent setup).
pub fn default_host_for_provider(provider_id: &str) -> Option<String> {
    let lower = provider_id.trim().to_ascii_lowercase();
    catalog()
        .into_iter()
        .find(|p| p.id == lower || (lower == "claude" && p.id == "anthropic"))
        .map(|p| p.default_host)
}

/// Clearly labeled reference pricing hints (USD micros per 1M input / output tokens)
/// used ONLY for optional UI display or estimates when a user has not configured custom
/// pricing. Runtime cost tracking remains honest (`Price::Unknown` -> `cost_unknown = true`)
/// unless configured explicitly or metered by the provider.
pub fn reference_price_hint(model: &str) -> Option<Pricing> {
    let m = model.to_ascii_lowercase();
    if m.contains("llama-3.3-70b") || m.contains("llama3-3-70b") {
        Some(Pricing { input_usd_micros_per_mtok: 230_000, output_usd_micros_per_mtok: 400_000 })
    } else if m.contains("qwen") && m.contains("72b") {
        Some(Pricing { input_usd_micros_per_mtok: 230_000, output_usd_micros_per_mtok: 400_000 })
    } else if m.contains("deepseek-v3") {
        Some(Pricing { input_usd_micros_per_mtok: 300_000, output_usd_micros_per_mtok: 880_000 })
    } else if m.contains("claude-sonnet") || m.contains("claude-3-7-sonnet") {
        Some(Pricing { input_usd_micros_per_mtok: 3_000_000, output_usd_micros_per_mtok: 15_000_000 })
    } else if m.contains("claude-haiku") {
        Some(Pricing { input_usd_micros_per_mtok: 800_000, output_usd_micros_per_mtok: 4_000_000 })
    } else if m.contains("gemini-2.5-flash") || m.contains("gemini-2.0-flash") {
        Some(Pricing { input_usd_micros_per_mtok: 150_000, output_usd_micros_per_mtok: 600_000 })
    } else if m.contains("gemini-2.5-pro") {
        Some(Pricing { input_usd_micros_per_mtok: 1_250_000, output_usd_micros_per_mtok: 10_000_000 })
    } else if m.contains("gpt-4.1-mini") || m.contains("gpt-4o-mini") {
        Some(Pricing { input_usd_micros_per_mtok: 400_000, output_usd_micros_per_mtok: 1_600_000 })
    } else if m.contains("gpt-4.1") || m.contains("gpt-4o") {
        Some(Pricing { input_usd_micros_per_mtok: 2_000_000, output_usd_micros_per_mtok: 8_000_000 })
    } else if m.contains("nova-pro") {
        Some(Pricing { input_usd_micros_per_mtok: 800_000, output_usd_micros_per_mtok: 3_200_000 })
    } else {
        None
    }
}

fn env_aws_region() -> String {
    std::env::var("AWS_REGION")
        .or_else(|_| std::env::var("AWS_DEFAULT_REGION"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_AWS_REGION.to_string())
}

fn env_gcp_location() -> String {
    std::env::var("GOOGLE_CLOUD_LOCATION")
        .or_else(|_| std::env::var("VERTEX_LOCATION"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_GCP_LOCATION.to_string())
}

fn env_gcp_project() -> Option<String> {
    std::env::var("GOOGLE_CLOUD_PROJECT")
        .or_else(|_| std::env::var("GCP_PROJECT"))
        .or_else(|_| std::env::var("VERTEX_PROJECT"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Split optional `@https://...` or `@http://...` URL suffix from a model spec body.
pub(crate) fn split_model_and_url<'a>(rest: &'a str) -> (&'a str, Option<&'a str>) {
    if let Some(at) = rest.find("@https://").or_else(|| rest.find("@http://")) {
        (&rest[..at], Some(&rest[at + 1..]))
    } else {
        (rest, None)
    }
}

/// Parse Vertex spec body: `<model>@https://...`, `<model>@<project>/<location>`, or `<model>` (from env).
pub(crate) fn resolve_vertex_spec(rest: &str) -> Result<(String, String), BackendError> {
    let (model_part, explicit_url) = split_model_and_url(rest);
    if let Some(u) = explicit_url {
        return Ok((model_part.to_string(), u.to_string()));
    }
    let (model, project, location) = if let Some((m, loc_spec)) = rest.rsplit_once('@') {
        let (proj, loc) = loc_spec.split_once('/').unwrap_or((loc_spec, DEFAULT_GCP_LOCATION));
        (m.trim(), proj.trim().to_string(), loc.trim().to_string())
    } else {
        let proj = env_gcp_project().ok_or_else(|| {
            BackendError::Unavailable(
                "GCP Vertex AI requires a project: pass vertex:<model>@<project>/<location> or set GOOGLE_CLOUD_PROJECT".into(),
            )
        })?;
        (rest.trim(), proj, env_gcp_location())
    };
    if model.is_empty() || project.is_empty() || location.is_empty() {
        return Err(BackendError::Refused(
            "expected vertex:<model>@<project>/<location> (for example vertex:google/gemini-2.5-flash@my-proj/us-central1)".into(),
        ));
    }
    let url = format!(
        "https://{location}-aiplatform.googleapis.com/v1/projects/{project}/locations/{location}/endpoints/openapi"
    );
    Ok((model.to_string(), url))
}

/// Parse Bedrock spec body: `<model>@https://...`, `<model>@<region>`, or `<model>` (from `AWS_REGION`).
pub(crate) fn resolve_bedrock_spec(rest: &str) -> Result<(String, String, String), BackendError> {
    let (model_part, explicit_url) = split_model_and_url(rest);
    if let Some(u) = explicit_url {
        return Ok((model_part.trim().to_string(), env_aws_region(), u.to_string()));
    }
    let (model, region) = if let Some((m, r)) = rest.rsplit_once('@') {
        (m.trim(), r.trim().to_string())
    } else {
        (rest.trim(), env_aws_region())
    };
    if model.is_empty() || region.is_empty() {
        return Err(BackendError::Refused(
            "expected bedrock:<model>@<region> (for example bedrock:amazon.nova-pro-v1:0@us-east-1)".into(),
        ));
    }
    let url = format!("https://bedrock-runtime.{region}.amazonaws.com");
    Ok((model.to_string(), region, url))
}

fn validate_remote_base(
    base_url: &str,
    model: &str,
    cfg: &ProviderConfig,
) -> Result<(Base, bool), BackendError> {
    use BackendError::Refused;
    if model.trim().is_empty() {
        return Err(Refused("no model name in provider specification".into()));
    }
    if cloud_name(model) {
        return Err(Refused(format!(
            "refusing {model}: a cloud-tagged Ollama model sends repository text off this machine"
        )));
    }
    if let Some(c) = &cfg.hosted.connect_to {
        let host = c.rsplit_once(':').map_or(c.as_str(), |(h, _)| h).trim_matches(['[', ']']);
        if !loopback(host) {
            return Err(Refused(format!(
                "refusing to connect to {c}: the testing override is for loopback addresses only"
            )));
        }
    }
    let base = parse_base(base_url.trim()).map_err(Refused)?;
    let local = loopback(&base.host);
    if !base.tls && !local {
        return Err(Refused(format!(
            "refusing {base_url}: plain http is only allowed for a server on this machine; use https"
        )));
    }
    if !local && consent::check(cfg.home.as_deref(), cfg.scope, &base.label, cfg.hosted.allow).is_none() {
        return Err(Refused(consent::refusal(cfg.scope, &base.label, model)));
    }
    Ok((base, local))
}

fn status_error_words(label: &str, code: u16, v: Option<&J>, scrub: &dyn Fn(&str) -> String) -> String {
    let said = v
        .and_then(|v| {
            v["error"]["message"]
                .as_str()
                .or_else(|| v["message"].as_str())
                .or_else(|| v["error"].as_str())
        })
        .map(|m| m.chars().take(160).collect::<String>());
    let base = match code {
        401 | 403 => format!("{label} rejected credentials (status {code}); verify API key or IAM policy"),
        402 => format!("{label} returned payment required (status 402)"),
        404 => format!("{label} has no such model or endpoint (status 404)"),
        429 => format!("{label} is rate limiting or out of quota (status 429)"),
        500.. => format!("{label} had an internal error (status {code})"),
        _ => format!("{label} refused the request (status {code})"),
    };
    scrub(&match said {
        Some(m) if !matches!(code, 401 | 403) => format!("{base}: {m}"),
        _ => base,
    })
}

fn compute_usage_cost(usage: &mut Usage, price: Price) {
    match price {
        Price::Free => {}
        Price::PerMtok { input, output } => {
            usage.cost_usd_micros =
                (usage.prompt_tokens as u64 * input + usage.output_tokens as u64 * output).div_ceil(1_000_000);
        }
        Price::Unknown => usage.cost_unknown = true,
    }
}

// ============================================================================
// Anthropic Claude Native Messages API Adapter (`anthropic:<model>`, `claude:<model>`)
// ============================================================================

/// Native Anthropic Messages API provider (`POST /v1/messages`).
pub struct Anthropic {
    pub(crate) model: String,
    pub(crate) base: Base,
    pub(crate) url: String,
    pub(crate) key: Option<Secret>,
    pub(crate) key_source: KeySource,
    pub(crate) ca_file: Option<PathBuf>,
    pub(crate) connect_to: Option<String>,
    pub(crate) configured: Option<Pricing>,
    pub(crate) tls: OnceLock<Result<Arc<rustls::ClientConfig>, String>>,
}

impl std::fmt::Debug for Anthropic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Anthropic")
            .field("model", &self.model)
            .field("url", &self.url)
            .field("key", &self.key_source)
            .finish()
    }
}

pub(crate) fn build_anthropic(rest: &str, cfg: &ProviderConfig) -> Result<Box<dyn Provider>, BackendError> {
    let (model, explicit_url) = split_model_and_url(rest);
    let base_url = explicit_url.unwrap_or(DEFAULT_ANTHROPIC_URL);
    let (base, local) = validate_remote_base(base_url, model, cfg)?;
    let home = cfg.home.as_deref();
    let (key, key_source) = match (
        &cfg.hosted.api_key,
        keys::load_with_env_candidates(home, &base.label, cfg.hosted.key_env.as_deref(), &["ANTHROPIC_API_KEY"]),
    ) {
        (Some(k), _) => (Some(k.clone()), KeySource::Env("(given by the caller)".into())),
        (None, Some((k, s))) => (Some(k), s),
        (None, None) => (None, KeySource::Missing),
    };
    if key.is_none() && !local {
        return Err(BackendError::Unavailable(format!(
            "there is no API key for {}: set ANTHROPIC_API_KEY (or {}) or save it in Geometer Studio",
            base.label,
            cfg.hosted.key_env.as_deref().unwrap_or(keys::ENV_KEY)
        )));
    }
    let scheme = if base.tls { "https" } else { "http" };
    Ok(Box::new(Anthropic {
        model: model.to_string(),
        url: format!("{scheme}://{}{}", base.label, base.prefix),
        configured: cfg.hosted.pricing.or_else(|| pricing::configured(home, &base.label, model)),
        base,
        key,
        key_source,
        ca_file: cfg.hosted.ca_file.clone(),
        connect_to: cfg.hosted.connect_to.clone(),
        tls: Default::default(),
    }))
}

impl Anthropic {
    fn scrub(&self, s: &str) -> String {
        match &self.key {
            Some(k) => keys::scrub(s, k.expose()),
            None => s.to_string(),
        }
    }

    fn price_now(&self) -> Price {
        if let Some(p) = self.configured {
            Price::PerMtok { input: p.input_usd_micros_per_mtok, output: p.output_usd_micros_per_mtok }
        } else if loopback(&self.base.host) {
            Price::Free
        } else {
            Price::Unknown
        }
    }

    fn call(&self, body: &J, est_prompt: u32, budget: &Budget) -> Result<(J, Usage), Outcome> {
        let start = Instant::now();
        let deadline = start + Duration::from_millis(budget.timeout_ms);
        let path = format!("{}/messages", self.base.prefix);
        let payload = body.to_string();
        let mut headers = vec![("anthropic-version".into(), ANTHROPIC_VERSION.into())];
        if let Some(k) = &self.key {
            headers.push(("x-api-key".into(), k.expose().to_string()));
        }
        let resp = match http_exchange_raw(
            &self.base,
            self.connect_to.as_deref(),
            self.ca_file.as_deref(),
            &self.tls,
            "POST",
            &path,
            &headers,
            Some(&payload),
            deadline,
        ) {
            Ok(r) => r,
            Err(e) if Instant::now() >= deadline => {
                return Err(Outcome::OverBudget {
                    reason: format!("no answer within {} ms ({})", budget.timeout_ms, self.scrub(&e)),
                    usage: None,
                });
            }
            Err(e) => return Err(Outcome::Unavailable { reason: self.scrub(&e) }),
        };
        let v: Result<J, _> = serde_json::from_slice(&resp.body);
        if !(200..300).contains(&resp.code) {
            return Err(Outcome::Unavailable {
                reason: status_error_words(&self.base.label, resp.code, v.ok().as_ref(), &|s| self.scrub(s)),
            });
        }
        let v = v.map_err(|_| Outcome::Unavailable {
            reason: format!("status {}: response is not JSON", resp.code),
        })?;
        let pt = v["usage"]["input_tokens"].as_u64();
        let ct = v["usage"]["output_tokens"].as_u64();
        let mut usage = Usage {
            prompt_tokens: pt.map_or(est_prompt, |n| n as u32),
            output_tokens: ct.map_or(0, |n| n as u32),
            estimated: pt.is_none() || ct.is_none(),
            wall_ms: start.elapsed().as_millis() as u64,
            cost_usd_micros: 0,
            cost_unknown: false,
        };
        compute_usage_cost(&mut usage, self.price_now());
        Ok((v, usage))
    }
}

fn openai_tools_to_anthropic(tools: &J) -> Vec<J> {
    tools
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let f = t.get("function").unwrap_or(t);
            let name = f["name"].as_str()?;
            Some(json!({
                "name": name,
                "description": f["description"].as_str().unwrap_or(""),
                "input_schema": f.get("parameters").cloned().unwrap_or_else(|| json!({"type": "object", "properties": {}})),
            }))
        })
        .collect()
}

fn openai_messages_to_anthropic(messages: &[J]) -> (Option<String>, Vec<J>) {
    let mut system_parts = Vec::new();
    let mut out = Vec::new();
    for m in messages {
        let role = m["role"].as_str().unwrap_or("user");
        match role {
            "system" => {
                if let Some(s) = m["content"].as_str() {
                    system_parts.push(s.to_string());
                }
            }
            "tool" => {
                let id = m["tool_call_id"].as_str().unwrap_or("tool_call");
                let content = m["content"].as_str().unwrap_or("");
                out.push(json!({
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": id,
                        "content": content,
                    }]
                }));
            }
            "assistant" => {
                let mut blocks = Vec::new();
                if let Some(s) = m["content"].as_str().filter(|s| !s.is_empty()) {
                    blocks.push(json!({"type": "text", "text": s}));
                }
                for (idx, c) in m["tool_calls"].as_array().into_iter().flatten().enumerate() {
                    let id = c["id"].as_str().map(str::to_string).unwrap_or_else(|| format!("call_{idx}"));
                    let name = c["function"]["name"].as_str().unwrap_or("tool");
                    let input = match &c["function"]["arguments"] {
                        J::String(s) => serde_json::from_str(s).unwrap_or_else(|_| json!({})),
                        other => other.clone(),
                    };
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": id,
                        "name": name,
                        "input": input,
                    }));
                }
                if blocks.is_empty() {
                    blocks.push(json!({"type": "text", "text": ""}));
                }
                out.push(json!({"role": "assistant", "content": blocks}));
            }
            _ => {
                let content = m["content"].as_str().unwrap_or("");
                out.push(json!({"role": "user", "content": content}));
            }
        }
    }
    let sys = (!system_parts.is_empty()).then(|| system_parts.join("\n\n"));
    (sys, out)
}

impl Provider for Anthropic {
    fn backend(&self) -> &str {
        "anthropic"
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn endpoint(&self) -> Option<&str> {
        Some(&self.url)
    }
    fn identity(&self) -> String {
        format!("anthropic:{}/{}", self.base.label, self.model)
    }
    fn price(&self) -> Price {
        self.price_now()
    }
    fn complete(&self, req: &Request, budget: &Budget) -> Outcome {
        if let Some(o) = precheck(self, req, budget) {
            return o;
        }
        let mut body = json!({
            "model": self.model,
            "max_tokens": budget.max_output_tokens,
            "temperature": 0,
            "messages": [{"role": "user", "content": req.prompt}],
        });
        if !req.system.is_empty() {
            body["system"] = json!(req.system);
        }
        let est = estimate_tokens(&req.system) + estimate_tokens(&req.prompt);
        match self.call(&body, est, budget) {
            Ok((v, usage)) => {
                if v["stop_reason"] == "max_tokens" {
                    return Outcome::OverBudget {
                        reason: format!("output stopped at the limit of {} tokens", budget.max_output_tokens),
                        usage: Some(usage),
                    };
                }
                let text: String = v["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten())
                    .collect::<Vec<_>>()
                    .join("\n");
                if text.is_empty() {
                    Outcome::Unavailable { reason: "the answer has no text content".into() }
                } else {
                    Outcome::Completed { text: self.scrub(text.trim()), usage }
                }
            }
            Err(o) => o,
        }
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
        let (system, wire_msgs) = openai_messages_to_anthropic(messages);
        let mut body = json!({
            "model": self.model,
            "max_tokens": budget.max_output_tokens,
            "temperature": 0,
            "messages": wire_msgs,
        });
        if let Some(sys) = system {
            body["system"] = json!(sys);
        }
        let anth_tools = openai_tools_to_anthropic(tools);
        if !anth_tools.is_empty() {
            body["tools"] = J::from(anth_tools);
        }
        match self.call(&body, estimate_tokens(&est.prompt), budget) {
            Ok((v, usage)) => {
                if v["stop_reason"] == "max_tokens" {
                    return Outcome::OverBudget {
                        reason: format!("output stopped at the limit of {} tokens", budget.max_output_tokens),
                        usage: Some(usage),
                    };
                }
                let mut texts = Vec::new();
                let mut calls = Vec::new();
                for block in v["content"].as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("text") => {
                            if let Some(t) = block["text"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                                texts.push(t.to_string());
                            }
                        }
                        Some("tool_use") => {
                            calls.push(json!({
                                "name": block["name"],
                                "arguments": block["input"],
                            }));
                        }
                        _ => {}
                    }
                }
                let content = (!texts.is_empty()).then(|| texts.join("\n"));
                Outcome::Completed {
                    text: self.scrub(&json!({"content": content, "tool_calls": calls}).to_string()),
                    usage,
                }
            }
            Err(o) => o,
        }
    }
}

// ============================================================================
// AWS Bedrock Native Converse API Adapter (`bedrock:<model>@<region>`)
// Supports both Bedrock API Keys (`AWS_BEARER_TOKEN_BEDROCK`) and pure-Rust SigV4
// ============================================================================

/// AWS SigV4 IAM credentials (never logged or serialized).
#[derive(Clone)]
pub struct AwsCredentials {
    pub access_key_id: Secret,
    pub secret_access_key: Secret,
    pub session_token: Option<Secret>,
}

impl std::fmt::Debug for AwsCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsCredentials")
            .field("access_key_id", &"***")
            .field("has_session_token", &self.session_token.is_some())
            .finish()
    }
}

#[derive(Clone, Debug)]
pub(crate) enum BedrockAuth {
    Bearer(Secret),
    SigV4(AwsCredentials),
    NoneLocal,
}

/// Native AWS Bedrock Converse API provider (`POST /model/<model>/converse`).
pub struct Bedrock {
    pub(crate) model: String,
    pub(crate) region: String,
    pub(crate) base: Base,
    pub(crate) url: String,
    pub(crate) auth: BedrockAuth,
    pub(crate) ca_file: Option<PathBuf>,
    pub(crate) connect_to: Option<String>,
    pub(crate) configured: Option<Pricing>,
    pub(crate) tls: OnceLock<Result<Arc<rustls::ClientConfig>, String>>,
}

impl std::fmt::Debug for Bedrock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bedrock")
            .field("model", &self.model)
            .field("region", &self.region)
            .field("url", &self.url)
            .finish()
    }
}

fn aws_sigv4_env_credentials() -> Option<AwsCredentials> {
    let ak = std::env::var("AWS_ACCESS_KEY_ID").ok()?;
    let sk = std::env::var("AWS_SECRET_ACCESS_KEY").ok()?;
    let ak = ak.trim();
    let sk = sk.trim();
    if ak.is_empty() || sk.is_empty() {
        return None;
    }
    let st = std::env::var("AWS_SESSION_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(Secret::new);
    Some(AwsCredentials {
        access_key_id: Secret::new(ak),
        secret_access_key: Secret::new(sk),
        session_token: st,
    })
}

pub(crate) fn build_bedrock(rest: &str, cfg: &ProviderConfig) -> Result<Box<dyn Provider>, BackendError> {
    let (model, region, base_url) = resolve_bedrock_spec(rest)?;
    let (base, local) = validate_remote_base(&base_url, &model, cfg)?;
    let home = cfg.home.as_deref();
    let auth = if let Some(k) = &cfg.hosted.api_key {
        BedrockAuth::Bearer(k.clone())
    } else if let Some((k, _)) = keys::load_with_env_candidates(
        home,
        &base.label,
        cfg.hosted.key_env.as_deref(),
        &["AWS_BEARER_TOKEN_BEDROCK"],
    ) {
        BedrockAuth::Bearer(k)
    } else if let Some(creds) = aws_sigv4_env_credentials() {
        BedrockAuth::SigV4(creds)
    } else if local {
        BedrockAuth::NoneLocal
    } else {
        return Err(BackendError::Unavailable(format!(
            "no AWS Bedrock credentials for {}: set AWS_BEARER_TOKEN_BEDROCK or AWS_ACCESS_KEY_ID + AWS_SECRET_ACCESS_KEY",
            base.label
        )));
    };
    let scheme = if base.tls { "https" } else { "http" };
    Ok(Box::new(Bedrock {
        model: model.clone(),
        region,
        url: format!("{scheme}://{}{}", base.label, base.prefix),
        configured: cfg.hosted.pricing.or_else(|| pricing::configured(home, &base.label, &model)),
        base,
        auth,
        ca_file: cfg.hosted.ca_file.clone(),
        connect_to: cfg.hosted.connect_to.clone(),
        tls: Default::default(),
    }))
}

/// Pure-Rust RFC 2104 HMAC-SHA256 using workspace `sha2`.
pub(crate) fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        let digest = Sha256::digest(key);
        k[..32].copy_from_slice(&digest);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut i_pad = [0x36u8; BLOCK];
    let mut o_pad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        i_pad[i] ^= k[i];
        o_pad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(i_pad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(o_pad);
    outer.update(inner_hash);
    outer.finalize().into()
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Percent-encode an AWS path segment according to SigV4 URI encoding rules.
pub(crate) fn aws_uri_encode_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        let unreserved =
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Format a Unix timestamp into `(YYYYMMDDTHHMMSSZ, YYYYMMDD)` UTC strings.
fn utc_amz_timestamps(unix_secs: u64) -> (String, String) {
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    let date_stamp = format!("{year:04}{m:02}{d:02}");
    let amz_date = format!("{date_stamp}T{hour:02}{min:02}{sec:02}Z");
    (amz_date, date_stamp)
}

/// Produce AWS Signature Version 4 headers for a Bedrock Runtime POST request.
pub(crate) fn sign_aws_sigv4(
    creds: &AwsCredentials,
    region: &str,
    service: &str,
    host: &str,
    canonical_uri: &str,
    payload: &str,
    unix_secs: u64,
) -> Vec<(String, String)> {
    let (amz_date, date_stamp) = utc_amz_timestamps(unix_secs);
    let payload_hash = sha256_hex(payload.as_bytes());

    let mut signed_pairs = vec![
        ("content-type", "application/json".to_string()),
        ("host", host.to_ascii_lowercase()),
        ("x-amz-content-sha256", payload_hash.clone()),
        ("x-amz-date", amz_date.clone()),
    ];
    if let Some(tok) = &creds.session_token {
        signed_pairs.push(("x-amz-security-token", tok.expose().to_string()));
    }
    signed_pairs.sort_by(|a, b| a.0.cmp(b.0));

    let canonical_headers: String =
        signed_pairs.iter().map(|(k, v)| format!("{k}:{}\n", v.trim())).collect();
    let signed_headers: String =
        signed_pairs.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(";");

    let canonical_request = format!(
        "POST\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );
    let scope = format!("{date_stamp}/{region}/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256(format!("AWS4{}", creds.secret_access_key.expose()).as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        creds.access_key_id.expose()
    );
    let mut headers = vec![
        ("Content-Type".into(), "application/json".into()),
        ("X-Amz-Date".into(), amz_date),
        ("X-Amz-Content-Sha256".into(), payload_hash),
        ("Authorization".into(), authorization),
    ];
    if let Some(tok) = &creds.session_token {
        headers.push(("X-Amz-Security-Token".into(), tok.expose().to_string()));
    }
    headers
}

impl Bedrock {
    fn scrub(&self, s: &str) -> String {
        match &self.auth {
            BedrockAuth::Bearer(k) => keys::scrub(s, k.expose()),
            BedrockAuth::SigV4(c) => {
                let s = keys::scrub(s, c.secret_access_key.expose());
                let s = keys::scrub(&s, c.access_key_id.expose());
                match &c.session_token {
                    Some(t) => keys::scrub(&s, t.expose()),
                    None => s,
                }
            }
            BedrockAuth::NoneLocal => s.to_string(),
        }
    }

    fn price_now(&self) -> Price {
        if let Some(p) = self.configured {
            Price::PerMtok { input: p.input_usd_micros_per_mtok, output: p.output_usd_micros_per_mtok }
        } else if loopback(&self.base.host) {
            Price::Free
        } else {
            Price::Unknown
        }
    }

    fn call(&self, body: &J, est_prompt: u32, budget: &Budget) -> Result<(J, Usage), Outcome> {
        let start = Instant::now();
        let deadline = start + Duration::from_millis(budget.timeout_ms);
        let encoded_model = aws_uri_encode_segment(&self.model);
        let path = format!("{}/model/{encoded_model}/converse", self.base.prefix);
        // SigV4 canonical URI double-encodes path segments that already contain `%` for AWS services other than S3.
        let canonical_uri = format!(
            "{}/model/{}/converse",
            self.base.prefix,
            aws_uri_encode_segment(&encoded_model)
        );
        let payload = body.to_string();
        let headers = match &self.auth {
            BedrockAuth::Bearer(k) => vec![("Authorization".into(), format!("Bearer {}", k.expose()))],
            BedrockAuth::SigV4(c) => {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                sign_aws_sigv4(c, &self.region, "bedrock", &self.base.label, &canonical_uri, &payload, now)
            }
            BedrockAuth::NoneLocal => vec![],
        };
        let resp: Resp = match http_exchange_raw(
            &self.base,
            self.connect_to.as_deref(),
            self.ca_file.as_deref(),
            &self.tls,
            "POST",
            &path,
            &headers,
            Some(&payload),
            deadline,
        ) {
            Ok(r) => r,
            Err(e) if Instant::now() >= deadline => {
                return Err(Outcome::OverBudget {
                    reason: format!("no answer within {} ms ({})", budget.timeout_ms, self.scrub(&e)),
                    usage: None,
                });
            }
            Err(e) => return Err(Outcome::Unavailable { reason: self.scrub(&e) }),
        };
        let v: Result<J, _> = serde_json::from_slice(&resp.body);
        if !(200..300).contains(&resp.code) {
            return Err(Outcome::Unavailable {
                reason: status_error_words(&self.base.label, resp.code, v.ok().as_ref(), &|s| self.scrub(s)),
            });
        }
        let v = v.map_err(|_| Outcome::Unavailable {
            reason: format!("status {}: response is not JSON", resp.code),
        })?;
        let pt = v["usage"]["inputTokens"].as_u64();
        let ct = v["usage"]["outputTokens"].as_u64();
        let mut usage = Usage {
            prompt_tokens: pt.map_or(est_prompt, |n| n as u32),
            output_tokens: ct.map_or(0, |n| n as u32),
            estimated: pt.is_none() || ct.is_none(),
            wall_ms: start.elapsed().as_millis() as u64,
            cost_usd_micros: 0,
            cost_unknown: false,
        };
        compute_usage_cost(&mut usage, self.price_now());
        Ok((v, usage))
    }
}

impl Provider for Bedrock {
    fn backend(&self) -> &str {
        "bedrock"
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn endpoint(&self) -> Option<&str> {
        Some(&self.url)
    }
    fn identity(&self) -> String {
        format!("bedrock:{}/{}", self.base.label, self.model)
    }
    fn price(&self) -> Price {
        self.price_now()
    }
    fn complete(&self, req: &Request, budget: &Budget) -> Outcome {
        if let Some(o) = precheck(self, req, budget) {
            return o;
        }
        let mut body = json!({
            "messages": [{"role": "user", "content": [{"text": req.prompt}]}],
            "inferenceConfig": {
                "maxTokens": budget.max_output_tokens,
                "temperature": 0.0,
            }
        });
        if !req.system.is_empty() {
            body["system"] = json!([{"text": req.system}]);
        }
        let est = estimate_tokens(&req.system) + estimate_tokens(&req.prompt);
        match self.call(&body, est, budget) {
            Ok((v, usage)) => {
                if v["stopReason"] == "max_tokens" {
                    return Outcome::OverBudget {
                        reason: format!("output stopped at the limit of {} tokens", budget.max_output_tokens),
                        usage: Some(usage),
                    };
                }
                let text: String = v["output"]["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                if text.is_empty() {
                    Outcome::Unavailable { reason: "the Bedrock answer has no text content".into() }
                } else {
                    Outcome::Completed { text: self.scrub(text.trim()), usage }
                }
            }
            Err(o) => o,
        }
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
        let mut system = Vec::new();
        let mut wire = Vec::new();
        for m in messages {
            match m["role"].as_str().unwrap_or("user") {
                "system" => {
                    if let Some(s) = m["content"].as_str() {
                        system.push(json!({"text": s}));
                    }
                }
                "tool" => {
                    let id = m["tool_call_id"].as_str().unwrap_or("tool_call");
                    let content = m["content"].as_str().unwrap_or("");
                    wire.push(json!({
                        "role": "user",
                        "content": [{
                            "toolResult": {
                                "toolUseId": id,
                                "content": [{"text": content}]
                            }
                        }]
                    }));
                }
                "assistant" => {
                    let mut blocks = Vec::new();
                    if let Some(s) = m["content"].as_str().filter(|s| !s.is_empty()) {
                        blocks.push(json!({"text": s}));
                    }
                    for (idx, c) in m["tool_calls"].as_array().into_iter().flatten().enumerate() {
                        let id = c["id"].as_str().map(str::to_string).unwrap_or_else(|| format!("call_{idx}"));
                        let name = c["function"]["name"].as_str().unwrap_or("tool");
                        let input = match &c["function"]["arguments"] {
                            J::String(s) => serde_json::from_str(s).unwrap_or_else(|_| json!({})),
                            other => other.clone(),
                        };
                        blocks.push(json!({
                            "toolUse": {
                                "toolUseId": id,
                                "name": name,
                                "input": input,
                            }
                        }));
                    }
                    wire.push(json!({"role": "assistant", "content": blocks}));
                }
                _ => {
                    wire.push(json!({
                        "role": "user",
                        "content": [{"text": m["content"].as_str().unwrap_or("")}]
                    }));
                }
            }
        }
        let mut body = json!({
            "messages": wire,
            "inferenceConfig": {
                "maxTokens": budget.max_output_tokens,
                "temperature": 0.0,
            }
        });
        if !system.is_empty() {
            body["system"] = J::from(system);
        }
        let bedrock_tools: Vec<J> = tools
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| {
                let f = t.get("function").unwrap_or(t);
                let name = f["name"].as_str()?;
                Some(json!({
                    "toolSpec": {
                        "name": name,
                        "description": f["description"].as_str().unwrap_or(""),
                        "inputSchema": {
                            "json": f.get("parameters").cloned().unwrap_or_else(|| json!({"type": "object", "properties": {}}))
                        }
                    }
                }))
            })
            .collect();
        if !bedrock_tools.is_empty() {
            body["toolConfig"] = json!({"tools": bedrock_tools});
        }
        match self.call(&body, estimate_tokens(&est.prompt), budget) {
            Ok((v, usage)) => {
                if v["stopReason"] == "max_tokens" {
                    return Outcome::OverBudget {
                        reason: format!("output stopped at the limit of {} tokens", budget.max_output_tokens),
                        usage: Some(usage),
                    };
                }
                let mut texts = Vec::new();
                let mut calls = Vec::new();
                for block in v["output"]["message"]["content"].as_array().into_iter().flatten() {
                    if let Some(t) = block["text"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                        texts.push(t.to_string());
                    }
                    if let Some(tu) = block.get("toolUse") {
                        calls.push(json!({
                            "name": tu["name"],
                            "arguments": tu["input"],
                        }));
                    }
                }
                let content = (!texts.is_empty()).then(|| texts.join("\n"));
                Outcome::Completed {
                    text: self.scrub(&json!({"content": content, "tool_calls": calls}).to_string()),
                    usage,
                }
            }
            Err(o) => o,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_matches_rfc4231_test_case_2() {
        // RFC 4231 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex::encode(mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn sigv4_produces_well_formed_authorization_and_date() {
        let creds = AwsCredentials {
            access_key_id: Secret::new("AKIAIOSFODNN7EXAMPLE"),
            secret_access_key: Secret::new("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"),
            session_token: None,
        };
        let hdrs = sign_aws_sigv4(
            &creds,
            "us-east-1",
            "bedrock",
            "bedrock-runtime.us-east-1.amazonaws.com",
            "/model/amazon.nova-pro-v1%253A0/converse",
            "{}",
            1_700_000_000,
        );
        let auth = hdrs.iter().find(|(k, _)| k == "Authorization").map(|(_, v)| v.as_str()).unwrap();
        let amz_date = hdrs.iter().find(|(k, _)| k == "X-Amz-Date").map(|(_, v)| v.as_str()).unwrap();
        assert_eq!(amz_date, "20231114T221320Z");
        assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20231114/us-east-1/bedrock/aws4_request,"));
        assert!(auth.contains("SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date, Signature="));
        // Signature must be 64 lowercase hex characters.
        let sig = auth.rsplit_once("Signature=").unwrap().1;
        assert_eq!(sig.len(), 64);
        assert!(sig.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn vertex_and_bedrock_spec_parsers_handle_explicit_and_override_urls() {
        let (m, url) = resolve_vertex_spec("google/gemini-2.5-flash@acme-prod/europe-west4").unwrap();
        assert_eq!(m, "google/gemini-2.5-flash");
        assert_eq!(
            url,
            "https://europe-west4-aiplatform.googleapis.com/v1/projects/acme-prod/locations/europe-west4/endpoints/openapi"
        );
        let (bm, region, burl) = resolve_bedrock_spec("amazon.nova-pro-v1:0@ap-south-1").unwrap();
        assert_eq!(bm, "amazon.nova-pro-v1:0");
        assert_eq!(region, "ap-south-1");
        assert_eq!(burl, "https://bedrock-runtime.ap-south-1.amazonaws.com");
    }

    #[test]
    fn catalog_covers_all_core_open_proprietary_and_cloud_providers() {
        let ids: Vec<String> = catalog().into_iter().map(|c| c.id).collect();
        for required in ["openrouter", "deepinfra", "anthropic", "gemini", "openai", "bedrock", "vertex", "ollama", "vllm"] {
            assert!(ids.iter().any(|x| x == required), "missing provider {required}");
        }
    }
}
