//! Static agent discovery (architecture §5.2, Q50): which application
//! services call a model, which use MCP, which endpoints they are configured
//! to reach and whether a tool/model binding covers each. Evidence comes from
//! manifests, source text and the planned service configuration only;
//! nothing is started and no model is called. Unknown endpoints and
//! server-launched (stdio) MCP servers stay explicit gaps.

use geo_contracts::*;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const JS_MODEL: &[&str] =
    &["openai", "@anthropic-ai/sdk", "ai", "@ai-sdk/openai", "langchain", "@langchain/core", "ollama", "@mastra/core"];
const PY_MODEL: &[&str] = &["openai", "anthropic", "langchain", "litellm", "ollama"];
const JS_MCP: &[&str] = &["@modelcontextprotocol/sdk"];
const PY_MCP: &[&str] = &["mcp", "fastmcp"];
const MCP_CONFIGS: &[&str] = &[".mcp.json", "mcp.json", ".cursor/mcp.json", ".vscode/mcp.json"];

fn fact(kind: &str, detail: impl Into<String>, path: &str) -> Fact {
    Fact {
        kind: kind.into(),
        detail: detail.into(),
        span: SourceSpan { path: path.into(), line: None },
        analyzer: crate::plan::ANALYZER.into(),
        confidence: Confidence::Likely,
    }
}

fn gap(gaps: &mut Vec<Gap>, subject: String, reason: String) {
    let n = gaps.len() + 1;
    gaps.push(Gap {
        id: Id::new(format!("agent-gap-{n}")).unwrap(),
        capability: Capability::Discover,
        subject,
        reason,
        needs_human: true,
    });
}

