//! MCP servers a project declares (ADR-0025), and which of them may be started to list their tools.
//!
//! An MCP host's configuration (`agent.json`, `.mcp.json`, `mcp.json`, a config baked into the image by a
//! Dockerfile heredoc, or a dictionary in source) names servers as a stdio command or a URL. Reading it is
//! static: nothing here starts anything. Each declaration gets a verdict:
//!
//! - `run`: a stdio server that runs a program of the project itself (an interpreter and a script or module
//!   the project or its image holds) with no credentials: the host may start it, **inside the sandbox
//!   only**, once, to ask `tools/list`;
//! - `install` (ADR-0050 (c), real-agents slice 9): an `npx` or `uvx` server of a framework agent built from a
//!   generated image: the package is installed at the image's build step (the only moment the network is used),
//!   its resolved version and hash are recorded, and it then runs offline like a `run` server;
//! - `simulated`: a URL on a host the tool world already answers (nothing to start);
//! - `refused`: it needs the network (a package launcher such as `npx`/`uvx`/`docker run` downloads what it
//!   runs, an `https` URL on a host outside the tool world, `@latest`) or credentials (a token or key in its
//!   environment, an authorization header, a key argument), or it is not a program the project holds. The
//!   reason is kept and reported.
//!
//! What a listing returns is applied by [`crate::contracts`] (source `mcp_tools_list`).

use crate::Project;
use crate::util::{read, rel, walk};
use serde::{Deserialize, Serialize};
use serde_json::Value as J;
use std::collections::{BTreeMap, BTreeSet};

/// One declared MCP server and what may be done with it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct McpServer {
    pub name: String,
    /// `stdio` or `url`.
    pub transport: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub url: Option<String>,
    /// Where the project declares it.
    pub at: String,
    /// `run`, `install`, `simulated` or `refused`.
    pub verdict: String,
    pub reason: String,
    /// The package an `install` server launches (`npx`/`uvx`).
    #[serde(default)]
    pub package: Option<Package>,
    /// Credentials the server was given a placeholder for, because the host it calls is answered by a simulated
    /// provider (D28): environment variables and flags by name. Empty for a server that needs none.
    #[serde(default)]
    pub placeholders: Vec<String>,
    /// The simulated provider and host that answer such a server: `(provider, host)`.
    #[serde(default)]
    pub answered_by: Option<(String, String)>,
}

/// A package a launcher (`npx`, `uvx`) downloads and runs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Package {
    /// `npm` or `pypi`.
    pub manager: String,
    pub name: String,
    /// Requested version or tag (`1.2.3`, `latest`), when the launch line names one.
    pub requested: Option<String>,
    /// The arguments after the package: the server's own.
    pub args: Vec<String>,
    /// A git or URL spec (`github:org/repo#sha`, `git+https://host/org/repo.git`, `https://host/x.tgz`) the package is
    /// installed from instead of a registry; `name` is then only the last path segment, for display.
    #[serde(default)]
    pub source: Option<String>,
}

impl Package {
    /// What the install step is given (`name@1.2.3`, `name==1.2.3`, or the bare name).
    pub fn install_spec(&self) -> String {
        if let Some(src) = &self.source {
            return src.clone();
        }
        match (&self.requested, self.manager.as_str()) {
            (Some(v), "pypi") if v != "latest" => format!("{}=={v}", self.name),
            (Some(v), _) if v != "latest" => format!("{}@{v}", self.name),
            _ => self.name.clone(),
        }
    }
}

/// A git or URL package spec Geometer installs at the build step (https and git only; never a path or `file:`).
pub fn is_source_spec(spec: &str) -> bool {
    let safe = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || "-_.:/@#+~=%?&".contains(c));
    if !safe(spec) {
        return false;
    }
    spec.starts_with("github:")
        || spec.starts_with("gitlab:")
        || spec.starts_with("bitbucket:")
        || spec.starts_with("git+https://")
        || spec.starts_with("git+ssh://")
        || spec.starts_with("https://")
        || (!spec.starts_with(['.', '/', '@', '-', '~'])
            && !spec.contains(':')
            && spec.split('#').next().unwrap_or("").matches('/').count() == 1)
}

/// Does a git spec name a commit (`#<40 hex>` or `#<7+ hex>`)? A URL spec is pinned by its hash, recorded at install.
pub fn source_pinned_to_commit(spec: &str) -> bool {
    spec.rsplit_once('#').is_some_and(|(_, r)| r.len() >= 7 && r.chars().all(|c| c.is_ascii_hexdigit()))
}

