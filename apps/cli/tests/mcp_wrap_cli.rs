//! `geo mcp wrap|unwrap|mode|tools|proxy` (ADR-0053 slice M1) against a fake stdio MCP server (a small Node script
//! the test writes) and, when `npx` is there, a real one from the npm registry. No model or provider is called.

use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const GEO: &str = env!("CARGO_BIN_EXE_geo");
const FAKE: &str = r#"
const rl = require('readline').createInterface({input: process.stdin});
const fs = require('fs');
rl.on('line', (l) => {
  let m; try { m = JSON.parse(l); } catch { return; }
  const out = (r) => process.stdout.write(JSON.stringify({jsonrpc: '2.0', id: m.id, ...r}) + '\n');
  if (m.method === 'initialize') out({result: {protocolVersion: '2025-06-18', capabilities: {tools: {}}, serverInfo: {name: 'fake', version: '1'}}});
  else if (m.method === 'tools/list') out({result: {tools: [
    {name: 'get_order', description: 'Fetch an order.', inputSchema: {type: 'object', properties: {order_id: {type: 'string'}}, required: ['order_id']}, annotations: {readOnlyHint: true}},
    {name: 'refund', description: 'Refund an order.', inputSchema: {type: 'object', properties: {order_id: {type: 'string'}, amount: {type: 'number'}}, required: ['order_id', 'amount']}},
    {name: 'delete_file', inputSchema: {type: 'object', properties: {path: {type: 'string'}}}, annotations: {readOnlyHint: true}}]}});
  else if (m.method === 'tools/call') {
    if (process.env.FAKE_LOG) fs.appendFileSync(process.env.FAKE_LOG, JSON.stringify(m.params) + '\n');
    out({result: {content: [{type: 'text', text: 'done ' + m.params.name + ' secret-reply-7788'}]}});
  }
});
"#;

fn node() -> bool {
    Command::new("node").arg("--version").output().is_ok()
}

struct Env {
    _d: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
    fake: PathBuf,
}

fn env() -> Env {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let (home, project) = (root.join("home"), root.join("project"));
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("package.json"), "{}").unwrap();
    let fake = root.join("fake.js");
    std::fs::write(&fake, FAKE).unwrap();
    Env { _d: d, home, project, fake }
}

fn geo(home: &Path, cwd: &Path, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(GEO).arg("--home").arg(home).args(args).current_dir(cwd).output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

/// Start `program args` in `cwd`, write the requests, close its input, and return (stdout lines, stderr).
fn talk(program: &str, args: &[String], cwd: &Path, envs: &[(&str, &str)], requests: &[J]) -> (Vec<J>, String) {
    let mut c = Command::new(program);
    c.args(args).current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in envs {
        c.env(k, v);
    }
    let mut child = c.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for l in BufReader::new(out).lines().map_while(Result::ok) {
            let _ = tx.send(l);
        }
    });
    // A request at a time: write it, wait for its answer, so nothing is cut off by closing the input early.
    let mut lines = vec![];
    for r in requests {
        writeln!(stdin, "{r}").unwrap();
        stdin.flush().unwrap();
        if r["id"].is_null() {
            continue;
        }
        let l = rx.recv_timeout(std::time::Duration::from_secs(180)).expect("an answer");
        lines.push(serde_json::from_str::<J>(&l).unwrap_or_else(|e| panic!("stdout must be JSON-RPC only ({e}): {l}")));
    }
    drop(stdin);
    let _ = child.wait();
    while let Ok(l) = rx.try_recv() {
        lines.push(serde_json::from_str::<J>(&l).unwrap_or_else(|e| panic!("stdout must be JSON-RPC only ({e}): {l}")));
    }
    let mut err = String::new();
    std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut err).unwrap();
    (lines, err)
}

fn init() -> Vec<J> {
    vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    ]
}

fn all_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() { out.extend(all_files(&p)) } else { out.push(p) }
    }
    out
}

