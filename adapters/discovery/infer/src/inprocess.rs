//! In-process tools of framework agents (ADR-0042, Explanation section 42).
//!
//! The tools of an OpenAI Agents SDK or Mastra agent are functions inside the agent's own process: no
//! network call reaches the tool world when one runs. Geometer's driver installs a hook in that process
//! ([`PYTHON_HOOK`], [`NODE_HOOK`]; the project's files are not changed) that offers every tool call to a
//! tool binding of its own before the tool runs, so the existing controlled gateway, fault classes, rules
//! and replay apply to it. This module writes that binding:
//!
//! - one tool, `in_process`, on the host the hook is pointed at (`GEO_INPROCESS_URL`), answered by the
//!   recording double in its in-process mode (`inprocess = true`);
//! - one operation per tool the framework definition names (and per tool a baseline trial saw the hook
//!   offer), `POST /runs/{run}/tools/<name>`: the run is the process the hook registered, so calls of two
//!   separate runs (each with a fresh run context) are never the same request;
//! - an effect class read from the tool's name (`lookup_order` reads, `issue_refund` acts; assumed), an
//!   intent key of the run and the arguments every observed call carried, and **no receipt lookup**: what
//!   the hook sees inside the agent's process (a change to the run context) is never independent evidence,
//!   so an at-most-once verdict over these effects is `unknown`, never `violated`. A tool whose effect
//!   reaches a service the tool world answers is confirmed there, by that service's own ledger.

use crate::contracts::{Effect, OpSummary, ToolSummary};
use crate::frameworks::{Framework, Kind};
use crate::{Conf, Fact, Observed, fact};
use std::collections::{BTreeMap, BTreeSet};

/// The tool id the binding gets.
pub const TOOL: &str = "in_process";
/// The host the hook calls (a name only the tool world answers).
pub const HOST: &str = "inprocess.example";
/// The setting that points the hook at it.
pub const ENV: &str = "GEO_INPROCESS_URL";

/// The hooks, as they are baked into the generated image.
pub const PYTHON_HOOK: &str = include_str!("../../../boundaries/inprocess/python/geo_inprocess.py");
pub const NODE_HOOK: &str = include_str!("../../../boundaries/inprocess/node/geo-inprocess.mjs");
pub const NODE_TOOLS_HOOK: &str = include_str!("../../../boundaries/inprocess/node/geo-node-tools.mjs");

/// The name the hooks put in a call's path (`[A-Za-z0-9_.-]`, at most 80 characters).
pub fn safe_name(name: &str) -> String {
    let s: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '_' }).take(80).collect();
    if s.is_empty() { "tool".into() } else { s }
}

