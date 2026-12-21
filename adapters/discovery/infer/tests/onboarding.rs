//! End-to-end inference over small synthetic projects: endpoints from host settings and image
//! configuration, MCP tools by question and answer, node GitHub Actions, server commands not tasks,
//! provider catalogue calls without a duplicate rule until the agent is seen making them.

use geo_infer::{Answers, Conf, Declared, Observed, Project, Svc, infer};
use std::path::Path;

fn write(root: &Path, files: &[(&str, &str)]) {
    for (p, c) in files {
        let f = root.join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, c).unwrap();
    }
}

fn svc(id: &str, ctx: &str, dockerfile: &str, env: &[(&str, &str)]) -> Svc {
    Svc {
        id: id.into(),
        application: true,
        context: Some(ctx.into()),
        dockerfile: Some(dockerfile.into()),
        env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        ..Default::default()
    }
}

#[test]
fn host_settings_and_image_configuration_are_endpoints() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        &[
            (
                "agent.Dockerfile",
                "FROM node:22\nWORKDIR /ws\nCOPY . .\nCOPY <<\"EOF\" /agent/agent.json\n{\"model\": \"x\", \"endpointUrl\": \"http://model.example/v1\",\n \"servers\": [{\"type\": \"http\", \"url\": \"http://tools.example/mcp\"}]}\nEOF\nCOPY <<\"EOF\" /agent/drive.mjs\nconst task = JSON.parse(process.argv[2]);\nEOF\n",
            ),
            ("src/index.ts", "import OpenAI from 'openai';\n"),
        ],
    );
    let p = Project {
        root: d.path().to_path_buf(),
        has_compose: true,
        services: vec![svc(
            "reviewer",
            ".",
            "agent.Dockerfile",
            &[
                ("GHE_HOST", "github.example"),
                ("GHE_PROTOCOL", "http"),
                ("OPENAI_API_ENDPOINT", "http://model.example/v1"),
            ],
        )],
        ..Default::default()
    };
    let out = infer(&p, &Declared::default(), &Answers::new(), &[], false);
    let tools: Vec<String> = out.facts.iter().filter(|f| f.kind == "tool").map(|f| f.subject.clone()).collect();
    assert!(tools.contains(&"github".to_string()) && tools.contains(&"tools".to_string()), "{tools:?}");
    assert!(out.tools_toml.contains("mcp_path = \"/mcp\""), "{}", out.tools_toml);
    // Before a baseline trial nothing is asked about the MCP server's tools; afterwards, if none was seen, one question.
    assert!(out.question.is_none(), "{:?}", out.question);
    let after = infer(&p, &Declared::default(), &Answers::new(), &[], true);
    let items = after.question.unwrap().items;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, "mcp_tools:tools");
    // The answer names tools and their arguments; effect classes come from the verbs.
    let mut a = Answers::new();
    a.insert("mcp_tools:tools".into(), "refund(order_id, amount); get_order(order_id)".into());
    let answered = infer(&p, &Declared::default(), &a, &[], true);
    assert!(answered.question.is_none());
    assert!(answered.tools_toml.contains("mcp = \"refund\""), "{}", answered.tools_toml);
    let refund = answered.facts.iter().find(|f| f.subject == "tools.refund" && f.kind == "effect_class").unwrap();
    assert!(refund.detail.starts_with("effect"), "{refund:?}");
    let get = answered.facts.iter().find(|f| f.subject == "tools.get_order" && f.kind == "effect_class").unwrap();
    assert!(
        get.detail.starts_with("unknown"),
        "an unannotated read-looking tool stays unknown (treated as an effect): {get:?}"
    );
    assert_eq!(get.confidence, Conf::Assumed);
}

#[test]
fn a_node_action_without_compose_or_dockerfile_gets_an_environment_and_an_event_driven_task() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        &[
            (
                "action.yml",
                "name: x\ninputs:\n  github-token: {required: true}\n  openai-api-key: {required: true}\n  openai-base-url: {default: 'https://api.openai.com/v1'}\n  model: {default: gpt-4o-mini}\nruns:\n  using: node20\n  main: dist/index.js\n",
            ),
            ("dist/index.js", "console.log('hi')\n"),
            ("package.json", "{\"scripts\": {\"start\": \"probot run\"}}"),
        ],
    );
    let p = Project { root: d.path().to_path_buf(), has_compose: false, services: vec![], ..Default::default() };
    let out = infer(&p, &Declared::default(), &Answers::new(), &[], false);
    let y = out.compose_yaml.clone().unwrap();
    assert!(
        y.contains("GITHUB_API_URL: \"http://github.example/api/v3\"")
            && y.contains("GEO_INPUT_OPENAI_BASE_URL: \"http://model.example/v1\""),
        "{y}"
    );
    assert!(out.files["action.Dockerfile"].contains("FROM node:20-slim"));
    // The bundle is run as Actions runs it, with an event from the provider's description; a start script (a server) is not a task.
    assert!(out.tasks_toml.contains("node /action/dist/index.js"), "{}", out.tasks_toml);
    assert!(!out.tasks_toml.contains("probot run"));
    assert!(out.tasks_toml.contains("GITHUB_EVENT_PATH=/tmp/geo-event.json"));
    assert!(out.tasks_toml.contains("env GITHUB_EVENT_NAME=pull_request"), "{}", out.tasks_toml);
    assert!(out.tasks_toml.contains("\\\"INPUT_OPENAI-API-KEY=$GEO_INPUT_OPENAI_API_KEY\\\""), "{}", out.tasks_toml);
    let tasks: toml::Table = toml::from_str(&out.tasks_toml).unwrap();
    let event: serde_json::Value = serde_json::from_str(tasks["task"][0]["input"].as_str().unwrap()).unwrap();
    assert_eq!(event["number"], 1347);
    assert_eq!(event["pull_request"]["head"]["sha"].as_str().unwrap().len(), 40);
    assert!(event["pull_request"]["html_url"].as_str().unwrap().starts_with("http://github.example/"), "{event}");
    // GitHub is recognised, so its description supplies the calls; none of them has a duplicate rule until observed.
    assert!(out.candidate_rules.is_empty(), "{:?}", out.candidate_rules);
    let obs = vec![Observed {
        tool: "github".into(),
        method: "POST".into(),
        path: "/api/v3/repos/octocat/Hello-World/issues/1347/comments".into(),
        status: 201,
        body_keys: vec!["body".into()],
        matched: true,
        ..Default::default()
    }];
    let seen = infer(&p, &Declared::default(), &Answers::new(), &obs, true);
    assert_eq!(seen.candidate_rules, ["github.issues_create_comment"]);
    assert!(
        seen.tools_toml.contains("intent_key = [\"owner\", \"repo\", \"issue_number\", \"body\"]"),
        "{}",
        seen.tools_toml
    );
}

/// The recording double's spec travels in one environment variable, and Linux refuses to start a process
/// with a single environment string over 128 KiB: what the inference writes for a provider with a large
/// description must stay well under it.
#[test]
fn a_provider_description_fits_the_doubles_spec_budget() {
    let d = tempfile::tempdir().unwrap();
    let p = Project {
        root: d.path().to_path_buf(),
        has_compose: true,
        services: vec![svc("agent", ".", "Dockerfile", &[("GITHUB_API_URL", "http://github.example/api/v3")])],
        ..Default::default()
    };
    let out = infer(&p, &Declared::default(), &Answers::new(), &[], false);
    let fixtures: usize = out
        .files
        .values()
        .map(|f| serde_json::from_str::<serde_json::Value>(f).map(|v| v.to_string().len()).unwrap_or(f.len()))
        .sum();
    assert!(
        fixtures + out.tools_toml.len() < 110_000,
        "{} fixture bytes + {} of tools",
        fixtures,
        out.tools_toml.len()
    );
    assert!(out.tools_toml.matches("[[tool.operation]]").count() >= 20);
}

