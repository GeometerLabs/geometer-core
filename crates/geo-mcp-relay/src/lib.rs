//! A relay for the Model Context Protocol's line-delimited JSON-RPC (ADR-0053 decision 3; ADR-0052 slice 15).
//!
//! Two transports, one shape. The agent's MCP client writes one JSON-RPC message per line on stdin and reads lines on
//! stdout. Everything this crate says about itself goes to stderr, because stdout carries the protocol only.
//!
//! - [`Child`]: a server started as a child process. Used as it is by `geo-guard mcp-stdio`, which decides each
//!   request before it is sent, and by [`relay_stdio`], which passes every line through.
//! - [`relay_http`]: a Streamable HTTP server (`--url`). Each line is one POST; the answer, plain JSON or an event
//!   stream, comes back as lines. The transfer is done by the system's `curl` (so TLS and the system's certificates
//!   are curl's), and the request is given to it on its standard input, never in its arguments.
//!
//! Both take [`Hooks`]: a place to look at each line (the tool catalogue, later a recording) or to answer a request
//! instead of forwarding it (a try). The hooks cannot change a line that is forwarded.

pub mod compact;
pub use compact::{CompactionMeta, CompactionPolicy, compact_json_value, compact_mcp_line};

use serde_json::{Value as J, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

/// The protocol channel: standard output, shared by every thread that writes to the client.
pub type Out = Arc<Mutex<std::io::Stdout>>;

pub fn stdout() -> Out {
    Arc::new(Mutex::new(std::io::stdout()))
}

/// An id as a map key.
pub fn key(id: &J) -> String {
    id.to_string()
}

/// Write one line to the client.
pub fn emit(out: &Out, line: &str) {
    let mut o = out.lock().unwrap_or_else(|e| e.into_inner());
    let _ = o.write_all(line.as_bytes());
    let _ = o.write_all(b"\n");
    let _ = o.flush();
}

/// A JSON-RPC error answer, as one line. `data` is added when it is not null.
pub fn error_line(id: &J, code: i64, message: &str, data: J) -> String {
    let mut e = json!({"code": code, "message": message});
    if !data.is_null() {
        e["data"] = data;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": e}).to_string()
}

/// What to do with a line the client wrote.
pub enum Verdict {
    /// Send it on to the server.
    Forward,
    /// Do not send it; give the client this line instead (empty: nothing).
    Answer(String),
}

/// A look at the traffic. All methods default to doing nothing (pass-through).
pub trait Hooks: Send + Sync {
    fn client(&self, _line: &str) -> Verdict {
        Verdict::Forward
    }
    fn server(&self, _line: &str) {}
    /// Optional deterministic compaction policy applied to server JSON-RPC response lines
    /// before emitting them to the client. Returns `None` by default (pass-through).
    fn compaction(&self) -> Option<CompactionPolicy> {
        None
    }
}

/// Hooks that do nothing: a plain relay.
pub struct Plain;
impl Hooks for Plain {}

/// Wraps any [`Hooks`] implementation to attach a deterministic [`CompactionPolicy`]
/// to server response lines forwarded by [`relay_stdio`] or [`relay_http`].
pub struct CompactingHooks<H = Plain> {
    pub inner: H,
    pub policy: CompactionPolicy,
}

impl CompactingHooks<Plain> {
    pub fn new(policy: CompactionPolicy) -> Self {
        Self { inner: Plain, policy }
    }
}

impl<H: Hooks> Hooks for CompactingHooks<H> {
    fn client(&self, line: &str) -> Verdict {
        self.inner.client(line)
    }
    fn server(&self, line: &str) {
        self.inner.server(line);
    }
    fn compaction(&self) -> Option<CompactionPolicy> {
        (!self.policy.is_noop()).then(|| self.policy.clone())
    }
}

/// How to start the server.
#[derive(Default)]
pub struct Spec {
    pub program: String,
    pub args: Vec<String>,
    /// Variables added to the child's environment.
    pub env: Vec<(String, String)>,
    /// Variables of this process whose names start with this are removed from the child's environment.
    pub remove_prefix: Option<String>,
}

/// A server started as a child process: its stdin, the requests waiting for a reply, and the process.
pub struct Child {
    stdin: Mutex<std::process::ChildStdin>,
    pending: Mutex<HashMap<String, mpsc::Sender<String>>>,
    proc: Mutex<std::process::Child>,
}

impl Child {
    /// Start the server. Each line it writes is handed to a waiting [`Child::expect`] when it answers that request,
    /// and otherwise to `unmatched`. The returned handle is the reader thread, which ends when the server's output
    /// closes.
    pub fn spawn(
        spec: &Spec,
        unmatched: impl Fn(String) + Send + 'static,
    ) -> std::io::Result<(Arc<Child>, std::thread::JoinHandle<()>)> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        if let Some(p) = &spec.remove_prefix {
            for (k, _) in std::env::vars() {
                if k.starts_with(p.as_str()) {
                    cmd.env_remove(k);
                }
            }
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        let mut proc = cmd.spawn()?;
        let stdin = proc.stdin.take().expect("piped");
        let out = proc.stdout.take().expect("piped");
        let child =
            Arc::new(Child { stdin: Mutex::new(stdin), pending: Mutex::new(HashMap::new()), proc: Mutex::new(proc) });
        let c2 = child.clone();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if line.trim().is_empty() {
                    continue;
                }
                let v: J = serde_json::from_str(&line).unwrap_or(J::Null);
                let is_reply = v.get("method").is_none() && !v["id"].is_null();
                let waiter = if is_reply {
                    c2.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&key(&v["id"]))
                } else {
                    None
                };
                match waiter {
                    Some(tx) => {
                        let _ = tx.send(line);
                    }
                    None => unmatched(line),
                }
            }
        });
        Ok((child, reader))
    }

    /// Write one line to the server.
    pub fn send(&self, line: &str) -> std::io::Result<()> {
        let mut s = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        s.write_all(line.as_bytes())?;
        s.write_all(b"\n")?;
        s.flush()
    }

    /// Ask for the server's reply to the request with this id.
    pub fn expect(&self, id: &J) -> mpsc::Receiver<String> {
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(key(id), tx);
        rx
    }

    /// Stop waiting for that reply.
    pub fn forget(&self, id: &J) {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&key(id));
    }

    /// Stop the server.
    pub fn shutdown(&self) {
        let mut p = self.proc.lock().unwrap_or_else(|e| e.into_inner());
        let _ = p.kill();
        let _ = p.wait();
    }
}