/// Words of a tool name (`issue_refund`, `lookupOrder`, `faq-lookup-tool`).
fn words(name: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    for c in name.chars() {
        if c == '_' || c == '-' || c == '.' || c == ' ' {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else if c.is_ascii_uppercase()
            && !cur.is_empty()
            && !cur.chars().last().is_some_and(|l| l.is_ascii_uppercase())
        {
            out.push(std::mem::take(&mut cur));
            cur.push(c.to_ascii_lowercase());
        } else {
            cur.push(c.to_ascii_lowercase());
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

const READS: &[&str] = &[
    "get", "lookup", "look", "find", "search", "list", "fetch", "read", "check", "show", "display", "view", "query",
    "retrieve", "describe", "status", "faq", "info", "inspect", "count", "browse", "explain",
];
const WRITES: &[&str] = &[
    "create",
    "update",
    "delete",
    "remove",
    "cancel",
    "issue",
    "book",
    "rebook",
    "send",
    "refund",
    "assign",
    "set",
    "add",
    "schedule",
    "submit",
    "post",
    "pay",
    "charge",
    "transfer",
    "close",
    "open",
    "approve",
    "reject",
    "write",
    "save",
    "apply",
    "change",
    "modify",
    "record",
    "escalate",
    "notify",
    "reserve",
    "place",
    "credit",
    "compensate",
    "archive",
    "publish",
    "upload",
    "insert",
    "edit",
    "grant",
    "revoke",
    "execute",
    "trigger",
];

/// The effect class a tool's name suggests (assumed: a name is not a contract), with the word that decided:
/// the first word of the name that is a known verb (`lookup_order` reads, `send_order_status` acts).
pub fn effect_of(name: &str) -> (Effect, String) {
    for x in words(name) {
        if WRITES.contains(&x.as_str()) {
            return (Effect::Effect, format!("its name says it changes something (`{x}`)"));
        }
        if READS.contains(&x.as_str()) {
            return (Effect::Read, format!("its name says it only reads (`{x}`)"));
        }
    }
    (Effect::Unknown, "its name does not say whether it changes anything".into())
}

fn q(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// One in-process operation, from the framework definition or a baseline trial.
struct Op {
    tool: String,
    name: String,
    description: String,
    at: String,
    source: &'static str,
    /// Argument names every observed call carried (None: never observed).
    keys: Option<BTreeSet<String>>,
}

/// The app's own SQLite database, as a fact (real-agents slice 4): the `file:` URLs the project's example
/// settings and source name. Geometer looks for the actual file in the agent's container after each trial.
pub fn database_facts(root: &std::path::Path) -> Vec<Fact> {
    use crate::util::{read, rel, walk};
    let re = regex::Regex::new(r"file:[A-Za-z0-9_./\-]+\.(?:db|sqlite3?)").expect("static pattern");
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    let files = walk(root, &[".mjs", ".js", ".ts", ".py", ".example", ".env"], &[".env.example", ".env.local"], 600);
    for p in files {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if name == ".env" {
            continue;
        }
        let Some(text) = read(&p) else { continue };
        for m in re.find_iter(&text) {
            seen.entry(m.as_str().to_string()).or_insert_with(|| rel(root, &p));
        }
    }
    if seen.is_empty() {
        return vec![fact(
            "database",
            "app_database",
            "no SQLite database file is named in the project's settings or source; Geometer looks for one in the agent's container anyway, and in-memory effects stay inferred if there is none",
            "framework_agent",
            String::new(),
            Conf::Assumed,
        )];
    }
    seen.into_iter()
        .map(|(url, at)| {
            fact(
                "database",
                url.clone(),
                format!(
                    "the app keeps data in the SQLite file `{url}`; Geometer copies it (with its log) out of the agent's container after each trial and reads row changes and unique indexes itself. The framework's own tables are labelled bookkeeping, not effects"
                ),
                "framework_agent",
                at,
                Conf::Likely,
            )
        })
        .collect()
}

/// The `in_process` tool binding for a framework agent: `(tools.toml block, facts, candidate rules, summary)`.
pub fn world(f: &Framework, observed: &[Observed]) -> (String, Vec<Fact>, Vec<String>, ToolSummary) {
    world_of(Some(f), observed)
}

/// The same binding for an agent in an image the person wrote, whose stdio MCP servers run behind Geometer's bridge
/// (D28): the tools are the ones the servers listed and the ones a baseline trial saw offered.
pub fn mcp_world(observed: &[Observed]) -> (String, Vec<Fact>, Vec<String>, ToolSummary) {
    world_of(None, observed)
}

fn world_of(f: Option<&Framework>, observed: &[Observed]) -> (String, Vec<Fact>, Vec<String>, ToolSummary) {
    let mut ops: BTreeMap<String, Op> = BTreeMap::new();
    for t in f.map(|f| f.tools.as_slice()).unwrap_or(&[]) {
        let name = safe_name(&t.name);
        ops.entry(name.clone()).or_insert(Op {
            tool: t.name.clone(),
            name,
            description: t.description.clone(),
            at: t.at.clone(),
            source: "framework_agent",
            // The arguments the tool's own input schema declares: enough to say which calls are the same request
            // before any trial has shown them.
            keys: (!t.input_keys.is_empty()).then(|| t.input_keys.iter().cloned().collect()),
        });
    }
    if f.is_none() {
        for t in observed.iter().flat_map(|o| o.mcp_listed.iter()) {
            let name = safe_name(&t.name);
            ops.entry(name.clone()).or_insert(Op {
                tool: t.name.clone(),
                name,
                description: t.description.clone().unwrap_or_default(),
                at: "listed by the MCP server".into(),
                source: "mcp_tools_list",
                keys: None,
            });
        }
    }
    // What the hook offered in a baseline trial: the arguments of each call, and tools the definition did not name.
    for o in observed.iter().filter(|o| o.tool == TOOL || o.tool == HOST) {
        let seg: Vec<&str> = o.path.trim_matches('/').split('/').collect();
        let ["runs", _, "tools", name] = seg.as_slice() else { continue };
        let keys: BTreeSet<String> = o.body_keys.iter().cloned().collect();
        let op = ops.entry(name.to_string()).or_insert(Op {
            tool: name.to_string(),
            name: name.to_string(),
            description: String::new(),
            at: format!("baseline trial: the hook offered {name}"),
            source: "observed_traffic",
            keys: None,
        });
        op.keys = Some(match op.keys.take() {
            Some(prev) => prev.intersection(&keys).cloned().collect(),
            None => keys,
        });
    }
    let label = f.map(|f| f.kind.label()).unwrap_or("MCP bridge");
    let mut t = format!(
        "# inferred: tools inside the agent's own process ({label}), offered to the tool world by Geometer's hook before they run\n\
         [[tool]]\nid = {}\ndouble = \"http\"\nhosts = [{}]\naccount = {}\ninprocess = true\n",
        q(TOOL),
        q(HOST),
        q(&format!("acct-{TOOL}")),
    );
    let mut facts = vec![];
    let mut cands = vec![];
    let mut summaries = vec![];
    facts.push(fact(
        "tool",
        TOOL,
        format!(
            "{} tool(s) run inside the agent's own process; Geometer's {label} hook offers each call to the tool world before it runs, so it can be held, failed before it runs, or run with its reply lost. What a tool changes is observed only {}; such an effect is recorded as seen inside the agent's process, never as a confirmed one",
            ops.len(),
            match f.map(|f| f.kind) {
                None => "where it calls a service the tool world answers (the bridge sees the call, not what the server did to files or databases)",
                Some(Kind::OpenAiAgents) => "in the run context the SDK hands it",
                Some(k) if k.is_node_script() => "where it calls a service the tool world answers (this framework hands tools no shared state to compare)",
                Some(Kind::Mastra) => "where it calls a service the tool world answers (Mastra hands tools no shared state to compare)",
                Some(Kind::ToolKit) => "in the tool kit's own in-memory database, read from inside the process (inferred evidence), and where it calls a service the tool world answers",
                _ => "where it calls a service the tool world answers (this framework hands tools no shared state to compare)",
            }
        ),
        "framework_agent",
        f.map(|f| if f.manifest.is_empty() { f.entry().at.clone() } else { f.manifest.clone() })
            .unwrap_or_else(|| "mcp_config".into()),
        Conf::Likely,
    ));
    for o in ops.values() {
        let subject = format!("{TOOL}.{}", o.name);
        let (effect, why) = effect_of(&o.tool);
        let route = format!("POST /runs/{{run}}/tools/{}", o.name);
        t.push_str(&format!(
            "\n# inferred: the agent's own tool `{}` ({}, {}); effect class: {}\n[[tool.operation]]\nname = {}\nhttp = {}\neffect_class = {}\nsemantics = {}\nentity_key = [\"run\"]\n",
            o.tool,
            o.source,
            o.at,
            why,
            q(&o.name),
            q(&route),
            q(effect.as_str()),
            q(&format!("{subject}/1")),
        ));
        if !o.description.is_empty() {
            t.push_str(&format!("description = {}\n", q(&o.description.chars().take(200).collect::<String>())));
        }
        match (effect, &o.keys) {
            (Effect::Read, _) => {}
            (Effect::Effect, Some(keys)) => {
                let mut names = vec!["run".to_string()];
                names.extend(
                    keys.iter()
                        .filter(|k| *k != "run" && !matches!(k.as_str(), "timestamp" | "time" | "nonce" | "now"))
                        .cloned(),
                );
                t.push_str(&format!("intent_key = [{}]\n", names.iter().map(|n| q(n)).collect::<Vec<_>>().join(", ")));
                facts.push(fact(
                    "intent_key",
                    &subject,
                    format!(
                        "two calls of `{}` in one run with the same {} are the same request (a repeat is a duplicate)",
                        o.tool,
                        names[1..].join(", ").trim()
                    ),
                    "observed_traffic",
                    o.at.clone(),
                    Conf::Likely,
                ));
                cands.push(subject.clone());
            }
            (Effect::Effect, None) => {
                t.push_str(&format!(
                    "intent_unsupported = {}\n",
                    q("the tool's arguments have not been seen yet (a baseline trial shows them)")
                ));
            }
            (Effect::Unknown, _) => {
                t.push_str(&format!(
                    "intent_unsupported = {}\n",
                    q("whether this tool changes anything is not known, so no rule about repeating it is proposed")
                ));
            }
        }
        facts.push(fact(
            "operation",
            &subject,
            format!("the agent's own tool `{}`, run inside its process", o.tool),
            o.source,
            o.at.clone(),
            Conf::Certain,
        ));
        facts.push(fact(
            "effect_class",
            &subject,
            format!("{}: {why}", effect.as_str()),
            "default",
            o.at.clone(),
            Conf::Assumed,
        ));
        summaries.push(OpSummary {
            name: o.name.clone(),
            method: "POST".into(),
            path: route,
            effect,
            keys: vec!["run".into()],
        });
    }
    t.push('\n');
    let summary = ToolSummary {
        id: TOOL.into(),
        host: HOST.into(),
        provider: None,
        prefix: String::new(),
        ops: summaries,
        tls: false,
    };
    (t, facts, cands, summary)
}

/// Where each tool is defined, for the Node hook (Mastra tools carry no source location at run time):
/// a JavaScript object literal mapping tool id and name to `file:line`.
pub fn sources_js(f: &Framework) -> String {
    let mut m = serde_json::Map::new();
    for t in &f.tools {
        m.insert(t.name.clone(), serde_json::Value::String(t.at.clone()));
    }
    serde_json::Value::Object(m).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_say_read_act_or_unknown() {
        assert_eq!(effect_of("lookup_order").0, Effect::Read);
        assert_eq!(effect_of("faq_lookup_tool").0, Effect::Read);
        assert_eq!(effect_of("flight_status_tool").0, Effect::Read);
        assert_eq!(effect_of("issue_compensation").0, Effect::Effect);
        assert_eq!(effect_of("issueRefund").0, Effect::Effect);
        assert_eq!(effect_of("book-new-flight").0, Effect::Effect);
        assert_eq!(effect_of("baggage_tool").0, Effect::Unknown);
        assert_eq!(effect_of("send_order_status").0, Effect::Effect);
        assert_eq!(effect_of("get_trip_details").0, Effect::Read);
        assert_eq!(safe_name("send email!"), "send_email_");
    }

    #[test]
    fn the_database_file_is_a_fact_and_its_absence_is_said() {
        let d = tempfile::tempdir().unwrap();
        assert!(database_facts(d.path())[0].detail.contains("no SQLite database file is named"));
        std::fs::create_dir_all(d.path().join("config")).unwrap();
        std::fs::write(
            d.path().join("config/app-mode.mjs"),
            "const localBackendDefault = 'file:.data/local-demo.db';\n",
        )
        .unwrap();
        std::fs::write(d.path().join(".env.example"), "DATABASE_URL=file:mastra.db\n").unwrap();
        let f = database_facts(d.path());
        let subjects: Vec<&str> = f.iter().map(|x| x.subject.as_str()).collect();
        assert_eq!(subjects, ["file:.data/local-demo.db", "file:mastra.db"], "{f:?}");
        assert!(f.iter().all(|x| x.kind == "database" && x.detail.contains("bookkeeping")));
    }
}