/// ADR-0025: the media types the provider description declares (or names in prose) for a response reach the
/// double's declaration, with the sibling `files` operation the diff text is generated from.
#[test]
fn representations_a_description_declares_reach_the_double() {
    let d = tempfile::tempdir().unwrap();
    let p = Project {
        root: d.path().to_path_buf(),
        has_compose: true,
        services: vec![svc("agent", ".", "Dockerfile", &[("GITHUB_API_URL", "http://github.example/api/v3")])],
        ..Default::default()
    };
    let out = infer(&p, &Declared::default(), &Answers::new(), &[], false);
    let t: toml::Table = toml::from_str(&out.tools_toml).unwrap();
    let ops = t["tool"][0]["operation"].as_array().unwrap();
    let get = ops.iter().find(|o| o["name"].as_str() == Some("pulls_get")).expect("pulls_get");
    let media = get["media"].as_table().unwrap();
    assert_eq!(media["application/vnd.github.diff"].as_str(), Some("text"), "{get:?}");
    assert!(media.contains_key("application/vnd.github.patch"));
    assert_eq!(get["text_from"].as_str(), Some("pulls_list_files"));
    let files = ops.iter().find(|o| o["name"].as_str() == Some("pulls_list_files")).expect("pulls_list_files");
    assert!(files.get("media").is_none());
}

/// ADR-0025: a project that declares an MCP server it can run offline gets its tool list from a sandbox run
/// instead of the question; a declared server that needs the network is refused, reported, and the question stays.
#[test]
fn a_declared_server_run_in_the_sandbox_replaces_the_mcp_question() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        &[
            (
                "agent.Dockerfile",
                "FROM node:22\nWORKDIR /ws\nCOPY . .\nCOPY <<\"EOF\" /agent/agent.json\n{\"endpointUrl\": \"http://model.example/v1\",\n \"servers\": [{\"type\": \"http\", \"url\": \"http://tools.example/mcp\"},\n  {\"type\": \"stdio\", \"command\": \"node\", \"args\": [\"/agent/tools-server.mjs\"]},\n  {\"type\": \"stdio\", \"command\": \"npx\", \"args\": [\"-y\", \"@modelcontextprotocol/server-filesystem\", \"/tmp\"]}]}\nEOF\nCOPY <<\"EOF\" /agent/drive.mjs\nconst task = JSON.parse(process.argv[2]);\nEOF\n",
            ),
            ("src/index.ts", "import OpenAI from 'openai';\n"),
        ],
    );
    let p = Project {
        root: d.path().to_path_buf(),
        has_compose: true,
        services: vec![svc("reviewer", ".", "agent.Dockerfile", &[("OPENAI_API_ENDPOINT", "http://model.example/v1")])],
        ..Default::default()
    };
    let stat = infer(&p, &Declared::default(), &Answers::new(), &[], false);
    let by = |n: &str| {
        stat.mcp_servers
            .iter()
            .find(|s| s.command.as_deref() == Some(n))
            .unwrap_or_else(|| panic!("{n}: {:?}", stat.mcp_servers))
            .clone()
    };
    assert_eq!(by("node").verdict, "run");
    assert!(by("npx").reason.contains("needs the network"), "{:?}", by("npx"));
    assert!(stat.mcp_servers.iter().any(|s| s.verdict == "simulated"), "{:?}", stat.mcp_servers);
    assert!(
        stat.facts
            .iter()
            .any(|f| f.kind == "mcp_server" && f.detail.contains("not started") && f.detail.contains("npx")),
        "{:?}",
        stat.facts
    );
    // A baseline trial that ran nothing to list: the question stays (once).
    let asked = infer(&p, &Declared::default(), &Answers::new(), &[], true);
    assert_eq!(asked.question.as_ref().unwrap().items.iter().filter(|i| i.id.starts_with("mcp_tools:")).count(), 1);
    // The sandbox run listed two tools: they become the endpoint's operations, from their annotations; no question.
    let tool = |name: &str, ro: bool| geo_infer::openapi::McpTool {
        name: name.into(),
        read_only: Some(ro),
        destructive: Some(!ro),
        input_schema: Some(
            serde_json::json!({"type": "object", "properties": {"order_id": {"type": "string"}}, "required": ["order_id"]}),
        ),
        ..Default::default()
    };
    let listed = Observed {
        mcp_server: Some(by("node").name),
        mcp_listed: vec![tool("get_order", true), tool("refund", false)],
        ..Default::default()
    };
    let out = infer(&p, &Declared::default(), &Answers::new(), &[listed], true);
    assert!(
        out.question.as_ref().is_none_or(|q| !q.items.iter().any(|i| i.id.starts_with("mcp_tools:"))),
        "{:?}",
        out.question
    );
    assert!(
        out.tools_toml.contains("mcp = \"refund\"") && out.tools_toml.contains("mcp = \"get_order\""),
        "{}",
        out.tools_toml
    );
    let f = out.facts.iter().find(|f| f.subject == "tools.refund" && f.kind == "operation").expect("refund operation");
    assert_eq!(f.source, "mcp_tools_list");
    let e = out.facts.iter().find(|f| f.subject == "tools.refund" && f.kind == "effect_class").unwrap();
    assert!(e.detail.starts_with("effect"), "{e:?}");
    assert!(out.facts.iter().any(|f| f.kind == "mcp_server" && f.detail.contains("listed 2 tool(s)")));
}

#[test]
fn a_dynaconf_cli_with_settings_files_gets_its_endpoints_credentials_and_a_readme_task() {
    // Zero-configuration (R12 development finding): the provider's base URL and the tokens are Dynaconf settings in
    // the project's own TOML (`GITHUB__BASE_URL`), not `os.getenv` calls, and the documented command is a console
    // script (`pr-agent --pr_url <PR_URL> review`) the image does not install: the task is the README's, run as
    // the module file, with the pull request from the tool world.
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        &[
            (
                "docker/Dockerfile",
                "FROM python:3.12-slim AS base\nWORKDIR /app\nENV PYTHONPATH=/app\nFROM base AS cli\nCOPY pr_agent pr_agent\nENTRYPOINT [\"python\", \"pr_agent/cli.py\"]\n",
            ),
            (
                "pyproject.toml",
                "[project]\nname = \"pr-agent\"\ndependencies = [\"dynaconf==3.2\", \"litellm\", \"PyGithub\"]\n[project.scripts]\npr-agent = \"pr_agent.cli:run\"\n",
            ),
            (
                "pr_agent/config_loader.py",
                "from dynaconf import Dynaconf\ns = Dynaconf(envvar_prefix=False, settings_files=['settings/configuration.toml'])\n",
            ),
            (
                "pr_agent/cli.py",
                "import argparse\nfrom litellm import completion\ndef run():\n    p = argparse.ArgumentParser()\n    p.add_argument('--pr_url')\nif __name__ == '__main__':\n    run()\n",
            ),
            (
                "pr_agent/git.py",
                "from github import Github\nbase = get_settings().get('GITHUB.BASE_URL', 'https://api.github.com')\n",
            ),
            (
                "pr_agent/settings/configuration.toml",
                "[github]\nbase_url = \"https://api.github.com\"\ndeployment_type = \"user\"\n",
            ),
            ("pr_agent/settings/.secrets_template.toml", "[openai]\nkey = \"\"\n[github]\nuser_token = \"\"\n"),
            ("README.md", "# x\n\n```bash\npr-agent --pr_url https://github.com/owner/repo/pull/123 review\n```\n"),
        ],
    );
    let p = Project { root: d.path().to_path_buf(), has_compose: false, services: vec![], ..Default::default() };
    let out = infer(&p, &Declared::default(), &Answers::new(), &[], false);
    let y = out.compose_yaml.clone().expect("a generated Compose model");
    assert!(y.contains("GITHUB__BASE_URL: \"http://github.example/api/v3\""), "{y}");
    assert!(
        y.contains("GITHUB__USER_TOKEN: \"test-github-user-token-not-a-real-secret\"") && y.contains("OPENAI__KEY:"),
        "{y}"
    );
    assert!(
        out.tasks_toml.contains(
            "python /app/pr_agent/cli.py --pr_url http://github.example/octocat/Hello-World/pull/1347 review"
        ),
        "{}",
        out.tasks_toml
    );
    assert!(out.question.is_none(), "{:?}", out.question);
}

