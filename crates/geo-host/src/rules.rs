//! Rule proposals and intent review (plan R8a): what `geo rules propose`
//! lists, what `geo rules review` records, and the rule set `geo explore`
//! runs.
//!
//! Sources are read statically (nothing starts): SQL files the environment
//! plan copies into each SQL service (and other `.sql` files when exactly
//! one SQL store exists), OpenAPI documents, tool contracts and test files.
//! The pure pipeline in `geo_rules::propose` validates, deduplicates and
//! binds them. Reviews are `Activation` records in the host store, keyed by
//! the rule's semantics digest, with the reviewed `RuleVersion` beside them;
//! a changed meaning has a new digest and starts again as a candidate.
//!
//! Model proposals (plan R8b and R18, optional): `geo rules propose --model` shows a
//! model (local, the customer's own API with consent, or Geometer's gateway) a bounded prompt (catalog, known candidates, numbered excerpts
//! of tests, docs, code and schema) through the `geo-models` boundary under an
//! explicit budget, persists the call (backend, model, request and response
//! digests, tokens, time, cost, outcome) keyed by the request digest, and
//! adds what it proposed as ordinary candidates (basis `model_proposal`).
//! Review and Explore never call a model: they replay the persisted answer
//! for the current request digest, and when the sources changed since, they
//! say the model proposals are stale and use none. When the model is not
//! running, refused or over budget, only deterministic candidates remain.

use crate::home::Home;
use anyhow::{Context, Result, bail};
use geo_contracts::json::Json;
use geo_contracts::*;
use geo_rules::activation;
use geo_rules::propose::{self, Catalog, Found, Proposals, Store, assertions, model, openapi, sql, templates};
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const NS_ACTIVATIONS: &str = "rule-activations";
pub const NS_VERSIONS: &str = "rule-versions";
/// Persisted model calls, by request digest (and `latest:<root>` index).
pub const NS_MODEL: &str = "model-proposals";

/// What the pipeline proposed for a project, with the declared rules.
pub struct Proposed {
    pub catalog: Catalog,
    pub proposals: Proposals,
    pub declared: Vec<RuleVersion>,
    /// Declared rules whose bindings do not validate: rule id -> (class, detail).
    pub declared_problems: BTreeMap<String, (RejectionClass, String)>,
    /// Files read, by kind (`sql:<service>`, `openapi`, `tests`, `tools`).
    pub sources: BTreeMap<String, Vec<String>>,
    /// The model call whose proposals are included (made now or replayed),
    /// when any: provenance, digests, usage, outcome.
    pub model: Option<J>,
}

fn rel(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn is_test_file(p: &str) -> bool {
    let name = p.rsplit('/').next().unwrap_or(p);
    let js = ["js", "ts", "mjs", "cjs", "jsx", "tsx"];
    (name.ends_with(".py") && (name.starts_with("test_") || name.ends_with("_test.py")))
        || js.iter().any(|e| name.ends_with(&format!(".test.{e}")) || name.ends_with(&format!(".spec.{e}")))
}

/// SQL files a service runs at start: copies of `.sql` files or of
/// directories holding them (in name order, as init scripts run).
fn copied_sql(root: &Path, s: &ServiceSpec) -> Vec<String> {
    let mut out = vec![];
    for c in &s.copies {
        let p = root.join(&c.source);
        if p.is_file() && c.source.ends_with(".sql") {
            out.push(c.source.clone());
        } else if p.is_dir()
            && let Ok(rd) = std::fs::read_dir(&p)
        {
            let mut names: Vec<String> = rd
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".sql"))
                .collect();
            names.sort();
            out.extend(names.into_iter().map(|n| format!("{}/{n}", c.source.trim_end_matches('/'))));
        }
    }
    out
}

