//! Which outside services the project is configured to reach.
//!
//! Evidence is the planned service configuration (Compose `environment`, or
//! the environment a virtual service takes from `.env.example`-style files and
//! the Dockerfile): every variable whose value is an http(s) URL to a host that
//! is not another planned service. A variable named for a model provider is a
//! model endpoint, everything else a tool endpoint. https endpoints (a setting, a
//! client library's default, a constant in the code) are TLS endpoints since R11
//! (ADR-0022): the environment answers them with a TLS-terminating gateway and a
//! test CA it injects into the containers' trust. What TLS interception cannot
//! serve (a pinned certificate, mutual TLS, an HTTP/2-only client, a port other
//! than 443) stays reported as unresolved with the reason, never bound.

use crate::util::{Url, parse_url};
use crate::{Conf, Declared, Fact, Project, QuestionItem, fact};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq)]
pub struct ToolEp {
    pub id: String,
    pub host: String,
    pub port: Option<u16>,
    pub base_path: String,
    /// (service, variable) pairs that name this host.
    pub keys: Vec<(String, String)>,
    pub provider: Option<String>,
    /// The URL named an MCP endpoint (`.../mcp`): its path.
    pub mcp_hint: Option<String>,
    pub at: String,
    /// The agent calls this host over `https://` (R11): the tool is bound on port 443 with `tls = true`.
    pub tls: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelEp {
    pub id: String,
    pub host: String,
    pub port: Option<u16>,
    pub base_path: String,
    pub keys: Vec<(String, String)>,
    pub at: String,
    pub tls: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Endpoints {
    pub tools: Vec<ToolEp>,
    pub models: Vec<ModelEp>,
    /// https endpoints TLS interception cannot serve (host, why): reported, not bound.
    pub tls: Vec<(String, String)>,
    pub facts: Vec<Fact>,
    pub unresolved: Vec<QuestionItem>,
}

/// What is known about a host while endpoints are collected: port, base path, (service, variable) keys, first location.
type Seen = (Option<u16>, String, Vec<(String, String)>, String);

const MODEL_WORDS: &[&str] =
    &["MODEL", "OPENAI", "ANTHROPIC", "LLM", "GEMINI", "LITELLM", "OLLAMA", "COMPLETION", "INFERENCE"];
const MODEL_HOSTS: &[&str] = &[
    "api.openai.com",
    "api.anthropic.com",
    "generativelanguage.googleapis.com",
    "openrouter.ai",
    "api.mistral.ai",
    "api.groq.com",
];
/// Generic host labels that say nothing about the service.
const GENERIC: &[&str] = &["api", "www", "mcp", "rest", "v1", "gateway", "example", "local", "localhost", "internal"];

pub fn is_model_key(key: &str, host: &str) -> bool {
    let k = key.to_ascii_uppercase();
    MODEL_WORDS.iter().any(|w| k.contains(w)) || MODEL_HOSTS.contains(&host)
}

/// Whether an endpoint is a model's: a variable named for one, a known model host, a host named
/// `model`/`llm`, or the OpenAI-compatible base path `/v1` on a host no provider description claims.
pub fn is_model_endpoint(key: &str, host: &str, path: &str) -> bool {
    if is_model_key(key, host) {
        return true;
    }
    let label = host.split('.').next().unwrap_or("");
    if matches!(label, "model" | "models" | "llm" | "inference" | "openai" | "chat") {
        return true;
    }
    path.trim_end_matches('/').ends_with("/v1") && crate::providers::detect(host, [key], path).is_none()
}

/// (variable, URL) pairs of a service's environment, with host-only settings joined to their
/// protocol (`GHE_HOST=github.example` + `GHE_PROTOCOL=http`) and URL literals in files baked
/// into the image (Dockerfile heredocs: agent configuration such as `"url": "http://tools.example/mcp"`).
pub fn env_urls(root: &std::path::Path, s: &crate::Svc) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for (k, v) in &s.env {
        if parse_url(v).is_some() {
            out.push((k.clone(), v.clone()));
        } else if (k.ends_with("_HOST") || k.ends_with("_HOSTNAME") || k.ends_with("_DOMAIN"))
            && crate::re!(r"^[A-Za-z0-9][A-Za-z0-9.\-]*(?::\d+)?$").is_match(v)
            && (v.contains('.') || v.contains(':'))
        {
            let stem = k.trim_end_matches("_HOSTNAME").trim_end_matches("_DOMAIN").trim_end_matches("_HOST");
            let proto = ["_PROTOCOL", "_SCHEME"]
                .iter()
                .find_map(|suf| s.env.get(&format!("{stem}{suf}")))
                .map(|p| p.trim_end_matches("://").to_string());
            // Without an explicit protocol the client would use https, which cannot be simulated.
            out.push((k.clone(), format!("{}://{v}", proto.unwrap_or_else(|| "https".into()))));
        }
    }
    if let Some(d) = &s.dockerfile {
        let ctx = s.context.clone().unwrap_or_default();
        let p = std::path::Path::new(d);
        let text = crate::util::read(&if p.is_absolute() { p.to_path_buf() } else { root.join(&ctx).join(d) });
        if let Some(t) = text {
            let img = crate::tasks::parse_dockerfile(&t);
            for (k, v) in img.env_urls {
                if parse_url(&v).is_some() {
                    out.push((k, v));
                }
            }
            for (dest, body) in &img.drivers {
                for c in crate::re!(r#"["']?([A-Za-z_][A-Za-z0-9_]*)["']?\s*[:=]\s*["'](https?://[^"'\s]+)["']"#)
                    .captures_iter(body)
                {
                    out.push((format!("{}:{}", dest, &c[1]), c[2].to_string()));
                }
            }
        }
    }
    out
}

/// Providers the settings already point at (an enterprise host named by a `GITHUB_API_URL` setting).
fn bound_providers(maps: [&BTreeMap<String, Seen>; 2]) -> BTreeSet<&'static str> {
    maps.iter()
        .flat_map(|m| m.iter())
        .filter_map(|(h, (_, path, keys, _))| {
            crate::providers::detect(h, keys.iter().map(|k| k.1.as_str()), path).map(|p| p.provider.as_str())
        })
        .collect()
}

/// A host that is already bound, or that belongs to a provider the settings already point at.
fn provider_bound(tools: &BTreeMap<String, Seen>, models: &BTreeMap<String, Seen>, host: &str) -> bool {
    tools.contains_key(host)
        || models.contains_key(host)
        || crate::providers::detect(host, [], "")
            // A provider's hosted MCP server is another service of the provider, not an enterprise address of its API.
            .is_some_and(|p| !p.is_mcp_host(host) && bound_providers([tools, models]).contains(p.provider.as_str()))
}

/// The application code of a service (relative path, text), tests and examples excluded, bounded.
fn app_code(project: &Project, s: &crate::Svc) -> Vec<(String, String)> {
    let Some(ctx) = &s.context else { return vec![] };
    let mut out = vec![];
    for f in crate::util::walk(&project.root.join(ctx), &[".py", ".js", ".mjs", ".ts", ".tsx"], &[], 500) {
        let rel = crate::util::rel(&project.root, &f);
        if rel.contains("test") || rel.contains("example") || rel.contains("fixture") || rel.contains("/docs/") {
            continue;
        }
        if let Some(text) = crate::util::read(&f) {
            out.push((rel, text));
        }
    }
    out
}

/// A readable, valid tool id from a host: `payments.example` -> `payments`, `api.stripe.com` -> `stripe`.
pub fn id_of_host(host: &str) -> String {
    let labels: Vec<&str> = host.split('.').collect();
    let pick = labels
        .iter()
        .find(|l| !GENERIC.contains(l) && !matches!(**l, "com" | "org" | "net" | "io" | "dev" | "test" | "app"))
        .or(labels.first())
        .copied()
        .unwrap_or("tool");
    let s = crate::util::snake(pick).replace('_', "-");
    if s.is_empty() || !s.chars().next().unwrap().is_ascii_alphabetic() { format!("tool-{s}") } else { s }
}

/// What TLS interception cannot serve, read from the code near a host: a pinned certificate, a client
/// certificate (mutual TLS) or an HTTP/2-only protocol. Reported as unresolved, never worked around.
pub fn tls_blocker(text: &str) -> Option<&'static str> {
    if crate::re!(r"checkServerIdentity|fingerprint256|pinnedCert|certificate[_ ]?pinning|ssl[_-]?pinning|CertificatePinner|public[_-]?key[_-]?pins?|pin_sha256").is_match(text) {
        Some("the code pins the server certificate, which a test certificate cannot satisfy")
    } else if crate::re!(r"(?i)client[_-]?cert|\bpfx\s*:|cert\s*:\s*(?:fs\.)?readFileSync|load_cert_chain|cert\s*=\s*\(|mutual[_ ]tls|\bmtls\b").is_match(text) {
        Some("the code presents a client certificate (mutual TLS), which the double cannot verify or honour")
    } else if crate::re!(r"http2\.connect|@grpc/|grpc\.(?:secure_channel|aio)|grpcio").is_match(text) {
        Some("the code speaks HTTP/2 only (gRPC or http2.connect); the gateway serves HTTP/1.1")
    } else {
        None
    }
}