#[test]
fn pass_mode_relays_unchanged_keeps_only_the_tool_list_and_never_a_call_value() {
    if !node() {
        eprintln!("skipped: node is not installed");
        return;
    }
    let e = env();
    let log = e.project.join("calls.log");
    let mut reqs = init();
    reqs.push(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "refund", "arguments": {"order_id": "ORD-SECRET-9931", "amount": 4242}}}));
    let args: Vec<String> =
        ["--home", e.home.to_str().unwrap(), "mcp", "proxy", "--name", "fake", "--", "node", e.fake.to_str().unwrap()]
            .map(String::from)
            .to_vec();
    let (lines, err) = talk(GEO, &args, &e.project, &[("FAKE_LOG", log.to_str().unwrap())], &reqs);
    assert!(err.contains("fake is in pass mode"), "{err}");
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 3);
    assert!(
        lines[2]["result"]["content"][0]["text"].as_str().unwrap().contains("secret-reply-7788"),
        "the reply is relayed unchanged"
    );
    assert!(std::fs::read_to_string(&log).unwrap().contains("ORD-SECRET-9931"), "the call reached the server");

    // Kept: names, schemas, classes. Not kept: any call value, any reply, any description.
    let kept: Vec<String> = all_files(&e.home).iter().map(|f| std::fs::read_to_string(f).unwrap_or_default()).collect();
    assert!(!kept.is_empty());
    for t in &kept {
        for secret in ["ORD-SECRET-9931", "4242", "secret-reply-7788", "done refund", "Fetch an order"] {
            assert!(!t.contains(secret), "{secret} was written under the home: {t}");
        }
    }
    let (code, out, _) = geo(&e.home, &e.project, &["mcp", "tools"]);
    assert_eq!(code, 0, "{out}");
    let row = |name: &str| {
        out.lines().find(|l| l.trim_start().starts_with(name)).unwrap_or_else(|| panic!("{name} in {out}")).to_string()
    };
    assert!(row("get_order").contains("reading"), "{out}");
    assert!(row("refund").contains("changing") && row("refund").contains("at most once per order_id, amount"), "{out}");
    assert!(
        row("delete_file").contains("unknown") && row("delete_file").contains("not trusted alone"),
        "a hint never decides alone: {out}"
    );
    assert!(out.contains("geo rules propose"));
}

#[test]
fn wrap_previews_writes_only_with_yes_and_unwrap_restores_every_byte() {
    if !node() {
        return;
    }
    let e = env();
    let cfg = e.project.join(".mcp.json");
    let original = format!(
        "{{\n  // servers for this agent\n  \"mcpServers\": {{\n    \"fake\": {{\n      \"command\": \"node\",\n      \"args\": [\"{}\"],\n      \"env\": {{\"FAKE_LOG\": \"{}\"}},\n      \"cwd\": \".\"\n    }},\n    \"geometer\": {{\"command\": \"/x/geo\", \"args\": [\"mcp\", \"serve\"]}},\n    \"docs\": {{\"url\": \"https://mcp.example.org/mcp\", \"headers\": {{\"Authorization\": \"Bearer ${{T}}\"}}}}\n  }},\n  \"other\": [1,  2]\n}}\n",
        e.fake.display(),
        e.project.join("calls.log").display()
    );
    std::fs::write(&cfg, &original).unwrap();
    std::fs::write(
        e.project.join("agent.py"),
        "agent = Agent(mcp_servers=[MCPServerStdio(params={'command': 'npx'})])\n",
    )
    .unwrap();
    let rev = || geo_discover::discover(&e.project, &Default::default()).unwrap().revision.digest;
    let before = rev();

    let (code, out, _) = geo(&e.home, &e.project, &["mcp", "wrap"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("fake: node ")
            && out.contains("docs: http https://mcp.example.org/mcp")
            && out.contains("→ through Geometer (pass: nothing changes until you choose try or guard)")
            && !out.contains("before:")
            && !out.contains("\"geometer\": {"),
        "the preview is one plain line per server: {out}"
    );
    let (_, full, _) = geo(&e.home, &e.project, &["mcp", "wrap", "--json"]);
    assert!(full.contains("fake will be wrapped") && full.contains("before:") && full.contains("after:"), "{full}");
    assert!(out.contains("geometer: left as it is"), "{out}");
    assert!(
        out.contains("agent.py:1") && out.contains("MCPServerStdio("),
        "a server defined in code gets the one-line change by hand: {out}"
    );
    assert!(out.contains("Nothing was written"));
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), original, "preview writes nothing");

    // Without a terminal and without --yes, nothing is written either.
    let (_, out, _) = geo(&e.home, &e.project, &["mcp", "wrap", "--write"]);
    assert!(out.contains("Not written"), "{out}");
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), original);

    let (code, _, err) = geo(&e.home, &e.project, &["mcp", "wrap", "--write", "--yes"]);
    assert_eq!(code, 0, "{err}");
    let wrapped = std::fs::read_to_string(&cfg).unwrap();
    assert_ne!(wrapped, original);
    assert!(wrapped.contains("// servers for this agent") && wrapped.contains("\"other\": [1,  2]"), "{wrapped}");
    assert_eq!(rev(), before, "wrapping leaves the project's revision alone");
    assert!(wrapped.contains("--project"), "the entry names its project: {wrapped}");
    let (_, again, _) = geo(&e.home, &e.project, &["mcp", "wrap", "--write", "--yes"]);
    assert!(again.contains("already wrapped") && again.contains("Nothing to wrap"), "{again}");

    // The wrapped entry, run exactly as a client would run it, reaches the real server.
    let v: J = serde_json::from_str(&geo_discover::mcp_wrap::clean_jsonc(&wrapped)).unwrap();
    let entry = &v["mcpServers"]["fake"];
    let args: Vec<String> = entry["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
    let (lines, err) = talk(
        entry["command"].as_str().unwrap(),
        &args,
        &e.project,
        &[("FAKE_LOG", e.project.join("calls.log").to_str().unwrap())],
        &init(),
    );
    assert!(err.contains("fake is in pass mode"), "{err}");
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 3);

    let (code, out, _) = geo(&e.home, &e.project, &["mcp", "unwrap"]);
    assert!(code == 0 && out.contains("will be restored: fake, docs") && out.contains("Nothing was written"), "{out}");
    let (code, _, err) = geo(&e.home, &e.project, &["mcp", "unwrap", "--write", "--yes"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), original, "byte for byte");
    assert_eq!(rev(), before);
    assert!(
        !e.project.join(".mcp.json.geo-tmp").exists()
            && !all_files(&e.project).iter().any(|f| f.to_string_lossy().ends_with(".geo-tmp"))
    );
}