/// Does this line answer a request of the server's own (it has no `method`)?
pub fn is_answer(v: &J) -> bool {
    v.is_object() && v.get("method").is_none()
}

/// Relay a stdio server unchanged: every line the client writes goes to the child, every line the child writes goes
/// to the client, in the order each side wrote them. Returns when the client closes its input or the child ends.
/// Returns the exit code (1 when the server could not be started).
pub fn relay_stdio(spec: &Spec, hooks: Arc<dyn Hooks>) -> i32 {
    let out = stdout();
    let (o2, h2) = (out.clone(), hooks.clone());
    let (child, reader) = match Child::spawn(spec, move |line| {
        h2.server(&line);
        let out_line = match h2.compaction() {
            Some(ref policy) if !policy.is_noop() => compact_mcp_line(&line, policy),
            _ => line,
        };
        emit(&o2, &out_line);
    }) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("geo mcp proxy: cannot start {}: {e}", spec.program);
            return 1;
        }
    };
    // The client's lines and "the server ended" arrive on one channel, so the loop below ends on either.
    let (tx, rx) = mpsc::channel::<Option<String>>();
    let tx_end = tx.clone();
    std::thread::spawn(move || {
        let _ = reader.join();
        let _ = tx_end.send(None);
    });
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if tx.send(Some(line)).is_err() {
                return;
            }
        }
        let _ = tx.send(None);
    });
    while let Ok(Some(line)) = rx.recv() {
        if line.trim().is_empty() {
            continue;
        }
        match hooks.client(&line) {
            Verdict::Answer(a) => {
                if !a.is_empty() {
                    emit(&out, &a);
                }
            }
            Verdict::Forward => {
                if child.send(&line).is_err() {
                    break;
                }
            }
        }
    }
    child.shutdown();
    0
}

/// Answer every request of the client with a JSON-RPC error that says `message`, and nothing is forwarded anywhere.
/// Notifications get no answer. Returns when the client closes its input. For a mode that cannot do what it was set
/// to (Guard that is not there): the agent is told why and nothing passes through.
pub fn refuse_all(message: &str, data: J) -> i32 {
    let out = stdout();
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let v: J = serde_json::from_str(&line).unwrap_or(J::Null);
        if v.get("method").is_some() && !v["id"].is_null() {
            emit(&out, &error_line(&v["id"], -32001, message, data.clone()));
        }
    }
    0
}

// -------------------------------------------------------------------------------------------------- HTTP

/// A value inside a curl configuration's double quotes.
fn curl_quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

type Reply = (u16, Vec<(String, String)>, Vec<u8>);

