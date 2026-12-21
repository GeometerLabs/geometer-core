//! Dynamic JSON-Schema builder for constrained rule-proposal decoding (plan M1 / R12).
//!
//! Takes discovered catalog entities (SQL `service.table` namespaces with their columns,
//! discovered tool/operation routes from AST/OpenAPI/tool contracts, shown excerpt paths,
//! and expressible Geometer rule families) and emits a strict JSON Schema with closed
//! `enum` constraints and `additionalProperties: false`.
//!
//! When passed via [`crate::Request::response_schema`] to Ollama (`/api/chat` `format`) or
//! an OpenAI/vLLM backend (`response_format: json_schema`), the decoder's grammar mask
//! prevents the model from emitting malformed JSON, non-existent tables/columns/routes, or
//! unexpressible rule families.

use serde_json::{Map, Value as J, json};
use std::collections::{BTreeMap, BTreeSet};

/// Rule families the Geometer proposal pipeline (`geo_rules::propose::model`) can parse
/// and validate. Any family name outside this list is unexpressible and excluded from
/// generated schemas.
pub const EXPRESSIBLE_FAMILIES: &[&str] = &[
    "not_null",
    "value_domain",
    "unique_key",
    "reference",
    "numeric_bound",
    "at_most_once_effect",
];

/// Table-level threshold above which per-table paired `anyOf` branches collapse to
/// closed global `table` / `column` enums so grammar compilation stays compact.
const PER_TABLE_PAIRING_LIMIT: usize = 24;

/// Inputs discovered statically from SQL schemas, OpenAPI specs, AST scans, and tool
/// contracts used to constrain a rule-proposal model call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleProposalSchemaInput {
    /// Discovered SQL tables (`"service.table"`) mapped to their column names.
    pub tables: BTreeMap<String, Vec<String>>,
    /// Discovered tool identifiers mapped to their operation names (`tool -> [operation]`).
    pub tool_operations: BTreeMap<String, Vec<String>>,
    /// Excerpt file paths shown to the model; when non-empty, `citations[].path` is
    /// constrained to this closed `enum`.
    pub excerpt_paths: Vec<String>,
    /// Explicit subset of Geometer rule families to allow. When empty, all expressible
    /// families applicable to the discovered `tables` and `tool_operations` are enabled.
    /// Any unknown / unexpressible family name is ignored.
    pub families: Vec<String>,
    /// Upper bound on the `proposals` array length (defaults to 8).
    pub max_proposals: usize,
}

impl Default for RuleProposalSchemaInput {
    fn default() -> Self {
        Self {
            tables: BTreeMap::new(),
            tool_operations: BTreeMap::new(),
            excerpt_paths: Vec::new(),
            families: Vec::new(),
            max_proposals: 8,
        }
    }
}

impl RuleProposalSchemaInput {
    /// Construct inputs from flat slices of discovered `(tool, operation)` pairs,
    /// `(table, columns)` pairs, excerpt paths, and optional family names.
    pub fn from_discovered(
        tool_ops: impl IntoIterator<Item = (String, String)>,
        tables: impl IntoIterator<Item = (String, Vec<String>)>,
        excerpt_paths: Vec<String>,
        families: Vec<String>,
    ) -> Self {
        let mut table_map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (t, cols) in tables {
            if t.is_empty() {
                continue;
            }
            let entry = table_map.entry(t).or_default();
            for c in cols {
                if !c.is_empty() {
                    entry.insert(c);
                }
            }
        }
        let mut tool_map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (tool, op) in tool_ops {
            if !tool.is_empty() && !op.is_empty() {
                tool_map.entry(tool).or_default().insert(op);
            }
        }
        Self {
            tables: table_map.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect(),
            tool_operations: tool_map.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect(),
            excerpt_paths,
            families,
            ..Self::default()
        }
    }
}

fn string_enum(values: &[String]) -> J {
    json!({
        "type": "string",
        "enum": values,
    })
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

fn strict_object(required: &[&str], props: Map<String, J>) -> J {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": required,
        "properties": props,
    })
}

fn proposal_branch(
    family: &str,
    extra_required: &[&str],
    mut props: Map<String, J>,
    citations: &J,
) -> J {
    props.insert("family".into(), json!({"type": "string", "enum": [family]}));
    props.insert("citations".into(), citations.clone());
    props.insert("rationale".into(), json!({"type": "string"}));
    let mut required: Vec<&str> = Vec::with_capacity(extra_required.len() + 3);
    required.push("family");
    required.extend_from_slice(extra_required);
    required.push("citations");
    required.push("rationale");
    strict_object(&required, props)
}

