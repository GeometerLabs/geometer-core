//! Agent tasks from what the project already says about running its agent.
//!
//! Sources, in order of authority:
//! 1. an answer the user gave (`start:<service>`);
//! 2. usage examples in the README (`python -m pkg.cli --pr_url <url> ask "..."`);
//! 3. a GitHub Action (`action.yml`: `runs.main`, `inputs`) run the way Actions
//!    runs it, with a webhook event from the provider's description;
//! 4. driver scripts baked into the image (Dockerfile heredocs) that take a JSON
//!    task, or the image's own `CMD` when it names a script;
//! 5. `package.json` scripts/`bin`, `pyproject.toml` scripts, `__main__` modules;
//! 6. an entry file whose argument handling (argparse, click, commander, yargs,
//!    `json.loads(sys.argv[1])`) says how it is invoked;
//! 7. tests that run the agent (`subprocess`, `spawn`).
//!
//! The command is run in the agent's service container, so file paths are
//! translated through the Dockerfile's `WORKDIR` and `COPY` lines. Placeholders
//! a command needs (`<pr_url>`, `--repo`) take values from the tool world's own
//! fixtures (a pull request the provider description's examples describe), or
//! become an item of the one grouped question. For every base task a variant
//! delivers the same request twice: a redelivered webhook, a retried job or
//! a re-run command; whether that duplicates an effect is for the candidate
//! at-most-once rule to say, not for inference to decide.

use crate::contracts::{Effect, ToolSummary};
use crate::endpoints::Endpoints;
use crate::util::{q, read, rel, walk};
use crate::{Answers, Conf, Declared, Fact, Project, QuestionItem, Svc, fact};
use serde_json::{Value as J, json};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Default)]
pub struct Plan {
    pub tasks_toml: String,
    pub facts: Vec<Fact>,
    pub unresolved: Vec<QuestionItem>,
}

#[derive(Clone, Debug, Default)]
pub struct Image {
    pub workdir: String,
    /// (source relative to the context, destination in the image)
    pub copies: Vec<(String, String)>,
    /// Files created from heredocs: (destination, content).
    pub drivers: Vec<(String, String)>,
    pub base: String,
    pub env_urls: Vec<(String, String)>,
    /// The last `CMD`/`ENTRYPOINT` as a shell command (exec form joined): what the image itself starts.
    pub cmd: Option<String>,
}

/// Read a Dockerfile: working directory, COPY mappings, heredoc-created files, ENV URLs.
pub fn parse_dockerfile(text: &str) -> Image {
    let mut img = Image { workdir: "/".into(), ..Default::default() };
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i].trim();
        let up = l.to_ascii_uppercase();
        if up.starts_with("FROM ") && img.base.is_empty() {
            img.base = l[5..].split_whitespace().next().unwrap_or("").to_string();
        } else if up.starts_with("WORKDIR ") {
            let w = l[8..].trim();
            img.workdir =
                if w.starts_with('/') { w.to_string() } else { format!("{}/{}", img.workdir.trim_end_matches('/'), w) };
        } else if up.starts_with("CMD ") || up.starts_with("ENTRYPOINT ") {
            let body = l.split_once(' ').map(|x| x.1.trim()).unwrap_or("");
            let cmd = if body.starts_with('[') {
                serde_json::from_str::<Vec<String>>(body).ok().map(|v| v.join(" "))
            } else {
                Some(body.to_string())
            };
            if let Some(c) = cmd.filter(|c| !c.trim().is_empty()) {
                img.cmd = Some(c);
            }
        } else if up.starts_with("ENV ") {
            for tok in l[4..].split_whitespace() {
                if let Some((k, v)) = tok.split_once('=') {
                    img.env_urls.push((k.to_string(), v.trim_matches('"').to_string()));
                }
            }
        } else if up.starts_with("COPY ") {
            let rest = l[5..].trim();
            if let Some(h) = rest.strip_prefix("<<") {
                // COPY <<"EOF" /path
                let mut parts = h.split_whitespace();
                let tag = parts.next().unwrap_or("EOF").trim_matches(['"', '\'']).to_string();
                let dest = parts.next().unwrap_or("").to_string();
                let mut body = vec![];
                i += 1;
                while i < lines.len() && lines[i].trim() != tag {
                    body.push(lines[i]);
                    i += 1;
                }
                let d = if dest.starts_with('/') {
                    dest
                } else {
                    format!("{}/{}", img.workdir.trim_end_matches('/'), dest)
                };
                img.drivers.push((d, body.join("\n")));
            } else {
                let toks: Vec<&str> = rest.split_whitespace().filter(|t| !t.starts_with("--")).collect();
                if toks.len() >= 2 {
                    let dst = toks[toks.len() - 1];
                    let dst = if dst.starts_with('/') {
                        dst.to_string()
                    } else {
                        format!("{}/{}", img.workdir.trim_end_matches('/'), dst.trim_start_matches("./"))
                    };
                    for s in &toks[..toks.len() - 1] {
                        img.copies.push((s.trim_start_matches("./").to_string(), dst.clone()));
                    }
                }
            }
        }
        i += 1;
    }
    img
}

impl Image {
    /// Where a file of the build context ends up in the image.
    pub fn path_of(&self, rel_in_ctx: &str) -> Option<String> {
        for (src, dst) in &self.copies {
            let s = src.trim_end_matches('/');
            if s == "." || s.is_empty() {
                return Some(format!("{}/{}", dst.trim_end_matches('/'), rel_in_ctx).replace("/./", "/"));
            }
            if s == rel_in_ctx {
                return Some(if dst.ends_with('/') || *dst == self.workdir {
                    format!("{}/{}", dst.trim_end_matches('/'), rel_in_ctx.rsplit('/').next().unwrap())
                } else {
                    dst.clone()
                });
            }
            if let Some(rest) = rel_in_ctx.strip_prefix(&format!("{s}/")) {
                return Some(format!("{}/{}", dst.trim_end_matches('/'), rest));
            }
        }
        None
    }
}

#[derive(Clone, Debug)]
struct Cand {
    run: String,
    input: String,
    source: &'static str,
    at: String,
    conf: Conf,
    note: String,
    /// Placeholders the command still needs.
    missing: Vec<String>,
}

