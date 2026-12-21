//! An environment for a project that has none: when there is no Compose file
//! but there is a Dockerfile, a one-service Compose model whose environment
//! points every endpoint setting the code reads (`os.getenv("PAYMENTS_URL")`,
//! `.env.example`, Dockerfile `ENV`) at a hostname the tool world answers,
//! plus test values for the credentials it needs. Nothing about the project
//! changes; the file lives in the inferred declarations directory.

use crate::endpoints::{Endpoints, id_of_host, is_model_key};
use crate::util::{q, read, rel, walk};
use crate::{Answers, Conf, Fact, Project, QuestionItem, Svc, fact};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Default)]
pub struct Synth {
    pub yaml: Option<String>,
    /// Generated files the Compose model refers to (a Dockerfile), relative to the declarations directory.
    pub files: BTreeMap<String, String>,
    pub facts: Vec<Fact>,
    pub unresolved: Vec<QuestionItem>,
}

#[derive(Clone, Debug)]
pub struct EnvSetting {
    pub name: String,
    pub default: Option<String>,
    pub at: String,
}

const CODE: &[&str] = &[".py", ".js", ".mjs", ".cjs", ".ts", ".tsx"];

/// Settings the code reads from its environment, and `.env`-style example files.
pub fn env_settings(root: &Path, ctx: &str) -> Vec<EnvSetting> {
    env_settings_in(root, ctx, None)
}

