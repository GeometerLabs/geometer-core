//! `geo map`: compact, offline (<50ms) repository and catalog discovery for
//! coding assistants and developers.
//!
//! - Without `--packs`/`--plugins`: read-only static inspection of `[PATH]`
//!   (manifests, Charter digest & bounds, discovered external actions/MCP
//!   servers/framework tools, and unexercised required faults) rendered in
//!   under ~400 tokens in text mode.
//! - With `--packs [KEYWORD]` or `--plugins [KEYWORD]`: searches the embedded
//!   catalog of Geometer's 6 domain packs, 10 Legible Agency plugins, and
//!   4 `combo.*` modules with zero network or filesystem overhead.

use anyhow::{Context, Result};
use geo_charter::{Charter, evaluate_level, read_charter_file_unchecked, validate_charter};
use geo_infer::{Answers, Declared, Project, Svc};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub(crate) struct MapArgs {
    /// Project directory to inspect read-only (default: current directory).
    #[arg(default_value = ".")]
    pub path: PathBuf,
    /// Search Geometer's 6 domain packs (optional keyword filter).
    #[arg(long, num_args = 0..=1, default_missing_value = "", value_name = "KEYWORD")]
    pub packs: Option<String>,
    /// Search Geometer's 10 Legible Agency plugins and 4 combo.* modules (optional keyword filter).
    #[arg(long, num_args = 0..=1, default_missing_value = "", value_name = "KEYWORD")]
    pub plugins: Option<String>,
    /// Print structured JSON output.
    #[arg(long)]
    pub json: bool,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(crate) struct PackCatalogEntry {
    pub id: &'static str,
    pub charter_id: &'static str,
    pub target_level: &'static str,
    pub summary: &'static str,
    pub components: &'static [&'static str],
    pub test_command: &'static str,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(crate) struct PluginCatalogEntry {
    pub id: &'static str,
    pub title: &'static str,
    pub summary: &'static str,
    pub keywords: &'static [&'static str],
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(crate) struct ComboCatalogEntry {
    pub id: &'static str,
    pub title: &'static str,
    pub plugins: &'static [&'static str],
    pub summary: &'static str,
}

pub(crate) const DOMAIN_PACKS: &[PackCatalogEntry] = &[
    PackCatalogEntry {
        id: "commerce",
        charter_id: "commerce.bounded-money-ops",
        target_level: "G4",
        summary: "Bounded checkout, pricing, discounts, promotions, mandates, and ACP/UCP linting.",
        components: &["decimal", "money", "catalog", "cart", "promo", "guard", "mandate", "claim", "attest", "lint", "explore"],
        test_command: "(cd packs/commerce/core && GOWORK=off go test -count=1 ./...)",
    },
    PackCatalogEntry {
        id: "markets",
        charter_id: "markets.order-guard",
        target_level: "G4",
        summary: "Bounded trading orders, risk limits, options/cost kernels, 13 crash scenarios, and drop-copy reconciliation.",
        components: &["decimal", "money", "risk", "optrisk", "optionchain", "costs/india", "order", "ledger", "sim", "backtest", "gauntlet", "attest", "explore"],
        test_command: "(cd packs/markets/core && GOWORK=off go test -count=1 ./...)",
    },
    PackCatalogEntry {
        id: "payments",
        charter_id: "payments.at-most-once-payout",
        target_level: "G4",
        summary: "At-most-once refunds, bookings, and payout/job DPOR worlds under lost replies and timer races.",
        components: &["refunddesk", "bookings", "orders-jobs", "geo/2-dpor-worlds"],
        test_command: "(cd packs/payments/explore && GOWORK=off go test -count=1 ./...)",
    },
    PackCatalogEntry {
        id: "secops",
        charter_id: "secops.alert-triage",
        target_level: "G3",
        summary: "Alert triage, read-only enrichment, High/Critical analyst handoff, and disruptive containment gating.",
        components: &["severity_guard.go", "geometer.charter.json"],
        test_command: "(cd packs/secops && GOWORK=off go test -count=1 ./...)",
    },
    PackCatalogEntry {
        id: "devfactory",
        charter_id: "devfactory.release-guard",
        target_level: "G3",
        summary: "Bounded PR/test/staging work, protected-path & blast-radius escalation, and call-bound release approvals.",
        components: &["release_guard.go", "geometer.charter.json"],
        test_command: "(cd packs/devfactory && GOWORK=off go test -count=1 ./...)",
    },
    PackCatalogEntry {
        id: "plugins",
        charter_id: "plugins.legible-agency",
        target_level: "G3",
        summary: "10 composable Legible Agency plugins, monotone 3-place lattice composition, and 4 combo.* modules.",
        components: &["plugins.go", "ComposeModules", "AllPlugins", "PrebuiltCombos"],
        test_command: "(cd packs/plugins && GOWORK=off go test -count=1 ./...)",
    },
];