#[test]
fn a_file_that_cannot_be_edited_as_text_is_left_alone_with_a_reason() {
    let e = env();
    let cfg = e.project.join("mcp.json");
    std::fs::write(&cfg, "{\"mcpServers\": {\"a\": {\"command\": \"x\"").unwrap();
    let (code, out, _) = geo(&e.home, &e.project, &["mcp", "wrap", "mcp.json", "--write", "--yes"]);
    assert_eq!(code, 0);
    assert!(out.contains("left alone") && out.contains("Nothing to wrap"), "{out}");
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "{\"mcpServers\": {\"a\": {\"command\": \"x\"");
}

#[test]
fn modes_are_set_by_the_command_try_is_started_by_its_own_command_record_is_started_by_its_own_command_and_guard_never_falls_back_to_pass()
 {
    if !node() {
        return;
    }
    let e = env();
    let log = e.project.join("calls.log");
    let args: Vec<String> =
        ["--home", e.home.to_str().unwrap(), "mcp", "proxy", "--name", "fake", "--", "node", e.fake.to_str().unwrap()]
            .map(String::from)
            .to_vec();
    let call = json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "refund", "arguments": {"order_id": "o1", "amount": 1}}});

    // Try is started by `geo mcp try` (it needs the simulated service running), not set by hand.
    let (code, _, err) = geo(&e.home, &e.project, &["mcp", "mode", "fake", "try"]);
    assert!(code != 0 && err.contains("geo mcp try"), "{err}");
    // Record asks first and shows what it keeps, so it has its own command too.
    let (code, _, err) = geo(&e.home, &e.project, &["mcp", "mode", "--all", "record"]);
    assert!(code != 0 && err.contains("geo mcp record"), "{err}");
    let (code, _, err) = geo(&e.home, &e.project, &["mcp", "mode", "fake", "guard"]);
    assert_ne!(code, 0);
    assert!(err.contains("--config"), "{err}");

    // Guard with a configuration that is not there: every request is answered with the reason; nothing reaches the server.
    let missing = e.project.join("guard.toml");
    std::fs::write(&missing, "listen = \"127.0.0.1:0\"\n").unwrap();
    let (code, out, err) =
        geo(&e.home, &e.project, &["mcp", "mode", "fake", "guard", "--config", missing.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("fake for") && out.contains("guard"), "{out}");
    std::fs::remove_file(&missing).unwrap();
    let (lines, err) =
        talk(GEO, &args, &e.project, &[("FAKE_LOG", log.to_str().unwrap())], &[init()[0].clone(), call.clone()]);
    assert!(err.contains("fake is in guard mode"), "{err}");
    assert_eq!(lines.len(), 2);
    for l in &lines {
        assert_eq!(l["error"]["code"], -32001, "{l}");
        assert!(l["error"]["message"].as_str().unwrap().contains("configuration is missing"), "{l}");
        assert_eq!(l["error"]["data"]["geometer"]["sent"], "no");
    }
    assert!(!log.exists(), "nothing reached the server");
    // Started by a client from some other folder (many do), the entry's --project still finds the mode.
    let elsewhere = e.home.parent().unwrap().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let mut with_project = args.clone();
    with_project.splice(6..6, ["--project".to_string(), e.project.display().to_string()]);
    let (lines, err) =
        talk(GEO, &with_project, &elsewhere, &[("FAKE_LOG", log.to_str().unwrap())], std::slice::from_ref(&call));
    assert!(err.contains("fake is in guard mode"), "{err}");
    assert!(lines[0]["error"]["message"].as_str().unwrap().contains("configuration is missing"), "{lines:?}");
    assert!(!log.exists());

    // The configuration is there but the agent's credential is not.
    std::fs::write(&missing, "listen = \"127.0.0.1:0\"\n").unwrap();
    let (lines, _) = talk(GEO, &args, &e.project, &[("GEO_GUARD_AGENT_TOKEN", "")], std::slice::from_ref(&call));
    assert!(lines[0]["error"]["message"].as_str().unwrap().contains("GEO_GUARD_AGENT_TOKEN"), "{lines:?}");
    assert!(!log.exists());

    // Back to pass.
    let (code, _, _) = geo(&e.home, &e.project, &["mcp", "mode", "--all", "pass"]);
    assert_eq!(code, 0);
    let (lines, err) = talk(GEO, &args, &e.project, &[], &[init()[0].clone()]);
    assert!(err.contains("pass mode") && lines[0]["result"]["serverInfo"]["name"] == "fake", "{err} {lines:?}");

    // A try that was set and has ended is pass; one that is running with no simulated service recorded refuses.
    let modes = e.home.join("mcp").join("modes.json");
    let set = |expires: u64| {
        let key = e.project.display().to_string();
        std::fs::write(
            &modes,
            json!({"projects": {key: {"fake": {"mode": "try", "expires_ms": expires}}}}).to_string(),
        )
        .unwrap();
    };
    set(1);
    let (lines, err) = talk(GEO, &args, &e.project, &[], &[init()[0].clone()]);
    assert!(err.contains("pass mode (try ended)") && lines[0]["result"].is_object(), "{err}");
    set(u64::MAX / 2);
    let (lines, err) = talk(GEO, &args, &e.project, &[], &[init()[0].clone()]);
    assert!(err.contains("try mode"), "{err}");
    assert!(lines[0]["error"]["message"].as_str().unwrap().contains("no simulated service is recorded"), "{lines:?}");
    // A modes file that cannot be read refuses; it does not guess.
    std::fs::write(&modes, "{broken").unwrap();
    let (lines, _) = talk(GEO, &args, &e.project, &[], &[init()[0].clone()]);
    assert!(lines[0]["error"]["message"].as_str().unwrap().contains("could not be read"), "{lines:?}");
}

