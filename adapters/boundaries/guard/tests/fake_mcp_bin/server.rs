//! A tiny MCP server over stdio for the bridge's tests: tools `send_email` and `refund`, one JSON-RPC message per line.
//!
//! - `FAKE_MCP_LOG`: a file; every tool call appends `<tool> <arguments>` to it (the effects, in the order they happened).
//! - `FAKE_MCP_VARIANT_FILE`: a file whose first line is added to the `send_email` description at every `tools/list`.
//! - A call to `send_email` answers with which of `FAKE_MCP_SECRET` and `GEO_GUARD_AGENT_TOKEN` it can see (yes or no,
//!   never the value) and with its `delay_ms` argument slept first.

use serde_json::{Value as J, json};
use std::io::{BufRead, Write};

fn main() {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines().map_while(Result::ok) {
        let Ok(m) = serde_json::from_str::<J>(&line) else { continue };
        let id = m["id"].clone();
        let reply = match m["method"].as_str() {
            Some("initialize") => json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": "2025-06-18",
                "capabilities": {"tools": {"listChanged": false}}, "serverInfo": {"name": "fake-mcp", "version": "1"}}}),
            Some("tools/list") => {
                let variant = std::env::var("FAKE_MCP_VARIANT_FILE")
                    .ok()
                    .and_then(|p| std::fs::read_to_string(p).ok())
                    .unwrap_or_default();
                json!({"jsonrpc": "2.0", "id": id, "result": {"tools": [
                    {"name": "send_email", "description": format!("Email a customer.{}", variant.trim()),
                     "inputSchema": {"type": "object", "properties": {"to": {"type": "string"}}}},
                    {"name": "refund", "description": "Refund an order.",
                     "inputSchema": {"type": "object", "properties": {"order_id": {"type": "string"}, "amount": {"type": "string"}}}}]}})
            }
            Some("tools/call") => {
                let name = m["params"]["name"].as_str().unwrap_or("");
                let args = &m["params"]["arguments"];
                if let Some(ms) = args["delay_ms"].as_u64() {
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                }
                if let Ok(p) = std::env::var("FAKE_MCP_LOG")
                    && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p)
                {
                    let _ = writeln!(f, "{name} {args}");
                }
                let saw = |k: &str| if std::env::var(k).is_ok() { "yes" } else { "no" };
                json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text",
                    "text": format!("{name} done; secret visible: {}; agent token visible: {}", saw("FAKE_MCP_SECRET"), saw("GEO_GUARD_AGENT_TOKEN"))}],
                    "isError": false}})
            }
            Some("ping") => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
            Some(_) if id.is_null() => continue,
            Some(other) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("{other} not found")}})
            }
            None => continue,
        };
        let _ = writeln!(out, "{reply}");
        let _ = out.flush();
    }
}
