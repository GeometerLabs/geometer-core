//! The model an agent uses today (R18, Explanation section 33): read from the agent's own source and
//! settings, so "Check a model change" can say "your agent uses X" and ask for the one thing it
//! cannot know.
//!
//! Discovery (`geo-infer`) finds the agent's model *endpoint*, and the generated environment answers it
//! with a stand-in host (`model.example`); neither says which model the agent asks for or where it really
//! goes. This module looks at the project's files (bounded, no network, nothing executed) for the model
//! name and the base URL, and maps them to a backend spec the provider boundary accepts:
//!
//! | The agent | Backend spec |
//! | --- | --- |
//! | an OpenAI-compatible client with no base URL | `openai:<model>@https://api.openai.com/v1` |
//! | a base URL of another provider or gateway | `openai:<model>@<base_url>` |
//! | a base URL on port 11434, or named `ollama` | `ollama:<model>` (this computer's Ollama) |
//! | an Anthropic-only client | none: ask |
//!
//! A stand-in address (`*.example`, `*.test`, `*.invalid`) is not where the agent really goes, so it is
//! never turned into a spec. The result is *confident* only when the model name is found once, the
//! address is real (or the client's library default) and the client family is known; otherwise the
//! best guess is returned with one plain question, and the customer's answer is remembered per project.

use std::path::Path;

const SKIP_DIRS: &[&str] =
    &[".git", "node_modules", "target", "venv", ".venv", "dist", "build", "__pycache__", ".geometer", "vendor"];
const EXTS: &[&str] =
    &["py", "js", "mjs", "cjs", "ts", "tsx", "go", "rb", "java", "kt", "rs", "yaml", "yml", "toml", "env", "json"];
const MAX_FILES: usize = 400;
const MAX_BYTES: u64 = 256 * 1024;

/// What was read from the project.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Found {
    /// Distinct model names with the file each was first seen in, most frequent first.
    pub models: Vec<(String, String)>,
    /// Real base URLs (stand-ins excluded) with their file.
    pub urls: Vec<(String, String)>,
    /// A base URL that is only a stand-in address was seen (so the real one is not known).
    pub placeholder_url: bool,
    pub openai_client: bool,
    pub anthropic_client: bool,
    pub ollama_client: bool,
    /// A model setting in source code is a code expression (`Model: w.LLM.Fast`, `r.Model = c.Writer`):
    /// the model is chosen in code, so its name is not in the file. The first such place, with the expression.
    pub model_in_code: Option<(String, String)>,
}

/// The current model as far as it can be told.
#[derive(Debug, Clone, PartialEq)]
pub struct Detected {
    /// A backend spec (`openai:<model>@<url>`, `ollama:<model>`), when one can be proposed.
    pub spec: Option<String>,
    pub model: Option<String>,
    /// Sure enough to say without asking.
    pub confident: bool,
    /// Where it was read, in words.
    pub evidence: Option<String>,
    /// The one plain question, when not confident.
    pub question: Option<String>,
}

fn placeholder_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    h.ends_with(".example")
        || h.ends_with(".test")
        || h.ends_with(".invalid")
        || h == "example.com"
        || h.ends_with(".example.com")
}

/// `(host, port)` of an http(s) URL.
fn host_port(url: &str) -> Option<(String, Option<u16>)> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => (h, p.parse().ok()),
        _ => (authority, None),
    };
    (!host.is_empty()).then(|| (host.trim_matches(['[', ']']).to_string(), port))
}

fn loopbackish(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1" | "host.docker.internal")
}

/// The spec for a model at an address, and whether the mapping is certain.
/// `url` is the agent's base URL (`None`: the client's library default).
pub fn spec_for(model: &str, url: Option<&str>) -> (String, bool) {
    let default = "https://api.openai.com/v1";
    let Some(u) = url else { return (format!("openai:{model}@{default}"), true) };
    match host_port(u) {
        Some((host, port)) if port == Some(11434) || host.to_ascii_lowercase().contains("ollama") => {
            if loopbackish(&host) {
                (format!("ollama:{model}"), true)
            } else {
                // Ollama on another machine: the Ollama backend only talks to this computer, so the
                // server is reached through its OpenAI-compatible API instead (which asks consent).
                (format!("openai:{model}@{}", u.trim_end_matches('/')), false)
            }
        }
        _ => (format!("openai:{model}@{}", u.trim_end_matches('/')), true),
    }
}

