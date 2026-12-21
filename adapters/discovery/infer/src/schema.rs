//! Dynamic AST/OpenAPI JSON-Schema constraint builder for zero-config onboarding (plan M1 / R12).
//!
//! Reads the statically discovered tool contracts (`[[tool]]` blocks in [`crate::Inferred::tools_toml`]
//! and [`crate::contracts::ToolSummary`]) plus optional SQL table/column catalogs and builds a strict
//! JSON Schema with closed `enum` constraints for rule-proposal requests. This ensures a local model
//! (such as `qwen3:8b`) cannot emit malformed JSON, invent non-existent tool routes or field names,
//! or propose unexpressible rule families.

use crate::Inferred;
use crate::contracts::ToolSummary;
use serde_json::{Map, Value as J, json};
use std::collections::{BTreeMap, BTreeSet};

/// Expressible Geometer rule families accepted by the proposal parser.
pub const EXPRESSIBLE_FAMILIES: &[&str] = &[
    "not_null",
    "value_domain",
    "unique_key",
    "reference",
    "numeric_bound",
    "at_most_once_effect",
];

/// Discovered schema inputs extracted from AST/OpenAPI/MCP onboarding inference.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscoveredSchemaInputs {
    /// Discovered tool id -> sorted, deduplicated operation names.
    pub tool_operations: BTreeMap<String, Vec<String>>,
    /// Discovered tool/operation parameter or key field names (from OpenAPI/AST/entity/intent keys).
    pub parameter_fields: Vec<String>,
    /// Optional SQL tables (`"service.table"`) -> column names.
    pub tables: BTreeMap<String, Vec<String>>,
    /// Optional excerpt paths shown to the model.
    pub excerpt_paths: Vec<String>,
    /// Optional explicit subset of rule families; empty enables all applicable expressible families.
    pub families: Vec<String>,
}