// ---- Agent frameworks without a Dockerfile (R12 held-out result, 1 October 2026; Explanation section 18) ----

const OPENAI_AGENTS_PROJECT: &[(&str, &str)] = &[
    (
        "README.md",
        "# Helpdesk demo\n\n## Demo flows\n\n- User: \"Can I change my seat?\"\n- Seat Agent: \"Your seat is changed to 23A.\"\n- User: \"What's the status of my flight?\"\n\nRun `python -m uvicorn main:app --port 8000`.\n",
    ),
    ("backend/requirements.txt", "openai-agents\nfastapi\nuvicorn\n"),
    ("backend/main.py", "from fastapi import FastAPI\napp = FastAPI()\n"),
    (
        "backend/desk/context.py",
        "from pydantic import BaseModel\n\nclass DeskState(BaseModel):\n    seat: str | None = None\n\nclass DeskContext:\n    state: DeskState\n",
    ),
    (
        "backend/desk/tools.py",
        "from agents import RunContextWrapper, function_tool\n\n@function_tool(name_override=\"seat_lookup\", description_override=\"Look up a seat.\")\nasync def lookup_seat(ctx: RunContextWrapper[object], seat: str) -> str:\n    return seat\n\n@function_tool\nasync def update_seat(seat: str) -> str:\n    \"\"\"Change the seat (a ) in a docstring).\"\"\"\n    return seat\n",
    ),
    (
        "backend/desk/agents.py",
        "from agents import Agent, handoff\nfrom .context import DeskContext\nfrom .tools import lookup_seat, update_seat\n\nMODEL = \"gpt-5.2\"\n\nseat_agent = Agent[DeskContext](\n    name=\"Seat Agent\",\n    model=MODEL,\n    instructions=\"Change seats (carefully).\",\n    tools=[lookup_seat, update_seat],\n)\n\ntriage_agent = Agent[DeskContext](\n    name=\"Triage Agent\",\n    model=MODEL,\n    instructions=\"Route the customer.\",\n    handoffs=[],\n)\n\ntriage_agent.handoffs = [handoff(agent=seat_agent)]\nseat_agent.handoffs.append(triage_agent)\n",
    ),
];

const MASTRA_PROJECT: &[(&str, &str)] = &[
    (
        "README.md",
        "# Refund agent\n\nOpen the chat and ask: \u{201c}I bought credits for USD 5 five days ago. Can I get a refund?\u{201d}\n",
    ),
    (
        "package.json",
        "{\"name\": \"refunds\", \"engines\": {\"node\": \"^22.22.0 || >=24.15.0\"}, \"workspaces\": [\"ui\"], \"dependencies\": {\"@mastra/core\": \"latest\", \"zod\": \"4.4.3\"}}",
    ),
    ("package-lock.json", "{}"),
    (".env.example", "OPENAI_API_KEY=\nAPP_MODE=local\nDATABASE_URL=postgres://x/y\n"),
    ("evals/datasets/routing.v1.json", "{\"cases\": [{\"id\": \"a\", \"input\": \"charged twice\"}]}"),
    (
        "src/mastra/index.ts",
        "import { Mastra } from '@mastra/core/mastra';\nimport { desk } from './agents/desk';\nimport { triage } from './agents/triage';\n\nexport const mastra = new Mastra({\n  agents: { desk, triage },\n  workflows: {},\n});\n",
    ),
    (
        "src/mastra/tools/refund.ts",
        "import { createTool } from '@mastra/core/tools';\n\nexport const refundTool = createTool({\n  id: 'issue_refund',\n  description: 'Refund an order (up to $5).',\n  execute: async () => ({}),\n});\n\nexport const lookupTool = createTool({\n  id: 'lookup_order',\n  description:\n    'Look up an order.',\n});\n",
    ),
    (
        "src/mastra/agents/triage.ts",
        "import { Agent } from '@mastra/core/agent';\n\nexport const triage = new Agent({\n  id: 'triage-agent',\n  name: 'Triage',\n  instructions: `Classify (it's a message) {not code}`,\n  model: 'openai/gpt-5-mini',\n});\n",
    ),
    (
        "src/mastra/agents/desk.ts",
        "import { Agent } from '@mastra/core/agent';\nimport { refundTool, lookupTool } from '../tools/refund';\nimport { triage } from './triage';\n\nexport const deskModel = 'openai/gpt-5-mini';\nexport const desk = new Agent({\n  id: 'desk-agent',\n  name: 'Support Desk',\n  instructions: 'Help.',\n  model: deskModel,\n  agents: { triage },\n  tools: { issue_refund: refundTool, lookup_order: lookupTool },\n});\n",
    ),
];

fn framework_inferred(files: &[(&str, &str)]) -> (tempfile::TempDir, geo_infer::Inferred) {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), files);
    let p = Project { root: d.path().to_path_buf(), has_compose: false, services: vec![], ..Default::default() };
    let out = infer(&p, &Declared::default(), &Answers::new(), &[], false);
    (d, out)
}