pub(crate) const LEGIBLE_PLUGINS: &[PluginCatalogEntry] = &[
    PluginCatalogEntry {
        id: "pr-assumption-lens",
        title: "Assumption & Blast-Radius PR Lens",
        summary: "Surfaces hidden assumptions and blast radius on pull requests before merge.",
        keywords: &["pr", "code", "review", "diff", "blast-radius", "devfactory"],
    },
    PluginCatalogEntry {
        id: "legible-handoff",
        title: "Legible Handoff MCP Relay",
        summary: "Action-bound human handoff with anti-rubber-stamp ConsequenceConfirmed gating.",
        keywords: &["handoff", "approval", "mcp", "human", "oversight"],
    },
    PluginCatalogEntry {
        id: "calm-oncall",
        title: "Calm On-Call Supervisor",
        summary: "Hourly interrupt-budget throttling so escalation queues remain reviewable.",
        keywords: &["oncall", "alerts", "secops", "throttle", "interrupt", "oversight"],
    },
    PluginCatalogEntry {
        id: "operator-flight-check",
        title: "Operator Flight-Check",
        summary: "Tracks unaided fault-drill readiness counts for human operators.",
        keywords: &["operator", "drill", "readiness", "oversight", "human"],
    },
    PluginCatalogEntry {
        id: "bracket-research",
        title: "Bracket (Lived-Friction Extractor)",
        summary: "Preserves outliers and checks provenance in qualitative/product research.",
        keywords: &["research", "outlier", "provenance", "truth", "clinical"],
    },
    PluginCatalogEntry {
        id: "reality-anchor",
        title: "Reality Anchor",
        summary: "Epistemic provenance verification and prompt-echo challenge.",
        keywords: &["provenance", "epistemic", "prompt", "grounding", "truth"],
    },
    PluginCatalogEntry {
        id: "intent-collision-radar",
        title: "Intent Drift & Collision Radar",
        summary: "Detects overlapping invariants and conflicting intents across multiple agents.",
        keywords: &["multi-agent", "collision", "drift", "conflict", "software-factory"],
    },
    PluginCatalogEntry {
        id: "voice-tempo-guard",
        title: "Tempo & Relational Voice Guard",
        summary: "Hesitation slowdown and relational boundary rules for voice agents.",
        keywords: &["voice", "audio", "tempo", "relational", "embodied"],
    },
    PluginCatalogEntry {
        id: "proxemic-affordance-sim",
        title: "Proxemic & Affordance Sim",
        summary: "Peripersonal comfort envelope and stale-sensor fail-closed stop.",
        keywords: &["robotics", "sensor", "proxemic", "stale", "embodied"],
    },
    PluginCatalogEntry {
        id: "sovereign-second-brain",
        title: "Sovereign Second-Brain Guard",
        summary: "Vault ciphertext isolation and Masked AI PII egress boundary.",
        keywords: &["privacy", "pii", "vault", "memory", "second-brain", "truth"],
    },
];

pub(crate) const PLUGIN_COMBOS: &[ComboCatalogEntry] = &[
    ComboCatalogEntry {
        id: "combo.active-oversight",
        title: "Active Human Oversight",
        plugins: &["legible-handoff", "calm-oncall", "operator-flight-check"],
        summary: "Combines action-bound handoffs, interrupt throttling, and operator readiness drills.",
    },
    ComboCatalogEntry {
        id: "combo.software-factory",
        title: "Bounded Software Factory",
        plugins: &["pr-assumption-lens", "intent-collision-radar", "legible-handoff"],
        summary: "Combines PR blast-radius inspection, multi-agent collision detection, and handoff gating.",
    },
    ComboCatalogEntry {
        id: "combo.traceable-truth",
        title: "Traceable Product & Clinical Truth",
        plugins: &["bracket-research", "reality-anchor", "sovereign-second-brain"],
        summary: "Combines outlier preservation, provenance anchoring, and PII/Vault boundaries.",
    },
    ComboCatalogEntry {
        id: "combo.embodied-service",
        title: "Embodied & Voice Service Envelope",
        plugins: &["voice-tempo-guard", "proxemic-affordance-sim", "legible-handoff"],
        summary: "Combines voice tempo rules, stale-sensor stops, and human handoff gating.",
    },
];

