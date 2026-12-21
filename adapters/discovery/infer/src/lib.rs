//! Zero-configuration onboarding, static part (plan §7 item 1).
//!
//! A user should not have to write `.geometer/tools.toml`, `tasks.toml` or
//! `rules.toml` before Geometer can explore an agent or service. This crate
//! reads the project (files only; nothing is executed, no MCP server is
//! started) and *infers* what those files would say:
//!
//! - **Tool contracts and recording-double specs** ([`contracts`]): for each
//!   external endpoint the agent is configured to reach ([`endpoints`]), the
//!   operations it can call, from (in order of authority) an OpenAPI
//!   description in the repository ([`openapi`]), a pinned provider
//!   description shipped with Geometer ([`providers`]), calls found in source
//!   ([`scan`]) and traffic observed in a first baseline trial (`observed`).
//!   Effect classes come from HTTP method semantics or MCP annotations;
//!   entity keys from path parameters; an idempotency header only when a
//!   description declares one.
//! - **Agent tasks** ([`tasks`]): from README usage examples, package/pyproject
//!   scripts, CLI entry points, `action.yml`, driver scripts in the image and
//!   tests that invoke the agent.
//! - **A Compose model** when the project has none but has a Dockerfile
//!   ([`compose`]).
//!
//! Every inferred fact records its source and a confidence (`certain`,
//! `likely`, `assumed`); an unknown effect class stays `unknown` (treated as
//! an effect, reported). What cannot be established becomes at most one
//! grouped [`Question`] with a recommended default. Inferred rules are
//! candidates only: the at-most-once candidate is produced by the existing
//! contract template from the inferred contract, never written as an
//! approved rule.
//!
//! The output is text (TOML, JSON fixtures) in the formats the hand-written
//! declarations use, so everything downstream (plan, Explore, replay, digest
//! pinning) is unchanged. The host stores it outside the project, keyed by
//! project revision.

pub mod compose;
pub mod contracts;
pub mod endpoints;
pub mod evals;
pub mod frameworks;
pub mod inprocess;
pub mod mcp_bridge;
pub mod mcp_class;
pub mod mcp_servers;
pub mod merge;
pub mod openapi;
pub mod packs;
pub mod providers;
pub mod scan;
pub mod schema;
pub mod tasks;
pub mod twin;
pub mod util;
pub mod webapp;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

pub const SCHEMA: &str = "geometer-inference/1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Conf {
    Assumed,
    Likely,
    Certain,
}

impl Conf {
    pub fn as_str(self) -> &'static str {
        match self {
            Conf::Assumed => "assumed",
            Conf::Likely => "likely",
            Conf::Certain => "certain",
        }
    }
}

/// One inferred fact with its provenance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fact {
    /// `tool`, `model`, `operation`, `effect_class`, `entity_key`, `intent_key`, `idempotency`,
    /// `double`, `task`, `input`, `environment`, `agent`, `agent_tool`, `rule_candidate`, `unresolved`.
    pub kind: String,
    pub subject: String,
    pub detail: String,
    /// Where it came from: `environment_variable`, `openapi_in_repo`, `provider_description`,
    /// `source_code`, `observed_traffic`, `mcp_annotation`, `http_method`, `readme`, `framework_agent`, `eval_dataset`, `package_script`,
    /// `cli_entry`, `dockerfile`, `action_yml`, `test_file`, `image_driver`, `default`, `you_answered`.
    pub source: String,
    /// File (and line) or provider description (with commit) the fact rests on.
    pub at: String,
    pub confidence: Conf,
}

pub fn fact(
    kind: &str,
    subject: impl Into<String>,
    detail: impl Into<String>,
    source: &str,
    at: impl Into<String>,
    confidence: Conf,
) -> Fact {
    Fact {
        kind: kind.into(),
        subject: subject.into(),
        detail: detail.into(),
        source: source.into(),
        at: at.into(),
        confidence,
    }
}

/// One thing that could not be established, with the default Geometer will use.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuestionItem {
    /// Stable id; an answer is recorded under it (`start:<service>`, `input:<task>`, `https:<host>`, ...).
    pub id: String,
    pub ask: String,
    pub suggested: String,
    pub why: String,
}

/// At most one per project: the unresolved items, grouped.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub title: String,
    pub items: Vec<QuestionItem>,
}

