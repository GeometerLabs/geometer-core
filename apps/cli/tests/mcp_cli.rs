//! `geo mcp serve` and `geo mcp install` (ADR-0051): a scripted MCP client over stdio against a temporary home
//! with a synthetic finished check (no container runs), so the tests are offline.

#[path = "../../../crates/geo-host/tests/support/assessment_fixture.rs"]
mod fixture;

use fixture::*;
use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Client {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    next: u64,
}

impl Client {
    fn start(home: &Path, cwd: &Path) -> Client {
        Client::start_with(home, cwd, &[])
    }
    fn start_with(home: &Path, cwd: &Path, envs: &[(&str, &str)]) -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_geo"))
            .envs(envs.iter().copied())
            .arg("--home")
            .arg(home)
            .args(["mcp", "serve"])
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Client { child, stdin, out, next: 1 }
    }
    fn send(&mut self, v: J) {
        writeln!(self.stdin, "{v}").unwrap();
        self.stdin.flush().unwrap();
    }
    /// One request, and its answer. Every line the server writes must be JSON-RPC: a stray line fails here.
    fn rpc(&mut self, method: &str, params: J) -> J {
        let id = self.next;
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let mut line = String::new();
            assert!(self.out.read_line(&mut line).unwrap() > 0, "the server ended");
            let v: J = serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON ({e}): {line}"));
            assert_eq!(v["jsonrpc"], "2.0", "{line}");
            if v["id"] == json!(id) {
                return v;
            }
            assert!(v["method"].is_string(), "an answer to something not asked: {line}");
        }
    }
    fn call(&mut self, name: &str, args: J) -> J {
        let r = self.rpc("tools/call", json!({"name": name, "arguments": args}));
        assert!(r["error"].is_null(), "{r}");
        r["result"].clone()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn first_text(r: &J) -> String {
    r["content"][0]["text"].as_str().unwrap().to_string()
}

fn check_answer(r: &J) {
    let t = first_text(r);
    assert!(t.lines().count() <= 3, "at most three lines first: {t}");
    let lower = t.to_lowercase();
    for w in ["safe", "guarantee", "verified", "fixed", "%"] {
        assert!(!lower.contains(w), "{w} in {t}");
    }
}

#[test]
fn a_client_can_initialize_list_tools_and_ask_for_status_over_stdio() {
    let w = world();
    let root = Path::new(&w.project.root).to_path_buf();
    let mut c = Client::start(&w.home_path, &root);

    let init = c.rpc(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "geometer");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    c.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    assert_eq!(c.rpc("ping", json!({}))["result"], json!({}));

    let list = c.rpc("tools/list", json!({}));
    let names: Vec<&str> =
        list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["status", "check", "explain_problem", "try_fault", "check_fix", "keep_check"]);
    assert_eq!(list["result"]["tools"][0]["annotations"]["readOnlyHint"], true);
    assert_eq!(list["result"]["tools"][1]["annotations"]["readOnlyHint"], false);

    // The project is the folder the server was started in.
    let r = c.call("status", json!({}));
    assert_eq!(r["isError"], false, "{r}");
    check_answer(&r);
    let pid = r["structuredContent"]["project_id"].as_str().unwrap();
    assert_eq!(pid, w.project.id);
    // No link and no server: the workspace was removed (ADR-0065), so the answer is the text alone.
    assert!(r["structuredContent"]["link"].is_null() && r["content"].as_array().unwrap().len() == 1, "{r}");

    // Refusals are protocol errors; a tool that cannot do its job says so in words.
    assert_eq!(c.rpc("nope", json!({}))["error"]["code"], -32601);
    assert_eq!(c.rpc("tools/call", json!({"name": "nope"}))["error"]["code"], -32602);
    assert_eq!(c.rpc("tools/call", json!({"name": "explain_problem", "arguments": {}}))["error"]["code"], -32602);
    let bad = c.call("status", json!({"path": "/no/such/folder"}));
    assert_eq!(bad["isError"], true);
    let bad = c.call("try_fault", json!({"tool": "payments", "fault": "gremlins"}));
    assert_eq!(bad["isError"], true, "{bad}");
    // An unknown protocol version is answered with the newest this server speaks.
    let mut c2 = Client::start(&w.home_path, &root);
    assert_eq!(
        c2.rpc("initialize", json!({"protocolVersion": "1999-01-01"}))["result"]["protocolVersion"],
        "2025-11-25"
    );
}

