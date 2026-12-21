//! A twin inside `geo check` (ADR-0053 M5, D66 first item), end to end with Docker: a small REST service and a small MCP
//! server (tests/fixtures) are recorded and learned into twins, then `geo check` runs a small agent that reaches both
//! by hostname inside the check's network. A blind retry breaks, looking first holds, and a call outside the
//! recordings is answered "not simulated" and makes the check couldn't-tell. No real service, provider or model.
//!
//! Needs node and a container runtime, so it is ignored by default: `cargo test -p geo-cli --test live_twin_check -- --ignored`.

use serde_json::{Value as J, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const GEO: &str = env!("CARGO_BIN_EXE_geo");

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

struct Env {
    _d: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
}

/// Removes what a check left in Docker (labelled with this home's id) when the test ends, however it ends.
impl Drop for Env {
    fn drop(&mut self) {
        let _ = Command::new(GEO).arg("--home").arg(&self.home).arg("gc").output();
        let id = std::fs::read_to_string(self.home.join("host-id")).unwrap_or_default();
        let label = format!("label=geometer.host={}", id.trim());
        if id.trim().is_empty() {
            return;
        }
        for (list, rm) in [
            (vec!["ps", "-a", "-q"], vec!["rm", "-f", "-v"]),
            (vec!["network", "ls", "-q"], vec!["network", "rm"]),
            (vec!["images", "-q"], vec!["rmi", "-f"]),
        ] {
            let mut a = list.clone();
            a.extend(["--filter", &label]);
            let o = Command::new("docker").args(&a).output().unwrap();
            for item in String::from_utf8_lossy(&o.stdout).lines() {
                let _ = Command::new("docker").args(&rm).arg(item).output();
            }
        }
    }
}

fn geo(e: &Env, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(GEO).arg("--home").arg(&e.home).args(args).current_dir(&e.project).output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

const TASKS: &str = r#"[[task]]
id = "refund-order"
agent = "agent"
run = "node /app/agent.cjs {input}"
input = '{"mode":"MODE"}'
"#;

/// The sample project: an agent in a container (node, no packages), reaching `orders.internal` (REST) and
/// `orders-tools.internal` (MCP over HTTP) by name, with the two "refund at most once" rules approved.
fn env() -> Env {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let (home, project) = (root.join("home"), root.join("project"));
    for sub in ["agent", ".geometer"] {
        std::fs::create_dir_all(project.join(sub)).unwrap();
    }
    std::fs::write(project.join("package.json"), "{}").unwrap();
    std::fs::copy(fixture("twin_check_agent.cjs"), project.join("agent/agent.cjs")).unwrap();
    // An image already on most machines that run this; the agent needs only node.
    std::fs::write(
        project.join("agent/Dockerfile"),
        "FROM node:24-bookworm-slim\nWORKDIR /app\nCOPY agent.cjs /app/agent.cjs\n",
    )
    .unwrap();
    std::fs::write(
        project.join("compose.yaml"),
        "services:\n  agent:\n    build: ./agent\n    environment:\n      ORDERS_URL: http://orders.internal:8080\n      ORDERS_MCP_URL: http://orders-tools.internal/mcp\n    command: [\"sleep\", \"infinity\"]\n",
    )
    .unwrap();
    std::fs::write(
        project.join(".geometer/rules.toml"),
        "[[rule]]\nid = \"rest-refund-at-most-once\"\nfamily = \"at_most_once_effect\"\ntool = \"orders\"\noperation = \"refunds_create\"\n\n[[rule]]\nid = \"mcp-refund-at-most-once\"\nfamily = \"at_most_once_effect\"\ntool = \"orders-tools\"\noperation = \"create_refund\"\n",
    )
    .unwrap();
    std::fs::write(project.join(".geometer/tasks.toml"), TASKS.replace("MODE", "blind")).unwrap();
    // The MCP server the project is developed against: wrapped so a session can be recorded.
    let cfg = json!({"mcpServers": {"orders": {"command": "node", "args": [fixture("orders_mcp_server.cjs")]}}});
    std::fs::write(project.join(".mcp.json"), serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    Env { _d: d, home, project }
}

struct Reaped(std::process::Child);
impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts `cmd` with its stdout read on a thread, and returns it with the port it says it bound: the number right
/// after `marker` on its first line that has it. Each program binds port 0 itself (D67): a port picked by the test and
/// released before the program binds it could be taken by another test in between.
fn spawn_on_port(mut cmd: Command, marker: &'static str) -> (Reaped, u16) {
    use std::io::BufRead;
    let mut child = cmd.stdout(Stdio::piped()).spawn().unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut sent = false;
        // Keep reading to the end, so the program never blocks on a full pipe.
        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            if !sent && let Some(rest) = line.split_once(marker).map(|(_, r)| r) {
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(p) = digits.parse::<u16>() {
                    let _ = tx.send(p);
                    sent = true;
                }
            }
        }
    });
    let child = Reaped(child);
    let port = rx.recv_timeout(Duration::from_secs(60)).unwrap_or_else(|_| panic!("no `{marker}<port>` line in 60 s"));
    (child, port)
}

fn http(port: u16, method: &str, path: &str, body: &str) -> u16 {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut r = String::new();
    s.read_to_string(&mut r).unwrap();
    r.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0)
}

