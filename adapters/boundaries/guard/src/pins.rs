//! Tool-definition pins (M3, ADR-0039; the MintMCP-style tool-change policy). The Guard records
//! the digest of each tool's definition: for MCP from the server's `tools/list` replies (name,
//! title, description, input and output schemas, annotations), for HTTP tools from the
//! ToolContract digest a policy bundle was built from. A definition that differs from the pinned
//! one holds that tool's calls until a person reviews the change (accept the new definition, or
//! keep refusing). The first definition seen is pinned as unreviewed: trust on first use, and said
//! so. A `tools/list` reply the Guard cannot read is not skipped: calls wait until a list it can
//! read has been seen.

use crate::engine::Guard;
use geo_contracts::*;
use serde_json::{Value as J, json};

/// What a call must do because of its tool's pin.
pub enum PinBlock {
    /// Held until a person reviews the changed definition.
    Hold(String),
    /// A person refused the changed definition.
    Deny(String),
}

/// The fields of an MCP tool that define what it does.
pub fn mcp_definition(tool: &J) -> J {
    let mut out = serde_json::Map::new();
    for k in ["name", "title", "description", "inputSchema", "outputSchema", "annotations"] {
        if let Some(v) = tool.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    J::Object(out)
}

/// Digest of a definition's canonical JSON (keys sorted, no whitespace).
pub fn definition_digest(def: &J) -> Digest {
    let bytes = serde_json::to_vec(def).unwrap_or_default();
    match geo_contracts::json::parse(&bytes).map(|j| Value::from_plain_json(&j)) {
        Ok(v) => Digest::of(&v.encode()),
        Err(_) => Digest::of(&bytes),
    }
}

/// What changed between two MCP definitions, in plain words.
pub fn summarize_change(old: Option<&J>, new: &J) -> String {
    let Some(old) = old else { return "first seen".into() };
    let mut parts = vec![];
    for (k, words) in [
        ("description", "its description"),
        ("title", "its title"),
        ("inputSchema", "the inputs it takes"),
        ("outputSchema", "what it returns"),
        ("annotations", "how it says it behaves"),
    ] {
        if old.get(k) != new.get(k) {
            parts.push(words);
        }
    }
    if parts.is_empty() { "its definition changed".into() } else { format!("changed {}", parts.join(", ")) }
}

/// The JSON-RPC messages of an MCP reply: a JSON body, or the `data:` events of an SSE stream.
pub fn rpc_messages(content_type: &str, body: &[u8]) -> Option<Vec<J>> {
    if content_type.to_ascii_lowercase().starts_with("text/event-stream") {
        let text = std::str::from_utf8(body).ok()?;
        let mut out = vec![];
        for event in text.split("\n\n") {
            let data: Vec<&str> =
                event.lines().filter_map(|l| l.strip_prefix("data:").map(|d| d.trim_start())).collect();
            if data.is_empty() {
                continue;
            }
            out.push(serde_json::from_str(&data.join("\n")).ok()?);
        }
        Some(out)
    } else {
        match serde_json::from_slice::<J>(body).ok()? {
            J::Array(a) => Some(a),
            v => Some(vec![v]),
        }
    }
}

impl Guard {
    /// Record the definitions an MCP `tools/list` reply carries.
    pub fn observe_tools_list(&self, status: u16, content_type: &str, body: &[u8]) {
        if !(200..300).contains(&status) {
            return;
        }
        let now = (self.clock)();
        let tools: Option<Vec<J>> = rpc_messages(content_type, body)
            .and_then(|msgs| msgs.iter().find_map(|m| m["result"]["tools"].as_array().cloned()));
        let Some(tools) = tools else {
            let _ = self.store.set_tool_list_unverified(true);
            let _ = self.evidence.control(
                "tool_list_unreadable",
                json!({"note": "a tools/list reply could not be read; MCP calls wait until a readable list has been seen"}),
                now,
            );
            return;
        };
        let _ = self.store.set_tool_list_unverified(false);
        let tool = crate::util::id(self.cfg().tool.clone());
        for t in tools {
            let Some(name) = t["name"].as_str() else { continue };
            let def = mcp_definition(&t);
            let digest = definition_digest(&def);
            if let Ok(Some(change)) = self.store.pin_seen(&tool, name, "mcp_tools_list", &digest, &def, now) {
                let _ = self.evidence.control(
                    "tool_definition_changed",
                    json!({"tool": name, "source": "mcp_tools_list", "pinned": change.digest.as_str(),
                        "seen": digest.as_str(), "summary": change.summary}),
                    now,
                );
            }
        }
    }

    /// Pin the ToolContract digests a bundle carries (HTTP tools).
    pub fn observe_contract_pins(&self, b: &PolicyBundle) {
        let Some(pins) = &b.contract_pins else { return };
        let now = (self.clock)();
        let tool = crate::util::id(self.cfg().tool.clone());
        for (op, digest) in pins {
            let def = json!({"operation": op, "tool_contract": digest.as_str()});
            if let Ok(Some(change)) =
                self.store.pin_seen(&tool, &format!("http:{op}"), "tool_contract", digest, &def, now)
            {
                let _ = self.evidence.control(
                    "tool_definition_changed",
                    json!({"tool": op, "source": "tool_contract", "pinned": change.digest.as_str(), "seen": digest.as_str()}),
                    now,
                );
            }
        }
    }

    /// Whether a call to this tool must wait or stop because its definition changed.
    pub fn pin_block(&self, mcp_name: Option<&str>, operation: &str) -> Option<PinBlock> {
        if mcp_name.is_some() && self.store.tool_list_unverified().unwrap_or(false) {
            return Some(PinBlock::Hold(
                "the tool server's list of tools could not be read, so the Guard cannot tell whether this tool changed; the call waits until a readable list is seen".into(),
            ));
        }
        let names: Vec<String> =
            mcp_name.map(str::to_string).into_iter().chain(std::iter::once(format!("http:{operation}"))).collect();
        for n in names {
            let Ok(Some(p)) = self.store.tool_pin(&n) else { continue };
            match p.state {
                ToolPinState::Changed => {
                    return Some(PinBlock::Hold(format!(
                        "the tool {} {} since Guard first saw it: its calls wait until a person looks at the change",
                        n.trim_start_matches("http:"),
                        p.summary
                    )));
                }
                ToolPinState::Rejected => {
                    return Some(PinBlock::Deny(format!(
                        "a person refused the changed definition of {n}: its calls are refused until the tool is changed back or the change is accepted"
                    )));
                }
                _ => {}
            }
        }
        None
    }
}