/// Plain words for a backend spec: what the model is and where it runs.
pub fn describe(spec: &str) -> String {
    if spec == "stand-in" {
        return "the project's recorded stand-in".into();
    }
    if let Some(m) = spec.strip_prefix("ollama:") {
        return format!("{m} (Ollama on this computer)");
    }
    if let Some(rest) = spec.strip_prefix("openai:")
        && let Some(at) = rest.find("@http")
    {
        let (m, url) = (&rest[..at], &rest[at + 1..]);
        return match host_port(url) {
            Some((h, _)) if loopbackish(&h) => format!("{m} (on this computer, {h})"),
            Some((h, _)) => format!("{m} (an OpenAI-compatible API at {h})"),
            None => m.to_string(),
        };
    }
    if let Some(m) = spec.strip_prefix("geometer:") {
        return format!("{m} (Geometer's hosted models)");
    }
    if spec == "scripted" {
        return "a scripted model".into();
    }
    spec.to_string()
}

/// The provider host that needs the customer's consent for a spec, when it is not on this computer.
pub fn consent_host(spec: &str, gateway_url: Option<&str>) -> Option<String> {
    let url = if let Some(rest) = spec.strip_prefix("openai:") {
        rest.find("@http").map(|at| rest[at + 1..].to_string())?
    } else if spec.starts_with("geometer:") {
        gateway_url?.to_string()
    } else {
        return None;
    };
    let (h, port) = host_port(&url)?;
    if loopbackish(&h) {
        return None;
    }
    Some(match port {
        Some(p) => format!("{h}:{p}"),
        None => h,
    })
}

fn clean_token(t: &str) -> Option<String> {
    let t = t.trim_matches(['"', '\'', '`', ',', ' ']);
    let ok = !t.is_empty()
        && t.len() <= 80
        && t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '/' | '@'))
        && !t.starts_with("http");
    ok.then(|| t.to_string())
}

/// Files whose values are settings: an unquoted value there is the value itself (`OPENAI_MODEL=qwen3:8b`).
/// Everywhere else (source code) an unquoted value is a code expression, never a model name.
fn settings_file(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file).to_ascii_lowercase();
    name.starts_with(".env")
        || name == "dockerfile"
        || [".yaml", ".yml", ".toml", ".json", ".env"].iter().any(|x| name.ends_with(x))
}

/// The first quoted string literal at the start of `s` (after spaces), and what follows it.
fn literal(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    let q = s.chars().next().filter(|c| matches!(c, '"' | '\'' | '`'))?;
    let body = &s[1..];
    let end = body.find(q)?;
    Some((&body[..end], &body[end + 1..]))
}

/// The value assigned to a model key in source code, when it is a literal (`"gpt-4o"`), a setting's
/// literal default (`os.getenv("MODEL", "gpt-4o")`, `process.env.MODEL ?? "gpt-4o"`); `Err` with the
/// expression when it is code (`w.LLM.Fast`), which names no model.
fn code_value(rest: &str) -> Result<Option<String>, String> {
    let rest = rest.trim_start();
    if let Some((v, _)) = literal(rest) {
        return Ok(Some(v.to_string()));
    }
    for call in ["os.getenv(", "os.environ.get(", "getenv(", "os.Getenv("] {
        if let Some(args) = rest.strip_prefix(call) {
            // The setting's own name is not a model; its literal default is.
            return match literal(args).map(|(_, after)| after.trim_start()) {
                Some(after) if after.starts_with(',') => match literal(&after[1..]) {
                    Some((d, _)) => Ok(Some(d.to_string())),
                    None => Err(rest.split(')').next().unwrap_or(rest).to_string() + ")"),
                },
                _ => Err(rest.split(')').next().unwrap_or(rest).to_string() + ")"),
            };
        }
    }
    // A provider's model factory (the AI SDK's `openai("gpt-4o-mini")`): its literal argument is the name.
    for f in ["openai(", "anthropic(", "google(", "mistral(", "ollama(", "groq(", "azure(", "bedrock("] {
        if let Some(args) = rest.strip_prefix(f)
            && let Some((m, _)) = literal(args)
        {
            return Ok(Some(m.to_string()));
        }
    }
    let end = rest.find([',', ';', ')', '}', '\n']).unwrap_or(rest.len());
    let expr = rest[..end].trim();
    // `process.env.MODEL ?? "gpt-4o"`, `env.MODEL || 'gpt-4o'`: the literal fallback.
    for op in ["??", "||"] {
        if let Some((_, fallback)) = expr.split_once(op)
            && let Some((d, _)) = literal(fallback)
        {
            return Ok(Some(d.to_string()));
        }
    }
    if expr.is_empty() || expr.starts_with('=') { Ok(None) } else { Err(expr.to_string()) }
}