/// One POST to a Streamable HTTP server. Returns the status, the response headers (lower-cased names) and the body.
fn post(url: &str, headers: &[(String, String)], session: Option<&str>, body: &str) -> Result<Reply, String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("{url} is not an http or https address"));
    }
    let mut cfg = format!(
        "url = {}\nrequest = \"POST\"\nconnect-timeout = 15\nmax-time = 600\nheader = \"Content-Type: application/json\"\nheader = \"Accept: application/json, text/event-stream\"\n",
        curl_quote(url)
    );
    for (k, v) in headers {
        cfg.push_str(&format!("header = {}\n", curl_quote(&format!("{k}: {v}"))));
    }
    if let Some(s) = session {
        cfg.push_str(&format!("header = {}\n", curl_quote(&format!("Mcp-Session-Id: {s}"))));
    }
    cfg.push_str(&format!("data-binary = {}\n", curl_quote(body)));
    let mut child = Command::new("curl")
        .args(["--silent", "--show-error", "--include", "--no-buffer", "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run curl ({e}); an HTTP MCP server needs curl on this computer"))?;
    child.stdin.take().expect("piped").write_all(cfg.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = vec![];
    child.stdout.take().expect("piped").read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let mut err = String::new();
    let _ = child.stderr.take().expect("piped").read_to_string(&mut err);
    let st = child.wait().map_err(|e| e.to_string())?;
    if !st.success() && raw.is_empty() {
        return Err(err.trim().to_string());
    }
    // `--include` puts the header block first; a redirect or "100 Continue" puts more than one before the body.
    let mut rest = &raw[..];
    loop {
        let end = rest
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|i| (i, 4))
            .or_else(|| rest.windows(2).position(|w| w == b"\n\n").map(|i| (i, 2)));
        let Some((i, n)) = end else { return Err("the server's answer had no header block".into()) };
        let head = String::from_utf8_lossy(&rest[..i]).into_owned();
        let body = &rest[i + n..];
        let mut lines = head.lines();
        let status: u16 =
            lines.next().and_then(|l| l.split_whitespace().nth(1)).and_then(|s| s.parse().ok()).unwrap_or(0);
        if status == 100 {
            rest = body;
            continue;
        }
        let hs = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        return Ok((status, hs, body.to_vec()));
    }
}

/// The JSON messages of a response body: one JSON value, or the `data:` of each event of an event stream.
fn messages(content_type: &str, body: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(body);
    if content_type.contains("text/event-stream") {
        let mut out = vec![];
        let mut data = String::new();
        for l in text.lines().chain(std::iter::once("")) {
            if let Some(d) = l.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(d.strip_prefix(' ').unwrap_or(d));
            } else if l.is_empty() && !data.is_empty() {
                out.push(std::mem::take(&mut data));
            }
        }
        out
    } else if text.trim().is_empty() {
        vec![]
    } else {
        vec![text.trim().to_string()]
    }
}

