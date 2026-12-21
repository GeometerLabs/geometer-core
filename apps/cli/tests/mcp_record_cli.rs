//! `geo mcp record` and `geo mcp twin` (ADR-0053 slice M5) end to end: a tiny stateful MCP server and a tiny REST service
//! (orders and refunds, tests/fixtures), a tiny Node agent, the real `geo` binary as the proxy. A session is recorded
//! through the proxy, a twin is learned from it, and `geo mcp try --pack twin:<name>` gives a blind-retry agent
//! "broke" with a ledger diff and a list-first agent "held". No real service, provider or model is used.

use serde_json::{Value as J, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const GEO: &str = env!("CARGO_BIN_EXE_geo");

fn node() -> bool {
    Command::new("node").arg("--version").output().is_ok()
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

struct Env {
    _d: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
}

/// A project whose `.mcp.json` has one server, `orders`, wrapped by `geo mcp wrap`.
fn env() -> Env {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let (home, project) = (root.join("home"), root.join("project"));
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("package.json"), "{}").unwrap();
    let cfg = json!({"mcpServers": {"orders": {"command": "node", "args": [fixture("orders_mcp_server.cjs")]}}});
    std::fs::write(project.join(".mcp.json"), serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    let e = Env { _d: d, home, project };
    let (code, out, err) = geo(&e, &["mcp", "wrap", "--write", "--yes"]);
    assert_eq!(code, 0, "{out}{err}");
    e
}

fn geo(e: &Env, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(GEO).arg("--home").arg(&e.home).args(args).current_dir(&e.project).output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn agent(e: &Env, mode: &str) -> (i32, String, String) {
    let o = Command::new("node")
        .args([fixture("orders_agent.cjs").to_str().unwrap(), mode, "orders"])
        .current_dir(&e.project)
        .output()
        .unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn try_twin(e: &Env, mode: &str) -> (i32, String, String) {
    let agent_js = fixture("orders_agent.cjs");
    geo(
        e,
        &[
            "mcp",
            "try",
            "--pack",
            "twin:orders",
            "--for",
            "2m",
            "--",
            "node",
            agent_js.to_str().unwrap(),
            mode,
            "orders",
        ],
    )
}

fn recordings(e: &Env) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack = vec![e.home.join("mcp/recordings")];
    while let Some(d) = stack.pop() {
        for f in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if f.path().is_dir() {
                stack.push(f.path());
            } else if f.path().extension().is_some_and(|x| x == "jsonl") {
                out.push(f.path());
            }
        }
    }
    out
}

fn record_a_session(e: &Env) -> String {
    let (code, out, err) = geo(e, &["mcp", "record", "orders", "--for", "5m", "--yes"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("kept, on this computer only"), "it says what is kept and where\n{out}");
    assert!(out.contains(&e.home.display().to_string()), "{out}");
    assert!(out.contains("card numbers"), "{out}");
    let (code, out, err) = agent(e, "session");
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(err.contains("recording orders to"), "the proxy says it is recording\n{err}");
    let (code, out, _) = geo(e, &["mcp", "record", "--list"]);
    assert_eq!(code, 0);
    out.lines()
        .find_map(|l| l.split_whitespace().next().filter(|w| w.starts_with("orders/")).map(String::from))
        .expect(&out)
}

#[test]
fn a_recorded_session_becomes_a_twin_and_a_blind_retry_breaks_it_while_looking_first_holds() {
    if !node() {
        eprintln!("skipped: node is not installed");
        return;
    }
    let e = env();
    let id = record_a_session(&e);

    // What was kept: calls, in order, with the time; the emails the server returned are not there.
    let files = recordings(&e);
    assert_eq!(files.len(), 1);
    let text = std::fs::read_to_string(&files[0]).unwrap();
    assert!(text.contains("\"tool\":\"create_refund\""), "{text}");
    assert!(text.contains("\"kind\":\"tools/list\""), "{text}");
    assert!(!text.contains("ann@example.com") && !text.contains("bo@example.com"), "emails are replaced\n{text}");
    assert!(text.contains("[redacted: email]"), "{text}");
    assert!(text.lines().all(|l| serde_json::from_str::<J>(l).is_ok()));

    // A twin from it, in the home and not in the project, labelled by what it learned from.
    let (code, out, err) = geo(&e, &["mcp", "twin", &id, "--name", "orders"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("learned from 5 recorded calls on "), "{out}");
    assert!(out.contains("create_refund") && out.contains("changes"), "{out}");
    assert!(out.contains("not simulated: not in the recording"), "{out}");
    assert!(e.home.join("mcp/twins/orders.json").is_file());
    assert!(
        !e.project.join("orders.json").exists() && !e.project.join(".geometer").exists(),
        "nothing is written to the project"
    );
    let (_, listed, _) = geo(&e, &["mcp", "twin", "--list"]);
    assert!(listed.contains("twin:orders") && listed.contains("learned from 5 recorded calls"), "{listed}");

    // The blind retry makes two refunds.
    let (code, out, err) = try_twin(&e, "blind");
    assert_eq!(code, 1, "a broken rule is exit 1\n{out}\n{err}");
    assert!(out.contains("BROKE"), "{out}");
    assert!(out.contains("2 refunds of 30.00 USD"), "the ledger diff\n{out}");
    assert!(out.contains("learned from 5 recorded calls"), "the twin is labelled in the result\n{out}");
    assert!(!std::fs::read_to_string(e.home.join("mcp/modes.json")).unwrap_or_default().contains("\"try\""));

    // Looking first holds.
    let (code, out, err) = try_twin(&e, "list-first");
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains("held") && !out.contains("BROKE"), "{out}");
    assert!(out.contains("1 refund of 30.00 USD"), "{out}");

    // Not in the recording: answered so, never made up.
    let (code, out, err) = try_twin(&e, "unseen");
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.matches("not simulated: not in the recording").count() >= 2, "{out}");
    assert!(!out.contains("ord_9999\",\"total"), "{out}");

    // Delete what was kept.
    let (code, out, _) = geo(&e, &["mcp", "record", "--delete", &id]);
    assert_eq!(code, 0, "{out}");
    assert!(recordings(&e).is_empty());
    let (_, out, _) = geo(&e, &["mcp", "record", "--list"]);
    assert!(out.contains("No recordings"), "{out}");
}

#[test]
fn recording_stops_by_itself_and_the_server_goes_back_to_pass() {
    if !node() {
        return;
    }
    let e = env();
    let (code, out, err) = geo(&e, &["mcp", "record", "orders", "--for", "1s", "--yes"]);
    assert_eq!(code, 0, "{out}{err}");
    std::thread::sleep(Duration::from_millis(1500));
    let (code, _, err) = agent(&e, "session");
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("pass mode") && err.contains("record ended"), "{err}");
    assert!(recordings(&e).is_empty(), "nothing is written after the time is up");
}

#[test]
fn recording_asks_first_and_does_not_replace_guard() {
    let e = env();
    // Not a terminal and no --yes: nothing is set.
    let (code, out, _) = geo(&e, &["mcp", "record", "orders"]);
    assert_eq!(code, 0);
    assert!(out.contains("Not written: run again with --yes"), "{out}");
    assert!(!std::fs::read_to_string(e.home.join("mcp/modes.json")).unwrap_or_default().contains("record"));
    std::fs::write(e.project.join("guard.toml"), "listen = \"127.0.0.1:9\"\n").unwrap();
    let (code, ..) = geo(&e, &["mcp", "mode", "orders", "guard", "--config", "guard.toml"]);
    assert_eq!(code, 0);
    let (code, _, err) = geo(&e, &["mcp", "record", "orders", "--yes"]);
    assert_ne!(code, 0);
    assert!(err.contains("guard mode"), "{err}");
    let (code, _, err) = geo(&e, &["mcp", "mode", "orders", "record"]);
    assert_ne!(code, 0);
    assert!(err.contains("geo mcp record"), "{err}");
}

/// A child process that is killed when the test ends, however it ends.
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

fn http(port: u16, method: &str, path: &str, body: &str) -> (u16, String) {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer sk_test_aaaaaaaa\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut r = String::new();
    s.read_to_string(&mut r).unwrap();
    let status = r.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    (status, r.split("\r\n\r\n").nth(1).unwrap_or("").to_string())
}

#[test]
fn a_rest_service_is_recorded_through_the_forward_proxy_and_learned_as_a_twin() {
    if !node() {
        return;
    }
    let e = env();
    let mut svc = Command::new("node");
    svc.args([fixture("orders_rest.cjs").to_str().unwrap(), "0"]);
    let (svc, svc_port) = spawn_on_port(svc, "listening ");
    let base = format!("http://127.0.0.1:{svc_port}");
    let mut proxy = Command::new(GEO);
    proxy
        .arg("--home")
        .arg(&e.home)
        .args(["mcp", "record", "--http", &base, "--listen", "127.0.0.1:0", "--for", "10m", "--yes"])
        .current_dir(&e.project);
    let (proxy, proxy_port) = spawn_on_port(proxy, "Listening on http://127.0.0.1:");
    assert_eq!(http(proxy_port, "GET", "/orders", "").0, 200);
    assert_eq!(http(proxy_port, "GET", "/orders/ord_1001", "").0, 200);
    assert_eq!(http(proxy_port, "GET", "/orders/ord_1001/refunds", "").0, 200);
    let (st, body) =
        http(proxy_port, "POST", "/orders/ord_1001/refunds?api_key=zzz", r#"{"amount":3000,"currency":"USD"}"#);
    assert_eq!(st, 201, "{body}");
    assert_eq!(http(proxy_port, "GET", "/orders/ord_1001/refunds", "").0, 200);
    drop(proxy);
    drop(svc);

    let files = recordings(&e);
    assert_eq!(files.len(), 1);
    let text = std::fs::read_to_string(&files[0]).unwrap();
    assert!(
        text.contains("api_key=[redacted: secret]") && !text.contains("zzz") && !text.contains("sk_test_aaaaaaaa"),
        "{text}"
    );
    let (_, out, _) = geo(&e, &["mcp", "record", "--list"]);
    let id = out
        .lines()
        .find_map(|l| l.split_whitespace().next().filter(|w| w.contains('/')).map(String::from))
        .expect(&out);
    let (code, out, err) = geo(&e, &["mcp", "twin", &id, "--name", "ordersrest"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("learned from 5 recorded calls on "), "{out}");
    assert!(out.contains("REST service"), "{out}");
    let twin: J =
        serde_json::from_str(&std::fs::read_to_string(e.home.join("mcp/twins/ordersrest.json")).unwrap()).unwrap();
    assert_eq!(twin["rest"], true);
    assert!(
        twin["provider"]["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["path"] == "/orders/{order_id}/refunds" && o["behaviour"]["creates"] == "refunds")
    );
}