/// What the project already declares (hand-written declarations win).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Declared {
    pub tool_ids: BTreeSet<String>,
    pub tool_hosts: BTreeSet<String>,
    pub model_ids: BTreeSet<String>,
    pub model_hosts: BTreeSet<String>,
    pub task_ids: BTreeSet<String>,
    pub task_agents: BTreeSet<String>,
    /// (tool, operation) pairs with a declared at-most-once rule.
    pub at_most_once: BTreeSet<(String, String)>,
    pub rule_ids: BTreeSet<String>,
    /// Packs asked for by name (`--pack`), besides the ones the project's providers bring.
    pub packs: BTreeSet<String>,
    /// A pack scenario per provider (`stripe` -> `disputed`), replacing the provider's default seed.
    pub scenarios: BTreeMap<String, String>,
    /// Twins learned from recordings (ADR-0053 M5) that this check may use. The caller (the host, which holds the
    /// home) loads and registers them; inference only binds them to the project's tools.
    pub twins: Vec<TwinUse>,
}

/// A twin a check may use: where it came from, and whether the person asked for it by name (`--pack twin:<name>`)
/// or it was learned from this project's own server.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TwinUse {
    /// `twin:<name>`.
    pub pack: String,
    /// The provider description the twin registered (`twin-<name>`).
    pub provider: String,
    /// "learned from N recorded calls on <date>".
    pub label: String,
    /// The person named it.
    pub named: bool,
    /// Recorded from a REST service (`--http`), not an MCP server.
    pub rest: bool,
    /// Names of the servers it was recorded from (an MCP server's name in the project's configuration).
    pub servers: Vec<String>,
    /// `host:port` of the REST service that was recorded.
    pub upstreams: Vec<String>,
}