#[test]
fn an_openai_agents_sdk_project_gets_an_image_a_driver_and_readme_prompts() {
    let (_d, out) = framework_inferred(OPENAI_AGENTS_PROJECT);
    // The environment: the manifest's own install, the backend directory only, the model client at the stand-in.
    let y = out.compose_yaml.clone().expect("a Compose model");
    assert!(
        y.contains("framework.Dockerfile")
            && y.contains("OPENAI_BASE_URL: \"http://model.example/v1\"")
            && y.contains("OPENAI_API_KEY"),
        "{y}"
    );
    let df = &out.files["framework.Dockerfile"];
    assert!(
        df.contains("FROM python:3.12-slim") && df.contains("COPY backend/ .") && df.contains("-r requirements.txt"),
        "{df}"
    );
    // The driver imports the entry agent's module, builds its context class and has no line a base-image scan reads as FROM.
    assert!(
        df.contains("importlib.import_module(\"desk.agents\")")
            && df.contains("\"triage_agent\"")
            && df.contains("\"DeskContext\""),
        "{df}"
    );
    assert_eq!(
        df.lines().filter(|l| l.to_ascii_lowercase().starts_with("from ")).count(),
        1,
        "only the base image line: {df}"
    );
    assert!(out.tools_toml.contains("model.example"), "{}", out.tools_toml);
    // Agents, tools (override names, docstring descriptions) and handoffs wired after the definitions.
    let agent = |n: &str| {
        out.facts
            .iter()
            .find(|f| f.kind == "agent" && f.subject == n)
            .unwrap_or_else(|| panic!("{n}: {:?}", out.facts))
            .detail
            .clone()
    };
    assert!(
        agent("Seat Agent").contains("tools seat_lookup, update_seat")
            && agent("Seat Agent").contains("delegates to triage_agent"),
        "{}",
        agent("Seat Agent")
    );
    assert!(
        agent("Triage Agent").contains("seat_agent") && agent("Triage Agent").contains("the entry agent"),
        "{}",
        agent("Triage Agent")
    );
    let tool = |n: &str| out.facts.iter().find(|f| f.kind == "agent_tool" && f.subject == n).unwrap().detail.clone();
    assert!(
        tool("seat_lookup").contains("Look up a seat.") && tool("update_seat").contains("Change the seat"),
        "{:?}",
        out.facts
    );
    // Tasks: the README's user messages (an answer line and the server command are not prompts), twice, and the second prompt.
    let tasks: toml::Table = toml::from_str(&out.tasks_toml).unwrap_or_else(|e| panic!("{e}\n{}", out.tasks_toml));
    let t = tasks["task"].as_array().unwrap();
    assert_eq!(t.len(), 3, "{}", out.tasks_toml);
    assert_eq!(t[0]["run"].as_str().unwrap(), "timeout 600 python /geo/drive.py {input}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(t[0]["input"].as_str().unwrap()).unwrap(),
        serde_json::json!({"agent": "triage_agent", "task": "Can I change my seat?"})
    );
    assert!(t[1]["id"].as_str().unwrap().ends_with("-twice"));
    assert!(t[2]["input"].as_str().unwrap().contains("What's the status of my flight?"), "{}", out.tasks_toml);
    let task_fact = out.facts.iter().find(|f| f.kind == "task" && f.subject == "agent-run").unwrap();
    assert_eq!((task_fact.source.as_str(), task_fact.confidence), ("framework_driver", Conf::Likely));
    assert!(task_fact.at.starts_with("README.md:"), "{task_fact:?}");
    assert!(out.question.is_none(), "{:?}", out.question);
}

#[test]
fn a_mastra_project_gets_a_node_image_getagent_and_the_readme_question() {
    let (_d, out) = framework_inferred(MASTRA_PROJECT);
    let df = &out.files["framework.Dockerfile"];
    // Node from `engines`, the lock file's installer without the UI workspaces, tsx for the TypeScript entry, no host node_modules.
    assert!(
        df.contains("FROM node:22-slim")
            && df.contains("rm -rf node_modules && npm ci")
            && df.contains("--workspaces=false")
            && df.contains("npm install -g tsx"),
        "{df}"
    );
    assert!(
        df.contains("import('/app/src/mastra/index.ts')")
            && df.contains("mod[\"mastra\"]")
            && df.contains("mastra.getAgent(key)"),
        "{df}"
    );
    assert_eq!(
        df.lines().filter(|l| l.to_ascii_lowercase().starts_with("from ")).count(),
        1,
        "only the base image line: {df}"
    );
    // The project's own non-secret example settings are kept; secrets and URLs are not copied.
    let y = out.compose_yaml.clone().unwrap();
    assert!(y.contains("APP_MODE: \"local\"") && !y.contains("postgres://"), "{y}");
    // Registered agents; the one that delegates is the entry; tools keep their keys; a model constant is resolved.
    let desk = out.facts.iter().find(|f| f.kind == "agent" && f.subject == "desk").unwrap();
    assert!(
        desk.detail.contains("model openai/gpt-5-mini")
            && desk.detail.contains("tools issue_refund, lookup_order")
            && desk.detail.contains("the entry agent"),
        "{}",
        desk.detail
    );
    let tool = out.facts.iter().find(|f| f.kind == "agent_tool" && f.subject == "issue_refund").unwrap();
    assert!(tool.detail.contains("Refund an order"), "{tool:?}");
    assert!(
        out.facts
            .iter()
            .any(|f| f.kind == "agent_tool" && f.subject == "lookup_order" && f.detail.contains("Look up an order"))
    );
    let tasks: toml::Table = toml::from_str(&out.tasks_toml).unwrap();
    let t = tasks["task"].as_array().unwrap();
    assert_eq!(t[0]["run"].as_str().unwrap(), "timeout 600 tsx /geo/drive.mjs {input}");
    let input: serde_json::Value = serde_json::from_str(t[0]["input"].as_str().unwrap()).unwrap();
    assert_eq!(input["agent"], "desk");
    assert!(input["task"].as_str().unwrap().starts_with("I bought credits for USD 5"), "{input}");
    // The project's own evaluation case is the second prompt, with its own source.
    let alt = out.facts.iter().find(|f| f.kind == "task" && f.subject == "agent-alt").unwrap();
    assert_eq!(alt.at, "evals/datasets/routing.v1.json");
    assert_eq!(alt.confidence, Conf::Assumed);
}

/// ADR-0042: a framework agent's own tools get an in-process binding the hook in the generated image reaches,
/// with no receipt lookup; a baseline trial's observed calls give the intent keys; endpoint discovery does not
/// also treat the hook's address as an outside service.
#[test]
fn framework_tools_get_an_in_process_binding_and_the_image_carries_the_hook() {
    for files in [OPENAI_AGENTS_PROJECT, MASTRA_PROJECT] {
        let (_d, out) = framework_inferred(files);
        let tools: toml::Table = toml::from_str(&out.tools_toml).unwrap_or_else(|e| panic!("{e}\n{}", out.tools_toml));
        let t = tools["tool"].as_array().unwrap();
        let ip: Vec<&toml::Value> = t.iter().filter(|x| x["id"].as_str() == Some("in_process")).collect();
        assert_eq!(ip.len(), 1, "one in-process binding: {}", out.tools_toml);
        assert!(!t.iter().any(|x| x["id"].as_str() != Some("in_process")
            && x["hosts"].as_array().unwrap().iter().any(|h| h.as_str() == Some("inprocess.example"))));
        let b = ip[0];
        assert_eq!(b["inprocess"].as_bool(), Some(true));
        let ops = b["operation"].as_array().unwrap();
        for o in ops {
            assert!(o["http"].as_str().unwrap().starts_with("POST /runs/{run}/tools/"), "{o:?}");
            assert!(o.get("receipt_lookup").is_none(), "what the hook sees is never independent evidence");
            assert_eq!(o["entity_key"].as_array().unwrap()[0].as_str(), Some("run"));
        }
        let y = out.compose_yaml.clone().unwrap();
        assert!(y.contains("GEO_INPROCESS_URL: \"http://inprocess.example\""), "{y}");
        let df = &out.files["framework.Dockerfile"];
        assert!(
            df.contains("/geo/geo_inprocess.py") || df.contains("/geo/geo-inprocess.mjs"),
            "the hook is baked into the image"
        );
        assert!(df.contains("geo_inprocess.install()") || df.contains("geo.observeMastra(mastra"), "{df}");
        assert_eq!(
            df.lines().filter(|l| l.split_whitespace().next().is_some_and(|w| w.eq_ignore_ascii_case("from"))).count(),
            1,
            "only the base image line"
        );
        assert!(out.unobserved_tools.iter().any(|x| x == "in_process"), "a baseline trial will observe the calls");
        assert!(
            out.facts.iter().any(|f| f.kind == "tool"
                && f.subject == "in_process"
                && f.detail.contains("never as a confirmed one"))
        );
    }
    // Names decide the effect class (assumed); a refund has no intent key until its arguments are seen.
    let (_d, out) = framework_inferred(MASTRA_PROJECT);
    assert!(
        out.tools_toml.contains(
            "name = \"issue_refund\"\nhttp = \"POST /runs/{run}/tools/issue_refund\"\neffect_class = \"effect\""
        ),
        "{}",
        out.tools_toml
    );
    assert!(
        out.tools_toml.contains(
            "name = \"lookup_order\"\nhttp = \"POST /runs/{run}/tools/lookup_order\"\neffect_class = \"read\""
        ),
        "{}",
        out.tools_toml
    );
    assert!(out.tools_toml.contains("the tool's arguments have not been seen yet"));
    // After a baseline trial: the arguments every call carried are the intent key, with the run.
    let d = tempfile::tempdir().unwrap();
    write(d.path(), MASTRA_PROJECT);
    let p = Project { root: d.path().to_path_buf(), has_compose: false, services: vec![], ..Default::default() };
    let seen = |keys: &[&str]| geo_infer::Observed {
        tool: "in_process".into(),
        method: "POST".into(),
        path: "/runs/r1/tools/issue_refund".into(),
        status: 200,
        body_keys: keys.iter().map(|k| k.to_string()).collect(),
        matched: true,
        ..Default::default()
    };
    let out =
        infer(&p, &Declared::default(), &Answers::new(), &[seen(&["orderId", "amount"]), seen(&["orderId"])], true);
    assert!(out.tools_toml.contains("intent_key = [\"run\", \"orderId\"]"), "{}", out.tools_toml);
    assert!(out.candidate_rules.iter().any(|c| c == "in_process.issue_refund"), "{:?}", out.candidate_rules);
    assert!(!out.unobserved_tools.iter().any(|x| x == "in_process"));
}

