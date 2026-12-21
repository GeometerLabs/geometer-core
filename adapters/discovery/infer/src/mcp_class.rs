//! Is an MCP tool a reading, a changing or unknown? (ADR-0053 decision 4.)
//!
//! The name decides first, with the verbs [`crate::contracts`] already uses (`list_`, `get_`, `search_` read;
//! `create_`, `update_`, `delete_`, `refund`, `send`, `cancel` change). The tool's annotations (`readOnlyHint`,
//! `destructiveHint`) are only hints: they never decide alone. An annotation that disagrees with the name makes the
//! tool unknown, and when the name says nothing a hint counts only if the tool's input fields agree with it.

use crate::contracts::{READISH, WRITE_VERBS};
use crate::openapi::McpTool;
use serde_json::Value as J;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Reading,
    Changing,
    Unknown,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Reading => "reading",
            Class::Changing => "changing",
            Class::Unknown => "unknown",
        }
    }
}

/// Input fields that point at a tool changing something.
const CHANGE_FIELDS: &[&str] = &[
    "amount",
    "idempotency_key",
    "recipient",
    "recipients",
    "to",
    "email",
    "payload",
    "content",
    "body",
    "message",
    "quantity",
    "price",
    "currency",
];
/// Input fields a lookup has.
const LOOKUP_FIELDS: &[&str] =
    &["query", "q", "limit", "cursor", "page", "offset", "filter", "filters", "fields", "sort", "search"];

/// More verbs a lookup tool starts with, beyond the ones contract inference uses.
const READ_MORE: &[&str] = &["retrieve", "read", "view", "show", "describe", "count", "browse"];

fn name_says(name: &str) -> Option<Class> {
    crate::util::snake(name).split('_').find_map(|w| {
        if WRITE_VERBS.contains(&w) {
            Some(Class::Changing)
        } else if READISH.contains(&w) || READ_MORE.contains(&w) {
            Some(Class::Reading)
        } else {
            None
        }
    })
}

fn annotation_says(t: &McpTool) -> Option<Class> {
    match (t.read_only, t.destructive) {
        (Some(true), _) => Some(Class::Reading),
        (Some(false), _) | (None, Some(true)) => Some(Class::Changing),
        _ => None,
    }
}

fn fields_say(schema: Option<&J>) -> Option<Class> {
    let props: Vec<String> = schema?.get("properties")?.as_object()?.keys().map(|k| crate::util::snake(k)).collect();
    if props.is_empty() {
        return None;
    }
    if props.iter().any(|p| CHANGE_FIELDS.contains(&p.as_str())) {
        return Some(Class::Changing);
    }
    props
        .iter()
        .all(|p| LOOKUP_FIELDS.contains(&p.as_str()) || p == "id" || p.ends_with("_id"))
        .then_some(Class::Reading)
}

/// The class of a tool and the reason, in words.
pub fn classify(t: &McpTool) -> (Class, String) {
    let (n, a) = (name_says(&t.name), annotation_says(t));
    match (n, a) {
        (Some(n), Some(a)) if n != a => (
            Class::Unknown,
            format!(
                "the name looks like a {} but the tool's own hint says {}; hints are not trusted alone",
                n.as_str(),
                a.as_str()
            ),
        ),
        (Some(n), Some(_)) => (n, format!("the name and the tool's hint agree: {}", n.as_str())),
        (Some(n), None) => (n, format!("by its name, a {}", n.as_str())),
        (None, Some(a)) if fields_say(t.input_schema.as_ref()) == Some(a) => {
            (a, format!("the tool's hint and its input fields agree: {}", a.as_str()))
        }
        (None, Some(_)) => {
            (Class::Unknown, "only the tool's own hint says; the name and fields do not confirm it".into())
        }
        (None, None) => match fields_say(t.input_schema.as_ref()) {
            Some(Class::Changing) => {
                (Class::Unknown, "its input fields look like a change, but its name does not say".into())
            }
            _ => (Class::Unknown, "the name and the tool's hints do not say".into()),
        },
    }
}

/// The input fields that would key a repeated call, when the tool does not declare itself idempotent: its required
/// fields that are not lists or objects. The same fields the inferred tool contract uses.
pub fn intent_fields(t: &McpTool) -> Vec<String> {
    if t.idempotent == Some(true) {
        return vec![];
    }
    let s = t.input_schema.as_ref();
    let ty = |k: &str| s.and_then(|s| s.pointer(&format!("/properties/{k}/type"))).and_then(|x| x.as_str());
    s.and_then(|s| s.get("required"))
        .and_then(|r| r.as_array())
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str())
        .filter(|k| !matches!(ty(k), Some("array") | Some("object")))
        .map(String::from)
        .collect()
}

/// A tool as the catalogue stores it (`annotations` and `inputSchema` as the server listed them).
pub fn tool_of(name: &str, annotations: Option<&J>, schema: Option<&J>) -> McpTool {
    let b = |k: &str| annotations.and_then(|a| a.get(k)).and_then(|x| x.as_bool());
    McpTool {
        name: name.to_string(),
        read_only: b("readOnlyHint"),
        destructive: b("destructiveHint"),
        idempotent: b("idempotentHint"),
        input_schema: schema.cloned(),
        description: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn t(name: &str, ro: Option<bool>, schema: J) -> McpTool {
        McpTool { name: name.into(), read_only: ro, input_schema: Some(schema), ..Default::default() }
    }

    #[test]
    fn names_decide_and_annotations_never_alone() {
        let s = json!({"type": "object", "properties": {"id": {}}});
        for n in ["list_orders", "get_customer", "retrieve_charge", "search_tickets", "getOrder", "read_graph"] {
            assert_eq!(classify(&t(n, None, s.clone())).0, Class::Reading, "{n}");
        }
        for n in
            ["create_refund", "update_ticket", "delete_file", "refund", "send_email", "cancel_order", "payments_refund"]
        {
            assert_eq!(classify(&t(n, None, s.clone())).0, Class::Changing, "{n}");
        }
        // A hint that disagrees with the name: unknown, not trusted.
        let (c, why) = classify(&t("delete_file", Some(true), s.clone()));
        assert_eq!(c, Class::Unknown);
        assert!(why.contains("not trusted alone"), "{why}");
        // A hint alone does not decide; with fields that agree it does.
        assert_eq!(classify(&t("frobnicate", Some(true), json!({"properties": {"note": {}}}))).0, Class::Unknown);
        assert_eq!(
            classify(&t("frobnicate", Some(true), json!({"properties": {"order_id": {}, "limit": {}}}))).0,
            Class::Reading
        );
        assert_eq!(classify(&t("frobnicate", Some(false), json!({"properties": {"amount": {}}}))).0, Class::Changing);
        assert_eq!(classify(&t("frobnicate", None, json!({"properties": {"amount": {}}}))).0, Class::Unknown);
        let from_catalogue = tool_of("get_x", Some(&json!({"readOnlyHint": true})), None);
        assert_eq!(classify(&from_catalogue).0, Class::Reading);
    }
}
