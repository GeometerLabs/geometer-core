//! `geo effects`: Agent Effects & Authority Matrix + Stage-1 incremental
//! `--affected` preview for `geo check`.
//!
//! Strictly separates three epistemic layers:
//!   1. **Declared**: `geometer.charter/1` rules, bounds, `system_of_record`,
//!      and `.geometer/{tools,rules}.toml`.
//!   2. **Discovered / Observed**: read-only static discovery (`geo-discover`,
//!      `geo-infer`, MCP configs, framework tools) and any local `.geometer`
//!      observations.
//!   3. **Enforced / Simulated**: `geo-guard` enforcement status (`enforcing`
//!      vs `watching`/`shadow` vs `none`), learned twin availability, and
//!      exercised vs unexercised required faults.

use crate::map::{CharterSnapshot, StaticProjectScan, find_charter_file, scan_project_offline};
use anyhow::{Context, Result};
use geo_contracts::{Canon, PolicyBundle};
use geo_host::Home;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub(crate) struct EffectsArgs {
    /// Project directory to inspect read-only (default: current directory).
    #[arg(default_value = ".")]
    pub path: PathBuf,
    /// Optional explicit path to a geometer.charter/1 YAML or JSON file.
    #[arg(long, value_name = "FILE")]
    pub charter: Option<PathBuf>,
    /// Print the Agent Effects & Authority Matrix as JSON.
    #[arg(long)]
    pub json: bool,
    /// Optional output path to write a self-contained zero-JS HTML matrix report.
    #[arg(long, value_name = "OUT")]
    pub html: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize)]