/// Hosts that serve files, not APIs: a URL there is a download (a schema, a script), never a model's address.
const FILE_HOSTS: &[&str] = &[
    "raw.githubusercontent.com",
    "gist.githubusercontent.com",
    "objects.githubusercontent.com",
    "raw.github.com",
    "cdn.jsdelivr.net",
    "unpkg.com",
    "cdnjs.cloudflare.com",
    "storage.googleapis.com",
];

/// A URL that only downloads a file: a raw-content host, or a path ending in a file name with an extension
/// (`.../schemas/product.schema.json`).
fn file_download(url: &str, host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    if FILE_HOSTS.contains(&h.as_str()) || h.starts_with("raw.") {
        return true;
    }
    let path = url.split("://").nth(1).and_then(|r| r.split_once('/')).map(|(_, p)| p).unwrap_or("");
    let path = path.split(['?', '#']).next().unwrap_or("");
    let last = path.rsplit('/').next().unwrap_or("");
    last.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && matches!(
                ext.to_ascii_lowercase().as_str(),
                "json"
                    | "yaml"
                    | "yml"
                    | "toml"
                    | "txt"
                    | "md"
                    | "js"
                    | "mjs"
                    | "py"
                    | "sh"
                    | "gz"
                    | "zip"
                    | "tgz"
                    | "png"
                    | "svg"
                    | "jpg"
                    | "html"
                    | "xml"
                    | "csv"
                    | "pdf"
            )
    })
}