fn source_name(spec: &str) -> String {
    let t = spec.split('#').next().unwrap_or(spec).trim_end_matches('/');
    t.rsplit(['/', ':']).next().unwrap_or(t).trim_end_matches(".git").trim_end_matches(".tgz").to_string()
}

fn valid_package_name(n: &str) -> bool {
    !n.is_empty()
        && !n.starts_with(['.', '/', '-', '~'])
        && !n.contains("://")
        && !n.contains(':')
        && !n.contains("..")
        && n.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@/".contains(c))
}

/// The package an `npx` or `uvx` line launches: `npx -y @scope/pkg@1.2.3 --flag`, `uvx --from pkg==1.0 tool`.
/// `None` for anything that is not a plain registry package (a URL, a git or path spec, `-c`, `--package`).
pub fn parse_launcher(command: &str, args: &[String]) -> Option<Package> {
    let base = command.rsplit('/').next().unwrap_or("");
    let (manager, with_value): (&str, &[&str]) = match base {
        "npx" => ("npm", &["-p", "--package", "-c", "--call"]),
        "uvx" => ("pypi", &["--from", "--with", "--python", "-p", "--index", "--with-requirements"]),
        _ => return None,
    };
    let mut from: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if a.starts_with('-') {
            if base == "npx" && (matches!(a, "-p" | "--package" | "-c" | "--call") || a.contains('=')) {
                return None; // several packages, a shell command: not one plain package
            }
            if base == "uvx" && a == "--from" {
                from = args.get(i + 1).cloned();
                i += 2;
                continue;
            }
            if base == "uvx" && matches!(a, "--with" | "--with-requirements" | "--index") {
                return None;
            }
            i += if with_value.contains(&a) { 2 } else { 1 };
            continue;
        }
        break;
    }
    let spec = from.or_else(|| args.get(i).cloned())?;
    let rest: Vec<String> = if base == "uvx" && args.get(i).is_some() && args.iter().any(|a| a == "--from") {
        args[i..].to_vec() // the command to run inside the tool, then its arguments
    } else {
        args.get(i + 1..).map(|r| r.to_vec()).unwrap_or_default()
    };
    if is_source_spec(&spec) {
        return Some(Package {
            manager: manager.into(),
            name: source_name(&spec),
            requested: None,
            args: rest,
            source: Some(spec),
        });
    }
    let (name, requested) = split_spec(manager, &spec);
    if !valid_package_name(&name) {
        return None;
    }
    Some(Package { manager: manager.into(), name, requested, args: rest, source: None })
}

fn split_spec(manager: &str, spec: &str) -> (String, Option<String>) {
    if manager == "pypi" {
        if let Some((n, v)) = spec.split_once("==") {
            return (n.to_string(), Some(v.to_string()));
        }
        if let Some((n, v)) = spec.split_once('@') {
            return (n.to_string(), Some(v.to_string()));
        }
        return (spec.to_string(), None);
    }
    // npm: a scope's `@` is not a version separator.
    match spec[1.min(spec.len())..].find('@') {
        Some(i) => (spec[..i + 1].to_string(), Some(spec[i + 2..].to_string())),
        None => (spec.to_string(), None),
    }
}

/// The runtime a generated framework image can install packages for (`node` for `npx`, `python` for `uvx`),
/// when the project's only environment is the generated image.
pub fn install_runtime(project: &Project) -> Option<&'static str> {
    if !project.services.iter().any(|s| s.application && s.dockerfile.as_deref() == Some(crate::frameworks::DOCKERFILE))
    {
        return None;
    }
    let kind = crate::frameworks::detect(&project.root)?.kind;
    Some(if kind == crate::frameworks::Kind::Mastra || kind.is_node_script() { "node" } else { "python" })
}