impl TwinUse {
    /// Words a server name or the twin's own name stands for (`orders-mcp` is `orders`): letters only, at least
    /// three, and none of the generic labels.
    fn tokens(&self) -> Vec<String> {
        let own = self.pack.trim_start_matches("twin:").to_string();
        let names = self.servers.iter().chain(self.named.then_some(&own));
        names
            .flat_map(|n| {
                n.split(|c: char| !c.is_ascii_alphanumeric()).map(str::to_ascii_lowercase).collect::<Vec<_>>()
            })
            .filter(|w| {
                w.len() >= 3
                    && w.chars().all(|c| c.is_ascii_lowercase())
                    && !matches!(
                        w.as_str(),
                        "mcp" | "api" | "http" | "rest" | "server" | "service" | "internal" | "twin"
                    )
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Does this twin stand in for the endpoint at `host:port` that the variables `keys` name? A REST recording
    /// matches the address it forwarded to; otherwise the server's name has to be in the host or in a variable's name.
    pub fn stands_in_for(&self, host: &str, port: Option<u16>, keys: &[String], mcp: bool) -> bool {
        // An MCP server's twin does not answer a REST service, nor the other way round.
        if mcp == self.rest {
            return false;
        }
        let addr = format!("{}:{}", host.to_ascii_lowercase(), port.unwrap_or(80));
        if self.upstreams.iter().any(|u| u.to_ascii_lowercase() == addr) {
            return true;
        }
        let host = host.to_ascii_lowercase();
        let keys: Vec<String> = keys.iter().map(|k| k.to_ascii_lowercase()).collect();
        self.tokens().iter().any(|t| host.contains(t.as_str()) || keys.iter().any(|k| k.contains(t.as_str())))
    }
}

impl Declared {
    /// Read the three declaration files (any may be absent or unparsable: then it declares nothing).
    pub fn from_texts(tools: Option<&str>, tasks: Option<&str>, rules: Option<&str>) -> Declared {
        let mut d = Declared::default();
        let parse = |t: Option<&str>| t.and_then(|t| toml::from_str::<toml::Table>(t).ok());
        if let Some(t) = parse(tools) {
            for x in t.get("tool").and_then(|v| v.as_array()).into_iter().flatten() {
                if let Some(id) = x.get("id").and_then(|v| v.as_str()) {
                    d.tool_ids.insert(id.into());
                }
                for h in x.get("hosts").and_then(|v| v.as_array()).into_iter().flatten().filter_map(|h| h.as_str()) {
                    d.tool_hosts.insert(h.to_ascii_lowercase());
                }
            }
            for x in t.get("model").and_then(|v| v.as_array()).into_iter().flatten() {
                if let Some(id) = x.get("id").and_then(|v| v.as_str()) {
                    d.model_ids.insert(id.into());
                }
                for h in x.get("hosts").and_then(|v| v.as_array()).into_iter().flatten().filter_map(|h| h.as_str()) {
                    d.model_hosts.insert(h.to_ascii_lowercase());
                }
            }
        }
        if let Some(t) = parse(tasks) {
            for x in t.get("task").and_then(|v| v.as_array()).into_iter().flatten() {
                if let Some(id) = x.get("id").and_then(|v| v.as_str()) {
                    d.task_ids.insert(id.into());
                }
                if let Some(a) = x.get("agent").and_then(|v| v.as_str()) {
                    d.task_agents.insert(a.into());
                }
            }
        }
        if let Some(t) = parse(rules) {
            for x in t.get("rule").and_then(|v| v.as_array()).into_iter().flatten() {
                let s = |k: &str| x.get(k).and_then(|v| v.as_str()).map(String::from);
                if let Some(id) = s("id") {
                    d.rule_ids.insert(id);
                }
                if s("family").as_deref() == Some("at_most_once_effect")
                    && let (Some(t), Some(o)) = (s("tool"), s("operation"))
                {
                    d.at_most_once.insert((t, o));
                }
            }
        }
        d
    }

    pub fn is_empty(&self) -> bool {
        self.tool_ids.is_empty() && self.model_ids.is_empty() && self.task_ids.is_empty() && self.rule_ids.is_empty()
    }
}

/// A service of the planned environment, as inference needs it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Svc {
    pub id: String,
    /// An application built from the project (not a database or other recipe).
    pub application: bool,
    /// Build context relative to the project root.
    pub context: Option<String>,
    pub dockerfile: Option<String>,
    pub env: BTreeMap<String, String>,
    pub command: Vec<String>,
    pub aliases: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Project {
    pub root: PathBuf,
    pub services: Vec<Svc>,
    /// The project (or its declarations directory) has a Compose file.
    pub has_compose: bool,
    /// The project's own Dockerfile was built and failed (the tail of the build output): where the project
    /// is also a node GitHub Action with a committed bundle, the environment is the Action's instead.
    pub dockerfile_failed: Option<String>,
    /// Modules the host found that can be run as a web application (a `launch` target, a listening port, routes),
    /// for a project with no Compose file or Dockerfile (see [`webapp`]).
    pub web_apps: Vec<WebApp>,
}

/// A backing service (database, queue) a web application needs, as the host planned it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Backing {
    pub id: String,
    pub image: String,
    pub env: BTreeMap<String, String>,
    /// Why the service is planned (the client library or setting that names it).
    pub why: String,
    pub at: String,
}

/// A module of the project that can be run as a web application, from the targets discovery found for it.
/// Commands are `(working directory relative to the project, argv)`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WebApp {
    pub module: String,
    pub path: String,
    /// `javascript`, `python`, ...
    pub ecosystem: String,
    /// The toolchain image the module's tests run in.
    pub image: String,
    pub install: Vec<(String, Vec<String>)>,
    pub generate: Vec<(String, Vec<String>)>,
    pub migrate: Vec<(String, Vec<String>)>,
    pub seed: Vec<(String, Vec<String>)>,
    pub launch: Vec<String>,
    pub launch_cwd: String,
    pub port: u16,
    /// Where the port was read from.
    pub port_at: String,
    /// The manifest the commands come from.
    pub at: String,
    /// Variables the application receives, bound to the backing services (`DATABASE_URL`).
    pub bindings: BTreeMap<String, String>,
    /// Variables the generators receive at build time (the same bindings).
    pub build_env: BTreeMap<String, String>,
    pub backing: Vec<Backing>,
}

/// One call seen in a baseline trial (from the recording double's request log).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Observed {
    /// The tool's first host (as bound) or its id.
    pub tool: String,
    pub method: String,
    /// Concrete path (query string removed).
    pub path: String,
    pub status: u16,
    /// Top-level JSON body keys (values are never kept).
    pub body_keys: Vec<String>,
    /// Query parameter names.
    pub query_keys: Vec<String>,
    /// Header names that look like an idempotency key (`Idempotency-Key`, `X-Request-Id`...).
    pub idempotency_headers: Vec<String>,
    /// MCP tool name and argument keys when the call was `tools/call`.
    pub mcp_tool: Option<String>,
    pub mcp_arg_keys: Vec<String>,
    /// Whether the double had a declared route for it.
    pub matched: bool,
    /// A `tools/list` a declared MCP server answered when it was run inside the sandbox (ADR-0025): the
    /// server's name; `mcp_listed` are its tools. Not a call: `tool`, `method` and `path` are empty.
    #[serde(default)]
    pub mcp_server: Option<String>,
    #[serde(default)]
    pub mcp_listed: Vec<openapi::McpTool>,
}