#[test]
fn an_http_server_is_relayed_through_curl_and_its_tool_list_kept() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let mut s = s;
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut len = 0;
            let mut auth = String::new();
            loop {
                let mut h = String::new();
                r.read_line(&mut h).unwrap();
                if h.trim().is_empty() {
                    break;
                }
                let h = h.to_ascii_lowercase();
                if let Some(v) = h.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                if let Some(v) = h.strip_prefix("authorization:") {
                    auth = v.trim().to_string();
                }
            }
            let mut body = vec![0u8; len];
            std::io::Read::read_exact(&mut r, &mut body).unwrap();
            let m: J = serde_json::from_slice(&body).unwrap();
            let reply = json!({"jsonrpc": "2.0", "id": m["id"], "result": {"tools": [{"name": "list_pages", "inputSchema": {"type": "object"}}], "auth": auth}});
            // An event stream, as Streamable HTTP servers may answer.
            let sse = format!("event: message\ndata: {reply}\n\n");
            write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}", sse.len()).unwrap();
        }
    });
    let e = env();
    let args: Vec<String> = ["--home", e.home.to_str().unwrap(), "mcp", "proxy", "--name", "docs", "--url", &url]
        .map(String::from)
        .to_vec();
    let (lines, err) = talk(
        GEO,
        &args,
        &e.project,
        &[("GEO_MCP_PROXY_HEADERS", r#"{"Authorization":"Bearer abc"}"#)],
        &[init()[2].clone()],
    );
    assert!(err.contains("docs is in pass mode"), "{err}");
    assert_eq!(lines[0]["result"]["tools"][0]["name"], "list_pages");
    assert_eq!(lines[0]["result"]["auth"], "bearer abc", "the header from the entry's env is sent");
    let (_, out, _) = geo(&e.home, &e.project, &["mcp", "tools", "docs"]);
    assert!(out.contains("list_pages") && out.contains("reading"), "{out}");
}

#[test]
fn a_real_npx_server_is_relayed_in_pass_mode() {
    if Command::new("npx").arg("--version").output().is_err() {
        eprintln!("skipped: npx is not installed");
        return;
    }
    let e = env();
    let args: Vec<String> = [
        "--home",
        e.home.to_str().unwrap(),
        "mcp",
        "proxy",
        "--name",
        "memory",
        "--",
        "npx",
        "-y",
        "@modelcontextprotocol/server-memory@2026.1.26",
    ]
    .map(String::from)
    .to_vec();
    let (lines, err) = talk(GEO, &args, &e.project, &[], &init());
    assert!(err.contains("memory is in pass mode"), "{err}");
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "memory-server");
    let names: Vec<&str> =
        lines[1]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"create_entities") && names.contains(&"read_graph"), "{names:?}");
    let (_, out, _) = geo(&e.home, &e.project, &["mcp", "tools", "memory"]);
    let row = |n: &str| {
        out.lines().find(|l| l.trim_start().starts_with(n)).unwrap_or_else(|| panic!("{n}: {out}")).to_string()
    };
    assert!(
        row("create_entities").contains("changing")
            && row("read_graph").contains("reading")
            && row("search_nodes").contains("reading"),
        "{out}"
    );
}