/// Relay a Streamable HTTP server: each line the client writes is one POST. Messages are handled one at a time, in
/// order. `headers` go on every request (for example an authorization header). Returns when the client closes stdin.
pub fn relay_http(url: &str, headers: &[(String, String)], hooks: Arc<dyn Hooks>) -> i32 {
    let out = stdout();
    let mut session: Option<String> = None;
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        match hooks.client(&line) {
            Verdict::Answer(a) => {
                if !a.is_empty() {
                    emit(&out, &a);
                }
                continue;
            }
            Verdict::Forward => {}
        }
        let id = serde_json::from_str::<J>(&line)
            .ok()
            .map(|v| if v.get("method").is_some() { v["id"].clone() } else { J::Null })
            .unwrap_or(J::Null);
        match post(url, headers, session.as_deref(), &line) {
            Ok((status, hs, body)) => {
                if let Some((_, s)) = hs.iter().find(|(k, _)| k == "mcp-session-id") {
                    session = Some(s.clone());
                }
                let ct = hs.iter().find(|(k, _)| k == "content-type").map(|(_, v)| v.as_str()).unwrap_or("");
                let msgs = messages(ct, &body);
                let rpc = msgs.iter().any(|m| m.contains("\"jsonrpc\""));
                if status >= 400 && !rpc && !id.is_null() {
                    emit(
                        &out,
                        &error_line(
                            &id,
                            -32000,
                            &format!("the MCP server at {url} answered HTTP {status}"),
                            json!({"geometer": {"http_status": status}}),
                        ),
                    );
                    continue;
                }
                for m in msgs {
                    hooks.server(&m);
                    let out_line = match hooks.compaction() {
                        Some(ref policy) if !policy.is_noop() => compact_mcp_line(&m, policy),
                        _ => m,
                    };
                    emit(&out, &out_line);
                }
            }
            Err(e) => {
                if !id.is_null() {
                    emit(&out, &error_line(&id, -32000, &format!("could not reach the MCP server: {e}"), J::Null));
                } else {
                    eprintln!("geo mcp proxy: could not reach {url}: {e}");
                }
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn a_child_answers_a_request_and_other_lines_go_to_the_client_side() {
        let seen = Arc::new(Mutex::new(vec![]));
        let s2 = seen.clone();
        let spec = Spec {
            program: "sh".into(),
            args: vec![
                "-c".into(),
                r#"echo '{"jsonrpc":"2.0","method":"notifications/x"}'; read l; echo '{"jsonrpc":"2.0","id":7,"result":{"ok":true}}'"#.into(),
            ],
            ..Default::default()
        };
        let (child, reader) = Child::spawn(&spec, move |l| s2.lock().unwrap().push(l)).unwrap();
        let rx = child.expect(&json!(7));
        child.send(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#).unwrap();
        let reply = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(reply.contains("\"ok\":true"), "{reply}");
        reader.join().unwrap();
        assert_eq!(seen.lock().unwrap().len(), 1, "the notification is not an answer");
        child.shutdown();
    }

    #[test]
    fn the_child_environment_drops_the_marked_variables_and_adds_the_given_ones() {
        // SAFETY: a variable only this test reads, set before the child starts.
        unsafe { std::env::set_var("GEO_RELAYTEST_TOKEN", "x") };
        let spec = Spec {
            program: "sh".into(),
            args: vec![
                "-c".into(),
                r#"echo "{\"a\":\"${GEO_RELAYTEST_TOKEN:-none}\",\"b\":\"${ADDED:-none}\"}""#.into(),
            ],
            env: vec![("ADDED".into(), "yes".into())],
            remove_prefix: Some("GEO_RELAYTEST_".into()),
        };
        let seen = Arc::new(Mutex::new(vec![]));
        let s2 = seen.clone();
        let (_c, r) = Child::spawn(&spec, move |l| s2.lock().unwrap().push(l)).unwrap();
        r.join().unwrap();
        assert_eq!(seen.lock().unwrap()[0], r#"{"a":"none","b":"yes"}"#);
    }

    #[test]
    fn event_streams_and_plain_bodies_become_messages() {
        let sse = b"event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"n\"}\n\n";
        assert_eq!(messages("text/event-stream", sse).len(), 2);
        assert_eq!(messages("application/json", b"{\"a\":1}\n"), vec!["{\"a\":1}"]);
        assert!(messages("application/json", b"").is_empty());
        assert_eq!(curl_quote("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"");
    }

    #[test]
    fn a_post_carries_headers_and_the_session_and_the_body_stays_out_of_the_arguments() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", l.local_addr().unwrap());
        let t = std::thread::spawn(move || {
            let mut got = vec![];
            for _ in 0..2 {
                let (mut c, _) = l.accept().unwrap();
                let mut buf = vec![0u8; 8192];
                let mut n = 0;
                loop {
                    n += c.read(&mut buf[n..]).unwrap();
                    let t = String::from_utf8_lossy(&buf[..n]).into_owned();
                    if let Some(i) = t.find("\r\n\r\n") {
                        let len: usize = t
                            .lines()
                            .find_map(|x| {
                                x.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse().unwrap())
                            })
                            .unwrap_or(0);
                        if n >= i + 4 + len {
                            break;
                        }
                    }
                }
                got.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let body = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
                write!(c, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: s-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
            got
        });
        let h = vec![("Authorization".to_string(), "Bearer t".to_string())];
        let (st, hs, body) = post(&url, &h, None, r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#).unwrap();
        assert_eq!(st, 200);
        assert!(hs.contains(&("mcp-session-id".into(), "s-1".into())));
        assert!(String::from_utf8_lossy(&body).contains("result"));
        post(&url, &h, Some("s-1"), "{}").unwrap();
        let got = t.join().unwrap();
        assert!(got[0].contains("Bearer t") && got[0].contains("\"method\":\"ping\""), "{}", got[0]);
        assert!(!got[0].to_ascii_lowercase().contains("mcp-session-id"));
        assert!(got[1].to_ascii_lowercase().contains("mcp-session-id: s-1"), "{}", got[1]);
        assert!(post("file:///etc/passwd", &[], None, "{}").is_err());
    }

    #[test]
    fn compacting_hooks_only_activates_when_policy_is_non_noop() {
        assert!(Plain.compaction().is_none());
        assert!(CompactingHooks::new(CompactionPolicy::default()).compaction().is_none());
        let policy = CompactionPolicy { max_array_items: Some(3), ..Default::default() };
        assert_eq!(CompactingHooks::new(policy.clone()).compaction(), Some(policy));
    }
}