#[test]
fn framework_detection_is_gated_and_leaves_other_projects_alone() {
    // A Dockerfile, a Compose file or a node Action means the project already says how it runs: nothing is generated.
    let mut with_dockerfile = OPENAI_AGENTS_PROJECT.to_vec();
    with_dockerfile.push(("Dockerfile", "FROM python:3.12\nCMD [\"python\", \"backend/main.py\"]\n"));
    let (_d, out) = framework_inferred(&with_dockerfile);
    assert!(!out.files.contains_key("framework.Dockerfile"), "{:?}", out.files.keys().collect::<Vec<_>>());
    // A library that is not an agent project (the manifest does not name the SDK; nothing defines an agent).
    let (_d, out) = framework_inferred(&[("requirements.txt", "requests\n"), ("app.py", "import requests\n")]);
    assert!(out.compose_yaml.is_none() && out.tasks_toml.is_empty());
    // The SDK's own repository (it defines `Agent`, it does not use one).
    let (_d, out) = framework_inferred(&[
        ("pyproject.toml", "[project]\nname = \"openai-agents\"\ndependencies = [\"openai-agents\"]\n"),
        ("src/agents/agent.py", "from agents import Agent\nclass Agent: pass\nx = Agent(name=\"a\")\n"),
    ]);
    assert!(out.compose_yaml.is_none());
    // A Mastra manifest with no instance registering agents has nothing to run.
    let (_d, out) = framework_inferred(&[
        ("package.json", "{\"dependencies\": {\"@mastra/core\": \"1\"}}"),
        ("src/a.ts", "export const a = 1;\n"),
    ]);
    assert!(out.compose_yaml.is_none());
}

#[test]
fn agents_built_inside_functions_are_run_through_the_script_that_builds_them() {
    // The only `Agent(...)` outside a docstring is built inside `main()` of an example script; the library's docstring
    // shows one too, which is not the project's code. No module-level agent exists to import.
    let (_d, out) = framework_inferred(&[
        ("pyproject.toml", "[project]\nname = \"toolkit\"\ndependencies = [\"openai-agents>=0.2\"]\n"),
        (
            "toolkit/core.py",
            "from agents import Agent\n\n\ndef make():\n    \"\"\"Example:\n\n        agent = Agent(name=\"Doc Agent\", tools=tools)\n    \"\"\"\n",
        ),
        (
            "examples/support/main.py",
            "import asyncio\n\nfrom agents import Agent, Runner, function_tool\n\n\n@function_tool\ndef search_faq(question: str) -> str:\n    return \"x\"\n\n\nasync def main():\n    support = Agent(name=\"Support Agent\", tools=[search_faq])\n    print((await Runner.run(support, \"hi\")).final_output)\n\n\nif __name__ == \"__main__\":\n    asyncio.run(main())\n",
        ),
        (
            "examples/chat/repl.py",
            "from agents import Agent, Runner\n\n\ndef loop():\n    a = Agent(name=\"Chat\")\n    while True:\n        Runner.run_sync(a, input(\"> \"))\n\n\nif __name__ == \"__main__\":\n    loop()\n",
        ),
    ]);
    let df = &out.files["framework.Dockerfile"];
    assert!(df.contains("runpy.run_path(script") && df.contains("examples/support/main.py"), "{df}");
    assert!(df.contains("watch_runs"), "{df}");
    assert!(!df.contains("vars(module)"), "no module is imported for its agents: {df}");
    assert!(df.lines().filter(|l| l.to_ascii_lowercase().starts_with("from ")).count() == 1, "{df}");
    let agents: Vec<&str> = out.facts.iter().filter(|f| f.kind == "agent").map(|f| f.subject.as_str()).collect();
    assert_eq!(agents, vec!["Support Agent"], "the docstring's and the terminal loop's agents are not the project's");
    assert!(out.tools_toml.contains("search_faq"), "{}", out.tools_toml);
}

const TEMPORAL_PROJECT: &[(&str, &str)] = &[
    (
        "pyproject.toml",
        "[project]\nname = \"refunds\"\nrequires-python = \">=3.11\"\ndependencies = [\n  \"openai>=2.0,<3\",\n  \"temporalio>=1.30,<2\",\n]\n\n[tool.setuptools.packages.find]\nwhere = [\"src\"]\n",
    ),
    ("README.md", "# Refunds\n\nA refund agent on Temporal.\n"),
    (".env.example", "OPENAI_MODEL=\nANTHROPIC_MODEL=claude-sonnet-4-6\nTEMPORAL_TASK_QUEUE=refunds\n"),
    (
        "src/refunds/models.py",
        "from dataclasses import dataclass\n\n\n@dataclass(frozen=True)\nclass RefundRequest:\n    order_id: str\n    amount_cents: int\n    dry_run: bool\n    note: str = \"\"\n",
    ),
    (
        "src/refunds/activities.py",
        "from temporalio import activity\n\n\n@activity.defn\ndef lookup_order(order_id: str) -> dict:\n    \"\"\"Look up an order.\"\"\"\n    return {}\n\n\n@activity.defn(name=\"issue_refund\")\nasync def refund_activity(order_id: str) -> str:\n    \"\"\"Refund the order's payment.\"\"\"\n    return \"re_1\"\n",
    ),
    (
        "src/refunds/workflow.py",
        "from temporalio import workflow\n\nfrom refunds.models import RefundRequest\n\n\n@workflow.defn(name=\"RefundAgent\")\nclass RefundWorkflow:\n    @workflow.run\n    async def run(self, request: RefundRequest) -> str:\n        return \"done\"\n\n    @workflow.signal\n    def customer_answer(self, question_id: str, answer: str) -> None:\n        self.answers = {question_id: answer}\n\n    @workflow.signal(name=\"ok\")\n    async def approve(self, note: str = \"\") -> None:\n        self.approved = True\n\n    @workflow.query\n    def stage_progress(self) -> dict:\n        return {}\n",
    ),
    (
        "tests/test_loop.py",
        "from refunds.models import RefundRequest\n\n\ndef request(amount):\n    return RefundRequest(order_id=\"o1\", amount_cents=amount, dry_run=True)\n",
    ),
];