/// Model names and base URLs on one line of source or settings.
fn scan_line(line: &str, f: &mut Found, file: &str, models: &mut Vec<(String, String)>) {
    let lower = line.to_ascii_lowercase();
    let settings = settings_file(file);
    // A model name: `model = "x"`, `"model": "x"`, `model: 'x'`, `OPENAI_MODEL=x`, `LLM_MODEL_NAME: x`.
    let mut from = 0;
    while let Some(i) = lower[from..].find("model") {
        let at = from + i;
        from = at + 5;
        // Skip to the end of the key (letters, digits, underscore), then the separator.
        let key_end =
            lower[at..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).map_or(lower.len(), |e| at + e);
        let key =
            &lower[line[..at].rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).map_or(0, |p| p + 1)..key_end];
        if key.contains("url")
            || key.contains("path")
            || key.contains("endpoint")
            || key.contains("host")
            || key.contains("dir")
        {
            continue;
        }
        let rest = line[key_end..].trim_start_matches(['"', '\'', '`', ' ']);
        let rest = match rest.strip_prefix(':').or_else(|| rest.strip_prefix('=')) {
            // `==`, `:=` handled below: a comparison is not an assignment.
            Some(r) if !r.starts_with('=') => r,
            _ => continue,
        };
        let value = if settings {
            let r = rest.trim_start().trim_start_matches("os.getenv(").trim_start_matches("os.environ.get(");
            let r = r.trim_start_matches(['"', '\'', '`']);
            let end = r.find(['"', '\'', '`', ',', ')', ' ', '}']).unwrap_or(r.len());
            Some(r[..end].to_string())
        } else {
            match code_value(rest) {
                Ok(v) => v,
                Err(expr) => {
                    // The model is chosen in code (a variable, a field, a call): there is no name to read.
                    if f.model_in_code.is_none() && expr.chars().any(|c| c.is_ascii_alphabetic()) {
                        f.model_in_code = Some((file.to_string(), expr.chars().take(60).collect()));
                    }
                    None
                }
            }
        };
        if let Some(m) = value.as_deref().and_then(clean_token) {
            let generic = matches!(
                m.to_ascii_lowercase().as_str(),
                "true" | "false" | "none" | "null" | "string" | "model" | "str"
            );
            if !generic && m.chars().any(|c| c.is_ascii_alphabetic()) {
                models.push((m, file.to_string()));
            }
        }
    }
    // A base URL: a URL on a line naming a base URL, a model address or an Ollama host.
    let names_url = [
        "base_url",
        "baseurl",
        "api_base",
        "openai_base",
        "model_url",
        "llm_url",
        "ollama_host",
        "ollama_url",
        "inference_url",
    ]
    .iter()
    .any(|k| lower.contains(k));
    if names_url || lower.contains("11434") {
        for tok in
            line.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ',' | '(' | ')' | '<' | '>'))
        {
            let tok = tok.trim_end_matches([';', '}']);
            let tok = tok.rsplit('=').next().unwrap_or(tok);
            let url = if tok.starts_with("http://") || tok.starts_with("https://") {
                tok.to_string()
            } else if tok.contains(":11434") && !tok.contains(' ') {
                format!("http://{}", tok.trim_start_matches("//"))
            } else {
                continue;
            };
            // A template (`http://127.0.0.1:${port}`) is built in code: not an address to call.
            if url.contains("${") || url.contains("{{") {
                continue;
            }
            let Some((h, _)) = host_port(&url) else { continue };
            if placeholder_host(&h) {
                f.placeholder_url = true;
            } else if file_download(&url, &h) {
                // A schema or file download (`SchemaBaseURL = "https://raw.githubusercontent.com/..."`).
                continue;
            } else if !f.urls.iter().any(|(u, _)| u == &url) {
                f.urls.push((url, file.to_string()));
            }
        }
    }
}

fn walk(dir: &Path, depth: usize, files: &mut Vec<std::path::PathBuf>) {
    if depth > 4 || files.len() >= MAX_FILES {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            if !SKIP_DIRS.contains(&name.as_str()) {
                walk(&p, depth + 1, files);
            }
        } else if (EXTS.iter().any(|x| name.ends_with(&format!(".{x}")))
            || name.starts_with(".env")
            || name == "Dockerfile")
            && !name.ends_with("lock.json")
            && !name.ends_with(".d.ts")
            && e.metadata().is_ok_and(|m| m.len() <= MAX_BYTES)
        {
            files.push(p);
        }
    }
}

/// Read the project's files.
pub fn scan(root: &Path) -> Found {
    let mut files = vec![];
    walk(root, 0, &mut files);
    let mut f = Found::default();
    let mut models: Vec<(String, String)> = vec![];
    for p in files {
        let Ok(text) = std::fs::read_to_string(&p) else { continue };
        let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().into_owned();
        let l = text.to_ascii_lowercase();
        f.openai_client |= l.contains("from openai import")
            || l.contains("import openai")
            || l.contains("from 'openai'")
            || l.contains("from \"openai\"")
            || l.contains("require('openai')")
            || l.contains("require(\"openai\")")
            || l.contains("openai_api_key")
            || l.contains("/chat/completions");
        f.anthropic_client |=
            l.contains("import anthropic") || l.contains("from anthropic") || l.contains("@anthropic-ai/sdk");
        f.ollama_client |= l.contains("import ollama") || l.contains("from ollama") || l.contains("ollama_host");
        for line in text.lines().take(4000) {
            scan_line(line, &mut f, &rel, &mut models);
        }
    }
    // Most frequent first, then first seen.
    let mut counted: Vec<(String, String, usize)> = vec![];
    for (m, file) in models {
        match counted.iter_mut().find(|(x, _, _)| x == &m) {
            Some(c) => c.2 += 1,
            None => counted.push((m, file, 1)),
        }
    }
    counted.sort_by_key(|c| std::cmp::Reverse(c.2));
    f.models = counted.into_iter().map(|(m, file, _)| (m, file)).collect();
    f
}