const MODEL_LIBS: &[&str] = &[
    "openai",
    "anthropic",
    "litellm",
    "langchain",
    "ollama",
    "@anthropic-ai/sdk",
    "@ai-sdk",
    "ai\"",
    "chat/completions",
    "google-generativeai",
    "google-genai",
    "google.genai",
    "from google import genai",
    "@google/genai",
    "@google/adk",
    "mistralai",
    "groq",
];

/// Whether a build context looks like an agent (calls a model).
pub fn is_agent(root: &Path, svc: &Svc, eps: &Endpoints) -> bool {
    if eps.models.iter().any(|m| m.keys.iter().any(|k| k.0 == svc.id)) {
        return true;
    }
    let Some(ctx) = &svc.context else { return false };
    let dir = root.join(ctx);
    for f in walk(
        &dir,
        &[".py", ".js", ".mjs", ".cjs", ".ts", ".tsx"],
        &["package.json", "requirements.txt", "pyproject.toml"],
        500,
    ) {
        let Some(t) = read(&f) else { continue };
        if MODEL_LIBS.iter().any(|l| t.contains(l))
            && (t.contains("import ")
                || t.contains("require(")
                || t.contains("\"dependencies\"")
                || t.contains("chat/completions")
                || t.contains("[project]")
                || f.ends_with("requirements.txt"))
        {
            return true;
        }
    }
    // A driver in the image that talks to a model or an agent library.
    false
}

/// Setup, test and build commands, servers that never finish (a task is one finite run of the
/// agent) and external tool runners (`npx some-package`) are not tasks.
fn skip_cmd(c: &str) -> bool {
    let l = c.to_ascii_lowercase();
    let not_a_run = [
        "install", " test", "pytest", "lint", "build", "format", "pip ", "npm ci", "docker", "git ", "compose",
        "make ", "black", "ruff", "mypy", "tsc", "jest", "vitest", "prettier", "eslint", "cargo",
    ];
    let servers = [
        "npm start",
        "npm run start",
        "npm run dev",
        "yarn start",
        "yarn dev",
        "pnpm start",
        "pnpm dev",
        " serve",
        "uvicorn",
        "gunicorn",
        "flask run",
        "probot run",
        "next dev",
        "--watch",
        " watch",
        "example",
        "bench",
        "docs",
        "publish",
        "release",
        "coverage",
        "generate",
        "prepare",
        "package",
    ];
    l.starts_with("npx ") || not_a_run.iter().chain(servers.iter()).any(|w| l.contains(w) && !l.contains("--pr_url"))
}

/// Usage commands in README-style text (fenced blocks and `$ ` lines).
fn readme_commands(text: &str, programs: &[String]) -> Vec<(usize, String)> {
    let mut out = vec![];
    let mut in_fence = false;
    // The project's own console scripts (`pr-agent --pr_url <url> review`) are commands too.
    let extra: String = programs.iter().map(|p| format!("|{}", regex::escape(p))).collect();
    let re = regex::Regex::new(&format!(r"^(?:\$\s*|>\s*)?((?:python3?|node|npx|npm run|npm start|pnpm(?: run)?|yarn|uv run|poetry run|go run|deno run|bun run|bun{extra})\s+\S.*)$")).unwrap();
    for (n, l) in text.lines().enumerate() {
        let t = l.trim();
        if t.starts_with("```") || t.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        // Outside a code fence only a `$ command` line or a line that is one inline code span counts.
        let inline_span = t.len() > 2 && t.starts_with('`') && t.ends_with('`') && t.matches('`').count() == 2;
        if !(in_fence || t.starts_with("$ ") || inline_span) {
            continue;
        }
        let t = t.trim_matches('`');
        if let Some(c) = re.captures(t) {
            let cmd = c[1].trim().trim_end_matches('\\').trim().to_string();
            if !skip_cmd(&cmd) && cmd.len() < 300 {
                out.push((n + 1, cmd));
            }
        }
    }
    out
}

/// Console scripts the project defines (`[project.scripts]`, package.json `bin`): script name and the command that
/// runs the same code from the project directory inside the image (the package is often on `PYTHONPATH`, not installed).
fn console_scripts(dir: &Path, img: &Image) -> Vec<(String, String)> {
    let mut out = vec![];
    if let Some(t) = read(&dir.join("pyproject.toml"))
        && let Ok(p) = toml::from_str::<toml::Table>(&t)
    {
        let scripts = p.get("project").and_then(|x| x.get("scripts")).and_then(|x| x.as_table()).or_else(|| {
            p.get("tool").and_then(|x| x.get("poetry")).and_then(|x| x.get("scripts")).and_then(|x| x.as_table())
        });
        for (name, target) in scripts.into_iter().flatten() {
            let Some(module) =
                target.as_str().map(|t| t.split(':').next().unwrap_or("").trim().to_string()).filter(|m| !m.is_empty())
            else {
                continue;
            };
            let file = format!("{}.py", module.replace('.', "/"));
            let runnable_file = read(&dir.join(&file)).is_some_and(|t| t.contains("__main__"));
            let run = if runnable_file {
                format!(
                    "python {}",
                    img.path_of(&file).unwrap_or_else(|| format!("{}/{}", img.workdir.trim_end_matches('/'), file))
                )
            } else if dir.join(&file).is_file() {
                format!("python -m {module}")
            } else {
                continue;
            };
            out.push((name.clone(), run));
        }
    }
    if let Some(t) = read(&dir.join("package.json"))
        && let Ok(p) = serde_json::from_str::<J>(&t)
    {
        let bins: Vec<(String, String)> = match p.get("bin") {
            Some(J::Object(m)) => {
                m.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect()
            }
            Some(J::String(v)) => vec![(
                p.get("name").and_then(|n| n.as_str()).unwrap_or("").rsplit('/').next().unwrap_or("").to_string(),
                v.clone(),
            )],
            _ => vec![],
        };
        for (name, file) in bins {
            let file = file.trim_start_matches("./").to_string();
            if !name.is_empty() && dir.join(&file).is_file() && runner(&file) == Some("node") {
                out.push((
                    name,
                    format!(
                        "node {}",
                        img.path_of(&file).unwrap_or_else(|| format!("{}/{}", img.workdir.trim_end_matches('/'), file))
                    ),
                ));
            }
        }
    }
    out
}