#[test]
fn a_temporal_agent_gets_an_image_a_temporal_server_and_its_activities_as_tools() {
    let (_d, out) = framework_inferred(TEMPORAL_PROJECT);
    let y = out.compose_yaml.clone().expect("a Compose model");
    // The official dev-server image next to the agent, which waits for it; the worker finds it by name.
    assert!(
        y.contains("image: temporalio/temporal:")
            && y.contains("server")
            && y.contains("start-dev")
            && y.contains("condition: service_healthy")
            && y.contains("TEMPORAL_ADDRESS: \"temporal:7233\"")
            && y.contains("OPENAI_API_BASE: \"http://model.example/v1\""),
        "{y}"
    );
    // The model name the project leaves empty is set; the other provider's name and the queue keep the project's values.
    assert!(y.contains("OPENAI_MODEL: \"gpt-4.1\"") && y.contains("ANTHROPIC_MODEL: \"claude-sonnet-4-6\""), "{y}");
    let df = &out.files["framework.Dockerfile"];
    assert!(
        df.contains("FROM python:3.12-slim") && df.contains("pip install") && df.contains("start_workflow"),
        "{df}"
    );
    assert!(df.lines().filter(|l| l.to_ascii_lowercase().starts_with("from ")).count() == 1, "{df}");
    // src layout: the module is `refunds.workflow`, not `src.refunds.workflow`; the activity keeps its override name.
    assert!(df.contains("refunds.workflow") && !df.contains("src.refunds"), "{df}");
    assert!(df.contains("\\\"name\\\":\\\"issue_refund\\\"") || df.contains("issue_refund"), "{df}");
    // The workflow's input is the literal call in the project's tests; the field the call leaves out comes from its type.
    assert!(out.files.contains_key("framework.Dockerfile.dockerignore"));
    let ex = out.facts.iter().find(|f| f.kind == "task_input").expect("the input's source is a fact");
    assert!(ex.at.starts_with("tests/test_loop.py:"), "{ex:?}");
    assert!(df.contains("order_id") && df.contains("dry_run"), "{df}");
    // Activities are the tools; effect classes come from their names.
    assert!(out.tools_toml.contains("issue_refund") && out.tools_toml.contains("lookup_order"), "{}", out.tools_toml);
    assert!(out.tools_toml.contains("effect_class = \"effect\""), "{}", out.tools_toml);
    let tasks: toml::Table = toml::from_str(&out.tasks_toml).unwrap_or_else(|e| panic!("{e}\n{}", out.tasks_toml));
    assert_eq!(tasks["task"][0]["run"].as_str().unwrap(), "timeout 600 python /geo/drive.py {input}");
    // The workflow's signal, update and query handlers go to the driver, which sends them when the workflow waits for
    // a person (the handler's name is the decorator's `name=` when it has one).
    assert!(df.contains("customer_answer") && df.contains("stage_progress") && df.contains("temporal_unblock"), "{df}");
}

#[test]
fn temporal_without_a_model_client_or_a_workflow_is_not_an_agent() {
    // A Temporal application that calls no model.
    let (_d, out) = framework_inferred(&[
        ("pyproject.toml", "[project]\nname = \"billing\"\ndependencies = [\"temporalio>=1\"]\n"),
        (
            "billing/wf.py",
            "from temporalio import workflow\n\n@workflow.defn\nclass W:\n    @workflow.run\n    async def run(self) -> None: ...\n",
        ),
    ]);
    assert!(out.compose_yaml.is_none() && out.tasks_toml.is_empty());
    // A model client and Temporal, but no workflow with a run method.
    let (_d, out) = framework_inferred(&[
        ("pyproject.toml", "[project]\nname = \"x\"\ndependencies = [\"temporalio>=1\", \"openai\"]\n"),
        ("x/a.py", "from temporalio import activity\n\n@activity.defn\ndef f() -> None: ...\n"),
    ]);
    assert!(out.compose_yaml.is_none());
}

const TOOLKIT_PROJECT: &[(&str, &str)] = &[
    (
        "pyproject.toml",
        "[build-system]\nrequires = [\"hatchling\"]\n\n[project]\nname = \"bench\"\nrequires-python = \">=3.12,<3.14\"\ndependencies = [\"litellm\"]\n\n[project.scripts]\nbench = \"bench.cli:main\"\n",
    ),
    (
        "src/bench/cli.py",
        "import argparse\n\ndef main():\n    p = argparse.ArgumentParser()\n    p.add_argument(\"--domain\")\n    p.add_argument(\"--agent-llm\")\n    p.add_argument(\"--user-llm\")\n    p.add_argument(\"--num-tasks\")\n    p.add_argument(\"--max-steps\")\n",
    ),
    (
        "src/bench/domains/airline/tools.py",
        "from bench.environment.toolkit import ToolKitBase, ToolType, is_tool\n\n\nclass AirlineTools(ToolKitBase):\n    @is_tool(ToolType.READ)\n    def get_reservation_details(self, reservation_id: str) -> str:\n        \"\"\"Get a reservation.\"\"\"\n        return \"\"\n\n    @is_tool(ToolType.WRITE)\n    def cancel_reservation(self, reservation_id: str) -> str:\n        \"\"\"Cancel a reservation.\"\"\"\n        return \"\"\n\n    @is_tool(ToolType.THINK)\n    def think(self, thought: str) -> str:\n        return \"\"\n",
    ),
    (
        "src/bench/domains/airline/user_tools.py",
        "from bench.environment.toolkit import ToolKitBase, ToolType, is_tool\n\n\nclass AirlineUserTools(ToolKitBase):\n    @is_tool(ToolType.WRITE)\n    def hang_up(self) -> str:\n        return \"\"\n",
    ),
];

#[test]
fn a_tool_kit_harness_gets_an_image_a_domain_task_and_declared_tools() {
    let (_d, out) = framework_inferred(TOOLKIT_PROJECT);
    let df = &out.files["framework.Dockerfile"];
    assert!(
        df.contains("FROM python:3.12-slim")
            && df.contains("pip install --no-cache-dir --disable-pip-version-check -e ."),
        "{df}"
    );
    assert!(df.contains("--agent-llm") && df.contains("install_toolkit"), "{df}");
    assert!(df.lines().filter(|l| l.to_ascii_lowercase().starts_with("from ")).count() == 1, "{df}");
    // The agent's tools only: not the thinking tool, not the simulated user's.
    assert!(out.tools_toml.contains("cancel_reservation") && out.tools_toml.contains("get_reservation_details"));
    assert!(!out.tools_toml.contains("hang_up") && !out.tools_toml.contains("\"think\""), "{}", out.tools_toml);
    let tasks: toml::Table = toml::from_str(&out.tasks_toml).unwrap_or_else(|e| panic!("{e}\n{}", out.tasks_toml));
    let t = &tasks["task"][0];
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(t["input"].as_str().unwrap()).unwrap(),
        serde_json::json!({"agent": "airline"})
    );
    // No Temporal server for a harness; the Compose model has the agent only.
    assert!(!out.compose_yaml.unwrap().contains("temporalio"));
}