/// Decide from what was found. Pure.
pub fn decide(f: &Found) -> Detected {
    let Some((model, file)) = f.models.first().cloned() else {
        if let Some((file, expr)) = &f.model_in_code {
            // A code expression (`w.LLM.Fast`) is never reported as a model name.
            return Detected {
                spec: None,
                model: None,
                confident: false,
                evidence: Some(format!(
                    "{file} chooses the model in code (`{expr}`), so the model was not identified"
                )),
                question: Some(
                    "Your agent chooses its model in code, so Geometer could not tell which one. Which model does it use now? For example gpt-4o, or ollama:qwen3:8b.".into(),
                ),
            };
        }
        return Detected {
            spec: None,
            model: None,
            confident: false,
            evidence: None,
            question: Some("Which model does your agent use now? For example gpt-4o, or ollama:qwen3:8b.".into()),
        };
    };
    if f.anthropic_client && !f.openai_client && !f.ollama_client {
        return Detected {
            spec: None,
            model: Some(model.clone()),
            confident: false,
            evidence: Some(format!("{file} names the model {model} and uses Anthropic's own client")),
            question: Some(format!(
                "Your agent uses {model} through Anthropic's own API, which Geometer cannot ask directly. Which OpenAI-compatible address serves the same model (or type ollama:<model>)?"
            )),
        };
    }
    let url = f.urls.first().map(|(u, _)| u.as_str());
    let (spec, mapped_surely) = spec_for(&model, url);
    // Sure only with one model name, an address that is real (or the client's library default with no
    // stand-in address hiding the real one), and a known client family.
    let one_model = f.models.len() == 1;
    let address_known = url.is_some() || (!f.placeholder_url && f.openai_client);
    let confident = one_model && address_known && mapped_surely;
    let where_ = match (url, f.placeholder_url) {
        (Some(_), _) => format!("{file} names the model {model} and the address {}", url.unwrap()),
        (None, true) => format!(
            "{file} names the model {model}; the address in the project is a stand-in, so the real one is a guess"
        ),
        (None, false) => {
            format!("{file} names the model {model} and uses an OpenAI-compatible client with its default address")
        }
    };
    let question = (!confident).then(|| {
        if one_model {
            format!("Your agent seems to use {}. Is that right? Change it if not.", describe(&spec))
        } else {
            format!(
                "Your agent names more than one model ({}). Which one does it use now?",
                f.models.iter().take(4).map(|(m, _)| m.as_str()).collect::<Vec<_>>().join(", ")
            )
        }
    });
    Detected { spec: Some(spec), model: Some(model), confident, evidence: Some(where_), question }
}