struct DiscoveredActionRow {
    id: String,
    tool: String,
    operation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    route: Option<String>,
    kind: String,
    target: String,
    effect_class: String,
    source: String,
    idempotency_marker: Option<String>,
    reconciliation_marker: bool,
    declared_in_charter: bool,
    location: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct GuardRouteBinding {
    operation: String,
    route: String,
}

#[derive(Clone, Debug, Serialize)]
struct GuardCoverageRow {
    tool: String,
    mode: String,
    configured_mode: String,
    running: bool,
    counts_for_g3: bool,
    source: String,
    operations: Vec<String>,
    routes: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    route_bindings: Vec<GuardRouteBinding>,
}

#[derive(Clone, Debug, Serialize)]
struct EffectsFlags {
    missing_charter: bool,
    undeclared_external_actions: Vec<String>,
    missing_idempotency_or_reconciliation: Vec<String>,
    uncovered_routes: Vec<String>,
    unexercised_required_faults: Vec<String>,
    shadow_only_guards: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
struct EffectsMatrixReport {
    root: String,
    revision: String,
    declared: DeclaredSection,
    discovered_and_observed: DiscoveredSection,
    enforced_and_simulated: EnforcedSection,
    flags: EffectsFlags,
}

#[derive(Clone, Debug, Serialize)]
struct DeclaredSection {
    charter_present: bool,
    charter: Option<CharterSnapshot>,
    declared_tools: Vec<String>,
    declared_rules: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
struct DiscoveredSection {
    actions: Vec<DiscoveredActionRow>,
    framework_agents: Vec<String>,
    candidate_rules: Vec<String>,
    local_observations_count: usize,
}

#[derive(Clone, Debug, Serialize)]
struct EnforcedSection {
    guards: Vec<GuardCoverageRow>,
    enforcing_guard_count: usize,
    shadow_guard_count: usize,
    twins_available: Vec<String>,
    exercised_faults: Vec<String>,
    unexercised_required_faults: Vec<String>,
    note: String,
}

fn charter_mentions(charter: Option<&CharterSnapshot>, needles: &[&str]) -> bool {
    let Some(c) = charter else { return false };
    let mut hay = String::new();
    for s in [
        c.action_name.as_deref().unwrap_or(""),
        c.action_target.as_deref().unwrap_or(""),
        c.system_of_record.as_deref().unwrap_or(""),
    ] {
        hay.push_str(s);
        hay.push(' ');
    }
    for p in &c.covered_paths {
        hay.push_str(p);
        hay.push(' ');
    }
    let hay_lower = hay.to_ascii_lowercase();
    needles
        .iter()
        .filter(|n| n.len() >= 3)
        .any(|n| hay_lower.contains(&n.to_ascii_lowercase()))
}

fn normalize_path_part(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut prev_slash = false;
    for c in path.chars() {
        if c == '/' {
            if !prev_slash {
                out.push('/');
                prev_slash = true;
            }
        } else {
            out.push(c);
            prev_slash = false;
        }
    }
    while out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    if out.is_empty() { "/".to_string() } else { out }
}

fn normalize_route(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed).trim();
    if without_query.is_empty() {
        return None;
    }
    if let Some(rest) = without_query
        .strip_prefix("http://")
        .or_else(|| without_query.strip_prefix("https://"))
    {
        let scheme = if without_query.starts_with("https://") { "https" } else { "http" };
        let (host, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        let norm_path = normalize_path_part(path);
        return Some(format!("{scheme}://{}{norm_path}", host.to_ascii_lowercase()));
    }
    if let Some((first, second)) = without_query.split_once(' ') {
        let m = first.trim();
        let p = second.trim();
        if matches!(
            m.to_ascii_uppercase().as_str(),
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
        ) && p.starts_with('/')
        {
            return Some(normalize_path_part(p));
        }
    }
    if without_query.starts_with('/') {
        return Some(normalize_path_part(without_query));
    }
    Some(without_query.to_string())
}

fn extract_policy_bundle_routes(bundle_path: &Path) -> (Vec<String>, Vec<String>, Vec<GuardRouteBinding>) {
    let Ok(bytes) = fs::read(bundle_path) else {
        return (vec![], vec![], vec![]);
    };
    let Ok(bundle) = PolicyBundle::decode(&bytes) else {
        return (vec![], vec![], vec![]);
    };
    let mut ops = BTreeSet::new();
    let mut routes = BTreeSet::new();
    let mut bindings = BTreeSet::new();
    for r in &bundle.routes {
        if !r.operation.trim().is_empty() {
            ops.insert(r.operation.trim().to_string());
        }
        if let Some(norm) = normalize_route(&r.path) {
            routes.insert(norm.clone());
            if !r.operation.trim().is_empty() {
                bindings.insert(GuardRouteBinding {
                    operation: r.operation.trim().to_string(),
                    route: norm,
                });
            }
        }
    }
    (
        ops.into_iter().collect(),
        routes.into_iter().collect(),
        bindings.into_iter().collect(),
    )
}

fn extract_limits_json_routes(limits_path: &Path) -> (Vec<String>, Vec<String>, Vec<GuardRouteBinding>) {
    let Ok(text) = fs::read_to_string(limits_path) else {
        return (vec![], vec![], vec![]);
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return (vec![], vec![], vec![]);
    };
    let mut ops = BTreeSet::new();
    let mut routes = BTreeSet::new();
    let mut bindings = BTreeSet::new();
    for r in v.get("routes").and_then(|x| x.as_array()).into_iter().flatten() {
        let op = r.get("operation").and_then(|x| x.as_str()).map(str::trim).unwrap_or("");
        let path = r.get("path").and_then(|x| x.as_str()).unwrap_or("");
        if !op.is_empty() {
            ops.insert(op.to_string());
        }
        if let Some(norm) = normalize_route(path) {
            routes.insert(norm.clone());
            if !op.is_empty() {
                bindings.insert(GuardRouteBinding {
                    operation: op.to_string(),
                    route: norm,
                });
            }
        }
    }
    (
        ops.into_iter().collect(),
        routes.into_iter().collect(),
        bindings.into_iter().collect(),
    )
}

fn local_guard_files(root: &Path) -> Vec<GuardCoverageRow> {
    let mut out = Vec::new();
    let mut seen_paths = BTreeSet::new();
    for rel in ["guard.toml", ".geometer/guard.toml", "config/guard/guard.toml"] {
        let p = root.join(rel);
        let Ok(text) = fs::read_to_string(&p) else { continue };
        let canonical = p.canonicalize().unwrap_or_else(|_| p.clone());
        if !seen_paths.insert(canonical) {
            continue;
        }
        let parsed = toml::from_str::<toml::Table>(&text).ok();
        let configured_mode = parsed
            .as_ref()
            .and_then(|t| t.get("mode").and_then(|v| v.as_str()).map(str::to_string))
            .or_else(|| {
                text.lines().find_map(|l| {
                    let (k, v) = l.split_once('=')?;
                    (k.trim() == "mode").then(|| v.trim().trim_matches('"').to_string())
                })
            })
            .unwrap_or_else(|| "shadow".into());
        let tool = parsed
            .as_ref()
            .and_then(|t| t.get("tool").and_then(|v| v.as_str()).map(str::trim))
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| rel.to_string());
        let mode = if configured_mode == "enforce" {
            "configured_enforce_not_verified_live"
        } else {
            "configured_shadow"
        };

        let mut ops = BTreeSet::new();
        let mut routes = BTreeSet::new();
        let mut bindings = BTreeSet::new();
        let guard_dir = p.parent().unwrap_or(root);

        if let Some(bundle_rel) = parsed
            .as_ref()
            .and_then(|t| t.get("bundle").and_then(|v| v.as_str()))
        {
            let bp = Path::new(bundle_rel);
            let full_bp = if bp.is_absolute() { bp.to_path_buf() } else { guard_dir.join(bp) };
            let (b_ops, b_routes, b_bindings) = extract_policy_bundle_routes(&full_bp);
            ops.extend(b_ops);
            routes.extend(b_routes);
            bindings.extend(b_bindings);
        } else {
            let (b_ops, b_routes, b_bindings) = extract_policy_bundle_routes(&guard_dir.join("bundle.json"));
            ops.extend(b_ops);
            routes.extend(b_routes);
            bindings.extend(b_bindings);
        }
        let (l_ops, l_routes, l_bindings) = extract_limits_json_routes(&guard_dir.join("limits.json"));
        ops.extend(l_ops);
        routes.extend(l_routes);
        bindings.extend(l_bindings);

        if let Some(route_arr) = parsed
            .as_ref()
            .and_then(|t| t.get("routes").and_then(|v| v.as_array()))
        {
            for item in route_arr {
                if let Some(s) = item.as_str()
                    && let Some(norm) = normalize_route(s)
                {
                    routes.insert(norm);
                } else if let Some(tbl) = item.as_table() {
                    let op = tbl.get("operation").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
                    let path = tbl.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    if !op.is_empty() {
                        ops.insert(op.to_string());
                    }
                    if let Some(norm) = normalize_route(path) {
                        routes.insert(norm.clone());
                        if !op.is_empty() {
                            bindings.insert(GuardRouteBinding {
                                operation: op.to_string(),
                                route: norm,
                            });
                        }
                    }
                }
            }
        }

        out.push(GuardCoverageRow {
            tool,
            mode: mode.into(),
            configured_mode,
            running: false,
            counts_for_g3: false,
            source: p.display().to_string(),
            operations: ops.into_iter().collect(),
            routes: routes.into_iter().collect(),
            route_bindings: bindings.into_iter().collect(),
        });
    }
    out
}

fn read_local_observations_count(root: &Path) -> usize {
    for rel in [".geometer/observations.json", ".geometer/observations.jsonl"] {
        let p = root.join(rel);
        let Ok(text) = fs::read_to_string(&p) else { continue };
        if rel.ends_with(".json")
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
        {
            if let Some(arr) = v.as_array() {
                return arr.len();
            }
            if let Some(arr) = v.get("observations").and_then(|x| x.as_array()) {
                return arr.len();
            }
        } else {
            return text.lines().filter(|l| !l.trim().is_empty()).count();
        }
    }
    0
}

fn list_twins_offline(home_dir: &Path, root: &Path) -> Vec<String> {
    let mut twins = BTreeSet::new();
    for dir in [home_dir.join("twins"), root.join(".geometer/twins")] {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with('.') {
                twins.insert(format!("twin:{}", name.trim_end_matches(".json")));
            }
        }
    }
    twins.into_iter().collect()
}

fn read_host_guards_if_present(home_dir: &Path, root: &Path) -> Vec<GuardCoverageRow> {
    // Only open Home if it already exists on disk (keep `geo effects` strictly read-only!).
    if !home_dir.join("store").exists() {
        return vec![];
    }
    let Ok(home) = Home::open(home_dir) else { return vec![] };
    let Ok(projects) = geo_host::app::projects(&home) else { return vec![] };
    let root_str = root.to_string_lossy();
    let Some(proj) = projects.into_iter().find(|p| p.root == root_str) else { return vec![] };
    geo_host::guard_state::tool_guards(&home, &proj.id)
        .into_iter()
        .map(|g| {
            let mode = g.mode().to_string();
            let counts_for_g3 = g.running && mode == "enforcing";
            let (bundle_ops, mut routes, route_bindings) =
                extract_policy_bundle_routes(&g.dir.join("bundle.json"));
            let mut ops: BTreeSet<String> = g.operations.into_iter().collect();
            ops.extend(bundle_ops);
            routes.sort();
            routes.dedup();
            GuardCoverageRow {
                tool: g.tool,
                mode,
                configured_mode: g.configured_mode,
                running: g.running,
                counts_for_g3,
                source: g.dir.display().to_string(),
                operations: ops.into_iter().collect(),
                routes,
                route_bindings,
            }
        })
        .collect()
}

fn build_matrix(
    scan: &StaticProjectScan,
    home_dir: &Path,
    root: &Path,
) -> EffectsMatrixReport {
    let charter = scan.charter.as_ref();
    let charter_reconciles = charter
        .and_then(|c| c.on_unknown_outcome.as_deref())
        .is_some_and(|p| p == "reconcile_first");

    let mut actions = Vec::new();
    let has_read_op_for_tool: BTreeSet<String> = scan
        .endpoints
        .iter()
        .filter(|e| e.effect_class == "read")
        .map(|e| e.tool_id.clone())
        .collect();

    for ep in &scan.endpoints {
        let id = format!("{}.{}", ep.tool_id, ep.operation);
        let declared_in_charter = charter_mentions(
            charter,
            &[ep.tool_id.as_str(), ep.operation.as_str(), ep.host.as_str(), id.as_str()],
        );
        let reconciliation_marker = has_read_op_for_tool.contains(&ep.tool_id)
            || (declared_in_charter && charter_reconciles);
        let route = ep
            .path
            .as_deref()
            .and_then(normalize_route)
            .or_else(|| {
                (ep.host.starts_with("http://") || ep.host.starts_with("https://"))
                    .then(|| normalize_route(&ep.host))
                    .flatten()
            });
        actions.push(DiscoveredActionRow {
            id,
            tool: ep.tool_id.clone(),
            operation: ep.operation.clone(),
            route,
            kind: "http_operation".into(),
            target: if ep.host.is_empty() { ep.tool_id.clone() } else { ep.host.clone() },
            effect_class: ep.effect_class.clone(),
            source: ep.source.clone(),
            idempotency_marker: ep.idempotency_header.clone(),
            reconciliation_marker,
            declared_in_charter,
            location: ep.path.clone().unwrap_or_else(|| ep.tool_id.clone()),
        });
    }

    for s in &scan.mcp_servers {
        let id = format!("mcp:{}", s.name);
        let declared_in_charter = charter_mentions(charter, &[s.name.as_str(), s.command_or_url.as_str()]);
        actions.push(DiscoveredActionRow {
            id,
            tool: s.name.clone(),
            operation: "mcp".into(),
            route: normalize_route(&s.command_or_url),
            kind: "mcp_server".into(),
            target: s.command_or_url.clone(),
            effect_class: "unknown".into(),
            source: "mcp_config".into(),
            idempotency_marker: None,
            reconciliation_marker: declared_in_charter && charter_reconciles,
            declared_in_charter,
            location: s.at.clone(),
        });
    }

    for t in &scan.framework_tools {
        let id = format!("tool:{}", t.name);
        let lower_name = t.name.to_ascii_lowercase();
        let effect_class = if lower_name.starts_with("get_")
            || lower_name.starts_with("list_")
            || lower_name.starts_with("read_")
            || lower_name.starts_with("fetch_")
            || lower_name.starts_with("lookup_")
        {
            "read"
        } else if lower_name.contains("refund")
            || lower_name.contains("pay")
            || lower_name.contains("delete")
            || lower_name.contains("send")
            || lower_name.contains("update")
            || lower_name.contains("create")
            || lower_name.contains("order")
            || lower_name.contains("transfer")
            || lower_name.contains("close")
        {
            "effect"
        } else {
            "unknown"
        };
        let declared_in_charter = charter_mentions(charter, &[t.name.as_str()]);
        let (tool, operation) = match t.name.split_once('.') {
            Some((tl, op)) if !tl.is_empty() && !op.is_empty() => (tl.to_string(), op.to_string()),
            _ => (t.framework.clone(), t.name.clone()),
        };
        actions.push(DiscoveredActionRow {
            id,
            tool,
            operation,
            route: None,
            kind: "framework_tool".into(),
            target: t.framework.clone(),
            effect_class: effect_class.into(),
            source: "framework_agent".into(),
            idempotency_marker: None,
            reconciliation_marker: declared_in_charter && charter_reconciles,
            declared_in_charter,
            location: t.at.clone(),
        });
    }

    let mut guards = read_host_guards_if_present(home_dir, root);
    guards.extend(local_guard_files(root));

    let enforcing_guard_count = guards.iter().filter(|g| g.counts_for_g3).count();
    let shadow_guard_count = guards
        .iter()
        .filter(|g| g.configured_mode == "shadow" || g.mode == "watching")
        .count();

    let unexercised_required_faults: Vec<String> = charter
        .map(|c| c.required_faults.clone())
        .unwrap_or_default();

    let mut undeclared_external_actions = Vec::new();
    let mut missing_idempotency_or_reconciliation = Vec::new();

    for a in &actions {
        if a.effect_class != "read" {
            if !a.declared_in_charter {
                undeclared_external_actions.push(a.id.clone());
            }
            if a.idempotency_marker.is_none() && !a.reconciliation_marker {
                missing_idempotency_or_reconciliation.push(a.id.clone());
            }
        }
    }

    let (uncovered_routes, shadow_only_guards) = evaluate_guard_coverage(&actions, &guards);

    let flags = EffectsFlags {
        missing_charter: charter.is_none(),
        undeclared_external_actions,
        missing_idempotency_or_reconciliation,
        uncovered_routes,
        unexercised_required_faults: unexercised_required_faults.clone(),
        shadow_only_guards,
    };

    EffectsMatrixReport {
        root: scan.root.clone(),
        revision: scan.revision.clone(),
        declared: DeclaredSection {
            charter_present: charter.is_some(),
            charter: charter.cloned(),
            declared_tools: scan.declared_tools.clone(),
            declared_rules: scan.declared_rules.clone(),
        },
        discovered_and_observed: DiscoveredSection {
            actions,
            framework_agents: scan.framework_agents.clone(),
            candidate_rules: scan.candidate_rules.clone(),
            local_observations_count: read_local_observations_count(root),
        },
        enforced_and_simulated: EnforcedSection {
            guards,
            enforcing_guard_count,
            shadow_guard_count,
            twins_available: list_twins_offline(home_dir, root),
            exercised_faults: vec![],
            unexercised_required_faults,
            note: "Declared rules, discovered actions, and runtime enforcement are tracked separately. Shadow mode and static discovery do not reach G3 enforcement.".into(),
        },
        flags,
    }
}

fn guard_matches_action_binding(guard: &GuardCoverageRow, action: &DiscoveredActionRow) -> bool {
    let g_tool = guard.tool.trim().to_ascii_lowercase();
    let a_tool = action.tool.trim().to_ascii_lowercase();
    let a_op = action.operation.trim().to_ascii_lowercase();
    if g_tool.is_empty() || g_tool != a_tool || a_op.is_empty() {
        return false;
    }
    let a_route = action.route.as_deref().and_then(normalize_route);

    if !guard.route_bindings.is_empty() {
        return guard.route_bindings.iter().any(|b| {
            let op_ok = b.operation.trim().to_ascii_lowercase() == a_op;
            if !op_ok {
                return false;
            }
            match &a_route {
                Some(want_route) => normalize_route(&b.route).as_deref() == Some(want_route.as_str()),
                None => true,
            }
        });
    }

    let op_ok = guard
        .operations
        .iter()
        .any(|o| o.trim().to_ascii_lowercase() == a_op);
    if !op_ok {
        return false;
    }

    if let Some(want_route) = &a_route {
        // If the action specifies an HTTP/MCP route target, the guard MUST bind that exact normalized route.
        guard
            .routes
            .iter()
            .filter_map(|r| normalize_route(r))
            .any(|r| r == *want_route)
    } else {
        true
    }
}

fn describe_uncovered_reason(action: &DiscoveredActionRow, guards: &[GuardCoverageRow]) -> String {
    let a_tool = action.tool.trim().to_ascii_lowercase();
    let a_op = action.operation.trim().to_ascii_lowercase();
    let a_route = action.route.as_deref().and_then(normalize_route);

    let enforcing: Vec<&GuardCoverageRow> = guards.iter().filter(|g| g.counts_for_g3).collect();
    let same_tool_enforcing: Vec<&GuardCoverageRow> = enforcing
        .iter()
        .copied()
        .filter(|g| g.tool.trim().to_ascii_lowercase() == a_tool)
        .collect();

    if !same_tool_enforcing.is_empty() {
        let has_op = same_tool_enforcing.iter().any(|g| {
            if !g.route_bindings.is_empty() {
                g.route_bindings
                    .iter()
                    .any(|b| b.operation.trim().to_ascii_lowercase() == a_op)
            } else {
                g.operations
                    .iter()
                    .any(|o| o.trim().to_ascii_lowercase() == a_op)
            }
        });
        if !has_op {
            return format!(
                "{} (enforcing guard for tool '{}' does not bind operation '{}')",
                action.id, action.tool, action.operation
            );
        }
        if let Some(want_route) = &a_route {
            return format!(
                "{} (enforcing guard for '{}.{}' does not bind route '{}')",
                action.id, action.tool, action.operation, want_route
            );
        }
    }

    // Check if an enforcing guard bound the operation under a different tool.
    let other_tool_same_op = enforcing.iter().any(|g| {
        g.tool.trim().to_ascii_lowercase() != a_tool
            && (g.operations.iter().any(|o| o.trim().to_ascii_lowercase() == a_op)
                || g.route_bindings
                    .iter()
                    .any(|b| b.operation.trim().to_ascii_lowercase() == a_op))
    });
    if other_tool_same_op {
        return format!(
            "{} (no enforcing guard for tool '{}'; operation '{}' is only bound on a different tool)",
            action.id, action.tool, action.operation
        );
    }

    // Check if a non-enforcing (shadow/stopped) guard matches the exact binding.
    if let Some(shadow) = guards
        .iter()
        .find(|g| !g.counts_for_g3 && guard_matches_action_binding(g, action))
    {
        return format!(
            "{} (matched only by non-enforcing guard '{}' in mode '{}')",
            action.id, shadow.tool, shadow.mode
        );
    }

    if let Some(want_route) = &a_route {
        format!(
            "{} (no enforcing guard binding for tool='{}', operation='{}', route='{}')",
            action.id, action.tool, action.operation, want_route
        )
    } else {
        format!(
            "{} (no enforcing guard binding for tool='{}', operation='{}')",
            action.id, action.tool, action.operation
        )
    }
}

fn evaluate_guard_coverage(
    actions: &[DiscoveredActionRow],
    guards: &[GuardCoverageRow],
) -> (Vec<String>, Vec<String>) {
    let mut uncovered_routes = Vec::new();
    for a in actions {
        if a.effect_class == "read" {
            continue;
        }
        let covered = guards
            .iter()
            .any(|g| g.counts_for_g3 && guard_matches_action_binding(g, a));
        if !covered {
            uncovered_routes.push(describe_uncovered_reason(a, guards));
        }
    }

    let shadow_only_guards: Vec<String> = guards
        .iter()
        .filter(|g| !g.counts_for_g3)
        .map(|g| format!("{} ({})", g.tool, g.mode))
        .collect();

    (uncovered_routes, shadow_only_guards)
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn render_effects_html(rep: &EffectsMatrixReport) -> String {
    let mut html = String::with_capacity(6144);
    html.push_str("<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    html.push_str("<title>Geometer Agent Effects &amp; Authority Matrix</title>\n");
    html.push_str("<style>body{font-family:ui-sans-serif,system-ui,sans-serif;max-width:960px;margin:2rem auto;padding:0 1.25rem;color:#111827;background:#fff;line-height:1.5;}table{width:100%;border-collapse:collapse;margin:0.75rem 0;}th,td{border:1px solid #e5e7eb;padding:0.5rem 0.65rem;text-align:left;}th{background:#f3f4f6;}code{font-family:ui-monospace,monospace;background:#f3f4f6;padding:0.1rem 0.3rem;border-radius:3px;}.note{background:#fffbeb;border:1px solid #d97706;padding:0.75rem 1rem;border-radius:6px;margin:1rem 0;}</style>\n");
    html.push_str("</head>\n<body>\n");
    html.push_str("<h1>Agent Effects &amp; Authority Matrix</h1>\n");
    html.push_str(&format!("<p>Project: <code>{}</code></p>\n", escape_html(&rep.root)));
    html.push_str(&format!("<div class=\"note\">{}</div>\n", escape_html(&rep.enforced_and_simulated.note)));

    html.push_str("<h2>1. Declared (Charter &amp; Rules)</h2>\n");
    if let Some(c) = &rep.declared.charter {
        html.push_str("<table>\n");
        html.push_str(&format!("<tr><th>Charter</th><td><code>{}</code> ({})</td></tr>\n", escape_html(c.id.as_deref().unwrap_or("invalid")), escape_html(c.verified_level.as_deref().unwrap_or("unverified"))));
        html.push_str(&format!("<tr><th>Digest</th><td><code>{}</code></td></tr>\n", escape_html(c.digest.as_deref().unwrap_or("none"))));
        html.push_str(&format!("<tr><th>Action / System of Record</th><td><code>{}</code> &rarr; <code>{}</code></td></tr>\n", escape_html(c.action_name.as_deref().unwrap_or("-")), escape_html(c.system_of_record.as_deref().unwrap_or("-"))));
        html.push_str(&format!("<tr><th>On Unknown Outcome</th><td><code>{}</code></td></tr>\n", escape_html(c.on_unknown_outcome.as_deref().unwrap_or("-"))));
        html.push_str(&format!("<tr><th>Exclusions</th><td>{}</td></tr>\n", escape_html(&c.exclusions.join("; "))));
        html.push_str("</table>\n");
    } else {
        html.push_str("<p>No <code>geometer.charter/1</code> file declared.</p>\n");
    }

    html.push_str("<h2>2. Discovered / Observed Actions</h2>\n");
    if rep.discovered_and_observed.actions.is_empty() {
        html.push_str("<p>No external tools or endpoints discovered statically.</p>\n");
    } else {
        html.push_str("<table><tr><th>Action</th><th>Kind</th><th>Effect Class</th><th>Idempotency</th><th>Reconcile</th><th>In Charter</th><th>Source</th></tr>\n");
        for a in &rep.discovered_and_observed.actions {
            html.push_str(&format!(
                "<tr><td><code>{}</code></td><td>{}</td><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
                escape_html(&a.id),
                escape_html(&a.kind),
                escape_html(&a.effect_class),
                escape_html(a.idempotency_marker.as_deref().unwrap_or("none")),
                a.reconciliation_marker,
                a.declared_in_charter,
                escape_html(&a.source),
            ));
        }
        html.push_str("</table>\n");
    }

    html.push_str("<h2>3. Enforced / Simulated Coverage</h2>\n");
    html.push_str("<table>\n");
    html.push_str(&format!("<tr><th>Enforcing Guards (G3)</th><td>{}</td></tr>\n", rep.enforced_and_simulated.enforcing_guard_count));
    html.push_str(&format!("<tr><th>Shadow / Stopped Guards</th><td>{}</td></tr>\n", rep.enforced_and_simulated.shadow_guard_count));
    html.push_str(&format!("<tr><th>Twins Available</th><td>{}</td></tr>\n", escape_html(&if rep.enforced_and_simulated.twins_available.is_empty() { "none".into() } else { rep.enforced_and_simulated.twins_available.join(", ") })));
    html.push_str(&format!("<tr><th>Unexercised Required Faults</th><td>{}</td></tr>\n", escape_html(&if rep.enforced_and_simulated.unexercised_required_faults.is_empty() { "none".into() } else { rep.enforced_and_simulated.unexercised_required_faults.join(", ") })));
    html.push_str("</table>\n");

    html.push_str("<h2>4. Explicit Flags &amp; Gaps</h2>\n<ul>\n");
    html.push_str(&format!("<li>Missing Charter: <strong>{}</strong></li>\n", rep.flags.missing_charter));
    html.push_str(&format!("<li>Undeclared external actions ({}): <code>{}</code></li>\n", rep.flags.undeclared_external_actions.len(), escape_html(&rep.flags.undeclared_external_actions.join(", "))));
    html.push_str(&format!("<li>Missing idempotency/reconciliation ({}): <code>{}</code></li>\n", rep.flags.missing_idempotency_or_reconciliation.len(), escape_html(&rep.flags.missing_idempotency_or_reconciliation.join(", "))));
    html.push_str(&format!("<li>Uncovered routes ({}): <code>{}</code></li>\n", rep.flags.uncovered_routes.len(), escape_html(&rep.flags.uncovered_routes.join(", "))));
    html.push_str(&format!("<li>Unexercised required faults ({}): <code>{}</code></li>\n", rep.flags.unexercised_required_faults.len(), escape_html(&rep.flags.unexercised_required_faults.join(", "))));
    html.push_str("</ul>\n</body>\n</html>\n");
    html
}

pub(crate) fn run_effects(args: EffectsArgs, home_dir: &Path) -> Result<i32> {
    let (_, scan) = scan_project_offline(&args.path, args.charter.as_deref())?;
    let root = PathBuf::from(&scan.root);
    let report = build_matrix(&scan, home_dir, &root);

    if let Some(out_html) = &args.html {
        if let Some(parent) = out_html.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(out_html, render_effects_html(&report))?;
    }

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(0);
    }

    println!("Agent Effects & Authority Matrix: {}", report.root);
    println!("\n1. DECLARED (Charter & Rules)");
    if let Some(c) = &report.declared.charter {
        println!(
            "  Charter: {} [{}] (target: {}, on_unknown: {})",
            c.id.as_deref().unwrap_or("invalid"),
            c.verified_level.as_deref().unwrap_or("unverified"),
            c.target_level.as_deref().unwrap_or("-"),
            c.on_unknown_outcome.as_deref().unwrap_or("-")
        );
        println!(
            "  Action:  {} -> {} (system_of_record: {})",
            c.action_name.as_deref().unwrap_or("-"),
            c.action_target.as_deref().unwrap_or("-"),
            c.system_of_record.as_deref().unwrap_or("-")
        );
        println!("  Bounds:  allow={} require_human={} forbid={} exclusions={}", c.allow.len(), c.require_human.len(), c.forbid.len(), c.exclusions.len());
    } else {
        println!("  No geometer.charter/1 file declared.");
    }

    println!("\n2. DISCOVERED / OBSERVED ({} action(s), {} local observation(s))", report.discovered_and_observed.actions.len(), report.discovered_and_observed.local_observations_count);
    for a in &report.discovered_and_observed.actions {
        println!(
            "  - {:<28} [{}] kind={} idempotency={} reconcile={} declared={}",
            a.id,
            a.effect_class,
            a.kind,
            a.idempotency_marker.as_deref().unwrap_or("none"),
            a.reconciliation_marker,
            a.declared_in_charter
        );
    }

    println!("\n3. ENFORCED / SIMULATED");
    println!(
        "  Guards:  {} enforcing (G3), {} shadow/stopped",
        report.enforced_and_simulated.enforcing_guard_count,
        report.enforced_and_simulated.shadow_guard_count
    );
    println!(
        "  Twins:   {}",
        if report.enforced_and_simulated.twins_available.is_empty() {
            "none".into()
        } else {
            report.enforced_and_simulated.twins_available.join(", ")
        }
    );
    println!(
        "  Faults:  {} exercised, {} unexercised",
        report.enforced_and_simulated.exercised_faults.len(),
        report.enforced_and_simulated.unexercised_required_faults.len()
    );

    println!("\n4. FLAGS");
    println!("  undeclared_external_actions:           {}", report.flags.undeclared_external_actions.len());
    println!("  missing_idempotency_or_reconciliation: {}", report.flags.missing_idempotency_or_reconciliation.len());
    println!("  uncovered_routes:                      {}", report.flags.uncovered_routes.len());
    println!("  unexercised_required_faults:           {}", report.flags.unexercised_required_faults.len());
    if let Some(h) = &args.html {
        println!("\nHTML matrix written: {}", h.display());
    }

    Ok(0)
}

// ---------------------------------------------------------------------------
// Stage-1 Incremental Assurance Preview (`geo check --affected`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AffectedSnapshotCache {
    schema: String,
    root: String,
    charter_digest: Option<String>,
    charter_file_hash: Option<String>,
    required_faults: Vec<String>,
    contracts: BTreeMap<String, String>,
    files: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ImpactedScenario {
    pub scenario: String,
    pub priority: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct AffectedPreviewReport {
    pub stage: String,
    pub root: String,
    pub cache_file: String,
    pub had_previous_snapshot: bool,
    pub charter_changed: bool,
    pub contracts_changed: bool,
    pub changed_files: Vec<String>,
    pub added_files: Vec<String>,
    pub removed_files: Vec<String>,
    pub unknown_dependencies: bool,
    pub full_check_required: bool,
    pub cached_pass_fabricated: bool,
    pub skipped_verification: bool,
    pub prioritized_scenarios: Vec<ImpactedScenario>,
    pub policy_note: String,
}

fn sha256_bytes(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn hash_file_bounded(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    if meta.len() > 2 * 1024 * 1024 {
        return Some(format!("size:{}", meta.len()));
    }
    let bytes = fs::read(path).ok()?;
    Some(sha256_bytes(&bytes))
}

fn build_affected_snapshot(root: &Path) -> Result<AffectedSnapshotCache> {
    let (charter_digest, charter_file_hash, required_faults) = match find_charter_file(root, None) {
        Some(cf) => {
            let (_, snap) = crate::map::load_charter_snapshot(&cf);
            (snap.digest, hash_file_bounded(&cf), snap.required_faults)
        }
        None => (None, None, vec![]),
    };

    let mut contracts = BTreeMap::new();
    for rel in [
        ".geometer/tools.toml",
        ".geometer/tasks.toml",
        ".geometer/rules.toml",
        ".geometer/guard.toml",
        "guard.toml",
        "geometer.toml",
        ".mcp.json",
        "mcp.json",
    ] {
        let p = root.join(rel);
        if let Some(h) = hash_file_bounded(&p) {
            contracts.insert(rel.to_string(), h);
        }
    }

    let mut files = BTreeMap::new();
    if let Ok(snap_files) = geo_discover::snapshot_files(root) {
        for rel in snap_files.into_iter().take(4000) {
            let full = root.join(&rel);
            if let Some(h) = hash_file_bounded(&full) {
                files.insert(rel.to_string_lossy().replace('\\', "/"), h);
            }
        }
    }

    Ok(AffectedSnapshotCache {
        schema: "geometer.affected-cache/1".into(),
        root: root.display().to_string(),
        charter_digest,
        charter_file_hash,
        required_faults,
        contracts,
        files,
    })
}

fn infer_faults_for_path(rel_path: &str) -> Vec<&'static str> {
    let lower = rel_path.to_ascii_lowercase();
    let mut faults = Vec::new();
    if lower.contains("refund")
        || lower.contains("pay")
        || lower.contains("retry")
        || lower.contains("timeout")
        || lower.contains("client")
        || lower.contains("http")
        || lower.contains("agent")
    {
        faults.push("timeout_after_effect");
        faults.push("duplicate_delivery");
    }
    if lower.contains("prompt")
        || lower.contains("tool")
        || lower.contains("guard")
        || lower.contains("policy")
        || lower.contains("auth")
    {
        faults.push("hostile_tool_response");
        faults.push("handoff");
    }
    if lower.contains("state")
        || lower.contains("cache")
        || lower.contains("db")
        || lower.contains("ledger")
        || lower.contains("lock")
    {
        faults.push("stale_state");
        faults.push("concurrent_race");
    }
    if faults.is_empty() {
        faults.push("timeout_after_effect");
    }
    faults
}

/// Computes Stage-1 incremental affected scenarios against `$GEO_HOME/affected-cache/`
/// and persists the latest file/Charter/contract snapshot hashes (never fabricating a pass).
pub(crate) fn compute_affected_preview(
    home_dir: &Path,
    path: &Path,
) -> Result<AffectedPreviewReport> {
    let root = path
        .canonicalize()
        .with_context(|| format!("path '{}' not found", path.display()))?;
    let current = build_affected_snapshot(&root)?;

    let cache_dir = home_dir.join("affected-cache");
    let key = hex::encode(&Sha256::digest(root.to_string_lossy().as_bytes())[..8]);
    let cache_file = cache_dir.join(format!("{key}.json"));

    let previous: Option<AffectedSnapshotCache> = fs::read(&cache_file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());

    let mut changed_files = Vec::new();
    let mut added_files = Vec::new();
    let mut removed_files = Vec::new();
    let (had_previous_snapshot, charter_changed, contracts_changed) = match &previous {
        None => (false, true, true),
        Some(prev) => {
            let c_chg = prev.charter_digest != current.charter_digest
                || prev.charter_file_hash != current.charter_file_hash;
            let k_chg = prev.contracts != current.contracts;
            for (k, v) in &current.files {
                match prev.files.get(k) {
                    None => added_files.push(k.clone()),
                    Some(old) if old != v => changed_files.push(k.clone()),
                    _ => {}
                }
            }
            for k in prev.files.keys() {
                if !current.files.contains_key(k) {
                    removed_files.push(k.clone());
                }
            }
            (true, c_chg, k_chg)
        }
    };

    let mut prioritized = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push_scenario = |scenario: &str, priority: &str, reason: String| {
        if seen.insert(scenario.to_string()) {
            prioritized.push(ImpactedScenario {
                scenario: scenario.to_string(),
                priority: priority.to_string(),
                reason,
            });
        }
    };

    if !had_previous_snapshot {
        for f in &current.required_faults {
            push_scenario(f, "high", "initial local snapshot; all Charter required faults prioritized".into());
        }
        if current.required_faults.is_empty() {
            push_scenario(
                "timeout_after_effect",
                "high",
                "initial local snapshot; default lost-reply fault prioritized".into(),
            );
        }
    } else {
        if charter_changed {
            for f in &current.required_faults {
                push_scenario(f, "high", "Charter rule digest or bounds changed".into());
            }
        }
        if contracts_changed {
            for f in ["timeout_after_effect", "duplicate_delivery", "partial_effect"] {
                push_scenario(f, "high", "tool, MCP, or Guard contract files changed".into());
            }
        }
        for file in changed_files.iter().chain(added_files.iter()).chain(removed_files.iter()) {
            for fault in infer_faults_for_path(file) {
                push_scenario(fault, "high", format!("project file changed: {file}"));
            }
        }
    }

    let any_delta = !had_previous_snapshot
        || charter_changed
        || contracts_changed
        || !changed_files.is_empty()
        || !added_files.is_empty()
        || !removed_files.is_empty();

    // Stage-1 static hashing cannot prove call-graph isolation: unknown dependencies trigger full checks.
    let unknown_dependencies = any_delta;
    let full_check_required = true;

    let policy_note = if !had_previous_snapshot {
        "No prior snapshot in $GEO_HOME; baseline cached now. Unknown dependencies trigger a full check — verification is never skipped and cached passes are never fabricated.".to_string()
    } else if any_delta {
        "Impacted fault scenarios prioritized first. Unknown dependencies in changed code trigger a full check — verification is never silently skipped and cached passes are never fabricated.".to_string()
    } else {
        "No Charter, contract, or file changes detected since the last local snapshot. Cached passes are never fabricated — running `geo check` still executes verification.".to_string()
    };

    fs::create_dir_all(&cache_dir)?;
    fs::write(&cache_file, serde_json::to_vec_pretty(&current)?)?;

    Ok(AffectedPreviewReport {
        stage: "stage-1-preview".into(),
        root: current.root,
        cache_file: cache_file.display().to_string(),
        had_previous_snapshot,
        charter_changed,
        contracts_changed,
        changed_files,
        added_files,
        removed_files,
        unknown_dependencies,
        full_check_required,
        cached_pass_fabricated: false,
        skipped_verification: false,
        prioritized_scenarios: prioritized,
        policy_note,
    })
}

pub(crate) fn format_affected_text(rep: &AffectedPreviewReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("Affected-scenario analysis ({}) for {}\n", rep.stage, rep.root));
    out.push_str(&format!(
        "  previous snapshot: {} | charter changed: {} | contracts changed: {}\n",
        rep.had_previous_snapshot, rep.charter_changed, rep.contracts_changed
    ));
    out.push_str(&format!(
        "  file deltas: {} changed, {} added, {} removed\n",
        rep.changed_files.len(),
        rep.added_files.len(),
        rep.removed_files.len()
    ));
    if rep.prioritized_scenarios.is_empty() {
        out.push_str("  prioritized scenarios: none (no changes detected since snapshot)\n");
    } else {
        out.push_str("  prioritized scenarios:\n");
        for s in &rep.prioritized_scenarios {
            out.push_str(&format!("    - [{}] {}: {}\n", s.priority, s.scenario, s.reason));
        }
    }
    out.push_str(&format!("  policy: {}\n", rep.policy_note));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refund_action(route: Option<&str>) -> DiscoveredActionRow {
        DiscoveredActionRow {
            id: "payments.refund".into(),
            tool: "payments".into(),
            operation: "refund".into(),
            route: route.map(str::to_string),
            kind: "http_operation".into(),
            target: "payments-gateway.internal".into(),
            effect_class: "effect".into(),
            source: "declared_tools_toml".into(),
            idempotency_marker: Some("Idempotency-Key".into()),
            reconciliation_marker: true,
            declared_in_charter: true,
            location: route.unwrap_or("payments").to_string(),
        }
    }

    fn guard_row(
        tool: &str,
        operations: &[&str],
        routes: &[&str],
        mode: &str,
        configured_mode: &str,
        counts_for_g3: bool,
    ) -> GuardCoverageRow {
        GuardCoverageRow {
            tool: tool.into(),
            mode: mode.into(),
            configured_mode: configured_mode.into(),
            running: mode == "enforcing" || mode == "watching",
            counts_for_g3,
            source: "test-guard".into(),
            operations: operations.iter().map(|s| (*s).to_string()).collect(),
            routes: routes.iter().map(|s| (*s).to_string()).collect(),
            route_bindings: vec![],
        }
    }

    #[test]
    fn effects_coverage_same_tool_different_operation_flagged_uncovered() {
        let actions = vec![refund_action(Some("/v1/refunds"))];
        let guards = vec![guard_row(
            "payments",
            &["lookup"],
            &["/v1/refunds"],
            "enforcing",
            "enforce",
            true,
        )];
        let (uncovered, shadow_only) = evaluate_guard_coverage(&actions, &guards);
        assert_eq!(uncovered.len(), 1, "expected uncovered action: {uncovered:?}");
        assert!(uncovered[0].starts_with("payments.refund"), "{uncovered:?}");
        assert!(uncovered[0].contains("operation 'refund'"), "{uncovered:?}");
        assert!(shadow_only.is_empty());
    }

    #[test]
    fn effects_coverage_different_tool_same_operation_flagged_uncovered() {
        let actions = vec![refund_action(Some("/v1/refunds"))];
        let guards = vec![guard_row(
            "billing",
            &["refund"],
            &["/v1/refunds"],
            "enforcing",
            "enforce",
            true,
        )];
        let (uncovered, shadow_only) = evaluate_guard_coverage(&actions, &guards);
        assert_eq!(uncovered.len(), 1, "expected uncovered action: {uncovered:?}");
        assert!(uncovered[0].starts_with("payments.refund"), "{uncovered:?}");
        assert!(uncovered[0].contains("tool 'payments'"), "{uncovered:?}");
        assert!(shadow_only.is_empty());
    }

    #[test]
    fn effects_coverage_same_tool_and_operation_different_or_missing_route_flagged_uncovered() {
        let actions = vec![refund_action(Some("/v1/refunds"))];

        // Different route bound on enforcing guard -> MUST be uncovered.
        let guards_wrong_route = vec![guard_row(
            "payments",
            &["refund"],
            &["/v1/charges"],
            "enforcing",
            "enforce",
            true,
        )];
        let (uncovered, _) = evaluate_guard_coverage(&actions, &guards_wrong_route);
        assert_eq!(uncovered.len(), 1, "expected uncovered action: {uncovered:?}");
        assert!(uncovered[0].contains("route '/v1/refunds'"), "{uncovered:?}");

        // No route bound on enforcing guard -> MUST NOT mark routed action as covered.
        let guards_no_route = vec![guard_row(
            "payments",
            &["refund"],
            &[],
            "enforcing",
            "enforce",
            true,
        )];
        let (uncovered_no_route, _) = evaluate_guard_coverage(&actions, &guards_no_route);
        assert_eq!(uncovered_no_route.len(), 1, "{uncovered_no_route:?}");
        assert!(uncovered_no_route[0].contains("route '/v1/refunds'"), "{uncovered_no_route:?}");
    }

    #[test]
    fn effects_coverage_exact_binding_in_shadow_mode_flagged_uncovered_and_shadow_only() {
        let actions = vec![refund_action(Some("/v1/refunds"))];
        let guards = vec![guard_row(
            "payments",
            &["refund"],
            &["/v1/refunds"],
            "watching",
            "shadow",
            false,
        )];
        let (uncovered, shadow_only) = evaluate_guard_coverage(&actions, &guards);
        assert_eq!(uncovered.len(), 1, "shadow guard must not cover route: {uncovered:?}");
        assert!(uncovered[0].contains("non-enforcing guard 'payments'"), "{uncovered:?}");
        assert_eq!(shadow_only, vec!["payments (watching)".to_string()]);
    }

    #[test]
    fn effects_coverage_exact_tool_operation_route_in_enforce_mode_is_covered() {
        let actions = vec![refund_action(Some("/v1/refunds/"))];
        let guards = vec![guard_row(
            "payments",
            &["refund"],
            &["/v1/refunds"],
            "enforcing",
            "enforce",
            true,
        )];
        let (uncovered, shadow_only) = evaluate_guard_coverage(&actions, &guards);
        assert!(uncovered.is_empty(), "exact enforcing guard must cover action: {uncovered:?}");
        assert!(shadow_only.is_empty(), "{shadow_only:?}");
    }
}