fn read(root: &Path, p: &str) -> Option<String> {
    let path = root.join(p);
    let meta = std::fs::metadata(&path).ok()?;
    if meta.len() > 4 << 20 {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// Read every source and run the pipeline. `spec` is the planned
/// environment (services, their recipes and copied files, tool bindings).
pub fn propose(root: &Path, spec: &EnvironmentSpec) -> Result<Proposed> {
    propose_with(root, spec, &root.join(crate::explore::RULES))
}

/// Everything the sources yield before compilation.
struct Collected {
    catalog: Catalog,
    found: Found,
    declared: Vec<RuleVersion>,
    declared_problems: BTreeMap<String, (RejectionClass, String)>,
    sources: BTreeMap<String, Vec<String>>,
    files: Vec<String>,
}

/// [`propose`] with declared rules read from an explicit file (a declarations
/// directory's `rules.toml`).
pub fn propose_with(root: &Path, spec: &EnvironmentSpec, rules_file: &Path) -> Result<Proposed> {
    let c = collect(root, spec, rules_file)?;
    let proposals = propose::compile(c.found, &c.catalog);
    Ok(Proposed {
        catalog: c.catalog,
        proposals,
        declared: c.declared,
        declared_problems: c.declared_problems,
        sources: c.sources,
        model: None,
    })
}

fn collect(root: &Path, spec: &EnvironmentSpec, rules_file: &Path) -> Result<Collected> {
    let files: Vec<String> = geo_discover::snapshot_files(root)?.iter().map(|f| rel(f)).collect();
    let mut sources: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut found = Found::default();
    let mut catalog =
        Catalog { tools: spec.tools.iter().flat_map(|t| t.contracts.clone()).collect(), ..Default::default() };

    // Tool-contract templates first: Explore has listed them first since R4.
    let tools_text = read(root, geo_env::tools::FILE);
    if tools_text.is_some() {
        sources.entry("tools".into()).or_default().push(geo_env::tools::FILE.into());
    }
    found.extend(templates::analyze(&catalog.tools, geo_env::tools::FILE, tools_text.as_deref()));

    // SQL stores: services with a SQL recipe or SQL files copied in.
    let mut stores: Vec<(String, String, Vec<String>)> = vec![];
    let mut copied: BTreeSet<String> = BTreeSet::new();
    for s in &spec.services {
        let recipe = s.recipe.as_ref().and_then(|r| geo_env::recipes::get(r.as_str()));
        let engine = recipe.as_ref().map(|r| r.id.clone()).unwrap_or_default();
        let sqls = copied_sql(root, s);
        if !matches!(engine.as_str(), "postgres" | "mysql") && sqls.is_empty() {
            continue;
        }
        copied.extend(sqls.iter().cloned());
        stores.push((s.id.to_string(), engine, sqls));
    }
    let loose: Vec<String> = files.iter().filter(|f| f.ends_with(".sql") && !copied.contains(*f)).cloned().collect();
    if !loose.is_empty() {
        let pg: Vec<usize> = (0..stores.len()).filter(|i| stores[*i].1 == "postgres").collect();
        if let [only] = pg.as_slice() {
            found.notes.push(format!(
                "{} SQL file(s) not copied into a service are read as {}'s schema (the only SQL store): {}",
                loose.len(),
                stores[*only].0,
                loose.join(", ")
            ));
            stores[*only].2.extend(loose);
        } else {
            found.notes.push(format!(
                "{} SQL file(s) not attributed to a store ({} SQL stores planned): {}",
                loose.len(),
                pg.len(),
                loose.join(", ")
            ));
        }
    }
    for (svc, engine, paths) in stores {
        let recipe = geo_env::recipes::get(&engine);
        let texts: Vec<(String, String)> = paths.iter().filter_map(|p| read(root, p).map(|t| (p.clone(), t))).collect();
        // Only the engine Geometer knows to enforce declared constraints is marked enforcing.
        let (tables, f) = sql::analyze(&svc, &texts, engine == "postgres");
        found.extend(f);
        sources.insert(format!("sql:{svc}"), paths);
        catalog.stores.insert(
            svc,
            Store {
                engine,
                state: recipe.as_ref().is_some_and(|r| r.rows.is_some()),
                history: recipe.as_ref().is_some_and(|r| r.gateway.is_some()),
                tables,
            },
        );
    }

    // OpenAPI documents: declared in the workloads configuration, or found by name.
    let mut docs: BTreeSet<String> = BTreeSet::new();
    if let Some(t) = read(root, geo_workloads::import::CONFIG)
        && let Ok(cfg) = geo_workloads::import::parse_config(&t)
    {
        docs.extend(cfg.api.iter().filter_map(|a| a.schema.clone()));
    }
    docs.extend(
        files
            .iter()
            .filter(|f| {
                let n = f.rsplit('/').next().unwrap_or(f);
                matches!(n, "openapi.json" | "openapi.yaml" | "openapi.yml" | "swagger.json")
            })
            .cloned(),
    );
    for d in &docs {
        let Some(text) = read(root, d) else {
            found.notes.push(format!("{d}: API description not readable"));
            continue;
        };
        let doc = geo_workloads::import::openapi::parse_doc(&text)
            .ok()
            .and_then(|j| serde_json::to_vec(&j).ok())
            .and_then(|b| geo_contracts::json::parse(&b).ok());
        match doc {
            Some(doc) if matches!(&doc, Json::Obj(m) if matches!(m.get("openapi"), Some(Json::Str(v)) if v.starts_with('3'))) =>
            {
                found.extend(openapi::analyze(&doc, &text, d, &catalog));
                sources.entry("openapi".into()).or_default().push(d.clone());
            }
            _ => found.notes.push(format!("{d}: not an OpenAPI 3 document; not read")),
        }
    }

    // Existing tests.
    for f in files.iter().filter(|f| is_test_file(f)) {
        if let Some(text) = read(root, f) {
            let a = assertions::analyze(f, &text, &catalog);
            if !a.proposals.is_empty() || !a.rejections.is_empty() || !a.notes.is_empty() {
                sources.entry("tests".into()).or_default().push(f.clone());
            }
            found.extend(a);
        }
    }

    let declared = crate::explore::declared_rules_file(rules_file)?;
    let declared_problems = declared
        .iter()
        .filter_map(|r| {
            propose::validate(&r.meaning.body, &r.meaning.unless, &catalog).err().map(|e| (r.id.to_string(), e))
        })
        .collect();
    Ok(Collected { catalog, found, declared, declared_problems, sources, files })
}

pub use geo_models::Budget as ModelBudget;

/// How `geo rules propose --model` calls a model.
#[derive(Clone, Debug)]
pub struct ModelOptions {
    /// `scripted`, `ollama:<model>`, `openai:<model>@<base_url>` or `geometer:<model>`.
    pub backend: String,
    /// The scripted backend's script (JSON text).
    pub script: Option<String>,
    pub endpoint: Option<String>,
    /// A non-loopback endpoint: an explicit user decision, never a default.
    pub allow_remote_endpoint: bool,
    pub budget: geo_models::Budget,
    pub seed: Option<u64>,
    /// Hosted and remote backends (`openai:<model>@<url>`, `geometer:<model>`): the
    /// customer's agreement for this run, key source, CA file, gateway, price. All off by
    /// default; consent stored in the home also applies (scope `proposals`).
    pub hosted: geo_models::Hosted,
}

/// Excerpt bounds for the model's prompt.
const MODEL_MAX_FILES: usize = 12;
const MODEL_MAX_FILE_CHARS: usize = 6000;
const MODEL_MAX_FILE_BYTES: u64 = 64 << 10;

fn skipped_dir(p: &str) -> bool {
    p.split('/').any(|s| {
        matches!(
            s,
            "node_modules" | "dist" | "build" | "vendor" | "target" | ".git" | ".venv" | "__pycache__" | ".geometer"
        )
    })
}

/// Files a model may read, with their kind, most relevant first within a
/// kind (more catalog table names mentioned), then by path.
fn model_files(root: &Path, c: &Collected) -> Vec<(String, String, String)> {
    let mut out = vec![];
    let schema: BTreeSet<&String> =
        c.sources.iter().filter(|(k, _)| k.starts_with("sql:")).flat_map(|(_, v)| v).collect();
    let api: BTreeSet<&String> = c.sources.get("openapi").into_iter().flatten().collect();
    for f in &c.files {
        if skipped_dir(f) || f.ends_with(".min.js") {
            continue;
        }
        let name = f.rsplit('/').next().unwrap_or(f).to_ascii_lowercase();
        let kind = if schema.contains(f) {
            "schema"
        } else if api.contains(f) {
            "api"
        } else if is_test_file(f) {
            "test"
        } else if name.ends_with(".md") && (name.starts_with("readme") || f.starts_with("docs/")) {
            "doc"
        } else if [".ts", ".tsx", ".js", ".mjs", ".cjs", ".py"].iter().any(|e| name.ends_with(e)) {
            "code"
        } else {
            continue;
        };
        if std::fs::metadata(root.join(f)).is_ok_and(|m| m.len() > MODEL_MAX_FILE_BYTES) {
            continue;
        }
        if let Some(text) = read(root, f) {
            out.push((f.clone(), kind.to_string(), text));
        }
    }
    let tables: Vec<String> = c.catalog.stores.values().flat_map(|s| s.tables.keys().cloned()).collect();
    let score = |text: &str| tables.iter().filter(|t| text.contains(t.as_str())).count();
    out.sort_by(|a, b| score(&b.2).cmp(&score(&a.2)).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Build the dynamic closed-enum JSON Schema for a rule-proposal model call from the
/// project's discovered catalog (SQL tables/columns and tool operations) and shown excerpts.
fn rule_proposal_schema(catalog: &Catalog, excerpts: &[model::Excerpt]) -> J {
    let tables = catalog.stores.iter().flat_map(|(svc, s)| {
        s.tables.iter().map(move |(t, tbl)| {
            let cols: Vec<String> = tbl.order.clone();
            (format!("{svc}.{t}"), cols)
        })
    });
    let tool_ops = catalog.tools.iter().map(|c| (c.tool.to_string(), c.operation.clone()));
    let excerpt_paths = excerpts.iter().map(|e| e.path.clone()).collect();
    let input =
        geo_models::schema::RuleProposalSchemaInput::from_discovered(tool_ops, tables, excerpt_paths, Vec::new());
    geo_models::schema::build_rule_proposal_schema(&input)
}

/// The request a model is shown for this project (without the seed), and
/// its excerpts and excerpt notes.
fn model_request(
    root: &Path,
    c: &Collected,
    budget: &geo_models::Budget,
) -> (geo_models::Request, Vec<model::Excerpt>, Vec<String>) {
    let known: Vec<String> = propose::compile(c.found.clone(), &c.catalog)
        .candidates
        .iter()
        .map(|x| propose::describe(&x.rule.meaning.body))
        .collect();
    let (system, base) = model::prompt(&c.catalog, &known, &[]);
    // Excerpts get what the prompt budget leaves (about 4 characters a token).
    let room = (budget.max_prompt_tokens as usize * 4).saturating_sub(system.len() + base.len() + 400);
    let (excerpts, notes) = model::select(model_files(root, c), MODEL_MAX_FILES, MODEL_MAX_FILE_CHARS, room);
    let (system, prompt) = model::prompt(&c.catalog, &known, &excerpts);
    let response_schema = Some(rule_proposal_schema(&c.catalog, &excerpts));
    (
        geo_models::Request { system, prompt, seed: None, response_schema, allow_thinking: Some(false) },
        excerpts,
        notes,
    )
}

fn root_key(root: &Path) -> String {
    format!("latest:{}", Digest::of(root.to_string_lossy().as_bytes()))
}

fn analyzer_of(backend: &str, model_name: &str) -> String {
    format!("model:{backend}/{model_name}")
}

/// Add a model answer's proposals to what the sources found.
fn apply_answer(c: &mut Collected, record: &mut J, text: &str, excerpts: &[model::Excerpt]) {
    let analyzer = analyzer_of(record["backend"].as_str().unwrap_or("?"), record["model"].as_str().unwrap_or("?"));
    let parsed = model::parse(text, excerpts, &analyzer);
    record["proposals_read"] = json!(parsed.read);
    record["invalid_output"] = json!(parsed.invalid_output);
    if let Some(why) = &parsed.invalid_output {
        c.found.notes.push(format!("model answer not used: {why}"));
    }
    c.found.extend(parsed.found);
}

/// Propose with a model call (R8b): deterministic sources, then one bounded
/// call through the provider boundary, persisted by request digest.
pub fn propose_with_model(
    home: &Home,
    root: &Path,
    spec: &EnvironmentSpec,
    rules_file: &Path,
    opts: &ModelOptions,
) -> Result<Proposed> {
    let mut c = collect(root, spec, rules_file)?;
    let (mut req, excerpts, notes) = model_request(root, &c, &opts.budget);
    req.seed = opts.seed;
    let digest = req.digest();
    let cfg = geo_models::ProviderConfig {
        script: opts.script.clone(),
        endpoint: opts.endpoint.clone(),
        allow_remote_endpoint: opts.allow_remote_endpoint,
        home: Some(home.dir.clone()),
        scope: geo_models::Scope::Proposals,
        hosted: opts.hosted.clone(),
    };
    let provider = geo_models::build(&opts.backend, &cfg);
    let (backend, model_name, endpoint, outcome) = match &provider {
        Ok(p) => (
            p.backend().to_string(),
            p.model().to_string(),
            p.endpoint().map(str::to_string),
            p.complete(&req, &opts.budget),
        ),
        Err(e) => (
            opts.backend.split(':').next().unwrap_or("").to_string(),
            opts.backend.split_once(':').map_or("", |x| x.1).split('@').next().unwrap_or("").to_string(),
            opts.endpoint.clone(),
            e.outcome(),
        ),
    };
    if let Some(ep) = &endpoint {
        crate::netledger::record("model_api", ep, "ask a model to suggest rules", "geometer", None);
    }
    let mut record = json!({
        "prompt_version": model::PROMPT_VERSION,
        "request_digest": digest,
        "backend": backend, "model": model_name, "endpoint": endpoint, "seed": opts.seed,
        "identity": provider.as_ref().ok().map(|p| p.identity()),
        "budget": opts.budget,
        "prompt_tokens_estimate": geo_models::estimate_tokens(&req.system) + geo_models::estimate_tokens(&req.prompt),
        "excerpts": excerpts.iter().map(|e| json!({"path": e.path, "kind": e.kind, "lines": e.text.lines().count()})).collect::<Vec<_>>(),
        "excerpt_notes": notes,
        "outcome": outcome.kind(),
        "replayed": false,
    });
    match &outcome {
        geo_models::Outcome::Completed { text, usage } => {
            record["usage"] = json!(usage);
            record["response"] = json!(text);
            record["response_digest"] = json!(Digest::of(text.as_bytes()).to_string());
            apply_answer(&mut c, &mut record, text, &excerpts);
        }
        geo_models::Outcome::OverBudget { reason, usage } => {
            record["reason"] = json!(reason);
            record["usage"] = json!(usage);
        }
        geo_models::Outcome::Unavailable { reason } | geo_models::Outcome::Refused { reason } => {
            record["reason"] = json!(reason);
        }
    }
    if !matches!(outcome, geo_models::Outcome::Completed { .. }) {
        c.found.notes.push(format!(
            "model proposals {} ({}); fallback: deterministic candidates only",
            outcome.kind(),
            record["reason"].as_str().unwrap_or("")
        ));
    }
    let bytes = serde_json::to_vec(&record)?;
    home.store.put_kv(NS_MODEL, &digest, &bytes)?;
    home.store.put_kv(NS_MODEL, &root_key(root), digest.as_bytes())?;
    home.store.event(
        None,
        "model_proposals",
        &format!("{} {} {}/{} {}", root.display(), digest, backend, model_name, outcome.kind()),
    )?;
    let proposals = propose::compile(c.found, &c.catalog);
    Ok(Proposed {
        catalog: c.catalog,
        proposals,
        declared: c.declared,
        declared_problems: c.declared_problems,
        sources: c.sources,
        model: Some(record),
    })
}

/// Propose without calling a model: deterministic sources plus the
/// persisted answer of the last model call for this project, when its
/// request digest still matches the current sources (otherwise a note says
/// the model proposals are stale and none are used).
pub fn propose_persisted(home: &Home, root: &Path, spec: &EnvironmentSpec, rules_file: &Path) -> Result<Proposed> {
    let mut c = collect(root, spec, rules_file)?;
    let mut model_record = None;
    if let Some(d) = home.store.get_kv(NS_MODEL, &root_key(root))?
        && let Some(b) = home.store.get_kv(NS_MODEL, &String::from_utf8_lossy(&d))?
    {
        let mut record: J = serde_json::from_slice(&b)?;
        let budget: geo_models::Budget = serde_json::from_value(record["budget"].clone()).unwrap_or_default();
        let (mut req, excerpts, _) = model_request(root, &c, &budget);
        req.seed = record["seed"].as_u64();
        let current = req.digest();
        // Keep replay compatibility with persisted records created before constrained
        // schema and allow_thinking fields were added to Request.
        let legacy = geo_models::Request {
            system: req.system.clone(),
            prompt: req.prompt.clone(),
            seed: req.seed,
            response_schema: None,
            allow_thinking: None,
        }
        .digest();
        record["replayed"] = json!(true);
        let stored = record["request_digest"].as_str().unwrap_or("");
        if record["prompt_version"] != model::PROMPT_VERSION || (stored != current.as_str() && stored != legacy.as_str())
        {
            c.found.notes.push(format!(
                "model proposals are stale: the prompt changed since the model call {} (now {current}); none used, rerun geo rules propose --model",
                record["request_digest"].as_str().unwrap_or("?")
            ));
            record["stale"] = json!(true);
        } else if let Some(text) = record["response"].as_str().map(str::to_string) {
            apply_answer(&mut c, &mut record, &text, &excerpts);
        }
        model_record = Some(record);
    }
    let proposals = propose::compile(c.found, &c.catalog);
    Ok(Proposed {
        catalog: c.catalog,
        proposals,
        declared: c.declared,
        declared_problems: c.declared_problems,
        sources: c.sources,
        model: model_record,
    })
}

fn planned(root: &Path) -> Result<(PathBuf, EnvironmentSpec)> {
    let root = root.canonicalize().with_context(|| root.display().to_string())?;
    let graph = geo_discover::discover(&root, &Default::default())?;
    let planned = geo_env::plan::plan_with_secrets(&root, &graph)?;
    Ok((root, planned.spec))
}

/// [`propose_project`] with a model call ([`propose_with_model`]).
pub fn propose_project_model(home: &Home, root: &Path, opts: &ModelOptions) -> Result<Proposed> {
    let (root, spec) = planned(root)?;
    propose_with_model(home, &root, &spec, &root.join(crate::explore::RULES), opts)
}

/// [`propose_project`] including persisted model proposals ([`propose_persisted`]).
pub fn propose_project_in(home: &Home, root: &Path) -> Result<Proposed> {
    // Zero-configuration onboarding: candidates from inferred tool contracts are proposed and reviewed like any
    // other, as the workspace does (`app::review_rules`); `geo rules review` once saw only declared ones.
    let root = root.canonicalize().with_context(|| root.display().to_string())?;
    let effective = crate::infer::resolve(home, &root, None, false, &|_| {})?.dir;
    let decl = crate::decl::Declarations::resolve(&root, effective.as_deref())?;
    let graph = geo_discover::discover(&root, &Default::default())?;
    let spec = geo_env::plan::plan_with_declarations(&root, &graph, decl.for_plan())?.spec;
    propose_persisted(home, &root, &spec, &decl.file("rules.toml"))
}

/// Plan the project's environment statically (nothing starts) and propose.
pub fn propose_project(root: &Path) -> Result<Proposed> {
    let root = root.canonicalize().with_context(|| root.display().to_string())?;
    let graph = geo_discover::discover(&root, &Default::default())?;
    let planned = geo_env::plan::plan_with_secrets(&root, &graph)?;
    propose(&root, &planned.spec)
}

fn key(d: &Digest) -> String {
    d.as_str().to_string()
}

/// The stored activation of one exact meaning, if any review was recorded.
pub fn activation_of(home: &Home, digest: &Digest) -> Result<Option<Activation>> {
    match home.store.get_kv(NS_ACTIVATIONS, &key(digest))? {
        Some(b) => Ok(Some(Activation::decode(&b)?)),
        None => Ok(None),
    }
}

fn covered(declared: &[RuleVersion], r: &RuleVersion) -> bool {
    declared.iter().any(|d| {
        d.digest == r.digest
            || matches!((&d.meaning.body, &r.meaning.body),
                (RuleBody::AtMostOnceEffect { tool: a, operation: x }, RuleBody::AtMostOnceEffect { tool: b, operation: y })
                    if a == b && x == y)
    })
}

/// Rules Explore runs: declared rules, then every valid candidate not
/// covered by a declared rule and not rejected in review. A candidate runs
/// as `approved_rule` (its findings gate) only once CI-enabled for its
/// exact digest; otherwise its findings stay candidate findings.
pub fn explore_rules(home: &Home, root: &Path, spec: &EnvironmentSpec) -> Result<Vec<RuleVersion>> {
    explore_rules_with(home, root, spec, &root.join(crate::explore::RULES))
}

/// [`explore_rules`] with declared rules from an explicit rules file.
pub fn explore_rules_with(
    home: &Home,
    root: &Path,
    spec: &EnvironmentSpec,
    rules_file: &Path,
) -> Result<Vec<RuleVersion>> {
    Ok(explore_rules_bound(home, root, spec, rules_file)?.into_iter().map(|(r, _)| r).collect())
}

/// [`explore_rules_with`] with each rule's bindings in every mode: declared
/// rules bound against the full catalog, candidates with the bindings the
/// pipeline computed for them. Assessment certificates record these
/// (ADR-0046), so a report cites the bindings the check actually had.
pub fn explore_rules_bound(
    home: &Home,
    root: &Path,
    spec: &EnvironmentSpec,
    rules_file: &Path,
) -> Result<Vec<(RuleVersion, Vec<RuleBinding>)>> {
    // Persisted model proposals are replayed (never a new model call).
    let p = propose_persisted(home, root, spec, rules_file)?;
    let mut out: Vec<(RuleVersion, Vec<RuleBinding>)> =
        p.declared.iter().map(|r| (r.clone(), propose::bindings(r, &p.catalog))).collect();
    for c in p.proposals.candidates {
        if covered(&p.declared, &c.rule) {
            continue;
        }
        let mut rule = c.rule;
        if let Some(a) = activation_of(home, &rule.digest)? {
            if activation::rejected(&a) {
                continue;
            }
            if activation::may_run(&a, &rule, RuleMode::Explore, true) {
                rule.intent = IntentLevel::ApprovedRule;
            }
        }
        out.push((rule, c.bindings));
    }
    Ok(out)
}

/// `<service>.<table>` namespaces whose state the rules read.
pub fn state_namespaces(rules: &[RuleVersion]) -> Vec<String> {
    let mut out = BTreeSet::new();
    for r in rules {
        let needs = geo_rules::binding::required_evidence(&r.meaning.body);
        if !needs.iter().any(|n| matches!(n, EvidenceNeed::FinalState | EvidenceNeed::BaselineState)) {
            continue;
        }
        match &r.meaning.body {
            RuleBody::NumericBound { ns, .. }
            | RuleBody::EnumTransitions { ns, .. }
            | RuleBody::RowInvariant { ns, .. }
            | RuleBody::NotNull { ns, .. }
            | RuleBody::ValueDomain { ns, .. }
            | RuleBody::UniqueKey { ns, .. } => {
                out.insert(ns.clone());
            }
            RuleBody::Reference { ns, target_ns, .. } => {
                out.insert(ns.clone());
                out.insert(target_ns.clone());
            }
            RuleBody::Conservation { terms } => out.extend(terms.iter().map(|t| t.ns.clone())),
            _ => {}
        }
    }
    out.into_iter().collect()
}

use crate::canonical_json as cj;

fn binding_json(b: &RuleBinding) -> J {
    match &b.support {
        BindingSupport::Supported => {
            json!({"mode": b.mode.as_str(), "support": "supported", "adapters": b.adapters.iter().map(|a| a.as_str()).collect::<Vec<_>>()})
        }
        BindingSupport::Unsupported { reason } => {
            json!({"mode": b.mode.as_str(), "support": "unsupported", "reason": reason})
        }
    }
}

/// The report `geo rules propose` prints.
pub fn report(home: Option<&Home>, root: &Path, p: &Proposed) -> Result<J> {
    let mut candidates = vec![];
    let (mut enforced, mut by_analyzer) = (0usize, BTreeMap::<String, usize>::new());
    for c in &p.proposals.candidates {
        let act = match home {
            Some(h) => activation_of(h, &c.rule.digest)?,
            None => None,
        };
        if c.sources.iter().any(|s| s.enforced_by.is_some()) {
            enforced += 1;
        }
        for s in &c.sources {
            *by_analyzer.entry(s.analyzer.clone()).or_default() += 1;
        }
        let covered_by: Vec<&str> =
            p.declared.iter().filter(|d| covered(std::slice::from_ref(d), &c.rule)).map(|d| d.id.as_str()).collect();
        candidates.push(json!({
            "id": c.rule.id.as_str(),
            "digest": c.rule.digest.as_str(),
            "family": c.rule.meaning.body.kind(),
            "rule": propose::describe(&c.rule.meaning.body),
            "unless": c.rule.meaning.unless.iter().map(cj).collect::<Vec<_>>(),
            "intent": c.rule.intent.as_str(),
            "activation": act.as_ref().map_or("candidate", |a| a.state.as_str()),
            "rejected_in_review": act.as_ref().is_some_and(activation::rejected),
            "reviews": act.as_ref().map(|a| a.reviews.iter().map(cj).collect::<Vec<_>>()).unwrap_or_default(),
            "covered_by_declared": covered_by,
            "sources": c.sources.iter().map(cj).collect::<Vec<_>>(),
            "model_only": model::model_only(c),
            "bindings": c.bindings.iter().map(binding_json).collect::<Vec<_>>(),
            "baseline": c.baseline.as_ref().map(cj),
        }));
    }
    let declared: Vec<J> = p
        .declared
        .iter()
        .map(|r| {
            let problem = p.declared_problems.get(r.id.as_str());
            json!({"id": r.id.as_str(), "digest": r.digest.as_str(), "family": r.meaning.body.kind(),
                "rule": propose::describe(&r.meaning.body), "valid": problem.is_none(),
                "problem": problem.map(|(c, d)| json!({"class": c.as_str(), "detail": d}))})
        })
        .collect();
    let is_model = |s: &RuleSource| s.basis == RuleBasis::ModelProposal;
    let model_only: Vec<&RuleCandidate> = p.proposals.candidates.iter().filter(|c| model::model_only(c)).collect();
    let model = p.model.as_ref().map(|m| {
        let mut m = m.clone();
        if let Some(o) = m.as_object_mut() {
            // The answer itself is kept in the store, not repeated here.
            o.remove("response");
        }
        m["candidates"] = json!(
            p.proposals
                .candidates
                .iter()
                .filter(|c| c.sources.iter().any(is_model))
                .map(|c| c.rule.id.as_str())
                .collect::<Vec<_>>()
        );
        m["model_only_candidates"] = json!(model_only.iter().map(|c| c.rule.id.as_str()).collect::<Vec<_>>());
        m["rejections"] = json!(p.proposals.rejections.iter().filter(|r| is_model(&r.source)).count());
        // A model-only candidate no declared seed checks is exercised only by
        // an Explore trial that reaches its table (or never).
        m["unexercised_at_proposal"] =
            json!(model_only.iter().filter(|c| c.baseline.is_none()).map(|c| c.rule.id.as_str()).collect::<Vec<_>>());
        m["decides_correctness"] = json!(false);
        m
    });
    Ok(json!({
        "root": root.to_string_lossy(),
        "model": model,
        "sources": p.sources,
        "candidates": candidates,
        "rejections": p.proposals.rejections.iter().map(cj).collect::<Vec<_>>(),
        "declared": declared,
        "notes": p.proposals.notes,
        "counts": {
            "candidates": p.proposals.candidates.len(),
            "store_enforced": enforced,
            "sources_by_analyzer": by_analyzer,
            "rejections": p.proposals.rejections.len(),
            "rejections_by_class": p.proposals.rejections_by_class(),
            "declared": p.declared.len(),
            "declared_invalid": p.declared_problems.len(),
            "model_only_candidates": model_only.len(),
            "model_rejections": p.proposals.rejections.iter().filter(|r| is_model(&r.source)).count(),
        },
        "intent": "every candidate is candidate_rule: it runs in Explore, its findings do not gate, until an accepted review (geo rules review) of its exact digest",
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// candidate -> intent reviewed.
    Accept,
    /// Record a rejection; withdraws any activation.
    Reject,
    /// intent reviewed -> CI enabled.
    EnableCi,
}

/// Find one candidate by exact id, else by a unique digest prefix.
pub fn resolve<'a>(p: &'a Proposed, selector: &str) -> Result<&'a RuleCandidate> {
    let cs = &p.proposals.candidates;
    if let Some(c) = cs.iter().find(|c| c.rule.id.as_str() == selector) {
        return Ok(c);
    }
    let hex = selector.strip_prefix("sha256:").unwrap_or(selector);
    let hits: Vec<&RuleCandidate> = if hex.len() >= 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        cs.iter().filter(|c| c.rule.digest.hex().starts_with(&hex.to_ascii_lowercase())).collect()
    } else {
        vec![]
    };
    match hits.as_slice() {
        [c] => Ok(c),
        [] if p.declared.iter().any(|d| d.id.as_str() == selector) => {
            bail!(
                "{selector} is a declared rule (.geometer/rules.toml): it is already approved; review applies to candidates"
            )
        }
        [] => bail!("no candidate {selector} (see geo rules propose)"),
        many => bail!(
            "{selector} matches {} candidates: {}",
            many.len(),
            many.iter().map(|c| c.rule.id.as_str()).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// Record a review of one candidate's exact meaning in the host store.
pub fn review(home: &Home, p: &Proposed, selector: &str, decision: Decision, reviewer: &str, note: &str) -> Result<J> {
    let c = resolve(p, selector)?;
    let r = &c.rule;
    let reviewer = Id::new(reviewer).map_err(|e| anyhow::anyhow!("reviewer {reviewer}: {e}"))?;
    let mut current = activation_of(home, &r.digest)?.unwrap_or_else(|| activation::candidate(r));
    // Activations are keyed by meaning. A candidate id can change without its
    // meaning (a new source adds a colliding id and a suffix moves); the id is
    // not meaning, so the stored activation follows the current id.
    current.rule = r.id.clone();
    let review = Review {
        reviewer,
        rule_digest: r.digest.clone(),
        scope: propose::describe(&r.meaning.body),
        accepted: decision != Decision::Reject,
        note: note.to_string(),
    };
    let next = match decision {
        Decision::Accept if current.state != ActivationState::Candidate => {
            bail!("{} is already {}; use --enable-ci for the next step", r.id, current.state.as_str())
        }
        Decision::Accept => activation::advance(&current, r, ActivationState::IntentReviewed, review),
        Decision::EnableCi => activation::advance(&current, r, ActivationState::CiEnabled, review),
        Decision::Reject => activation::reject(&current, r, review),
    }
    .map_err(|e| anyhow::anyhow!(e))?;
    home.store.put_kv(NS_VERSIONS, &key(&r.digest), &r.encode())?;
    home.store.put_kv(NS_ACTIVATIONS, &key(&r.digest), &next.encode())?;
    home.store.event(
        None,
        "rule_reviewed",
        &format!("{} {} {} -> {}", r.id, r.digest, current.state.as_str(), next.state.as_str()),
    )?;
    // M4 (ADR-0040): each lifecycle step is its own recorded decision.
    crate::decisions::record_review(home, r, c.sources.first(), decision, current.state, next.state, note)?;
    Ok(json!({
        "rule": r.id.as_str(),
        "digest": r.digest.as_str(),
        "meaning": propose::describe(&r.meaning.body),
        "from": current.state.as_str(),
        "to": next.state.as_str(),
        "rejected": activation::rejected(&next),
        "reviews": next.reviews.iter().map(cj).collect::<Vec<_>>(),
        "gates_ci": activation::may_run(&next, r, RuleMode::Explore, true),
    }))
}

/// A reviewer id from the environment (`$USER`), for the CLI default.
pub fn default_reviewer() -> String {
    std::env::var("USER").ok().filter(|u| Id::new(u.as_str()).is_ok()).unwrap_or_else(|| "local-user".into())
}
