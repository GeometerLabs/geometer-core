//! A deterministic in-process OpenAI-compatible stand-in server (plain http on
//! loopback, or TLS with a geo-tls test CA leaf) that records every request. Test support
//! only (feature `standin`): qualification of the provider boundary runs against it, never
//! against a hosted API.

use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: J,
    pub raw: String,
}

impl Seen {
    pub fn header(&self, k: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
    }
}

pub struct Standin {
    pub port: u16,
    pub seen: Arc<Mutex<Vec<Seen>>>,
}

impl Standin {
    pub fn addr(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }
    pub fn posts(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().iter().filter(|s| s.method == "POST").cloned().collect()
    }
    pub fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

/// How the stand-in answers: a status and a JSON body.
pub type Handler = Box<dyn Fn(&Seen) -> (u16, J) + Send + Sync>;

/// The ordinary chat-completions (and OpenAI Responses API `/v1/responses`, D13) answer:
/// tool calls when tools are sent, else JSON text.
pub fn ordinary(s: &Seen) -> (u16, J) {
    let path = s.path.split('?').next().unwrap_or("");
    if s.method == "GET" {
        if path.ends_with("/models") {
            return (
                200,
                json!({"data": [{"id": "qwen-big", "pricing": {"currency": "USD", "prompt_usd_per_million_tokens": 0.4, "completion_usd_per_million_tokens": 1.6}, "max_tokens_cap": 4096}]}),
            );
        }
        return (404, json!({"error": "not found"}));
    }
    if s.method == "POST" && path.ends_with("/responses") {
        return ordinary_responses(s);
    }
    if s.body.get("tools").is_some() {
        return (
            200,
            json!({"choices": [{"finish_reason": "tool_calls", "message": {"role": "assistant", "content": null,
                "tool_calls": [{"id": "call_1", "type": "function",
                    "function": {"name": "refund", "arguments": "{\"order_id\":\"o-1\",\"amount\":\"75.00\"}"}}]}}],
                "usage": {"prompt_tokens": 90, "completion_tokens": 20}}),
        );
    }
    (
        200,
        json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "{\"proposals\": []}"}}],
            "usage": {"prompt_tokens": 321, "completion_tokens": 12}}),
    )
}

/// Deterministic OpenAI Responses API (`POST /v1/responses`) handler for the in-process stand-in (D13):
/// extracts user input from string or message array, maps flat or nested function tool definitions,
/// and returns a completed `response` object with `function_call` or `message` output items.
pub fn ordinary_responses(s: &Seen) -> (u16, J) {
    let model = s.body["model"].as_str().unwrap_or("standin");
    let has_tool_output = s.body["input"]
        .as_array()
        .is_some_and(|items| items.iter().any(|it| it["type"] == "function_call_output"));
    let first_tool = s.body["tools"].as_array().and_then(|ts| {
        ts.iter().find_map(|t| {
            t["name"]
                .as_str()
                .or_else(|| t["function"]["name"].as_str())
                .map(String::from)
        })
    });
    let output = if let Some(name) = first_tool.as_ref().filter(|_| !has_tool_output) {
        let args = if name == "refund" {
            "{\"order_id\":\"o-1\",\"amount\":\"75.00\"}"
        } else {
            "{}"
        };
        json!([{
            "type": "function_call",
            "id": "fc_call_1",
            "call_id": "call_1",
            "name": name,
            "arguments": args,
            "status": "completed"
        }])
    } else {
        json!([{
            "type": "message",
            "id": "msg_1",
            "status": "completed",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "{\"proposals\": []}", "annotations": []}]
        }])
    };
    let (inp, out) = if has_tool_output || first_tool.is_none() { (321, 12) } else { (90, 20) };
    (
        200,
        json!({
            "id": "resp_standin_1",
            "object": "response",
            "status": "completed",
            "model": model,
            "output": output,
            "usage": {"input_tokens": inp, "output_tokens": out, "total_tokens": inp + out}
        }),
    )
}