/// Extract discovered tool/operation routes and parameter field names from an [`Inferred`] onboarding result.
pub fn extract_from_inferred(inferred: &Inferred) -> DiscoveredSchemaInputs {
    let mut tool_ops: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut fields: BTreeSet<String> = BTreeSet::new();

    if let Ok(tbl) = toml::from_str::<toml::Table>(&inferred.tools_toml)
        && let Some(tools) = tbl.get("tool").and_then(|v| v.as_array())
    {
        for tool in tools {
            let Some(id) = tool.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
                continue;
            };
            let entry = tool_ops.entry(id.to_string()).or_default();
            for key in ["contract", "contracts", "operation", "operations"] {
                if let Some(ops) = tool.get(key).and_then(|v| v.as_array()) {
                    for op in ops {
                        if let Some(name) = op
                            .get("operation")
                            .or_else(|| op.get("name"))
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            entry.insert(name.to_string());
                        }
                        for fkey in ["entity_key", "entity_keys", "intent_key", "intent_keys", "keys"] {
                            if let Some(arr) = op.get(fkey).and_then(|v| v.as_array()) {
                                for f in arr.iter().filter_map(|x| x.as_str()).filter(|s| !s.is_empty()) {
                                    fields.insert(f.to_string());
                                }
                            } else if let Some(s) = op.get(fkey).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                                fields.insert(s.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    // Also pick up operation and key facts recorded during static inference.
    for fact in &inferred.facts {
        match fact.kind.as_str() {
            "operation" => {
                if let Some((tool, op)) = fact.subject.split_once('.')
                    && !tool.is_empty()
                    && !op.is_empty()
                {
                    tool_ops.entry(tool.to_string()).or_default().insert(op.to_string());
                }
            }
            "entity_key" | "intent_key" => {
                for tok in fact.detail.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-') {
                    if !tok.is_empty() {
                        fields.insert(tok.to_string());
                    }
                }
            }
            _ => {}
        }
    }

    DiscoveredSchemaInputs {
        tool_operations: tool_ops
            .into_iter()
            .filter(|(_, ops)| !ops.is_empty())
            .map(|(k, ops)| (k, ops.into_iter().collect()))
            .collect(),
        parameter_fields: fields.into_iter().collect(),
        ..DiscoveredSchemaInputs::default()
    }
}

/// Extract discovered tool/operation routes and parameter keys directly from [`ToolSummary`] values.
pub fn extract_from_summaries(summaries: &[ToolSummary]) -> DiscoveredSchemaInputs {
    let mut tool_ops: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut fields: BTreeSet<String> = BTreeSet::new();
    for s in summaries {
        if s.id.is_empty() {
            continue;
        }
        let entry = tool_ops.entry(s.id.clone()).or_default();
        for op in &s.ops {
            if !op.name.is_empty() {
                entry.insert(op.name.clone());
            }
            for k in &op.keys {
                if !k.is_empty() {
                    fields.insert(k.clone());
                }
            }
        }
    }
    DiscoveredSchemaInputs {
        tool_operations: tool_ops
            .into_iter()
            .filter(|(_, ops)| !ops.is_empty())
            .map(|(k, ops)| (k, ops.into_iter().collect()))
            .collect(),
        parameter_fields: fields.into_iter().collect(),
        ..DiscoveredSchemaInputs::default()
    }
}

fn string_enum(values: &[String]) -> J {
    json!({"type": "string", "enum": values})
}

fn citations_schema(excerpt_paths: &[String]) -> J {
    let path_schema = if excerpt_paths.is_empty() {
        json!({"type": "string", "minLength": 1})
    } else {
        string_enum(excerpt_paths)
    };
    json!({
        "type": "array",
        "minItems": 1,
        "items": {
            "type": "object",
            "additionalProperties": false,
            "required": ["path", "start_line", "end_line"],
            "properties": {
                "path": path_schema,
                "start_line": {"type": "integer", "minimum": 1},
                "end_line": {"type": "integer", "minimum": 1}
            }
        }
    })
}

fn branch(family: &str, extra_req: &[&str], mut props: Map<String, J>, citations: &J) -> J {
    props.insert("family".into(), json!({"type": "string", "enum": [family]}));
    props.insert("citations".into(), citations.clone());
    props.insert("rationale".into(), json!({"type": "string"}));
    let mut req = Vec::with_capacity(extra_req.len() + 3);
    req.push("family");
    req.extend_from_slice(extra_req);
    req.push("citations");
    req.push("rationale");
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": req,
        "properties": props
    })
}

/// Build a strict JSON Schema constraining rule proposals to the discovered tools, operations,
/// parameter/column fields, excerpt paths, and expressible Geometer rule families.
pub fn build_onboarding_rule_schema(inputs: &DiscoveredSchemaInputs) -> J {
    let enabled: BTreeSet<&str> = if inputs.families.is_empty() {
        EXPRESSIBLE_FAMILIES.iter().copied().collect()
    } else {
        inputs
            .families
            .iter()
            .filter_map(|f| EXPRESSIBLE_FAMILIES.iter().copied().find(|&ok| ok == f.as_str()))
            .collect()
    };
    let excerpt_paths: Vec<String> = inputs
        .excerpt_paths
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let citations = citations_schema(&excerpt_paths);
    let mut branches: Vec<J> = Vec::new();

    // Table/column rule families (when SQL tables are discovered).
    let tables: BTreeMap<String, Vec<String>> = inputs
        .tables
        .iter()
        .filter(|(t, _)| !t.is_empty())
        .map(|(t, cols)| {
            let set: BTreeSet<String> = cols.iter().filter(|c| !c.is_empty()).cloned().collect();
            (t.clone(), set.into_iter().collect())
        })
        .filter(|(_, cols): &(String, Vec<String>)| !cols.is_empty())
        .collect();

    if !tables.is_empty() {
        let all_tables: Vec<String> = tables.keys().cloned().collect();
        let all_cols: Vec<String> =
            tables.values().flatten().cloned().collect::<BTreeSet<_>>().into_iter().collect();
        for (table, cols) in &tables {
            if enabled.contains("not_null") {
                let mut props = Map::new();
                props.insert("table".into(), string_enum(std::slice::from_ref(table)));
                props.insert("column".into(), string_enum(cols));
                branches.push(branch("not_null", &["table", "column"], props, &citations));
            }
            if enabled.contains("value_domain") {
                let mut props = Map::new();
                props.insert("table".into(), string_enum(std::slice::from_ref(table)));
                props.insert("column".into(), string_enum(cols));
                props.insert(
                    "allowed".into(),
                    json!({"type": "array", "minItems": 1, "items": {"type": ["string", "number", "boolean", "null"]}}),
                );
                branches.push(branch("value_domain", &["table", "column", "allowed"], props, &citations));
            }
            if enabled.contains("unique_key") {
                let mut props = Map::new();
                props.insert("table".into(), string_enum(std::slice::from_ref(table)));
                props.insert("columns".into(), json!({"type": "array", "minItems": 1, "items": string_enum(cols)}));
                branches.push(branch("unique_key", &["table", "columns"], props, &citations));
            }
            if enabled.contains("numeric_bound") {
                let mut props = Map::new();
                props.insert("table".into(), string_enum(std::slice::from_ref(table)));
                props.insert("column".into(), string_enum(cols));
                props.insert("min".into(), json!({"type": ["number", "null"]}));
                props.insert("max".into(), json!({"type": ["number", "null"]}));
                branches.push(branch("numeric_bound", &["table", "column", "min", "max"], props, &citations));
            }
        }
        if enabled.contains("reference") {
            let mut props = Map::new();
            props.insert("table".into(), string_enum(&all_tables));
            props.insert("columns".into(), json!({"type": "array", "minItems": 1, "items": string_enum(&all_cols)}));
            props.insert("target_table".into(), string_enum(&all_tables));
            props.insert(
                "target_columns".into(),
                json!({"type": "array", "minItems": 1, "items": string_enum(&all_cols)}),
            );
            branches.push(branch(
                "reference",
                &["table", "columns", "target_table", "target_columns"],
                props,
                &citations,
            ));
        }
    }

    // Tool/operation rule families (from OpenAPI/AST/MCP onboarding).
    if enabled.contains("at_most_once_effect") {
        for (tool, ops) in &inputs.tool_operations {
            if tool.is_empty() || ops.is_empty() {
                continue;
            }
            let dedup_ops: Vec<String> = ops.iter().filter(|o| !o.is_empty()).cloned().collect::<BTreeSet<_>>().into_iter().collect();
            if dedup_ops.is_empty() {
                continue;
            }
            let mut props = Map::new();
            props.insert("tool".into(), string_enum(std::slice::from_ref(tool)));
            props.insert("operation".into(), string_enum(&dedup_ops));
            branches.push(branch("at_most_once_effect", &["tool", "operation"], props, &citations));
        }
    }

    let proposals = if branches.is_empty() {
        json!({"type": "array", "maxItems": 0})
    } else if branches.len() == 1 {
        json!({"type": "array", "maxItems": 8, "items": branches.into_iter().next().unwrap()})
    } else {
        json!({"type": "array", "maxItems": 8, "items": {"anyOf": branches}})
    };

    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["proposals"],
        "properties": {
            "proposals": proposals
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{Effect, OpSummary};

    #[test]
    fn extracts_tools_ops_and_keys_from_inferred_toml_and_builds_closed_schema() {
        let inferred = Inferred {
            tools_toml: r#"
[[tool]]
id = "stripe"
hosts = ["api.stripe.com"]

[[tool.contract]]
operation = "create_refund"
entity_keys = ["charge_id"]
intent_keys = ["charge_id", "amount"]

[[tool.contract]]
operation = "list_charges"
"#
            .into(),
            ..Default::default()
        };
        let extracted = extract_from_inferred(&inferred);
        assert_eq!(
            extracted.tool_operations.get("stripe").unwrap(),
            &vec!["create_refund".to_string(), "list_charges".to_string()]
        );
        assert_eq!(extracted.parameter_fields, vec!["amount".to_string(), "charge_id".to_string()]);

        let schema = build_onboarding_rule_schema(&extracted);
        let item = &schema["properties"]["proposals"]["items"];
        assert_eq!(item["properties"]["family"]["enum"], json!(["at_most_once_effect"]));
        assert_eq!(item["properties"]["tool"]["enum"], json!(["stripe"]));
        assert_eq!(item["properties"]["operation"]["enum"], json!(["create_refund", "list_charges"]));
        assert_eq!(item["additionalProperties"], false);
    }

    #[test]
    fn extracts_from_tool_summaries_and_rejects_unexpressible_families() {
        let summaries = vec![ToolSummary {
            id: "orders".into(),
            host: "orders.internal".into(),
            provider: None,
            prefix: "/v1".into(),
            tls: false,
            ops: vec![
                OpSummary {
                    name: "cancel_order".into(),
                    method: "POST".into(),
                    path: "/v1/orders/{order_id}/cancel".into(),
                    effect: Effect::Effect,
                    keys: vec!["order_id".into()],
                },
                OpSummary {
                    name: "get_order".into(),
                    method: "GET".into(),
                    path: "/v1/orders/{order_id}".into(),
                    effect: Effect::Read,
                    keys: vec!["order_id".into()],
                },
            ],
        }];
        let mut inputs = extract_from_summaries(&summaries);
        inputs.families = vec!["at_most_once_effect".into(), "bogus_family".into()];
        let schema = build_onboarding_rule_schema(&inputs);
        let item = &schema["properties"]["proposals"]["items"];
        assert_eq!(item["properties"]["tool"]["enum"], json!(["orders"]));
        assert_eq!(item["properties"]["operation"]["enum"], json!(["cancel_order", "get_order"]));
        assert!(!schema.to_string().contains("bogus_family"));
    }
}
