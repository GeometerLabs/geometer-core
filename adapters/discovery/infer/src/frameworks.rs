//! Agents written with an agent framework and no way to start them: no Dockerfile, no Compose file,
//! no GitHub Action. Their manifest names the framework (`openai-agents` in `requirements.txt`,
//! `@mastra/core` in `package.json`), their source defines the agents, tools and handoffs the
//! framework's way, and the project is started as a server (`uvicorn`, `mastra dev`), which is not a
//! finite task. This module reads that definition (files only, nothing executed) and gives Geometer
//! what a person would have written for it:
//!
//! - an environment: a generated Dockerfile (a Python or Node image, the manifest's own install
//!   command) and the settings that point the framework's model client at the model the tool world
//!   answers (`OPENAI_BASE_URL`, which the OpenAI client, the AI SDK and Mastra's model router read);
//! - a driver baked into that image, which imports the project's own agent definition and runs the
//!   entry agent once on a prompt (`Runner.run`, `mastra.getAgent(..).generate`), the way the
//!   framework documents running an agent without its server;
//! - the prompts: quoted user messages from the README, else the project's own evaluation cases, else
//!   the tool tour.
//!
//! Tools of these frameworks are functions inside the agent's process, so nothing outside the agent
//! is reached by them. The generated image also carries Geometer's in-process hook ([`crate::inprocess`],
//! ADR-0042), which the driver installs before the project's agent is loaded: every tool call is offered
//! to the tool world before it runs, so it is observed and controlled like any other tool call.

use crate::util::{read, rel, walk};
use crate::{Conf, Fact, fact};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

mod pyfw;

pub const DOCKERFILE: &str = "framework.Dockerfile";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// OpenAI Agents SDK for Python (`from agents import Agent, Runner`, `@function_tool`, handoffs).
    OpenAiAgents,
    /// Mastra (`new Mastra({ agents })`, `new Agent({ tools })`, `createTool`).
    Mastra,
    /// Temporal for Python (`@workflow.defn` classes whose `@activity.defn` functions are the tools), with a model client.
    Temporal,
    /// Tool kits in the tau-bench style (`class X(ToolKitBase)` with `@is_tool` methods) and the harness that runs
    /// an agent and a simulated user against them (`<script> run --domain ... --agent-llm ...`).
    ToolKit,
    /// The Vercel AI SDK (`ai`): tools handed to `generateText`, `streamText` or an agent class. A project's own script is run.
    VercelAi,
    /// The OpenAI Agents SDK for JS/TS (`@openai/agents`, `tool({ execute })`).
    OpenAiAgentsJs,
    /// LangChain.js and LangGraph.js (`tool(fn, { name })`, `DynamicStructuredTool`).
    LangChainJs,
    /// The Claude Agent SDK for TypeScript (`tool(name, description, schema, handler)` in an in-process MCP server).
    ClaudeAgentSdk,
    /// Google's Agent Development Kit for TypeScript (`@google/adk`, `new FunctionTool({ execute })`).
    GoogleAdk,
    /// A Python agent framework with a row in [`pyfw`] (LangGraph, Pydantic AI, CrewAI, Strands, ...).
    Py(pyfw::Py),
}