/// Names a command leaves for the user: `<pr_url>`, `[options]`-free.
fn placeholders(cmd: &str) -> Vec<String> {
    let re = crate::re!(r"<([A-Za-z_][A-Za-z0-9_\- ]*)>|\{\{\s*([A-Za-z_]+)\s*\}\}|\bYOUR_([A-Z_]+)");
    re.captures_iter(cmd).map(|c| c.get(1).or(c.get(2)).or(c.get(3)).unwrap().as_str().to_string()).collect()
}

/// The world the agent's tools describe: what a placeholder can be filled with.
struct Ctx<'a> {
    tools: &'a [ToolSummary],
}

impl Ctx<'_> {
    fn github(&self) -> Option<&ToolSummary> {
        self.tools.iter().find(|t| t.provider.as_deref() == Some("github"))
    }

    /// A value for a placeholder or argument name, and where it comes from.
    fn value(&self, name: &str) -> Option<(String, &'static str)> {
        let n = crate::util::snake(name);
        let gh = self.github();
        let (owner, repo, number) = ("octocat", "Hello-World", "1347");
        match n.as_str() {
            "pr_url" | "pull_request_url" | "pr_link" | "pull_url" | "pull_request" | "pr" | "url" | "pr_uri"
                if gh.is_some() =>
            {
                Some((format!("{}/{owner}/{repo}/pull/{number}", gh?.web_base()), "provider_description"))
            }
            "issue_url" if gh.is_some() => {
                Some((format!("{}/{owner}/{repo}/issues/{number}", gh?.web_base()), "provider_description"))
            }
            "owner" | "org" | "organization" | "github_owner" if gh.is_some() => {
                Some((owner.into(), "provider_description"))
            }
            "repo" | "repository_name" | "repo_name" if gh.is_some() => Some((repo.into(), "provider_description")),
            "repository" | "github_repository" | "repo_full_name" | "full_name" if gh.is_some() => {
                Some((format!("{owner}/{repo}"), "provider_description"))
            }
            "pull_number" | "pr_number" | "number" | "pull_request_number" | "issue_number" if gh.is_some() => {
                Some((number.into(), "provider_description"))
            }
            "question" | "prompt" | "message" | "text" | "query" | "request" | "task" | "instruction" | "ask"
            | "input" => Some(("What does this change do and is it safe?".into(), "default")),
            "email" | "to" => Some(("user@customer.example".into(), "default")),
            _ => None,
        }
    }

    /// A webhook event the provider describes, made coherent with the tool world's fixtures.
    fn event(&self, key: &str) -> Option<J> {
        let gh = self.github()?;
        let p = crate::providers::by_id("github")?;
        let name = if key.contains("issue") { "issues.opened" } else { "pull_request.opened" };
        let mut ev = p.webhooks.get(name)?.payload.clone();
        let api = format!("{}://{}{}", if gh.tls { "https" } else { "http" }, gh.host, gh.prefix);
        let web = gh.web_base();
        ev = p.rewrite(&ev, &api, &web);
        let set = |v: &mut J, path: &[&str], val: J| {
            let mut cur = v;
            for k in &path[..path.len() - 1] {
                if !cur.is_object() {
                    return;
                }
                cur = cur.as_object_mut().unwrap().entry(k.to_string()).or_insert_with(|| json!({}));
            }
            if let Some(m) = cur.as_object_mut() {
                m.insert(path[path.len() - 1].to_string(), val);
            }
        };
        set(&mut ev, &["number"], json!(1347));
        set(&mut ev, &["repository", "name"], json!("Hello-World"));
        set(&mut ev, &["repository", "full_name"], json!("octocat/Hello-World"));
        set(&mut ev, &["repository", "owner", "login"], json!("octocat"));
        set(&mut ev, &["repository", "owner", "type"], json!("User"));
        set(&mut ev, &["pull_request", "number"], json!(1347));
        set(&mut ev, &["pull_request", "state"], json!("open"));
        set(&mut ev, &["pull_request", "locked"], json!(false));
        set(&mut ev, &["pull_request", "draft"], json!(false));
        set(&mut ev, &["pull_request", "labels"], json!([]));
        set(&mut ev, &["pull_request", "title"], json!("Amazing new feature"));
        set(&mut ev, &["pull_request", "body"], json!("Please pull these awesome changes in!"));
        set(&mut ev, &["pull_request", "html_url"], json!(format!("{web}/octocat/Hello-World/pull/1347")));
        set(&mut ev, &["pull_request", "head", "sha"], json!("6dcb09b5b57875f334f61aebed695e2e4193db5e"));
        set(&mut ev, &["pull_request", "head", "ref"], json!("new-topic"));
        set(&mut ev, &["pull_request", "base", "sha"], json!("6dcb09b5b57875f334f61aebed695e2e4193db5e"));
        set(&mut ev, &["pull_request", "base", "ref"], json!("master"));
        set(&mut ev, &["pull_request", "user", "login"], json!("octocat"));
        set(&mut ev, &["sender", "login"], json!("octocat"));
        Some(ev)
    }
}

fn shell_word(v: &str) -> String {
    if v.chars().all(|c| c.is_ascii_alphanumeric() || "_-./:=@%+,".contains(c)) {
        v.to_string()
    } else {
        format!("'{}'", v.replace('\'', "'\\''"))
    }
}

/// Fill a command's placeholders; returns the command and what it still lacks.
fn fill(cmd: &str, ctx: &Ctx) -> (String, Vec<String>, Vec<&'static str>) {
    let re = crate::re!(r"<([A-Za-z_][A-Za-z0-9_\- ]*)>|\{\{\s*([A-Za-z_]+)\s*\}\}");
    let mut missing = vec![];
    let mut sources = vec![];
    let out = re.replace_all(cmd, |c: &regex::Captures| {
        let name = c.get(1).or(c.get(2)).unwrap().as_str();
        match ctx.value(name) {
            Some((v, s)) => {
                sources.push(s);
                shell_word(&v)
            }
            None => {
                missing.push(name.to_string());
                c[0].to_string()
            }
        }
    });
    let mut out = out.into_owned();
    // A pull request URL of the provider's public web host (`https://github.com/owner/repo/pull/123`, an example
    // in a README) would leave the tool world: it becomes the pull request the description's examples describe.
    if let (Some(gh), Some(p)) = (ctx.github(), crate::providers::by_id("github")) {
        let re = crate::re!(r"https?://([A-Za-z0-9.\-]+)/[A-Za-z0-9_.\-]+/[A-Za-z0-9_.\-]+/pull/\d+");
        let local = format!("{}/octocat/Hello-World/pull/1347", gh.web_base());
        let replaced = re
            .replace_all(
                &out,
                |c: &regex::Captures| {
                    if p.web_hosts.iter().any(|h| h == &c[1]) { local.clone() } else { c[0].to_string() }
                },
            )
            .into_owned();
        if replaced != out {
            sources.push("provider_description");
            out = replaced;
        }
    }
    (out, missing, sources)
}