#[test]
fn tool_kits_without_a_harness_command_are_left_alone() {
    let (_d, out) = framework_inferred(&[
        ("pyproject.toml", "[project]\nname = \"bench\"\n\n[project.scripts]\nbench = \"bench.cli:main\"\n"),
        ("src/bench/cli.py", "def main():\n    pass\n"),
        (
            "src/bench/domains/a/tools.py",
            "class T(ToolKitBase):\n    @is_tool(ToolType.WRITE)\n    def go(self): ...\n",
        ),
    ]);
    assert!(out.compose_yaml.is_none());
}

fn with(
    files: &[(&'static str, &'static str)],
    extra: &[(&'static str, &'static str)],
) -> Vec<(&'static str, &'static str)> {
    files.iter().chain(extra.iter()).copied().collect()
}

/// Slice 6: a generated image points Claude and Gemini clients at the same stand-in as OpenAI ones.
#[test]
fn a_generated_image_points_claude_and_gemini_clients_at_the_stand_in() {
    let (_d, out) = framework_inferred(MASTRA_PROJECT);
    let y = out.compose_yaml.clone().unwrap();
    assert!(y.contains("ANTHROPIC_BASE_URL: \"http://model.example\""), "{y}");
    assert!(y.contains("ANTHROPIC_API_KEY") && y.contains("GOOGLE_GEMINI_BASE_URL"), "{y}");
}

const MCP_CONFIG: &str = r#"{"mcpServers": {
    "local": {"command": "node", "args": ["tools/server.mjs"]},
    "time": {"command": "npx", "args": ["-y", "mcp-server-time@0.2.1"]},
    "needs-key": {"command": "npx", "args": ["-y", "some-mcp"], "env": {"API_KEY": "x"}},
    "remote": {"url": "https://mcp.example.org/mcp"}}}"#;

/// Slices 8 and 9: in a generated Mastra image a project's local stdio server runs behind the bridge and an `npx`
/// package is installed at build, recorded and run offline; credentials and remote URLs stay refused.
#[test]
fn stdio_and_npx_mcp_servers_run_behind_the_bridge_in_a_generated_image() {
    let files = with(MASTRA_PROJECT, &[(".mcp.json", MCP_CONFIG), ("tools/server.mjs", "// a server")]);
    let (_d, out) = framework_inferred(&files);
    let by =
        |n: &str| out.mcp_servers.iter().find(|s| s.name == n).unwrap_or_else(|| panic!("{n}: {:?}", out.mcp_servers));
    assert_eq!(by("local").verdict, "run");
    assert_eq!(by("time").verdict, "install", "{:?}", by("time"));
    assert_eq!(by("time").package.as_ref().unwrap().install_spec(), "mcp-server-time@0.2.1");
    assert_eq!(by("needs-key").verdict, "refused");
    assert_eq!(by("remote").verdict, "refused");
    let df = &out.files["framework.Dockerfile"];
    assert!(df.contains("/geo/geo-mcp-bridge.mjs"), "{df}");
    assert!(df.contains("/geo/mcp-bridge.json") && df.contains("\"url\": \"http://inprocess.example\""), "{df}");
    assert!(
        df.contains("RUN npm install -g 'mcp-server-time@0.2.1' && node /geo/record-mcp-package.mjs 'mcp-server-time'"),
        "{df}"
    );
    assert!(df.contains("ENV npm_config_offline=true"), "{df}");
    let overlay = df
        .split("COPY <<\"EOF\" /app/.mcp.json\n")
        .nth(1)
        .expect("the configuration is overlaid")
        .split("EOF\n")
        .next()
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(overlay).unwrap();
    assert_eq!(v["mcpServers"]["local"]["args"][0], "/geo/geo-mcp-bridge.mjs");
    assert_eq!(v["mcpServers"]["time"]["args"][3], "--package");
    assert_eq!(v["mcpServers"]["needs-key"]["command"], "npx", "a refused server is not bridged");
    assert_eq!(v["mcpServers"]["remote"]["url"], "https://mcp.example.org/mcp");
    assert_eq!(
        df.lines().filter(|l| l.split_whitespace().next().is_some_and(|w| w.eq_ignore_ascii_case("from"))).count(),
        1,
        "only the base image line"
    );
}

/// ADR-0053: a project whose MCP configuration was wrapped by `geo mcp wrap` is found, planned and bridged exactly as
/// the unwrapped one is.
#[test]
fn a_wrapped_mcp_configuration_gives_the_same_servers_image_and_plan() {
    let w = geo_discover::mcp_wrap::Wrapper { geo: "/opt/geo", before: &[], pack: None, project: None };
    let wrapped = geo_discover::mcp_wrap::wrap_text(MCP_CONFIG, &w, None).unwrap();
    assert_eq!(wrapped.changes.len(), 4, "every entry is wrapped");
    let wrapped: &'static str = Box::leak(wrapped.text.into_boxed_str());
    let run = |cfg: &'static str| {
        framework_inferred(&with(MASTRA_PROJECT, &[(".mcp.json", cfg), ("tools/server.mjs", "// a server")])).1
    };
    let (plain, over) = (run(MCP_CONFIG), run(wrapped));
    assert_eq!(plain.mcp_servers.len(), 4);
    assert_eq!(plain.mcp_servers, over.mcp_servers);
    assert_eq!(plain.files, over.files, "the same image, with the same bridged configuration");
    assert_eq!(plain.tools_toml, over.tools_toml);
    assert_eq!(plain.facts, over.facts);
    assert!(over.files["framework.Dockerfile"].contains("/geo/geo-mcp-bridge.mjs"));
}

/// `uvx` needs a Python image: in a Mastra (node) image it stays refused with the reason.
#[test]
fn a_launcher_without_its_runtime_in_the_image_stays_refused() {
    let cfg = r#"{"mcpServers": {"fetch": {"command": "uvx", "args": ["mcp-server-fetch"]}}}"#;
    let files = with(MASTRA_PROJECT, &[(".mcp.json", cfg)]);
    let (_d, out) = framework_inferred(&files);
    let s = out.mcp_servers.iter().find(|s| s.name == "mcp_server_fetch" || s.name == "fetch").unwrap();
    assert_eq!(s.verdict, "refused", "{s:?}");
    assert!(s.reason.contains("needs the network"), "{}", s.reason);
    assert!(!out.files["framework.Dockerfile"].contains("geo-mcp-bridge"));
}

#[test]
fn a_python_image_installs_uvx_packages_with_uv() {
    let cfg = r#"{"mcpServers": {"fetch": {"command": "uvx", "args": ["mcp-server-fetch==0.6.2"]}}}"#;
    let files = with(OPENAI_AGENTS_PROJECT, &[("backend/.mcp.json", cfg)]);
    let (_d, out) = framework_inferred(&files);
    let s = out.mcp_servers.iter().find(|s| s.verdict == "install").unwrap_or_else(|| panic!("{:?}", out.mcp_servers));
    assert_eq!(s.package.as_ref().unwrap().manager, "pypi");
    let df = &out.files["framework.Dockerfile"];
    assert!(df.contains("RUN pip install --no-cache-dir uv"), "{df}");
    assert!(
        df.contains(
            "RUN uv tool install 'mcp-server-fetch==0.6.2' && python /geo/record_mcp_package.py 'mcp-server-fetch'"
        ),
        "{df}"
    );
    assert!(df.contains("ENV UV_OFFLINE=1") && df.contains("/geo/geo_mcp_bridge.py"), "{df}");
}