/// [`env_settings`] over the given source files only (`None`: every source file of the context).
pub fn env_settings_in(root: &Path, ctx: &str, only: Option<&[std::path::PathBuf]>) -> Vec<EnvSetting> {
    let dir = root.join(ctx);
    let mut out: BTreeMap<String, EnvSetting> = BTreeMap::new();
    let py = Regex::new(r#"(?:os\.environ(?:\.get)?\s*[\[(]\s*|os\.getenv\s*\(\s*|\bget_env(?:_var|_variable)?\s*\(\s*)["']([A-Z][A-Z0-9_]*)["'](?:\s*,\s*["']([^"']*)["'])?"#).unwrap();
    let js = Regex::new(r#"process\.env(?:\.([A-Z][A-Z0-9_]*)|\[\s*["']([A-Z][A-Z0-9_]*)["']\s*\])(?:\s*(?:\?\?|\|\|)\s*["'`]([^"'`]*)["'`])?"#).unwrap();
    let files = match only {
        Some(f) => f.to_vec(),
        None => walk(&dir, CODE, &[], 800),
    };
    for f in files {
        // A bundle (a committed `action/index.cjs`, a minified file) holds every dependency's settings
        // (`process.env.PRIVATE_KEY` of Probot's key loader): they are not settings of the project's code.
        if std::fs::metadata(&f).is_ok_and(|m| m.len() > 300_000) {
            continue;
        }
        let Some(t) = read(&f) else { continue };
        let at = rel(root, &f);
        for c in py.captures_iter(&t) {
            out.entry(c[1].to_string()).or_insert(EnvSetting {
                name: c[1].to_string(),
                default: c.get(2).map(|m| m.as_str().to_string()),
                at: at.clone(),
            });
        }
        for c in js.captures_iter(&t) {
            let n = c.get(1).or(c.get(2)).unwrap().as_str().to_string();
            out.entry(n.clone()).or_insert(EnvSetting {
                name: n,
                default: c.get(3).map(|m| m.as_str().to_string()),
                at: at.clone(),
            });
        }
    }
    // `.env.example` describes how the project is deployed as a server; for a restricted set of files (a node
    // Action's own sources) only what those files read counts.
    let env_files: &[&str] = if only.is_some() {
        &[]
    } else {
        &[".env.example", ".env.sample", ".env.template", "example.env", ".env.dist", "env.example"]
    };
    for name in env_files.iter().copied() {
        let Some(t) = read(&dir.join(name)).or_else(|| read(&root.join(name))) else { continue };
        for l in t.lines() {
            let l = l.trim();
            if l.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = l.split_once('=')
                && crate::re!(r"^[A-Z][A-Z0-9_]*$").is_match(k.trim())
            {
                let v = v.trim().trim_matches(['"', '\'']);
                let e = out.entry(k.trim().to_string()).or_insert(EnvSetting {
                    name: k.trim().to_string(),
                    default: None,
                    at: name.to_string(),
                });
                if !v.is_empty() {
                    e.default = Some(v.to_string());
                }
            }
        }
    }
    for e in dynaconf_settings(root, ctx) {
        out.entry(e.name.clone()).or_insert(e);
    }
    out.into_values().collect()
}

/// Settings a Dynaconf project reads from its own TOML files, as the environment variables that override them
/// (`[github] base_url = "https://api.github.com"` is `GITHUB__BASE_URL`; the prefix is the `envvar_prefix` the
/// source gives Dynaconf: none when `False`, `DYNACONF_` when it says nothing). Only the endpoint-looking keys
/// whose value is a URL, in files that are not manifests.
fn dynaconf_settings(root: &Path, ctx: &str) -> Vec<EnvSetting> {
    let dir = root.join(ctx);
    let uses = ["pyproject.toml", "requirements.txt", "setup.py", "setup.cfg"]
        .iter()
        .filter_map(|f| read(&dir.join(f)).or_else(|| read(&root.join(f))))
        .any(|t| t.to_ascii_lowercase().contains("dynaconf"));
    if !uses {
        return vec![];
    }
    let mut prefix = "DYNACONF_".to_string();
    let re = crate::re!(r#"envvar_prefix\s*=\s*(?:(False|None)|["']([A-Za-z0-9_]*)["'])"#);
    for f in walk(&dir, &[".py"], &[], 400) {
        if let Some(c) = read(&f)
            .and_then(|t| re.captures(&t).map(|c| (c.get(1).is_some(), c.get(2).map(|m| m.as_str().to_string()))))
        {
            prefix = match c {
                (true, _) => String::new(),
                (false, Some(p)) if !p.is_empty() => format!("{p}_"),
                _ => String::new(),
            };
            break;
        }
    }
    let mut out = vec![];
    for f in walk(&dir, &[".toml"], &[], 200) {
        let r = rel(root, &f);
        let name = f.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if matches!(name.as_str(), "pyproject.toml" | "cargo.toml" | "uv.lock" | "poetry.lock")
            || r.contains("test")
            || r.contains("docs/")
        {
            continue;
        }
        let Some(Ok(t)) = read(&f).map(|t| t.parse::<toml::Table>()) else { continue };
        for (sec, v) in &t {
            let Some(tab) = v.as_table() else { continue };
            for (k, val) in tab {
                let key = k.to_ascii_uppercase();
                // A credential a secrets template asks the user to fill in: the environment variable that sets it.
                let secrets_file = name.contains("secret") || name.contains("template") || name.contains("example");
                if secrets_file
                    && val.as_str().is_some()
                    && ["API_KEY", "TOKEN", "SECRET", "KEY", "PASSWORD"].iter().any(|s| key.ends_with(s))
                    && !key.contains("DATABASE")
                {
                    out.push(EnvSetting {
                        name: format!("{prefix}{}__{key}", sec.to_ascii_uppercase()),
                        default: None,
                        at: r.clone(),
                    });
                    continue;
                }
                let Some(u) = val.as_str().filter(|u| u.starts_with("http://") || u.starts_with("https://")) else {
                    continue;
                };
                if ["BASE_URL", "API_BASE", "API_URL", "ENDPOINT", "SERVER_URL", "BASE_PATH"]
                    .iter()
                    .any(|s| key.ends_with(s))
                    && !key.contains("DATABASE")
                    && !key.contains("WEBHOOK")
                {
                    out.push(EnvSetting {
                        name: format!("{prefix}{}__{key}", sec.to_ascii_uppercase()),
                        default: Some(u.to_string()),
                        at: r.clone(),
                    });
                }
            }
        }
    }
    out
}

fn is_base_url(name: &str, default: Option<&str>) -> bool {
    let n = name.to_ascii_uppercase();
    let by_name = ["BASE_URL", "API_URL", "API_BASE", "_ENDPOINT", "_URL", "API_HOST", "BASE_PATH", "SERVER_URL"]
        .iter()
        .any(|s| n.ends_with(s) || n == s.trim_start_matches('_'));
    by_name && !n.contains("DATABASE") && !n.contains("REDIS") && !n.contains("WEBHOOK") && !n.contains("POSTGRES")
        || default.is_some_and(|d| d.starts_with("http://") || d.starts_with("https://")) && !n.contains("DATABASE")
}

/// Values for the GitHub context variables an Action's code reads (`GITHUB_REPOSITORY`, `GITHUB_PR_ID`...).
fn github_context_value(name: &str) -> Option<&'static str> {
    match name.to_ascii_uppercase().as_str() {
        "GITHUB_REPOSITORY" => Some("octocat/Hello-World"),
        "GITHUB_PR_ID" | "GITHUB_PR_NUMBER" | "PR_NUMBER" | "PULL_NUMBER" | "GITHUB_PULL_NUMBER" => Some("1347"),
        "GITHUB_ACTOR" => Some("octocat"),
        "GITHUB_EVENT_NAME" => Some("pull_request"),
        "GITHUB_ACTIONS" => Some("true"),
        "GITHUB_RUN_ID" => Some("1"),
        _ => None,
    }
}

fn is_secret(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    ["API_KEY", "TOKEN", "SECRET", "_KEY", "PASSWORD"].iter().any(|s| n.ends_with(s)) && !n.contains("DATABASE")
}

/// The host a base-URL setting is pointed at: a well-known provider keeps its name, a model gets `model.example`.
fn host_for(name: &str, default: Option<&str>) -> (String, String) {
    let n = name.to_ascii_uppercase();
    if is_model_key(name, "") {
        return ("model.example".into(), "/v1".into());
    }
    if let Some(p) = crate::providers::detect("", [name], "") {
        return (format!("{}.example", p.provider), p.base_paths.first().cloned().unwrap_or_default());
    }
    let base = n
        .trim_end_matches("_BASE_URL")
        .trim_end_matches("_API_URL")
        .trim_end_matches("_API_BASE")
        .trim_end_matches("_URL")
        .trim_end_matches("_ENDPOINT")
        .trim_end_matches("_HOST")
        .trim_end_matches("_API");
    let label = if base.is_empty() {
        default.and_then(crate::util::parse_url).map(|u| id_of_host(&u.host)).unwrap_or_else(|| "service".into())
    } else {
        crate::util::snake(base).replace('_', "-")
    };
    (format!("{label}.example"), String::new())
}

/// Give a project with no Compose file a virtual agent service when it has a Dockerfile.
/// A node GitHub Action (`action.yml` with `runs.using: node20` and a `runs.main` file in the repository).
pub struct NodeAction {
    pub file: String,
    pub main: String,
    pub node: String,
    pub inputs: Vec<(String, Option<String>, bool)>,
    /// The action's source refuses a non-https endpoint ("must use HTTPS"): its https defaults are kept and
    /// answered by a TLS gateway (R11) instead of being rewritten to http.
    pub https_required: bool,
}

pub fn node_action(root: &Path) -> Option<NodeAction> {
    for f in ["action.yml", "action.yaml"] {
        let Some(t) = read(&root.join(f)) else { continue };
        let Ok(y) = serde_yaml_ng::from_str::<serde_json::Value>(&t) else { continue };
        let using = y.get("runs")?.get("using")?.as_str()?;
        let main = y["runs"].get("main")?.as_str()?;
        if !using.starts_with("node") || !root.join(main).is_file() {
            continue;
        }
        let inputs = y
            .get("inputs")
            .and_then(|i| i.as_object())
            .into_iter()
            .flatten()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.get("default").and_then(|d| d.as_str()).map(String::from),
                    v.get("required").and_then(|r| r.as_bool()).unwrap_or(false),
                )
            })
            .collect();
        return Some(NodeAction {
            file: f.into(),
            main: main.into(),
            node: using.trim_start_matches("node").to_string(),
            inputs,
            https_required: requires_https(root),
        });
    }
    None
}