/// The agent's current model, from the project's files.
pub fn detect(root: &Path) -> Detected {
    decide(&scan(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(files: &[(&str, &str)]) -> Found {
        let d = tempfile::tempdir().unwrap();
        for (n, t) in files {
            let p = d.path().join(n);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        }
        scan(d.path())
    }

    #[test]
    fn known_clients_and_addresses_map_to_backend_specs() {
        let s = |m, u| spec_for(m, u);
        assert_eq!(s("gpt-4o", None), ("openai:gpt-4o@https://api.openai.com/v1".into(), true));
        assert_eq!(s("qwen3:8b", Some("http://localhost:11434/v1")), ("ollama:qwen3:8b".into(), true));
        assert_eq!(s("qwen3:8b", Some("http://host.docker.internal:11434")), ("ollama:qwen3:8b".into(), true));
        assert_eq!(s("m", Some("https://api.together.xyz/v1/")), ("openai:m@https://api.together.xyz/v1".into(), true));
        // Ollama on another machine is reached through its OpenAI-compatible API, and said to be a guess.
        assert_eq!(s("m", Some("http://gpu-box:11434/v1")), ("openai:m@http://gpu-box:11434/v1".into(), false));
        assert_eq!(describe("ollama:qwen3:8b"), "qwen3:8b (Ollama on this computer)");
        assert_eq!(
            describe("openai:gpt-4o@https://api.openai.com/v1"),
            "gpt-4o (an OpenAI-compatible API at api.openai.com)"
        );
        assert_eq!(consent_host("openai:gpt-4o@https://api.openai.com/v1", None).as_deref(), Some("api.openai.com"));
        assert_eq!(consent_host("openai:m@http://127.0.0.1:11434/v1", None), None);
        assert_eq!(consent_host("ollama:m", None), None);
        assert_eq!(consent_host("geometer:big", Some("https://gw.example.org/v1")).as_deref(), Some("gw.example.org"));
    }

    #[test]
    fn an_openai_client_with_a_real_address_is_detected_without_a_question() {
        let d = decide(&found(&[(
            "agent.py",
            "from openai import OpenAI\nclient = OpenAI(base_url=\"https://api.together.xyz/v1\")\nr = client.chat.completions.create(model=\"meta-llama/Llama-3-70b\", messages=m)\n",
        )]));
        assert_eq!(d.spec.as_deref(), Some("openai:meta-llama/Llama-3-70b@https://api.together.xyz/v1"));
        assert!(d.confident && d.question.is_none(), "{d:?}");
    }

    #[test]
    fn an_ollama_address_in_settings_is_this_computers_ollama() {
        let d = decide(&found(&[
            (".env", "OPENAI_BASE_URL=http://localhost:11434/v1\nOPENAI_MODEL=qwen3:8b\n"),
            ("app.js", "import OpenAI from 'openai';\n"),
        ]));
        assert_eq!(d.spec.as_deref(), Some("ollama:qwen3:8b"), "{d:?}");
        assert!(d.confident);
    }

    #[test]
    fn a_stand_in_address_is_never_taken_for_the_real_one_and_the_question_keeps_the_best_guess() {
        // The R4 refund agent's shape: the model's name is in the code, its address is a stand-in.
        let d = decide(&found(&[
            (
                "py/agent.py",
                "text = post(env[\"MODEL_URL\"] + \"/chat/completions\", {\"model\": \"gpt-4o-mini\", \"messages\": m})\n",
            ),
            ("compose.yaml", "environment:\n  MODEL_URL: http://model.example/v1\n  OPENAI_API_KEY: sk-test\n"),
        ]));
        assert_eq!(d.model.as_deref(), Some("gpt-4o-mini"), "{d:?}");
        assert_eq!(d.spec.as_deref(), Some("openai:gpt-4o-mini@https://api.openai.com/v1"));
        assert!(!d.confident);
        assert!(d.question.as_deref().unwrap().contains("Is that right?"), "{d:?}");
    }

    #[test]
    fn nothing_found_or_a_conflict_or_an_anthropic_only_client_asks_one_plain_question() {
        let none = decide(&found(&[("README.md", "hello")]));
        assert!(none.spec.is_none() && none.question.is_some());
        let two = decide(&found(&[("a.py", "import openai\nmodel=\"gpt-4o\"\nother_model = \"gpt-4o-mini\"\n")]));
        assert!(!two.confident && two.question.as_deref().unwrap().contains("more than one model"), "{two:?}");
        let anth = decide(&found(&[("a.py", "import anthropic\nmodel=\"claude-x\"\n")]));
        assert!(anth.spec.is_none() && !anth.confident, "{anth:?}");
        assert!(anth.question.as_deref().unwrap().contains("Anthropic"));
    }

    #[test]
    fn the_r4_refund_agent_fixture_names_its_model_and_asks_about_the_address() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications/r4/refund-agent");
        let d = detect(&root);
        assert_eq!(d.model.as_deref(), Some("gpt-4o-mini"), "{d:?}");
        assert_eq!(d.spec.as_deref(), Some("openai:gpt-4o-mini@https://api.openai.com/v1"));
        assert!(!d.confident && d.question.is_some(), "its address is a stand-in: {d:?}");
    }

    /// Finding 5 (owner's testing, 13 October 2026, a Go service): code expressions were listed as model
    /// names (`w.LLM.Fast`, `c.Writer`, `r.Model`) and a schema download URL as the model's API host.
    #[test]
    fn code_expressions_are_not_model_names_and_a_file_download_is_not_the_model_host() {
        let f = found(&[
            (
                "internal/llm/llm.go",
                "package llm\nfunc New() *Client {\n\treturn &Client{Writer: os.Getenv(\"APP_MODEL_WRITER\"), Fast: os.Getenv(\"APP_MODEL_FAST\")}\n}\nfunc (c *Client) Complete(r Request) {\n\tif r.Model == \"\" {\n\t\tr.Model = c.Writer\n\t}\n\tbody := map[string]any{\"model\": r.Model, \"max_tokens\": r.MaxTokens}\n}\n",
            ),
            (
                "internal/draft/draft.go",
                "res, err := w.LLM.Complete(ctx, llm.Request{Purpose: \"classify\", Model: w.LLM.Fast, MaxTokens: 600})\n",
            ),
            (
                "internal/product/schema.go",
                "const SchemaBaseURL = \"https://raw.githubusercontent.com/acme/app/main/schemas/\"\n",
            ),
            ("schemas/product.schema.json", "{\"$id\": \"https://example.org/schemas/product.schema.json\"}\n"),
        ]);
        assert!(f.models.is_empty(), "no code expression is a model name: {:?}", f.models);
        assert!(f.urls.is_empty(), "a raw file download is not a model address: {:?}", f.urls);
        let (file, expr) = f.model_in_code.clone().expect("the model is chosen in code");
        assert!(
            file.ends_with(".go") && (expr == "c.Writer" || expr == "r.Model" || expr == "w.LLM.Fast"),
            "{file} {expr}"
        );
        let d = decide(&f);
        assert!(d.spec.is_none() && d.model.is_none() && !d.confident, "{d:?}");
        assert!(d.evidence.as_deref().unwrap().contains("chooses the model in code"), "{d:?}");
        assert!(d.evidence.as_deref().unwrap().contains("not identified"), "{d:?}");
        assert!(d.question.as_deref().unwrap().contains("chooses its model in code"), "{d:?}");
        // A file path on a base-URL line is a download too, whatever the host.
        assert!(file_download("https://cdn.acme.dev/models/config.json", "cdn.acme.dev"));
        assert!(!file_download("https://api.together.xyz/v1", "api.together.xyz"));
        assert!(!file_download("http://localhost:11434/v1", "localhost"));
        let t = found(&[("a.ts", "import OpenAI from 'openai';\nconst baseURL = `http://127.0.0.1:${port}/v1`;\n")]);
        assert!(t.urls.is_empty(), "a template URL is built in code: {:?}", t.urls);
    }

    #[test]
    fn literals_defaults_and_provider_factories_still_name_the_model() {
        let py = found(&[("a.py", "import openai\nMODEL = \"gpt-5.2\"\nagent = Agent(name=\"x\", model=MODEL)\n")]);
        assert_eq!(py.models.iter().map(|m| m.0.as_str()).collect::<Vec<_>>(), vec!["gpt-5.2"], "{py:?}");
        let env = found(&[("a.py", "import openai\nmodel = os.getenv(\"OPENAI_MODEL\", \"gpt-4o-mini\")\n")]);
        assert_eq!(env.models.first().map(|m| m.0.as_str()), Some("gpt-4o-mini"), "{env:?}");
        let js = found(&[("a.ts", "import OpenAI from 'openai';\nconst model = process.env.MODEL ?? 'gpt-4o';\n")]);
        assert_eq!(js.models.first().map(|m| m.0.as_str()), Some("gpt-4o"), "{js:?}");
        let ai = found(&[("a.ts", "const r = await generateText({ model: openai(\"gpt-4o-mini\"), prompt })\n")]);
        assert_eq!(ai.models.first().map(|m| m.0.as_str()), Some("gpt-4o-mini"), "{ai:?}");
        let setting = found(&[("a.py", "import openai\nmodel = os.getenv(\"OPENAI_MODEL\")\n")]);
        assert!(
            setting.models.is_empty() && setting.model_in_code.is_some(),
            "a setting's name is not a model: {setting:?}"
        );
    }

    #[test]
    fn dependency_folders_and_oversized_files_are_not_read() {
        let f = found(&[
            ("node_modules/x/index.js", "import openai\nmodel=\"evil-model\"\n"),
            ("a.py", "import openai\nmodel=\"gpt-4o\"\n"),
        ]);
        assert_eq!(f.models.len(), 1);
        assert_eq!(f.models[0].0, "gpt-4o");
    }
}