/// The simulated Stripe (modelled on Stripe's public docs): `api.stripe.com` gets the refund-path REST operations
/// with the documented idempotency header, `mcp.stripe.com` gets the hosted tools at the root path, both with the
/// `stripe` dialect and seeded payments, and both say they are simulated.
#[test]
fn stripe_hosts_get_a_simulated_stripe_over_rest_and_hosted_mcp() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        &[
            (
                "agent.py",
                "import stripe\nstripe.api_key = 'sk_test_x'\nr = stripe.Refund.create(payment_intent='pi_1', amount=100)\n",
            ),
            ("toolkit.py", "MCP_SERVER_URL = 'https://mcp.stripe.com'\n"),
        ],
    );
    let p = Project {
        root: d.path().to_path_buf(),
        has_compose: true,
        services: vec![svc(
            "agent",
            ".",
            "Dockerfile",
            &[("STRIPE_URL", "https://api.stripe.com"), ("STRIPE_MCP_URL", "https://mcp.stripe.com")],
        )],
        ..Default::default()
    };
    let out = infer(&p, &Declared::default(), &Answers::new(), &[], false);
    let t: toml::Table = toml::from_str(&out.tools_toml).unwrap();
    let tools = t["tool"].as_array().unwrap();
    let rest = tools.iter().find(|x| x["hosts"][0].as_str() == Some("api.stripe.com")).expect("rest tool");
    let mcp = tools.iter().find(|x| x["hosts"][0].as_str() == Some("mcp.stripe.com")).expect("mcp tool");
    for x in [rest, mcp] {
        assert_eq!(x["dialect"].as_str(), Some("stripe"));
        assert!(x["fixtures"].as_str().unwrap().ends_with("seed.json"));
    }
    let ops = rest["operation"].as_array().unwrap();
    let create = ops.iter().find(|o| o["http"].as_str() == Some("POST /v1/refunds")).expect("refund create");
    assert_eq!(create["idempotency_key_header"].as_str(), Some("Idempotency-Key"));
    assert_eq!(create["creates"].as_str(), Some("refunds"));
    for route in
        ["GET /v1/refunds", "GET /v1/refunds/{refund}", "GET /v1/charges/{charge}", "GET /v1/payment_intents/{intent}"]
    {
        assert!(ops.iter().any(|o| o["http"].as_str() == Some(route)), "{route}");
    }
    assert_eq!(mcp["mcp_path"].as_str(), Some("/"));
    let mops = mcp["operation"].as_array().unwrap();
    let refund = mops.iter().find(|o| o["mcp"].as_str() == Some("create_refund")).expect("create_refund");
    assert_eq!(refund["creates"].as_str(), Some("refunds"));
    assert!(
        mops.iter().any(
            |o| o["mcp"].as_str() == Some("list_payment_intents") && o["lists"].as_str() == Some("payment_intents")
        )
    );
    assert_eq!(mops.iter().filter(|o| o["mcp"].is_str()).count(), 23, "the hosted server's whole catalogue");
    assert!(mops.iter().all(|o| o.get("http").is_none()), "the hosted host has no REST routes");
    let seed: serde_json::Value = serde_json::from_str(&out.files["fixtures/stripe/seed.json"]).unwrap();
    assert_eq!(seed["collections"]["payment_intents"].as_array().unwrap().len(), 3);
    assert!(out.facts.iter().any(|f| f.detail.contains("simulated, modelled on Stripe's public docs")));
}

/// The simulated Adyen (pack `payments`): the refund route under the versioned path, JSON bodies and the documented
/// idempotency header, refunds that make `refunds` keyed by `pspReference`, and a named scenario as the seed.
#[test]
fn adyen_hosts_get_the_payments_pack_with_a_chosen_scenario() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), &[("agent.py", "import os\nBASE = os.environ['ADYEN_URL']\n")]);
    let p = Project {
        root: d.path().to_path_buf(),
        has_compose: true,
        services: vec![svc(
            "agent",
            ".",
            "Dockerfile",
            &[("ADYEN_URL", "https://checkout-test.adyen.com"), ("ADYEN_MCP_URL", "https://mcp.adyen.com")],
        )],
        ..Default::default()
    };
    let mut declared = Declared::default();
    declared.scenarios.insert("adyen".into(), "multi_currency".into());
    let out = infer(&p, &declared, &Answers::new(), &[], false);
    let t: toml::Table = toml::from_str(&out.tools_toml).unwrap();
    let tools = t["tool"].as_array().unwrap();
    let rest = tools.iter().find(|x| x["hosts"][0].as_str() == Some("checkout-test.adyen.com")).expect("rest tool");
    let mcp = tools.iter().find(|x| x["hosts"][0].as_str() == Some("mcp.adyen.com")).expect("mcp tool");
    for x in [rest, mcp] {
        assert_eq!(x["dialect"].as_str(), Some("adyen"));
    }
    let create = rest["operation"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["http"].as_str() == Some("POST /v72/payments/{paymentPspReference}/refunds"))
        .expect("refund route");
    assert_eq!(create["creates"].as_str(), Some("refunds"));
    assert_eq!(create["id_field"].as_str(), Some("pspReference"));
    assert_eq!(create["idempotency_key_header"].as_str(), Some("Idempotency-Key"));
    let mops = mcp["operation"].as_array().unwrap();
    assert_eq!(mops.iter().filter(|o| o["mcp"].is_str()).count(), 5);
    let get = mops.iter().find(|o| o["mcp"].as_str() == Some("get_refund")).unwrap();
    assert_eq!((get["gets"].as_str(), get["id_param"].as_str()), (Some("refunds"), Some("pspReference")));
    // The scenario, not the default seed.
    let seed: serde_json::Value = serde_json::from_str(&out.files["fixtures/adyen/seed.json"]).unwrap();
    let currencies: Vec<&str> = seed["collections"]["payments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["amount"]["currency"].as_str().unwrap())
        .collect();
    assert_eq!(currencies, ["EUR", "GBP", "USD"]);
    assert!(out.facts.iter().any(|f| f.detail.contains("simulated, modelled on Adyen's public docs")));
    assert!(
        out.facts
            .iter()
            .any(|f| f.detail.contains("the multi_currency scenario") && f.detail.contains("at_most_once_effect"))
    );
}

/// A provider's hosted MCP server named by a constant is its own service even when the provider's API host is
/// already bound (stripe/ai: `api.stripe.com` by library default, `MCP_SERVER_URL = "https://mcp.stripe.com"`).
#[test]
fn a_hosted_mcp_host_is_kept_when_the_api_host_is_bound() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        &[
            ("agent.py", "import stripe\nstripe.api_key = 'sk_test_x'\nstripe.Refund.create(payment_intent='pi_1')\n"),
            ("shared/constants.py", "MCP_SERVER_URL = \"https://mcp.stripe.com\"\n"),
        ],
    );
    let p = Project {
        root: d.path().to_path_buf(),
        has_compose: true,
        services: vec![svc("agent", ".", "Dockerfile", &[])],
        ..Default::default()
    };
    let out = infer(&p, &Declared::default(), &Answers::new(), &[], false);
    assert!(
        out.tools_toml.contains("hosts = [\"mcp.stripe.com\"]"),
        "{}",
        &out.tools_toml[..out.tools_toml.len().min(600)]
    );
    assert!(out.tools_toml.contains("hosts = [\"api.stripe.com\"]"));
}