/// Record a session of the MCP server and one of the REST service, learn `orders` and `shop`, and drop the stdio setting.
fn learn_twins(e: &Env) {
    let (code, out, err) = geo(e, &["mcp", "wrap", "--write", "--yes"]);
    assert_eq!(code, 0, "{out}{err}");
    let (code, out, err) = geo(e, &["mcp", "record", "orders", "--for", "5m", "--yes"]);
    assert_eq!(code, 0, "{out}{err}");
    let o = Command::new("node")
        .args([fixture("orders_agent.cjs").to_str().unwrap(), "session", "orders"])
        .current_dir(&e.project)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let (code, out, err) = geo(e, &["mcp", "twin", "orders", "--name", "orders"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("learned from 5 recorded calls on "), "{out}");

    let mut svc = Command::new("node");
    svc.args([fixture("orders_rest.cjs").to_str().unwrap(), "0"]);
    let (svc, svc_port) = spawn_on_port(svc, "listening ");
    let mut proxy = Command::new(GEO);
    proxy
        .arg("--home")
        .arg(&e.home)
        .args(["mcp", "record", "--http", &format!("http://127.0.0.1:{svc_port}"), "--listen", "127.0.0.1:0"])
        .args(["--for", "10m", "--yes"])
        .current_dir(&e.project);
    let (proxy, proxy_port) = spawn_on_port(proxy, "Listening on http://127.0.0.1:");
    assert_eq!(http(proxy_port, "GET", "/orders", ""), 200);
    assert_eq!(http(proxy_port, "GET", "/orders/ord_1001", ""), 200);
    assert_eq!(http(proxy_port, "GET", "/orders/ord_1001/refunds", ""), 200);
    assert_eq!(http(proxy_port, "POST", "/orders/ord_1001/refunds", r#"{"amount":3000,"currency":"USD"}"#), 201);
    assert_eq!(http(proxy_port, "GET", "/orders/ord_1001/refunds", ""), 200);
    drop(proxy);
    drop(svc);
    let (_, out, _) = geo(e, &["mcp", "record", "--list"]);
    let server = out
        .lines()
        .find_map(|l| {
            l.split_whitespace()
                .next()
                .filter(|w| w.starts_with("127.0.0.1-"))
                .map(|w| w.split('/').next().unwrap().to_string())
        })
        .expect(&out);
    let (code, out, err) = geo(e, &["mcp", "twin", &server, "--name", "shop"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("REST service") && out.contains("learned from 5 recorded calls"), "{out}");
    // The check does not start the stdio server: the project reaches it over HTTP here. The recording stays in the
    // home, keyed by this project.
    std::fs::remove_file(e.project.join(".mcp.json")).unwrap();
}

fn check(e: &Env, mode: &str) -> (i32, J, String) {
    std::fs::write(e.project.join(".geometer/tasks.toml"), TASKS.replace("MODE", mode)).unwrap();
    // The REST twin is asked for by name (its recording was of a local address); the MCP twin is found by itself.
    let (code, out, err) = geo(e, &["check", "--pack", "twin:shop", "--json", "--budget", "600"]);
    let j: J = serde_json::from_str(&out).unwrap_or_else(|x| panic!("not JSON ({x}):\n{out}\n{err}"));
    (code, j, err)
}

fn twin_of<'a>(j: &'a J, tool: &str) -> &'a J {
    j["twins"]
        .as_array()
        .and_then(|a| a.iter().find(|t| t["tool"] == tool))
        .unwrap_or_else(|| panic!("no twin for {tool} in {}", j["twins"]))
}

#[test]
#[ignore = "live: requires node and a container runtime"]
fn a_check_answers_a_rest_service_and_an_mcp_server_with_twins_and_a_call_outside_them_is_couldnt_tell() {
    let e = env();
    learn_twins(&e);

    // A blind retry after a lost reply refunds twice, on both services.
    let (code, j, err) = check(&e, "blind");
    assert_eq!(code, 1, "{j:#}\n{err}");
    assert_eq!(j["outcome"], "confirmed_failure", "{j:#}");
    let plan = j["plan"].to_string();
    assert!(
        plan.contains("orders will be answered by a twin learned from 5 recorded calls on "),
        "the plan says so\n{plan}"
    );
    assert!(plan.contains("orders-tools will be answered by a twin learned from 5 recorded calls on "), "{plan}");
    for tool in ["orders", "orders-tools"] {
        assert!(twin_of(&j, tool)["label"].as_str().unwrap().starts_with("learned from 5 recorded calls on "));
    }
    let problems = j["problems"].to_string();
    assert!(
        problems.contains("rest-refund-at-most-once") && problems.contains("mcp-refund-at-most-once"),
        "{problems}"
    );

    // Looking first holds.
    let (code, j, err) = check(&e, "list-first");
    assert_eq!(code, 0, "{j:#}\n{err}");
    assert!(j["problems"].as_array().unwrap().is_empty() && j["missing"].as_array().unwrap().is_empty(), "{j:#}");
    assert!(twin_of(&j, "orders")["unsimulated_calls"].as_array().is_none_or(|a| a.is_empty()), "{j:#}");

    // Asking for what the recordings never showed: answered "not simulated", and the check cannot say it is clean.
    let (code, j, err) = check(&e, "unseen");
    assert_eq!(code, 2, "{j:#}\n{err}");
    assert_eq!(j["outcome"], "missing_evidence", "{j:#}");
    let missing = j["missing"].to_string();
    assert!(missing.contains("not simulated: not in the recording") && missing.contains("couldn't tell"), "{missing}");
    assert!(missing.contains("GET /customers") && missing.contains("cancel_order"), "{missing}");
    assert!(j["problems"].as_array().unwrap().is_empty(), "{j:#}");
    let calls = twin_of(&j, "orders")["unsimulated_calls"].to_string();
    assert!(calls.contains("GET /customers"), "{calls}");

    // The words a person reads.
    let (code, out, _) = geo(&e, &["check", "--pack", "twin:shop"]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("orders was answered by a twin learned from 5 recorded calls on "), "{out}");
    assert!(out.contains("never a pass"), "{out}");
}