/// Client libraries used without a base URL: the provider's https host they default to.
/// (host, model endpoint?, evidence, what).
fn library_defaults(text: &str) -> Vec<(&'static str, bool, &'static str)> {
    let mut v = vec![];
    if text.contains("new Octokit(") && !text.contains("baseUrl") {
        v.push(("api.github.com", false, "new Octokit(...) without baseUrl"));
    }
    if text.contains("from github import") && text.contains("Github(") && !text.contains("base_url") {
        v.push(("api.github.com", false, "Github(...) without base_url"));
    }
    if (text.contains("new OpenAI(") || crate::re!(r"\b(?:Async)?OpenAI\(").is_match(text))
        && (text.contains("from 'openai'")
            || text.contains("from \"openai\"")
            || text.contains("import openai")
            || text.contains("from openai import")
            || text.contains("require('openai')"))
        && !text.contains("baseURL")
        && !text.contains("base_url")
    {
        v.push(("api.openai.com", true, "OpenAI client without a base URL"));
    }
    if (text.contains("new Stripe(") || text.contains("stripe.api_key") || text.contains("stripe.StripeClient("))
        && !text.contains("host:")
    {
        v.push(("api.stripe.com", false, "Stripe client without a host override"));
    }
    v
}

/// Which twin answers which host. Learned twins bind by the address they recorded or the server's name; a twin the
/// person named binds the same way, else to the only endpoint nothing answers. A named twin that binds nowhere is
/// said so in a fact (the check goes on without it, and says so).
fn bind_twins<'a>(
    declared: &'a Declared,
    tools: &BTreeMap<String, Seen>,
    facts: &mut Vec<Fact>,
) -> BTreeMap<String, &'a crate::TwinUse> {
    let mut bound: BTreeMap<String, &crate::TwinUse> = BTreeMap::new();
    let unanswered: Vec<&String> = tools
        .iter()
        .filter(|(h, (_, base, keys, _))| {
            !declared.tool_hosts.contains(*h)
                && crate::providers::detect(h, keys.iter().map(|k| k.1.as_str()), base).is_none()
        })
        .map(|(h, _)| h)
        .collect();
    let mut loose: Vec<&crate::TwinUse> = vec![];
    for t in &declared.twins {
        let hit = unanswered.iter().find(|h| {
            !bound.contains_key(**h) && {
                let (port, base, keys, _) = &tools[**h];
                let b = base.trim_end_matches('/');
                let mcp = b.ends_with("/mcp")
                    || b.ends_with("/sse")
                    || keys.iter().any(|k| k.1.to_ascii_uppercase().contains("MCP"));
                t.stands_in_for(h, *port, &keys.iter().map(|k| k.1.clone()).collect::<Vec<_>>(), mcp)
            }
        });
        match hit {
            Some(h) => {
                bound.insert((*h).clone(), t);
            }
            None if t.named => loose.push(t),
            None => {}
        }
    }
    for t in loose {
        let free: Vec<&&String> = unanswered.iter().filter(|h| !bound.contains_key(**h)).collect();
        if let [only] = free.as_slice() {
            bound.insert((**only).clone(), t);
        } else {
            facts.push(fact(
                "unresolved",
                t.pack.clone(),
                format!(
                    "{} was asked for, but it does not say which of this project's tools it stands in for: {}. It is not used in this check.",
                    t.pack,
                    if free.is_empty() {
                        "every tool the agent calls is already answered by something else".to_string()
                    } else {
                        format!(
                            "{} could be it ({})",
                            free.len(),
                            free.iter().map(|h| h.as_str()).collect::<Vec<_>>().join(", ")
                        )
                    }
                ),
                "environment_variable",
                "the --pack setting".to_string(),
                Conf::Certain,
            ));
        }
    }
    bound
}