/// Answers the user gave (`question item id -> answer`); each is a counted setup intervention.
pub type Answers = BTreeMap<String, String>;

/// What inference produced.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Inferred {
    pub schema: String,
    /// `[[tool]]` and `[[model]]` blocks to append to the tools declarations.
    pub tools_toml: String,
    /// `[[task]]` blocks (and scenarios).
    pub tasks_toml: String,
    /// `[[rule]]` blocks from the project's own evaluation cases (`evals.rs`), for the generated `rules.toml`.
    pub rules_toml: String,
    /// A Compose model, only when the project has none.
    pub compose_yaml: Option<String>,
    /// Extra files (fixtures) relative to the declarations directory.
    pub files: BTreeMap<String, String>,
    pub facts: Vec<Fact>,
    pub question: Option<Question>,
    /// Candidate rules the contracts yield (informational: the host derives the real ones from the contracts).
    pub candidate_rules: Vec<String>,
    /// Tools inferred from static evidence only (an observation trial would refine them).
    pub unobserved_tools: Vec<String>,
    /// MCP servers the project declares and the verdict on each (`run` in the sandbox, `simulated`,
    /// `refused` with the reason); `listed` says how many tools a sandbox run found.
    pub mcp_servers: Vec<mcp_servers::McpServer>,
}