/// Emit a deterministic strict JSON Schema for Geometer rule proposals.
///
/// Closed `enum` constraints lock every table name, column name, tool id, operation name,
/// excerpt path, and rule family to what static discovery actually found. When neither
/// tables nor tool operations are available (or no expressible families are enabled), the
/// schema restricts `proposals` to an empty array (`maxItems: 0`).
pub fn build_rule_proposal_schema(input: &RuleProposalSchemaInput) -> J {
    // Normalize and deduplicate all inputs into deterministic sorted order.
    let tables: BTreeMap<String, Vec<String>> = input
        .tables
        .iter()
        .filter(|(t, _)| !t.is_empty())
        .map(|(t, cols)| {
            let dedup: BTreeSet<&String> = cols.iter().filter(|c| !c.is_empty()).collect();
            (t.clone(), dedup.into_iter().cloned().collect())
        })
        .filter(|(_, cols): &(String, Vec<String>)| !cols.is_empty())
        .collect();

    let tool_ops: BTreeMap<String, Vec<String>> = input
        .tool_operations
        .iter()
        .filter(|(t, _)| !t.is_empty())
        .map(|(t, ops)| {
            let dedup: BTreeSet<&String> = ops.iter().filter(|o| !o.is_empty()).collect();
            (t.clone(), dedup.into_iter().cloned().collect())
        })
        .filter(|(_, ops): &(String, Vec<String>)| !ops.is_empty())
        .collect();

    let excerpt_paths: Vec<String> = input
        .excerpt_paths
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    // Filter requested families to the expressible set; empty means "all applicable".
    let enabled: BTreeSet<&str> = if input.families.is_empty() {
        EXPRESSIBLE_FAMILIES.iter().copied().collect()
    } else {
        input
            .families
            .iter()
            .filter_map(|f| EXPRESSIBLE_FAMILIES.iter().copied().find(|&ok| ok == f.as_str()))
            .collect()
    };

    let citations = citations_schema(&excerpt_paths);
    let mut branches: Vec<J> = Vec::new();

    if !tables.is_empty() {
        let all_tables: Vec<String> = tables.keys().cloned().collect();
        let all_columns: Vec<String> =
            tables.values().flatten().cloned().collect::<BTreeSet<_>>().into_iter().collect();
        let pair_per_table = tables.len() <= PER_TABLE_PAIRING_LIMIT;

        let table_col_pairs: Vec<(Vec<String>, Vec<String>)> = if pair_per_table {
            tables.iter().map(|(t, cols)| (vec![t.clone()], cols.clone())).collect()
        } else {
            vec![(all_tables.clone(), all_columns.clone())]
        };

        if enabled.contains("not_null") {
            for (ts, cols) in &table_col_pairs {
                let mut props = Map::new();
                props.insert("table".into(), string_enum(ts));
                props.insert("column".into(), string_enum(cols));
                branches.push(proposal_branch("not_null", &["table", "column"], props, &citations));
            }
        }

        if enabled.contains("value_domain") {
            let scalar = json!({"type": ["string", "number", "boolean", "null"]});
            for (ts, cols) in &table_col_pairs {
                let mut props = Map::new();
                props.insert("table".into(), string_enum(ts));
                props.insert("column".into(), string_enum(cols));
                props.insert("allowed".into(), json!({"type": "array", "minItems": 1, "items": scalar}));
                branches.push(proposal_branch("value_domain", &["table", "column", "allowed"], props, &citations));
            }
        }

        if enabled.contains("unique_key") {
            for (ts, cols) in &table_col_pairs {
                let mut props = Map::new();
                props.insert("table".into(), string_enum(ts));
                props.insert("columns".into(), json!({"type": "array", "minItems": 1, "items": string_enum(cols)}));
                branches.push(proposal_branch("unique_key", &["table", "columns"], props, &citations));
            }
        }

        if enabled.contains("numeric_bound") {
            let bound = json!({"type": ["number", "null"]});
            for (ts, cols) in &table_col_pairs {
                let mut props = Map::new();
                props.insert("table".into(), string_enum(ts));
                props.insert("column".into(), string_enum(cols));
                props.insert("min".into(), bound.clone());
                props.insert("max".into(), bound.clone());
                branches.push(proposal_branch("numeric_bound", &["table", "column", "min", "max"], props, &citations));
            }
        }

        if enabled.contains("reference") {
            let mut props = Map::new();
            props.insert("table".into(), string_enum(&all_tables));
            props.insert("columns".into(), json!({"type": "array", "minItems": 1, "items": string_enum(&all_columns)}));
            props.insert("target_table".into(), string_enum(&all_tables));
            props.insert(
                "target_columns".into(),
                json!({"type": "array", "minItems": 1, "items": string_enum(&all_columns)}),
            );
            branches.push(proposal_branch(
                "reference",
                &["table", "columns", "target_table", "target_columns"],
                props,
                &citations,
            ));
        }
    }

    if !tool_ops.is_empty() && enabled.contains("at_most_once_effect") {
        // Pair each discovered tool with its exact discovered operations so the model
        // cannot propose a non-existent `(tool, operation)` route.
        for (tool, ops) in &tool_ops {
            let mut props = Map::new();
            props.insert("tool".into(), string_enum(std::slice::from_ref(tool)));
            props.insert("operation".into(), string_enum(ops));
            branches.push(proposal_branch("at_most_once_effect", &["tool", "operation"], props, &citations));
        }
    }

    let proposals_schema = if branches.is_empty() {
        json!({
            "type": "array",
            "maxItems": 0
        })
    } else if branches.len() == 1 {
        json!({
            "type": "array",
            "maxItems": input.max_proposals,
            "items": branches.into_iter().next().unwrap()
        })
    } else {
        json!({
            "type": "array",
            "maxItems": input.max_proposals,
            "items": {
                "anyOf": branches
            }
        })
    };

    let mut root_props = Map::new();
    root_props.insert("proposals".into(), proposals_schema);
    strict_object(&["proposals"], root_props)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_closed_enum_schema_for_tables_tools_and_excerpts() {
        let input = RuleProposalSchemaInput::from_discovered(
            [
                ("stripe".into(), "create_refund".into()),
                ("stripe".into(), "list_charges".into()),
                ("github".into(), "create_issue".into()),
            ],
            [
                ("db.orders".into(), vec!["id".into(), "total".into(), "status".into()]),
                ("db.coupons".into(), vec!["code".into(), "used".into()]),
            ],
            vec!["test/orders.test.ts".into(), "db/schema.sql".into()],
            vec![],
        );
        let schema = build_rule_proposal_schema(&input);
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["proposals"]));
        let branches = schema["properties"]["proposals"]["items"]["anyOf"].as_array().unwrap();
        // 2 tables * 4 per-table families (not_null, value_domain, unique_key, numeric_bound)
        // + 1 reference + 2 tools for at_most_once_effect = 11 branches.
        assert_eq!(branches.len(), 11);

        // Verify at_most_once_effect pairs each tool strictly with its own operations.
        let stripe_branch = branches
            .iter()
            .find(|b| {
                b["properties"]["family"]["enum"] == json!(["at_most_once_effect"])
                    && b["properties"]["tool"]["enum"] == json!(["stripe"])
            })
            .expect("stripe branch");
        assert_eq!(stripe_branch["properties"]["operation"]["enum"], json!(["create_refund", "list_charges"]));
        assert_eq!(
            stripe_branch["properties"]["citations"]["items"]["properties"]["path"]["enum"],
            json!(["db/schema.sql", "test/orders.test.ts"])
        );

        // Verify per-table column pairing: db.coupons only allows code/used, never total.
        let coupon_not_null = branches
            .iter()
            .find(|b| {
                b["properties"]["family"]["enum"] == json!(["not_null"])
                    && b["properties"]["table"]["enum"] == json!(["db.coupons"])
            })
            .expect("coupon not_null branch");
        assert_eq!(coupon_not_null["properties"]["column"]["enum"], json!(["code", "used"]));
    }

    #[test]
    fn filters_out_unexpressible_rule_families() {
        let input = RuleProposalSchemaInput::from_discovered(
            [("stripe".into(), "create_refund".into())],
            [("db.orders".into(), vec!["id".into()])],
            vec![],
            vec!["not_null".into(), "invented_family".into(), "sql_trigger".into()],
        );
        let schema = build_rule_proposal_schema(&input);
        // Only a single valid branch (not_null on db.orders), so items is direct object, not anyOf.
        let item = &schema["properties"]["proposals"]["items"];
        assert_eq!(item["properties"]["family"]["enum"], json!(["not_null"]));
        assert!(!schema.to_string().contains("invented_family"));
        assert!(!schema.to_string().contains("sql_trigger"));
    }

    #[test]
    fn empty_catalog_locks_proposals_to_empty_array() {
        let schema = build_rule_proposal_schema(&RuleProposalSchemaInput::default());
        assert_eq!(schema["properties"]["proposals"]["maxItems"], json!(0));
        assert!(schema["properties"]["proposals"].get("items").is_none());
    }

    #[test]
    fn schema_generation_is_deterministic_across_input_ordering() {
        let a = RuleProposalSchemaInput::from_discovered(
            [("b".into(), "op2".into()), ("a".into(), "op1".into()), ("b".into(), "op1".into())],
            [("db.t2".into(), vec!["z".into(), "a".into()])],
            vec!["b.ts".into(), "a.ts".into()],
            vec![],
        );
        let b = RuleProposalSchemaInput::from_discovered(
            [("b".into(), "op1".into()), ("b".into(), "op2".into()), ("a".into(), "op1".into())],
            [("db.t2".into(), vec!["a".into(), "z".into(), "a".into()])],
            vec!["a.ts".into(), "b.ts".into()],
            vec![],
        );
        assert_eq!(build_rule_proposal_schema(&a), build_rule_proposal_schema(&b));
    }
}
