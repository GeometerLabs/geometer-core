//! Python agent frameworks other than the OpenAI Agents SDK, Temporal and the tool-kit harness: one table row and one
//! driver snippet each. A project is read the same way for all of them: its manifest names the framework (or its code
//! imports it), a constructor call at module level builds an agent, and tools are functions or classes the project
//! defines. A driver baked into the image installs the hook for that framework
//! ([`geo_inprocess`](../../../../boundaries/inprocess/python/geo_inprocess.py)), imports the project's module and
//! runs the entry agent once. The project's files are not changed.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Py {
    LangGraph,
    PydanticAi,
    CrewAi,
    Strands,
    GoogleAdk,
    LlamaIndex,
    Smolagents,
    Agno,
    AgentFramework,
    AutoGen,
    ClaudeSdk,
    Haystack,
}

struct Def {
    py: Py,
    label: &'static str,
    /// Distribution names a manifest lists (normalised: lower case, `-`).
    deps: &'static [&'static str],
    /// Module prefixes the code imports.
    imports: &'static [&'static str],
    /// What `pip install` gets when the project has no manifest.
    package: &'static str,
    /// Constructors whose call at module level builds an agent (or the object that runs one).
    ctors: &'static [&'static str],
    /// Decorators that make a function a tool (`@tool`, `@agent.tool`).
    decorators: &'static [&'static str],
    /// Base classes whose subclasses are tools (`class Refund(BaseTool)`).
    tool_bases: &'static [&'static str],
    /// The function of the hook module the driver calls.
    install: &'static str,
}

const DEFS: &[Def] = &[
    Def {
        py: Py::LangGraph,
        label: "LangGraph",
        deps: &["langgraph", "langchain", "langchain-core"],
        imports: &["langgraph", "langchain", "langchain_core"],
        package: "langgraph",
        ctors: &["create_react_agent", "create_agent", "create_deep_agent"],
        decorators: &["tool"],
        tool_bases: &["BaseTool"],
        install: "install_langchain",
    },
    Def {
        py: Py::PydanticAi,
        label: "Pydantic AI",
        deps: &["pydantic-ai", "pydantic-ai-slim"],
        imports: &["pydantic_ai"],
        package: "pydantic-ai",
        ctors: &["Agent"],
        decorators: &["tool", "tool_plain"],
        tool_bases: &[],
        install: "install_pydantic_ai",
    },
    Def {
        py: Py::CrewAi,
        label: "CrewAI",
        deps: &["crewai"],
        imports: &["crewai"],
        package: "crewai",
        ctors: &["Crew"],
        decorators: &["tool"],
        tool_bases: &["BaseTool"],
        install: "install_crewai",
    },
    Def {
        py: Py::Strands,
        label: "Strands Agents",
        deps: &["strands-agents"],
        imports: &["strands"],
        package: "strands-agents",
        ctors: &["Agent"],
        decorators: &["tool"],
        tool_bases: &[],
        install: "install_strands",
    },
    Def {
        py: Py::GoogleAdk,
        label: "Google ADK",
        deps: &["google-adk"],
        imports: &["google.adk"],
        package: "google-adk",
        ctors: &["LlmAgent", "Agent"],
        decorators: &[],
        tool_bases: &[],
        install: "install_google_adk",
    },
    Def {
        py: Py::LlamaIndex,
        label: "LlamaIndex agents",
        deps: &["llama-index", "llama-index-core"],
        imports: &["llama_index"],
        package: "llama-index",
        ctors: &["FunctionAgent", "ReActAgent", "AgentWorkflow", "from_tools_or_functions", "CodeActAgent"],
        decorators: &[],
        tool_bases: &[],
        install: "install_llamaindex",
    },
    Def {
        py: Py::Smolagents,
        label: "Hugging Face smolagents",
        deps: &["smolagents"],
        imports: &["smolagents"],
        package: "smolagents[openai]",
        ctors: &["ToolCallingAgent", "CodeAgent"],
        decorators: &["tool"],
        tool_bases: &["Tool"],
        install: "install_smolagents",
    },
    Def {
        py: Py::Agno,
        label: "Agno",
        deps: &["agno"],
        imports: &["agno"],
        package: "agno openai",
        ctors: &["Agent"],
        decorators: &["tool"],
        tool_bases: &[],
        install: "install_agno",
    },
    Def {
        py: Py::AgentFramework,
        label: "Microsoft Agent Framework",
        deps: &["agent-framework", "agent-framework-core"],
        imports: &["agent_framework"],
        package: "agent-framework",
        ctors: &["ChatAgent", "Agent", "as_agent", "create_agent"],
        decorators: &["tool", "ai_function"],
        tool_bases: &[],
        install: "install_agent_framework",
    },
    Def {
        py: Py::AutoGen,
        label: "Microsoft AutoGen",
        deps: &["autogen-agentchat", "autogen-core"],
        imports: &["autogen_agentchat", "autogen_core"],
        package: "autogen-agentchat autogen-ext[openai]",
        ctors: &["AssistantAgent"],
        decorators: &[],
        tool_bases: &[],
        install: "install_autogen",
    },
    Def {
        py: Py::ClaudeSdk,
        label: "Claude Agent SDK",
        deps: &["claude-agent-sdk"],
        imports: &["claude_agent_sdk"],
        package: "claude-agent-sdk",
        ctors: &["ClaudeAgentOptions"],
        decorators: &["tool"],
        tool_bases: &[],
        install: "install_claude_agent_sdk",
    },
    Def {
        py: Py::Haystack,
        label: "Haystack agents",
        deps: &["haystack-ai"],
        imports: &["haystack"],
        package: "haystack-ai",
        ctors: &["Agent"],
        decorators: &["tool"],
        tool_bases: &[],
        install: "install_haystack",
    },
];

