//! Deterministic response projection and byte-budget compaction for MCP tool replies (plan M3).
//!
//! When an MCP server returns oversized JSON records, long lists, or multi-kilobyte text blobs,
//! smaller models lose accuracy and burn context tokens. [`compact_json_value`] applies a pure,
//! deterministic [`CompactionPolicy`] (`keep_fields`, `max_array_items`, `max_text_bytes`) and
//! returns explicit [`CompactionMeta`] (`truncated`, `total_items`, `omitted_bytes`) so callers
//! always know when data was shortened—and when no policy is set, values pass through untouched.

use serde_json::{Map, Value as J, json};
use std::collections::BTreeSet;

/// Policy controlling deterministic field projection, array length capping, and UTF-8-safe
/// string byte-budget compaction. When all fields are `None`, values are returned unchanged.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompactionPolicy {
    /// When `Some`, retain only object properties whose keys appear in this list.
    pub keep_fields: Option<Vec<String>>,
    /// When `Some(n)`, truncate JSON arrays to at most `n` elements.
    pub max_array_items: Option<usize>,
    /// When `Some(n)`, truncate JSON strings to at most `n` UTF-8 bytes without splitting
    /// any multi-byte code point.
    pub max_text_bytes: Option<usize>,
}

impl CompactionPolicy {
    /// Returns `true` when no projection or truncation rule is configured.
    pub fn is_noop(&self) -> bool {
        self.keep_fields.is_none() && self.max_array_items.is_none() && self.max_text_bytes.is_none()
    }
}

/// Explicit accounting of everything dropped or truncated by [`compact_json_value`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompactionMeta {
    /// True if any field was omitted, any array was shortened, or any string was truncated.
    pub truncated: bool,
    /// Original item count before truncation when one or more arrays exceeded `max_array_items`
    /// (summed across truncated arrays when multiple arrays are truncated).
    pub total_items: Option<usize>,
    /// Total UTF-8 bytes omitted from truncated strings.
    pub omitted_bytes: usize,
    /// Total object fields dropped by `keep_fields`.
    pub omitted_fields: usize,
    /// Total array elements dropped by `max_array_items`.
    pub omitted_items: usize,
}

impl CompactionMeta {
    /// Merge another [`CompactionMeta`] into `self`.
    pub fn merge(&mut self, other: &CompactionMeta) {
        self.truncated |= other.truncated;
        if let Some(t) = other.total_items {
            self.total_items = Some(self.total_items.unwrap_or(0) + t);
        }
        self.omitted_bytes += other.omitted_bytes;
        self.omitted_fields += other.omitted_fields;
        self.omitted_items += other.omitted_items;
    }

    /// Render explicit metadata as a JSON object suitable for attaching to compacted envelopes.
    pub fn to_json(&self) -> J {
        let mut obj = Map::new();
        obj.insert("truncated".into(), json!(self.truncated));
        if let Some(total) = self.total_items {
            obj.insert("total_items".into(), json!(total));
        }
        obj.insert("omitted_bytes".into(), json!(self.omitted_bytes));
        if self.omitted_fields > 0 {
            obj.insert("omitted_fields".into(), json!(self.omitted_fields));
        }
        if self.omitted_items > 0 {
            obj.insert("omitted_items".into(), json!(self.omitted_items));
        }
        J::Object(obj)
    }
}

/// Truncate `s` to at most `max_bytes` UTF-8 bytes on a valid char boundary, returning the
/// prefix slice and the exact number of omitted bytes.
fn truncate_utf8(s: &str, max_bytes: usize) -> (&str, usize) {
    if s.len() <= max_bytes {
        return (s, 0);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], s.len() - end)
}

fn compact_inner(
    value: J,
    keep: Option<&BTreeSet<&str>>,
    max_items: Option<usize>,
    max_bytes: Option<usize>,
    meta: &mut CompactionMeta,
) -> J {
    match value {
        J::String(s) => {
            if let Some(limit) = max_bytes {
                let (kept, omitted) = truncate_utf8(&s, limit);
                if omitted > 0 {
                    meta.truncated = true;
                    meta.omitted_bytes += omitted;
                    return J::String(kept.to_string());
                }
            }
            J::String(s)
        }
        J::Array(mut arr) => {
            let orig_len = arr.len();
            if let Some(limit) = max_items
                && orig_len > limit
            {
                meta.truncated = true;
                meta.total_items = Some(meta.total_items.unwrap_or(0) + orig_len);
                meta.omitted_items += orig_len - limit;
                arr.truncate(limit);
            }
            J::Array(arr.into_iter().map(|el| compact_inner(el, keep, max_items, max_bytes, meta)).collect())
        }
        J::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if let Some(allowed) = keep
                    && !allowed.contains(k.as_str())
                {
                    meta.truncated = true;
                    meta.omitted_fields += 1;
                    continue;
                }
                out.insert(k, compact_inner(v, keep, max_items, max_bytes, meta));
            }
            J::Object(out)
        }
        other => other,
    }
}