impl McpServer {
    /// The command line, as text.
    pub fn line(&self) -> String {
        match (&self.command, &self.url) {
            (Some(c), _) => {
                std::iter::once(c.as_str()).chain(self.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ")
            }
            (None, Some(u)) => u.clone(),
            _ => String::new(),
        }
    }
}

const CONFIG_NAMES: &[&str] = &[
    "agent.json",
    "mcp.json",
    ".mcp.json",
    "mcp_servers.json",
    "mcp-servers.json",
    "claude_desktop_config.json",
    "settings.json",
];
/// Programs that download what they run.
const LAUNCHERS: &[&str] = &[
    "npx", "bunx", "pnpx", "uvx", "pipx", "docker", "podman", "nerdctl", "deno", "npm", "pnpm", "yarn", "bun", "uv",
    "poetry", "pipenv", "cargo", "go", "dotnet", "java", "mvn", "gradle",
];
/// Programs that run a script the project or image holds.
const INTERPRETERS: &[&str] =
    &["node", "python", "python3", "python3.11", "python3.12", "tsx", "ts-node", "sh", "bash", "ruby", "php"];

/// The MCP servers a project declares, with verdicts. `bound_hosts`: hosts the tool world answers (tool
/// endpoints already inferred), so a URL on one of them is `simulated`.
pub fn declared(project: &Project, bound_hosts: &BTreeSet<String>) -> Vec<McpServer> {
    let mut raw: Vec<McpServer> = vec![];
    // 1. JSON configuration files in the project.
    for f in walk(&project.root, &[".json"], &[], 4000) {
        let n = f.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
        if n.ends_with("-lock.json")
            || n.starts_with("tsconfig")
            || n == "package.json"
            || n == "composer.json"
            || n == "settings.json" && !f.to_string_lossy().contains(".vscode")
        {
            continue;
        }
        let named = CONFIG_NAMES.contains(&n.as_str()) || n.contains("mcp");
        let Ok(md) = std::fs::metadata(&f) else { continue };
        if md.len() > 400_000 {
            continue;
        }
        let Some(t) = read(&f) else { continue };
        if !(named || t.contains("mcpServers") || t.contains("mcp_servers")) {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<J>(&t) {
            servers_in(&v, &rel(&project.root, &f), 0, &mut raw);
        }
    }
    // 2. Configuration files the image creates (Dockerfile heredocs).
    for s in project.services.iter().filter(|s| s.application) {
        let Some(d) = &s.dockerfile else { continue };
        let ctx = s.context.clone().unwrap_or_default();
        let p = std::path::Path::new(d);
        let path = if p.is_absolute() { p.to_path_buf() } else { project.root.join(&ctx).join(d) };
        let Some(text) = read(&path) else { continue };
        for (dest, body) in crate::tasks::parse_dockerfile(&text).drivers {
            if let Ok(v) = serde_json::from_str::<J>(body.trim()) {
                servers_in(
                    &v,
                    &format!(
                        "{} (created by {})",
                        dest,
                        path.strip_prefix(&project.root).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(
                            |_| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                        )
                    ),
                    0,
                    &mut raw,
                );
            }
        }
    }
    // 3. A dictionary in source (`"type": "stdio", "command": "npx", "args": [...]`).
    let cmd_re = crate::re!(
        r#"(?:["']command["']|\bcommand)\s*[:=]\s*["']([^"']+)["']\s*,\s*(?:["']args["']|\bargs)\s*[:=]\s*\[([^\]]*)\]"#
    );
    for f in walk(&project.root, &[".py", ".ts", ".js", ".mjs", ".mts"], &[], 1500) {
        let r = rel(&project.root, &f);
        if r.contains("test") || r.contains("node_modules") {
            continue;
        }
        let Some(t) = read(&f) else { continue };
        if !t.contains("stdio") && !t.contains("mcp") && !t.contains("MCP") {
            continue;
        }
        for c in cmd_re.captures_iter(&t) {
            let args: Vec<String> =
                crate::re!(r#"["']([^"']*)["']"#).captures_iter(&c[2]).map(|a| a[1].to_string()).collect();
            let at = format!("{r}: \"command\": \"{}\"", &c[1]);
            raw.push(McpServer {
                name: String::new(),
                transport: "stdio".into(),
                command: Some(c[1].to_string()),
                args,
                at,
                ..Default::default()
            });
        }
    }
    // Names, dedup, verdicts.
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut out = vec![];
    for mut s in raw {
        // Geometer's own assistant server (`geo mcp serve`) is how a coding assistant reaches Geometer. It is not
        // the agent's tool, so it is never tested as one (ADR-0051).
        if is_geometer_server(&s) {
            continue;
        }
        if !seen.insert((s.line(), s.transport.clone())) {
            continue;
        }
        if s.name.is_empty() {
            s.name = match &s.command {
                Some(_) => crate::util::snake(
                    &s.args
                        .iter()
                        .rev()
                        .find(|a| !a.starts_with('-'))
                        .cloned()
                        .unwrap_or_else(|| s.command.clone().unwrap_or_default()),
                ),
                None => crate::util::snake(
                    s.url.as_deref().and_then(crate::util::parse_url).map(|u| u.host).as_deref().unwrap_or("server"),
                ),
            };
            if s.name.is_empty() {
                s.name = "server".into();
            }
        }
        let (v, r) = judge(&s, project, bound_hosts);
        if v == "install" {
            s.package = s.command.as_deref().and_then(|c| parse_launcher(c, &s.args));
            if !credentials(&s).is_empty() {
                s.answered_by = s.package.as_ref().and_then(|p| answered_by(p, &s));
                s.placeholders = credentials(&s);
            }
        }
        s.verdict = v.into();
        s.reason = r;
        out.push(s);
    }
    out
}

/// Is this `geo mcp serve` (the program may be a path, and `--home <dir>` may come first)?
fn is_geometer_server(s: &McpServer) -> bool {
    let Some(c) = &s.command else { return false };
    let base = c.rsplit(['/', '\\']).next().unwrap_or(c);
    matches!(base, "geo" | "geo.exe") && s.args.windows(2).any(|w| w[0] == "mcp" && w[1] == "serve")
}

/// Servers named by a configuration value: an array under `servers`, or an object under `servers`,
/// `mcpServers`, `mcp_servers` (keyed by name), searched a few levels deep.
fn servers_in(v: &J, at: &str, depth: usize, out: &mut Vec<McpServer>) {
    if depth > 3 {
        return;
    }
    let J::Object(m) = v else { return };
    for (k, x) in m {
        if matches!(k.as_str(), "servers" | "mcpServers" | "mcp_servers" | "mcp") {
            match x {
                J::Array(a) => a.iter().for_each(|s| add_server(s, None, at, out)),
                J::Object(o) if o.values().all(|s| s.is_object()) && !o.is_empty() && !o.contains_key("servers") => {
                    o.iter().for_each(|(n, s)| add_server(s, Some(n), at, out))
                }
                J::Object(_) => servers_in(x, at, depth + 1, out),
                _ => {}
            }
        } else if x.is_object() {
            servers_in(x, at, depth + 1, out);
        }
    }
}

fn add_server(s: &J, name: Option<&str>, at: &str, out: &mut Vec<McpServer>) {
    // A server `geo mcp wrap` put behind the proxy is read as the original, before anything else sees it (ADR-0053).
    if let Some(original) = geo_discover::mcp_wrap::unwrap_value(s) {
        return add_server(&original, name, at, out);
    }
    let str_of = |k: &str| s.get(k).and_then(|x| x.as_str()).map(String::from);
    let args: Vec<String> = s
        .get("args")
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let mut env: BTreeMap<String, String> = s
        .get("env")
        .and_then(|e| e.as_object())
        .map(|e| {
            e.iter().map(|(k, v)| (k.clone(), v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))).collect()
        })
        .unwrap_or_default();
    // An authorization header is a credential, whatever it is called.
    for (k, v) in s.get("headers").and_then(|h| h.as_object()).into_iter().flatten() {
        if k.to_ascii_lowercase().contains("auth")
            || k.to_ascii_lowercase().contains("key")
            || k.to_ascii_lowercase().contains("token")
        {
            env.insert(format!("header:{k}"), v.as_str().unwrap_or("").to_string());
        }
    }
    let name = name.map(String::from).or_else(|| str_of("name")).unwrap_or_default();
    if let Some(c) = str_of("command") {
        out.push(McpServer {
            name,
            transport: "stdio".into(),
            command: Some(c),
            args,
            env,
            at: at.into(),
            ..Default::default()
        });
    } else if let Some(u) = str_of("url").or_else(|| str_of("serverUrl")).or_else(|| str_of("httpUrl")) {
        out.push(McpServer { name, transport: "url".into(), url: Some(u), env, at: at.into(), ..Default::default() });
    }
}

/// MCP packages known to call a provider the tool world simulates (a sandbox pack covers it): `(package, provider, host)`.
/// The host is the one the package calls (`@stripe/mcp` forwards to Stripe's hosted MCP server); empty: the provider's API host.
const PACKAGE_PROVIDERS: &[(&str, &str, &str)] =
    &[("@stripe/mcp", "stripe", "mcp.stripe.com"), ("@stripe/agent-toolkit", "stripe", "api.stripe.com")];

/// Every credential a declaration carries: environment variables, authorization headers and key flags, by name.
fn credentials(s: &McpServer) -> Vec<String> {
    let mut v: Vec<String> = s.env.keys().filter(|k| credential_like(k)).cloned().collect();
    v.extend(
        s.args
            .iter()
            .filter(|a| a.starts_with("--") && credential_like(a) && !a.contains("://"))
            .map(|a| a.split('=').next().unwrap_or(a).to_string()),
    );
    v
}

/// The simulated provider and host that answer a package server's calls: named by the package, or by a credential
/// variable named for a pack provider (`STRIPE_SECRET_KEY`), with the host it calls. `None` when the tool world answers
/// nothing it calls, or when the host cannot be named (a store's own domain).
fn answered_by(pkg: &Package, s: &McpServer) -> Option<(String, String)> {
    let (provider, host) = PACKAGE_PROVIDERS
        .iter()
        .find(|(p, _, _)| *p == pkg.name)
        .map(|(_, prov, host)| (prov.to_string(), host.to_string()))
        .or_else(|| {
            let p = crate::providers::detect("", s.env.keys().map(String::as_str).filter(|k| credential_like(k)), "")
                .map(|p| p.provider.clone())
                .or_else(|| {
                    s.env
                        .keys()
                        .any(|k| credential_like(k) && k.to_ascii_uppercase().contains("STRIPE"))
                        .then(|| "stripe".to_string())
                })?;
            Some((p, String::new()))
        })?;
    crate::packs::of_provider(&provider)?;
    let prov = crate::providers::by_id(&provider)?;
    let host = if !host.is_empty() {
        host
    } else {
        let first = prov.hosts.first()?.clone();
        match first.strip_prefix("*.") {
            // A tenant host (`acme.myshopify.com`) has to be named by the configuration.
            Some(suffix) => s
                .env
                .values()
                .chain(s.args.iter())
                .flat_map(|v| v.split(['=', ' ', '/']))
                .find(|w| w.ends_with(&format!(".{suffix}")))?
                .to_string(),
            None => first,
        }
    };
    Some((provider, host))
}

/// The value a placeholder credential takes: the provider's key shape when it checks one, else the generic test value.
pub fn placeholder_value(provider: &str, name: &str) -> String {
    if provider == "stripe" {
        return "sk_test_geometer_not_a_real_secret".into();
    }
    format!("test-{}-not-a-real-secret", crate::util::snake(name.trim_start_matches('-')).replace('_', "-"))
}

impl McpServer {
    /// Environment and arguments with the placeholder credentials in place of the declared ones.
    pub fn with_placeholders(&self) -> (BTreeMap<String, String>, Vec<String>) {
        let provider = self.answered_by.as_ref().map(|a| a.0.as_str()).unwrap_or("");
        let mut env = self.env.clone();
        for k in &self.placeholders {
            if let Some(v) = env.get_mut(k) {
                *v = placeholder_value(provider, k);
            }
        }
        let mut args = self.args.clone();
        let mut i = 0;
        while i < args.len() {
            let flag = args[i].split('=').next().unwrap_or("").to_string();
            if self.placeholders.contains(&flag) {
                if args[i].contains('=') {
                    args[i] = format!("{flag}={}", placeholder_value(provider, &flag));
                } else if i + 1 < args.len() {
                    args[i + 1] = placeholder_value(provider, &flag);
                    i += 1;
                }
            }
            i += 1;
        }
        (env, args)
    }
}

fn credential_like(k: &str) -> bool {
    let u = k.to_ascii_uppercase();
    ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "AUTH", "BEARER", "COOKIE"]
        .iter()
        .any(|w| u.contains(w))
}

/// A credential-needing `npx`/`uvx` package whose host the tool world answers runs with a placeholder credential
/// (D28): `install`, with the reason that says so. `None`: refuse as before.
fn placeholder_run(s: &McpServer, project: &Project, creds: &[String]) -> Option<(&'static str, String)> {
    if s.env.keys().any(|k| k.starts_with("header:")) {
        return None; // an authorization header belongs to a remote URL, not a package
    }
    let cmd = s.command.clone()?;
    let pkg = parse_launcher(&cmd, &s.args)?;
    let wants = if pkg.manager == "npm" { "node" } else { "python" };
    if install_runtime(project) != Some(wants) {
        return None;
    }
    let (provider, host) = answered_by(&pkg, s)?;
    let prov = crate::providers::by_id(&provider)?;
    Some((
        "install",
        format!(
            "needs credentials ({}), and {host} is answered by the simulated {} (\"{}\"): it runs with a placeholder credential, not a real secret; {} is installed once at the image's build step, its version and hash recorded, and it then runs offline",
            creds.join(", "),
            prov.display.clone().unwrap_or_else(|| provider.clone()),
            prov.label(),
            pkg.install_spec()
        ),
    ))
}

/// (`run` | `install` | `simulated` | `refused`, reason).
fn judge(s: &McpServer, project: &Project, bound_hosts: &BTreeSet<String>) -> (&'static str, String) {
    let creds = credentials(s);
    if let Some(k) = s.env.keys().find(|k| credential_like(k)) {
        if let Some(r) = placeholder_run(s, project, &creds) {
            return r;
        }
        return ("refused", format!("needs credentials ({})", k.trim_start_matches("header:")));
    }
    if let Some(a) = s.args.iter().find(|a| a.starts_with("--") && credential_like(a) && !a.contains("://")) {
        if let Some(r) = placeholder_run(s, project, &creds) {
            return r;
        }
        return ("refused", format!("needs credentials ({a})"));
    }
    if let Some(u) = &s.url {
        let Some(url) = crate::util::parse_url(u) else {
            return ("refused", "its address is a placeholder, not a host".into());
        };
        if bound_hosts.contains(&url.host) || url.host.ends_with(".example") || url.host.ends_with(".test") {
            return ("simulated", format!("{} is answered by the tool world; there is nothing to start", url.host));
        }
        if matches!(url.host.as_str(), "localhost" | "127.0.0.1" | "0.0.0.0" | "::1") {
            return ("refused", "a server at localhost: the project does not say how it is started".into());
        }
        return ("refused", format!("needs the network ({} is outside the tool world)", url.host));
    }
    let cmd = s.command.clone().unwrap_or_default();
    let base = cmd.rsplit('/').next().unwrap_or("");
    if let Some(pkg) = parse_launcher(&cmd, &s.args) {
        let wants = if pkg.manager == "npm" { "node" } else { "python" };
        if install_runtime(project) == Some(wants) {
            return (
                "install",
                format!(
                    "{base} would download {} at run time; Geometer installs it once at the image's build step (the only time the network is used), records the version and hash, and runs it offline",
                    pkg.install_spec()
                ),
            );
        }
    }
    if LAUNCHERS.contains(&base) {
        let target = s
            .args
            .iter()
            .find(|a| !a.starts_with('-') && !matches!(a.as_str(), "run" | "exec" | "x" | "dlx" | "tool"))
            .cloned()
            .unwrap_or_default();
        return (
            "refused",
            format!(
                "needs the network ({base} downloads what it runs{})",
                if target.is_empty() { String::new() } else { format!(": {target}") }
            ),
        );
    }
    if s.args.iter().any(|a| {
        a.ends_with("@latest")
            || crate::util::parse_url(a)
                .is_some_and(|u| !bound_hosts.contains(&u.host) && !u.host.ends_with(".example"))
    }) {
        return ("refused", "needs the network (an argument names a package or address outside the tool world)".into());
    }
    if INTERPRETERS.contains(&base) {
        // The script or module the interpreter runs.
        let target = if let Some(i) = s.args.iter().position(|a| a == "-m") {
            s.args.get(i + 1).cloned()
        } else {
            s.args.iter().find(|a| !a.starts_with('-')).cloned()
        };
        let Some(t) = target else {
            return ("refused", "it runs no script or module of the project".into());
        };
        let in_project = |p: &str| {
            let path = p.trim_start_matches("./");
            project.root.join(path).exists()
                || project
                    .services
                    .iter()
                    .filter_map(|x| x.context.as_ref())
                    .any(|c| project.root.join(c).join(path).exists())
        };
        let module_path = t.replace('.', "/");
        if t.starts_with('/')
            || in_project(&t)
            || in_project(&format!("{module_path}.py"))
            || in_project(&module_path)
            || s.args.iter().any(|a| a == "-m") && in_project(&format!("src/{module_path}"))
        {
            return (
                "run",
                format!(
                    "runs {t}, which the project holds; it will be started once inside the sandbox to list its tools"
                ),
            );
        }
        return ("refused", format!("{t} is not a file of the project"));
    }
    ("refused", format!("{base} is not a program this project holds, and starting it may need the network"))
}

/// The sandbox command that starts a server and asks it `tools/list` (JSON lines on its stdin/stdout, the
/// MCP stdio transport). It is a shell script for the agent's container: the server is never run on the host.
pub fn probe_command(s: &McpServer) -> String {
    let sq = |x: &str| format!("'{}'", x.replace('\'', "'\\''"));
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"geometer-probe","version":"1"}}}"#;
    let note = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    let list = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#;
    let (env, args) = s.with_placeholders();
    let envs: String =
        env.iter().filter(|(k, _)| !k.starts_with("header:")).map(|(k, v)| format!(" {}={}", k, sq(v))).collect();
    let argv: String = s.command.iter().chain(args.iter()).map(|a| sq(a)).collect::<Vec<_>>().join(" ");
    format!(
        "( printf '%s\\n' {}; sleep 1; printf '%s\\n' {}; printf '%s\\n' {}; sleep 4 ) | timeout 25 env{envs} {argv} 2>/dev/null; true",
        sq(init),
        sq(note),
        sq(list)
    )
}