/// Whether the source refuses endpoints that are not https (`must use HTTPS`, a `startsWith('https://')` check).
pub fn requires_https(root: &Path) -> bool {
    let re = crate::re!(
        r#"(?i)must (?:use|be|start with) https|https (?:is )?(?:required|only)|only https|protocol\s*!==?\s*['"]https:?['"]|startsWith\(\s*['"]https://"#
    );
    walk(&root.join("src"), CODE, &[], 300)
        .iter()
        .filter(|f| !rel(root, f).contains("test"))
        .filter_map(|f| read(f))
        .any(|t| re.is_match(&t))
}

/// The source files a node Action's committed bundle is built from: the entry its build script names
/// (`ncc build src/github-action.cjs -o action`) and the project's own files that entry requires, transitively.
/// A repository can hold more than the Action (a Probot server's deployment code reads `PRIVATE_KEY`, whose presence
/// makes Probot's Actions adapter take another path), so the settings the Action reads are those of this code only.
pub fn action_sources(root: &Path) -> Option<Vec<std::path::PathBuf>> {
    let pkg: serde_json::Value = serde_json::from_str(&read(&root.join("package.json"))?).ok()?;
    let build = pkg.pointer("/scripts/build")?.as_str()?.to_string();
    let entry = crate::re!(r"ncc\s+build\s+(\S+)").captures(&build)?[1].to_string();
    let mut todo = vec![root.join(entry.trim_start_matches("./"))];
    let mut seen: Vec<std::path::PathBuf> = vec![];
    let re = crate::re!(r#"(?:require\(\s*|from\s+|import\s+|import\(\s*)["'](\.{1,2}/[^"']+)["']"#);
    while let Some(f) = todo.pop() {
        // TypeScript sources import `./chat.js` for `chat.ts`.
        let stem =
            f.to_string_lossy().trim_end_matches(".js").trim_end_matches(".cjs").trim_end_matches(".mjs").to_string();
        let Some(f) = [
            f.to_string_lossy().to_string(),
            format!("{stem}.ts"),
            format!("{stem}.tsx"),
            format!("{stem}.js"),
            format!("{stem}.cjs"),
            format!("{stem}.mjs"),
            format!("{stem}/index.ts"),
            format!("{stem}/index.js"),
        ]
        .iter()
        .map(std::path::PathBuf::from)
        .find(|c| c.is_file()) else {
            continue;
        };
        if seen.contains(&f) || seen.len() > 200 {
            continue;
        }
        seen.push(f.clone());
        if let Some(t) = read(&f) {
            for c in re.captures_iter(&t) {
                todo.push(f.parent().unwrap_or(root).join(&c[1]));
            }
        }
    }
    (!seen.is_empty()).then_some(seen)
}

/// The environment variable an action input is given in the Compose model.
pub fn action_input_var(name: &str) -> String {
    let up = name.to_ascii_uppercase().replace(' ', "_");
    if up.contains('-') { format!("GEO_INPUT_{}", up.replace('-', "_")) } else { format!("INPUT_{up}") }
}

/// The Dockerfile generated for a node action: the repository (with its committed bundle) on a Node image.
pub fn action_dockerfile(a: &NodeAction) -> String {
    format!(
        "# inferred by Geometer: {} is a node{} GitHub Action, run as Actions runs it (node {}).\nFROM node:{}-slim\nWORKDIR /action\nCOPY . .\n",
        a.file,
        a.node,
        a.main,
        if a.node.is_empty() { "20" } else { &a.node }
    )
}

/// Environment of a node action: the GitHub context Actions sets (pointed at the tool world) and its
/// inputs as `INPUT_<NAME>`: their defaults, test credentials for keys and tokens, base URLs of a
/// model or another service pointed at the tool world.
fn action_env(a: &NodeAction) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = [
        ("GITHUB_ACTIONS", "true"),
        ("GITHUB_API_URL", "http://github.example/api/v3"),
        ("GITHUB_SERVER_URL", "http://github.example"),
        ("GITHUB_GRAPHQL_URL", "http://github.example/api/graphql"),
        ("GITHUB_REPOSITORY", "octocat/Hello-World"),
        ("GITHUB_EVENT_NAME", "pull_request"),
        ("GITHUB_WORKSPACE", "/action"),
        ("GITHUB_RUN_ID", "1"),
        ("GITHUB_ACTOR", "octocat"),
        ("RUNNER_TEMP", "/tmp"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    for (name, default, _required) in &a.inputs {
        // A name with a dash (`openai-api-key`) is not a valid shell variable name, and a shell drops such
        // variables before it starts a program: it travels as `GEO_INPUT_OPENAI_API_KEY` and the task
        // command hands it to the program under its real name with `env`.
        let key = action_input_var(name);
        let low = name.to_ascii_lowercase();
        let secret = ["token", "key", "secret", "password"].iter().any(|w| low.contains(w));
        let url_like = ["base-url", "base_url", "endpoint", "api-url", "api_url", "api-base", "api_base"]
            .iter()
            .any(|w| low.contains(w))
            || default.as_deref().is_some_and(|d| d.starts_with("http://") || d.starts_with("https://"));
        let https_default = default
            .as_deref()
            .filter(|d| a.https_required && d.starts_with("https://") && crate::util::parse_url(d).is_some());
        let value = if url_like && https_default.is_some() {
            // The action refuses http: keep its own https endpoint; the environment intercepts it with TLS.
            https_default.map(String::from)
        } else if url_like {
            let (host, base) = host_for(&low.replace('-', "_").to_ascii_uppercase(), default.as_deref());
            Some(format!("http://{host}{base}"))
        } else if secret {
            Some(if low.contains("github") || low == "token" {
                "ghs_test_not_a_real_token".to_string()
            } else {
                format!("test-{low}-not-a-real-secret")
            })
        } else {
            default.clone().filter(|d| !d.is_empty() && !d.contains("${{"))
        };
        if let Some(v) = value {
            env.insert(key, v);
        }
    }
    env.entry("GITHUB_TOKEN".into()).or_insert_with(|| "ghs_test_not_a_real_token".into());
    env
}

pub fn virtual_service(project: &Project) -> Option<Svc> {
    if project.has_compose || project.services.iter().any(|s| s.application) {
        return None;
    }
    let root = &project.root;
    let dockerfile = ["Dockerfile", "docker/Dockerfile", "Dockerfile.agent"]
        .into_iter()
        .find(|f| root.join(f).is_file())
        .filter(|_| project.dockerfile_failed.is_none() || node_action(root).is_none());
    let Some(dockerfile) = dockerfile else {
        let Some(a) = node_action(root) else { return framework_service(root) };
        let mut env = action_env(&a);
        // Probot builds its GitHub client from `GHE_HOST`/`GHE_PROTOCOL` (its GitHub Enterprise settings), not from
        // the Actions context variable `GITHUB_API_URL`: without them the adapter calls api.github.com.
        if read(&root.join("package.json"))
            .is_some_and(|t| t.contains("\"probot\"") || t.contains("@probot/adapter-github-actions"))
        {
            env.insert("GHE_HOST".into(), "github.example".into());
            env.insert("GHE_PROTOCOL".into(), "http".into());
        }
        // An Action that declares no inputs is configured only through its environment (Probot-style bots read
        // `process.env.OPENAI_API_ENDPOINT`): the endpoint settings its code reads point at the tool world, as for a
        // Dockerfile project. (The credentials it reads get test values in the Compose model.)
        if a.inputs.is_empty() {
            let own = action_sources(root);
            for s in env_settings_in(root, ".", own.as_deref()) {
                if is_secret(&s.name) || env.contains_key(&s.name) {
                    continue;
                }
                if let Some(v) = github_context_value(&s.name) {
                    env.insert(s.name.clone(), v.into());
                } else if is_base_url(&s.name, s.default.as_deref()) {
                    let (host, base) = host_for(&s.name, s.default.as_deref());
                    env.insert(s.name.clone(), format!("http://{host}{base}"));
                }
            }
        }
        return Some(Svc {
            id: "agent".into(),
            application: true,
            context: Some(".".into()),
            dockerfile: Some("action.Dockerfile".into()),
            env,
            command: vec![],
            aliases: vec![],
        });
    };
    let mut env = BTreeMap::new();
    for s in env_settings(root, ".") {
        if is_secret(&s.name) {
            continue;
        }
        // GitHub context the code reads from its environment (a container Action, run as Actions runs it):
        // the pull request the provider's description makes up (octocat/Hello-World#1347).
        if let Some(v) = github_context_value(&s.name) {
            env.insert(s.name.clone(), v.into());
            continue;
        }
        if is_base_url(&s.name, s.default.as_deref()) {
            let (host, base) = host_for(&s.name, s.default.as_deref());
            env.insert(s.name.clone(), format!("http://{host}{base}"));
        }
    }
    let svc = Svc {
        id: "agent".into(),
        application: true,
        context: Some(".".into()),
        dockerfile: Some(dockerfile.into()),
        env,
        command: vec![],
        aliases: vec![],
    };
    // Only an agent gets an environment inferred for it: a plain service (an API with a Dockerfile) keeps the
    // environment the planner already derives for it.
    let model_env = svc.env.iter().any(|(k, v)| {
        crate::util::parse_url(v).is_some_and(|u| crate::endpoints::is_model_endpoint(k, &u.host, &u.path))
    });
    // An agent in the project's own image gets the model clients' standard settings too, so a client that reads
    // its SDK's variable (`GOOGLE_GEMINI_BASE_URL`) and not a setting the code names still reaches the stand-in.
    (model_env || crate::tasks::is_agent(root, &svc, &Endpoints::default())).then(|| {
        let mut svc = svc;
        point_model_clients_at_the_stand_in(&mut svc.env);
        svc
    })
}

/// The standard settings each model client reads, pointed at the stand-in the tool world answers (never a real
/// provider), with test keys. Claude and Gemini clients use the same stand-in (real-agents slice 6): it answers
/// Anthropic Messages and Gemini generateContent as well as the OpenAI shapes. Settings the project already has win.
pub fn point_model_clients_at_the_stand_in(env: &mut BTreeMap<String, String>) {
    for (k, v) in [
        ("OPENAI_BASE_URL", "http://model.example/v1"),
        ("OPENAI_API_KEY", "test-openai-api-key-not-a-real-secret"),
        ("ANTHROPIC_BASE_URL", "http://model.example"),
        ("ANTHROPIC_API_KEY", "test-anthropic-api-key-not-a-real-secret"),
        ("GOOGLE_GEMINI_BASE_URL", "http://model.example"),
        // Vertex AI through the same SDKs (`vertexai=True`): the base address is read the same way. The SDK still
        // looks for Google credentials itself unless the project passes an API key (express mode).
        ("GOOGLE_VERTEX_BASE_URL", "http://model.example"),
        ("GEMINI_API_KEY", "test-gemini-api-key-not-a-real-secret"),
        ("GOOGLE_API_KEY", "test-google-api-key-not-a-real-secret"),
        ("GOOGLE_GENERATIVE_AI_API_KEY", "test-google-api-key-not-a-real-secret"),
    ] {
        env.entry(k.into()).or_insert_with(|| v.into());
    }
}

/// An agent written with an agent framework, in a project with no Dockerfile, Compose file or Action: the
/// service the generated `framework.Dockerfile` builds ([`crate::frameworks`]).
fn framework_service(root: &Path) -> Option<Svc> {
    let f = crate::frameworks::detect(root)?;
    let mut env = crate::frameworks::environment(root, &f);
    point_model_clients_at_the_stand_in(&mut env);
    // A service a tool's code calls (`env["PAYMENTS_URL"]` in a function tool) is pointed at the tool world, as for
    // a Dockerfile project (ADR-0042: the in-process hook then sees the call, and the tool world its effect).
    for s in env_settings(root, if f.dir.is_empty() { "." } else { &f.dir }) {
        if is_secret(&s.name) || env.contains_key(&s.name) || is_model_key(&s.name, "") {
            continue;
        }
        // A setting only a test file reads is not the agent's own; and a tool named `agent` would share the agent
        // service's name on the network.
        let in_tests =
            s.at.split('/').any(|p| p == "tests" || p == "test" || p.starts_with("test_") || p.ends_with("_test.py"));
        if in_tests {
            continue;
        }
        if is_base_url(&s.name, s.default.as_deref()) {
            let (host, base) = host_for(&s.name, s.default.as_deref());
            if host.split('.').next() == Some("agent") {
                continue;
            }
            env.insert(s.name.clone(), format!("http://{host}{base}"));
        }
    }
    Some(Svc {
        id: "agent".into(),
        application: true,
        context: Some(".".into()),
        dockerfile: Some(crate::frameworks::DOCKERFILE.into()),
        env,
        command: vec![],
        aliases: vec![],
    })
}

/// Whether a project's own Dockerfile has an alternative environment to fall back on if it does not
/// build: the project is a node GitHub Action with a committed bundle (no Compose file, an Action image
/// needs no dependency install).
pub fn dockerfile_fallback_available(root: &Path) -> bool {
    node_action(root).is_some()
        && ["Dockerfile", "docker/Dockerfile", "Dockerfile.agent"].iter().any(|f| root.join(f).is_file())
        && !["docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"]
            .iter()
            .any(|f| root.join(f).is_file())
}

/// The stand-in value of a credential the project reads. A project that checks the shape of a key (Stripe test keys
/// start with `sk_test_`) refuses the generic value, so a provider's shape is kept; none of these is a real secret.
fn test_secret(name: &str) -> String {
    let n = name.to_ascii_uppercase();
    if n.contains("STRIPE") && (n.ends_with("KEY") || n.ends_with("SECRET")) && !n.contains("PUBLISHABLE") {
        return "sk_test_geometer_not_a_real_secret".into();
    }
    format!("test-{}-not-a-real-secret", crate::util::snake(name).replace('_', "-"))
}

pub fn synthesize(project: &Project, eps: &Endpoints, _answers: &Answers) -> Synth {
    let mut out = Synth::default();
    let Some(svc) = virtual_service(project).or_else(|| {
        // The project was given a virtual service by `infer` already.
        project
            .services
            .iter()
            .find(|s| s.id == "agent" && s.application && s.dockerfile.is_some() && !project.has_compose)
            .cloned()
    }) else {
        return out;
    };
    if svc.dockerfile.as_deref() == Some(crate::frameworks::DOCKERFILE)
        && let Some(f) = crate::frameworks::detect(&project.root)
    {
        let mut dockerfile = crate::frameworks::dockerfile(&f);
        // Declared stdio MCP servers that may run (or be installed at this build step) go behind Geometer's bridge.
        let bound: std::collections::BTreeSet<String> = eps.tools.iter().map(|t| t.host.clone()).collect();
        let servers = crate::mcp_servers::declared(project, &bound);
        let add = crate::mcp_bridge::additions(project, &servers, &f.dir);
        dockerfile.push_str(&add.dockerfile);
        out.files.insert(crate::frameworks::DOCKERFILE.into(), dockerfile);
        if let Some(ignore) = crate::frameworks::dockerignore(&f) {
            out.files.insert(format!("{}.dockerignore", crate::frameworks::DOCKERFILE), ignore);
        }
        for n in &add.bridged {
            out.facts.push(fact(
                "mcp_server",
                n,
                format!("`{n}` runs behind Geometer's bridge in the generated image: its tools/list is recorded and each tools/call is observed, held and faulted like an HTTP MCP call"),
                "mcp_config",
                "generated image",
                Conf::Certain,
            ));
        }
        for (n, why) in &add.unbridged {
            out.facts.push(fact(
                "mcp_server",
                n,
                format!("`{n}` is not behind the bridge: {why}"),
                "mcp_config",
                "generated image",
                Conf::Certain,
            ));
        }
        out.facts.push(crate::frameworks::environment_fact(&f, svc.env.len()));
        out.facts.extend(crate::frameworks::facts(&f));
    }
    let action = if svc.dockerfile.as_deref() == Some("action.Dockerfile") { node_action(&project.root) } else { None };
    if let Some(a) = &action {
        out.files.insert("action.Dockerfile".into(), action_dockerfile(a));
        out.facts.push(fact(
            "environment",
            "agent",
            format!("no Compose file or Dockerfile, but {} is a node GitHub Action: it is run as Actions runs it, in a Node image built from the repository (its committed bundle {}), with the GitHub context and its inputs pointing at the tool world", a.file, a.main),
            "action_yml",
            a.file.clone(),
            Conf::Likely,
        ));
        if let Some(why) = &project.dockerfile_failed {
            out.facts.push(fact(
                "environment",
                "agent",
                format!("the project's own Dockerfile did not build ({why}), so the Action's committed bundle is run instead of it"),
                "dockerfile_build_failed",
                "Dockerfile".to_string(),
                Conf::Certain,
            ));
        }
    }
    // A node Action with inputs gets its credentials as inputs; one without reads them from its environment.
    let secrets: BTreeSet<String> = if action.as_ref().is_some_and(|a| !a.inputs.is_empty()) {
        BTreeSet::new()
    } else {
        let own = action.as_ref().and_then(|_| action_sources(&project.root));
        env_settings_in(&project.root, ".", own.as_deref())
            .into_iter()
            .filter(|s| is_secret(&s.name) && !svc.env.contains_key(&s.name))
            .map(|s| s.name)
            .collect()
    };
    let mut y = String::from(
        "# inferred by Geometer: the project has no Compose file, so its Dockerfile becomes one service.\n# Endpoint settings point at hostnames the tool world answers; credentials are test values.\nservices:\n  agent:\n    build:\n      context: .\n",
    );
    y.push_str(&format!("      dockerfile: {}\n", q(svc.dockerfile.as_deref().unwrap_or("Dockerfile"))));
    y.push_str("    environment:\n");
    for (k, v) in &svc.env {
        y.push_str(&format!("      {k}: {}\n", q(v)));
    }
    for s in &secrets {
        y.push_str(&format!("      {s}: {}\n", q(&test_secret(s))));
    }
    // The container only stays up for tasks to be run in it (`exec`). An image that sets an ENTRYPOINT would
    // receive `sleep infinity` as its arguments (pr-agent's `cli` stage refuses `sleep` and exits), so the idle
    // process is the entrypoint itself.
    y.push_str("    entrypoint: [\"sleep\", \"infinity\"]\n");
    // Other services the framework's project needs (a Temporal worker needs a Temporal server: the official dev-server image).
    if svc.dockerfile.as_deref() == Some(crate::frameworks::DOCKERFILE)
        && let Some((yaml, waits)) =
            crate::frameworks::detect(&project.root).and_then(|f| crate::frameworks::services(&f))
    {
        y.push_str("    depends_on:\n");
        for w in waits {
            y.push_str(&format!("      {w}:\n        condition: service_healthy\n"));
        }
        y.push_str(&yaml);
    }
    if action.is_none() && svc.dockerfile.as_deref() != Some(crate::frameworks::DOCKERFILE) {
        out.facts.push(fact(
        "environment",
        "agent",
        format!(
            "no Compose file: the Dockerfile ({}) becomes the agent service; {} endpoint setting(s) point at the tool world, {} credential(s) get test values",
            svc.dockerfile.clone().unwrap_or_default(),
            svc.env.len(),
            secrets.len()
        ),
        "dockerfile",
        svc.dockerfile.clone().unwrap_or_default(),
        Conf::Likely,
    ));
    }
    let _ = eps;
    out.yaml = Some(y);
    out
}

#[cfg(test)]
mod tests {
    use super::test_secret;

    #[test]
    fn a_stripe_key_keeps_the_shape_the_project_checks() {
        assert_eq!(test_secret("STRIPE_API_KEY"), "sk_test_geometer_not_a_real_secret");
        assert_eq!(test_secret("STRIPE_SECRET_KEY"), "sk_test_geometer_not_a_real_secret");
        assert_eq!(test_secret("OPENAI_API_KEY"), "test-openai-api-key-not-a-real-secret");
        assert_eq!(test_secret("STRIPE_PUBLISHABLE_KEY"), "test-stripe-publishable-key-not-a-real-secret");
    }
    use super::*;

    #[test]
    fn dockerfile_only_project_gets_a_service_pointed_at_the_tool_world() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("Dockerfile"), "FROM python:3.12\nCOPY . /app\n").unwrap();
        std::fs::write(d.path().join("agent.py"), "import os\nb = os.getenv(\"GITHUB_API_URL\", \"https://api.github.com\")\nm = os.environ.get(\"OPENAI_BASE_URL\")\nk = os.environ[\"OPENAI_API_KEY\"]\n").unwrap();
        let p = Project { root: d.path().to_path_buf(), has_compose: false, services: vec![], ..Default::default() };
        let v = virtual_service(&p).unwrap();
        assert_eq!(v.env["GITHUB_API_URL"], "http://github.example/api/v3");
        assert_eq!(v.env["OPENAI_BASE_URL"], "http://model.example/v1");
        assert_eq!(v.env["OPENAI_API_KEY"], "test-openai-api-key-not-a-real-secret");
        let with =
            Project { root: d.path().to_path_buf(), has_compose: false, services: vec![v], ..Default::default() };
        let s = synthesize(&with, &Endpoints::default(), &Answers::new());
        let y = s.yaml.unwrap();
        assert!(y.contains("OPENAI_API_KEY: \"test-openai-api-key-not-a-real-secret\""), "{y}");
        let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(&y).unwrap();
        assert!(parsed["services"]["agent"]["environment"]["GITHUB_API_URL"].is_string());
    }

    #[test]
    fn an_agent_in_its_own_image_gets_every_model_clients_standard_settings_and_never_a_real_provider() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("Dockerfile"), "FROM python:3.12\nCOPY . /app\nCMD [\"python\", \"agent.py\"]\n")
            .unwrap();
        std::fs::write(d.path().join("requirements.txt"), "google-genai\n").unwrap();
        // The code names no model URL setting: the client reads its SDK's own variable.
        std::fs::write(d.path().join("agent.py"), "from google import genai\nclient = genai.Client()\nclient.models.generate_content(model='gemini-2.0-flash', contents='hi')\n").unwrap();
        let p = Project { root: d.path().to_path_buf(), has_compose: false, services: vec![], ..Default::default() };
        let v = virtual_service(&p).expect("the agent in its own image");
        assert_eq!(v.env["GOOGLE_GEMINI_BASE_URL"], "http://model.example");
        assert_eq!(v.env["ANTHROPIC_BASE_URL"], "http://model.example");
        assert_eq!(v.env["OPENAI_BASE_URL"], "http://model.example/v1");
        for (k, val) in &v.env {
            if k.ends_with("_BASE_URL") {
                assert!(val.starts_with("http://model.example"), "{k} must not name a real provider: {val}");
            }
        }
        // The binding is then found from those settings.
        let with = Project { root: d.path().to_path_buf(), services: vec![v], ..Default::default() };
        let eps = crate::endpoints::discover(&with, &Default::default());
        assert!(eps.models.iter().any(|m| m.host == "model.example"), "{:?}", eps.models.len());
        // A setting the project already chose is kept.
        let mut env = BTreeMap::from([("GOOGLE_GEMINI_BASE_URL".to_string(), "http://mine.example".to_string())]);
        point_model_clients_at_the_stand_in(&mut env);
        assert_eq!(env["GOOGLE_GEMINI_BASE_URL"], "http://mine.example");
    }

    #[test]
    fn a_dockerfile_that_did_not_build_gives_way_to_the_actions_committed_bundle() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("Dockerfile"), "FROM node:18-slim\nRUN yarn install --frozen-lockfile\n").unwrap();
        std::fs::write(d.path().join("action.yml"), "name: x\nruns:\n  using: node20\n  main: action/index.cjs\ninputs:\n  openai-base-url:\n    default: https://api.openai.com/v1\n").unwrap();
        std::fs::create_dir(d.path().join("action")).unwrap();
        std::fs::write(d.path().join("action/index.cjs"), "process.env.GITHUB_REPOSITORY;\n").unwrap();
        assert!(dockerfile_fallback_available(d.path()));
        let p = Project { root: d.path().to_path_buf(), ..Default::default() };
        // the project's own Dockerfile is the environment until a build of it has failed
        assert!(
            virtual_service(&p).is_none()
                || virtual_service(&p).unwrap().dockerfile.as_deref() != Some("action.Dockerfile")
        );
        let failed = Project {
            root: d.path().to_path_buf(),
            dockerfile_failed: Some("error minimatch@10.0.1: The engine \"node\" is incompatible".into()),
            ..Default::default()
        };
        let v = virtual_service(&failed).expect("the action's environment");
        assert_eq!(v.dockerfile.as_deref(), Some("action.Dockerfile"));
        let with = Project { services: vec![v], ..failed };
        let s = synthesize(&with, &Endpoints::default(), &Answers::new());
        assert!(s.files.contains_key("action.Dockerfile"));
        assert!(
            s.facts.iter().any(|f| f.source == "dockerfile_build_failed" && f.detail.contains("minimatch")),
            "{:?}",
            s.facts
        );
    }

    #[test]
    fn an_action_without_inputs_reads_its_settings_from_the_code_it_is_built_from_only() {
        let d = tempfile::tempdir().unwrap();
        let w = |p: &str, c: &str| {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, c).unwrap();
        };
        w("action.yml", "name: bot\nruns:\n  using: node24\n  main: action/index.cjs\n");
        w("action/index.cjs", "console.log(1)\n");
        w(
            "package.json",
            "{\"dependencies\": {\"probot\": \"^12\"}, \"scripts\": {\"build\": \"rm -rf dist && rollup -c && ncc build src/github-action.cjs -o action\"}}",
        );
        w("src/github-action.cjs", "const { robot } = require('./bot');\n");
        w("src/bot.ts", "import { Chat } from './chat.js';\nconst k = process.env.OPENAI_API_KEY;\n");
        w("src/chat.ts", "const e = process.env.OPENAI_API_ENDPOINT || '';\n");
        // Probot's server deployment code is in the repository too, and is not part of the Action
        w("api/webhook.ts", "const k = process.env.PRIVATE_KEY; const s = process.env.WEBHOOK_SECRET;\n");
        w(".env.example", "PRIVATE_KEY=\nWEBHOOK_SECRET=\nAPP_ID=\n");
        let p = Project { root: d.path().to_path_buf(), ..Default::default() };
        let v = virtual_service(&p).unwrap();
        assert_eq!(v.env["OPENAI_API_ENDPOINT"], "http://model.example/v1");
        assert_eq!((v.env["GHE_HOST"].as_str(), v.env["GHE_PROTOCOL"].as_str()), ("github.example", "http"));
        let with = Project { services: vec![v], ..p };
        let y = synthesize(&with, &Endpoints::default(), &Answers::new()).yaml.unwrap();
        assert!(y.contains("OPENAI_API_KEY: \"test-openai-api-key-not-a-real-secret\""), "{y}");
        assert!(!y.contains("PRIVATE_KEY") && !y.contains("WEBHOOK_SECRET"), "{y}");
    }
}