pub fn discover(project: &Project, declared: &Declared) -> Endpoints {
    let mut out = Endpoints::default();
    let planned: BTreeSet<String> = project
        .services
        .iter()
        .flat_map(|s| std::iter::once(s.id.clone()).chain(s.aliases.iter().cloned()))
        .map(|h| h.to_ascii_lowercase())
        .collect();
    let mut tools: BTreeMap<String, Seen> = BTreeMap::new();
    let mut models: BTreeMap<String, Seen> = BTreeMap::new();
    // https hosts (R11) and, for those found in code rather than settings, where and how sure.
    let mut tls_hosts: BTreeSet<String> = BTreeSet::new();
    let mut from_code: BTreeMap<String, (String, String, Conf)> = BTreeMap::new();
    for s in project.services.iter().filter(|s| s.application) {
        for (k, v) in env_urls(&project.root, s) {
            let Some(Url { scheme, host, port, path }) = parse_url(&v) else { continue };
            if planned.contains(&host) || matches!(host.as_str(), "localhost" | "127.0.0.1" | "0.0.0.0") {
                continue;
            }
            // Geometer's own in-process hook (ADR-0042): its binding is written by `inprocess`, not here.
            if host == crate::inprocess::HOST {
                continue;
            }
            let at = format!("service {}: {k}", s.id);
            if scheme == "https" {
                // R11: an https setting is a TLS endpoint, unless what the code does with it cannot be served.
                let blocker = if port.is_some_and(|p| p != 443) {
                    Some("it names a port other than 443, and TLS endpoints are served on 443 only".to_string())
                } else {
                    app_code(project, s)
                        .into_iter()
                        .filter(|(_, t)| t.contains(host.as_str()))
                        .find_map(|(_, t)| tls_blocker(&t))
                        .map(String::from)
                };
                if let Some(why) = blocker {
                    out.tls.push((host.clone(), k.clone()));
                    out.facts.push(fact(
                        "unresolved",
                        host.to_string(),
                        format!("{k} is https://{host}: not intercepted ({why}), so calls to it are not simulated"),
                        "environment_variable",
                        at,
                        Conf::Certain,
                    ));
                    continue;
                }
                tls_hosts.insert(host.clone());
            }
            let map = if is_model_endpoint(&k, &host, &path) { &mut models } else { &mut tools };
            let e = map.entry(host.clone()).or_insert((port, path.clone(), vec![], at.clone()));
            let key = (s.id.clone(), k.clone());
            if !e.2.contains(&key) {
                e.2.push(key);
            }
        }
    }
    // Endpoints the code reaches over https without a setting (a client library's default, a constant):
    // R11 answers them with a TLS gateway and the environment's test CA, with the source and confidence
    // recorded, unless the code pins a certificate, uses mutual TLS or speaks HTTP/2 only.
    for s in project.services.iter().filter(|s| s.application) {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let code = app_code(project, s);
        // Many https constants are a catalogue of providers a library can talk to (an inference client
        // listing every backend), not a dependency of this agent: none of them is bound.
        let api_re = crate::re!(
            r#"["'`]https://((?:api|mcp)\.[a-z0-9.\-]+\.[a-z]{2,}|[a-z0-9.\-]+\.api\.[a-z0-9.\-]+|[a-z0-9.\-]+googleapis\.com|slack\.com)[^"'`\s]*["'`]"#
        );
        let constants: BTreeSet<String> = code
            .iter()
            .flat_map(|(_, t)| api_re.captures_iter(t).map(|c| c[1].to_ascii_lowercase()).collect::<Vec<_>>())
            .filter(|h| !planned.contains(h) && !tools.contains_key(h) && !models.contains_key(h))
            .collect();
        let catalogue = constants.len() > 2;
        if catalogue {
            out.facts.push(fact(
                "unresolved",
                format!("{} https constants", constants.len()),
                format!("the code names {} https API hosts ({}, ...) as constants: a catalogue of providers rather than a dependency, so none is simulated", constants.len(), constants.iter().take(3).cloned().collect::<Vec<_>>().join(", ")),
                "source_code",
                s.context.clone().unwrap_or_default(),
                Conf::Likely,
            ));
        }
        for (rel, text) in code {
            if seen.len() >= 5 {
                break;
            }
            // A provider the settings already point at (an enterprise host) is not also its public default.
            let mut found: Vec<(String, bool, String, Conf, String, bool)> = vec![]; // host, model, what, conf, url path, library default
            for (host, model, what) in library_defaults(&text) {
                found.push((
                    host.to_string(),
                    model,
                    format!("{what} ({rel}): the client uses its library default https://{host}"),
                    Conf::Likely,
                    String::new(),
                    true,
                ));
            }
            for c in crate::re!(r#"["'`](https://([a-z0-9.\-]+\.[a-z]{2,})[^"'`\s]*)["'`]"#).captures_iter(&text) {
                let host = c[2].to_ascii_lowercase();
                let api_like = host.starts_with("api.")
                    || host.starts_with("mcp.")
                    || host.contains(".api.")
                    || host.ends_with("googleapis.com")
                    || host == "slack.com";
                if api_like && !catalogue {
                    let path = parse_url(&c[1]).map(|u| u.path).unwrap_or_default();
                    found.push((
                        host.clone(),
                        MODEL_HOSTS.contains(&host.as_str()),
                        format!("the code calls https://{host} directly ({rel}): a constant, not a setting"),
                        Conf::Likely,
                        path,
                        false,
                    ));
                }
            }
            for (host, model, what, conf, path, default) in found {
                // A library default is evidence in its own file (the client is built without a base URL); a constant
                // is skipped when the settings already point at that provider (an enterprise host).
                if seen.contains(&host)
                    || planned.contains(&host)
                    || tools.contains_key(&host)
                    || models.contains_key(&host)
                    || (!default && provider_bound(&tools, &models, &host))
                {
                    continue;
                }
                if model && !models.is_empty() {
                    continue; // the settings already name the model endpoint
                }
                seen.insert(host.clone());
                if let Some(why) = tls_blocker(&text) {
                    out.tls.push((host.clone(), rel.clone()));
                    out.facts.push(fact(
                        "unresolved",
                        host.clone(),
                        format!("{what}: not intercepted ({why}), so calls to it are not simulated"),
                        "source_code",
                        rel.clone(),
                        Conf::Likely,
                    ));
                    continue;
                }
                tls_hosts.insert(host.clone());
                from_code.insert(host.clone(), (rel.clone(), what, conf));
                let base = if path.is_empty() || path == "/" { String::new() } else { path };
                let e = (None, base, vec![], rel.clone());
                if model {
                    models.insert(host, e);
                } else {
                    tools.insert(host, e);
                }
            }
        }
    }
    let mut used_ids: BTreeSet<String> = declared.tool_ids.clone();
    // Twins learned from recordings (ADR-0053 M5) answer a server nothing else answers: no provider description,
    // no hand-written tool. A twin the person named also takes the one unanswered endpoint there is.
    let twin_of = bind_twins(declared, &tools, &mut out.facts);
    for (host, (port, base_path, keys, at)) in tools {
        if declared.tool_hosts.contains(&host) {
            continue; // declared by hand: not inferred
        }
        let twin = twin_of.get(&host);
        let provider = match twin {
            Some(t) => Some(t.provider.clone()),
            None => crate::providers::detect(&host, keys.iter().map(|k| k.1.as_str()), &base_path)
                .map(|p| p.provider.clone()),
        };
        let mut id = match twin {
            // The tool keeps the name of its host, so a rule is written against `orders`, not `twin-orders`.
            Some(_) => id_of_host(&host),
            None => provider.clone().unwrap_or_else(|| id_of_host(&host)),
        };
        let base = id.clone();
        let mut n = 2;
        while !used_ids.insert(id.clone()) {
            id = format!("{base}-{n}");
            n += 1;
        }
        let tls = tls_hosts.contains(&host);
        let (source, conf, detail) = match from_code.get(&host) {
            Some((_, what, conf)) => (
                "source_code",
                *conf,
                format!(
                    "{what}{}: answered over TLS by a gateway with a test certificate (the environment's CA is trusted inside the agent's container only)",
                    provider.as_ref().map(|p| format!("; recognised as {p}")).unwrap_or_default()
                ),
            ),
            None => (
                "environment_variable",
                Conf::Certain,
                format!(
                    "the agent is configured to call {}://{host}{}{} ({}){}{}",
                    if tls { "https" } else { "http" },
                    port.map(|p| format!(":{p}")).unwrap_or_default(),
                    base_path,
                    keys.iter().map(|k| k.1.clone()).collect::<Vec<_>>().join(", "),
                    provider.as_ref().map(|p| format!("; recognised as {p}")).unwrap_or_default(),
                    if tls { "; answered over TLS with a test certificate" } else { "" }
                ),
            ),
        };
        out.facts.push(fact(
            "tool",
            &id,
            detail,
            source,
            from_code.get(&host).map(|c| c.0.clone()).unwrap_or_else(|| at.clone()),
            conf,
        ));
        // An MCP endpoint named by URL (`http://tools.example/mcp`): the path is the endpoint, not a base path.
        let (base_path, mcp_hint) =
            if base_path.trim_end_matches('/').ends_with("/mcp") || base_path.trim_end_matches('/').ends_with("/sse") {
                (String::new(), Some(base_path.clone()))
            } else if host.starts_with("mcp.") && from_code.contains_key(&host) {
                // A constant `https://mcp.<provider>` is an MCP server at its root.
                (String::new(), Some(if base_path.is_empty() { "/".to_string() } else { base_path.clone() }))
            } else {
                (base_path, None)
            };
        let at = from_code.get(&host).map(|c| c.0.clone()).unwrap_or(at);
        out.tools.push(ToolEp { id, host, port, base_path, keys, provider, mcp_hint, at, tls });
    }
    let mut mid = 0;
    for (host, (port, base_path, keys, at)) in models {
        if declared.model_hosts.contains(&host) {
            continue;
        }
        let id = if mid == 0 && !declared.model_ids.contains("model") {
            "model".to_string()
        } else {
            format!("model-{}", id_of_host(&host))
        };
        mid += 1;
        let tls = tls_hosts.contains(&host);
        let (source, conf, detail, at) = match from_code.get(&host) {
            Some((rel, what, conf)) => (
                "source_code",
                *conf,
                format!(
                    "{what}: the model endpoint https://{host}{base_path} is answered over TLS by a scripted stand-in with a test certificate"
                ),
                rel.clone(),
            ),
            None => (
                "environment_variable",
                Conf::Certain,
                format!(
                    "the agent's model endpoint {}://{host}{base_path} ({}) is answered by a scripted stand-in{}",
                    if tls { "https" } else { "http" },
                    keys.iter()
                        .map(|k| k.1.clone())
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect::<Vec<_>>()
                        .join(", "),
                    if tls { " over TLS with a test certificate" } else { "" }
                ),
                at,
            ),
        };
        out.facts.push(fact("model", &id, detail, source, at.clone(), conf));
        out.models.push(ModelEp { id, host, port, base_path, keys, at, tls });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Svc;

    fn project(env: &[(&str, &str)]) -> Project {
        Project {
            root: ".".into(),
            has_compose: true,
            services: vec![
                Svc {
                    id: "agent".into(),
                    application: true,
                    env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                    ..Default::default()
                },
                Svc { id: "db".into(), application: false, ..Default::default() },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn tools_and_models_are_told_apart_and_https_settings_become_tls_endpoints() {
        let p = project(&[
            ("MODEL_URL", "http://model.example/v1"),
            ("PAYMENTS_URL", "http://payments.example"),
            ("EMAIL_URL", "http://mail.example"),
            ("DB", "http://db:5432"),
            ("GITHUB__BASE_URL", "http://github.example/api/v3"),
            ("STRIPE_URL", "https://api.stripe.com"),
        ]);
        let e = discover(&p, &Declared::default());
        let tools: Vec<&str> = e.tools.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(tools, ["stripe", "github", "mail", "payments"]);
        assert_eq!(e.models.len(), 1);
        assert_eq!(e.models[0].id, "model");
        // R11: an https setting is a TLS endpoint (source: the setting, certain), not a reported gap.
        assert!(e.tls.is_empty());
        let stripe = &e.tools[0];
        assert!(stripe.tls && stripe.host == "api.stripe.com");
        assert!(!e.tools[1].tls && e.tools[1].base_path == "/api/v3");
        let f = e.facts.iter().find(|f| f.kind == "tool" && f.subject == "stripe").unwrap();
        assert_eq!((f.source.as_str(), f.confidence), ("environment_variable", Conf::Certain));
        assert!(f.detail.contains("https://api.stripe.com") && f.detail.contains("TLS"));
    }

    fn code_project(files: &[(&str, &str)], env: &[(&str, &str)]) -> (tempfile::TempDir, Project) {
        let d = tempfile::tempdir().unwrap();
        for (n, t) in files {
            std::fs::create_dir_all(d.path().join(n).parent().unwrap()).unwrap();
            std::fs::write(d.path().join(n), t).unwrap();
        }
        let mut p = project(env);
        p.root = d.path().to_path_buf();
        p.services[0].context = Some(".".into());
        (d, p)
    }

    #[test]
    fn library_defaults_and_constants_become_labelled_tls_endpoints() {
        let (_d, p) = code_project(
            &[
                (
                    "src/main.ts",
                    "import { Octokit } from '@octokit/rest';\nimport OpenAI from 'openai';\nconst o = new Octokit({ auth });\nconst ai = new OpenAI({ apiKey });\n",
                ),
                ("src/mcp.ts", "export const MCP = 'https://mcp.stripe.com';\n"),
            ],
            &[],
        );
        let e = discover(&p, &Declared::default());
        let hosts: Vec<(&str, bool)> = e.tools.iter().map(|t| (t.host.as_str(), t.tls)).collect();
        assert!(hosts.contains(&("api.github.com", true)) && hosts.contains(&("mcp.stripe.com", true)), "{hosts:?}");
        assert!(e.models.iter().any(|m| m.host == "api.openai.com" && m.tls));
        let gh = e.tools.iter().find(|t| t.host == "api.github.com").unwrap();
        assert_eq!(gh.provider.as_deref(), Some("github"));
        let mcp = e.tools.iter().find(|t| t.host == "mcp.stripe.com").unwrap();
        assert_eq!(mcp.mcp_hint.as_deref(), Some("/"));
        // Source and confidence are labelled: code, likely (never "certain").
        for h in ["api.github.com", "mcp.stripe.com", "api.openai.com"] {
            let f = e
                .facts
                .iter()
                .find(|f| (f.kind == "tool" || f.kind == "model") && f.detail.contains(h) || f.subject == h)
                .unwrap();
            assert_eq!((f.source.as_str(), f.confidence), ("source_code", Conf::Likely), "{h}: {f:?}");
        }
        assert!(e.facts.iter().all(|f| f.kind != "unresolved"), "{:?}", e.facts);
    }

    #[test]
    fn a_library_default_is_its_own_evidence_but_a_constant_yields_to_the_settings() {
        // The client is built without a base URL in this file: it reaches the public host whatever
        // else the settings say (a project can use PyGithub's default and requests with an env URL).
        let (_d, p) = code_project(
            &[("src/main.ts", "const o = new Octokit({ auth });\n")],
            &[("GITHUB_API_URL", "http://github.example/api/v3")],
        );
        let e = discover(&p, &Declared::default());
        assert!(
            e.tools.iter().any(|t| t.host == "api.github.com" && t.tls)
                && e.tools.iter().any(|t| t.host == "github.example" && !t.tls)
        );
        // A constant naming the public host of a provider the settings already bind is not added.
        let (_d, p) = code_project(
            &[("src/main.ts", "const u = 'https://api.github.com/repos';\n")],
            &[("GITHUB_API_URL", "http://github.example/api/v3")],
        );
        let e = discover(&p, &Declared::default());
        assert!(e.tools.iter().all(|t| t.host != "api.github.com"), "{:?}", e.tools);
    }

    #[test]
    fn pinning_mutual_tls_http2_and_odd_ports_stay_unresolved_with_the_reason() {
        for (code, why) in [
            ("https.get('https://api.example.com/x', { checkServerIdentity: pin })", "pins"),
            ("requests.get('https://api.example.com/x', cert=('c.pem', 'k.pem'))", "client certificate"),
            ("const c = http2.connect('https://api.example.com');", "HTTP/2"),
        ] {
            let (_d, p) = code_project(&[("src/a.ts", code)], &[]);
            let e = discover(&p, &Declared::default());
            assert!(e.tools.is_empty(), "{code}");
            let f = e.facts.iter().find(|f| f.kind == "unresolved").unwrap_or_else(|| panic!("{code}: {:?}", e.facts));
            assert!(f.detail.contains(why) && f.detail.contains("not intercepted"), "{f:?}");
        }
        let e = discover(&project(&[("API_URL", "https://api.example.com:8443/v1")]), &Declared::default());
        assert!(e.tools.is_empty() && e.tls.len() == 1);
        assert!(e.facts.iter().any(|f| f.kind == "unresolved" && f.detail.contains("443")));
    }

    #[test]
    fn declared_hosts_are_left_alone() {
        let d = Declared::from_texts(
            Some("[[tool]]\nid=\"p\"\ndouble=\"payments\"\nhosts=[\"payments.example\"]\naccount=\"a\"\n"),
            None,
            None,
        );
        let e =
            discover(&project(&[("PAYMENTS_URL", "http://payments.example"), ("X_URL", "http://mail.example")]), &d);
        assert_eq!(e.tools.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["mail"]);
    }
}