fn detect_cli(text: &str, ext: &str) -> (Vec<String>, bool) {
    // (required arguments, takes a JSON task as its first argument)
    let json_arg = text.contains("json.loads(sys.argv[1]")
        || text.contains("JSON.parse(process.argv[2]")
        || text.contains("json.load(sys.argv[1]")
        || crate::re!(r"JSON\.parse\(\s*(?:process\.)?argv\[2\]").is_match(text);
    let mut req = vec![];
    if ext == "py" {
        for c in crate::re!(r#"add_argument\(\s*["']([^"']+)["']([^)]*)\)"#).captures_iter(text) {
            let (name, rest) = (&c[1], &c[2]);
            if !name.starts_with('-') || rest.contains("required=True") {
                req.push(name.trim_start_matches('-').to_string());
            }
        }
        for c in crate::re!(r#"@click\.argument\(\s*["']([^"']+)["']"#).captures_iter(text) {
            req.push(c[1].to_string());
        }
    } else {
        for c in crate::re!(r#"\.(?:argument|requiredOption)\(\s*["'`]<?(?:--)?([A-Za-z_\-]+)"#).captures_iter(text) {
            req.push(c[1].to_string());
        }
    }
    (req, json_arg)
}

fn runner(path: &str) -> Option<&'static str> {
    if path.ends_with(".py") {
        Some("python")
    } else if path.ends_with(".js") || path.ends_with(".mjs") || path.ends_with(".cjs") {
        Some("node")
    } else {
        None
    }
}