#[derive(Clone, Debug, Serialize)]
pub(crate) struct CharterSnapshot {
    pub file: String,
    pub valid: bool,
    pub validation_error: Option<String>,
    pub id: Option<String>,
    pub version: Option<String>,
    pub title: Option<String>,
    pub digest: Option<String>,
    pub verified_level: Option<String>,
    pub target_level: Option<String>,
    pub action_name: Option<String>,
    pub action_target: Option<String>,
    pub system_of_record: Option<String>,
    pub on_unknown_outcome: Option<String>,
    pub allow: Vec<String>,
    pub require_human: Vec<String>,
    pub forbid: Vec<String>,
    pub required_faults: Vec<String>,
    pub covered_paths: Vec<String>,
    pub exclusions: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct DiscoveredEndpoint {
    pub tool_id: String,
    pub host: String,
    pub operation: String,
    pub method: Option<String>,
    pub path: Option<String>,
    pub effect_class: String,
    pub idempotency_header: Option<String>,
    pub source: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct DiscoveredMcpServer {
    pub name: String,
    pub transport: String,
    pub command_or_url: String,
    pub at: String,
    pub verdict: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct DiscoveredFrameworkTool {
    pub framework: String,
    pub name: String,
    pub description: String,
    pub at: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct StaticProjectScan {
    pub root: String,
    pub revision: String,
    pub modules: Vec<String>,
    pub charter: Option<CharterSnapshot>,
    pub declared_tools: Vec<String>,
    pub declared_rules: Vec<String>,
    pub endpoints: Vec<DiscoveredEndpoint>,
    pub mcp_servers: Vec<DiscoveredMcpServer>,
    pub framework_agents: Vec<String>,
    pub framework_tools: Vec<DiscoveredFrameworkTool>,
    pub candidate_rules: Vec<String>,
}

pub(crate) fn find_charter_file(root: &Path, explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    const CANDIDATES: &[&str] = &[
        "geometer.charter.yaml",
        "geometer.charter.yml",
        "geometer.charter.json",
        "geometer.yaml",
        "geometer.yml",
        "geometer.json",
        ".geometer/charter.yaml",
        ".geometer/charter.json",
    ];
    for rel in CANDIDATES {
        let p = root.join(rel);
        if p.is_file() {
            // Avoid mistaking an unrelated JSON/YAML file when falling back to generic names.
            if let Ok(text) = fs::read_to_string(&p)
                && (rel.contains("charter") || text.contains("geometer.charter/1"))
            {
                return Some(p);
            }
        }
    }
    None
}

pub(crate) fn load_charter_snapshot(path: &Path) -> (Option<Charter>, CharterSnapshot) {
    let display = path.display().to_string();
    match read_charter_file_unchecked(path) {
        Ok(c) => {
            let valid_res = validate_charter(&c);
            let digest = c.digest();
            let verified_level = evaluate_level(&c, None)
                .ok()
                .map(|r| r.achieved.label().to_string());
            let snap = CharterSnapshot {
                file: display,
                valid: valid_res.is_ok(),
                validation_error: valid_res.err().map(|e| e.to_string()),
                id: Some(c.id.clone()),
                version: Some(c.version.clone()),
                title: Some(c.title.clone()),
                digest: Some(digest),
                verified_level,
                target_level: Some(c.target_level.code().to_string()),
                action_name: Some(c.action.name.clone()),
                action_target: Some(c.action.target.clone()),
                system_of_record: Some(c.action.system_of_record.clone()),
                on_unknown_outcome: Some(c.autonomy.on_unknown_outcome.to_string()),
                allow: c.autonomy.allow.clone(),
                require_human: c.autonomy.require_human.clone(),
                forbid: c.autonomy.forbid.clone(),
                required_faults: c.tests.required_faults.clone(),
                covered_paths: c.coverage.covered_paths.clone(),
                exclusions: c.coverage.exclusions.clone(),
            };
            (Some(c), snap)
        }
        Err(err) => (
            None,
            CharterSnapshot {
                file: display,
                valid: false,
                validation_error: Some(err.to_string()),
                id: None,
                version: None,
                title: None,
                digest: None,
                verified_level: None,
                target_level: None,
                action_name: None,
                action_target: None,
                system_of_record: None,
                on_unknown_outcome: None,
                allow: vec![],
                require_human: vec![],
                forbid: vec![],
                required_faults: vec![],
                covered_paths: vec![],
                exclusions: vec![],
            },
        ),
    }
}

fn read_env_map(root: &Path) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for name in [".env.example", ".env.sample", ".env.template"] {
        let p = root.join(name);
        let Ok(text) = fs::read_to_string(&p) else { continue };
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let k = k.trim();
                let v = v.trim().trim_matches('"').trim_matches('\'');
                if !k.is_empty() && !v.is_empty() && (v.starts_with("http://") || v.starts_with("https://")) {
                    env.entry(k.to_string()).or_insert_with(|| v.to_string());
                }
            }
        }
    }
    env
}

fn parse_tools_toml_endpoints(toml_text: &str, source: &str) -> Vec<DiscoveredEndpoint> {
    let mut out = Vec::new();
    let Ok(table) = toml::from_str::<toml::Table>(toml_text) else { return out };
    for tool in table.get("tool").and_then(|v| v.as_array()).into_iter().flatten() {
        let tool_id = tool.get("id").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
        let host = tool
            .get("hosts")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let ops = tool.get("operation").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        if ops.is_empty() {
            out.push(DiscoveredEndpoint {
                tool_id: tool_id.clone(),
                host: host.clone(),
                operation: "*".into(),
                method: None,
                path: None,
                effect_class: "unknown".into(),
                idempotency_header: None,
                source: source.into(),
            });
        } else {
            for op in ops {
                let op_name = op.get("name").and_then(|v| v.as_str()).unwrap_or("op").to_string();
                let method = op.get("method").and_then(|v| v.as_str()).map(String::from);
                let path = op.get("path").and_then(|v| v.as_str()).map(String::from);
                let effect_class = op
                    .get("effect_class")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let idempotency_header = op
                    .get("idempotency_header")
                    .and_then(|v| v.as_str())
                    .or_else(|| op.get("intent_key").and_then(|v| v.as_str()))
                    .map(String::from);
                out.push(DiscoveredEndpoint {
                    tool_id: tool_id.clone(),
                    host: host.clone(),
                    operation: op_name,
                    method,
                    path,
                    effect_class,
                    idempotency_header,
                    source: source.into(),
                });
            }
        }
    }
    out
}

pub(crate) fn scan_project_offline(
    path: &Path,
    explicit_charter: Option<&Path>,
) -> Result<(Option<Charter>, StaticProjectScan)> {
    let root = path
        .canonicalize()
        .with_context(|| format!("path '{}' not found", path.display()))?;
    let graph = geo_discover::discover(&root, &geo_discover::Decisions::default())?;
    let modules: Vec<String> = graph.modules.iter().map(|m| m.id.to_string()).collect();

    let (charter_obj, charter_snap) = match find_charter_file(&root, explicit_charter) {
        Some(cf) => {
            let (c, snap) = load_charter_snapshot(&cf);
            (c, Some(snap))
        }
        None => (None, None),
    };

    let decl_dir = root.join(".geometer");
    let decl_tools_text = fs::read_to_string(decl_dir.join("tools.toml")).ok();
    let decl_tasks_text = fs::read_to_string(decl_dir.join("tasks.toml")).ok();
    let decl_rules_text = fs::read_to_string(decl_dir.join("rules.toml")).ok();
    let declared = Declared::from_texts(
        decl_tools_text.as_deref(),
        decl_tasks_text.as_deref(),
        decl_rules_text.as_deref(),
    );

    let env_map = read_env_map(&root);
    let mut services = Vec::new();
    if !env_map.is_empty() {
        services.push(Svc {
            id: "agent".into(),
            application: true,
            env: env_map,
            ..Default::default()
        });
    }
    let project = Project {
        root: root.clone(),
        services,
        has_compose: root.join("compose.yaml").is_file() || root.join("docker-compose.yml").is_file(),
        dockerfile_failed: None,
        web_apps: vec![],
    };
    let inferred = geo_infer::infer(&project, &declared, &Answers::default(), &[], false);

    let mut endpoints = Vec::new();
    if let Some(txt) = &decl_tools_text {
        endpoints.extend(parse_tools_toml_endpoints(txt, "declared_tools_toml"));
    }
    let mut seen: BTreeSet<(String, String)> = endpoints
        .iter()
        .map(|e| (e.tool_id.clone(), e.operation.clone()))
        .collect();
    for ep in parse_tools_toml_endpoints(&inferred.tools_toml, "inferred_contract") {
        if seen.insert((ep.tool_id.clone(), ep.operation.clone())) {
            endpoints.push(ep);
        }
    }

    let mcp_servers: Vec<DiscoveredMcpServer> = inferred
        .mcp_servers
        .iter()
        .map(|s| DiscoveredMcpServer {
            name: s.name.clone(),
            transport: s.transport.clone(),
            command_or_url: s.url.clone().unwrap_or_else(|| s.line()),
            at: s.at.clone(),
            verdict: s.verdict.clone(),
        })
        .collect();

    let mut framework_agents = Vec::new();
    let mut framework_tools = Vec::new();
    if let Some(fw) = geo_infer::frameworks::detect(&root) {
        let label = fw.kind.label().to_string();
        for a in &fw.agents {
            framework_agents.push(format!("{}: {} ({})", label, a.name, a.at));
        }
        for t in &fw.tools {
            framework_tools.push(DiscoveredFrameworkTool {
                framework: label.clone(),
                name: t.name.clone(),
                description: t.description.clone(),
                at: t.at.clone(),
            });
        }
    }

    let scan = StaticProjectScan {
        root: root.display().to_string(),
        revision: graph.revision.digest.to_string(),
        modules,
        charter: charter_snap,
        declared_tools: declared.tool_ids.into_iter().collect(),
        declared_rules: declared.rule_ids.into_iter().collect(),
        endpoints,
        mcp_servers,
        framework_agents,
        framework_tools,
        candidate_rules: inferred.candidate_rules,
    };

    Ok((charter_obj, scan))
}

fn matches_kw(kw: &str, haystacks: &[&str]) -> bool {
    if kw.is_empty() {
        return true;
    }
    let needle = kw.to_ascii_lowercase();
    haystacks.iter().any(|h| h.to_ascii_lowercase().contains(&needle))
}

pub(crate) fn run_map(args: MapArgs) -> Result<i32> {
    // Catalog lookup mode (--packs and/or --plugins): <5ms purely in-memory.
    if args.packs.is_some() || args.plugins.is_some() {
        let matched_packs: Vec<PackCatalogEntry> = match &args.packs {
            Some(kw) => DOMAIN_PACKS
                .iter()
                .copied()
                .filter(|p| {
                    let mut fields = vec![p.id, p.charter_id, p.target_level, p.summary];
                    fields.extend(p.components.iter().copied());
                    matches_kw(kw, &fields)
                })
                .collect(),
            None => vec![],
        };

        let (matched_plugins, matched_combos): (Vec<PluginCatalogEntry>, Vec<ComboCatalogEntry>) =
            match &args.plugins {
                Some(kw) => {
                    let ps = LEGIBLE_PLUGINS
                        .iter()
                        .copied()
                        .filter(|p| {
                            let mut fields = vec![p.id, p.title, p.summary];
                            fields.extend(p.keywords.iter().copied());
                            matches_kw(kw, &fields)
                        })
                        .collect();
                    let cs = PLUGIN_COMBOS
                        .iter()
                        .copied()
                        .filter(|c| {
                            let mut fields = vec![c.id, c.title, c.summary];
                            fields.extend(c.plugins.iter().copied());
                            matches_kw(kw, &fields)
                        })
                        .collect();
                    (ps, cs)
                }
                None => (vec![], vec![]),
            };

        if args.json {
            let out = serde_json::json!({
                "mode": "catalog",
                "packs_query": args.packs,
                "plugins_query": args.plugins,
                "packs": matched_packs,
                "plugins": matched_plugins,
                "combos": matched_combos,
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
            return Ok(0);
        }

        if args.packs.is_some() {
            println!("Geometer Domain Packs ({} matched):", matched_packs.len());
            for p in &matched_packs {
                println!("  {:<12} [{}] {} — {}", p.id, p.target_level, p.charter_id, p.summary);
            }
            if matched_packs.is_empty() {
                println!("  (no matching domain packs)");
            }
        }
        if args.plugins.is_some() {
            if args.packs.is_some() {
                println!();
            }
            println!(
                "Legible Agency Plugins ({} plugins, {} combos matched):",
                matched_plugins.len(),
                matched_combos.len()
            );
            for p in &matched_plugins {
                println!("  {:<24} {} — {}", p.id, p.title, p.summary);
            }
            for c in &matched_combos {
                println!("  {:<24} {} [{}]", c.id, c.title, c.plugins.join(" + "));
            }
            if matched_plugins.is_empty() && matched_combos.is_empty() {
                println!("  (no matching plugins or combos)");
            }
        }
        return Ok(0);
    }

    // Compact repository map mode (<400 tokens text, structured JSON).
    let (_, scan) = scan_project_offline(&args.path, None)?;
    let unexercised_required_faults: Vec<String> = scan
        .charter
        .as_ref()
        .map(|c| c.required_faults.clone())
        .unwrap_or_default();

    if args.json {
        let out = serde_json::json!({
            "mode": "project_map",
            "root": scan.root,
            "revision": scan.revision,
            "modules": scan.modules,
            "charter": scan.charter,
            "declared_tools": scan.declared_tools,
            "declared_rules": scan.declared_rules,
            "endpoints": scan.endpoints,
            "mcp_servers": scan.mcp_servers,
            "framework_agents": scan.framework_agents,
            "framework_tools": scan.framework_tools,
            "candidate_rules": scan.candidate_rules,
            "unexercised_required_faults": unexercised_required_faults,
            "catalog_counts": {
                "packs": DOMAIN_PACKS.len(),
                "plugins": LEGIBLE_PLUGINS.len(),
                "combos": PLUGIN_COMBOS.len(),
            },
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(0);
    }

    // Ultra-compact (<400 tokens) text output tailored for coding assistants.
    println!("Geometer Map: {}", scan.root);
    let mods = if scan.modules.is_empty() {
        "none".to_string()
    } else {
        scan.modules.iter().take(6).cloned().collect::<Vec<_>>().join(", ")
    };
    println!("  modules ({}): {}", scan.modules.len(), mods);

    if let Some(c) = &scan.charter {
        let short_digest = c
            .digest
            .as_deref()
            .map(|d| d.chars().take(23).collect::<String>())
            .unwrap_or_else(|| "invalid".into());
        println!(
            "  charter: {} [{}] ({}, digest {})",
            c.id.as_deref().unwrap_or("invalid"),
            c.verified_level.as_deref().unwrap_or("unverified"),
            if c.valid { "valid" } else { "invalid" },
            short_digest
        );
        println!(
            "  bounds:  allow={} require_human={} forbid={} on_unknown={}",
            c.allow.len(),
            c.require_human.len(),
            c.forbid.len(),
            c.on_unknown_outcome.as_deref().unwrap_or("unset")
        );
        println!(
            "  unexercised_faults ({}): {}",
            unexercised_required_faults.len(),
            if unexercised_required_faults.is_empty() {
                "none".into()
            } else {
                unexercised_required_faults.join(", ")
            }
        );
    } else {
        println!("  charter: none found (author geometer.charter.yaml or run `geo init`)");
    }

    if !scan.endpoints.is_empty() {
        println!("  endpoints ({}):", scan.endpoints.len());
        for ep in scan.endpoints.iter().take(6) {
            println!(
                "    - {}.{} [{}] ({})",
                ep.tool_id, ep.operation, ep.effect_class, ep.host
            );
        }
        if scan.endpoints.len() > 6 {
            println!("    ... +{} more (use --json)", scan.endpoints.len() - 6);
        }
    }
    if !scan.mcp_servers.is_empty() {
        let names: Vec<String> = scan
            .mcp_servers
            .iter()
            .take(6)
            .map(|s| format!("{}({})", s.name, s.transport))
            .collect();
        println!("  mcp_servers ({}): {}", scan.mcp_servers.len(), names.join(", "));
    }
    if !scan.framework_tools.is_empty() {
        let names: Vec<String> = scan.framework_tools.iter().take(6).map(|t| t.name.clone()).collect();
        println!("  framework_tools ({}): {}", scan.framework_tools.len(), names.join(", "));
    }
    println!(
        "  catalog: {} packs (`geo map --packs`), {} plugins + {} combos (`geo map --plugins`)",
        DOMAIN_PACKS.len(),
        LEGIBLE_PLUGINS.len(),
        PLUGIN_COMBOS.len()
    );
    println!("  next:    geo effects {} | geo check {}", args.path.display(), args.path.display());

    Ok(0)
}