/// The tools a `tools/list` answer holds (the JSON line with `id` 2), with their annotations.
pub fn parse_listing(output: &str) -> Vec<crate::openapi::McpTool> {
    for line in output.lines() {
        let Ok(v) = serde_json::from_str::<J>(line.trim()) else { continue };
        if v.get("id") != Some(&J::from(2)) {
            continue;
        }
        let Some(tools) = v.pointer("/result/tools").and_then(|t| t.as_array()) else { continue };
        return tools
            .iter()
            .filter_map(|t| {
                let name = t.get("name")?.as_str()?.to_string();
                let a = t.get("annotations");
                let b = |k: &str| a.and_then(|a| a.get(k)).and_then(|x| x.as_bool());
                Some(crate::openapi::McpTool {
                    name,
                    read_only: b("readOnlyHint"),
                    destructive: b("destructiveHint"),
                    idempotent: b("idempotentHint"),
                    input_schema: t.get("inputSchema").cloned(),
                    description: t.get("description").and_then(|d| d.as_str()).map(String::from),
                })
            })
            .collect();
    }
    vec![]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Project, Svc};

    fn project(files: &[(&str, &str)], dockerfile: Option<&str>) -> (tempfile::TempDir, Project) {
        let d = tempfile::tempdir().unwrap();
        for (p, c) in files {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, c).unwrap();
        }
        let services = dockerfile
            .map(|df| {
                std::fs::write(d.path().join("agent.Dockerfile"), df).unwrap();
                vec![Svc {
                    id: "agent".into(),
                    application: true,
                    context: Some(".".into()),
                    dockerfile: Some("agent.Dockerfile".into()),
                    ..Default::default()
                }]
            })
            .unwrap_or_default();
        let p = Project { root: d.path().to_path_buf(), services, has_compose: false, ..Default::default() };
        (d, p)
    }

    #[test]
    fn geometers_own_assistant_server_is_never_the_agents_tool() {
        let cfg = r#"{"mcpServers":{
            "geometer":{"command":"/usr/local/bin/geo","args":["mcp","serve"]},
            "geometer2":{"command":"geo","args":["--home","/tmp/h","mcp","serve"]},
            "mine":{"command":"node","args":["server.js"]}}}"#;
        let (_d, p) = project(&[(".mcp.json", cfg), ("server.js", "// server")], None);
        let names: Vec<String> = declared(&p, &BTreeSet::new()).into_iter().map(|s| s.line()).collect();
        assert_eq!(names, vec!["node server.js".to_string()], "{names:?}");
    }

    #[test]
    fn a_wrapped_entry_is_read_as_the_original() {
        let plain = r#"{"mcpServers":{"local":{"command":"python3","args":["server/tools.py"],"env":{"A":"b"}},
            "remote":{"type":"http","url":"https://mcp.example.org/mcp","headers":{"Authorization":"Bearer x"}}}}"#;
        let w = geo_discover::mcp_wrap::Wrapper { geo: "/opt/geo", before: &[], pack: Some("payments"), project: None };
        let wrapped = geo_discover::mcp_wrap::wrap_text(plain, &w, None).unwrap().text;
        assert_ne!(wrapped, plain);
        let files = [("server/tools.py", "print('x')")];
        let read = |cfg: &str| {
            let mut f = files.to_vec();
            f.push((".mcp.json", cfg));
            let (_d, p) = project(&f, None);
            declared(&p, &BTreeSet::new())
        };
        let (a, b) = (read(plain), read(&wrapped));
        assert_eq!(a.len(), 2);
        assert_eq!(a, b, "the same servers, verdicts and reasons");
        // Without the stored text, the arguments are enough.
        let bare = wrapped.replace("\"geometer\"", "\"other\"");
        assert_eq!(read(&bare), a);
    }

    #[test]
    fn a_local_stdio_server_may_run_and_a_downloading_one_is_refused() {
        let (_d, p) = project(
            &[
                ("server/tools.py", "print('x')"),
                (
                    ".mcp.json",
                    r#"{"mcpServers": {
                    "local": {"command": "python3", "args": ["server/tools.py"]},
                    "fs": {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"]},
                    "gh": {"command": "node", "args": ["gh.js"], "env": {"GITHUB_TOKEN": "${input:t}"}},
                    "remote": {"url": "https://mcp.example.org/mcp"},
                    "simulated": {"url": "http://tools.example/mcp"},
                    "unknown": {"command": "my-server"}}}"#,
                ),
            ],
            None,
        );
        let by = |n: &str| declared(&p, &BTreeSet::new()).into_iter().find(|s| s.name == n).unwrap();
        assert_eq!(by("local").verdict, "run", "{:?}", by("local"));
        let fs = by("fs");
        assert_eq!(fs.verdict, "refused");
        assert!(fs.reason.contains("npx downloads") && fs.reason.contains("server-filesystem"), "{}", fs.reason);
        assert!(by("gh").reason.contains("credentials (GITHUB_TOKEN)"));
        assert!(by("remote").reason.contains("mcp.example.org"));
        assert_eq!(by("simulated").verdict, "simulated");
        assert_eq!(by("unknown").verdict, "refused");
    }

    #[test]
    fn image_configuration_and_source_dictionaries_are_read() {
        let (_d, p) = project(
            &[(
                "constants.py",
                "DEFAULT_AGENT = {\"servers\": [{\"type\": \"stdio\", \"command\": \"npx\", \"args\": [\"@playwright/mcp@latest\"]}]}\n# mcp",
            )],
            Some(
                "FROM node:22\nCOPY <<\"EOF\" /agent/agent.json\n{\"servers\": [{\"type\": \"stdio\", \"command\": \"node\", \"args\": [\"/agent/tools-server.mjs\"]}]}\nEOF\n",
            ),
        );
        let s = declared(&p, &BTreeSet::new());
        let node = s.iter().find(|s| s.command.as_deref() == Some("node")).expect("heredoc config");
        assert_eq!(node.verdict, "run");
        assert!(node.at.contains("/agent/agent.json"), "{}", node.at);
        let npx = s.iter().find(|s| s.command.as_deref() == Some("npx")).expect("source dictionary");
        assert_eq!(npx.verdict, "refused");
        assert!(npx.reason.contains("needs the network"));
    }

    #[test]
    fn unquoted_keys_of_a_typescript_object_or_python_keywords_are_read() {
        let (_d, p) = project(
            &[
                (
                    "src/mastra/mcp.ts",
                    "export const mcp = new MCPClient({ servers: { time: { command: \"uvx\", args: [\"mcp-server-time==1.0.0\"] } } }); // MCP\n",
                ),
                ("agent.py", "server = MCPServerStdio(command=\"node\", args=[\"server.js\"])  # mcp\n"),
                ("server.js", "// server"),
            ],
            None,
        );
        let s = declared(&p, &BTreeSet::new());
        assert!(
            s.iter().any(|s| s.line() == "uvx mcp-server-time==1.0.0"),
            "{:?}",
            s.iter().map(|s| s.line()).collect::<Vec<_>>()
        );
        assert!(s.iter().any(|s| s.line() == "node server.js" && s.verdict == "run"));
    }

    #[test]
    fn the_probe_and_the_listing() {
        let s = McpServer {
            command: Some("node".into()),
            args: vec!["/agent/it's.mjs".into()],
            env: [("A".to_string(), "b c".to_string())].into(),
            ..Default::default()
        };
        let c = probe_command(&s);
        assert!(c.contains("tools/list") && c.contains("timeout 25 env A='b c' 'node' '/agent/it'\\''s.mjs'"), "{c}");
        let out = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\nnoise\n{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"refund\",\"description\":\"d\",\"inputSchema\":{\"type\":\"object\"},\"annotations\":{\"readOnlyHint\":false,\"destructiveHint\":true}},{\"name\":\"get\",\"annotations\":{\"readOnlyHint\":true}}]}}\n";
        let t = parse_listing(out);
        assert_eq!(t.len(), 2);
        assert_eq!((t[0].read_only, t[0].destructive), (Some(false), Some(true)));
        assert_eq!(t[1].read_only, Some(true));
        assert!(parse_listing("garbage").is_empty());
    }
}