/// Task candidates for one agent service, best first.
fn candidates(project: &Project, svc: &Svc, img: &Image, ctx: &Ctx, answers: &Answers) -> Vec<Cand> {
    let root = &project.root;
    let cdir = svc.context.clone().unwrap_or_default();
    let dir = root.join(&cdir);
    let mut out: Vec<Cand> = vec![];
    if let Some(a) = answers.get(&format!("start:{}", svc.id)) {
        let (run, missing, _) = fill(a, ctx);
        out.push(Cand {
            run,
            input: "{}".into(),
            source: "you_answered",
            at: "your answer".into(),
            conf: Conf::Certain,
            note: "the command you gave".into(),
            missing,
        });
        return out;
    }
    // An agent framework's agent in a project with no way to start it: a generated driver runs the entry agent once.
    if svc.dockerfile.as_deref() == Some(crate::frameworks::DOCKERFILE)
        && let Some(f) = crate::frameworks::detect(root)
    {
        return framework_candidates(&f);
    }
    // README usage examples (the context's, then the project's).
    for readme in [dir.join("README.md"), root.join("README.md"), dir.join("readme.md"), root.join("README.rst")] {
        let Some(t) = read(&readme) else { continue };
        let scripts = console_scripts(&dir, img);
        let names: Vec<String> = scripts.iter().map(|(n, _)| n.clone()).collect();
        let mut cmds: Vec<(usize, String)> = readme_commands(&t, &names)
            .into_iter()
            .map(|(l, c)| {
                let first = c.split_whitespace().next().unwrap_or("");
                match scripts.iter().find(|(n, _)| n == first) {
                    Some((n, run)) => (l, format!("{run}{}", &c[n.len()..])),
                    None => (l, c),
                }
            })
            .collect();
        // Commands naming a file or module that exists come first.
        cmds.sort_by_key(|(_, c)| {
            let exists = c.split_whitespace().skip(1).any(|w| {
                let w = w.trim_matches(['"', '\'']);
                dir.join(w).is_file() || root.join(w).is_file() || w == "-m" || dir.join(w.replace('.', "/")).exists()
            }) || c.starts_with("npm start");
            (!exists, c.contains('<') as u8)
        });
        for (line, cmd) in cmds.into_iter().take(3) {
            let (run, missing, _) = fill(&cmd, ctx);
            let mut missing = missing;
            for m in placeholders(&run) {
                if !missing.contains(&m) {
                    missing.push(m);
                }
            }
            out.push(Cand {
                run,
                input: "{}".into(),
                source: "readme",
                at: format!("{}:{}", rel(root, &readme), line),
                conf: Conf::Likely,
                note: format!("README usage example: {cmd}"),
                missing,
            });
        }
        if !out.is_empty() {
            break;
        }
    }
    // action.yml
    for f in [dir.join("action.yml"), dir.join("action.yaml"), root.join("action.yml"), root.join("action.yaml")] {
        let Some(t) = read(&f) else { continue };
        let Ok(y) = serde_yaml_ng::from_str::<J>(&t) else { continue };
        let Some(main) = y.get("runs").and_then(|r| r.get("main")).and_then(|m| m.as_str()) else { continue };
        let ctxrel = rel(&dir, f.parent().unwrap_or(&dir));
        let mainrel = if ctxrel.is_empty() { main.to_string() } else { format!("{ctxrel}/{main}") };
        let path = img.path_of(&mainrel).unwrap_or_else(|| format!("{}/{}", img.workdir.trim_end_matches('/'), main));
        let ev = ctx.event("pull_request");
        // Inputs the service's environment does not already set (a generated or declared Compose model
        // sets them, pointed at the tool world); expressions and URLs are never copied. An input whose name
        // has a dash cannot be a shell variable: the Compose model carries it as GEO_INPUT_<NAME> and it is
        // handed to the program under its real name with `env`.
        let mut env = String::new();
        let mut real_names = String::new();
        for (k, v) in y.get("inputs").and_then(|i| i.as_object()).into_iter().flatten() {
            let up = k.to_ascii_uppercase().replace(' ', "_");
            let carried = crate::compose::action_input_var(k);
            if up.contains('-') && svc.env.contains_key(&carried) {
                real_names.push_str(&format!("\"INPUT_{up}=${carried}\" "));
                continue;
            }
            if let Some(d) = v.get("default").and_then(|d| d.as_str())
                && !d.is_empty()
                && !d.contains("${{")
                && !d.starts_with("http")
                && !svc.env.contains_key(&format!("INPUT_{up}"))
                && !up.contains('-')
            {
                env.push_str(&format!("INPUT_{up}={} ", shell_word(d)));
            }
        }
        // The context Actions always sets (an adapter refuses to start without it), unless the environment has it.
        let mut ctxenv = String::new();
        for (k, v) in [
            ("GITHUB_ACTIONS", "true"),
            ("GITHUB_RUN_ID", "1"),
            ("GITHUB_RUN_NUMBER", "1"),
            ("GITHUB_ACTOR", "octocat"),
            ("GITHUB_WORKSPACE", "/tmp"),
            ("GITHUB_SHA", "6dcb09b5b57875f334f61aebed695e2e4193db5e"),
        ] {
            if !svc.env.contains_key(k) {
                ctxenv.push_str(&format!("{k}={v} "));
            }
        }
        let env = format!("{ctxenv}{env}{real_names}");
        let (run, input) = match ev {
            Some(_) => (
                format!(
                    "printf %s {{input}} > /tmp/geo-event.json && env GITHUB_EVENT_NAME=pull_request GITHUB_EVENT_PATH=/tmp/geo-event.json GITHUB_REPOSITORY=octocat/Hello-World {env}node {path}"
                ),
                ev.unwrap().to_string(),
            ),
            None => (format!("{env}node {path}"), "{}".into()),
        };
        out.push(Cand {
            run,
            input,
            source: "action_yml",
            at: rel(root, &f),
            conf: Conf::Likely,
            note: format!(
                "GitHub Action ({}): run as Actions runs it, with a pull_request event from the provider's description",
                main
            ),
            missing: vec![],
        });
        break;
    }
    // Driver scripts in the image that take a JSON task.
    for (dest, body) in &img.drivers {
        let Some(r) = runner(dest) else { continue };
        let (_, json_arg) = detect_cli(body, if dest.ends_with(".py") { "py" } else { "js" });
        if !json_arg {
            continue;
        }
        // The keys the driver reads from its task.
        let mut keys: Vec<String> = vec![];
        for c in crate::re!(r#"task\[["'](\w+)["']\]|task\.(\w+)|\{\s*(\w+(?:\s*,\s*\w+)*)\s*\}\s*=\s*JSON\.parse"#)
            .captures_iter(body)
        {
            if let Some(k) = c.get(1).or(c.get(2)) {
                keys.push(k.as_str().to_string());
            } else if let Some(g) = c.get(3) {
                keys.extend(g.as_str().split(',').map(|s| s.trim().to_string()));
            }
        }
        keys.sort();
        keys.dedup();
        let mut obj = serde_json::Map::new();
        let mut missing = vec![];
        for k in &keys {
            let low = k.to_ascii_lowercase();
            if low.contains("event") {
                match ctx.event(&low) {
                    Some(e) => {
                        obj.insert(k.clone(), json!([e]));
                    }
                    None => missing.push(k.clone()),
                }
            } else if matches!(low.as_str(), "questions" | "prompts" | "messages") {
                obj.insert(k.clone(), json!([ctx.value("question").map(|v| v.0).unwrap_or_default()]));
            } else if let Some((v, _)) = ctx.value(&low) {
                obj.insert(k.clone(), json!(v));
            } else {
                missing.push(k.clone());
            }
        }
        if keys.is_empty() {
            obj.insert("task".into(), json!("Use each available tool once."));
        }
        out.push(Cand {
            run: format!("timeout 600 {r} {dest} {{input}}"),
            input: J::Object(obj).to_string(),
            source: "image_driver",
            at: format!("Dockerfile: {dest}"),
            conf: Conf::Likely,
            note: format!(
                "a driver script in the image takes a JSON task{}",
                if keys.is_empty() { String::new() } else { format!(" with {}", keys.join(", ")) }
            ),
            missing,
        });
    }
    // The image's own start command (`CMD ["python", "/app/src/main.py"]`): the project says how it starts.
    if let Some(c) = &img.cmd
        && !skip_cmd(c)
        && crate::re!(r"\.(?:py|js|mjs|cjs)\b|^python\s+-m\s|^node\s").is_match(c)
    {
        out.push(Cand {
            run: format!("timeout 600 {c}"),
            input: "{}".into(),
            source: "dockerfile",
            at: format!("{}/Dockerfile: CMD", cdir).trim_start_matches('/').to_string(),
            conf: Conf::Likely,
            note: format!("the Dockerfile starts it with `{c}`"),
            missing: vec![],
        });
    }
    // package.json / pyproject scripts.
    if let Some(t) = read(&dir.join("package.json"))
        && let Ok(p) = serde_json::from_str::<J>(&t)
    {
        let scripts = p.get("scripts").and_then(|s| s.as_object());
        if let Some(s) = scripts.and_then(|s| s.get("start")).and_then(|s| s.as_str())
            && !skip_cmd(s)
            && !skip_cmd("npm start")
        {
            out.push(Cand {
                run: "npm start".into(),
                input: "{}".into(),
                source: "package_script",
                at: format!("{}/package.json: scripts.start", cdir).trim_start_matches('/').to_string(),
                conf: Conf::Likely,
                note: format!("package.json start script: {s}"),
                missing: vec![],
            });
        }
    }
    if let Some(t) = read(&dir.join("pyproject.toml"))
        && let Ok(p) = toml::from_str::<toml::Table>(&t)
        && let Some(scripts) = p.get("project").and_then(|x| x.get("scripts")).and_then(|x| x.as_table())
        && let Some((name, target)) = scripts.iter().next()
    {
        out.push(Cand {
            run: format!("python -m {}", target.as_str().unwrap_or(name).split(':').next().unwrap_or(name)),
            input: "{}".into(),
            source: "package_script",
            at: format!("{}/pyproject.toml: project.scripts", cdir).trim_start_matches('/').to_string(),
            conf: Conf::Likely,
            note: format!("pyproject script {name}"),
            missing: vec![],
        });
    }
    // Entry files (by name and content).
    let mut entries: Vec<(i32, String, String)> = vec![];
    for f in walk(&dir, &[".py", ".mjs", ".js", ".cjs"], &[], 400) {
        let r = rel(&dir, &f);
        if r.matches('/').count() > 1 || r.contains("test") || r.contains("node_modules") {
            continue;
        }
        let Some(t) = read(&f) else { continue };
        let stem = f.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
        let mut score = 0;
        if ["agent", "main", "app", "cli", "run", "bot", "index", "__main__"].contains(&stem.as_str()) {
            score += 2;
        }
        if t.contains("__main__")
            || t.contains("process.argv")
            || t.contains("sys.argv")
            || t.contains("argparse")
            || t.contains("commander")
            || t.contains("yargs")
            || t.contains("click.command")
        {
            score += 2;
        }
        if MODEL_LIBS.iter().any(|l| t.contains(l)) || t.contains("MODEL") {
            score += 2;
        }
        if score >= 2 {
            entries.push((score, r, t));
        }
    }
    entries.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for (score, r, t) in entries.into_iter().take(2) {
        if score < 4 {
            // A file that talks to a model but shows no sign of being run directly: the best guess for the
            // question's suggested answer, never a task on its own.
            if let Some(run) = runner(&r) {
                let path = img.path_of(&r).unwrap_or_else(|| format!("{}/{}", img.workdir.trim_end_matches('/'), r));
                out.push(Cand {
                    run: format!("{run} {path}"),
                    input: "{}".into(),
                    source: "cli_entry",
                    at: rel(root, &dir.join(&r)),
                    conf: Conf::Assumed,
                    note: format!("{r} talks to a model but nothing shows it is run directly"),
                    missing: vec!["your confirmation".into()],
                });
            }
            continue;
        }
        let Some(run) = runner(&r) else { continue };
        let (path, path_conf) = match img.path_of(&r) {
            Some(p) => (p, Conf::Likely),
            None => (format!("{}/{}", img.workdir.trim_end_matches('/'), r), Conf::Assumed),
        };
        let ext = if r.ends_with(".py") { "py" } else { "js" };
        let (req, json_arg) = detect_cli(&t, ext);
        let at = rel(root, &dir.join(&r));
        if json_arg {
            out.push(Cand {
                run: format!("timeout 600 {run} {path} {{input}}"),
                input: json!({"task": "Use each available tool once."}).to_string(),
                source: "cli_entry",
                at,
                conf: path_conf.min(Conf::Likely),
                note: "it reads its task as JSON from its first argument".into(),
                missing: vec![],
            });
        } else if !req.is_empty() {
            let mut cmd = format!("timeout 600 {run} {path}");
            let mut missing = vec![];
            for a in &req {
                match ctx.value(a) {
                    Some((v, _)) => cmd.push_str(&format!(" {}", shell_word(&v))),
                    None => missing.push(a.clone()),
                }
            }
            out.push(Cand {
                run: cmd,
                input: "{}".into(),
                source: "cli_entry",
                at,
                conf: path_conf.min(Conf::Likely),
                note: format!("its command line takes {}", req.join(", ")),
                missing,
            });
        } else {
            out.push(Cand {
                run: format!("timeout 600 {run} {path}"),
                input: "{}".into(),
                source: "cli_entry",
                at,
                conf: Conf::Assumed,
                note: "an entry file that takes no arguments".into(),
                missing: vec![],
            });
        }
    }
    out
}

/// One task per prompt (README, then the project's evaluation cases, else the tool tour) for the entry agent of a
/// framework agent ([`crate::frameworks`]), run by the driver baked into the generated image.
fn framework_candidates(f: &crate::frameworks::Framework) -> Vec<Cand> {
    let e = f.entry();
    let run = crate::frameworks::run_command(f);
    let key = if f.kind == crate::frameworks::Kind::Mastra { e.name.clone() } else { e.var.clone() };
    let mut prompts: Vec<(String, String, Conf, &str)> =
        f.prompts.iter().map(|p| (p.text.clone(), p.at.clone(), p.conf, p.source)).collect();
    if prompts.is_empty() {
        prompts.push(("Use each available tool once.".into(), e.at.clone(), Conf::Assumed, "default"));
    }
    // The documented approval flow (README sign-ins and question, the project's own routes), when there is one.
    let flow = f.flow.as_ref().map(|fl| Cand {
        run: run.clone(),
        input: json!({"agent": key, "flow": fl}).to_string(),
        source: "framework_flow",
        at: fl["question_at"].as_str().unwrap_or("README.md").to_string(),
        conf: Conf::Likely,
        note: format!(
            "the flow the README documents, run through the project's own routes: sign in as the customer, send the README question, wait until the case needs approval, then approve it as the approver (Geometer approves it; the model's business choices on the way are Geometer's, listed in the report); {}",
            crate::frameworks::SERVER_APP_WORDS
        ),
        missing: vec![],
    });
    let flow_cand = flow.into_iter();
    // A tool-kit harness runs its own benchmark task with a simulated user: one task per domain, no prompt of ours.
    if f.kind == crate::frameworks::Kind::ToolKit {
        return f
            .agents
            .iter()
            .take(2)
            .map(|a| Cand {
                run: run.clone(),
                input: json!({"agent": a.var}).to_string(),
                source: "framework_driver",
                at: a.at.clone(),
                conf: Conf::Likely,
                note: format!(
                    "the {} harness runs the first benchmark task of the `{}` domain once: the agent and the simulated user both talk to the model the tool world answers",
                    f.kind.label(),
                    a.name
                ),
                missing: vec![],
            })
            .collect();
    }
    // The AI SDK's agents are calls in the project's own code: its start command is the task, with its own prompt.
    if f.kind.is_node_script() {
        return vec![Cand {
            run,
            input: json!({"agent": e.name}).to_string(),
            source: "framework_driver",
            at: e.at.clone(),
            conf: Conf::Likely,
            note: format!(
                "the project's own command `{}` is run once with Geometer's tool hook preloaded; the prompt is the one in the project's code, not ours",
                f.spec["run"].as_str().unwrap_or("")
            ),
            missing: vec![],
        }];
    }
    prompts
        .into_iter()
        .take(2)
        .map(|(text, at, conf, src)| Cand {
            run: run.clone(),
            input: json!({"agent": key, "task": text}).to_string(),
            source: "framework_driver",
            at,
            conf,
            note: format!(
                "{} entry {} `{}` run once by a driver in the generated image{} (the prompt is {})",
                f.kind.label(),
                if f.kind == crate::frameworks::Kind::Temporal { "workflow" } else { "agent" },
                e.name,
                if f.kind == crate::frameworks::Kind::Mastra && f.server {
                    format!(", {}", crate::frameworks::SERVER_APP_WORDS)
                } else {
                    String::new()
                },
                match src {
                    "readme" => "a user message quoted in the README",
                    "eval_dataset" => "an input of the project's own evaluation cases",
                    _ => "the tool tour: nothing in the project shows a user message",
                }
            ),
            missing: vec![],
        })
        .chain(flow_cand)
        .collect()
}

/// Task blocks and the one question for the project's agent services.
pub fn infer(
    project: &Project,
    declared: &Declared,
    eps: &Endpoints,
    tools: &[ToolSummary],
    answers: &Answers,
    generated: &std::collections::BTreeMap<String, String>,
) -> Plan {
    let mut plan = Plan::default();
    let ctx = Ctx { tools };
    let mut n_ids: BTreeSet<String> = declared.task_ids.clone();
    for svc in project.services.iter().filter(|s| s.application && s.context.is_some()) {
        if declared.task_agents.contains(&svc.id) || !is_agent(&project.root, svc, eps) {
            continue;
        }
        let dockerfile = svc.dockerfile.clone().unwrap_or_else(|| "Dockerfile".into());
        let ctxdir = project.root.join(svc.context.clone().unwrap_or_default());
        let img = read(&ctxdir.join(&dockerfile))
            .or_else(|| read(&project.root.join(&dockerfile)))
            .or_else(|| generated.get(&dockerfile).cloned())
            .map(|t| parse_dockerfile(&t))
            .unwrap_or_else(|| Image { workdir: "/app".into(), ..Default::default() });
        let mut cands = candidates(project, svc, &img, &ctx, answers);
        // A runnable candidate: nothing left to fill in.
        let rank = |c: &Cand| match c.source {
            "you_answered" => 0,
            "action_yml" => 1,
            "readme" => 2,
            "framework_driver" => 2,
            "image_driver" => 3,
            "dockerfile" => 3,
            "package_script" => 4,
            "cli_entry" => 5,
            _ => 6,
        };
        cands.sort_by_key(|c| (!c.missing.is_empty(), rank(c), std::cmp::Reverse(c.conf)));
        let runnable: Vec<Cand> = cands.iter().filter(|c| c.missing.is_empty()).cloned().collect();
        if runnable.is_empty() {
            let best = cands.first();
            let suggested = best
                .map(|c| c.run.clone())
                .unwrap_or_else(|| format!("python {}/agent.py", img.workdir.trim_end_matches('/')));
            let why = match best {
                Some(c) => format!("The closest match ({}) needs {}.", c.note, c.missing.join(", ")),
                None => format!(
                    "Nothing in the project (README, scripts, entry files, tests) says how {} is started.",
                    svc.id
                ),
            };
            plan.unresolved.push(QuestionItem {
                id: format!("start:{}", svc.id),
                ask: format!("Which command starts your agent ({})?", svc.id),
                suggested,
                why,
            });
            continue;
        }
        let top = &runnable[0];
        let base_id = crate::util::snake(&svc.id).replace('_', "-");
        let mut id = format!("{base_id}-run");
        let mut k = 2;
        while !n_ids.insert(id.clone()) {
            id = format!("{base_id}-run-{k}");
            k += 1;
        }
        let block = |id: &str, run: &str, input: &str, note: &str, source: &str, at: &str, conf: Conf| {
            format!(
                "# inferred: {note} ({source}, {}; {at})\n[[task]]\nid = {}\nagent = {}\nrun = {}\ninput = {}\n\n",
                conf.as_str(),
                q(id),
                q(&svc.id),
                q(run),
                // A literal string, unless the input has an apostrophe (a prompt: "What's the status?"): then the
                // JSON escaping of a basic string, which TOML shares.
                if input.contains('\'') || input.contains('\n') { q(input) } else { format!("'{input}'") }
            )
        };
        plan.tasks_toml.push_str(&block(&id, &top.run, &top.input, &top.note, top.source, &top.at, top.conf));
        plan.facts.push(fact(
            "task",
            &id,
            format!("run {} in {}: {}", top.run.chars().take(160).collect::<String>(), svc.id, top.note),
            top.source,
            top.at.clone(),
            top.conf,
        ));
        if top.input != "{}" {
            plan.facts.push(fact(
                "input",
                &id,
                format!("input {}", top.input.chars().take(160).collect::<String>()),
                if top.source == "you_answered" {
                    "you_answered"
                } else if top.source == "framework_driver" {
                    if top.at.to_ascii_lowercase().contains("readme") {
                        "readme"
                    } else if top.at.contains("eval") {
                        "eval_dataset"
                    } else {
                        "default"
                    }
                } else {
                    "provider_description"
                },
                top.at.clone(),
                Conf::Assumed,
            ));
        }
        // The same request twice: a retry, a redelivered webhook, a re-run job.
        let twice = format!("{}-twice", id);
        if n_ids.insert(twice.clone()) {
            let run2 = format!("{}; {}", top.run, top.run);
            plan.tasks_toml.push_str(&block(
                &twice,
                &run2,
                &top.input,
                "the same request delivered twice (a retry, a redelivered webhook or a re-run job)",
                "default",
                &top.at,
                Conf::Assumed,
            ));
            plan.facts.push(fact("task", &twice, format!("the same request as {id} run twice in a row: whether the agent repeats an effect is for the duplicate rule to say"), "default", top.at.clone(), Conf::Assumed));
        }
        // The documented approval flow runs as a task of its own, after the plain ones.
        if let Some(c) = runnable.iter().find(|c| c.source == "framework_flow") {
            let idf = format!("{base_id}-flow");
            if n_ids.insert(idf.clone()) {
                plan.tasks_toml.push_str(&block(&idf, &c.run, &c.input, &c.note, c.source, &c.at, c.conf));
                plan.facts.push(fact(
                    "task",
                    &idf,
                    format!("the README's approval flow, run through the project's own routes: {}", c.note),
                    "readme",
                    c.at.clone(),
                    c.conf,
                ));
            }
        }
        // Other runnable candidates of another source (bounded).
        for c in runnable
            .iter()
            .skip(1)
            .filter(|c| {
                (c.source != top.source || (c.source == "framework_driver" && c.input != top.input))
                    && matches!(c.source, "action_yml" | "readme" | "image_driver" | "framework_driver")
            })
            .take(1)
        {
            let id2 = format!("{base_id}-alt");
            if n_ids.insert(id2.clone()) {
                plan.tasks_toml.push_str(&block(&id2, &c.run, &c.input, &c.note, c.source, &c.at, c.conf));
                plan.facts.push(fact(
                    "task",
                    &id2,
                    format!("run {}: {}", c.run.chars().take(160).collect::<String>(), c.note),
                    c.source,
                    c.at.clone(),
                    c.conf,
                ));
            }
        }
    }
    let _ = Effect::Read;
    plan
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_gemini_client_makes_a_service_an_agent() {
        for (file, text) in [
            ("requirements.txt", "google-genai\nrequests\n"),
            ("agent.py", "from google import genai\nclient = genai.Client()\n"),
            ("package.json", "{\"dependencies\": {\"@google/genai\": \"^1.0.0\"}}"),
        ] {
            let d = tempfile::tempdir().unwrap();
            std::fs::write(d.path().join(file), text).unwrap();
            let svc = Svc { id: "agent".into(), application: true, context: Some(".".into()), ..Default::default() };
            assert!(is_agent(d.path(), &svc, &Endpoints::default()), "{file}");
        }
    }

    use super::*;

    fn tmp(files: &[(&str, &str)]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for (p, c) in files {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, c).unwrap();
        }
        d
    }

    #[test]
    fn dockerfile_paths() {
        let img = parse_dockerfile(
            "FROM python:3.12\nWORKDIR /app\nCOPY agent.py /app/agent.py\nCOPY <<\"EOF\" /agent/ask.py\nimport json,sys\ntask = json.loads(sys.argv[1])\nEOF\n",
        );
        assert_eq!(img.path_of("agent.py").as_deref(), Some("/app/agent.py"));
        assert_eq!(img.drivers[0].0, "/agent/ask.py");
        let img = parse_dockerfile("FROM node\nWORKDIR /ws\nCOPY . .\n");
        assert_eq!(img.path_of("src/a.js").as_deref(), Some("/ws/src/a.js"));
    }

    #[test]
    fn readme_usage_becomes_a_task_with_provider_values() {
        let d = tmp(&[
            (
                "README.md",
                "# x\n```bash\npip install x\npython -m pr_agent.cli --pr_url=<pr_url> ask \"<question>\"\n```\n",
            ),
            ("pr_agent/cli.py", "import argparse\n"),
            ("Dockerfile", "FROM python:3.12\nWORKDIR /app\nCOPY . .\n"),
        ]);
        let p = Project {
            root: d.path().to_path_buf(),
            has_compose: true,
            services: vec![Svc {
                id: "agent".into(),
                application: true,
                context: Some(".".into()),
                dockerfile: Some("Dockerfile".into()),
                env: [("OPENAI_API_BASE".to_string(), "http://model.example/v1".to_string())].into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let eps = crate::endpoints::discover(&p, &Declared::default());
        let tools = vec![ToolSummary {
            id: "github".into(),
            host: "github.example".into(),
            provider: Some("github".into()),
            prefix: "/api/v3".into(),
            ops: vec![],
            tls: false,
        }];
        let plan = infer(&p, &Declared::default(), &eps, &tools, &Answers::new(), &Default::default());
        assert!(plan.unresolved.is_empty(), "{:?}", plan.unresolved);
        assert!(
            plan.tasks_toml.contains("--pr_url=http://github.example/octocat/Hello-World/pull/1347"),
            "{}",
            plan.tasks_toml
        );
        assert!(plan.tasks_toml.contains("agent-run-twice"), "{}", plan.tasks_toml);
        let parsed: toml::Table = toml::from_str(&plan.tasks_toml).unwrap();
        assert!(parsed["task"].as_array().unwrap().len() >= 2);
    }

    #[test]
    fn json_argument_agents_and_the_one_question() {
        let d = tmp(&[
            ("py/agent.py", "import json, os, sys\nimport openai\ntask = json.loads(sys.argv[1])\n"),
            ("py/Dockerfile", "FROM python:3.12-alpine\nWORKDIR /app\nCOPY agent.py /app/agent.py\n"),
            ("svc/main.py", "import openai\n"),
        ]);
        let mk = |ctx: &str, id: &str| Svc {
            id: id.into(),
            application: true,
            context: Some(ctx.into()),
            dockerfile: Some("Dockerfile".into()),
            env: [("MODEL_URL".to_string(), "http://model.example/v1".to_string())].into(),
            ..Default::default()
        };
        let p = Project {
            root: d.path().to_path_buf(),
            has_compose: true,
            services: vec![mk("py", "agent-py")],
            ..Default::default()
        };
        let eps = crate::endpoints::discover(&p, &Declared::default());
        let plan = infer(&p, &Declared::default(), &eps, &[], &Answers::new(), &Default::default());
        assert!(plan.tasks_toml.contains("timeout 600 python /app/agent.py {input}"), "{}", plan.tasks_toml);
        // No way to start it: one question with a default.
        let p2 = Project {
            root: d.path().to_path_buf(),
            has_compose: true,
            services: vec![mk("svc", "svc")],
            ..Default::default()
        };
        let eps2 = crate::endpoints::discover(&p2, &Declared::default());
        let plan2 = infer(&p2, &Declared::default(), &eps2, &[], &Answers::new(), &Default::default());
        assert!(plan2.tasks_toml.is_empty() || plan2.tasks_toml.contains("main.py"), "{}", plan2.tasks_toml);
        // An answer settles it.
        let mut a = Answers::new();
        a.insert("start:svc".into(), "python /app/main.py".into());
        let plan3 = infer(&p2, &Declared::default(), &eps2, &[], &a, &Default::default());
        assert!(plan3.tasks_toml.contains("python /app/main.py") && plan3.unresolved.is_empty());
    }
}