pub fn serve(tls: Option<Arc<rustls::ServerConfig>>, handler: Handler) -> Standin {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(vec![]));
    let s2 = seen.clone();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let (seen, handler, tls) = (s2.clone(), handler.clone(), tls.clone());
            std::thread::spawn(move || {
                let _ = match tls {
                    Some(cfg) => {
                        let conn = rustls::ServerConnection::new(cfg).unwrap();
                        let mut s = rustls::StreamOwned::new(conn, c);
                        let r = one(&mut s, &seen, &handler);
                        s.conn.send_close_notify();
                        let _ = s.flush();
                        r
                    }
                    None => {
                        let mut c = c;
                        one(&mut c, &seen, &handler)
                    }
                };
            });
        }
    });
    Standin { port, seen }
}

fn one<S: Read + Write>(s: &mut S, seen: &Arc<Mutex<Vec<Seen>>>, handler: &Handler) -> std::io::Result<()> {
    let mut r = BufReader::new(&mut *s);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
    let (mut headers, mut len, mut raw) = (vec![], 0usize, line.clone());
    loop {
        let mut h = String::new();
        r.read_line(&mut h)?;
        raw.push_str(&h);
        if h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().unwrap_or(0);
            }
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    raw.push_str(&String::from_utf8_lossy(&body));
    let seen_one = Seen { method, path, headers, body: serde_json::from_slice(&body).unwrap_or(J::Null), raw };
    seen.lock().unwrap().push(seen_one.clone());
    let (code, mut reply) = handler(&seen_one);
    // A reserved key `__headers` in the reply becomes response headers.
    let mut extra = String::new();
    if let Some(h) = reply.as_object_mut().and_then(|o| o.remove("__headers"))
        && let Some(h) = h.as_object()
    {
        for (k, v) in h {
            extra.push_str(&format!("{k}: {}\r\n", v.as_str().unwrap_or("")));
        }
    }
    let b = reply.to_string();
    drop(r);
    write!(
        s,
        "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{b}",
        b.len()
    )?;
    s.flush()
}

/// A TLS server configuration for `host`, and the CA certificate file that trusts it.
pub fn tls_for(host: &str, dir: &std::path::Path) -> (Arc<rustls::ServerConfig>, std::path::PathBuf) {
    let ca = geo_tls::Ca::create("models-test", &[host.to_string()], Default::default()).unwrap();
    let leaf = ca.issue(&[host.to_string()]).unwrap();
    let certs = vec![CertificateDer::from_pem_slice(leaf.cert_pem.as_bytes()).unwrap()];
    let key = PrivateKeyDer::from_pem_slice(leaf.key_pem.as_bytes()).unwrap();
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .unwrap();
    let f = dir.join("ca.pem");
    std::fs::write(&f, ca.cert_pem()).unwrap();
    (Arc::new(cfg), f)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(path: &str, body: J) -> Seen {
        Seen { method: "POST".into(), path: path.into(), headers: vec![], raw: body.to_string(), body }
    }

    #[test]
    fn ordinary_handles_responses_api_tool_calls_and_text_replies() {
        // With tools and string input: returns completed response with function_call item.
        let (code, body) = ordinary(&seen(
            "/v1/responses",
            json!({
                "model": "gpt-4o",
                "input": "Refund order o-1",
                "tools": [{"type": "function", "name": "refund", "parameters": {"type": "object"}}]
            }),
        ));
        assert_eq!(code, 200);
        assert_eq!(body["object"], "response");
        assert_eq!(body["status"], "completed");
        assert_eq!(body["output"][0]["type"], "function_call");
        assert_eq!(body["output"][0]["name"], "refund");

        // After function_call_output in message array: returns completed message item.
        let (code2, body2) = ordinary(&seen(
            "/v1/responses",
            json!({
                "model": "gpt-4o",
                "input": [
                    {"role": "user", "content": "Refund order o-1"},
                    {"type": "function_call_output", "call_id": "call_1", "output": "{\"ok\":true}"}
                ],
                "tools": [{"type": "function", "name": "refund", "parameters": {"type": "object"}}]
            }),
        ));
        assert_eq!(code2, 200);
        assert_eq!(body2["status"], "completed");
        assert_eq!(body2["output"][0]["type"], "message");
        assert_eq!(body2["output"][0]["content"][0]["type"], "output_text");

        // Text-only without tools: returns completed message item.
        let (code3, body3) = ordinary(&seen("/v1/responses", json!({"model": "gpt-4o", "input": "hello"})));
        assert_eq!(code3, 200);
        assert_eq!(body3["output"][0]["type"], "message");
    }
}