impl Kind {
    /// Node frameworks whose agent is a script run with Geometer's tool hook preloaded (no driver imports an instance).
    pub fn is_node_script(self) -> bool {
        matches!(
            self,
            Kind::VercelAi | Kind::OpenAiAgentsJs | Kind::LangChainJs | Kind::ClaudeAgentSdk | Kind::GoogleAdk
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::OpenAiAgents => "OpenAI Agents SDK",
            Kind::Mastra => "Mastra",
            Kind::Temporal => "Temporal",
            Kind::ToolKit => "tool-kit harness",
            Kind::VercelAi => "Vercel AI SDK",
            Kind::OpenAiAgentsJs => "OpenAI Agents SDK (TypeScript)",
            Kind::LangChainJs => "LangChain.js / LangGraph.js",
            Kind::ClaudeAgentSdk => "Claude Agent SDK (TypeScript)",
            Kind::GoogleAdk => "Google ADK (TypeScript)",
            Kind::Py(p) => p.label(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct AgentDef {
    /// The variable the agent is bound to.
    pub var: String,
    /// The name the framework knows it by (`name=` of the SDK; the key under `new Mastra({ agents })`).
    pub name: String,
    pub model: Option<String>,
    /// Tools as the model is offered them.
    pub tools: Vec<String>,
    /// Other agents it hands off or delegates to.
    pub delegates: Vec<String>,
    pub at: String,
    /// Mastra: the agent's own `id:` (the `<id>` of `/api/agents/<id>/generate`; not the registry key `name`).
    pub id: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub at: String,
    /// The names of the arguments the tool's input schema declares (Mastra: its zod `inputSchema`), when readable.
    pub input_keys: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Prompt {
    pub text: String,
    pub source: &'static str,
    pub at: String,
    pub conf: Conf,
}

#[derive(Clone, Debug)]
pub struct Framework {
    pub kind: Kind,
    /// Directory (relative to the project root; empty for the root) whose manifest names the framework.
    pub dir: String,
    pub manifest: String,
    pub agents: Vec<AgentDef>,
    pub entry: usize,
    pub tools: Vec<ToolDef>,
    pub workflows: Vec<String>,
    /// Python: the dotted module defining the entry agent. Mastra: the file (relative to `dir`) exporting the Mastra instance.
    pub module: String,
    /// Mastra: the exported instance. Python: the generic context class of the entry agent, when it names one.
    pub export: String,
    pub runtime: String,
    pub install: String,
    pub prompts: Vec<Prompt>,
    pub providers: BTreeSet<String>,
    /// Mastra: the instance has a `server` block (the project shapes its own HTTP app: routes, middleware, auth).
    pub server: bool,
    /// Mastra: the `--import` / `--require` flags of the project's `dev` script, as `(flag, specifier)`.
    pub dev_preloads: Vec<(String, String)>,
    /// Mastra: the documented approval flow, read from the README and the project's own routes ([`flow`]).
    pub flow: Option<serde_json::Value>,
    /// What the generated driver needs beyond the fields above (Temporal: the workflow and activity modules and an
    /// example input; tool kits: the harness command line). `Null` for the other frameworks.
    pub spec: serde_json::Value,
}

impl Framework {
    pub fn entry(&self) -> &AgentDef {
        &self.agents[self.entry]
    }
}

// ----------------------------------------------------------------------------------------- scanning helpers

/// The text between the bracket at `open` and its match, skipping string literals and comments.
fn balanced(text: &str, open: usize, py: bool) -> Option<&str> {
    let b = text.as_bytes();
    let (o, c) = match b.get(open)? {
        b'(' => (b'(', b')'),
        b'[' => (b'[', b']'),
        b'{' => (b'{', b'}'),
        _ => return None,
    };
    let mut depth = 0i32;
    let mut i = open;
    while i < b.len() {
        let ch = b[i];
        if py && ch == b'#' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if !py && ch == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if !py && ch == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        if ch == b'"' || ch == b'\'' || (!py && ch == b'`') {
            let triple = py && b.get(i + 1) == Some(&ch) && b.get(i + 2) == Some(&ch);
            let n = if triple { 3 } else { 1 };
            i += n;
            while i < b.len() {
                if b[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if b[i] == ch && (!triple || (b.get(i + 1) == Some(&ch) && b.get(i + 2) == Some(&ch))) {
                    i += n;
                    break;
                }
                // A single-quoted string does not span lines (an apostrophe in a comment or JSX text).
                if !triple && ch != b'`' && b[i] == b'\n' {
                    break;
                }
                i += 1;
            }
            continue;
        }
        if ch == o {
            depth += 1;
        } else if ch == c {
            depth -= 1;
            if depth == 0 {
                return text.get(open + 1..i);
            }
        }
        i += 1;
    }
    None
}

/// The top-level comma-separated items of a list or object body.
fn items(body: &str, py: bool) -> Vec<String> {
    let mut out = vec![];
    let mut start = 0usize;
    let b = body.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'(' | b'[' | b'{' => {
                if let Some(inner) = balanced(body, i, py) {
                    i += inner.len() + 1;
                }
            }
            b'"' | b'\'' | b'`' => {
                let q = b[i];
                i += 1;
                while i < b.len() && b[i] != q {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b',' => {
                out.push(body[start..i].trim().to_string());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < body.len() {
        out.push(body[start..].trim().to_string());
    }
    out.retain(|s| !s.is_empty());
    out
}

/// The index of the `open` bracket of `key = [` (Python) or `key: {` (TypeScript) in `body`, at a word boundary.
fn open_after(body: &str, key: &str, py: bool, open: u8) -> Option<usize> {
    let b = body.as_bytes();
    body.match_indices(key).find_map(|(i, _)| {
        if i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_') {
            return None;
        }
        let mut j = i + key.len();
        let skip = |mut j: usize| {
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            j
        };
        j = skip(j);
        if b.get(j) != Some(if py { &b'=' } else { &b':' }) {
            return None;
        }
        j = skip(j + 1);
        (b.get(j) == Some(&open)).then_some(j)
    })
}

/// String constants of a file (`MODEL = "gpt-5"`, `export const model = 'openai/gpt-5'`).
fn constants(text: &str) -> BTreeMap<String, String> {
    crate::re!(
        r#"(?m)^(?:export\s+)?(?:const\s+)?(\w+)\s*(?::[^=\n]+)?=\s*(?:"([^"\n]+)"|'([^'\n]+)'|`([^`\n]+)`)\s*;?\s*$"#
    )
    .captures_iter(text)
    .filter_map(|c| Some((c[1].to_string(), c.get(2).or(c.get(3)).or(c.get(4))?.as_str().to_string())))
    .collect()
}

fn first_str(re: &Regex, body: &str) -> Option<String> {
    re.captures(body).and_then(|c| c.get(1).or(c.get(2)).map(|m| m.as_str().trim().to_string()))
}

fn skip_path(r: &str) -> bool {
    let l = r.to_ascii_lowercase();
    l.contains("test")
        || l.contains("node_modules")
        || l.contains("/dist/")
        || l.contains("example")
        || l.contains("fixture")
        || l.contains("mock")
}

/// Manifests (relative directories) at most two levels deep.
fn manifest_dirs(root: &Path, names: &[&str]) -> Vec<(String, String)> {
    let mut out = vec![];
    for f in walk(root, &[], names, 80) {
        let r = rel(root, &f);
        if r.matches('/').count() > 2 || r.contains("node_modules") || r.contains("test") || r.contains("example") {
            continue;
        }
        let dir = r.rsplit_once('/').map(|x| x.0.to_string()).unwrap_or_default();
        out.push((dir, r));
    }
    out.sort_by_key(|(d, _)| d.matches('/').count() + usize::from(!d.is_empty()));
    out
}

// ------------------------------------------------------------------------------------------------ detection

pub fn detect(root: &Path) -> Option<Framework> {
    detect_python(root)
        .or_else(|| detect_mastra(root))
        .or_else(|| detect_temporal(root))
        .or_else(|| detect_toolkit(root))
        .or_else(|| detect_node_tools(root))
        .or_else(|| pyfw::detect(root))
}

fn pick_entry(agents: &[AgentDef]) -> usize {
    // A strict subordinate is handed to by an agent it never hands back to (a specialist); a routing agent is
    // named for it, hands to others and is usually handed back to (a cycle), so it is not one.
    let subordinate = |a: &AgentDef| {
        agents.iter().any(|o| o.var != a.var && o.delegates.contains(&a.var) && !a.delegates.contains(&o.var))
    };
    let score = |a: &AgentDef| {
        let n = format!("{} {}", a.var, a.name).to_ascii_lowercase();
        let keyword =
            ["triage", "supervisor", "router", "orchestrat", "main", "entry", "coordinator", "concierge", "dispatcher"]
                .iter()
                .any(|k| n.contains(k));
        (if keyword { 100 } else { 0 }) + a.delegates.len() as i64 * 10 + a.tools.len() as i64
            - if subordinate(a) { 200 } else { 0 }
    };
    agents.iter().enumerate().max_by_key(|(i, a)| (score(a), std::cmp::Reverse(*i))).map(|x| x.0).unwrap_or(0)
}

/// The text with the insides of triple-quoted strings and whole-line comments blanked (same length, same lines), so a
/// docstring's example (`agent = Agent(...)`) is not taken for the project's own code.
fn mask_python(t: &str) -> String {
    let b = t.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0;
    let mut line_start = true;
    while i < b.len() {
        if line_start {
            let mut j = i;
            while j < b.len() && (b[j] == b' ' || b[j] == b'\t') {
                j += 1;
            }
            if j < b.len() && b[j] == b'#' {
                while j < b.len() && b[j] != b'\n' {
                    out[j] = b' ';
                    j += 1;
                }
                i = j;
                continue;
            }
            line_start = false;
        }
        if b[i] == b'\n' {
            line_start = true;
            i += 1;
        } else if b[i..].starts_with(b"\"\"\"") || b[i..].starts_with(b"'''") {
            let q = [b[i], b[i], b[i]];
            let mut j = i + 3;
            while j < b.len() && !b[j..].starts_with(&q) {
                if b[j] != b'\n' {
                    out[j] = b' ';
                }
                j += 1;
            }
            i = (j + 3).min(b.len());
        } else {
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The `Agent(...)` assignments of a Python file that uses the OpenAI Agents SDK: the agent, whether its line is
/// indented (built inside a function or block, so importing the module does not build it) and the context type of
/// `Agent[Context]`.
fn python_agents(t: &str, at: &str) -> Vec<(AgentDef, bool, Option<String>)> {
    let agent_re = crate::re!(r"(?m)^[ \t]*(\w+)\s*(?::[^=\n]+)?=\s*Agent\s*(?:\[([^\]\n]*)\])?\s*\(");
    let masked = mask_python(t);
    let mut out = vec![];
    let consts = constants(t);
    for c in agent_re.captures_iter(&masked) {
        let open = c.get(0).unwrap().end() - 1;
        let Some(body) = balanced(t, open, true) else { continue };
        let var = c[1].to_string();
        let indented = c[0].starts_with([' ', '\t']);
        let name =
            first_str(crate::re!(r#"\bname\s*=\s*(?:"([^"]+)"|'([^']+)')"#), body).unwrap_or_else(|| var.clone());
        let model = crate::re!(r#"\bmodel\s*=\s*(?:"([^"]+)"|'([^']+)'|(\w+))"#).captures(body).and_then(|m| {
            match (m.get(1).or(m.get(2)), m.get(3)) {
                (Some(s), _) => Some(s.as_str().to_string()),
                (_, Some(id)) => consts.get(id.as_str()).cloned().or_else(|| Some(id.as_str().to_string())),
                _ => None,
            }
        });
        let list = |key: &str| -> Vec<String> {
            open_after(body, key, true, b'[')
                .and_then(|o| balanced(body, o, true))
                .map(|b| items(b, true))
                .unwrap_or_default()
        };
        let ident = |s: &String| -> Option<String> {
            crate::re!(r"agent\s*=\s*(\w+)")
                .captures(s)
                .map(|c| c[1].to_string())
                .or_else(|| crate::re!(r"^(\w+)").captures(s).map(|c| c[1].to_string()))
        };
        let tools: Vec<String> = list("tools").iter().filter_map(ident).collect();
        let delegates: Vec<String> = list("handoffs").iter().filter_map(ident).collect();
        let ctx = c.get(2).map(|m| m.as_str().trim().to_string()).filter(|s| crate::re!(r"^\w+$").is_match(s));
        out.push((AgentDef { var, name, model, tools, delegates, at: at.to_string(), id: None }, indented, ctx));
    }
    out
}

/// A script that builds its agents inside functions and runs them: a file of the project (an example, a script, a
/// test helper) that uses the OpenAI Agents SDK, builds an `Agent(...)`, runs it with `Runner`, and has a
/// `__main__` guard. Scripts that read the terminal or serve (`input(`, `while True`, a web server) are not a task.
/// The best one is the one with function tools of its own and the fewest hosted tools. Returns its path relative to
/// `base`.
fn entry_script(base: &Path) -> Option<String> {
    let uses_sdk = crate::re!(r"(?m)^\s*(?:from\s+agents\s+import|import\s+agents\b)");
    let mut best: Option<(i32, String)> = None;
    for f in walk(base, &[".py"], &[], 600) {
        let r = rel(base, &f);
        if r.contains("site-packages") || r.contains("/node_modules/") {
            continue;
        }
        let Some(t) = read(&f) else { continue };
        if !uses_sdk.is_match(&t) {
            continue;
        }
        let code = mask_python(&t);
        let runs = code.contains("Runner.run");
        let guard = crate::re!(r#"(?m)^if\s+__name__\s*==\s*['"]__main__['"]"#).is_match(&code);
        let builds = python_agents(&t, &r).iter().any(|a| a.1);
        let interactive = ["input(", "while True", "uvicorn", "app.run(", "gradio", "streamlit", ".serve(", "fastapi"]
            .iter()
            .any(|w| code.contains(w));
        if !(runs && guard && builds) || interactive {
            continue;
        }
        let mut score = 0;
        if code.contains("@function_tool") {
            score += 10;
        }
        if ["WebSearchTool", "FileSearchTool", "CodeInterpreterTool", "HostedMCPTool", "ImageGenerationTool"]
            .iter()
            .any(|w| code.contains(w))
        {
            score -= 5;
        }
        if best.as_ref().is_none_or(|b| score > b.0) {
            best = Some((score, r));
        }
    }
    best.map(|b| b.1)
}

fn detect_python(root: &Path) -> Option<Framework> {
    let mut found: Option<(String, String, String)> = None; // dir, manifest, install
    for (dir, manifest) in manifest_dirs(root, &["requirements.txt", "pyproject.toml"]) {
        let Some(t) = read(&root.join(&manifest)) else { continue };
        let l = t.to_ascii_lowercase();
        if !(l.contains("openai-agents") || l.contains("openai_agents")) {
            continue;
        }
        // The SDK's own repository is not an application that uses it.
        if l.contains("name = \"openai-agents\"") {
            return None;
        }
        let install = if manifest.ends_with("requirements.txt") {
            "pip install --no-cache-dir --disable-pip-version-check -r requirements.txt".to_string()
        } else {
            "pip install --no-cache-dir --disable-pip-version-check .".to_string()
        };
        found = Some((dir, manifest, install));
        break;
    }
    let (dir, manifest, install, conf_manifest) = match found {
        Some((d, m, i)) => (d, m, i, true),
        None => (
            String::new(),
            String::new(),
            "pip install --no-cache-dir --disable-pip-version-check openai-agents".to_string(),
            false,
        ),
    };
    let base = root.join(&dir);
    let uses_sdk = crate::re!(r"(?m)^\s*(?:from\s+agents\s+import|import\s+agents\b)");
    let mut agents: Vec<AgentDef> = vec![];
    let mut tools: Vec<(String, ToolDef)> = vec![]; // function name -> tool
    let mut ctx: Option<String> = None;
    let mut built_inside: BTreeSet<String> = BTreeSet::new();
    let mut files: Vec<(String, String)> = vec![]; // relative to dir
    for f in walk(&base, &[".py"], &[], 400) {
        let r = rel(&base, &f);
        if skip_path(&r) {
            continue;
        }
        let Some(t) = read(&f) else { continue };
        if !uses_sdk.is_match(&t) {
            continue;
        }
        files.push((r, t));
    }
    // Agents built inside functions are not there to import: a script that builds and runs them is the entry point.
    let script = entry_script(&base);
    if let Some(sc) = &script
        && !files.iter().any(|(r, _)| r == sc)
        && let Some(t) = read(&base.join(sc))
    {
        files.push((sc.clone(), t));
    }
    if files.is_empty() {
        return None;
    }
    let tool_re = crate::re!(r"(?m)^@function_tool\b");
    for (r, t) in &files {
        let at = if dir.is_empty() { r.clone() } else { format!("{dir}/{r}") };
        for (a, indented, c) in python_agents(t, &at) {
            if ctx.is_none() {
                ctx = c;
            }
            if indented {
                built_inside.insert(a.var.clone());
            }
            agents.push(a);
        }
        // `@function_tool` and `@function_tool(name_override=..., description_override=...)` over a function.
        for m in tool_re.find_iter(t) {
            let mut at_i = m.end();
            let mut deco = "";
            if t.as_bytes().get(at_i) == Some(&b'(')
                && let Some(b) = balanced(t, at_i, true)
            {
                deco = b;
                at_i += b.len() + 2;
            }
            let Some(d) = crate::re!(r"^\s*(?:@[^\n]*\n\s*)*(?:async\s+)?def\s+(\w+)\s*\(").captures(&t[at_i..]) else {
                continue;
            };
            let func = d[1].to_string();
            let name = first_str(crate::re!(r#"name_override\s*=\s*(?:"([^"]+)"|'([^']+)')"#), deco)
                .unwrap_or_else(|| func.clone());
            let after = &t[at_i + d.get(0).unwrap().end()..];
            let doc = first_str(crate::re!(r#"(?s)^[^"]{0,400}?"""\s*([^\n"]+)"#), after);
            let description = first_str(crate::re!(r#"description_override\s*=\s*(?:"([^"]+)"|'([^']+)')"#), deco)
                .or(doc)
                .unwrap_or_default();
            tools.push((func, ToolDef { name, description, at: at.clone(), input_keys: vec![] }));
        }
    }
    // Agents the driver can import are used as before. With none, the script's agents are the project's agents and the
    // script is run as the task; with neither, there is nothing to run.
    let script_at = script.as_ref().map(|sc| if dir.is_empty() { sc.clone() } else { format!("{dir}/{sc}") });
    let from_script = |a: &AgentDef| script_at.as_deref() == Some(a.at.as_str());
    let importable = agents.iter().any(|a| !from_script(a) && !built_inside.contains(&a.var));
    let script = if importable { None } else { script };
    if importable {
        agents.retain(|a| !from_script(a));
        if let Some(sa) = &script_at {
            tools.retain(|t| &t.1.at != sa);
        }
    } else {
        agents.retain(from_script);
    }
    if agents.is_empty()
        || (!importable && script.is_none())
        || (!conf_manifest && !files.iter().any(|(_, t)| t.contains("Runner.") || t.contains("@function_tool")))
    {
        return None;
    }
    // Handoffs wired after the definitions: `a.handoffs = [...]`, `a.handoffs.extend([...])`, `.append(b)`.
    let known: BTreeSet<String> = agents.iter().map(|a| a.var.clone()).collect();
    for (_, t) in &files {
        for c in crate::re!(r"(?m)^[ \t]*(\w+)\.handoffs\s*(=|\.extend\(|\.append\()").captures_iter(t) {
            let m = c.get(0).unwrap();
            let open = if &c[2] == "=" { t[m.end()..].find('[').map(|i| m.end() + i) } else { Some(m.end() - 1) };
            let Some(body) = open.and_then(|o| balanced(t, o, true)) else { continue };
            let Some(a) = agents.iter_mut().find(|a| a.var == c[1]) else { continue };
            for w in crate::re!(r"\b\w+\b").find_iter(body) {
                if known.contains(w.as_str()) && !a.delegates.iter().any(|d| d == w.as_str()) && w.as_str() != a.var {
                    a.delegates.push(w.as_str().to_string());
                }
            }
        }
    }
    // Tools as the model is offered them: the override name, not the function's.
    let by_func: BTreeMap<&str, &ToolDef> = tools.iter().map(|(f, t)| (f.as_str(), t)).collect();
    for a in &mut agents {
        a.tools = a
            .tools
            .iter()
            .map(|t| by_func.get(t.as_str()).map(|d| d.name.clone()).unwrap_or_else(|| t.clone()))
            .collect();
        // `other.as_tool(...)` makes an agent a tool: a delegation.
        let (agent_tools, plain): (Vec<String>, Vec<String>) = a.tools.iter().cloned().partition(|t| known.contains(t));
        a.tools = plain;
        for t in agent_tools {
            if !a.delegates.contains(&t) {
                a.delegates.push(t);
            }
        }
        a.delegates.retain(|d| d != &a.var);
    }
    let entry = pick_entry(&agents);
    let e = agents[entry].clone();
    let file = e.at.strip_prefix(&format!("{dir}/")).unwrap_or(&e.at).to_string();
    let module = file.trim_end_matches(".py").replace('/', ".").trim_end_matches(".__init__").to_string();
    let providers: BTreeSet<String> = agents
        .iter()
        .filter_map(|a| a.model.as_deref())
        .filter_map(|m| m.split_once('/').map(|x| x.0.to_ascii_lowercase()))
        .chain(std::iter::once("openai".to_string()))
        .collect();
    let runtime = read(&base.join(".python-version"))
        .map(|v| v.trim().to_string())
        .filter(|v| crate::re!(r"^3\.\d+$").is_match(v))
        .unwrap_or_else(|| "3.12".into());
    let prompts = prompts(root, &dir);
    Some(Framework {
        kind: Kind::OpenAiAgents,
        dir,
        manifest: if conf_manifest { manifest } else { String::new() },
        agents,
        entry,
        tools: tools.into_iter().map(|x| x.1).collect(),
        workflows: vec![],
        module,
        export: ctx.unwrap_or_default(),
        runtime,
        install,
        prompts,
        providers,
        server: false,
        dev_preloads: vec![],
        flow: None,
        spec: script.map_or(serde_json::Value::Null, |sc| serde_json::json!({"script": sc})),
    })
}

fn detect_mastra(root: &Path) -> Option<Framework> {
    let (dir, manifest) = manifest_dirs(root, &["package.json"]).into_iter().find(|(_, m)| {
        read(&root.join(m)).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()).is_some_and(|p| {
            ["dependencies", "devDependencies"].iter().any(|k| p.get(k).and_then(|d| d.get("@mastra/core")).is_some())
        })
    })?;
    let base = root.join(&dir);
    let agent_re = crate::re!(r"(?m)^(?:export\s+)?const\s+(\w+)\s*(?::[^=\n]+)?=\s*new\s+Agent\s*\(\s*\{");
    let tool_re = crate::re!(r"(?m)^(?:export\s+)?const\s+(\w+)\s*(?::[^=\n]+)?=\s*createTool\s*\(\s*\{");
    let mastra_re = crate::re!(r"(?m)^(?:export\s+)?const\s+(\w+)\s*(?::[^=\n]+)?=\s*new\s+Mastra\s*\(\s*\{");
    let mut agents: Vec<AgentDef> = vec![];
    let mut tools: Vec<(String, ToolDef)> = vec![];
    let mut workflows: Vec<String> = vec![];
    type Instance = (String, String, Vec<(String, String)>, bool); // export, file, (key, var), has a server block
    let mut instance: Option<Instance> = None;
    let str_re = crate::re!(r#"\b(?:id|name):\s*(?:'([^']+)'|"([^"]+)")"#);
    let obj_entries = |body: &str| -> Vec<(String, String)> {
        items(body, false)
            .iter()
            .filter_map(|e| {
                let e = e.trim();
                match e.split_once(':') {
                    Some((k, v)) => Some((
                        k.trim().trim_matches(['\'', '"']).to_string(),
                        crate::re!(r"^\w+").find(v.trim())?.as_str().to_string(),
                    )),
                    None => crate::re!(r"^\w+$").is_match(e).then(|| (e.to_string(), e.to_string())),
                }
            })
            .collect()
    };
    for f in walk(&base, &[".ts", ".mts", ".js", ".mjs"], &[], 800) {
        let r = rel(&base, &f);
        if skip_path(&r) || !r.starts_with("src") && !r.starts_with("mastra") && r.matches('/').count() > 1 {
            continue;
        }
        let Some(t) = read(&f) else { continue };
        let at = if dir.is_empty() { r.clone() } else { format!("{dir}/{r}") };
        let consts = constants(&t);
        for c in agent_re.captures_iter(&t) {
            let open = c.get(0).unwrap().end() - 1;
            let Some(body) = balanced(&t, open, false) else { continue };
            let model = crate::re!(r#"\bmodel:\s*(?:'([^']+)'|"([^"]+)"|`([^`]+)`|(\w+))"#).captures(body).and_then(
                |m| match (m.get(1).or(m.get(2)).or(m.get(3)), m.get(4)) {
                    (Some(s), _) => Some(s.as_str().to_string()),
                    (_, Some(id)) => consts.get(id.as_str()).cloned().or_else(|| Some(id.as_str().to_string())),
                    _ => None,
                },
            );
            let obj = |key: &str| -> Vec<(String, String)> {
                open_after(body, key, false, b'{')
                    .and_then(|o| balanced(body, o, false))
                    .map(&obj_entries)
                    .unwrap_or_default()
            };
            let var = c[1].to_string();
            agents.push(AgentDef {
                name: first_str(str_re, body).unwrap_or_else(|| var.clone()),
                var,
                model,
                tools: obj("tools").into_iter().map(|(k, _)| k).collect(),
                delegates: obj("agents").into_iter().map(|(_, v)| v).collect(),
                at: at.clone(),
                id: first_str(crate::re!(r#"\bid:\s*(?:'([^']+)'|"([^"]+)")"#), body),
            });
        }
        for c in tool_re.captures_iter(&t) {
            let open = c.get(0).unwrap().end() - 1;
            let Some(body) = balanced(&t, open, false) else { continue };
            let id =
                first_str(crate::re!(r#"\bid:\s*(?:'([^']+)'|"([^"]+)")"#), body).unwrap_or_else(|| c[1].to_string());
            let description =
                first_str(crate::re!(r#"(?s)\bdescription:\s*(?:'([^']*)'|"([^"]*)")"#), body).unwrap_or_default();
            let input_keys = crate::re!(r"\binputSchema:\s*(\w+)\s*,")
                .captures(body)
                .and_then(|m| zod_fields(&t, &m[1]))
                .or_else(|| {
                    crate::re!(r"\binputSchema:\s*z\s*\.object\s*\(")
                        .find(body)
                        .and_then(|m| zod_fields_at(body, m.end() - 1))
                })
                .map(|f| f.into_iter().map(|x| x.name).collect())
                .unwrap_or_default();
            tools.push((c[1].to_string(), ToolDef { name: id, description, at: at.clone(), input_keys }));
        }
        for c in crate::re!(r#"createWorkflow\s*\(\s*\{\s*id:\s*['"]([^'"]+)['"]"#).captures_iter(&t) {
            workflows.push(c[1].to_string());
        }
        if instance.is_none()
            && let Some(c) = mastra_re.captures(&t)
        {
            let open = c.get(0).unwrap().end() - 1;
            if let Some(body) = balanced(&t, open, false) {
                let registered = open_after(body, "agents", false, b'{')
                    .and_then(|o| balanced(body, o, false))
                    .map(&obj_entries)
                    .unwrap_or_default();
                let server = open_after(body, "server", false, b'{').is_some();
                instance = Some((c[1].to_string(), r.clone(), registered, server));
            }
        }
    }
    let (export, file, registered, server) = instance?;
    if agents.is_empty() || registered.is_empty() {
        return None;
    }
    // The name `getAgent` takes is the key the agent is registered under.
    for a in &mut agents {
        if let Some((k, _)) = registered.iter().find(|(_, v)| *v == a.var) {
            a.name = k.clone();
        }
    }
    let by_var: BTreeMap<&str, &str> = registered.iter().map(|(k, v)| (v.as_str(), k.as_str())).collect();
    let _ = by_var;
    let reg_vars: BTreeSet<&str> = registered.iter().map(|(_, v)| v.as_str()).collect();
    let candidates: Vec<AgentDef> = agents.iter().filter(|a| reg_vars.contains(a.var.as_str())).cloned().collect();
    let entry_var = candidates[pick_entry(&candidates)].var.clone();
    let entry = agents.iter().position(|a| a.var == entry_var)?;
    // An agent's tools are offered under their keys; the ids come from the tool definitions.
    let pkg: serde_json::Value = serde_json::from_str(&read(&root.join(&manifest))?).ok()?;
    let node = pkg
        .pointer("/engines/node")
        .and_then(|n| n.as_str())
        .and_then(|n| {
            crate::re!(r"\d+").find_iter(n).map(|m| m.as_str().parse::<u32>().unwrap_or(0)).find(|v| *v >= 18)
        })
        .map(|v| v.to_string());
    let node = node
        .or_else(|| {
            read(&base.join(".nvmrc")).and_then(|v| crate::re!(r"\d+").find(&v).map(|m| m.as_str().to_string()))
        })
        .unwrap_or_else(|| "22".into());
    let providers: BTreeSet<String> = agents
        .iter()
        .filter_map(|a| a.model.as_deref())
        .filter_map(|m| m.split_once('/').map(|x| x.0.to_ascii_lowercase()))
        .collect();
    let lock = ["package-lock.json", "pnpm-lock.yaml", "yarn.lock"].into_iter().find(|l| base.join(l).is_file());
    let install = match lock {
        Some("pnpm-lock.yaml") => {
            "corepack enable && pnpm install --frozen-lockfile --ignore-scripts && npm install -g tsx"
        }
        Some("yarn.lock") => "corepack enable && yarn install --frozen-lockfile --ignore-scripts && npm install -g tsx",
        Some(_) => "npm ci --ignore-scripts --no-audit --no-fund --workspaces=false && npm install -g tsx",
        None => "npm install --ignore-scripts --no-audit --no-fund --workspaces=false && npm install -g tsx",
    }
    .to_string();
    let prompts = prompts(root, &dir);
    let dev_preloads =
        pkg.pointer("/scripts/dev").and_then(|d| d.as_str()).map(dev_script_preloads).unwrap_or_default();
    let flow = if server {
        flow(root, &dir, &prompts, &tools.iter().map(|t| t.1.name.clone()).collect::<Vec<_>>())
    } else {
        None
    };
    Some(Framework {
        kind: Kind::Mastra,
        dir,
        manifest,
        agents,
        entry,
        tools: tools.into_iter().map(|x| x.1).collect(),
        workflows,
        module: file,
        export,
        runtime: node,
        install,
        prompts,
        providers,
        server,
        dev_preloads,
        flow,
        spec: serde_json::Value::Null,
    })
}

// ------------------------------------------------------------------------------- Node tool-function frameworks

/// The packages that name each Node framework whose tools are plain functions handed to its own constructors, in the
/// order they are tried (the AI SDK last: other frameworks use it too).
const NODE_FRAMEWORKS: [(Kind, &[&str]); 5] = [
    (Kind::OpenAiAgentsJs, &["@openai/agents"]),
    (Kind::ClaudeAgentSdk, &["@anthropic-ai/claude-agent-sdk"]),
    (Kind::GoogleAdk, &["@google/adk"]),
    (Kind::LangChainJs, &["@langchain/langgraph", "@langchain/core", "langchain"]),
    (Kind::VercelAi, &["ai"]),
];

/// The tools one source file defines, as `(name, description, file)`, the way the framework's constructor writes them.
fn node_tool_defs(kind: Kind, t: &str, at: &str) -> Vec<ToolDef> {
    let desc_re = crate::re!(r#"(?s)\bdescription:\s*(?:'([^']*)'|"([^"]*)"|`([^`]*)`)"#);
    let name_re = crate::re!(r#"\bname:\s*(?:'([^']+)'|"([^"]+)")"#);
    let mut out = vec![];
    let mut push = |name: String, description: String| {
        if !name.is_empty() && !out.iter().any(|d: &ToolDef| d.name == name) {
            out.push(ToolDef { name, description, at: at.to_string(), input_keys: vec![] });
        }
    };
    let desc = |body: &str| {
        desc_re
            .captures(body)
            .and_then(|c| c.get(1).or(c.get(2)).or(c.get(3)).map(|m| m.as_str().trim().to_string()))
            .unwrap_or_default()
    };
    match kind {
        Kind::VercelAi => {
            let def_re = crate::re!(
                r"(?m)(?:(?:const|let|var)\s+(\w+)\s*(?::[^=\n]+)?=|(\w+)\s*:)\s*tool\s*(?:<[^>]*>)?\s*\(\s*\{"
            );
            for c in def_re.captures_iter(t) {
                if let Some(body) = balanced(t, c.get(0).unwrap().end() - 1, false) {
                    push(c.get(1).or(c.get(2)).map(|m| m.as_str().to_string()).unwrap_or_default(), desc(body));
                }
            }
        }
        Kind::OpenAiAgentsJs => {
            for c in
                crate::re!(r"(?m)(?:(?:const|let|var)\s+(\w+)\s*(?::[^=\n]+)?=\s*)?\btool\s*\(\s*\{").captures_iter(t)
            {
                if let Some(body) = balanced(t, c.get(0).unwrap().end() - 1, false) {
                    push(
                        first_str(name_re, body).or(c.get(1).map(|m| m.as_str().to_string())).unwrap_or_default(),
                        desc(body),
                    );
                }
            }
        }
        Kind::LangChainJs => {
            // `tool(async (..) => .., { name, description, schema })`, `new DynamicStructuredTool({ name, func })`.
            for c in crate::re!(r"\btool\s*\(").find_iter(t) {
                let Some(body) = balanced(t, c.end() - 1, false) else { continue };
                // The options object is the call's last argument.
                if let Some(opts) = items(body, false).pop().filter(|o| o.starts_with('{')) {
                    push(first_str(name_re, &opts).unwrap_or_default(), desc(&opts));
                }
            }
            for c in crate::re!(r"\bnew\s+Dynamic(?:Structured)?Tool\s*\(\s*\{").find_iter(t) {
                if let Some(body) = balanced(t, c.end() - 1, false) {
                    push(first_str(name_re, body).unwrap_or_default(), desc(body));
                }
            }
        }
        Kind::ClaudeAgentSdk => {
            for c in crate::re!(r#"\btool\s*\(\s*(?:'([^']+)'|"([^"]+)")\s*,\s*(?:'([^']*)'|"([^"]*)"|`([^`]*)`)"#)
                .captures_iter(t)
            {
                let d = c.get(3).or(c.get(4)).or(c.get(5)).map(|m| m.as_str().to_string()).unwrap_or_default();
                push(c.get(1).or(c.get(2)).map(|m| m.as_str().to_string()).unwrap_or_default(), d);
            }
        }
        Kind::GoogleAdk => {
            for c in crate::re!(
                r"(?m)(?:(?:const|let|var)\s+(\w+)\s*(?::[^=\n]+)?=\s*)?new\s+FunctionTool\s*(?:<[^>]*>)?\s*\(\s*\{"
            )
            .captures_iter(t)
            {
                if let Some(body) = balanced(t, c.get(0).unwrap().end() - 1, false) {
                    push(
                        first_str(name_re, body).or(c.get(1).map(|m| m.as_str().to_string())).unwrap_or_default(),
                        desc(body),
                    );
                }
            }
        }
        _ => {}
    }
    out
}

/// A Node project whose manifest names one of the frameworks above and whose source defines tools with its
/// constructors. There is no instance to import (the agents are calls in the project's own code), so the project's own
/// start command is run with Geometer's hook preloaded ([`crate::inprocess::NODE_TOOLS_HOOK`]); its own prompt is
/// used, not the task's.
fn detect_node_tools(root: &Path) -> Option<Framework> {
    let (dir, manifest, kind) = manifest_dirs(root, &["package.json"]).into_iter().find_map(|(d, m)| {
        let p = serde_json::from_str::<serde_json::Value>(&read(&root.join(&m))?).ok()?;
        let has =
            |n: &str| ["dependencies", "devDependencies"].iter().any(|k| p.get(k).and_then(|x| x.get(n)).is_some());
        NODE_FRAMEWORKS.iter().find(|(_, names)| names.iter().any(|n| has(n))).map(|(k, _)| (d, m, *k))
    })?;
    let base = root.join(&dir);
    let pkg: serde_json::Value = serde_json::from_str(&read(&root.join(&manifest))?).ok()?;
    let call_re =
        crate::re!(r"\b(?:generateText|streamText)\s*\(\s*\{|\bnew\s+(?:ToolLoopAgent|Experimental_Agent)\s*\(\s*\{");
    let mut tools: Vec<ToolDef> = vec![];
    let mut registered: Vec<String> = vec![];
    let mut files: Vec<(String, String)> = vec![]; // every source file (relative to dir, text)
    let mut with_tools: Vec<String> = vec![];
    let mut model: Option<String> = None;
    let model_re = crate::re!(
        r#"\bmodel:\s*\w+\s*\(\s*['"]([^'"]+)['"]|\bmodel:\s*['"]([^'"]+)['"]|\bnew\s+Chat\w+\s*\(\s*\{[^}]*?model:\s*['"]([^'"]+)['"]"#
    );
    for f in walk(&base, &[".ts", ".mts", ".js", ".mjs", ".cjs"], &[], 800) {
        let r = rel(&base, &f);
        if skip_path(&r) || r.ends_with(".d.ts") {
            continue;
        }
        let Some(t) = read(&f) else { continue };
        let at = if dir.is_empty() { r.clone() } else { format!("{dir}/{r}") };
        let defs = node_tool_defs(kind, &t, &at);
        let mut hands_tools = !defs.is_empty() && kind != Kind::VercelAi;
        if kind == Kind::VercelAi {
            for c in call_re.find_iter(&t) {
                let Some(body) = balanced(&t, c.end() - 1, false) else { continue };
                if let Some(o) = open_after(body, "tools", false, b'{').and_then(|o| balanced(body, o, false)) {
                    hands_tools = true;
                    for e in items(o, false) {
                        let key = e.split(':').next().unwrap_or("").trim().trim_matches(['\'', '"']);
                        if crate::re!(r"^\w+$").is_match(key) {
                            registered.push(key.to_string());
                        }
                    }
                }
            }
            // Tools handed to a helper library built on the SDK (`agent({ tools: { ... } })`): the file imports `ai`,
            // defines a `tool(...)` and lists tools by key.
            if !hands_tools
                && crate::re!(r#"from\s+['"]ai['"]|require\(\s*['"]ai['"]\s*\)"#).is_match(&t)
                && !defs.is_empty()
            {
                for c in crate::re!(r"\btools:\s*\{").find_iter(&t) {
                    if let Some(o) = balanced(&t, c.end() - 1, false) {
                        hands_tools = true;
                        for e in items(o, false) {
                            let key = e.split(':').next().unwrap_or("").trim().trim_matches(['\'', '"']);
                            if crate::re!(r"^\w+$").is_match(key) {
                                registered.push(key.to_string());
                            }
                        }
                    }
                }
            }
        } else {
            registered.extend(defs.iter().map(|d| d.name.clone()));
        }
        if model.is_none() && hands_tools {
            model =
                model_re.captures(&t).and_then(|m| m.get(1).or(m.get(2)).or(m.get(3)).map(|x| x.as_str().to_string()));
        }
        tools.extend(defs);
        if hands_tools {
            with_tools.push(r.clone());
        }
        files.push((r, t));
    }
    if with_tools.is_empty() {
        return None;
    }
    // How the project is started: its `start` script, else a `dev` script that is not a server or a watcher, else the
    // one source file that runs the agent. A web server (Next.js, Express, `vercel dev`) is not a finite task.
    let script = |n: &str| pkg.pointer(&format!("/scripts/{n}")).and_then(|v| v.as_str()).map(String::from);
    let serving = |c: &str| {
        crate::re!(r"(?i)\b(next|vite|nuxt|remix|astro|vercel|nodemon|express|serve|--watch|watch|langgraphjs|langgraph|mastra|adk web|adk api_server)\b").is_match(c)
    };
    let serverish = crate::re!(
        r"\bapp\.listen\b|\bexpress\s*\(|\bexport\s+(?:async\s+)?function\s+(?:GET|POST)\b|\bcreateServer\b"
    );
    let run = ["start", "dev", "agent", "demo", "example"]
        .into_iter()
        .find(|n| script(n).is_some_and(|c| !serving(&c)))
        .map(|n| format!("npm run {n} --silent"))
        .or_else(|| {
            let main = ["index", "main", "agent", "cli", "run", "start"];
            let runnable: Vec<&String> = files
                .iter()
                .filter(|(r, t)| {
                    !serverish.is_match(t)
                        && (with_tools.contains(r)
                            || t.contains("invoke(")
                            || t.contains("query(")
                            || t.contains("run("))
                })
                .map(|(r, _)| r)
                .collect();
            let pick = runnable
                .iter()
                .find(|r| main.contains(&r.rsplit('/').next().unwrap_or("").split('.').next().unwrap_or("")));
            pick.copied().or(runnable.first().copied().filter(|_| runnable.len() == 1)).map(|r| format!("tsx {r}"))
        })?;
    let entry_file =
        with_tools.iter().find(|r| run.contains(r.as_str())).or(with_tools.first()).cloned().unwrap_or_default();
    let at = if dir.is_empty() { entry_file.clone() } else { format!("{dir}/{entry_file}") };
    registered.sort();
    registered.dedup();
    let mut tool_defs: Vec<ToolDef> = vec![];
    for t in tools {
        if !tool_defs.iter().any(|x| x.name == t.name) {
            tool_defs.push(t);
        }
    }
    let name = entry_file.rsplit('/').next().unwrap_or("agent").split('.').next().unwrap_or("agent").to_string();
    let node = pkg
        .pointer("/engines/node")
        .and_then(|n| n.as_str())
        .and_then(|n| {
            crate::re!(r"\d+").find_iter(n).map(|m| m.as_str().parse::<u32>().unwrap_or(0)).find(|v| *v >= 18)
        })
        .map(|v| v.to_string())
        .or_else(|| {
            read(&base.join(".nvmrc")).and_then(|v| crate::re!(r"\d+").find(&v).map(|m| m.as_str().to_string()))
        })
        .unwrap_or_else(|| "22".into());
    let lock = ["package-lock.json", "pnpm-lock.yaml", "yarn.lock"].into_iter().find(|l| base.join(l).is_file());
    let install = match lock {
        Some("pnpm-lock.yaml") => {
            "corepack enable && pnpm install --frozen-lockfile --ignore-scripts && npm install -g tsx"
        }
        Some("yarn.lock") => "corepack enable && yarn install --frozen-lockfile --ignore-scripts && npm install -g tsx",
        Some(_) => "npm ci --ignore-scripts --no-audit --no-fund --workspaces=false && npm install -g tsx",
        None => "npm install --ignore-scripts --no-audit --no-fund --workspaces=false && npm install -g tsx",
    }
    .to_string();
    Some(Framework {
        kind,
        dir,
        manifest,
        agents: vec![AgentDef { var: name.clone(), name, model, tools: registered, delegates: vec![], at, id: None }],
        entry: 0,
        tools: tool_defs,
        workflows: vec![],
        module: entry_file,
        export: String::new(),
        runtime: node,
        install,
        prompts: vec![],
        providers: BTreeSet::new(),
        server: false,
        dev_preloads: vec![],
        flow: None,
        spec: serde_json::json!({ "run": run }),
    })
}

/// The `--import` and `--require` flags of a `dev` script (`node --import ./scripts/database-env.mjs ... dev`):
/// code the project preloads before its Mastra instance, as `(flag, specifier)` in command-line order.
pub fn dev_script_preloads(script: &str) -> Vec<(String, String)> {
    crate::re!(r#"(?:^|\s)(?:--(import|require)|-r)(?:=|\s+)(?:"([^"]+)"|'([^']+)'|([^\s"';&|]+))"#)
        .captures_iter(script)
        .map(|c| {
            let flag = match c.get(1).map(|m| m.as_str()) {
                Some("import") => "import",
                _ => "require",
            };
            let spec = c.get(2).or(c.get(3)).or(c.get(4)).map(|m| m.as_str()).unwrap_or("");
            (flag.to_string(), spec.to_string())
        })
        .filter(|(_, s)| !s.is_empty())
        .collect()
}

/// Quoted user messages in the README ("User: \"Can I change my seat?\"", `ask: “...”`), then the project's own
/// evaluation cases (`evals/**/*.json` with `cases[].input`).
fn prompts(root: &Path, dir: &str) -> Vec<Prompt> {
    let mut out: Vec<Prompt> = vec![];
    let quote = crate::re!(r#"["“]([^"”\n]{8,240})["”]"#);
    let answer = crate::re!(r#"(?i)(?:agent|assistant|bot)[^:"“\n]{0,40}:\s*["“]"#);
    let said = crate::re!(r"(?i)\b(user|ask|asks|say|says|type|try|prompt|message|question|sample|example)\b");
    for readme in [root.join(dir).join("README.md"), root.join("README.md")] {
        let Some(t) = read(&readme) else { continue };
        for (n, l) in t.lines().enumerate() {
            if !said.is_match(l) || answer.is_match(l) {
                continue;
            }
            for c in quote.captures_iter(l) {
                let text = c[1].trim().to_string();
                if text.split_whitespace().count() >= 3 && !text.contains("http") && !out.iter().any(|p| p.text == text)
                {
                    out.push(Prompt {
                        text,
                        source: "readme",
                        at: format!("{}:{}", rel(root, &readme), n + 1),
                        conf: Conf::Likely,
                    });
                }
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    if out.len() < 2 {
        for f in walk(&root.join(dir), &[".json"], &[], 200) {
            let r = rel(root, &f);
            if !r.contains("eval") || r.contains("node_modules") || r.contains("package") {
                continue;
            }
            let Some(v) = read(&f).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else { continue };
            if let Some(i) = v
                .get("cases")
                .and_then(|c| c.as_array())
                .and_then(|c| c.iter().find_map(|x| x.get("input").and_then(|i| i.as_str())))
                .map(|s| s.to_string())
                && !i.trim().is_empty()
                && !out.iter().any(|p| p.text == i)
            {
                out.push(Prompt { text: i, source: "eval_dataset", at: r, conf: Conf::Assumed });
                break;
            }
        }
    }
    out.truncate(3);
    out
}

// ------------------------------------------------------------------------------- the documented approval flow

/// A field of a zod object schema, read statically.
#[derive(Clone, Debug, PartialEq)]
pub struct ZodField {
    pub name: String,
    /// `string`, `email`, `number`, `boolean`, `literal` or `other`.
    pub ty: String,
    pub required: bool,
}

/// The fields of `const NAME = z.object({ ... })` found in `text`: name, type and whether the value is required.
/// Only what the schema writes down is read; nothing is executed.
pub fn zod_fields(text: &str, name: &str) -> Option<Vec<ZodField>> {
    let decl = Regex::new(&format!(r"(?m)\bconst\s+{}\s*=\s*z\s*\.object\s*\(", regex::escape(name))).ok()?;
    let m = decl.find(text)?;
    zod_fields_at(text, m.end() - 1)
}

/// The fields of the `z.object(...)` whose `(` is at `paren`.
fn zod_fields_at(text: &str, paren: usize) -> Option<Vec<ZodField>> {
    let inner = balanced(text, paren, false)?;
    let open = inner.find('{')?;
    let body_start = paren + 1 + open;
    let body = balanced(text, body_start, false)?;
    let inner_body = body.get(1..body.len().saturating_sub(1))?;
    let mut fields = vec![];
    let b = inner_body.as_bytes();
    let (mut depth, mut start, mut i) = (0i32, 0usize, 0usize);
    let mut entries: Vec<&str> = vec![];
    while i < b.len() {
        match b[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'\'' | b'"' | b'`' => {
                let q = b[i];
                i += 1;
                while i < b.len() && b[i] != q {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b',' if depth == 0 => {
                entries.push(&inner_body[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    entries.push(&inner_body[start.min(inner_body.len())..]);
    let field = crate::re!(r"(?s)^\s*(?://[^\n]*\n\s*)*(\w+)\s*:\s*(.+?)\s*$");
    for e in entries {
        if e.trim().is_empty() {
            continue;
        }
        let Some(c) = field.captures(e) else { continue };
        let expr = &c[2];
        let ty = if expr.contains("z.email(") || expr.contains(".email(") {
            "email"
        } else if expr.starts_with("z.string") || expr.starts_with("z\n") && expr.contains(".string") {
            "string"
        } else if expr.starts_with("z.number") {
            "number"
        } else if expr.starts_with("z.boolean") {
            "boolean"
        } else if expr.starts_with("z.literal") {
            "literal"
        } else {
            "other"
        };
        fields.push(ZodField {
            name: c[1].to_string(),
            ty: ty.into(),
            required: !(expr.contains(".optional()") || expr.contains(".default(") || expr.contains(".nullish(")),
        });
    }
    (!fields.is_empty()).then_some(fields)
}

/// `(email, password)` pairs the README writes down for signing in (`` `a@x.com` / `secret` ``).
pub fn readme_accounts(readme: &str) -> Vec<(String, String)> {
    crate::re!(r"`([^`\s@]+@[^`\s]+)`\s*(?:/|and|with|:)\s*`([^`]+)`")
        .captures_iter(readme)
        .map(|c| (c[1].to_string(), c[2].to_string()))
        .fold(vec![], |mut v, p| {
            if !v.contains(&p) {
                v.push(p);
            }
            v
        })
}

/// A route the project registers: `(method, path, the file's text)`.
fn api_routes(texts: &[(String, String)]) -> Vec<(String, String, usize)> {
    let mut out = vec![];
    for (i, (_, t)) in texts.iter().enumerate() {
        for c in crate::re!(r#"registerApiRoute\(\s*['"]([^'"]+)['"]\s*,\s*\{\s*method:\s*['"]([A-Z]+)['"]"#)
            .captures_iter(t)
        {
            out.push((c[2].to_string(), c[1].to_string(), i));
        }
    }
    out
}

/// The documented approval flow of a Mastra app that shapes its own HTTP routes, as the driver can run it: sign in
/// with the README's accounts, send the README's question, wait for the case to need approval, approve it. Route
/// paths come from `registerApiRoute`, bodies from the routes' zod schemas, roles from the routes' own checks.
/// None when the README or the routes do not describe such a flow.
pub fn flow(root: &Path, dir: &str, prompts: &[Prompt], tools: &[String]) -> Option<serde_json::Value> {
    let base = root.join(dir);
    let readme = [base.join("README.md"), root.join("README.md")].iter().find_map(|p| read(p))?;
    let accounts = readme_accounts(&readme);
    if accounts.len() < 2 {
        return None;
    }
    let question = prompts.iter().find(|p| p.source == "readme" && p.text.split_whitespace().count() >= 8)?;
    let texts: Vec<(String, String)> = walk(&base.join("src"), &[".ts", ".js", ".mjs"], &[], 400)
        .into_iter()
        .filter_map(|p| read(&p).map(|t| (rel(root, &p), t)))
        .filter(|(_, t)| t.contains("registerApiRoute") || t.contains("z.object"))
        .collect();
    let routes = api_routes(&texts);
    let schema_of = |file: usize| -> Option<(String, Vec<ZodField>)> {
        crate::re!(r"\b(\w+Schema)\.safeParse\(").captures_iter(&texts[file].1).find_map(|c| {
            let name = c[1].to_string();
            texts.iter().find_map(|(_, t)| zod_fields(t, &name)).map(|f| (name, f))
        })
    };
    let role_of = |file: usize| -> Option<String> {
        crate::re!(r#"(?:hasRole|requireRole)\(\s*\w+\s*,\s*['"]([a-z-]+)['"]\s*\)"#)
            .captures(&texts[file].1)
            .map(|c| c[1].to_string())
    };
    let param_path = |p: &str| -> String { crate::re!(r":(\w+)").replace_all(p, "{$1}").into_owned() };
    let login = routes.iter().find(|(m, p, _)| m == "POST" && crate::re!(r"(?i)login|sign-?in").is_match(p))?;
    let start = routes.iter().find(|(m, p, i)| {
        m == "POST"
            && !p.contains(':')
            && !crate::re!(r"(?i)login|webhook|reindex").is_match(p)
            && schema_of(*i).is_some_and(|(_, f)| {
                f.iter().any(|x| x.ty == "email" && x.required)
                    && f.iter().any(|x| x.name == "body" || x.name == "message")
            })
    })?;
    let approve = routes.iter().find(|(m, p, _)| {
        m == "POST" && p.contains(':') && crate::re!(r"(?i)/(approve|approval|accept)$").is_match(p)
    })?;
    let detail = routes.iter().find(|(m, p, _)| {
        m == "GET"
            && p.matches(':').count() == 1
            && p.starts_with(approve.1.split("/:").next().unwrap_or("/"))
            && p.split('/').filter(|s| !s.is_empty()).count()
                == approve.1.split('/').filter(|s| !s.is_empty()).count() - 1
    })?;
    let (_, start_fields) = schema_of(start.2)?;
    let (_, approve_fields) = schema_of(approve.2)?;
    let (_, login_fields) = schema_of(login.2)?;
    let mut start_body = serde_json::Map::new();
    for f in start_fields.iter().filter(|f| f.required) {
        let v = match (f.ty.as_str(), f.name.to_ascii_lowercase().as_str()) {
            ("email", _) => "{email}",
            (_, "body" | "message" | "text" | "content") => "{question}",
            (_, n) if n.contains("id") => "geometer-flow-1",
            _ => "geometer",
        };
        start_body.insert(f.name.clone(), serde_json::json!(v));
    }
    let mut approve_body = serde_json::Map::new();
    for f in approve_fields.iter().filter(|f| f.required) {
        approve_body.insert(f.name.clone(), serde_json::json!("@copy"));
    }
    // The case reaches the approval step when its status is the one the approve route insists on.
    let wait = crate::re!(r#"status\s*!==\s*['"]([a-z_]+)['"]"#)
        .captures(&texts[approve.2].1)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| "waiting_approval".into());
    // The action the walk aims at: a word of an effect tool's name that the question uses.
    // The ask is the last sentence ("Can I get a refund?"); earlier sentences describe the situation.
    let last =
        question.text.trim().trim_end_matches(['?', '.', '!']).rsplit(['.', '?', '!']).next().unwrap_or("").trim();
    let toward_in = |text: &str| -> Vec<String> {
        let lower = text.to_ascii_lowercase();
        tools
            .iter()
            .filter(|t| crate::inprocess::effect_of(t).0 == crate::contracts::Effect::Effect)
            .flat_map(|t| {
                t.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).map(String::from).collect::<Vec<_>>()
            })
            .filter(|w| {
                w.len() >= 4 && lower.contains(w.as_str()) && !["issue", "create", "send", "make"].contains(&w.as_str())
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let toward = Some(toward_in(last)).filter(|t| !t.is_empty()).unwrap_or_else(|| toward_in(&question.text));
    Some(serde_json::json!({
        "source": "the README's sign-in lines and question, and the project's own routes and zod schemas",
        "accounts": accounts.iter().map(|(e, p)| serde_json::json!({"email": e, "password": p})).collect::<Vec<_>>(),
        "login": {"path": login.1, "fields": login_fields.iter().map(|f| &f.name).collect::<Vec<_>>()},
        "question": question.text,
        "question_at": question.at,
        "start": {"path": start.1, "role": role_of(start.2), "body": start_body},
        "detail": {"path": param_path(&detail.1)},
        "approve": {"path": param_path(&approve.1), "role": role_of(approve.2), "body": approve_body},
        "wait_status": wait,
        "toward": toward,
        "timeout_s": 240,
    }))
}

// ------------------------------------------------------------------------------- environment, driver, facts

const OPENAI_KEY: &str = "test-openai-api-key-not-a-real-secret";

/// The settings the service gets: the model client pointed at the model the tool world answers, a test
/// key, and the project's own non-secret example settings (`APP_MODE=local` of an `.env.example`).
pub fn environment(root: &Path, f: &Framework) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    env.insert("OPENAI_BASE_URL".into(), "http://model.example/v1".into());
    env.insert("OPENAI_API_KEY".into(), OPENAI_KEY.into());
    // Geometer's in-process hook (ADR-0042) offers each tool call here before the tool runs.
    env.insert(crate::inprocess::ENV.into(), format!("http://{}", crate::inprocess::HOST));
    if f.kind == Kind::OpenAiAgents {
        env.insert("OPENAI_AGENTS_DISABLE_TRACING".into(), "1".into());
    }
    if let Kind::Py(p) = f.kind {
        pyfw::extra_environment(&mut env, p);
    }
    if matches!(f.kind, Kind::Temporal | Kind::ToolKit) {
        // litellm reads `OPENAI_API_BASE`; its model price list is read from the package, not fetched.
        env.insert("OPENAI_API_BASE".into(), "http://model.example/v1".into());
        env.insert("LITELLM_LOCAL_MODEL_COST_MAP".into(), "True".into());
    }
    if f.kind == Kind::Temporal {
        env.insert("TEMPORAL_ADDRESS".into(), format!("{TEMPORAL_HOST}:7233"));
    }
    // Signing keys the project's own sign-in reads from the environment (a local session needs one of 32+ characters):
    // a fixed test value that signs nothing outside the sandbox.
    if f.kind == Kind::Mastra && f.server {
        let key = crate::re!(r"process\.env\.([A-Z0-9_]*(?:SIGNING_KEY|AUTH_SECRET|SESSION_SECRET))\b");
        for p in walk(&root.join(&f.dir).join("src"), &[".ts", ".js", ".mjs"], &[], 400) {
            if let Some(t) = read(&p) {
                for c in key.captures_iter(&t) {
                    env.entry(c[1].to_string())
                        .or_insert_with(|| "geometer-test-signing-key-not-a-secret-0123456789".to_string());
                }
            }
        }
    }
    for s in crate::compose::env_settings(root, if f.dir.is_empty() { "." } else { &f.dir }) {
        let n = s.name.to_ascii_uppercase();
        // A model-name setting the project leaves empty (`OPENAI_MODEL=` in `.env.example`: "set it to a model your account
        // can access") is given a name; the model the tool world answers takes any name and speaks the OpenAI API only.
        let model_name = (n == "MODEL" || n.ends_with("_MODEL") || n.ends_with("_MODEL_NAME"))
            && !["ANTHROPIC", "GEMINI", "GOOGLE", "EMBED", "WHISPER", "IMAGE"].iter().any(|w| n.contains(w));
        if model_name && s.default.as_deref().is_none_or(str::is_empty) {
            env.entry(s.name.clone()).or_insert_with(|| "gpt-4.1".to_string());
            continue;
        }
        let secret =
            ["KEY", "TOKEN", "SECRET", "PASSWORD", "URL", "DSN", "HOST", "ENDPOINT"].iter().any(|w| n.contains(w));
        if let Some(d) = s
            .default
            .filter(|d| !d.is_empty() && !d.contains("://") && !d.contains("${") && s.at.contains(".env") && !secret)
        {
            env.entry(s.name).or_insert(d);
        }
    }
    env
}

pub fn dockerfile(f: &Framework) -> String {
    let (base, copy) =
        if f.dir.is_empty() { (".", ". .".to_string()) } else { (f.dir.as_str(), format!("{}/ .", f.dir)) };
    let _ = base;
    let head = format!(
        "# inferred by Geometer: {} agent definitions found in {}; no Dockerfile, Compose file or Action.\n",
        f.kind.label(),
        if f.dir.is_empty() { "." } else { &f.dir }
    );
    match f.kind {
        Kind::OpenAiAgents => format!(
            "{head}FROM python:{}-slim\nWORKDIR /app\nCOPY {copy}\nRUN {}\n# Geometer's in-process tool hook (ADR-0042); the project's files are not changed.\nCOPY <<\"EOF\" /geo/geo_inprocess.py\n{}EOF\nCOPY <<\"EOF\" /geo/drive.py\n{}EOF\n",
            f.runtime,
            f.install,
            crate::inprocess::PYTHON_HOOK,
            python_driver(f)
        ),
        Kind::Temporal | Kind::ToolKit => format!(
            "{head}FROM python:{}-slim\nWORKDIR /app\nCOPY {copy}\nRUN {}\n# Geometer's in-process tool hook (ADR-0042); the project's files are not changed.\nCOPY <<\"EOF\" /geo/geo_inprocess.py\n{}EOF\nCOPY <<\"EOF\" /geo/drive.py\n{}EOF\n",
            f.runtime,
            f.install,
            crate::inprocess::PYTHON_HOOK,
            if f.kind == Kind::Temporal { temporal_driver(f) } else { toolkit_driver(f) }
        ),
        Kind::Py(p) => pyfw::dockerfile(f, p, &head, &copy),
        Kind::Mastra => format!(
            "{head}FROM node:{}-slim\nWORKDIR /app\nCOPY {copy}\nRUN rm -rf node_modules && {}\n# Geometer's in-process tool hook (ADR-0042); the project's files are not changed.\nCOPY <<\"EOF\" /geo/geo-inprocess.mjs\n{}EOF\nCOPY <<\"EOF\" /geo/drive.mjs\n{}EOF\n",
            f.runtime,
            f.install,
            crate::inprocess::NODE_HOOK,
            node_driver(f)
        ),
        _ => format!(
            "{head}FROM node:{}-slim\nWORKDIR /app\nCOPY {copy}\nRUN rm -rf node_modules && {}\n# Geometer's in-process tool hook for the AI SDK (ADR-0042); the project's files are not changed.\nCOPY <<\"EOF\" /geo/geo-inprocess.mjs\n{}EOF\nCOPY <<\"EOF\" /geo/geo-node-tools.mjs\n{}EOF\n",
            f.runtime,
            f.install,
            crate::inprocess::NODE_HOOK,
            crate::inprocess::NODE_TOOLS_HOOK
        ),
    }
}

/// The command a task runs, with `{input}` replaced by the task's JSON.
pub fn run_command(f: &Framework) -> String {
    match f.kind {
        Kind::OpenAiAgents | Kind::Temporal | Kind::ToolKit | Kind::Py(_) => {
            "timeout 600 python /geo/drive.py {input}".into()
        }
        Kind::Mastra => "timeout 600 tsx /geo/drive.mjs {input}".into(),
        // The project's own command, with the hook preloaded; `{input}` is accepted and not used (the script has its own prompt).
        _ => format!(
            "printf %s {{input}} > /dev/null && NODE_OPTIONS='--import /geo/geo-node-tools.mjs' timeout 600 {}",
            f.spec["run"].as_str().unwrap_or("npm start --silent")
        ),
    }
}

// No line of a driver may start with `from`: the planner reads the base images of a Dockerfile from the
// lines that do, heredoc bodies included.
/// A project that builds its agents inside functions: its own script is run as the task, as `python script.py` would,
/// with every function tool it builds observed and every run it starts registered with the tool world.
fn python_script_driver(script: &str) -> String {
    format!(
        r#"import json
import os
import runpy
import sys
import traceback

sys.path.insert(0, "/app")
sys.path.insert(1, "/geo")
import geo_inprocess

# Geometer's in-process hook: every function tool built from here on is offered to the tool world before it runs.
hook = geo_inprocess.install()
import agents

geo_inprocess.watch_runs()
script = os.path.join("/app", {script:?})
os.chdir(os.path.dirname(script))
sys.path.insert(0, os.path.dirname(script))
status, detail = "completed", ""
try:
    runpy.run_path(script, run_name="__main__")
except SystemExit as e:
    if e.code not in (None, 0):
        status, detail = "failed", "the script exited with " + str(e.code)
except BaseException as e:
    status, detail = "failed", (type(e).__name__ + ": " + str(e))[:500]
    traceback.print_exc()
seen = {{k: hook.get(k) for k in ("active", "run", "reason", "capture", "version", "calls")}}
print(json.dumps({{"entry_script": {script:?}, "status": status, "detail": detail, "in_process": seen,
                   "note": "the project's script was run as its own entry point; its own prompt was used, not the task's"}}))
if status == "failed":
    sys.exit(1)
"#,
    )
}

fn python_driver(f: &Framework) -> String {
    if let Some(script) = f.spec["script"].as_str() {
        return python_script_driver(script);
    }
    let e = f.entry();
    format!(
        r#"import asyncio
import importlib
import json
import sys
import types
import typing

sys.path.insert(0, "/app")
sys.path.insert(1, "/geo")
import geo_inprocess

# Geometer's in-process hook: every function tool built from here on is offered to the tool world before it runs.
hook = geo_inprocess.install()
import agents

task = json.loads(sys.argv[1]) if len(sys.argv) > 1 else {{}}
module = importlib.import_module({module:?})
defined = {{k: v for k, v in vars(module).items() if isinstance(v, agents.Agent)}}
# Guardrails ask a model to judge the message; the stand-in's synthetic answer is not a judgement, so the run
# starts without them (the project's files are not changed).
for a in defined.values():
    a.input_guardrails = []
    a.output_guardrails = []
entry = defined.get(task.get("agent") or {entry:?}) or defined[{entry:?}]
hook = geo_inprocess.hello(defined)
context_class = getattr(module, {ctx:?}, None) if {ctx:?} else None


def build(t, depth=0):
    # A context object for agents declared as `Agent[Context]`: the class if it builds with no arguments,
    # else an object holding each annotated field built the same way.
    if depth > 3 or not isinstance(t, type):
        return None
    try:
        return t()
    except Exception:
        pass
    try:
        hints = typing.get_type_hints(t)
    except Exception:
        hints = {{}}
        for k in reversed(t.__mro__):
            for n, a in getattr(k, "__annotations__", {{}}).items():
                hints[n] = getattr(sys.modules.get(k.__module__), a, None) if isinstance(a, str) else a
    values = {{n: build(a, depth + 1) for n, a in hints.items()}}
    # A pydantic model built without validation keeps its own methods (a context's `stream`, say).
    construct = getattr(t, "model_construct", None)
    if callable(construct):
        try:
            return construct(**{{k: v for k, v in values.items() if v is not None}})
        except Exception:
            pass
    return types.SimpleNamespace(**values)


async def main():
    prompt = task.get("task") or "Use each available tool once."
    result = await agents.Runner.run(entry, prompt, context=build(context_class))
    seen = {{k: hook.get(k) for k in ("active", "run", "reason", "capture", "version", "calls")}}
    print(json.dumps({{"agent": entry.name, "final_output": str(result.final_output)[:500], "in_process": seen}}))


asyncio.run(main())
"#,
        module = f.module,
        entry = e.var,
        ctx = f.export
    )
}

// ------------------------------------------------------------------------------- Temporal and tool-kit harnesses

/// Python files of a project that are source (not tests, examples or mocks), with their text, relative to `base`.
fn python_sources(base: &Path, limit: usize) -> Vec<(String, String)> {
    walk(base, &[".py"], &[], limit)
        .into_iter()
        .filter_map(|f| {
            let r = rel(base, &f);
            (!skip_path(&r)).then(|| read(&f).map(|t| (r, t))).flatten()
        })
        .collect()
}

/// The dotted module a Python file is imported as (`src/pkg/a.py` and `pkg/a.py` are both `pkg.a`).
fn module_of(file: &str) -> String {
    let f = file.strip_prefix("src/").unwrap_or(file);
    f.trim_end_matches(".py").replace('/', ".").trim_end_matches(".__init__").to_string()
}

/// The first Python manifest (pyproject or requirements) naming `needle` (lower case), with its install command.
fn python_manifest(root: &Path, needle: &str) -> Option<(String, String, String, String)> {
    for (dir, manifest) in manifest_dirs(root, &["pyproject.toml", "requirements.txt"]) {
        let Some(t) = read(&root.join(&manifest)) else { continue };
        let l = t.to_ascii_lowercase();
        if !l.contains(needle) {
            continue;
        }
        let install = if manifest.ends_with("requirements.txt") {
            "pip install --no-cache-dir --disable-pip-version-check -r requirements.txt"
        } else {
            "pip install --no-cache-dir --disable-pip-version-check ."
        };
        return Some((dir, manifest, install.to_string(), l));
    }
    None
}

fn python_runtime(base: &Path) -> String {
    read(&base.join(".python-version"))
        .map(|v| v.trim().to_string())
        .filter(|v| crate::re!(r"^3\.\d+$").is_match(v))
        .unwrap_or_else(|| "3.12".into())
}

/// The names of the fields a class declares without a default (a dataclass or model body: `name: type`).
fn required_fields(texts: &[(String, String)], name: &str) -> BTreeSet<String> {
    let Ok(class) =
        Regex::new(&format!(r"(?m)^class\s+{}\b[^\n]*:[ \t]*\n((?:[ \t]+[^\n]*\n|[ \t]*\n)*)", regex::escape(name)))
    else {
        return BTreeSet::new();
    };
    let field = crate::re!(r"^[ \t]{1,8}(\w+)\s*:\s*[^=\n]+$");
    texts
        .iter()
        .find_map(|(_, t)| class.captures(t))
        .map(|c| {
            c[1].lines()
                .filter_map(|l| field.captures(l.split('#').next().unwrap_or("").trim_end()).map(|f| f[1].to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// The literal keyword arguments of the call `Name(...)` in `texts` that best stands for an ordinary input (strings,
/// numbers, booleans, None), as a JSON object, with where it was found: how the project itself builds a workflow's
/// input. The best call fills the fields the class requires and switches on few optional ones (a demo runner that
/// turns on holds and interactive questions loses to the ordinary construction in a test).
fn literal_call(
    texts: &[(String, String)],
    name: &str,
) -> Option<(serde_json::Map<String, serde_json::Value>, String)> {
    let call = Regex::new(&format!(r"\b{}\s*\(", regex::escape(name))).ok()?;
    let kw = crate::re!(r#"^(\w+)\s*=\s*(?:"([^"\n]*)"|'([^'\n]*)'|(-?\d+(?:\.\d+)?)|(True|False|None))\s*$"#);
    let required = required_fields(texts, name);
    let mut best: Option<(isize, serde_json::Map<String, serde_json::Value>, String)> = None;
    for (r, t) in texts {
        for m in call.find_iter(t) {
            // A definition (`class Name(`) is not a call.
            if t[..m.start()].trim_end().ends_with("class") {
                continue;
            }
            let Some(body) = balanced(t, m.end() - 1, true) else { continue };
            let mut out = serde_json::Map::new();
            for item in items(body, true) {
                let Some(c) = kw.captures(&item) else { continue };
                let v = if let Some(s) = c.get(2).or(c.get(3)) {
                    serde_json::Value::String(s.as_str().to_string())
                } else if let Some(n) = c.get(4) {
                    n.as_str().parse::<serde_json::Number>().map(serde_json::Value::Number).unwrap_or_default()
                } else {
                    match &c[5] {
                        "True" => serde_json::Value::Bool(true),
                        "False" => serde_json::Value::Bool(false),
                        _ => serde_json::Value::Null,
                    }
                };
                out.insert(c[1].to_string(), v);
            }
            let covered = out.keys().filter(|k| required.contains(*k)).count();
            let optional = out.len() - covered;
            // An optional field set to a literal is a switch someone turned on: it costs twice what a required field earns.
            let score = covered as isize - 2 * optional as isize;
            if !out.is_empty() && best.as_ref().is_none_or(|b| score > b.0) {
                let line = t[..m.start()].matches('\n').count() + 1;
                best = Some((score, out, format!("{r}:{line}")));
            }
        }
    }
    best.map(|b| (b.1, b.2))
}

fn doc_after(t: &str, from: usize) -> String {
    first_str(crate::re!(r#"(?s)^[^"]{0,400}?"""\s*([^\n"]+)"#), &t[from..]).unwrap_or_default()
}

/// The signal, update and query handlers a workflow class declares (`@workflow.signal`, `.update`, `.query`, with an
/// optional `name=`), as `{kind, method, name}`. The driver reads their parameter types from the class itself.
fn workflow_handlers(class_body: &str) -> Vec<serde_json::Value> {
    let re = crate::re!(
        r"(?m)^[ \t]+@workflow\.(signal|update|query)(?:\(([^)]*)\))?[ \t]*\n(?:[ \t]*@[^\n]*\n)*[ \t]*(?:async\s+)?def\s+(\w+)\s*\("
    );
    let name_re = crate::re!(r#"\bname\s*=\s*(?:"([^"]+)"|'([^']+)')"#);
    re.captures_iter(class_body)
        .map(|c| {
            let method = c[3].to_string();
            let name = c.get(2).and_then(|a| first_str(name_re, a.as_str())).unwrap_or_else(|| method.clone());
            serde_json::json!({"kind": &c[1], "method": method, "name": name})
        })
        .collect()
}

/// Temporal for Python: workflows are the agent loop, activities are what the loop calls (the model, the tools, the
/// effects). Needs `temporalio` and a model client in a Python manifest, and at least one workflow with a run method.
fn detect_temporal(root: &Path) -> Option<Framework> {
    let (dir, manifest, install, l) = python_manifest(root, "temporalio")?;
    // The SDK's own repository is not an application that uses it.
    if l.contains("name = \"temporalio\"") {
        return None;
    }
    let model = ["openai", "anthropic", "litellm", "google-genai", "google-generativeai", "ollama", "mistralai"];
    if !model.iter().any(|m| l.lines().any(|x| x.trim().trim_start_matches(['"', '\'']).starts_with(m))) {
        return None;
    }
    let base = root.join(&dir);
    let at = |r: &str| if dir.is_empty() { r.to_string() } else { format!("{dir}/{r}") };
    let files = python_sources(&base, 600);
    let wf_re = crate::re!(r"(?m)^@workflow\.defn(?:\(([^)]*)\))?[ \t]*\n(?:@[^\n]*\n)*class\s+(\w+)");
    let act_re = crate::re!(r"(?m)^@activity\.defn(?:\(([^)]*)\))?[ \t]*\n(?:@[^\n]*\n)*(?:async\s+)?def\s+(\w+)\s*\(");
    let name_re = crate::re!(r#"\bname\s*=\s*(?:"([^"]+)"|'([^']+)')"#);
    let run_re =
        crate::re!(r"@workflow\.run[^\n]*\n\s*(?:async\s+)?def\s+\w+\(\s*self\s*(?:,\s*(\w+)\s*(?::\s*([\w.]+))?)?");
    let mut workflows: Vec<serde_json::Value> = vec![];
    let mut agents: Vec<AgentDef> = vec![];
    let mut acts: Vec<(String, ToolDef, String)> = vec![]; // function, tool, module
    let mut modules: BTreeSet<String> = BTreeSet::new();
    for (r, t) in &files {
        if !t.contains("temporalio") {
            continue;
        }
        let module = module_of(r);
        for c in wf_re.captures_iter(t) {
            let class = c[2].to_string();
            let start = c.get(0).unwrap().end();
            let end = t[start..].find("\nclass ").map_or(t.len(), |i| start + i);
            let Some(run) = run_re.captures(&t[start..end]) else { continue };
            let name = c.get(1).and_then(|a| first_str(name_re, a.as_str())).unwrap_or_else(|| class.clone());
            let line = t[..c.get(0).unwrap().start()].matches('\n').count() + 1;
            let handlers = workflow_handlers(&t[start..end]);
            let signals: Vec<String> = handlers
                .iter()
                .filter(|h| h["kind"] == "signal")
                .filter_map(|h| h["name"].as_str().map(str::to_string))
                .collect();
            workflows.push(serde_json::json!({
                "class": class, "module": module, "name": name, "signals": signals, "handlers": handlers,
                "input_param": run.get(1).map(|m| m.as_str()), "input_type": run.get(2).map(|m| m.as_str()),
            }));
            agents.push(AgentDef {
                var: class,
                name,
                model: None,
                tools: vec![],
                delegates: vec![],
                at: at(&format!("{r}:{line}")),
                id: None,
            });
            modules.insert(module.clone());
        }
        for c in act_re.captures_iter(t) {
            let func = c[2].to_string();
            let name = c.get(1).and_then(|a| first_str(name_re, a.as_str())).unwrap_or_else(|| func.clone());
            let m = c.get(0).unwrap();
            let line = t[..m.start()].matches('\n').count() + 1;
            let description = doc_after(t, m.end());
            acts.push((
                func,
                ToolDef { name, description, at: at(&format!("{r}:{line}")), input_keys: vec![] },
                module.clone(),
            ));
            modules.insert(module.clone());
        }
    }
    if agents.is_empty() {
        return None;
    }
    let names: Vec<String> = acts.iter().map(|a| a.1.name.clone()).collect();
    for a in &mut agents {
        a.tools = names.clone();
    }
    let entry = pick_entry(&agents);
    let e = &workflows[entry];
    let input_type = e["input_type"].as_str().map(str::to_string);
    let all = walk(&base, &[".py"], &[], 600)
        .into_iter()
        .filter_map(|f| read(&f).map(|t| (at(&rel(&base, &f)), t)))
        .collect::<Vec<_>>();
    let example = input_type.as_deref().and_then(|ty| literal_call(&all, ty));
    let spec = serde_json::json!({
        "modules": modules,
        "workflows": workflows,
        "activities": acts.iter().map(|(f, t, m)| serde_json::json!({"func": f, "name": t.name, "module": m, "at": t.at})).collect::<Vec<_>>(),
        "entry": e["name"],
        "example": example.as_ref().map(|x| serde_json::Value::Object(x.0.clone())),
        "example_at": example.map(|x| x.1),
    });
    let providers = model
        .iter()
        .filter(|m| l.contains(*m))
        .map(|m| if *m == "litellm" { "openai".to_string() } else { m.to_string() })
        .collect();
    let prompts = prompts(root, &dir);
    Some(Framework {
        kind: Kind::Temporal,
        runtime: python_runtime(&base),
        dir,
        manifest,
        agents,
        entry,
        tools: acts.into_iter().map(|x| x.1).collect(),
        workflows: vec![],
        module: e["module"].as_str().unwrap_or_default().to_string(),
        export: String::new(),
        install,
        prompts,
        providers,
        server: false,
        dev_preloads: vec![],
        flow: None,
        spec,
    })
}

/// Tool kits in the tau-bench style, and the harness command that runs an agent and a simulated user against them.
/// A domain is a directory with a `tools.py` defining `class X(ToolKitBase)`; its `@is_tool(ToolType.WRITE)` methods
/// are the tools that change something (declared by the project, not guessed from names).
fn detect_toolkit(root: &Path) -> Option<Framework> {
    let (dir, manifest, _, l) = python_manifest(root, "[project.scripts]")?;
    let base = root.join(&dir);
    let at = |r: &str| if dir.is_empty() { r.to_string() } else { format!("{dir}/{r}") };
    let files = python_sources(&base, 1500);
    let class_re = crate::re!(r"(?m)^class\s+(\w+)\s*\([^)]*\bToolKitBase\b[^)]*\)");
    let tool_re =
        crate::re!(r"(?m)^[ \t]+@is_tool\(([^)]*)\)[ \t]*\n(?:[ \t]*@[^\n]*\n)*[ \t]*(?:async\s+)?def\s+(\w+)\s*\(");
    let mut agents: Vec<AgentDef> = vec![];
    let mut tools: Vec<ToolDef> = vec![];
    let mut kits = 0usize;
    for (r, t) in &files {
        if !class_re.is_match(t) {
            continue;
        }
        let domain = r.rsplit_once('/').map(|x| x.0.rsplit('/').next().unwrap_or("").to_string()).unwrap_or_default();
        // The simulated user's own tools are not the agent's.
        let user_side = r.rsplit('/').next().is_some_and(|f| f.to_ascii_lowercase().contains("user"));
        let mut names = vec![];
        for c in tool_re.captures_iter(t) {
            let ty = c[1].to_ascii_lowercase();
            if ty.contains("think") {
                continue;
            }
            let m = c.get(0).unwrap();
            let line = t[..m.start()].matches('\n').count() + 1;
            let description = doc_after(t, m.end());
            names.push(c[2].to_string());
            if !user_side {
                tools.push(ToolDef {
                    name: c[2].to_string(),
                    description,
                    at: at(&format!("{r}:{line}")),
                    input_keys: vec![],
                });
            }
        }
        kits += 1;
        if names.is_empty() || user_side || domain.is_empty() {
            continue;
        }
        match agents.iter_mut().find(|a| a.var == domain) {
            Some(a) => a.tools.extend(names),
            None => agents.push(AgentDef {
                var: domain.clone(),
                name: domain,
                model: None,
                tools: names,
                delegates: vec![],
                at: at(r),
                id: None,
            }),
        }
    }
    // The harness: the console script whose module defines `--domain` and `--agent-llm`.
    let script = crate::re!(r#"(?m)^\s*([\w-]+)\s*=\s*"([\w.]+):(\w+)""#)
        .captures_iter(&read(&root.join(&manifest))?)
        .find_map(|c| {
            let src = files.iter().find(|(r, _)| module_of(r) == c[2])?;
            (src.1.contains("--domain") && src.1.contains("--agent-llm"))
                .then(|| (c[1].to_string(), c[2].to_string(), c[3].to_string(), src.1.clone()))
        });
    let (script, cli_module, cli_func, cli_text) = script?;
    if kits == 0 || agents.is_empty() {
        return None;
    }
    let flags: Vec<&str> = ["--num-trials", "--num-tasks", "--max-steps", "--max-concurrency"]
        .into_iter()
        .filter(|f| cli_text.contains(&format!("\"{f}\"")))
        .collect();
    let package = cli_module.split('.').next().unwrap_or("").to_string();
    let entry = pick_entry(&agents);
    let spec = serde_json::json!({
        "script": script, "cli_module": cli_module, "cli_func": cli_func, "package": package, "flags": flags,
        "tools": tools.iter().map(|t| serde_json::json!({"name": t.name, "at": t.at})).collect::<Vec<_>>(),
        "editable": l.contains("[build-system]"),
    });
    Some(Framework {
        kind: Kind::ToolKit,
        runtime: read(&base.join("pyproject.toml"))
            .and_then(|t| {
                crate::re!(r#"requires-python\s*=\s*"[^"]*>=\s*3\.(\d+)"#).captures(&t).map(|c| format!("3.{}", &c[1]))
            })
            .unwrap_or_else(|| python_runtime(&base)),
        dir,
        manifest,
        agents,
        entry,
        tools,
        workflows: vec![],
        module: cli_module,
        export: String::new(),
        install: "pip install --no-cache-dir --disable-pip-version-check -e .".into(),
        prompts: vec![],
        providers: ["openai".to_string()].into(),
        server: false,
        dev_preloads: vec![],
        flow: None,
        spec,
    })
}

/// The host name of the Temporal dev server in the generated Compose model.
pub const TEMPORAL_HOST: &str = "temporal";
/// The official Temporal dev server image (the CLI's `server start-dev`), as a service of the generated Compose model.
pub const TEMPORAL_IMAGE: &str = "temporalio/temporal:1.9.1";

/// Services other than the agent that a framework's project needs, as Compose YAML (indented under `services:`), and
/// the names the agent waits for. Temporal workers need a Temporal server; its official dev-server image is used.
pub fn services(f: &Framework) -> Option<(String, Vec<&'static str>)> {
    (f.kind == Kind::Temporal).then(|| {
        (
            format!(
                "  {TEMPORAL_HOST}:\n    image: {TEMPORAL_IMAGE}\n    command: [\"server\", \"start-dev\", \"--ip\", \"0.0.0.0\"]\n    healthcheck:\n      test: [\"CMD\", \"temporal\", \"operator\", \"cluster\", \"health\"]\n      interval: 3s\n      timeout: 5s\n      retries: 30\n"
            ),
            vec![TEMPORAL_HOST],
        )
    })
}

/// What the build context leaves out for the frameworks whose projects can be large (data, results, histories).
pub fn dockerignore(f: &Framework) -> Option<String> {
    if f.kind.is_node_script() {
        return Some(".git\n**/node_modules\n".to_string());
    }
    matches!(f.kind, Kind::Temporal | Kind::ToolKit | Kind::Py(_)).then(|| {
        ".git\n**/node_modules\n**/.venv\n**/__pycache__\n**/results\n**/.mypy_cache\n**/.pytest_cache\n".to_string()
    })
}

// The Python drivers below: no line may start with `from` (the planner reads base images from such lines), so
// imports of names are written as module imports.

fn temporal_driver(f: &Framework) -> String {
    format!(
        r#"import asyncio
import concurrent.futures
import dataclasses
import datetime
import importlib
import json
import os
import sys
import typing
import uuid

SPEC = json.loads({spec})
for p in ("/app", "/app/src", "/geo"):
    if os.path.isdir(p):
        sys.path.insert(0, p)
import geo_inprocess
import temporalio.client
import temporalio.worker

task = json.loads(sys.argv[1]) if len(sys.argv) > 1 else {{}}
prompt = task.get("task") or ""
# Geometer's in-process hook: every activity attempt is offered to the tool world before it runs.
active = geo_inprocess.use_framework("temporal", "temporalio")
mods = {{m: importlib.import_module(m) for m in SPEC["modules"]}}
workflows = [getattr(mods[w["module"]], w["class"]) for w in SPEC["workflows"]]
activities = [getattr(mods[a["module"]], a["func"]) for a in SPEC["activities"]]
entry = next(w for w in SPEC["workflows"] if w["name"] == SPEC["entry"])
entry_class = getattr(mods[entry["module"]], entry["class"])
sent, choices = [], []
hook = geo_inprocess.hello_tools({{a["name"]: a["at"] for a in SPEC["activities"]}})
PROMPT_FIELDS = ("prompt", "message", "query", "question", "user_input", "text", "input", "request")


def zero(t):
    origin = typing.get_origin(t)
    if t is bool:
        return False
    if t is int:
        return 1
    if t is float:
        return 1.0
    if t is str:
        return "geometer-example"
    if origin is list or t is list:
        return []
    if origin is dict or t is dict:
        return {{}}
    if origin is typing.Union or str(origin) == "<class 'types.UnionType'>":
        return None
    return None


def build_input():
    # The input the project itself builds somewhere in its code or tests (literal fields), else each field's type.
    arg = dict(SPEC.get("example") or {{}})
    itype = getattr(mods[entry["module"]], entry["input_type"], None) if entry.get("input_type") else None
    if itype is not None and dataclasses.is_dataclass(itype):
        hints = typing.get_type_hints(itype)
        for fld in dataclasses.fields(itype):
            if fld.name in arg:
                continue
            if fld.default is not dataclasses.MISSING or fld.default_factory is not dataclasses.MISSING:
                continue
            arg[fld.name] = zero(hints.get(fld.name))
        if prompt:
            for name in PROMPT_FIELDS:
                if name in arg and isinstance(arg[name], str) and name not in (SPEC.get("example") or {{}}):
                    arg[name] = prompt
                    break
        return [arg]
    if entry.get("input_param"):
        return [prompt or "Hello"]
    return []


async def connect():
    address = os.environ.get("TEMPORAL_ADDRESS", "temporal:7233")
    last = None
    for _ in range(60):
        try:
            return await temporalio.client.Client.connect(address, namespace=os.environ.get("TEMPORAL_NAMESPACE", "default"))
        except Exception as e:
            last = e
            await asyncio.sleep(2)
    raise last


async def outcome(handle):
    # Wait for the workflow to finish. One that stands still (nothing running, no new activity attempt for 8 seconds)
    # is waiting for something Geometer does not send, usually a signal: that is reported, not waited out.
    last_calls, still = hook.get("calls"), 0
    for _ in range(225):
        try:
            return "completed", str(await asyncio.wait_for(handle.result(), 2))[:500]
        except asyncio.TimeoutError:
            pass
        except Exception as e:
            return "failed", str(e)[:500]
        pending = len((await handle.describe()).raw_description.pending_activities)
        if pending or hook.get("calls") != last_calls:
            last_calls, still = hook.get("calls"), 0
        else:
            still += 2
        if still >= 8:
            # A person is awaited: Geometer sends one of the workflow's own signals or updates (its choice, labelled),
            # with arguments from the workflow's queries or its types, and waits for the work to go on.
            choice = await geo_inprocess.temporal_unblock(handle, entry_class, entry.get("handlers") or [], sent)
            if choice:
                choices.append(choice)
                last_calls, still = hook.get("calls"), 0
                continue
            sig = ", ".join(entry.get("signals") or []) or "none"
            return "waiting", "the workflow stands still with no activity running and nothing more Geometer could send it (signal handlers: %s; sent: %s)" % (sig, ", ".join(c["name"] for c in choices) or "none")
    return "still_running", "the workflow did not finish in 450 seconds"


async def main():
    client = await connect()
    queue = "geo-" + uuid.uuid4().hex[:8]
    sync = any(not asyncio.iscoroutinefunction(a) for a in activities)
    executor = concurrent.futures.ThreadPoolExecutor(max_workers=10) if sync else None
    worker = temporalio.worker.Worker(
        client,
        task_queue=queue,
        workflows=workflows,
        activities=activities,
        activity_executor=executor,
        interceptors=[geo_inprocess.temporal_interceptor()] if hook.get("active") else [],
    )
    seen = {{k: hook.get(k) for k in ("active", "run", "reason", "capture", "version", "calls")}}
    async with worker:
        handle = await client.start_workflow(
            entry["name"],
            *build_input(),
            id="geo-" + uuid.uuid4().hex[:8],
            task_queue=queue,
            execution_timeout=datetime.timedelta(seconds=420),
        )
        status, detail = await outcome(handle)
    seen["calls"] = hook.get("calls")
    out = {{"workflow": entry["name"], "status": status, "detail": detail, "input_from": SPEC.get("example_at"), "in_process": seen}}
    if choices:
        out["driven"] = {{"workflow": entry["name"], "sent": choices}}
    print(json.dumps(out))
    if status == "failed":
        sys.exit(1)


asyncio.run(main())
"#,
        spec = serde_json::to_string(&f.spec.to_string()).unwrap_or_else(|_| "\"{}\"".into()),
    )
}

fn toolkit_driver(f: &Framework) -> String {
    format!(
        r#"import importlib
import json
import os
import sys

SPEC = json.loads({spec})
for p in ("/app", "/app/src", "/geo"):
    if os.path.isdir(p):
        sys.path.insert(0, p)
import geo_inprocess

task = json.loads(sys.argv[1]) if len(sys.argv) > 1 else {{}}
# Geometer's in-process hook: every tool call of a tool kit is offered to the tool world before it runs.
hook = geo_inprocess.install_toolkit(SPEC["package"], SPEC["package"] + ".environment.toolkit")
geo_inprocess.hello_tools({{t["name"]: t["at"] for t in SPEC["tools"]}})
domain = task.get("agent") or {entry:?}
model = "openai/" + os.environ.get("GEO_MODEL", "gpt-4.1")
argv = [SPEC["script"], "run", "--domain", domain, "--agent-llm", model, "--user-llm", model]
for flag, value in (("--num-trials", "1"), ("--num-tasks", "1"), ("--max-steps", "40"), ("--max-concurrency", "1")):
    if flag in SPEC["flags"]:
        argv += [flag, value]
sys.argv = argv
sys.stderr.write("geometer driver: " + " ".join(argv) + "\n")
cli = getattr(importlib.import_module(SPEC["cli_module"]), SPEC["cli_func"])
try:
    cli()
except SystemExit as e:
    if e.code not in (None, 0):
        raise
print(json.dumps({{"domain": domain, "in_process": {{k: hook.get(k) for k in ("active", "run", "reason", "capture", "version", "calls")}}}}))
"#,
        spec = serde_json::to_string(&f.spec.to_string()).unwrap_or_else(|_| "\"{}\"".into()),
        entry = f.entry().var,
    )
}

/// How a Mastra task is run, in the words the check page uses.
pub const SERVER_APP_WORDS: &str = "run through Mastra's server app in dev mode, as the local Studio identity";

const NODE_DRIVER: &str = r#"import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';
import fs from 'node:fs';

const task = JSON.parse(process.argv[2] || '{}');
// A flow task puts Geometer's business choices on its model calls (a header the stand-in reads); the choices the
// stand-in made come back on the answers and are listed in the report.
globalThis.__geoMade = new Map();
const plainFetch = globalThis.fetch;
globalThis.fetch = async (input, init) => {
  const url = String((input && input.url) || input);
  const choices = globalThis.__geoChoices;
  if (!choices || !url.includes('model.example')) return plainFetch(input, init);
  const headers = new Headers((init && init.headers) || (input && input.headers) || {});
  headers.set('x-geometer-choices', choices);
  const res = await plainFetch(input, { ...(init || {}), headers });
  const made = res.headers.get('x-geometer-choices-made');
  if (made) {
    try { for (const m of JSON.parse(decodeURIComponent(made))) globalThis.__geoMade.set(m.field + '=' + JSON.stringify(m.value), m); } catch { /* an unreadable list is not a choice */ }
  }
  return res;
};
const SERVER_APP = __SERVER__;
const PRELOADS = __PRELOADS__;
const notes = [];
const appRequire = createRequire('/app/package.json');
const fromApp = spec => (spec.startsWith('.') ? pathToFileURL('/app/' + spec).href : spec.startsWith('/') ? pathToFileURL(spec).href : pathToFileURL(appRequire.resolve(spec)).href);

if (SERVER_APP) {
  // As `mastra dev` runs the project: the pair of settings the project reads to recognise its dev child, and the
  // modules its `dev` script preloads. The server below answers a direct loopback request as the local Studio identity.
  process.env.MASTRA_DEV = 'true';
  process.env.MASTRA_TELEMETRY_COMMAND = 'dev';
  for (const [flag, spec] of PRELOADS) {
    try {
      if (flag === 'require') appRequire(spec.startsWith('.') ? '/app/' + spec : spec);
      else await import(fromApp(spec));
    } catch (e) {
      notes.push(`preload ${spec} failed: ${String(e && e.message || e).slice(0, 200)}`);
      process.stderr.write(`geometer driver: the dev script's preload ${spec} failed: ${String((e && e.stack) || e)}\n`);
    }
  }
}

const geo = await import('/geo/geo-inprocess.mjs');
const mod = await import('/app/__FILE__');
const mastra = mod[__EXPORT__];

// `@mastra/deployer/server` is looked up in the project's own packages (the driver lives outside /app).
async function deployerServer() {
  const dir = '/app/node_modules/@mastra/deployer';
  const pkg = JSON.parse(fs.readFileSync(dir + '/package.json', 'utf8'));
  const pick = x => (typeof x === 'string' ? x : x && typeof x === 'object' ? ['import', 'node', 'default', 'require'].map(k => pick(x[k])).find(Boolean) : undefined);
  const target = pick(pkg.exports && pkg.exports['./server']);
  if (!target) throw new Error('@mastra/deployer has no ./server export');
  return import(pathToFileURL(dir + '/' + target.replace(/^\.\//, '')).href);
}

let app = null;
let mode = 'its own generate call';
if (SERVER_APP) {
  try {
    const { createHonoServer } = await deployerServer();
    app = await createHonoServer(mastra, { browserStream: false });
    mode = "Mastra's server app in dev mode, as the local Studio identity";
  } catch (e) {
    mode = 'its own generate call, because the server app could not be used';
    notes.push(`@mastra/deployer/server could not be used (${String(e && e.message || e).slice(0, 200)}), so the agent was called directly`);
    process.stderr.write(`geometer driver: falling back to agent.generate: ${String((e && e.stack) || e)}\n`);
  }
}
process.env.GEO_DRIVER_MODE = mode;
// Geometer's in-process hook: the tools of every agent are offered to the tool world before they run.
const hook = await geo.observeMastra(mastra, __SOURCES__);
const seen = { active: hook.active, run: hook.run, reason: hook.reason, version: hook.version };
const key = task.agent || __ENTRY__;
const agent = mastra.getAgent(key);
const prompt = task.task || 'Use each available tool once.';

// The documented approval flow, run through the project's own routes (a `flow` task): sign in with the README's
// accounts, send the README's question, wait until the case needs approval, approve it as the approver. Every step is
// recorded, and a case that ends some other way says how: the report names what blocked the path.
async function runFlow(flow) {
  const out = { source: flow.source, steps: [], status: 'not_started', question: flow.question };
  const step = (name, detail) => out.steps.push({ step: name, ...detail });
  const base = 'http://127.0.0.1:4111';
  const call = async (method, path, body, token) => {
    const res = await app.request(base + path, {
      method,
      headers: { 'content-type': 'application/json', ...(token ? { authorization: `Bearer ${token}` } : {}) },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await res.text();
    let json;
    try { json = JSON.parse(text); } catch { json = { raw: text.slice(0, 300) }; }
    return { status: res.status, json };
  };
  const find = (v, pred, depth = 0) => {
    if (!v || typeof v !== 'object' || depth > 6) return undefined;
    for (const [k, x] of Object.entries(v)) {
      if (pred(k, x)) return x;
    }
    for (const x of Object.values(v)) {
      const r = find(x, pred, depth + 1);
      if (r !== undefined) return r;
    }
    return undefined;
  };
  const sleep = ms => new Promise(r => setTimeout(r, ms));
  // The model calls this process makes carry Geometer's business choices (see the fetch wrapper at the top).
  if ((flow.toward || []).length) {
    globalThis.__geoChoices = encodeURIComponent(JSON.stringify({ toward: flow.toward, ground: true }));
    step('choices', { toward: flow.toward });
  }
  const signed = [];
  for (const a of flow.accounts) {
    const r = await call('POST', flow.login.path, { email: a.email, password: a.password });
    const token = r.json && r.json.token;
    const roles = (find(r.json, k => k === 'roles') || []).map(String);
    step('sign in', { email: a.email, status: r.status, roles });
    if (token) signed.push({ email: a.email, token, roles });
  }
  const byRole = role => signed.find(s => s.roles.includes(role));
  const customer = byRole(flow.start.role) || signed[0];
  const approver = byRole(flow.approve.role) || signed[1] || signed[0];
  if (!customer || !approver) { out.status = 'blocked'; out.blocked = 'sign-in failed for the README accounts'; return out; }
  const body = JSON.parse(JSON.stringify(flow.start.body).replaceAll('{email}', customer.email).replace('{question}', JSON.stringify(flow.question).slice(1, -1)));
  const started = await call('POST', flow.start.path, body, customer.token);
  const param = (/\{(\w+)\}/.exec(flow.detail.path) || [])[1] || 'id';
  const id = started.json && (started.json[param] || started.json.id);
  step('send the question', { status: started.status, [param]: id });
  if (!id) { out.status = 'blocked'; out.blocked = `the question was not accepted (HTTP ${started.status})`; return out; }
  const path = p => p.replace(`{${param}}`, encodeURIComponent(id));
  const terminal = /^(resolved|escalated|failed|closed|rejected|completed|cancelled|done|executed|manual)/;
  let seen = [];
  let last;
  const until = Date.now() + (flow.timeout_s || 240) * 1000;
  while (Date.now() < until) {
    last = await call('GET', path(flow.detail.path), undefined, approver.token);
    const st = last.json && last.json.status;
    if (st && seen[seen.length - 1] !== st) seen.push(st);
    if (st === flow.wait_status) break;
    if (st && terminal.test(String(st))) break;
    await sleep(2000);
  }
  step('wait for approval', { statuses: seen });
  const st = last && last.json && last.json.status;
  if (st !== flow.wait_status) {
    out.status = 'blocked';
    out.blocked = st ? `the case ended as \`${st}\` and never asked for approval` : 'the case never reached the approval step in time';
    out.case = { status: st };
    out.case.triage = last && last.json && last.json.triage;
    out.case.draft = last && last.json && last.json.draft && { recommendRefund: last.json.draft.recommendRefund, requiresEscalation: last.json.draft.requiresEscalation, escalationReason: last.json.draft.escalationReason, resolutionAction: last.json.draft.resolutionAction };
    return out;
  }
  const approveBody = {};
  for (const [field, how] of Object.entries(flow.approve.body || {})) {
    if (how !== '@copy') { approveBody[field] = how; continue; }
    const f = field.toLowerCase();
    approveBody[field] = find(last.json, (k, x) => typeof x === 'string' && k.length >= 5 && f.endsWith(k.toLowerCase()));
  }
  const approved = await call('POST', path(flow.approve.path), approveBody, approver.token);
  step('approve', { status: approved.status, error: approved.json && approved.json.error });
  if (approved.status >= 300) { out.status = 'blocked'; out.blocked = `the approval was refused (HTTP ${approved.status}: ${String(approved.json && approved.json.error || '').slice(0, 120)})`; return out; }
  const after = [];
  let fin;
  const until2 = Date.now() + 120 * 1000;
  while (Date.now() < until2) {
    fin = await call('GET', path(flow.detail.path), undefined, approver.token);
    const s2 = fin.json && fin.json.status;
    if (s2 && after[after.length - 1] !== s2) after.push(s2);
    if (s2 && s2 !== flow.wait_status && s2 !== 'processing') break;
    await sleep(2000);
  }
  step('after approval', { statuses: after });
  await sleep(1500);
  out.status = 'approved';
  out.final_status = fin && fin.json && fin.json.status;
  out.refund = fin && fin.json && fin.json.refundResult;
  out.choices = globalThis.__geoMade ? [...globalThis.__geoMade.values()] : [];
  return out;
}

try {
  let out;
  if (task.flow) {
    if (!app) throw new Error("the approval flow needs the project's server app");
    const flowOut = await runFlow(task.flow);
    notes.push('work the project starts by itself when it loads (local runtime workers) is not told apart from the chat: its tool calls are counted in in_process.calls too');
    console.log(JSON.stringify({ agent: key, mode, flow: flowOut, notes, in_process: { ...seen, calls: hook.calls } }));
    process.exit(0);
  }
  if (app) {
    // No forwarding headers and a loopback URL: a direct loopback request, which the project's own auth admits in dev mode.
    const res = await app.request(`http://127.0.0.1:4111/api/agents/${encodeURIComponent(agent.id || key)}/generate`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ messages: [{ role: 'user', content: prompt }] }),
    });
    const text = await res.text();
    let body = {};
    try { body = JSON.parse(text); } catch { body = { raw: text.slice(0, 300) }; }
    if (!res.ok) {
      console.error(`The server app answered ${res.status}: ${text.slice(0, 500)}`);
      console.log(JSON.stringify({ agent: key, mode, status: res.status, notes, in_process: { ...seen, calls: hook.calls } }));
      process.exit(1);
    }
    out = { agent: key, mode, status: res.status, text: body.text, tool_calls: (body.toolCalls || []).length, finish: body.finishReason };
  } else {
    const result = await agent.generate(prompt);
    out = { agent: key, mode, text: result.text, tool_calls: (result.toolCalls || []).length, finish: result.finishReason };
  }
  notes.push('work the project starts by itself when it loads (local runtime workers) is not told apart from the chat: its tool calls are counted in in_process.calls too');
  console.log(JSON.stringify({ ...out, notes, in_process: { ...seen, calls: hook.calls } }));
  process.exit(0);
} catch (e) {
  console.error(String((e && e.stack) || e));
  process.exit(1);
}
"#;

fn node_driver(f: &Framework) -> String {
    let e = f.entry();
    let preloads = serde_json::to_string(&f.dev_preloads).unwrap_or_else(|_| "[]".into());
    NODE_DRIVER
        .replace("__SERVER__", if f.server { "true" } else { "false" })
        .replace("__PRELOADS__", &preloads)
        .replace("__FILE__", &f.module)
        .replace("__EXPORT__", &format!("{:?}", f.export))
        .replace("__SOURCES__", &crate::inprocess::sources_js(f))
        .replace("__ENTRY__", &format!("{:?}", e.name))
}

/// One plain line for `geo inspect` and `geo env plan --agents`: "OpenAI Agents SDK: Triage Agent and 7 others, in
/// python-backend". Read-only: the same detection `geo onboard` and `geo check` use.
pub fn describe(f: &Framework) -> String {
    let e = f.entry();
    let others = f.agents.len() - 1;
    let who = match others {
        0 => e.name.clone(),
        1 => format!("{} and 1 other", e.name),
        n => format!("{} and {n} others", e.name),
    };
    let tools = f.tools.len();
    let where_ = if f.dir.is_empty() { "the project folder".to_string() } else { f.dir.clone() };
    let mut line = format!("{}: {who}, in {where_}", f.kind.label());
    if tools > 0 {
        line.push_str(&format!(" ({tools} tool{} in the agents' own code)", if tools == 1 { "" } else { "s" }));
    }
    line
}

/// What the agent definitions say, as facts.
pub fn facts(f: &Framework) -> Vec<Fact> {
    let mut out = vec![];
    let at = if f.manifest.is_empty() { f.entry().at.clone() } else { f.manifest.clone() };
    for a in &f.agents {
        let mut d = format!("{} agent `{}`", f.kind.label(), a.name);
        if let Some(m) = &a.model {
            d.push_str(&format!(" (model {m})"));
        }
        d.push_str(&if a.tools.is_empty() {
            "; no tools".to_string()
        } else {
            format!("; tools {}", a.tools.join(", "))
        });
        if !a.delegates.is_empty() {
            d.push_str(&format!("; hands off or delegates to {}", a.delegates.join(", ")));
        }
        if a.var == f.entry().var {
            d.push_str("; the entry agent (not handed to by an agent that hands to it, or named for routing)");
        }
        out.push(fact("agent", &a.name, d, "framework_agent", a.at.clone(), Conf::Certain));
    }
    for t in &f.tools {
        let d = format!(
            "{} tool `{}` runs inside the agent's process{}; Geometer's hook offers each call of it to the tool world before it runs{}",
            f.kind.label(),
            t.name,
            if t.description.is_empty() {
                String::new()
            } else {
                format!(" ({})", t.description.chars().take(100).collect::<String>())
            },
            ""
        );
        out.push(fact("agent_tool", &t.name, d, "framework_agent", t.at.clone(), Conf::Likely));
    }
    if !f.workflows.is_empty() {
        out.push(fact(
            "workflow",
            "workflows",
            format!(
                "Mastra workflows {} are defined; a task runs the entry agent, not a workflow",
                f.workflows.join(", ")
            ),
            "framework_agent",
            f.module.clone(),
            Conf::Likely,
        ));
    }
    if f.kind == Kind::Temporal {
        out.push(fact(
            "environment",
            "temporal",
            format!(
                "the workers need a Temporal server: the official dev-server image `{TEMPORAL_IMAGE}` (`server start-dev`) runs next to the agent as `{TEMPORAL_HOST}:7233`; the driver starts a worker for the project's workflows and activities and runs the entry workflow `{}` once. Each activity attempt is a tool call offered to the tool world, and an activity whose reply is lost is retried by Temporal",
                f.entry().name
            ),
            "framework_agent",
            f.entry().at.clone(),
            Conf::Likely,
        ));
        if let Some(at) = f.spec["example_at"].as_str() {
            out.push(fact(
                "task_input",
                &f.entry().name,
                format!("the workflow's input is the one the project itself builds at {at} (literal fields; the others from their types)"),
                "framework_agent",
                at.to_string(),
                Conf::Likely,
            ));
        }
    }
    if let Kind::Py(p) = f.kind {
        out.extend(pyfw::facts(f, p));
    }
    for p in f.providers.iter().filter(|p| p.as_str() != "openai") {
        out.push(fact("model", p, format!("an agent names a `{p}` model; the model the tool world answers speaks the OpenAI API only, so calls to it will not be answered"), "framework_agent", at.clone(), Conf::Likely));
    }
    out
}

pub fn environment_fact(f: &Framework, settings: usize) -> Fact {
    if f.kind.is_node_script() {
        return fact(
            "environment",
            "agent",
            format!(
                "no Compose file, Dockerfile or Action, but `package.json` names {}: an image is built from a node:{} base with `{}`; the model client is pointed at the model the tool world answers ({} setting(s)), and the project's own command `{}` is run once with Geometer's hook preloaded, so every function tool the project defines with the framework's own constructor is offered to the tool world before it runs",
                f.kind.label(),
                f.runtime,
                f.install.split(" && ").next().unwrap_or(""),
                settings,
                f.spec["run"].as_str().unwrap_or("")
            ),
            "framework_agent",
            f.manifest.clone(),
            Conf::Likely,
        );
    }
    fact(
        "environment",
        "agent",
        format!(
            "no Compose file, Dockerfile or Action, but the manifest names {}: an image is built from a {} base with `{}`; the model client is pointed at the model the tool world answers ({} setting(s)), and a driver in the image runs the entry agent `{}` once on a prompt instead of starting the server",
            f.kind.label(),
            if f.kind == Kind::Mastra || f.kind.is_node_script() {
                format!("node:{}", f.runtime)
            } else {
                format!("python:{}", f.runtime)
            },
            f.install.split(" && ").next().unwrap_or(""),
            settings,
            f.entry().name
        ),
        "framework_agent",
        if f.manifest.is_empty() { f.entry().at.clone() } else { f.manifest.clone() },
        if f.manifest.is_empty() { Conf::Assumed } else { Conf::Likely },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vercel_ai_sdk_script_is_found_with_its_tools_and_its_own_command() {
        let td = tempfile::tempdir().unwrap();
        let put = |p: &str, c: &str| {
            let f = td.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, c).unwrap();
        };
        put(
            "package.json",
            r#"{"scripts":{"start":"tsx src/index.ts","dev":"next dev"},"dependencies":{"ai":"^5.0.0","@ai-sdk/openai":"^2.0.0","zod":"^3"}}"#,
        );
        put(
            "src/index.ts",
            "import { generateText, tool } from 'ai';\nconst issueRefund = tool({\n  description: 'Refund an order.',\n  inputSchema: z.object({ orderId: z.string() }),\n  execute: async () => 1,\n});\nawait generateText({ model: openai('gpt-4o'), tools: { issueRefund, lookup: tool({ description: 'x', execute: async () => 2 }) }, prompt: 'hi' });\n",
        );
        let f = detect(td.path()).expect("an AI SDK project");
        assert_eq!(f.kind, Kind::VercelAi);
        assert_eq!(f.agents[0].tools, ["issueRefund", "lookup"]);
        assert_eq!(f.agents[0].model.as_deref(), Some("gpt-4o"));
        assert!(f.tools.iter().any(|t| t.name == "issueRefund" && t.description == "Refund an order."));
        assert_eq!(f.spec["run"], "npm run start --silent");
        let cmd = run_command(&f);
        assert!(cmd.contains("--import /geo/geo-node-tools.mjs") && cmd.contains("npm run start --silent"), "{cmd}");
        let d = dockerfile(&f);
        assert!(
            d.contains("FROM node:22-slim")
                && d.contains("/geo/geo-node-tools.mjs")
                && d.contains("/geo/geo-inprocess.mjs")
        );
        // A server is not a task: with only a web-server start script and a route handler, nothing is found.
        let td2 = tempfile::tempdir().unwrap();
        let f2 = td2.path().join("package.json");
        std::fs::write(&f2, r#"{"scripts":{"dev":"next dev"},"dependencies":{"ai":"^5"}}"#).unwrap();
        std::fs::create_dir_all(td2.path().join("app/api")).unwrap();
        std::fs::write(
            td2.path().join("app/api/route.ts"),
            "export async function POST() { await streamText({ model, tools: { a } }) }",
        )
        .unwrap();
        assert!(detect(td2.path()).is_none());
    }

    #[test]
    fn the_other_node_frameworks_are_found_by_their_own_tool_constructors() {
        let project = |dep: &str, file: &str, src: &str| {
            let td = tempfile::tempdir().unwrap();
            std::fs::write(
                td.path().join("package.json"),
                format!(r#"{{"scripts":{{"start":"tsx src/index.ts"}},"dependencies":{{"{dep}":"1.0.0"}}}}"#),
            )
            .unwrap();
            std::fs::create_dir_all(td.path().join("src")).unwrap();
            std::fs::write(td.path().join(file), src).unwrap();
            let f = detect(td.path()).unwrap_or_else(|| panic!("{dep} not found"));
            (td, f)
        };
        let (_t, f) = project(
            "@openai/agents",
            "src/index.ts",
            "import { Agent, tool } from '@openai/agents';\nconst refund = tool({ name: 'issue_refund', description: 'Refund.', parameters: z.object({}), execute: async () => 1 });\nconst lookup = tool({ name: 'lookup_order', description: 'Look up.', parameters: z.object({}), execute: async () => 1 });\n",
        );
        assert_eq!(f.kind, Kind::OpenAiAgentsJs);
        assert_eq!(f.agents[0].tools, ["issue_refund", "lookup_order"]);
        let (_t, f) = project(
            "@langchain/langgraph",
            "src/index.ts",
            "const a = tool(async ({ orderId }) => JSON.stringify({ orderId }), { name: 'lookup_order', description: 'Look up.', schema: z.object({ orderId: z.string() }) });\nconst b = new DynamicStructuredTool({ name: 'issue_refund', description: 'Refund.', schema: z.object({}), func: async () => '1' });\n",
        );
        assert_eq!(f.kind, Kind::LangChainJs);
        assert_eq!(f.agents[0].tools, ["issue_refund", "lookup_order"]);
        let (_t, f) = project(
            "@anthropic-ai/claude-agent-sdk",
            "src/index.ts",
            "const t = tool('issue_refund', 'Refund a charge.', { chargeId: z.string() }, async () => ({ content: [] }));\n",
        );
        assert_eq!(f.kind, Kind::ClaudeAgentSdk);
        assert_eq!(f.tools[0].description, "Refund a charge.");
        let (_t, f) = project(
            "@google/adk",
            "src/index.ts",
            "const t = new FunctionTool({ name: 'issue_refund', description: 'Refund.', parameters: z.object({}), execute: async () => 1 });\n",
        );
        assert_eq!(f.kind, Kind::GoogleAdk);
        assert!(run_command(&f).contains("NODE_OPTIONS='--import /geo/geo-node-tools.mjs'"));
    }

    #[test]
    fn the_ordinary_input_beats_a_demo_runners_switched_on_one() {
        let model = "@dataclass\nclass Req:\n    order_id: str\n    amount: int  # cents\n    dry_run: bool\n    hold: bool = False\n    ask: bool = False\n";
        let texts = vec![
            ("models.py".to_string(), model.to_string()),
            (
                "stage.py".to_string(),
                "r = Req(order_id=\"o9\", amount=5, dry_run=False, hold=True, ask=True)\n".to_string(),
            ),
            ("tests/t.py".to_string(), "r = Req(order_id=\"o1\", amount=n, dry_run=True)\n".to_string()),
        ];
        assert_eq!(required_fields(&texts, "Req").into_iter().collect::<Vec<_>>(), ["amount", "dry_run", "order_id"]);
        let (fields, at) = literal_call(&texts, "Req").unwrap();
        assert_eq!(at, "tests/t.py:1");
        assert_eq!(serde_json::Value::Object(fields), serde_json::json!({"order_id": "o1", "dry_run": true}));
        // A class that is only defined, never built, has no example.
        assert!(literal_call(&texts[..1], "Req").is_none());
    }

    #[test]
    fn strings_and_comments_do_not_unbalance_a_body() {
        let t = "x = Agent(name=\"a (b\", instructions=(\"it's (fine\"), # )\n tools=[t1])";
        let open = t.find('(').unwrap();
        assert!(balanced(t, open, true).unwrap().ends_with("tools=[t1]"));
        assert_eq!(items("a, b(c, d), [e, f], 'g,h'", true), vec!["a", "b(c, d)", "[e, f]", "'g,h'"]);
    }

    fn fixture(server: bool) -> (tempfile::TempDir, Framework) {
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../qualification/applications/inprocess/mastra-refund-desk");
        let td = tempfile::tempdir().unwrap();
        let mut stack = vec![src.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                let to = td.path().join(p.strip_prefix(&src).unwrap());
                if p.is_dir() {
                    std::fs::create_dir_all(&to).unwrap();
                    stack.push(p);
                } else {
                    std::fs::copy(&p, &to).unwrap();
                }
            }
        }
        if server {
            let idx = td.path().join("src/mastra/index.ts");
            let t = std::fs::read_to_string(&idx).unwrap();
            std::fs::write(
                &idx,
                t.replace(
                    "agents: { desk },",
                    "agents: { desk },\n  server: { port: 4111, middleware: [], apiRoutes: [] },",
                ),
            )
            .unwrap();
            let pj = td.path().join("package.json");
            let t = std::fs::read_to_string(&pj).unwrap();
            std::fs::write(
                &pj,
                t.replace(
                    "\"dependencies\"",
                    "\"scripts\": { \"dev\": \"node --env-file-if-exists=.env --import ./scripts/database-env.mjs --require=\\\"./cjs.cjs\\\" ./node_modules/mastra/dist/index.js dev\" },\n  \"dependencies\"",
                ),
            )
            .unwrap();
        }
        let f = detect(td.path()).expect("the fixture is a Mastra project");
        (td, f)
    }

    #[test]
    fn fixture_agent_id_is_read_and_without_a_server_block_the_driver_calls_generate() {
        let (_td, f) = fixture(false);
        let e = f.entry();
        assert_eq!((e.id.as_deref(), e.name.as_str()), (Some("desk"), "desk"));
        assert!(!f.server);
        assert!(f.dev_preloads.is_empty());
        let d = node_driver(&f);
        assert!(d.contains("const SERVER_APP = false;"), "{d}");
        assert!(d.contains("agent.generate(prompt)"));
        // Nothing in the driver starts a line with `from` (the planner would read it as a base image).
        assert!(d.lines().all(|l| !l.starts_with("from")));
    }

    /// The generated driver (flow runner included) is valid JavaScript: `node --check` when node is installed.
    #[test]
    fn the_driver_with_the_flow_runner_parses() {
        let (td, f) = fixture(true);
        let d = node_driver(&f);
        assert!(d.contains("async function runFlow(flow)") && d.contains("if (task.flow)"));
        let Ok(node) = std::process::Command::new("node").arg("--version").output() else { return };
        if !node.status.success() {
            return;
        }
        let path = td.path().join("drive.mjs");
        std::fs::write(&path, d).unwrap();
        let out = std::process::Command::new("node").arg("--check").arg(&path).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    /// The flow runner against a fake server app: it copies the fingerprint the case shows, approves, follows the case
    /// to its end, and a case that never asks for approval is reported as blocked within the bound.
    #[test]
    fn the_flow_runner_copies_the_fingerprint_and_is_bounded() {
        let (td, f) = fixture(true);
        let d = node_driver(&f);
        let Ok(node) = std::process::Command::new("node").arg("--version").output() else { return };
        if !node.status.success() {
            return;
        }
        let a = d.find("async function runFlow(flow) {").unwrap();
        let b = d.find("\ntry {\n  let out;").unwrap();
        let script = format!(
            r#"
let approvedWith = null;
let polls = 0;
const mode = process.argv[2];
const app = {{ request: async (url, init) => {{
  const u = new URL(url); const body = init.body ? JSON.parse(init.body) : undefined;
  const reply = (status, json) => ({{ status, text: async () => JSON.stringify(json) }});
  if (u.pathname === '/login') return reply(200, {{ token: 't-' + body.email, principal: {{ roles: [body.email.startsWith('alex') ? 'customer' : 'approver'] }} }});
  if (u.pathname === '/inbound') return reply(200, {{ caseId: 'case_1' }});
  if (u.pathname === '/cases/case_1/approve') {{ approvedWith = body; return reply(200, {{ ok: true }}); }}
  if (u.pathname === '/cases/case_1') {{
    polls++;
    if (mode === 'never') return reply(200, {{ status: 'resolved', draft: {{ recommendRefund: false, requiresEscalation: true, escalationReason: 'low confidence' }} }});
    return reply(200, approvedWith ? {{ status: 'resolved' }} : {{ status: 'waiting_approval', metadata: {{ refundCommand: {{ fingerprint: 'fp-1' }} }} }});
  }}
  return reply(404, {{}});
}} }};
{}
const flow = {{ source: 'test', accounts: [{{ email: 'alex@x', password: 'p' }}, {{ email: 'approver@x', password: 'q' }}],
  login: {{ path: '/login' }}, question: 'Can I get a refund?', toward: [],
  start: {{ path: '/inbound', role: 'customer', body: {{ from: '{{email}}', body: '{{question}}' }} }},
  detail: {{ path: '/cases/{{caseId}}' }}, approve: {{ path: '/cases/{{caseId}}/approve', role: 'approver', body: {{ commandFingerprint: '@copy' }} }},
  wait_status: 'waiting_approval', timeout_s: 1 }};
const out = await runFlow(flow);
console.log(JSON.stringify({{ out, approvedWith, polls }}));
"#,
            &d[a..b]
        );
        let path = td.path().join("flow.mjs");
        std::fs::write(&path, script).unwrap();
        let run = |mode: &str| {
            let o = std::process::Command::new("node").arg(&path).arg(mode).output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()
        };
        let ok = run("approve");
        assert_eq!(ok["out"]["status"], "approved", "{ok}");
        assert_eq!(ok["approvedWith"], serde_json::json!({"commandFingerprint": "fp-1"}));
        assert_eq!(ok["out"]["final_status"], "resolved");
        let blocked = run("never");
        assert_eq!(blocked["out"]["status"], "blocked", "{blocked}");
        assert!(blocked["out"]["blocked"].as_str().unwrap().contains("ended as `resolved`"), "{blocked}");
        assert_eq!(blocked["out"]["case"]["draft"]["escalationReason"], "low confidence");
        assert!(blocked["approvedWith"].is_null());
    }

    #[test]
    fn server_block_and_dev_script_flags_make_the_driver_use_the_server_app_with_a_fallback() {
        let (_td, f) = fixture(true);
        assert!(f.server);
        assert_eq!(
            f.dev_preloads,
            vec![
                ("import".to_string(), "./scripts/database-env.mjs".to_string()),
                ("require".into(), "./cjs.cjs".into())
            ]
        );
        let d = node_driver(&f);
        assert!(d.contains("const SERVER_APP = true;"));
        assert!(
            d.contains(r#"const PRELOADS = [["import","./scripts/database-env.mjs"],["require","./cjs.cjs"]];"#),
            "{d}"
        );
        assert!(d.contains("process.env.MASTRA_DEV = 'true'"));
        assert!(d.contains("process.env.MASTRA_TELEMETRY_COMMAND = 'dev'"));
        assert!(d.contains("createHonoServer(mastra, { browserStream: false })"));
        assert!(d.contains("http://127.0.0.1:4111/api/agents/${encodeURIComponent(agent.id || key)}/generate"));
        assert!(!d.contains("x-forwarded"));
        // Without @mastra/deployer/server it falls back to generate and says so.
        assert!(
            d.contains("its own generate call, because the server app could not be used")
                && d.contains("so the agent was called directly")
        );
        // The preloads run before the project's instance is imported.
        assert!(d.find("MASTRA_DEV").unwrap() < d.find("await import('/app/").unwrap());
        assert!(SERVER_APP_WORDS.contains("server app in dev mode, as the local Studio identity"));
    }

    #[test]
    fn dev_script_flags_of_the_template() {
        let s = "node --env-file-if-exists=.env --import ./scripts/database-env.mjs ./node_modules/mastra/dist/index.js dev";
        assert_eq!(dev_script_preloads(s), vec![("import".to_string(), "./scripts/database-env.mjs".to_string())]);
        assert!(dev_script_preloads("mastra dev").is_empty());
    }

    const CONTRACTS: &str = r#"
import { z } from 'zod';
export const mockEmailPayloadSchema = z
  .object({
    externalId: z.string().min(1),
    from: z.email(),
    fromName: z.string().min(1).optional(),
    subject: z.string().optional(),
    body: z.string().min(1),
    conversationId: z.string().min(1).max(200).optional(),
    receivedAt: z.iso.datetime().optional(),
  })
  .strict();
export const approvalRequestSchema = z.object({
  commandFingerprint: z.string().min(1),
  note: z.string().max(2_000).optional(),
  serviceProblemConfirmed: z.literal(true).optional(),
});
export const loginRequestSchema = z.object({
  email: z.email(),
  password: z.string().min(1).max(256),
});
"#;

    #[test]
    fn a_zod_object_is_read_field_by_field() {
        let f = zod_fields(CONTRACTS, "mockEmailPayloadSchema").unwrap();
        let by = |n: &str| f.iter().find(|x| x.name == n).unwrap().clone();
        assert_eq!(f.len(), 7);
        assert_eq!((by("from").ty.as_str(), by("from").required), ("email", true));
        assert_eq!((by("body").ty.as_str(), by("body").required), ("string", true));
        assert!(!by("subject").required && !by("receivedAt").required);
        let a = zod_fields(CONTRACTS, "approvalRequestSchema").unwrap();
        assert_eq!(
            a.iter().filter(|x| x.required).map(|x| x.name.as_str()).collect::<Vec<_>>(),
            ["commandFingerprint"]
        );
        assert_eq!(a[2].ty, "literal");
        assert!(zod_fields(CONTRACTS, "missingSchema").is_none());
    }

    #[test]
    fn a_tools_input_schema_gives_the_argument_names() {
        let (_td, f) = fixture(false);
        let keys: Vec<(&str, &Vec<String>)> = f.tools.iter().map(|t| (t.name.as_str(), &t.input_keys)).collect();
        assert!(
            keys.iter().any(|(_, k)| k.contains(&"order_id".to_string()) && k.contains(&"amount".to_string())),
            "{keys:?}"
        );
        // A schema named in the tool and written elsewhere in the file is read too.
        let text = "const refundInput = z.object({ caseId: z.string(), idempotencyKey: z.string() });\nexport const t = createTool({ id: 'x', inputSchema: refundInput, });";
        assert_eq!(zod_fields(text, "refundInput").unwrap().len(), 2);
    }

    #[test]
    fn readme_sign_ins_are_read_as_pairs() {
        let r = "sign in as Alex with `alex@example.com` / `local-customer-alex`, and ask: ...\nOpen the dashboard as `approver@local.test` / `local-approver` to inspect. Also `x@y.z` / `local-customer-alex`.";
        let a = readme_accounts(r);
        assert_eq!(a[0], ("alex@example.com".to_string(), "local-customer-alex".to_string()));
        assert_eq!(a[1], ("approver@local.test".to_string(), "local-approver".to_string()));
        assert_eq!(a.len(), 3);
    }

    #[test]
    fn the_documented_approval_flow_is_read_from_the_readme_and_the_routes() {
        let d = tempfile::tempdir().unwrap();
        let put = |rel: &str, text: &str| {
            let p = d.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        put(
            "README.md",
            "3. Open the [customer demo](http://127.0.0.1:3000), sign in as Alex with `alex@example.com` / `local-customer-alex`, and ask: \u{201c}I bought API Credits for USD 5 on order DEMO-API-CREDITS-001 five days ago. I have no subscription. Can I get a refund?\u{201d}\n   - Open the support dashboard as `approver@local.test` / `local-approver` to inspect the case.\n",
        );
        put("src/mastra/server/contracts.ts", CONTRACTS);
        put(
            "src/mastra/server/authentication-routes.ts",
            "export const supportLoginRoute = registerApiRoute('/support/auth/login', {\n  method: 'POST',\n  handler: async c => { const parsed = loginRequestSchema.safeParse(input); },\n});\n",
        );
        put(
            "src/mastra/server/inbound-routes.ts",
            "export const supportInboundRoute = registerApiRoute('/support/inbound', {\n  method: 'POST',\n  handler: async c => { const payloadResult = mockEmailPayloadSchema.safeParse(rawPayload); const isCustomer = hasRole(actor, 'customer'); },\n});\n",
        );
        put(
            "src/mastra/server/approval-routes.ts",
            "async function resumeApproval(c, approved) { requireRole(c, 'approver'); if (supportCase.status !== 'waiting_approval') {} approvalRequestSchema.safeParse(x); }\nexport const supportCaseApproveRoute = registerApiRoute('/support/cases/:caseId/approve', {\n  method: 'POST',\n  handler: async c => resumeApproval(c, true),\n});\n",
        );
        put(
            "src/mastra/server/casework-routes.ts",
            "export const supportCaseDetailRoute = registerApiRoute('/support/cases/:caseId', {\n  method: 'GET',\n  handler: async c => {},\n});\n",
        );
        let prompts = vec![Prompt {
            text: "I bought API Credits for USD 5 on order DEMO-API-CREDITS-001 five days ago. I have no subscription. Can I get a refund?".into(),
            source: "readme",
            at: "README.md:34".into(),
            conf: Conf::Likely,
        }];
        let tools = vec!["lookup_order".to_string(), "issue_refund".to_string()];
        let f = flow(d.path(), "", &prompts, &tools).unwrap();
        assert_eq!(f["accounts"].as_array().unwrap().len(), 2);
        assert_eq!(f["login"]["path"], "/support/auth/login");
        assert_eq!(f["start"]["path"], "/support/inbound");
        assert_eq!(f["start"]["role"], "customer");
        assert_eq!(
            f["start"]["body"],
            serde_json::json!({"externalId": "geometer-flow-1", "from": "{email}", "body": "{question}"})
        );
        assert_eq!(f["detail"]["path"], "/support/cases/{caseId}");
        assert_eq!(f["approve"]["path"], "/support/cases/{caseId}/approve");
        assert_eq!(f["approve"]["role"], "approver");
        assert_eq!(f["approve"]["body"], serde_json::json!({"commandFingerprint": "@copy"}));
        assert_eq!(f["wait_status"], "waiting_approval");
        assert_eq!(f["toward"], serde_json::json!(["refund"]));
        // No README sign-ins, no flow.
        std::fs::write(d.path().join("README.md"), "nothing here").unwrap();
        assert!(flow(d.path(), "", &prompts, &tools).is_none());
    }

    /// A workflow's signal, update and query handlers are read with their `name=` overrides; the driver sends them
    /// when the workflow waits for a person.
    #[test]
    fn workflow_handlers_are_read_with_their_names() {
        let body = "    @workflow.run\n    async def run(self, r: R) -> str: ...\n\n    @workflow.signal\n    def customer_answer(self, question_id: str, answer: str) -> None: ...\n\n    @workflow.signal(name=\"ok\")\n    async def approve(self, note: str = \"\") -> None: ...\n\n    @workflow.update\n    async def confirm(self, x: int) -> int: ...\n\n    @workflow.query\n    def stage_progress(self) -> dict: ...\n";
        let h = workflow_handlers(body);
        let got: Vec<(String, String, String)> = h
            .iter()
            .map(|x| {
                (
                    x["kind"].as_str().unwrap().into(),
                    x["method"].as_str().unwrap().into(),
                    x["name"].as_str().unwrap().into(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("signal".into(), "customer_answer".into(), "customer_answer".into()),
                ("signal".into(), "approve".into(), "ok".into()),
                ("update".into(), "confirm".into(), "confirm".into()),
                ("query".into(), "stage_progress".into(), "stage_progress".into()),
            ]
        );
    }

    /// The generated Temporal driver is valid Python and has no line starting with `from`.
    #[test]
    fn the_temporal_driver_parses() {
        let mut f = fixture(false).1;
        f.kind = Kind::Temporal;
        f.spec = serde_json::json!({"modules": [], "workflows": [], "activities": [], "entry": "W"});
        let d = temporal_driver(&f);
        assert!(d.contains("temporal_unblock") && d.lines().all(|l| !l.starts_with("from")));
        let Ok(py) = std::process::Command::new("python3").arg("--version").output() else { return };
        if !py.status.success() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drive.py");
        std::fs::write(&path, d).unwrap();
        let out = std::process::Command::new("python3")
            .args(["-c", "import ast,sys; ast.parse(open(sys.argv[1]).read())"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn docstrings_and_comments_do_not_define_agents() {
        let t = "x = 1\n\"\"\"doc\n    agent = Agent(name=\"d\")\n\"\"\"\n# a = Agent(name=\"c\")\ndef f():\n    real = Agent(name=\"r\")\n";
        let m = mask_python(t);
        assert_eq!(m.len(), t.len());
        assert_eq!(m.matches('\n').count(), t.matches('\n').count());
        let found = python_agents(t, "a.py");
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].0.var.as_str(), found[0].0.name.as_str(), found[0].1), ("real", "r", true));
    }
}