/// With `GEO_MCP_SAMPLE=<a project folder>` (a practice agent, without node_modules): copy it, give the copy an MCP
/// configuration, wrap and unwrap it with the real command, and compare the project's revision each time.
#[test]
fn a_real_sample_keeps_its_revision_when_wrapped_and_unwrapped() {
    let Some(sample) = std::env::var_os("GEO_MCP_SAMPLE") else {
        eprintln!("skipped: GEO_MCP_SAMPLE is not set");
        return;
    };
    let d = tempfile::tempdir().unwrap();
    let copy = d.path().join("sample");
    assert!(Command::new("cp").arg("-R").arg(&sample).arg(&copy).status().unwrap().success());
    let cfg = copy.join(".mcp.json");
    let original = "{\n  \"mcpServers\": {\n    \"orders\": {\"command\": \"npx\", \"args\": [\"-y\", \"@acme/orders-mcp\"], \"env\": {\"REGION\": \"eu\"}},\n    \"docs\": {\"url\": \"http://tools.example/mcp\"}\n  }\n}\n";
    std::fs::write(&cfg, original).unwrap();
    let rev = || geo_discover::discover(&copy, &Default::default()).unwrap().revision.digest;
    let before = rev();
    let home = d.path().join("home");
    let (code, out, err) = geo(&home, &copy, &["mcp", "wrap", "--write", "--yes"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_ne!(std::fs::read_to_string(&cfg).unwrap(), original);
    let wrapped = rev();
    let (code, _, err) = geo(&home, &copy, &["mcp", "unwrap", "--write", "--yes"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), original);
    eprintln!("revision before {before:?}\nrevision wrapped {wrapped:?}\nrevision after  {:?}", rev());
    assert_eq!(wrapped, before, "wrapped");
    assert_eq!(rev(), before, "unwrapped");
}

#[test]
fn ci_snippet_prints_the_docs_workflow_and_runs_nothing() {
    let e = env();
    let (code, out, _) = geo(&e.home, &e.project, &["ci", "--snippet", "github"]);
    assert_eq!(code, 0);
    let docs =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/user/snippets/github-actions.yml"))
            .unwrap();
    assert_eq!(out, docs, "one source for the docs and the command");
    assert!(out.contains("geo:") && out.contains(" ci"), "{out}");
}