/// Infer everything the project's code and descriptions allow.
/// `probed`: a baseline trial has already been run for this project revision (what it saw is in
/// `observed`), so what it did not reveal can be asked instead of waited for.
pub fn infer(
    project: &Project,
    declared: &Declared,
    answers: &Answers,
    observed: &[Observed],
    probed: bool,
) -> Inferred {
    let mut out = Inferred { schema: SCHEMA.into(), ..Default::default() };
    // No Compose file but a Dockerfile: the agent gets a virtual service so its endpoints can be found.
    let mut project = project.clone();
    if let Some(v) = compose::virtual_service(&project) {
        project.services.push(v);
    }
    let project = &project;
    let mut eps = endpoints::discover(project, declared);
    out.facts.extend(eps.facts.clone());
    // MCP servers the project declares (static): which may be started, in the sandbox, to list their tools.
    let bound: BTreeSet<String> = eps.tools.iter().map(|t| t.host.clone()).collect();
    out.mcp_servers = mcp_servers::declared(project, &bound);
    for s in &out.mcp_servers {
        let listed =
            observed.iter().find(|o| o.mcp_server.as_deref() == Some(s.name.as_str())).map(|o| o.mcp_listed.len());
        let (detail, conf) = match (s.verdict.as_str(), listed) {
            ("run", Some(n)) => {
                (format!("`{}` was run inside the sandbox and listed {n} tool(s)", s.line()), Conf::Certain)
            }
            ("run", None) => (format!("`{}`: {}", s.line(), s.reason), Conf::Certain),
            (v, _) => (format!("`{}` was not started ({v}): {}", s.line(), s.reason), Conf::Certain),
        };
        out.facts.push(fact("mcp_server", &s.name, detail, "mcp_config", s.at.clone(), conf));
    }
    // A package server given a placeholder credential calls a host a simulated provider answers (D28): bind it.
    for s in &out.mcp_servers {
        let Some((provider, host)) = &s.answered_by else { continue };
        if eps.tools.iter().any(|t| &t.host == host) || declared.tool_hosts.contains(host) {
            continue;
        }
        eps.tools.push(endpoints::ToolEp {
            id: provider.clone(),
            host: host.clone(),
            port: None,
            base_path: String::new(),
            keys: vec![],
            provider: Some(provider.clone()),
            mcp_hint: host.starts_with("mcp.").then(|| "/".to_string()),
            at: format!("MCP server `{}` ({})", s.name, s.at),
            tls: true,
        });
        out.facts.push(fact(
            "tool",
            provider,
            format!(
                "MCP server `{}` calls https://{host}, answered over TLS by the simulated {provider}; it runs with a PLACEHOLDER credential ({}), not a real secret",
                s.name,
                s.placeholders.join(", ")
            ),
            "mcp_config",
            s.at.clone(),
            Conf::Certain,
        ));
    }
    let world = contracts::build(project, declared, &eps, observed, answers, probed);
    out.tools_toml = world.tools_toml;
    out.files.extend(world.files);
    out.facts.extend(world.facts);
    out.candidate_rules = world.candidate_rules;
    out.rules_toml = world.rules_toml;
    out.unobserved_tools = world.unobserved_tools;
    let mut unresolved: Vec<QuestionItem> = eps.unresolved.clone();
    unresolved.extend(world.unresolved);
    // In-process tools of a framework agent (ADR-0042): the binding Geometer's hook in the agent's process reaches.
    if !declared.tool_hosts.contains(inprocess::HOST)
        && !declared.tool_ids.contains(inprocess::TOOL)
        && project.services.iter().any(|s| s.application && s.dockerfile.as_deref() == Some(frameworks::DOCKERFILE))
        && let Some(f) = frameworks::detect(&project.root)
    {
        let (toml, facts, cands, _summary) = inprocess::world(&f, observed);
        out.tools_toml.push_str(&toml);
        out.facts.extend(facts);
        out.facts.extend(inprocess::database_facts(&project.root));
        out.candidate_rules.extend(cands);
        let ev = evals::analyze(&project.root, &f.dir, &declared.rule_ids);
        out.rules_toml.push_str(&ev.rules_toml);
        out.facts.extend(ev.facts);
        if !observed.iter().any(|o| o.tool == inprocess::TOOL || o.tool == inprocess::HOST) {
            out.unobserved_tools.push(inprocess::TOOL.into());
        }
    }
    // Stdio MCP servers in an image the person wrote (D28): the bridge layer is built over that image by the host, the
    // servers' tools get the same `in_process` binding, and the baseline trial shows what they are called with.
    let (layers, unbridged) = mcp_bridge::derivations(project, &out.mcp_servers);
    if !layers.is_empty()
        && !declared.tool_hosts.contains(inprocess::HOST)
        && !declared.tool_ids.contains(inprocess::TOOL)
    {
        let (toml, facts, cands, _summary) = inprocess::mcp_world(observed);
        out.tools_toml.push_str(&toml);
        out.facts.extend(facts);
        out.candidate_rules.extend(cands);
        if !observed.iter().any(|o| o.tool == inprocess::TOOL || o.tool == inprocess::HOST) {
            out.unobserved_tools.push(inprocess::TOOL.into());
        }
    }
    for l in &layers {
        out.files.insert(l.file.clone(), l.json.clone());
        for n in &l.bridged {
            out.facts.push(fact(
                "mcp_server",
                n,
                format!("`{n}` runs behind Geometer's bridge in a thin image built over the service `{}`'s own image (pinned by its digest, removed after the check) when that image has python3 or node: its tools/list is recorded and each tools/call is observed, held and faulted like an HTTP MCP call. An image with neither keeps its server unobserved, and the run says so", l.service),
                "mcp_config",
                "derived image",
                Conf::Likely,
            ));
        }
    }
    for (n, why) in unbridged {
        out.facts.push(fact(
            "mcp_server",
            &n,
            format!("`{n}` is not behind the bridge: {why}"),
            "mcp_config",
            "derived image",
            Conf::Certain,
        ));
    }
    // The Compose model first: the tasks need the generated Dockerfile to place files in the image.
    let mut generated: BTreeMap<String, String> = BTreeMap::new();
    if !project.has_compose
        && project.services.iter().any(|s| s.application && s.id == "agent" && s.dockerfile.is_some())
    {
        let c = compose::synthesize(project, &eps, answers);
        out.compose_yaml = c.yaml;
        generated = c.files.clone();
        out.files.extend(c.files);
        out.facts.extend(c.facts);
        unresolved.extend(c.unresolved);
    }
    // A plain web application: no Compose file, no Dockerfile, no agent. Its modules' own targets give the environment.
    if !project.has_compose
        && out.compose_yaml.is_none()
        && !project.web_apps.is_empty()
        && let Some(w) = webapp::synthesize(project)
    {
        out.compose_yaml = Some(w.yaml);
        generated.extend(w.files.clone());
        out.files.extend(w.files);
        out.facts.extend(w.facts);
    }
    let plan = tasks::infer(project, declared, &eps, &world.tool_summaries, answers, &generated);
    out.tasks_toml = plan.tasks_toml;
    out.facts.extend(plan.facts);
    unresolved.extend(plan.unresolved);
    // Answered items are settled: they are facts ("you answered"), not questions.
    unresolved.retain(|u| !answers.contains_key(&u.id));
    unresolved.dedup_by(|a, b| a.id == b.id);
    if !unresolved.is_empty() {
        out.question = Some(Question { title: "One question about your project".into(), items: unresolved });
    }
    out
}