/// Deterministically project and compact `value` according to `policy`.
///
/// When `policy.is_noop()` is `true`, `value` is returned completely untouched with a
/// default (`truncated: false`) [`CompactionMeta`].
pub fn compact_json_value(value: J, policy: &CompactionPolicy) -> (J, CompactionMeta) {
    if policy.is_noop() {
        return (value, CompactionMeta::default());
    }
    let keep_set: Option<BTreeSet<&str>> =
        policy.keep_fields.as_ref().map(|fields| fields.iter().map(String::as_str).collect());
    let mut meta = CompactionMeta::default();
    let compacted = compact_inner(value, keep_set.as_ref(), policy.max_array_items, policy.max_text_bytes, &mut meta);
    (compacted, meta)
}

/// Apply `policy` to a single JSON-RPC line received from an MCP server.
///
/// - Requests, notifications, errors, non-JSON lines, and noop policies pass through byte-for-byte
///   unchanged.
/// - For MCP `tools/call` results containing a `result.content` array of `{type: "text", text}`
///   blocks, JSON text payloads are compacted via [`compact_json_value`] and plain text payloads
///   respect `max_text_bytes`; `result.structuredContent` (when present) is also compacted.
/// - For other JSON-RPC result objects, `result` itself is compacted.
/// - Whenever compaction drops or truncates anything, explicit metadata is attached under
///   `result._compaction` (`truncated`, `total_items`, `omitted_bytes`, etc.).
pub fn compact_mcp_line(line: &str, policy: &CompactionPolicy) -> String {
    if policy.is_noop() {
        return line.to_string();
    }
    let Ok(mut msg) = serde_json::from_str::<J>(line) else {
        return line.to_string();
    };
    // Only compact JSON-RPC replies carrying a `result` (never requests, notifications, or errors).
    if msg.get("method").is_some() || msg.get("result").is_none() {
        return line.to_string();
    }
    let Some(result) = msg.get_mut("result") else {
        return line.to_string();
    };

    let mut total_meta = CompactionMeta::default();
    let is_mcp_content = result.as_object().is_some_and(|o| o.get("content").and_then(J::as_array).is_some());

    if is_mcp_content {
        let obj = result.as_object_mut().unwrap();
        if let Some(J::Array(blocks)) = obj.get_mut("content") {
            let orig_blocks = blocks.len();
            if let Some(limit) = policy.max_array_items
                && orig_blocks > limit
            {
                total_meta.truncated = true;
                total_meta.total_items = Some(total_meta.total_items.unwrap_or(0) + orig_blocks);
                total_meta.omitted_items += orig_blocks - limit;
                blocks.truncate(limit);
            }
            for block in blocks.iter_mut() {
                if block.get("type").and_then(J::as_str) == Some("text")
                    && let Some(text_val) = block.get_mut("text")
                    && let Some(text) = text_val.as_str()
                {
                    if let Ok(inner_json) = serde_json::from_str::<J>(text)
                        && (inner_json.is_object() || inner_json.is_array())
                    {
                        let (compacted, m) = compact_json_value(inner_json, policy);
                        if m.truncated {
                            *text_val = J::String(compacted.to_string());
                            total_meta.merge(&m);
                        }
                    } else if let Some(limit) = policy.max_text_bytes {
                        let (kept, omitted) = truncate_utf8(text, limit);
                        if omitted > 0 {
                            *text_val = J::String(kept.to_string());
                            total_meta.truncated = true;
                            total_meta.omitted_bytes += omitted;
                        }
                    }
                }
            }
        }
        if let Some(structured) = obj.remove("structuredContent") {
            let (compacted, m) = compact_json_value(structured, policy);
            obj.insert("structuredContent".into(), compacted);
            total_meta.merge(&m);
        }
        if total_meta.truncated {
            obj.insert("_compaction".into(), total_meta.to_json());
        }
    } else {
        let taken = std::mem::replace(result, J::Null);
        let (mut compacted, m) = compact_json_value(taken, policy);
        total_meta.merge(&m);
        if total_meta.truncated
            && let Some(obj) = compacted.as_object_mut()
        {
            obj.insert("_compaction".into(), total_meta.to_json());
        }
        *result = compacted;
    }

    if total_meta.truncated { msg.to_string() } else { line.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noop_policy_never_modifies_values() {
        let orig = json!({"id": 1, "items": [1, 2, 3, 4], "note": "hello world"});
        let (out, meta) = compact_json_value(orig.clone(), &CompactionPolicy::default());
        assert_eq!(out, orig);
        assert_eq!(meta, CompactionMeta::default());
        assert!(!meta.truncated);
    }

    #[test]
    fn keep_fields_projects_objects_and_records_omitted_fields() {
        let val = json!([
            {"id": "o-1", "total": 100, "debug_blob": "huge", "internal": true},
            {"id": "o-2", "total": 250, "debug_blob": "huge2"}
        ]);
        let policy = CompactionPolicy { keep_fields: Some(vec!["id".into(), "total".into()]), ..Default::default() };
        let (out, meta) = compact_json_value(val, &policy);
        assert_eq!(out, json!([{"id": "o-1", "total": 100}, {"id": "o-2", "total": 250}]));
        assert!(meta.truncated);
        assert_eq!(meta.omitted_fields, 3);
        assert_eq!(meta.total_items, None);
        assert_eq!(meta.omitted_bytes, 0);
    }

    #[test]
    fn max_array_items_caps_arrays_and_reports_total_items() {
        let val = json!({"orders": [1, 2, 3, 4, 5]});
        let policy = CompactionPolicy { max_array_items: Some(2), ..Default::default() };
        let (out, meta) = compact_json_value(val, &policy);
        assert_eq!(out, json!({"orders": [1, 2]}));
        assert!(meta.truncated);
        assert_eq!(meta.total_items, Some(5));
        assert_eq!(meta.omitted_items, 3);
    }

    #[test]
    fn max_text_bytes_truncates_utf8_safely_and_counts_omitted_bytes() {
        // Multi-byte Devanagari text: "नमस्ते" is 18 UTF-8 bytes (6 chars * 3 bytes each).
        let hindi = "नमस्ते";
        assert_eq!(hindi.len(), 18);
        let policy = CompactionPolicy { max_text_bytes: Some(7), ..Default::default() };
        let (out, meta) = compact_json_value(json!({"msg": hindi}), &policy);
        // 7 bytes backs off cleanly to 6 bytes ("नम" = 2 * 3 bytes), omitting 12 bytes.
        assert_eq!(out["msg"], "नम");
        assert!(meta.truncated);
        assert_eq!(meta.omitted_bytes, 12);
    }

    #[test]
    fn compact_mcp_line_handles_tools_call_envelopes_and_leaves_notifications_untouched() {
        let policy = CompactionPolicy {
            keep_fields: Some(vec!["id".into(), "title".into()]),
            max_array_items: Some(2),
            max_text_bytes: Some(5),
        };
        // Notification is never modified.
        let notif = r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"extra":1}}"#;
        assert_eq!(compact_mcp_line(notif, &policy), notif);

        // MCP tools/call result with JSON payload inside text block.
        let inner = json!([
            {"id": "1", "title": "abcdefgh", "secret": "drop"},
            {"id": "2", "title": "ok", "secret": "drop"},
            {"id": "3", "title": "dropped", "secret": "drop"}
        ]);
        let reply = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "result": {
                "content": [{"type": "text", "text": inner.to_string()}]
            }
        })
        .to_string();
        let compacted: J = serde_json::from_str(&compact_mcp_line(&reply, &policy)).unwrap();
        let inner_out: J = serde_json::from_str(compacted["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(inner_out, json!([{"id": "1", "title": "abcde"}, {"id": "2", "title": "ok"}]));
        assert_eq!(compacted["result"]["_compaction"]["truncated"], true);
        assert_eq!(compacted["result"]["_compaction"]["total_items"], 3);
        assert_eq!(compacted["result"]["_compaction"]["omitted_bytes"], 3);
        assert_eq!(compacted["result"]["_compaction"]["omitted_fields"], 2);
        assert_eq!(compacted["result"]["_compaction"]["omitted_items"], 1);
    }
}