fn def(py: Py) -> &'static Def {
    DEFS.iter().find(|d| d.py == py).expect("every Py has a row")
}

impl Py {
    pub fn label(self) -> &'static str {
        def(self).label
    }
}

/// Whether a manifest's text (lower case) lists one of the distributions as a dependency (a whole name, so
/// `langgraph-sdk` is not `langgraph`).
fn lists(manifest: &str, names: &[&str]) -> bool {
    let named = |l: &str| {
        let l = l.trim().trim_start_matches(['-', ' ']).trim_start();
        names.iter().any(|n| {
            l.strip_prefix(n).is_some_and(|rest| {
                rest.is_empty() || rest.starts_with(['[', '<', '>', '=', '!', '~', ' ', ';', ',', '@'])
            })
        })
    };
    // A requirements line, or a quoted requirement anywhere in a line (`dependencies = ["langgraph>=1", ...]`).
    manifest.lines().any(|l| {
        named(l)
            || crate::re!(r#""([^"]+)"|'([^']+)'"#)
                .captures_iter(l)
                .any(|c| named(c.get(1).or(c.get(2)).map_or("", |m| m.as_str())))
    })
}

fn normal(text: &str) -> String {
    text.to_ascii_lowercase().replace('_', "-")
}

/// How the image installs the project's own dependencies, at the versions it pins: a lock file first (`uv.lock`,
/// `poetry.lock`), else `requirements.txt`, else the `[project]` dependencies of `pyproject.toml`.
fn install_command(base: &Path, manifest_name: &str, manifest_text: &str, package: &str) -> String {
    const PIP: &str = "pip install --no-cache-dir --disable-pip-version-check";
    // The `[project]` dependencies of `pyproject.toml` as the manifest's own ranges allow them.
    let ranges = if manifest_text.contains("[project]") {
        format!(
            "python -c \"import tomllib;print(chr(10).join(tomllib.load(open('pyproject.toml','rb')).get('project',{{}}).get('dependencies',[])))\" > /tmp/geo-req.txt && {PIP} -r /tmp/geo-req.txt"
        )
    } else {
        format!("{PIP} .")
    };
    // A lock that cannot be installed on this platform (a pinned wheel that exists only for other machines) falls back to
    // the manifest's ranges, and the image says so (`/geo/unpinned`, which the driver reports).
    let locked = |export: String| {
        format!(
            "{export} && ( {PIP_UV} || ( echo 'geometer: the locked versions did not install here; the manifest ranges were used' >&2 && mkdir -p /geo && echo unpinned > /geo/unpinned && {ranges} ) )",
            PIP_UV = "uv pip install --system --no-cache -r /tmp/geo-req.txt"
        )
    };
    if base.join("uv.lock").exists() && base.join("pyproject.toml").exists() {
        return locked(format!(
            "{PIP} uv && uv export --frozen --no-dev --no-emit-project --no-hashes -o /tmp/geo-req.txt"
        ));
    }
    if base.join("poetry.lock").exists() && base.join("pyproject.toml").exists() {
        return format!(
            "{PIP} poetry poetry-plugin-export && poetry export --without-hashes -o /tmp/geo-req.txt && ( {PIP} -r /tmp/geo-req.txt || ( echo 'geometer: the locked versions did not install here; the manifest ranges were used' >&2 && mkdir -p /geo && echo unpinned > /geo/unpinned && {ranges} ) )"
        );
    }
    if manifest_name.ends_with("requirements.txt") {
        return format!("{PIP} -r requirements.txt");
    }
    if manifest_name.ends_with("pyproject.toml") {
        return ranges;
    }
    format!("{PIP} {package}")
}

/// The Python minor version the project asks for: `.python-version`, else the lower bound of `requires-python` when it
/// is above 3.12, else 3.12.
fn runtime(base: &Path, pyproject: &str) -> String {
    let pinned = python_runtime(base);
    if base.join(".python-version").exists() {
        return pinned;
    }
    crate::re!(r#"requires-python\s*=\s*"[^"]*>=\s*3\.(\d+)"#)
        .captures(pyproject)
        .and_then(|c| c[1].parse::<u32>().ok())
        .filter(|m| *m > 12)
        .map_or(pinned, |m| format!("3.{m}"))
}

struct Found {
    var: String,
    name: String,
    model: Option<String>,
    tools: Vec<String>,
    at: String,
    module: String,
}

/// The identifier an item of a `tools=[...]` list stands for: `refund`, `FunctionTool.from_defaults(refund)`,
/// `Tool(function=refund)`.
fn tool_ident(item: &str) -> Option<String> {
    let item = item.trim();
    if crate::re!(r"^\w+$").is_match(item) {
        return Some(item.to_string());
    }
    crate::re!(r"\b(?:function|fn|func|tool_fn)\s*=\s*(\w+)")
        .captures(item)
        .or_else(|| crate::re!(r"\(\s*(\w+)\s*[,)]").captures(item))
        .map(|c| c[1].to_string())
}

pub fn detect(root: &Path) -> Option<Framework> {
    DEFS.iter().find_map(|d| detect_one(root, d))
}

fn detect_one(root: &Path, d: &Def) -> Option<Framework> {
    // The manifest that names the framework; without one, the code's imports must.
    let mut manifest = None;
    for (dir, m) in manifest_dirs(root, &["pyproject.toml", "requirements.txt"]) {
        let Some(t) = read(&root.join(&m)) else { continue };
        let l = normal(&t);
        if lists(&l, d.deps) && !d.deps.iter().any(|n| l.contains(&format!("name = \"{n}\""))) {
            manifest = Some((dir, m, t));
            break;
        }
    }
    let dir = manifest.as_ref().map(|m| m.0.clone()).unwrap_or_default();
    let base = root.join(&dir);
    let at = |r: &str| if dir.is_empty() { r.to_string() } else { format!("{dir}/{r}") };
    let import_re = Regex::new(&format!(r"(?m)^\s*(?:from|import)\s+(?:{})\b", d.imports.join("|"))).ok()?;
    let files: Vec<(String, String)> =
        python_sources(&base, 800).into_iter().filter(|(_, t)| import_re.is_match(t)).collect();
    if files.is_empty() {
        return None;
    }
    let ctor_re = Regex::new(&format!(
        r"(?m)^(\w+)\s*(?::[^=\n]+)?=\s*(?:\w+\.)*(?:{})\s*(?:\[[^\]\n]*\])?\s*\(",
        d.ctors.join("|")
    ))
    .ok()?;
    // The tools the project defines: decorated functions, subclasses of the tool base classes.
    let deco_re = (!d.decorators.is_empty())
        .then(|| {
            Regex::new(&format!(
                r"(?m)^@(?:\w+\.)*(?:{})\b(\([^\n]*\))?[ \t]*\n(?:@[^\n]*\n)*(?:async\s+)?def\s+(\w+)\s*\(",
                d.decorators.join("|")
            ))
            .ok()
        })
        .flatten();
    let class_re = (!d.tool_bases.is_empty())
        .then(|| {
            Regex::new(&format!(r"(?m)^class\s+(\w+)\s*\([^)\n]*\b(?:{})\b[^)\n]*\)\s*:", d.tool_bases.join("|"))).ok()
        })
        .flatten();
    let name_attr = crate::re!(r#"(?m)^[ \t]+name\s*(?::[^=\n]+)?=\s*(?:"([^"\n]+)"|'([^'\n]+)')"#);
    let mut tools: Vec<(String, ToolDef)> = vec![]; // function or class -> tool
    let mut found: Vec<Found> = vec![];
    for (r, t) in &files {
        let masked = mask_python(t);
        for c in deco_re.iter().flat_map(|re| re.captures_iter(&masked)) {
            let m = c.get(0).unwrap();
            let func = c[2].to_string();
            let args = c.get(1).map_or("", |a| a.as_str());
            let name = first_str(crate::re!(r#"(?:^\(\s*|name\s*=\s*)(?:"([^"]+)"|'([^']+)')"#), args)
                .unwrap_or_else(|| func.clone());
            let line = t[..m.start()].matches('\n').count() + 1;
            tools.push((
                func,
                ToolDef {
                    name,
                    description: doc_after(t, m.end()),
                    at: at(&format!("{r}:{line}")),
                    input_keys: vec![],
                },
            ));
        }
        if let Some(cr) = &class_re {
            for c in cr.captures_iter(&masked) {
                let m = c.get(0).unwrap();
                let body_end = t[m.end()..].find("\nclass ").map_or(t.len(), |i| m.end() + i);
                let body = &t[m.end()..body_end];
                let name = first_str(name_attr, body).unwrap_or_else(|| c[1].to_string());
                let line = t[..m.start()].matches('\n').count() + 1;
                tools.push((
                    c[1].to_string(),
                    ToolDef {
                        name,
                        description: doc_after(t, m.end()),
                        at: at(&format!("{r}:{line}")),
                        input_keys: vec![],
                    },
                ));
            }
        }
        let consts = constants(t);
        for c in ctor_re.captures_iter(&masked) {
            let open = c.get(0).unwrap().end() - 1;
            let Some(args) = balanced(t, open, true) else { continue };
            let var = c[1].to_string();
            let name = first_str(crate::re!(r#"\b(?:name|role)\s*=\s*(?:"([^"]+)"|'([^']+)')"#), args)
                .unwrap_or_else(|| var.clone());
            let model = crate::re!(r#"\b(?:model|llm|model_id)\s*=\s*(?:"([^"]+)"|'([^']+)'|(\w+))"#)
                .captures(args)
                .and_then(|m| match (m.get(1).or(m.get(2)), m.get(3)) {
                    (Some(s), _) => Some(s.as_str().to_string()),
                    (_, Some(id)) => consts.get(id.as_str()).cloned(),
                    _ => None,
                })
                .or_else(|| first_str(crate::re!(r#"^\s*(?:"([^"\n]+:[^"\n]+)"|'([^'\n]+:[^'\n]+)')"#), args));
            let mut listed: Vec<String> = open_after(args, "tools", true, b'[')
                .and_then(|o| balanced(args, o, true))
                .map(|b| items(b, true).iter().filter_map(|i| tool_ident(i)).collect())
                .unwrap_or_default();
            if listed.is_empty()
                && let Some(second) = items(args, true).iter().take(2).find(|s| s.starts_with('['))
            {
                listed = items(second.trim_start_matches('[').trim_end_matches(']'), true)
                    .iter()
                    .filter_map(|i| tool_ident(i))
                    .collect();
            }
            found.push(Found {
                var,
                name,
                model,
                tools: listed,
                at: at(&format!("{r}:{}", t[..c.get(0).unwrap().start()].matches('\n').count() + 1)),
                module: module_of(r),
            });
        }
        // A graph the project compiles itself is the agent: `app = builder.compile(...)`.
        if d.py == Py::LangGraph && t.contains("StateGraph") {
            for c in crate::re!(r"(?m)^(\w+)\s*=\s*\w+\.compile\s*\(").captures_iter(&masked) {
                found.push(Found {
                    var: c[1].to_string(),
                    name: c[1].to_string(),
                    model: None,
                    tools: vec![],
                    at: at(&format!("{r}:{}", t[..c.get(0).unwrap().start()].matches('\n').count() + 1)),
                    module: module_of(r),
                });
            }
        }
    }
    // A CrewAI project's usual layout: a `@CrewBase` class whose `@crew` method returns the crew, its agents and tasks in
    // YAML files. The class is the entry; the driver builds it and calls `crew()`.
    if d.py == Py::CrewAi {
        for (r, t) in &files {
            for c in crate::re!(r"(?m)^@CrewBase[ \t]*\n(?:@[^\n]*\n)*class\s+(\w+)").captures_iter(&mask_python(t)) {
                found.push(Found {
                    var: c[1].to_string(),
                    name: c[1].to_string(),
                    model: None,
                    tools: vec![],
                    at: at(&format!("{r}:{}", t[..c.get(0).unwrap().start()].matches('\n').count() + 1)),
                    module: module_of(r),
                });
            }
        }
    }
    // Functions a `tools=[...]` list names without a decorator are tools too (ADK, Agno, Pydantic AI, LlamaIndex).
    let all: Vec<(String, String)> = files.clone();
    for f in &found {
        for n in &f.tools {
            if tools.iter().any(|t| &t.0 == n) {
                continue;
            }
            let Ok(re) = Regex::new(&format!(r"(?m)^(?:async\s+)?def\s+{}\s*\(", regex::escape(n))) else { continue };
            for (r, t) in &all {
                if let Some(m) = re.find(t) {
                    let line = t[..m.start()].matches('\n').count() + 1;
                    tools.push((
                        n.clone(),
                        ToolDef {
                            name: n.clone(),
                            description: doc_after(t, m.end()),
                            at: at(&format!("{r}:{line}")),
                            input_keys: vec![],
                        },
                    ));
                    break;
                }
            }
        }
    }
    if found.is_empty() {
        return None;
    }
    let all_tools: Vec<String> = tools.iter().map(|t| t.1.name.clone()).collect();
    let by_func: BTreeMap<&str, &ToolDef> = tools.iter().map(|(f, t)| (f.as_str(), t)).collect();
    let agents: Vec<AgentDef> = found
        .iter()
        .map(|f| AgentDef {
            var: f.var.clone(),
            name: f.name.clone(),
            model: f.model.clone(),
            tools: if f.tools.is_empty() {
                all_tools.clone()
            } else {
                f.tools.iter().map(|t| by_func.get(t.as_str()).map_or(t.clone(), |d| d.name.clone())).collect()
            },
            delegates: vec![],
            at: f.at.clone(),
            id: None,
        })
        .collect();
    let entry = pick_entry(&agents);
    let e = &found[entry];
    let (manifest_name, manifest_text) = manifest.as_ref().map(|m| (m.1.clone(), m.2.clone())).unwrap_or_default();
    let pyproject = read(&base.join("pyproject.toml")).unwrap_or_default();
    let reasons = {
        let mut r = vec![];
        r.push(match &manifest {
            Some((_, m, t)) => {
                format!("{m} lists {}", d.deps.iter().find(|n| lists(&normal(t), &[n])).unwrap_or(&d.deps[0]))
            }
            None => "no manifest names it, but the code imports it".to_string(),
        });
        r.push(format!("{} file(s) import {}", files.len(), d.imports[0]));
        r.push(format!("{} builds an agent at {}", e.var, e.at));
        r
    };
    // CrewAI: the inputs the project's own entry point gives `kickoff` (`inputs = {'topic': 'AI'}`), when it writes them out.
    let inputs: serde_json::Map<String, serde_json::Value> = if d.py == Py::CrewAi {
        python_sources(&base, 800)
            .iter()
            .filter_map(|(_, t)| {
                crate::re!(r"(?ms)^[ \t]*inputs\s*=\s*\{(.*?)\}").captures(t).map(|c| c[1].to_string())
            })
            .next()
            .map(|body| {
                crate::re!(r#"["'](\w+)["']\s*:\s*(?:"([^"\n]*)"|'([^'\n]*)')"#)
                    .captures_iter(&body)
                    .map(|c| (c[1].to_string(), serde_json::json!(c.get(2).or(c.get(3)).map_or("", |m| m.as_str()))))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Default::default()
    };
    let spec = serde_json::json!({
        "inputs": inputs,
        "module": e.module,
        "var": e.var,
        "vars": found.iter().map(|f| f.var.clone()).collect::<Vec<_>>(),
        "tools": tools.iter().map(|(_, t)| serde_json::json!({"name": t.name, "at": t.at})).collect::<Vec<_>>(),
        "reasons": reasons,
        "locked": base.join("uv.lock").exists() || base.join("poetry.lock").exists() || manifest_name.ends_with("requirements.txt"),
    });
    Some(Framework {
        kind: Kind::Py(d.py),
        runtime: runtime(&base, &pyproject),
        install: install_command(&base, &manifest_name, &manifest_text, d.package),
        dir: dir.clone(),
        manifest: manifest_name,
        agents,
        entry,
        tools: tools.into_iter().map(|t| t.1).collect(),
        workflows: vec![],
        module: e.module.clone(),
        export: String::new(),
        prompts: prompts(root, &dir),
        providers: ["openai".to_string()].into(),
        server: false,
        dev_preloads: vec![],
        flow: None,
        spec,
    })
}

/// Settings beyond the OpenAI-compatible ones: telemetry and tracing off (nothing leaves the sandbox, and an
/// end-of-run prompt would wait for a person), and each framework's own model settings.
pub fn extra_environment(env: &mut BTreeMap<String, String>, py: Py) {
    for (k, v) in [
        ("LANGSMITH_TRACING", "false"),
        ("LANGCHAIN_TRACING_V2", "false"),
        ("LITELLM_LOCAL_MODEL_COST_MAP", "True"),
        ("OTEL_SDK_DISABLED", "true"),
        ("ANONYMIZED_TELEMETRY", "false"),
        ("DO_NOT_TRACK", "1"),
        ("OPENAI_API_BASE", "http://model.example/v1"),
    ] {
        env.entry(k.into()).or_insert_with(|| v.into());
    }
    match py {
        Py::CrewAi => {
            for (k, v) in [("CREWAI_DISABLE_TELEMETRY", "true"), ("CREWAI_TRACING_ENABLED", "false")] {
                env.entry(k.into()).or_insert_with(|| v.into());
            }
        }
        Py::PydanticAi => {
            env.entry("PYDANTIC_AI_NO_BANNER".into()).or_insert_with(|| "1".into());
        }
        Py::Strands => {
            // Strands' default model is Amazon Bedrock: boto3 reads the endpoint from the environment, and the
            // stand-in takes any signature.
            for (k, v) in [
                ("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", "http://model.example"),
                ("AWS_ACCESS_KEY_ID", "AKIAGEOMETERTESTKEY0"),
                ("AWS_SECRET_ACCESS_KEY", "geometer-test-secret-not-a-real-secret"),
                ("AWS_REGION", "us-east-1"),
                ("AWS_DEFAULT_REGION", "us-east-1"),
                ("AWS_EC2_METADATA_DISABLED", "true"),
                ("STRANDS_OTEL_ENABLE_CONSOLE_EXPORT", "false"),
            ] {
                env.entry(k.into()).or_insert_with(|| v.into());
            }
        }
        Py::Haystack => {
            env.entry("HAYSTACK_TELEMETRY_ENABLED".into()).or_insert_with(|| "False".into());
        }
        Py::Agno => {
            env.entry("AGNO_TELEMETRY".into()).or_insert_with(|| "false".into());
        }
        Py::ClaudeSdk => {
            for (k, v) in [
                ("DISABLE_TELEMETRY", "1"),
                ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
                ("ENABLE_TOOL_SEARCH", "false"),
            ] {
                env.entry(k.into()).or_insert_with(|| v.into());
            }
        }
        _ => {}
    }
}

/// The image: a Python base, the project's files, its dependencies at its pinned versions, the hook and the driver.
pub fn dockerfile(f: &Framework, py: Py, head: &str, copy: &str) -> String {
    format!(
        "{head}FROM python:{}-slim\nWORKDIR /app\nCOPY {copy}\nRUN {}\n# Geometer's in-process tool hook (ADR-0042); the project's files are not changed.\nCOPY <<\"EOF\" /geo/geo_inprocess.py\n{}EOF\nCOPY <<\"EOF\" /geo/drive.py\n{}EOF\n",
        f.runtime,
        f.install,
        crate::inprocess::PYTHON_HOOK,
        driver(f, py)
    )
}

/// What a run of the entry object is, per framework: Python that defines `run()` returning the answer's text.
fn runner(py: Py) -> &'static str {
    match py {
        Py::LangGraph => {
            r#"def run():
    payload = {"messages": [("user", prompt)]}
    try:
        props = list((obj.get_input_jsonschema() or {}).get("properties", {}))
        if props and "messages" not in props:
            payload = {props[0]: prompt}
    except Exception:
        pass
    out = obj.invoke(payload, {"recursion_limit": 40})
    msgs = out.get("messages") if isinstance(out, dict) else None
    return getattr(msgs[-1], "content", msgs[-1]) if msgs else out
"#
        }
        Py::PydanticAi => {
            r#"def run():
    deps = geo_inprocess.build_value(getattr(obj, "deps_type", None))
    return obj.run_sync(prompt, deps=deps).output
"#
        }
        Py::CrewAi => {
            r#"def run():
    crew = obj() if isinstance(obj, type) else obj
    if hasattr(crew, "crew") and callable(crew.crew):
        crew = crew.crew()
    inputs, how = geo_inprocess.crew_inputs(crew, SPEC.get("inputs"), task.get("task"))
    print("geometer: " + how, file=sys.stderr)
    return crew.kickoff(inputs=inputs)
"#
        }
        Py::Strands => {
            r#"def run():
    return obj(prompt)
"#
        }
        Py::GoogleAdk => {
            r#"def run():
    runners = importlib.import_module("google.adk.runners")
    types = importlib.import_module("google.genai.types")
    runner = runners.InMemoryRunner(agent=obj, app_name="geometer")

    async def go():
        session = await runner.session_service.create_session(app_name="geometer", user_id="geometer")
        message = types.Content(role="user", parts=[types.Part(text=prompt)])
        text = ""
        async for event in runner.run_async(user_id="geometer", session_id=session.id, new_message=message):
            if event.is_final_response() and event.content and event.content.parts:
                text = event.content.parts[0].text or text
        return text

    return asyncio.run(go())
"#
        }
        Py::LlamaIndex => {
            r#"def run():
    async def go():
        return await obj.run(user_msg=prompt)

    return asyncio.run(go())
"#
        }
        Py::Smolagents => {
            r#"def run():
    return obj.run(prompt)
"#
        }
        Py::Agno => {
            r#"def run():
    return obj.run(prompt).content
"#
        }
        Py::AgentFramework => {
            r#"def run():
    return asyncio.run(obj.run(prompt))
"#
        }
        Py::AutoGen => {
            r#"def run():
    result = asyncio.run(obj.run(task=prompt))
    return result.messages[-1].content
"#
        }
        Py::ClaudeSdk => {
            r#"def run():
    sdk = importlib.import_module("claude_agent_sdk")
    dataclasses = importlib.import_module("dataclasses")
    # The project's own tools are allowed without asking a person (nobody is there to answer); its other settings stay.
    servers = list(obj.mcp_servers) if isinstance(getattr(obj, "mcp_servers", None), dict) else []
    allowed = list(obj.allowed_tools or []) + ["mcp__%s__%s" % (s, t["name"]) for s in servers for t in SPEC["tools"]]
    # Claude Code's own tools (files, shell, sub-agents) are not in this process, and a tour of them would start
    # sub-agents that call the model again: they are off unless the project chose its own set, and no settings file of
    # a person is read.
    options = dataclasses.replace(
        obj,
        allowed_tools=allowed,
        tools=[] if obj.tools is None else obj.tools,
        setting_sources=[] if obj.setting_sources is None else obj.setting_sources,
    )

    async def go():
        text = ""
        async for message in sdk.query(prompt=prompt, options=options):
            text = str(getattr(message, "result", None) or text)
        return text

    return asyncio.run(go())
"#
        }
        Py::Haystack => {
            r#"def run():
    dataclasses = importlib.import_module("haystack.dataclasses")
    if hasattr(obj, "warm_up"):
        obj.warm_up()
    return obj.run(messages=[dataclasses.ChatMessage.from_user(prompt)])["last_message"].text
"#
        }
    }
}

fn driver(f: &Framework, py: Py) -> String {
    format!(
        r#"import asyncio
import importlib
import json
import os
import sys

SPEC = json.loads({spec})
for p in ("/app", "/app/src", "/geo"):
    if os.path.isdir(p):
        sys.path.insert(0, p)
import geo_inprocess

task = json.loads(sys.argv[1]) if len(sys.argv) > 1 else {{}}
prompt = task.get("task") or "Use each available tool once."
# Geometer's in-process hook: every tool call is offered to the tool world before the tool runs.
hook = geo_inprocess.{install}()
module = importlib.import_module(SPEC["module"])
obj = getattr(module, task.get("agent") if task.get("agent") in SPEC["vars"] else SPEC["var"])
hook = geo_inprocess.hello_tools({{t["name"]: t["at"] for t in SPEC["tools"]}})
{run}

answer = run()
seen = {{k: hook.get(k) for k in ("active", "run", "reason", "capture", "version", "calls")}}
print(json.dumps({{"agent": SPEC["var"], "final_output": str(answer)[:500], "in_process": seen,
                   "pins": "manifest ranges (the locked versions did not install here)" if os.path.exists("/geo/unpinned") else "as locked or pinned"}}))
"#,
        spec = serde_json::to_string(&serde_json::to_string(&f.spec).unwrap_or_default()).unwrap_or_default(),
        install = def(py).install,
        run = runner(py),
    )
}

/// What the detection found and how it chose, as a fact for the page.
pub fn facts(f: &Framework, py: Py) -> Vec<Fact> {
    let reasons: Vec<&str> = f.spec["reasons"].as_array().into_iter().flatten().filter_map(|r| r.as_str()).collect();
    let pins = if f.spec["locked"].as_bool() == Some(true) {
        "at the versions its lock or requirements file pins"
    } else {
        "as its manifest ranges allow (nothing pins them)"
    };
    vec![fact(
        "framework",
        &f.entry().name,
        format!(
            "{}: {} (entry agent `{}`); the image installs the project's own dependencies {pins}",
            py.label(),
            reasons.join("; "),
            f.entry().var,
        ),
        "framework_agent",
        if f.manifest.is_empty() { f.entry().at.clone() } else { f.manifest.clone() },
        if f.manifest.is_empty() { Conf::Likely } else { Conf::Certain },
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let td = tempfile::tempdir().unwrap();
        for (p, t) in files {
            let f = td.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        }
        td
    }

    const LANGGRAPH: &str = r#"from langchain_core.tools import tool
from langgraph.prebuilt import create_react_agent


@tool
def lookup_order(order_id: str) -> str:
    """Look up an order."""
    return "found"


@tool("issue_refund")
def refund(order_id: str, amount: int) -> str:
    """Refund an order."""
    return "ok"


helper = lambda x: x
agent = create_react_agent("openai:gpt-4.1", tools=[lookup_order, refund], name="support")
"#;

    #[test]
    fn a_langgraph_project_is_found_by_its_manifest_and_imports_with_its_reasons() {
        let td =
            project(&[("requirements.txt", "langgraph==1.2.18\nlangchain-openai==1.0.0\n"), ("agent.py", LANGGRAPH)]);
        let f = detect(td.path()).expect("LangGraph is detected");
        assert_eq!(f.kind, Kind::Py(Py::LangGraph));
        assert_eq!(f.kind.label(), "LangGraph");
        assert_eq!((f.entry().var.as_str(), f.entry().name.as_str()), ("agent", "support"));
        assert_eq!(f.entry().tools, ["lookup_order", "issue_refund"]);
        assert_eq!(f.entry().model.as_deref(), Some("openai:gpt-4.1"));
        assert_eq!(f.module, "agent");
        assert!(f.install.ends_with("-r requirements.txt"), "{}", f.install);
        let fact = &facts(&f, Py::LangGraph)[0];
        assert!(
            fact.detail.contains("requirements.txt lists langgraph") && fact.detail.contains("agent.py:18"),
            "{}",
            fact.detail
        );
        assert_eq!(fact.confidence, Conf::Certain);
        assert!(f.spec["locked"].as_bool().unwrap());
        // The image installs the pinned dependencies and carries the hook and a driver that calls it.
        let image = dockerfile(&f, Py::LangGraph, "# head\n", ". .");
        assert!(image.contains("RUN pip install --no-cache-dir --disable-pip-version-check -r requirements.txt"));
        assert!(image.contains("geo_inprocess.install_langchain()") && image.contains("/geo/drive.py"));
        // The planner reads base images from lines that start with `from` (heredoc bodies included): only the base.
        let bad: Vec<&str> = image
            .lines()
            .filter(|l| l.trim_start().to_ascii_lowercase().starts_with("from ") && !l.starts_with("FROM python:"))
            .collect();
        assert!(bad.is_empty(), "lines that read as a base image: {bad:?}");
    }

    #[test]
    fn a_whole_dependency_name_is_needed_and_a_lock_file_is_what_the_image_installs_from() {
        // `langgraph-sdk` is a client library, not LangGraph.
        let td = project(&[("requirements.txt", "langgraph-sdk==0.2.0\n"), ("agent.py", LANGGRAPH)]);
        // With no manifest naming it the code's imports still find it, at a lower confidence.
        let f = detect(td.path()).expect("found by its imports");
        assert_eq!(f.manifest, "");
        assert_eq!(facts(&f, Py::LangGraph)[0].confidence, Conf::Likely);
        assert!(f.install.ends_with(" langgraph"), "{}", f.install);
        let td = project(&[
            ("pyproject.toml", "[project]\nname = \"desk\"\ndependencies = [\"langgraph>=1.0\"]\n"),
            ("uv.lock", "version = 1\n"),
            ("src/desk/agent.py", LANGGRAPH),
        ]);
        let f = detect(td.path()).unwrap();
        assert!(
            f.install.contains("uv export --frozen --no-dev --no-emit-project")
                && f.install.contains("uv pip install --system"),
            "{}",
            f.install
        );
        assert_eq!(f.module, "desk.agent");
        // A lock whose pins cannot be installed on this platform falls back to the manifest's ranges, and says so.
        assert!(f.install.contains("echo unpinned > /geo/unpinned") && f.install.contains("tomllib"), "{}", f.install);
    }

    #[test]
    fn the_openai_agents_sdk_and_other_frameworks_are_not_taken_for_langgraph() {
        let td = project(&[
            ("requirements.txt", "openai-agents==0.24.0\n"),
            ("a.py", "from agents import Agent\nx = Agent(name='a')\n"),
        ]);
        assert!(detect(td.path()).is_none());
    }

    const PYDANTIC: &str = r#"from pydantic_ai import Agent, RunContext

support = Agent("openai:gpt-4.1", deps_type=int, system_prompt="You are a refund desk.")


@support.tool
async def issue_refund(ctx: RunContext[int], order_id: str, amount: int) -> str:
    """Refund an order."""
    return "ok"


@support.tool_plain
def lookup_order(order_id: str) -> str:
    """Look up an order."""
    return "found"
"#;

    const CREW: &str = r#"from crewai import Agent, Crew, Task
from crewai.tools import BaseTool, tool


class RefundTool(BaseTool):
    name: str = "Issue refund"
    description: str = "Refund an order."

    def _run(self, order_id: str) -> str:
        return "ok"


@tool("Look up order")
def lookup(order_id: str) -> str:
    """Look up an order."""
    return "found"


clerk = Agent(role="Refund clerk", goal="Refund orders", backstory="b", tools=[RefundTool(), lookup])
crew = Crew(agents=[clerk], tasks=[Task(description="Refund {order}", expected_output="done", agent=clerk)])
"#;

    const STRANDS: &str = r#"from strands import Agent, tool


@tool
def issue_refund(order_id: str, amount: int) -> str:
    """Refund an order."""
    return "ok"


agent = Agent(tools=[issue_refund], system_prompt="You are a refund desk.")
"#;

    #[test]
    fn pydantic_ai_agents_and_their_decorated_tools_are_read() {
        let td = project(&[
            ("pyproject.toml", "[project]\nname='d'\ndependencies=['pydantic-ai-slim[openai]>=1.0']\n"),
            ("app.py", PYDANTIC),
        ]);
        let f = detect(td.path()).unwrap();
        assert_eq!(f.kind, Kind::Py(Py::PydanticAi));
        assert_eq!(f.entry().var, "support");
        assert_eq!(f.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["issue_refund", "lookup_order"]);
        assert_eq!(
            f.entry().tools,
            ["issue_refund", "lookup_order"],
            "an agent without a tools list has the decorated ones"
        );
        assert!(f.install.contains("tomllib") && f.install.contains("-r /tmp/geo-req.txt"), "{}", f.install);
    }

    #[test]
    fn a_crews_driver_hands_the_tasks_own_text_to_the_crews_input() {
        let td = project(&[("requirements.txt", "crewai==1.15.32\n"), ("main.py", CREW)]);
        let f = detect(td.path()).unwrap();
        let driver = driver(&f, Py::CrewAi);
        assert!(
            driver.contains(r#"geo_inprocess.crew_inputs(crew, SPEC.get("inputs"), task.get("task"))"#),
            "{driver}"
        );
        // The inputs the project writes out stay the base the text is laid over.
        assert!(driver.contains("kickoff(inputs=inputs)"), "{driver}");
    }

    #[test]
    fn crewai_crews_and_tool_classes_are_read_and_telemetry_is_switched_off() {
        let td = project(&[("requirements.txt", "crewai==1.15.32\n"), ("main.py", CREW)]);
        let f = detect(td.path()).unwrap();
        assert_eq!(f.kind, Kind::Py(Py::CrewAi));
        assert_eq!(f.entry().var, "crew");
        let mut tools: Vec<_> = f.tools.iter().map(|t| t.name.as_str()).collect();
        tools.sort();
        assert_eq!(tools, ["Issue refund", "Look up order"]);
        let env = crate::frameworks::environment(td.path(), &f);
        assert_eq!(env["CREWAI_DISABLE_TELEMETRY"], "true");
        assert_eq!(env["CREWAI_TRACING_ENABLED"], "false");
    }

    #[test]
    fn strands_agents_are_pointed_at_the_bedrock_stand_in_with_dummy_credentials() {
        let td = project(&[("requirements.txt", "strands-agents==1.62.0\nboto3\n"), ("agent.py", STRANDS)]);
        let f = detect(td.path()).unwrap();
        assert_eq!(f.kind, Kind::Py(Py::Strands));
        let env = crate::frameworks::environment(td.path(), &f);
        assert_eq!(env["AWS_ENDPOINT_URL_BEDROCK_RUNTIME"], "http://model.example");
        assert_eq!(env["AWS_DEFAULT_REGION"], "us-east-1");
        assert!(env["AWS_ACCESS_KEY_ID"].starts_with("AKIA") && env["AWS_EC2_METADATA_DISABLED"] == "true");
    }

    /// One small project per further framework: the manifest names it, a module-level constructor builds the agent, and
    /// the tools are plain functions the constructor lists or decorated functions.
    #[test]
    fn the_other_python_frameworks_are_read_the_same_way() {
        let refund = "def refund(order_id: str) -> str:\n    \"\"\"Refund an order.\"\"\"\n    return 'ok'\n\n\n";
        let cases: [(Py, &str, &str, String, &str); 8] = [
            (Py::GoogleAdk, "google-adk==2.13.0", "root_agent", format!("from google.adk.agents import Agent\n\n{refund}root_agent = Agent(name='d', model='gemini-2.0-flash', tools=[refund])\n"), "refund"),
            (Py::LlamaIndex, "llama-index-core==0.14.25", "agent", format!("from llama_index.core.agent.workflow import FunctionAgent\n\n{refund}agent = FunctionAgent(tools=[refund], llm=None)\n"), "refund"),
            (Py::Smolagents, "smolagents==1.26.0", "agent", "from smolagents import ToolCallingAgent, tool\n\n@tool\ndef refund(order_id: str) -> str:\n    \"\"\"Refund.\"\"\"\n    return 'ok'\n\nagent = ToolCallingAgent(tools=[refund], model=None)\n".to_string(), "refund"),
            (Py::Agno, "agno==3.1.11", "agent", format!("from agno.agent import Agent\n\n{refund}agent = Agent(tools=[refund])\n"), "refund"),
            (Py::AgentFramework, "agent-framework==1.23.0", "agent", format!("from agent_framework import Agent\n\n{refund}agent = Agent(client=None, tools=[refund])\n"), "refund"),
            (Py::AutoGen, "autogen-agentchat==0.7.5", "agent", format!("from autogen_agentchat.agents import AssistantAgent\n\n{refund}agent = AssistantAgent(name='d', model_client=None, tools=[refund])\n"), "refund"),
            (Py::ClaudeSdk, "claude-agent-sdk==0.2.174", "options", "from claude_agent_sdk import ClaudeAgentOptions, create_sdk_mcp_server, tool\n\n@tool(\"refund\", \"Refund an order.\", {\"order_id\": str})\nasync def refund(args):\n    return {}\n\noptions = ClaudeAgentOptions(mcp_servers={\"desk\": create_sdk_mcp_server(\"desk\", tools=[refund])})\n".to_string(), "refund"),
            (Py::Haystack, "haystack-ai==3.4.1", "agent", "from haystack.components.agents import Agent\nfrom haystack.tools import tool\n\n@tool\ndef refund(order_id: str) -> str:\n    \"\"\"Refund.\"\"\"\n    return 'ok'\n\nagent = Agent(chat_generator=None, tools=[refund])\n".to_string(), "refund"),
        ];
        for (py, dep, var, code, tool) in cases {
            let td = project(&[("requirements.txt", &format!("{dep}\n")), ("agent.py", &code)]);
            let f = detect(td.path()).unwrap_or_else(|| panic!("{} is not detected", py.label()));
            assert_eq!(f.kind, Kind::Py(py), "{}", py.label());
            assert_eq!(f.entry().var, var, "{}", py.label());
            assert_eq!(f.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), [tool], "{}", py.label());
            assert!(
                dockerfile(&f, py, "# h\n", ". .").contains(&format!("geo_inprocess.{}()", def(py).install)),
                "{}",
                py.label()
            );
        }
    }

    #[test]
    fn a_crewbase_class_is_the_crew_and_the_inputs_the_project_writes_for_kickoff_are_kept() {
        let crew = "from crewai import Agent, Crew, Task\nfrom crewai.project import CrewBase, agent, crew, task\nfrom .tools.refund import RefundTool\n\n\n@CrewBase\nclass DeskCrew:\n    @agent\n    def clerk(self) -> Agent:\n        return Agent(config=self.agents_config['clerk'], tools=[RefundTool()])\n\n    @crew\n    def crew(self) -> Crew:\n        return Crew(agents=self.agents, tasks=self.tasks)\n";
        let tool = "from crewai.tools import BaseTool\n\n\nclass RefundTool(BaseTool):\n    name: str = \"Issue refund\"\n    description: str = \"Refund.\"\n\n    def _run(self, order_id: str) -> str:\n        return 'ok'\n";
        let main = "from desk.crew import DeskCrew\n\n\ndef run():\n    inputs = {\n        'order': 'o-1',\n        'note': \"customer asked\",\n    }\n    DeskCrew().crew().kickoff(inputs=inputs)\n";
        let td = project(&[
            ("pyproject.toml", "[project]\nname = \"desk\"\ndependencies = [\"crewai[tools]>=0.152.0\"]\n"),
            ("uv.lock", "version = 1\n"),
            ("src/desk/crew.py", crew),
            ("src/desk/tools/refund.py", tool),
            ("src/desk/main.py", main),
        ]);
        let f = detect(td.path()).expect("the CrewBase class is found");
        assert_eq!(
            (f.kind, f.entry().var.as_str(), f.module.as_str()),
            (Kind::Py(Py::CrewAi), "DeskCrew", "desk.crew")
        );
        assert_eq!(f.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Issue refund"]);
        assert_eq!(f.spec["inputs"], serde_json::json!({"order": "o-1", "note": "customer asked"}));
        assert!(f.install.contains("uv export --frozen"), "{}", f.install);
    }
}