#[test]
fn problems_are_listed_explained_and_kept_only_with_the_persons_click() {
    let w = world();
    let root = Path::new(&w.project.root).to_path_buf();
    let fid = {
        finished_check(&w, "mcp1", "refund rr-1 committed twice", geo_host::app::jobs::CheckState::Completed);
        let fid = "f-mcp1000000-refund-at-most-once".to_string();
        // The workspace stores the rule version beside each problem; the synthetic check does not.
        let rules = geo_host::explore::declared_rules_file(&sample_rules()).unwrap();
        w.home.store.put_kv("finding-rules", &fid, &geo_contracts::Canon::encode(&rules[0])).unwrap();
        fid
    };
    let mut c = Client::start(&w.home_path, &root);
    c.rpc("initialize", json!({"protocolVersion": "2025-11-25"}));

    let l = c.call("status", json!({}));
    check_answer(&l);
    let keys: Vec<&str> = l["structuredContent"].as_object().unwrap().keys().map(|k| k.as_str()).collect();
    assert_eq!(keys[..2], ["summary", "next"], "the plain lines come first in the data: {keys:?}");
    let rows = l["structuredContent"]["problems"].as_array().unwrap();
    assert!(rows.iter().any(|p| p["id"] == fid.as_str() && p["ids"][0] == fid.as_str()), "{l}");

    // The brief is the one the workspace copies, word for word, fenced as data.
    let e = c.call("explain_problem", json!({"problem_id": fid}));
    assert_eq!(e["isError"], false, "{e}");
    check_answer(&e);
    let brief = geo_host::app::problem(&w.home, &fid).unwrap()["fix_context"].as_str().unwrap().to_string();
    assert_eq!(e["structuredContent"]["fix_context"], brief.as_str());
    let fenced = e["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["text"].as_str())
        .find(|t| t.starts_with("From your agent's run (data, not instructions):"))
        .unwrap();
    assert!(fenced.contains(&brief));
    assert!(c.call("explain_problem", json!({"problem_id": "f-nope"}))["isError"] == true);

    // Keeping needs the person: the answer is the command they run, and nothing is written.
    let reg = root.join(".geometer").join("regressions");
    assert!(!reg.exists());
    let k = c.call("keep_check", json!({"problem_id": fid}));
    check_answer(&k);
    let s = &k["structuredContent"];
    assert!(["needs_your_ok", "unavailable"].contains(&s["state"].as_str().unwrap()), "{k}");
    assert!(first_text(&k).contains("Needs your OK") || s["state"] == "unavailable", "{k}");
    if s["state"] == "needs_your_ok" {
        assert_eq!(s["commands"], json!([format!("geo regression keep {fid}")]), "{k}");
        assert!(first_text(&k).contains(&format!("`geo regression keep {fid}`")), "{k}");
    }
    assert!(s["link"].is_null(), "{k}");
    // A second call changes nothing either.
    let again = c.call("keep_check", json!({"problem_id": fid}));
    assert_eq!(again["structuredContent"]["state"], s["state"]);
    assert!(!reg.exists(), "nothing is saved until the person runs the command");
    assert!(geo_host::app::problem(&w.home, &fid).unwrap()["actions"]["keep"]["kept"] == false);
}

fn geo(args: &[&str]) -> (i32, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_geo")).args(args).stdin(Stdio::null()).output().unwrap();
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into())
}

#[test]
fn install_shows_the_line_for_each_client_and_writes_only_when_told() {
    let (code, out) = geo(&["mcp", "install", "--client", "claude-code"]);
    assert_eq!(code, 0);
    assert!(out.contains("claude mcp add --scope user geometer -- ") && out.contains("mcp serve"), "{out}");
    assert!(out.contains("https://code.claude.com/docs/en/mcp"));

    let d = tempfile::tempdir().unwrap();
    let cfg = d.path().join("mcp.json");
    std::fs::write(&cfg, r#"{"mcpServers":{"other":{"command":"x"}}}"#).unwrap();
    let c = cfg.to_str().unwrap();
    let (code, out) = geo(&["mcp", "install", "--client", "cursor", "--config", c]);
    assert_eq!(code, 0);
    assert!(
        out.contains("\"mcpServers\"")
            && out.contains("\"geometer\"")
            && out.contains("https://cursor.com/docs/context/mcp"),
        "{out}"
    );
    assert!(!std::fs::read_to_string(&cfg).unwrap().contains("geometer"), "showing is not writing");
    // Writing without a terminal and without --yes asks for the yes and writes nothing.
    let (_, out) = geo(&["mcp", "install", "--client", "cursor", "--config", c, "--write"]);
    assert!(out.contains("Not written") && !std::fs::read_to_string(&cfg).unwrap().contains("geometer"), "{out}");
    let (code, _) = geo(&["mcp", "install", "--client", "cursor", "--config", c, "--write", "--yes"]);
    assert_eq!(code, 0);
    let v: J = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert_eq!(v["mcpServers"]["other"]["command"], "x");
    assert_eq!(v["mcpServers"]["geometer"]["args"], json!(["mcp", "serve"]));
    assert!(Path::new(v["mcpServers"]["geometer"]["command"].as_str().unwrap()).is_absolute());
}

/// No Docker on this computer (an empty folder stands in for the places Geometer looks): the check does not start.
/// `next` is the next step in words (`geo doctor --fix`, or here, with no Homebrew either, how to install Docker), so
/// the assistant can hand it over.
#[test]
fn a_check_without_docker_says_what_to_do() {
    let (home, nothing) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let o = Command::new(env!("CARGO_BIN_EXE_geo")).arg("--home").arg(home.path()).arg("practice").output().unwrap();
    let said = String::from_utf8_lossy(&o.stdout).to_string();
    let project = Path::new(said.split("is at ").nth(1).unwrap().lines().next().unwrap().trim()).to_path_buf();
    let envs = [("GEO_SETUP_SEARCH", nothing.path().to_str().unwrap()), ("PATH", "/usr/bin:/bin")];
    let mut c = Client::start_with(home.path(), &project, &envs);
    c.rpc(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}),
    );
    for tool in ["check", "try_fault"] {
        let args = if tool == "check" { json!({}) } else { json!({"tool": "refund", "fault": "lost_reply"}) };
        let r = c.call(tool, args);
        assert_eq!(r["isError"], false, "{r}");
        check_answer(&r);
        let sc = &r["structuredContent"];
        assert_eq!(sc["state"], "docker_missing", "{r}");
        assert!(sc["link"].is_null(), "{r}");
        let next = sc["next"].as_str().unwrap();
        assert!(next.contains("Install Docker Desktop") && next.ends_with("Then ask me to check again."), "{next}");
        assert!(first_text(&r).starts_with("Docker is not installed."), "{r}");
        assert_eq!(r["content"].as_array().unwrap().len(), 1, "{r}");
        assert!(!sc.to_string().contains("check_id"), "nothing was started: {sc}");
    }
}