/// Source and manifest files of one module directory (bounded, no node_modules).
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if !matches!(name.as_str(), "node_modules" | ".git" | "__pycache__" | ".venv" | "dist" | "target") {
                    stack.push(p);
                }
            } else if [".js", ".mjs", ".cjs", ".ts", ".py", "package.json", "requirements.txt", "pyproject.toml"]
                .iter()
                .any(|s| name.ends_with(s))
                && out.len() < 400
            {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn host_of(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let auth = rest.split(['/', '?', '#']).next()?;
    let host = auth.rsplit('@').next()?.split(':').next()?.to_ascii_lowercase();
    (!host.is_empty()).then(|| (scheme.to_ascii_lowercase(), host))
}

pub fn discover(root: &Path, spec: &EnvironmentSpec) -> AgentDiscovery {
    let mut agents = vec![];
    let mut gaps = vec![];
    let tool_hosts: BTreeMap<String, Id> =
        spec.tools.iter().flat_map(|t| t.hosts.iter().map(|h| (h.to_ascii_lowercase(), t.tool.clone()))).collect();
    let model_hosts: BTreeMap<String, Id> =
        spec.models.iter().flat_map(|m| m.hosts.iter().map(|h| (h.to_ascii_lowercase(), m.id.clone()))).collect();
    let service_hosts: BTreeSet<String> = spec
        .services
        .iter()
        .flat_map(|s| std::iter::once(s.id.to_string()).chain(s.aliases.iter().cloned()))
        .map(|h| h.to_ascii_lowercase())
        .collect();
    let mut undeclared = BTreeSet::new();
    for s in spec.services.iter().filter(|s| s.kind == ServiceKind::Application) {
        let Some(ctx) = &s.build_context else { continue };
        let dir = root.join(ctx);
        let (mut model_clients, mut mcp_clients, mut evidence) = (BTreeSet::new(), BTreeSet::new(), vec![]);
        let mut eco = None;
        for f in files(&dir) {
            let rel = f.strip_prefix(root).unwrap_or(&f).to_string_lossy().into_owned();
            let Ok(text) = std::fs::read_to_string(&f) else { continue };
            let js = rel.ends_with("package.json") || [".js", ".mjs", ".cjs", ".ts"].iter().any(|e| rel.ends_with(e));
            eco.get_or_insert(if js { Ecosystem::Javascript } else { Ecosystem::Python });
            let (models, mcps) = if js { (JS_MODEL, JS_MCP) } else { (PY_MODEL, PY_MCP) };
            let manifest =
                rel.ends_with("package.json") || rel.ends_with("requirements.txt") || rel.ends_with("pyproject.toml");
            for lib in models.iter().chain(mcps.iter()) {
                let hit = if manifest && js {
                    text.contains(&format!("\"{lib}\""))
                } else if manifest {
                    // requirements/pyproject: the package name, then a version or extras marker.
                    text.lines().any(|l| {
                        let l = l.trim().trim_start_matches(['"', '\'']).to_lowercase();
                        l.strip_prefix(lib).is_some_and(|r| {
                            r.is_empty() || r.starts_with(['=', '>', '<', '~', '!', ';', '[', ' ', '"', ','])
                        })
                    })
                } else {
                    text.contains(&format!("from \"{lib}"))
                        || text.contains(&format!("from '{lib}"))
                        || text.contains(&format!("import {lib}"))
                        || text.contains(&format!("from {lib} import"))
                };
                if hit {
                    let set = if mcps.contains(lib) { &mut mcp_clients } else { &mut model_clients };
                    if set.insert(lib.to_string()) {
                        evidence.push(fact(
                            if mcps.contains(lib) { "mcp_client" } else { "model_client" },
                            format!("{lib} in {rel}"),
                            &rel,
                        ));
                    }
                }
            }
            // Clients written against the wire protocols directly.
            if !manifest && text.contains("/chat/completions") && model_clients.insert("http:chat-completions".into()) {
                evidence.push(fact("model_client", format!("chat completions request in {rel}"), &rel));
            }
            if !manifest
                && text.contains("tools/call")
                && text.contains("jsonrpc")
                && mcp_clients.insert("jsonrpc:mcp".into())
            {
                evidence.push(fact("mcp_client", format!("hand-written MCP JSON-RPC in {rel}"), &rel));
            }
        }
        if model_clients.is_empty() {
            continue; // not an agent: calls no model
        }
        let (mut endpoints, mut tools, mut models) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        for (k, v) in &s.env {
            let Some((scheme, host)) = host_of(v) else { continue };
            if service_hosts.contains(&host) {
                continue; // another planned service, not an external endpoint
            }
            endpoints.insert(host.clone());
            evidence.push(fact("endpoint", format!("{k} -> {scheme}://{host}"), &format!("service {}", s.id)));
            if let Some(t) = tool_hosts.get(&host) {
                tools.insert(t.clone());
            } else if let Some(m) = model_hosts.get(&host) {
                models.insert(m.clone());
            } else {
                undeclared.insert(host.clone());
                gap(
                    &mut gaps,
                    format!("{}: {k}", s.id),
                    format!("{host} has no tool or model binding: calls to it cannot be routed to a double"),
                );
            }
            // R11 (ADR-0022): an https endpoint is safe to test when its binding is a TLS endpoint
            // (port 443, `tls = true`); bound on a plain port, or not bound, it is not.
            let tls_bound =
                spec.tools
                    .iter()
                    .any(|t| t.port == crate::tls::TLS_PORT && t.hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)))
                    || spec.models.iter().any(|m| {
                        m.port == crate::tls::TLS_PORT && m.hosts.iter().any(|h| h.eq_ignore_ascii_case(&host))
                    });
            if scheme == "https" && !tls_bound {
                gap(
                    &mut gaps,
                    format!("{}: {k}", s.id),
                    format!(
                        "https://{host}: no TLS binding (declare the tool or model with `tls = true`, or let zero-configuration inference do it); calls cannot be routed to a double"
                    ),
                );
            }
        }
        agents.push(AgentFinding {
            module: ctx.clone(),
            service: Some(s.id.clone()),
            ecosystem: eco.unwrap_or(Ecosystem::Generic),
            model_clients: model_clients.into_iter().collect(),
            mcp_clients: mcp_clients.into_iter().collect(),
            endpoints: endpoints.into_iter().collect(),
            tools: tools.into_iter().collect(),
            models: models.into_iter().collect(),
            evidence,
        });
    }
    let mut mcp_servers = vec![];
    for c in MCP_CONFIGS {
        let Ok(text) = std::fs::read_to_string(root.join(c)) else { continue };
        let text = geo_discover::mcp_wrap::unwrapped_text(&text); // as it was before `geo mcp wrap` (ADR-0053)
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            gap(&mut gaps, c.to_string(), "MCP configuration is not valid JSON".into());
            continue;
        };
        let servers =
            v.get("mcpServers").or_else(|| v.get("servers")).and_then(|x| x.as_object()).cloned().unwrap_or_default();
        for (name, sv) in servers {
            if let Some(url) = sv.get("url").and_then(|u| u.as_str()) {
                mcp_servers.push(format!("{name} ({url})"));
            } else if let Some(cmd) = sv.get("command").and_then(|u| u.as_str()) {
                mcp_servers.push(format!("{name} (stdio: {cmd})"));
                gap(
                    &mut gaps,
                    format!("{c}: {name}"),
                    "stdio MCP servers are launched by the client; their traffic is not observed yet".into(),
                );
            }
        }
    }
    AgentDiscovery { agents, mcp_servers, undeclared_endpoints: undeclared.into_iter().collect(), gaps }
}
