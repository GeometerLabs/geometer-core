//! Tool contracts and recording-double specs from the evidence [`crate::endpoints`],
//! [`crate::openapi`], [`crate::providers`], [`crate::scan`] and observed traffic
//! provide, written as the `[[tool]]` blocks a person would have written.
//!
//! Decisions (each recorded as a fact with its source and confidence):
//! - **Effect class** from HTTP method semantics (GET/HEAD/OPTIONS read, the
//!   rest effect) or MCP annotations (`readOnlyHint`); a POST that reads like a
//!   query (`/search`, `/list`, ...) and an MCP tool with no annotation whose
//!   name is not clearly a write are `unknown`, which Explore treats as an
//!   effect and reports (never a guessed read).
//! - **Entity key** (the footprint of a call): the path parameters every
//!   keyed operation of the tool shares (`owner`, `repo`); operations without
//!   them are keyless (scope unknown, conservative) but keep their read/write access.
//! - **Intent key** (what makes two calls the same request): path parameters plus
//!   the request fields a description requires and the body fields every
//!   observed call carried. Two identical requests are one intent, so a
//!   redelivered or retried call is a duplicate and a different request is not.
//!   Unsupported when nothing names an argument or the tool declares the
//!   operation idempotent.
//! - **Idempotency header** only when a description declares one or the code
//!   sends one.
//! - **Double**: every tool is answered by the recording HTTP double. A POST to a
//!   collection creates a resource (listed and fetched back by the same
//!   collection's GETs); other reads answer the description's example; other
//!   effects are recorded in the double's ledger and answer the example.

use crate::endpoints::{Endpoints, ToolEp};
use crate::openapi::{Body, McpTool, OpDesc, Param};
use crate::util::{json_to_toml, q, singular, snake};
use crate::{Answers, Conf, Declared, Fact, Observed, Project, QuestionItem, fact};
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, BTreeSet};

/// Size budget of one double's spec (it travels in an environment variable).
const SPEC_BUDGET: usize = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Read,
    Effect,
    Unknown,
}

impl Effect {
    pub fn as_str(self) -> &'static str {
        match self {
            Effect::Read => "read",
            Effect::Effect => "effect",
            Effect::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug)]
pub struct OpSummary {
    pub name: String,
    pub method: String,
    pub path: String,
    pub effect: Effect,
    pub keys: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ToolSummary {
    pub id: String,
    pub host: String,
    pub provider: Option<String>,
    pub prefix: String,
    pub ops: Vec<OpSummary>,
    /// Answered over TLS (R11): task URLs use https and the provider's public web host.
    pub tls: bool,
}

impl ToolSummary {
    /// The provider's web base URL for this tool (`https://github.com` for the public API host).
    pub fn web_base(&self) -> String {
        let host = crate::providers::by_id(self.provider.as_deref().unwrap_or(""))
            .map(|p| p.web_host_for(&self.host))
            .unwrap_or_else(|| self.host.clone());
        format!("{}://{host}", if self.tls { "https" } else { "http" })
    }
}

#[derive(Default)]
pub struct World {
    pub tools_toml: String,
    pub files: BTreeMap<String, String>,
    pub facts: Vec<Fact>,
    pub candidate_rules: Vec<String>,
    /// `[[rule]]` blocks (candidates) for the number bounds the tools' own input schemas declare.
    pub rules_toml: String,
    pub unobserved_tools: Vec<String>,
    pub unresolved: Vec<QuestionItem>,
    pub tool_summaries: Vec<ToolSummary>,
}

/// Provider operations that agents doing pull-request and issue work commonly call: declared up
/// front; the rest of a description is a catalogue observed traffic matches against.
fn core_op(provider: &str, id: &str) -> bool {
    // The simulated Stripe is small: all of it is declared.
    crate::providers::by_id(provider).is_some_and(|p| p.dialect.is_some() || p.learned.is_some())
        || provider == "github"
            && matches!(
                id,
                "pulls/get"
                    | "pulls/list"
                    | "pulls/list-commits"
                    | "pulls/list-files"
                    | "pulls/list-reviews"
                    | "pulls/create-review"
                    | "pulls/get-review"
                    | "pulls/list-review-comments"
                    | "pulls/create-review-comment"
                    | "pulls/update"
                    | "issues/get"
                    | "issues/list-comments"
                    | "issues/create-comment"
                    | "issues/get-comment"
                    | "issues/update-comment"
                    | "issues/create"
                    | "issues/update"
                    | "issues/add-labels"
                    | "repos/get"
                    | "repos/get-commit"
                    | "repos/list-commits"
                    | "repos/compare-commits"
                    | "repos/get-content"
                    | "repos/list-languages"
                    | "repos/get-branch"
                    | "repos/create-commit-status"
            )
}

/// Path segments that are not resource names.
fn static_segments(path: &str) -> Vec<&str> {
    path.split('/')
        .filter(|s| !s.is_empty() && !s.starts_with('{'))
        .filter(|s| !matches!(*s, "api" | "v3" | "v1" | "v2" | "v4" | "rest"))
        .collect()
}

/// A readable operation name from method and path (used when no description names one).
pub fn derive_name(method: &str, path: &str) -> String {
    let segs = static_segments(path);
    let last_is_param = path.trim_end_matches('/').rsplit('/').next().is_some_and(|s| s.starts_with('{'));
    let (Some(last), prev) = (segs.last(), segs.len().checked_sub(2).map(|i| segs[i])) else {
        return snake(&format!("{method}_{path}"));
    };
    let noun = |n: &str| singular(&snake(n));
    // `issues/{n}/comments` -> issue_comment; `repos/{o}/{r}/pulls` -> pull (repos is a scope, not a noun)
    let res = match prev {
        Some(p)
            if p != "repos"
                && p != "orgs"
                && p != "users"
                && !last_is_param
                && segs.len() >= 2
                && path.contains(&format!("{p}/{{")) =>
        {
            format!("{}_{}", noun(p), noun(last))
        }
        _ => noun(last),
    };
    let collection = !last_is_param;
    let verb = match (method, collection) {
        ("GET", true) => return format!("list_{}", plural_of(&res)),
        ("GET", false) => "get",
        ("POST", true) => "create",
        ("POST", false) => "act_on",
        ("PUT", _) | ("PATCH", _) => "update",
        ("DELETE", _) => "delete",
        _ => "call",
    };
    format!("{verb}_{res}")
}

fn plural_of(s: &str) -> String {
    if s.ends_with('s') {
        s.to_string()
    } else if let Some(x) = s.strip_suffix('y') {
        format!("{x}ies")
    } else {
        format!("{s}s")
    }
}

/// Match a concrete path against a template; the count of static segments matched (more is more specific).
pub fn matches_template(template: &str, concrete: &str) -> Option<usize> {
    let t: Vec<&str> = template.trim_end_matches('/').split('/').collect();
    let c: Vec<&str> = concrete.split('?').next().unwrap_or("").trim_end_matches('/').split('/').collect();
    if t.len() != c.len() {
        return None;
    }
    let mut n = 0;
    for (a, b) in t.iter().zip(&c) {
        if a.starts_with('{') && a.contains('}') {
            // `{id}.json`: a parameter with a literal suffix.
            let suffix = a.split_once('}').map(|x| x.1).unwrap_or("");
            if b.is_empty() || !b.ends_with(suffix) || b.len() == suffix.len() {
                return None;
            }
        } else if a == b {
            n += 1;
        } else {
            return None;
        }
    }
    Some(n)
}

/// A concrete observed path as a template: segments that carry a digit are identifiers.
fn templatize_observed(path: &str) -> String {
    let path = path.split('?').next().unwrap_or("");
    let segs: Vec<&str> = path.split('/').collect();
    let mut out = vec![];
    for (i, s) in segs.iter().enumerate() {
        let is_id = !s.is_empty() && s.chars().any(|c| c.is_ascii_digit()) && !s.starts_with('v');
        if is_id {
            let prev = segs[..i]
                .iter()
                .rev()
                .find(|p| !p.is_empty() && !p.chars().any(|c| c.is_ascii_digit()))
                .copied()
                .unwrap_or("id");
            out.push(format!("{{{}_id}}", singular(&snake(prev))));
        } else {
            out.push(s.to_string());
        }
    }
    out.join("/")
}

pub(crate) const READISH: &[&str] = &[
    "search",
    "query",
    "list",
    "get",
    "find",
    "lookup",
    "retrieve",
    "fetch",
    "check",
    "validate",
    "preview",
    "estimate",
    "graphql",
    "batchget",
    "batch-get",
    "evaluate",
    "calculate",
];
pub(crate) const WRITE_VERBS: &[&str] = &[
    "create", "send", "post", "delete", "remove", "update", "set", "add", "write", "refund", "pay", "transfer",
    "cancel", "issue", "submit", "publish", "merge", "close", "approve", "charge", "book", "reserve", "order",
    "upload", "edit", "assign", "invite", "revoke", "grant", "deploy", "trigger", "run", "start", "stop",
];

fn first_word(s: &str) -> String {
    snake(s).split('_').next().unwrap_or("").to_string()
}

/// The effect class of an operation and why.
pub fn classify(op: &OpDesc) -> (Effect, String, &'static str, Conf) {
    if let Some(m) = &op.mcp {
        return match (m.read_only, m.destructive, m.idempotent) {
            (Some(true), _, _) => {
                (Effect::Read, "MCP annotation readOnlyHint = true".into(), "mcp_annotation", Conf::Certain)
            }
            (Some(false), d, _) => (
                Effect::Effect,
                format!(
                    "MCP annotation readOnlyHint = false{}",
                    d.map(|d| format!(", destructiveHint = {d}")).unwrap_or_default()
                ),
                "mcp_annotation",
                Conf::Certain,
            ),
            (None, Some(true), _) => {
                (Effect::Effect, "MCP annotation destructiveHint = true".into(), "mcp_annotation", Conf::Certain)
            }
            (None, _, _) => {
                let w = first_word(&m.name);
                if WRITE_VERBS.contains(&w.as_str()) {
                    (
                        Effect::Effect,
                        format!("no annotation; the name starts with the write verb \"{w}\""),
                        "default",
                        Conf::Assumed,
                    )
                } else {
                    (
                        Effect::Unknown,
                        "no MCP annotation and the name does not say whether it changes anything: treated as an effect"
                            .into(),
                        "default",
                        Conf::Assumed,
                    )
                }
            }
        };
    }
    match op.method.as_str() {
        "GET" | "HEAD" | "OPTIONS" => (
            Effect::Read,
            format!("{} is a read", op.method),
            "http_method",
            if op.source == "source_code" && op.confidence < Conf::Likely { Conf::Assumed } else { Conf::Likely },
        ),
        "POST" => {
            let last = op.path.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_ascii_lowercase();
            let idw = first_word(op.name.rsplit('/').next().unwrap_or(""));
            if READISH.contains(&last.as_str()) || READISH.contains(&idw.as_str()) {
                (
                    Effect::Unknown,
                    format!("POST {} reads like a query: treated as an effect until observed otherwise", op.path),
                    "http_method",
                    Conf::Assumed,
                )
            } else {
                (
                    Effect::Effect,
                    "POST creates or changes something".into(),
                    "http_method",
                    if op.source == "source_code" && op.confidence < Conf::Likely {
                        Conf::Assumed
                    } else {
                        Conf::Likely
                    },
                )
            }
        }
        m => (Effect::Effect, format!("{m} changes something"), "http_method", Conf::Likely),
    }
}

/// Trim an example to what a client needs. Level 0 keeps two array items and 240-character strings; level 1
/// (used when the double's spec would not fit its size budget) keeps one item, 120 characters, and drops
/// bookkeeping fields (`*_url` templates other than the resource's own links, `node_id`, `_links`).
fn shrink(v: &J, level: u8) -> J {
    const KEEP_URLS: &[&str] = &[
        "html_url",
        "url",
        "diff_url",
        "patch_url",
        "issue_url",
        "comments_url",
        "commits_url",
        "statuses_url",
        "review_comments_url",
        "contents_url",
        "git_url",
    ];
    match v {
        J::Array(a) => J::Array(a.iter().take(if level == 0 { 2 } else { 1 }).map(|x| shrink(x, level)).collect()),
        J::Object(m) => J::Object(
            m.iter()
                .filter(|(k, _)| {
                    level == 0
                        || !((k.ends_with("_url") && !KEEP_URLS.contains(&k.as_str()))
                            || matches!(k.as_str(), "node_id" | "gravatar_id" | "site_admin" | "_links"))
                })
                .map(|(k, x)| (k.clone(), shrink(x, level)))
                .collect(),
        ),
        J::String(s) if s.chars().count() > if level == 0 { 240 } else { 120 } => {
            J::String(s.chars().take(if level == 0 { 240 } else { 120 }).collect())
        }
        other => other.clone(),
    }
}

struct Op {
    d: OpDesc,
    name: String,
    effect: Effect,
    basis: String,
    basis_source: &'static str,
    basis_conf: Conf,
    observed: bool,
    obs_body_keys: Option<BTreeSet<String>>,
    obs_query_keys: BTreeSet<String>,
    obs_idem: Option<String>,
}

fn param_names(d: &OpDesc, loc: &str) -> Vec<String> {
    d.params.iter().filter(|p| p.loc == loc).map(|p| p.name.clone()).collect()
}

pub fn build(
    project: &Project,
    declared: &Declared,
    eps: &Endpoints,
    observed: &[Observed],
    answers: &Answers,
    probed: bool,
) -> World {
    let mut w = World::default();
    let specs = crate::openapi::find(&project.root);
    let mcp_tools = crate::scan::mcp_tools(&project.root);
    let mut mcp_used = false;
    let tool_ids: BTreeSet<String> = declared.tool_ids.clone();
    let _ = tool_ids;
    let mut shared_worlds: BTreeMap<String, String> = BTreeMap::new();
    for ep in &eps.tools {
        let mut ops: Vec<Op> = vec![];
        let mut mcp_path: Option<(String, String)> = ep.mcp_hint.clone().map(|p| (p, ep.at.clone()));
        let mut idem: Option<(String, String)> = None;
        let prefix;
        let mut provider_note: Option<Fact> = None;
        // 1. Description in the repository whose servers name this host.
        let mut have_repo_spec = false;
        // A twin learned from recordings answers what it was shown and nothing else, so no description, scanned call
        // or observed route is added beside it (each would be an invented answer).
        let twin = ep.provider.as_deref().and_then(crate::providers::by_id).filter(|p| p.learned.is_some());
        for s in specs.iter().filter(|s| twin.is_none() && crate::openapi::serves_host(s, &ep.host)) {
            have_repo_spec = true;
            let base = s
                .servers
                .iter()
                .find_map(|u| crate::util::parse_url(u).filter(|u| u.host == ep.host))
                .map(|u| u.path)
                .unwrap_or_default();
            for o in &s.ops {
                let mut d = o.clone();
                d.path =
                    format!("{}{}", if ep.base_path.is_empty() { base.clone() } else { ep.base_path.clone() }, d.path);
                ops.push(new_op(d));
            }
        }
        // 2. Pinned provider description.
        let provider = ep.provider.as_deref().and_then(crate::providers::by_id);
        // A host of the provider that serves MCP tools (`mcp.stripe.com`) is answered with the provider's tool
        // catalogue, not its REST operations.
        let mcp_host =
            provider.is_some_and(|p| p.is_mcp_host(&ep.host) || (p.learned.is_some() && !p.mcp_tools.is_empty()));
        if let Some(p) = provider {
            prefix = p.prefix(&ep.host, &ep.base_path);
            provider_note = Some(p.provenance_fact(&ep.id));
            if !have_repo_spec && !mcp_host {
                let api_base = format!("{}://{}{}", if ep.tls { "https" } else { "http" }, ep.host, prefix);
                let web_base = format!("{}://{}", if ep.tls { "https" } else { "http" }, p.web_host_for(&ep.host));
                for d in p.ops("", &api_base, &web_base) {
                    // Declared up front only when core; the rest is the catalogue observed calls match.
                    let mut d = d;
                    d.path = format!("{prefix}{}", d.path);
                    if core_op(&p.provider, &d.name) {
                        // A trailing `{path}` (file contents) may hold slashes; a route matches whole segments,
                        // so the same operation is also declared with one and two more segments.
                        if d.path.ends_with("/{path}") {
                            for extra in ["/{path_2}", "/{path_2}/{path_3}"] {
                                let mut more = d.clone();
                                more.path.push_str(extra);
                                more.params.extend(
                                    extra
                                        .split('/')
                                        .filter_map(|s| s.strip_prefix('{').and_then(|s| s.strip_suffix('}')))
                                        .map(|n| Param { name: n.into(), loc: "path".into(), required: true }),
                                );
                                ops.push(new_op(more));
                            }
                        }
                        let mut op = new_op(d);
                        // A call that only looks a record up (the calculate step of a refund) is a read, whatever
                        // its method: the description's behaviour says so.
                        let looks_up = p
                            .operations
                            .iter()
                            .find(|x| x.id.as_deref() == Some(op.d.name.as_str()))
                            .is_some_and(|x| x.behaviour["gets"].is_string() || x.behaviour["lists"].is_string());
                        if looks_up && op.effect != Effect::Read {
                            op.effect = Effect::Read;
                            op.basis = "the provider's description says this call only reads".into();
                            op.basis_source = "provider_description";
                            op.basis_conf = Conf::Likely;
                        }
                        ops.push(op);
                    }
                }
            }
        } else {
            prefix = ep.base_path.clone();
        }
        // 3. Source: calls found in the services that name this endpoint.
        let mut scanned_any = false;
        let svcs: BTreeSet<String> = ep.keys.iter().map(|k| k.0.clone()).collect();
        for svc in svcs {
            let Some(sv) = project.services.iter().find(|s| s.id == svc) else { continue };
            let Some(ctx) = &sv.context else { continue };
            let keys: Vec<String> = ep.keys.iter().filter(|k| k.0 == svc).map(|k| k.1.clone()).collect();
            let sc = crate::scan::scan_service(&project.root, ctx, &keys);
            for mut d in sc.ops {
                scanned_any = true;
                d.path = format!("{}{}", ep.base_path, d.path);
                // Already described (by a description): the source only confirms it.
                let hit = ops.iter().any(|o| {
                    o.d.method == d.method
                        && matches_template(&o.d.path, &d.path.replace(['{', '}'], "x")).is_some()
                        && o.d.path.matches('/').count() == d.path.matches('/').count()
                });
                if !hit && twin.is_none() {
                    ops.push(new_op(d));
                }
            }
            if mcp_path.is_none() {
                mcp_path = sc.mcp_path;
            }
            if idem.is_none() && twin.is_none() {
                idem = sc.idempotency;
            }
        }
        let _ = scanned_any;
        // 4. Observed traffic.
        let obs: Vec<&Observed> = observed.iter().filter(|o| o.tool == ep.id || o.tool == ep.host).collect();
        let mut obs_mcp: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for o in &obs {
            if let Some(t) = &o.mcp_tool {
                obs_mcp.entry(t.clone()).or_default().extend(o.mcp_arg_keys.iter().cloned());
                continue;
            }
            if o.path.is_empty() || o.path.starts_with("/__geo") {
                continue;
            }
            if let Some(m) = &mcp_path
                && o.path.trim_end_matches('/') == m.0
            {
                continue;
            }
            let conc = o.path.split('?').next().unwrap_or("").to_string();
            let best = ops
                .iter_mut()
                .filter(|x| x.d.method == o.method)
                .filter_map(|x| matches_template(&x.d.path, &conc).map(|n| (n, x)))
                .max_by_key(|(n, _)| *n);
            let body_set: BTreeSet<String> = o.body_keys.iter().cloned().collect();
            let idem_seen = o.idempotency_headers.first().cloned();
            match best {
                None if twin.is_some() => {}
                Some((_, x)) => {
                    x.observed = true;
                    x.obs_body_keys = Some(match x.obs_body_keys.take() {
                        Some(prev) => prev.intersection(&body_set).cloned().collect(),
                        None => body_set,
                    });
                    x.obs_query_keys.extend(o.query_keys.iter().cloned());
                    x.obs_idem = x.obs_idem.take().or(idem_seen);
                }
                None => {
                    let tpl = templatize_observed(&conc);
                    let params: Vec<Param> = tpl
                        .split('/')
                        .filter_map(|s| s.strip_prefix('{').and_then(|s| s.strip_suffix('}')))
                        .map(|n| Param { name: n.into(), loc: "path".into(), required: true })
                        .chain(o.query_keys.iter().map(|k| Param {
                            name: k.clone(),
                            loc: "query".into(),
                            required: false,
                        }))
                        .collect();
                    let mut x = new_op(OpDesc {
                        name: String::new(),
                        method: o.method.clone(),
                        path: tpl,
                        summary: String::new(),
                        params,
                        body: None,
                        status: None,
                        example: None,
                        example_from: "none".into(),
                        media: Default::default(),
                        idempotency_header: None,
                        mcp: None,
                        source: "observed_traffic".into(),
                        at: format!("baseline trial: {} {}", o.method, o.path),
                        confidence: Conf::Certain,
                    });
                    // A provider catalogue entry with the same shape carries the description's details.
                    if let Some(p) = provider {
                        let api_base = format!("{}://{}{}", if ep.tls { "https" } else { "http" }, ep.host, prefix);
                        let web_base = format!(
                            "{}://{}",
                            if ep.tls { "https" } else { "http" },
                            crate::providers::by_id(ep.provider.as_deref().unwrap_or(""))
                                .map(|p| p.web_host_for(&ep.host))
                                .unwrap_or_else(|| ep.host.clone())
                        );
                        let cat = p
                            .ops("", &api_base, &web_base)
                            .into_iter()
                            .filter(|d| d.method == o.method)
                            .filter_map(|d| matches_template(&format!("{prefix}{}", d.path), &conc).map(|n| (n, d)))
                            .max_by_key(|(n, _)| *n);
                        if let Some((_, mut d)) = cat {
                            d.path = format!("{prefix}{}", d.path);
                            d.confidence = Conf::Likely;
                            x = new_op(d);
                        }
                    }
                    x.observed = true;
                    x.obs_body_keys = Some(body_set);
                    x.obs_query_keys.extend(o.query_keys.iter().cloned());
                    x.obs_idem = idem_seen;
                    ops.push(x);
                }
            }
        }
        // 5. MCP tools: annotations found in the repository (when the agent has an MCP endpoint here), and observed calls.
        if mcp_host && mcp_path.is_none() {
            mcp_path = Some((
                "/".into(),
                if twin.is_some() { "the twin of your MCP server" } else { "the provider's hosted MCP server" }.into(),
            ));
        }
        let catalogue = if mcp_host { provider.map(|p| p.mcp_catalogue()).unwrap_or_default() } else { vec![] };
        let cat_at = &match provider {
            Some(p) if p.mcp_source.is_some() => format!(
                "{} ({})",
                p.mcp_source.clone().unwrap_or_default(),
                p.label()
            ),
            _ => "the provider's tool catalogue (names from stripe/ai tools/modelcontextprotocol/manifest.json, MIT; schemas written from the public MCP docs); simulated, modelled on Stripe's public docs".to_string(),
        };
        let mcp_here = mcp_path.is_some() || !obs_mcp.is_empty();
        if mcp_here {
            let mut names = BTreeSet::new();
            for (name, keys) in
                obs_mcp.iter().filter(|(n, _)| twin.is_none() || catalogue.iter().any(|t| &t.name == *n))
            {
                let ann = catalogue
                    .iter()
                    .find(|t| &t.name == name)
                    .map(|t| (t, cat_at.clone()))
                    .or_else(|| mcp_tools.iter().find(|(t, _)| &t.name == name).map(|(t, a)| (t, a.clone())));
                let mut t = ann
                    .as_ref()
                    .map(|(t, _)| (*t).clone())
                    .unwrap_or(McpTool { name: name.clone(), ..Default::default() });
                if t.input_schema.is_none() {
                    t.input_schema = Some(
                        json!({"type": "object", "properties": keys.iter().map(|k| (k.clone(), json!({}))).collect::<BTreeMap<_, _>>()}),
                    );
                }
                names.insert(name.clone());
                ops.push(new_mcp_op(
                    t,
                    ann.as_ref().map(|a| a.1.clone()).unwrap_or_else(|| "baseline trial: tools/call".into()),
                    if ann.is_some() { "mcp_annotation" } else { "observed_traffic" },
                    Some(keys.clone()),
                ));
            }
            // The provider's own catalogue: every tool its hosted server offers.
            for t in &catalogue {
                if names.insert(t.name.clone()) {
                    ops.push(new_mcp_op(t.clone(), cat_at.clone(), "mcp_annotation", None));
                }
            }
            // Tools the repository describes but no call has used yet (only when it is unambiguous that
            // they belong to this endpoint: the project has exactly one MCP endpoint).
            let mcp_endpoints =
                eps.tools.iter().filter(|t| t.keys.iter().any(|k| k.1.to_ascii_uppercase().contains("MCP"))).count();
            if twin.is_none() && !mcp_used && (mcp_endpoints <= 1) && !mcp_tools.is_empty() && obs_mcp.is_empty() {
                for (t, at) in &mcp_tools {
                    if names.insert(t.name.clone()) {
                        ops.push(new_mcp_op(t.clone(), at.clone(), "mcp_annotation", None));
                    }
                }
            }
            // A declared server run inside the sandbox listed its tools (ADR-0025): they are this endpoint's
            // when the project has exactly one MCP endpoint (a listing names a server, not a host).
            if twin.is_none() && !mcp_used && mcp_endpoints <= 1 {
                for (server, tools) in observed.iter().filter_map(|o| o.mcp_server.as_ref().map(|s| (s, &o.mcp_listed)))
                {
                    for t in tools {
                        if names.insert(t.name.clone()) {
                            let mut x = new_mcp_op(
                                t.clone(),
                                format!("tools/list of the declared server {server}, run in the sandbox"),
                                "mcp_tools_list",
                                None,
                            );
                            x.d.confidence = Conf::Likely;
                            ops.push(x);
                        }
                    }
                }
            }
            mcp_used = true;
        }
        if mcp_here {
            // Tools the user named (`name(arg, arg); name2`): nothing in a project lists what an MCP server offers.
            if twin.is_some() {
                // The twin's tools are the tools the recording listed: nothing is added by a guess.
            } else if let Some(a) = answers.get(&format!("mcp_tools:{}", ep.id)) {
                for (name, args) in parse_mcp_answer(a) {
                    if ops.iter().any(|o| o.d.mcp.as_ref().is_some_and(|m| m.name == name)) {
                        continue;
                    }
                    let props: BTreeMap<String, J> =
                        args.iter().map(|k| (k.clone(), json!({"type": "string"}))).collect();
                    let t = McpTool {
                        name: name.clone(),
                        input_schema: Some(json!({"type": "object", "properties": props, "required": args})),
                        ..Default::default()
                    };
                    let mut o = new_mcp_op(t, "your answer".into(), "you_answered", None);
                    o.d.confidence = Conf::Certain;
                    ops.push(o);
                }
            } else if probed && !ops.iter().any(|o| o.d.mcp.is_some()) {
                // A baseline trial saw no tool call to this server, and nothing in the repository lists its tools.
                w.unresolved.push(QuestionItem {
                    id: format!("mcp_tools:{}", ep.id),
                    ask: format!("Which tools does the MCP server at {} offer?", ep.host),
                    suggested: "skip (leave this server's tools out for now)".into(),
                    why: "Your agent talks to an MCP server, and nothing in the project lists its tools. Name them as `name(argument, argument); other_name(argument)`; a tool that changes something is then checked for happening twice.".into(),
                });
            }
        }
        if ops.is_empty() && mcp_path.is_none() {
            w.facts.push(fact(
                "unresolved",
                &ep.id,
                format!("no operation of {} could be found (no description in the repository, no known provider, no call in the source); an observation trial or one answer will settle it", ep.host),
                "default",
                ep.at.clone(),
                Conf::Certain,
            ));
        }
        // Idempotency: a description's own header, else one the code sends.
        for o in ops.iter_mut() {
            if o.d.idempotency_header.is_none() && o.effect != Effect::Read && o.d.method == "POST" {
                if let Some(h) = &o.obs_idem {
                    o.d.idempotency_header = Some(h.clone());
                    o.d.at = format!("{} (header seen in a baseline trial)", o.d.at);
                } else if let Some((h, at)) = &idem {
                    o.d.idempotency_header = Some(h.clone());
                    o.d.at = format!("{}; idempotency header sent at {at}", o.d.at);
                }
            }
        }
        // Names.
        let mut used = BTreeSet::new();
        for o in ops.iter_mut() {
            let base = if let Some(m) = &o.d.mcp {
                snake(&m.name)
            } else if !o.d.name.is_empty() {
                snake(&o.d.name)
            } else {
                derive_name(&o.d.method, &o.d.path)
            };
            let mut n = base.clone();
            let mut k = 2;
            while !used.insert(n.clone()) {
                n = format!("{base}_{k}");
                k += 1;
            }
            o.name = n;
        }
        // A provider reached by two hosts (REST and hosted MCP) is one simulated world: the later tool joins the
        // first one's double, so there is one ledger per provider.
        let world = provider.filter(|p| p.dialect.is_some()).and_then(|p| {
            let first = shared_worlds.entry(p.provider.clone()).or_insert_with(|| ep.id.clone());
            (first.as_str() != ep.id).then(|| first.clone())
        });
        // The tool-wide entity key.
        let tool_key = tool_entity_key(&ops);
        let (toml, files, facts, cands, summary, over) =
            emit(ep, &prefix, provider_note, &ops, &tool_key, mcp_path.as_ref(), provider, declared, world.as_deref());
        w.tools_toml.push_str(&toml);
        w.files.extend(files);
        w.facts.extend(facts);
        w.candidate_rules.extend(cands);
        let (rules, facts) = schema_bounds(&ep.id, &ops, &declared.rule_ids);
        w.rules_toml.push_str(&rules);
        w.facts.extend(facts);
        if obs.is_empty() {
            w.unobserved_tools.push(ep.id.clone());
        }
        if over {
            w.facts.push(fact("double", &ep.id, "the double's route list was trimmed to fit its size budget; routes an observation trial finds are added back".to_string(), "default", ep.at.clone(), Conf::Certain));
        }
        w.tool_summaries.push(summary);
    }
    for m in &eps.models {
        w.tools_toml.push_str(&format!(
            "# inferred: the agent's model endpoint ({}); answered by the scripted stand-in\n[[model]]\nid = {}\nhosts = [{}]\n{}stand_in = \"scripted\"\n\n",
            m.keys.iter().map(|k| k.1.clone()).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(", "),
            q(&m.id),
            q(&m.host),
            if m.tls { "tls = true\n".to_string() } else { m.port.filter(|p| *p != 80).map(|p| format!("port = {p}\n")).unwrap_or_default() },
        ));
    }
    w
}

/// The exact text of a JSON schema number, when it is a plain integer or decimal (no exponent).
fn schema_number(v: &J) -> Option<String> {
    let t = v.as_number()?.to_string();
    t.bytes().all(|c| c.is_ascii_digit() || c == b'-' || c == b'.').then_some(t)
}

/// A tool's own input schema can say how big a number argument may be (`minimum`, `maximum`). Each such bound
/// becomes a candidate `argument_bound` rule, with where it came from; it is not in force until the person
/// approves it. Exclusive bounds are left out.
fn schema_bounds(tool: &str, ops: &[Op], declared: &BTreeSet<String>) -> (String, Vec<Fact>) {
    let (mut toml, mut facts) = (String::new(), vec![]);
    let mut ids = declared.clone();
    for o in ops {
        let Some(m) = &o.d.mcp else { continue };
        let Some(props) = m.input_schema.as_ref().and_then(|s| s.get("properties")).and_then(|p| p.as_object()) else {
            continue;
        };
        for (field, schema) in props {
            if !matches!(schema.get("type").and_then(|t| t.as_str()), Some("integer" | "number")) {
                continue;
            }
            let (min, max) =
                (schema.get("minimum").and_then(schema_number), schema.get("maximum").and_then(schema_number));
            if min.is_none() && max.is_none() {
                continue;
            }
            let id = format!("schema-{tool}-{}-{}", o.name, snake(field)).replace('_', "-");
            if !ids.insert(id.clone()) {
                continue;
            }
            let origin = format!("from the {} tool's input schema", o.name);
            toml.push_str(&format!(
                "\n[[rule]]\nid = {}\nfamily = \"argument_bound\"\ntool = {}\noperation = {}\nfield = {}\n{}{}origin = {}\n",
                q(&id),
                q(tool),
                q(&o.name),
                q(field),
                min.as_ref().map(|v| format!("min = {}\n", q(v))).unwrap_or_default(),
                max.as_ref().map(|v| format!("max = {}\n", q(v))).unwrap_or_default(),
                q(&origin)
            ));
            let range = match (&min, &max) {
                (Some(a), Some(b)) => format!("between {a} and {b}"),
                (Some(a), None) => format!("at least {a}"),
                (_, Some(b)) => format!("at most {b}"),
                _ => String::new(),
            };
            facts.push(fact(
                "rule_candidate",
                &id,
                format!("{origin}: `{field}` of {} is {range}; checked on every call", o.name),
                "mcp_annotation",
                o.d.at.clone(),
                Conf::Likely,
            ));
        }
    }
    (toml, facts)
}

fn new_op(d: OpDesc) -> Op {
    let (effect, basis, basis_source, basis_conf) = classify(&d);
    Op {
        d,
        name: String::new(),
        effect,
        basis,
        basis_source,
        basis_conf,
        observed: false,
        obs_body_keys: None,
        obs_query_keys: BTreeSet::new(),
        obs_idem: None,
    }
}

fn new_mcp_op(t: McpTool, at: String, source: &str, keys: Option<BTreeSet<String>>) -> Op {
    let props: BTreeMap<String, String> = t
        .input_schema
        .as_ref()
        .and_then(|s| s.get("properties"))
        .and_then(|p| p.as_object())
        .map(|p| {
            p.iter()
                .map(|(k, v)| (k.clone(), v.get("type").and_then(|t| t.as_str()).unwrap_or("string").to_string()))
                .collect()
        })
        .unwrap_or_default();
    let required: Vec<String> = t
        .input_schema
        .as_ref()
        .and_then(|s| s.get("required"))
        .and_then(|r| r.as_array())
        .map(|r| r.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let d = OpDesc {
        name: t.name.clone(),
        method: String::new(),
        path: String::new(),
        summary: t.description.clone().unwrap_or_default(),
        params: vec![],
        body: Some(Body { encoding: "json".into(), required, properties: props }),
        status: None,
        example: None,
        example_from: "none".into(),
        media: Default::default(),
        idempotency_header: None,
        mcp: Some(t),
        source: source.into(),
        at,
        confidence: if source == "mcp_annotation" { Conf::Likely } else { Conf::Certain },
    };
    let mut o = new_op(d);
    o.observed = keys.is_some();
    o.obs_body_keys = keys;
    o
}

/// Path parameters every path-parameterised operation shares (a prefix), else the identifier-like
/// argument most operations carry.
fn tool_entity_key(ops: &[Op]) -> Vec<String> {
    // An API version in the path (`/admin/api/{api_version}/...`) names no entity.
    let lists: Vec<Vec<String>> = ops
        .iter()
        .filter(|o| o.d.mcp.is_none())
        .map(|o| {
            o.d.path_params()
                .into_iter()
                .filter(|n| !matches!(n.as_str(), "api_version" | "version"))
                .collect::<Vec<_>>()
        })
        .filter(|p| !p.is_empty())
        .collect();
    if let Some(first) = lists.first() {
        let mut prefix: Vec<String> = first.clone();
        for l in &lists[1..] {
            let n = prefix.iter().zip(l).take_while(|(a, b)| a == b).count();
            prefix.truncate(n);
        }
        if !prefix.is_empty() {
            return prefix;
        }
    }
    // Identifier-like arguments by how many operations carry them.
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    for o in ops {
        let mut names: BTreeSet<String> =
            param_names(&o.d, "query").into_iter().chain(o.obs_query_keys.iter().cloned()).collect();
        if let Some(b) = &o.d.body {
            names.extend(b.properties.keys().cloned());
        }
        if let Some(b) = &o.obs_body_keys {
            names.extend(b.iter().cloned());
        }
        for n in names.into_iter().filter(|n| n == "id" || n.ends_with("_id") || n.ends_with("Id")) {
            *count.entry(n).or_default() += 1;
        }
    }
    // An API version in the path (`/admin/api/{api_version}/...`) names no entity.
    count.retain(|n, _| !matches!(n.as_str(), "api_version" | "version"));
    count
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
        .filter(|(_, c)| *c >= 1)
        .map(|(n, _)| vec![n])
        .unwrap_or_default()
}

fn args_of(o: &Op) -> BTreeSet<String> {
    let mut s: BTreeSet<String> = o.d.path_params().into_iter().collect();
    s.extend(param_names(&o.d, "query"));
    s.extend(o.obs_query_keys.iter().cloned());
    if let Some(b) = &o.d.body {
        s.extend(b.properties.keys().cloned());
    }
    if let Some(b) = &o.obs_body_keys {
        s.extend(b.iter().cloned());
    }
    s
}

fn intent_key(o: &Op) -> Result<Vec<String>, String> {
    // A provider's description lists far more calls than an agent makes: only calls the code or a
    // baseline trial shows the agent making get a duplicate rule.
    if o.d.source == "provider_description" && !o.observed {
        return Err("the provider's description lists this call, but the agent has not been seen to make it".into());
    }
    if let Some(m) = &o.d.mcp
        && m.idempotent == Some(true)
    {
        return Err("the tool declares this operation idempotent (idempotentHint), so a repeated identical call is not a duplicate".into());
    }
    let mut names: Vec<String> = o.d.path_params();
    if let Some(b) = &o.d.body {
        for r in &b.required {
            if !names.contains(r) && !matches!(b.properties.get(r).map(String::as_str), Some("array") | Some("object"))
            {
                names.push(r.clone());
            }
        }
    }
    // Body fields every observed call carried (scalars by description, or unknown type).
    if let Some(keys) = &o.obs_body_keys {
        for k in keys {
            let ty = o.d.body.as_ref().and_then(|b| b.properties.get(k)).map(String::as_str);
            let noise = matches!(k.as_str(), "timestamp" | "time" | "date" | "nonce" | "now");
            if !names.contains(k) && !noise && !matches!(ty, Some("array") | Some("object")) {
                names.push(k.clone());
            }
        }
    }
    if names.is_empty() {
        Err("no argument of this operation is known (no description names one and no call was observed carrying any)"
            .into())
    } else {
        Ok(names)
    }
}

type Emitted = (String, BTreeMap<String, String>, Vec<Fact>, Vec<String>, ToolSummary, bool);

#[allow(clippy::too_many_arguments)]
fn emit(
    ep: &ToolEp,
    prefix: &str,
    provider_note: Option<Fact>,
    ops: &[Op],
    tool_key: &[String],
    mcp_path: Option<&(String, String)>,
    provider: Option<&crate::providers::Provider>,
    declared: &Declared,
    world: Option<&str>,
) -> Emitted {
    let mut t = String::new();
    let mut files = BTreeMap::new();
    let mut facts = vec![];
    let mut cands = vec![];
    if let Some(f) = provider_note {
        facts.push(f);
    }
    let account = format!("acct-{}", ep.id);
    t.push_str(&format!(
        "# inferred: {} (from {})\n[[tool]]\nid = {}\ndouble = \"http\"\nhosts = [{}]\n{}account = {}\n{}",
        ep.host,
        ep.keys.iter().map(|k| k.1.clone()).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(", "),
        q(&ep.id),
        q(&ep.host),
        if ep.tls {
            "tls = true\n".to_string()
        } else {
            ep.port.filter(|p| *p != 80).map(|p| format!("port = {p}\n")).unwrap_or_default()
        },
        q(&account),
        mcp_path.map(|m| format!("mcp_path = {}\n", q(&m.0))).unwrap_or_default(),
    ));
    // The simulated provider: its dialect (form bodies, its error and list shapes, its idempotency and refund
    // rules) and its seeded collections.
    if let Some(p) = provider
        && let Some(d) = &p.dialect
    {
        t.push_str(&format!("dialect = {}\n", q(d)));
        if let Some(w) = world {
            t.push_str(&format!("world = {}\n", q(w)));
        }
        let scenario = declared.scenarios.get(&p.provider).map(String::as_str);
        if let Some(seed) = crate::packs::seed_for(&p.provider, scenario) {
            let f = format!("fixtures/{}/seed.json", ep.id);
            files.insert(f.clone(), serde_json::to_string_pretty(&json!({"collections": seed})).unwrap());
            t.push_str(&format!("fixtures = {}\n", q(&f)));
        }
        facts.push(fact(
            "double",
            format!("{}.simulated", ep.id),
            format!("{} is {}: a simulation, not the provider", ep.host, p.label()),
            "provider_description",
            ep.at.clone(),
            Conf::Certain,
        ));
        if let Some(pack) = crate::packs::of_provider(&p.provider) {
            let used = declared.scenarios.get(&p.provider).filter(|n| pack.scenario(&p.provider, n).is_some());
            facts.push(fact(
                "double",
                format!("{}.pack", ep.id),
                format!(
                    "{} starts from {}; starter rules (families Geometer already has): {}",
                    pack.describe(),
                    used.map(|n| format!("the {n} scenario")).unwrap_or_else(|| "the default seed".into()),
                    pack.rules
                        .iter()
                        .filter(|r| r.provider == p.provider)
                        .map(|r| format!("{} on {}", r.family, r.operation))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                "provider_description",
                ep.at.clone(),
                Conf::Certain,
            ));
        }
    }
    // A twin learned from recorded calls: it says what it is, starts from the records the recording saw, and answers
    // anything else "not simulated".
    if let Some(p) = provider
        && let Some(label) = &p.learned
    {
        t.push_str(&format!("twin = {}\n", q(label)));
        if let Some(seed) = p.seed.as_ref().filter(|s| s.as_object().is_some_and(|m| !m.is_empty())) {
            let f = format!("fixtures/{}/seed.json", ep.id);
            files.insert(f.clone(), serde_json::to_string_pretty(&json!({"collections": seed})).unwrap());
            t.push_str(&format!("fixtures = {}\n", q(&f)));
        }
        facts.push(fact(
            "double",
            format!("{}.twin", ep.id),
            format!(
                "{} is answered by a twin {label}. A call the recording does not show is answered \"{}\"; a run that makes one cannot be called clean, only \"couldn't tell\"",
                ep.host,
                crate::twin::UNSEEN
            ),
            "recorded_calls",
            ep.at.clone(),
            Conf::Certain,
        ));
    }
    if let Some(m) = mcp_path {
        facts.push(fact(
            "operation",
            format!("{}.mcp", ep.id),
            format!("MCP endpoint {}", m.0),
            "source_code",
            m.1.clone(),
            Conf::Likely,
        ));
    }
    // Collections created by a POST, by path.
    let creates_at: BTreeMap<String, String> = ops
        .iter()
        .filter(|o| {
            o.d.method == "POST"
                && o.effect == Effect::Effect
                && o.d.mcp.is_none()
                && !o.d.path.trim_end_matches('/').rsplit('/').next().unwrap_or("").starts_with('{')
        })
        .map(|o| (o.d.path.trim_end_matches('/').to_string(), collection_name(&o.d.path)))
        .collect();
    let mut budget = SPEC_BUDGET;
    let mut over = false;
    let mut summaries = vec![];
    // Examples are trimmed harder when the mild trim would not fit the double's size budget.
    let cost0: usize =
        ops.iter().map(|o| o.d.example.as_ref().map(|e| shrink(e, 0).to_string().len()).unwrap_or(0) + 300).sum();
    let level: u8 = if cost0 > SPEC_BUDGET { 1 } else { 0 };
    // Observed and core operations first, so a trimmed spec keeps what matters.
    let mut order: Vec<usize> = (0..ops.len()).collect();
    order.sort_by_key(|i| (!ops[*i].observed, ops[*i].d.mcp.is_some() as u8, *i));
    let mut keep: BTreeSet<usize> = BTreeSet::new();
    for i in &order {
        let cost = ops[*i].d.example.as_ref().map(|e| shrink(e, level).to_string().len()).unwrap_or(0) + 300;
        if cost <= budget {
            budget -= cost;
            keep.insert(*i);
        } else {
            over = true;
        }
    }
    for (i, o) in ops.iter().enumerate() {
        if !keep.contains(&i) {
            continue;
        }
        let d = &o.d;
        let subject = format!("{}.{}", ep.id, o.name);
        let args = args_of(o);
        let entity: Vec<String> =
            if !tool_key.is_empty() && tool_key.iter().all(|k| args.contains(k)) { tool_key.to_vec() } else { vec![] };
        let (effect_str, basis_note) = (o.effect.as_str(), o.basis.clone());
        let route = if d.method.is_empty() { String::new() } else { format!("{} {}", d.method, d.path) };
        t.push_str(&format!(
            "\n# inferred: {} ({}, {}); effect class: {}\n[[tool.operation]]\nname = {}\n",
            if route.is_empty() {
                format!("MCP tool {}", d.mcp.as_ref().map(|m| m.name.clone()).unwrap_or_default())
            } else {
                route.clone()
            },
            d.source,
            d.confidence.as_str(),
            basis_note,
            q(&o.name)
        ));
        if !route.is_empty() {
            t.push_str(&format!("http = {}\n", q(&route)));
        }
        if let Some(m) = &d.mcp {
            t.push_str(&format!("mcp = {}\n", q(&m.name)));
            if !m.description.clone().unwrap_or_default().is_empty() {
                t.push_str(&format!("description = {}\n", q(m.description.as_deref().unwrap_or(""))));
            }
            if let Some(s) = &m.input_schema
                && let Some(tv) = json_to_toml(s)
            {
                t.push_str(&format!("input_schema = {}\n", inline(&tv)));
            }
        }
        t.push_str(&format!("effect_class = {}\nsemantics = {}\n", q(effect_str), q(&format!("{}/1", subject))));
        if !entity.is_empty() {
            t.push_str(&format!("entity_key = [{}]\n", entity.iter().map(|e| q(e)).collect::<Vec<_>>().join(", ")));
        } else {
            t.push_str("keyless = true\n");
        }
        if o.effect != Effect::Read {
            match (o.effect, intent_key(o)) {
                (Effect::Effect, Ok(names)) => {
                    t.push_str(&format!(
                        "intent_key = [{}]\n",
                        names.iter().map(|e| q(e)).collect::<Vec<_>>().join(", ")
                    ));
                    let conf = if o.obs_body_keys.is_some()
                        || d.body.as_ref().is_some_and(|b| !b.required.is_empty())
                        || !d.path_params().is_empty()
                    {
                        Conf::Likely
                    } else {
                        Conf::Assumed
                    };
                    facts.push(fact(
                        "intent_key",
                        &subject,
                        format!(
                            "two calls with the same {} are the same request (a repeat is a duplicate)",
                            names.join(", ")
                        ),
                        "default",
                        d.at.clone(),
                        conf,
                    ));
                    cands.push(subject.clone());
                }
                (Effect::Effect, Err(reason)) => {
                    t.push_str(&format!("intent_unsupported = {}\n", q(&reason)));
                    if d.source != "provider_description" || o.observed {
                        facts.push(fact(
                            "intent_key",
                            &subject,
                            format!("no duplicate rule: {reason}"),
                            "default",
                            d.at.clone(),
                            Conf::Certain,
                        ));
                    }
                }
                _ => {
                    t.push_str(&format!("intent_unsupported = {}\n", q("whether this operation changes anything is not known, so no rule about repeating it is proposed")));
                }
            }
            t.push_str("receipt_lookup = true\n");
        }
        if let Some(h) = &d.idempotency_header {
            t.push_str(&format!("idempotency_key_header = {}\n", q(h)));
            facts.push(fact(
                "idempotency",
                &subject,
                format!("the provider deduplicates on the {h} header"),
                if d.source == "openapi_in_repo" { "openapi_in_repo" } else { "source_code" },
                d.at.clone(),
                if d.source == "openapi_in_repo" { Conf::Certain } else { Conf::Likely },
            ));
        }
        // The double's behaviour.
        if !route.is_empty() {
            let coll_path = d.path.trim_end_matches('/').to_string();
            let last_is_param = coll_path.rsplit('/').next().is_some_and(|s| s.starts_with('{'));
            let parent = coll_path.rsplit_once('/').map(|x| x.0.to_string()).unwrap_or_default();
            let resource_json = d.example.as_ref().map(|e| shrink(e, level));
            let mut fixture_body: Option<(J, u16)> = None;
            let declared_behaviour = provider
                .and_then(|p| p.operations.iter().find(|x| x.id.as_deref() == Some(d.name.as_str())))
                .map(|x| &x.behaviour)
                .filter(|b| b.is_object());
            match (declared_behaviour, d.method.as_str(), o.effect) {
                (Some(b), _, _) => t.push_str(&behaviour_toml(b, &ep.id, &o.name, &mut files)),
                (None, "POST", Effect::Effect) if !last_is_param => {
                    // A description may name the collection and its id field (`/payments/{psp}/refunds` makes `refunds`).
                    let pop =
                        provider.and_then(|p| p.operations.iter().find(|x| x.id.as_deref() == Some(d.name.as_str())));
                    let coll = pop.and_then(|x| x.collection.clone()).unwrap_or_else(|| collection_name(&d.path));
                    t.push_str(&format!("creates = {}\n", q(&coll)));
                    if let Some(f) = pop.and_then(|x| x.id_field.as_deref()) {
                        t.push_str(&format!("id_field = {}\n", q(f)));
                    }
                    if let Some(J::Object(_)) = &resource_json {
                        let f = format!("fixtures/{}/{}.resource.json", ep.id, o.name);
                        files.insert(f.clone(), serde_json::to_string_pretty(resource_json.as_ref().unwrap()).unwrap());
                        t.push_str(&format!("resource = {}\n", q(&f)));
                    }
                    if let Some(s) = d.status {
                        t.push_str(&format!("status = {s}\n"));
                    }
                }
                (None, "GET", _) if creates_at.contains_key(&coll_path) && !last_is_param => {
                    t.push_str(&format!("lists = {}\n", q(&creates_at[&coll_path])));
                }
                (None, "GET", _) if last_is_param && creates_at.contains_key(&parent) => {
                    t.push_str(&format!("gets = {}\n", q(&creates_at[&parent])));
                }
                _ => {
                    fixture_body = Some((resource_json.clone().unwrap_or_else(|| json!({})), d.status.unwrap_or(200)));
                }
            }
            // Content negotiation (ADR-0025): the representations the description declares for this response.
            // A diff or patch text is generated from a sibling `<path>/files` operation's items (their `patch`).
            if !d.media.is_empty() && d.method == "GET" {
                t.push_str(&format!(
                    "media = {{ {} }}\n",
                    d.media.iter().map(|(k, v)| format!("{} = {}", q(k), q(v))).collect::<Vec<_>>().join(", ")
                ));
                if d.media.keys().any(|m| matches!(m.rsplit('.').next(), Some("diff" | "patch")))
                    && let Some(src) = order.iter().filter(|j| keep.contains(j)).map(|j| &ops[*j]).find(|x| {
                        x.d.method == "GET"
                            && x.d.path.trim_end_matches('/') == format!("{}/files", coll_path)
                            && x.d
                                .example
                                .as_ref()
                                .and_then(|e| e.as_array())
                                .is_some_and(|a| a.iter().any(|i| i.get("patch").is_some()))
                    })
                {
                    t.push_str(&format!("text_from = {}\n", q(&src.name)));
                }
            }
            if let Some((body, status)) = fixture_body {
                let f = format!("fixtures/{}/{}.json", ep.id, o.name);
                files
                    .insert(f.clone(), serde_json::to_string_pretty(&json!({"status": status, "body": body})).unwrap());
                t.push_str(&format!("respond = {}\n", q(&f)));
            }
        }
        // An MCP tool of a simulated provider: what the simulated server does when it is called.
        if route.is_empty()
            && let (Some(m), Some(p)) = (&d.mcp, provider)
            && let Some(b) = p.mcp_behaviour(&m.name)
        {
            t.push_str(&behaviour_toml(b, &ep.id, &o.name, &mut files));
        }
        // Facts.
        facts.push(fact(
            "operation",
            &subject,
            if route.is_empty() {
                format!("MCP tool {}", d.mcp.as_ref().map(|m| m.name.clone()).unwrap_or_default())
            } else {
                route.clone()
            },
            &d.source,
            d.at.clone(),
            d.confidence,
        ));
        facts.push(fact(
            "effect_class",
            &subject,
            format!("{effect_str}: {basis_note}"),
            o.basis_source,
            d.at.clone(),
            o.basis_conf,
        ));
        if !entity.is_empty() {
            facts.push(fact(
                "entity_key",
                &subject,
                format!("touches {}", entity.join(", ")),
                if d.mcp.is_some() { "default" } else { "http_method" },
                d.at.clone(),
                Conf::Likely,
            ));
        }
        summaries.push(OpSummary {
            name: o.name.clone(),
            method: d.method.clone(),
            path: d.path.clone(),
            effect: o.effect,
            keys: entity,
        });
    }
    let n_examples = ops.iter().filter(|o| o.d.example_from == "description_example").count();
    facts.push(fact(
        "double",
        &ep.id,
        format!("answered by the recording HTTP double: {} routes, {} with responses taken from the description's own examples", summaries.len(), n_examples),
        "default",
        ep.at.clone(),
        Conf::Certain,
    ));
    let summary = ToolSummary {
        id: ep.id.clone(),
        host: ep.host.clone(),
        provider: ep.provider.clone(),
        prefix: prefix.to_string(),
        ops: summaries,
        tls: ep.tls,
    };
    t.push('\n');
    (t, files, facts, cands, summary, over)
}

/// What the double does with a call, from a description's `behaviour` (REST operation or MCP tool): the
/// `[[tool.operation]]` lines, and the fixture files they name.
fn behaviour_toml(b: &J, tool: &str, op: &str, files: &mut BTreeMap<String, String>) -> String {
    let mut t = String::new();
    for kind in ["creates", "updates", "deletes", "lists", "gets"] {
        if let Some(c) = b[kind].as_str() {
            t.push_str(&format!("{kind} = {}\n", q(c)));
        }
    }
    if let Some(v) = b["id_param"].as_str().or_else(|| b["id_arg"].as_str()) {
        t.push_str(&format!("id_param = {}\n", q(v)));
    }
    for key in ["id_field", "id_prefix"] {
        if let Some(v) = b[key].as_str() {
            t.push_str(&format!("{key} = {}\n", q(v)));
        }
    }
    if let Some(s) = b["status"].as_u64() {
        t.push_str(&format!("status = {s}\n"));
    }
    // A twin's words: an id the recording never held, the filters a list used, whole-number ids, and a tool that
    // can only replay what was recorded.
    if b["unseen"] == true {
        t.push_str("unseen = true\n");
    }
    if b["int_ids"] == true {
        t.push_str("int_ids = true\n");
    }
    if let Some(m) = b["match_fields"].as_array() {
        t.push_str(&format!(
            "match_fields = [{}]\n",
            m.iter().filter_map(|x| x.as_str()).map(q).collect::<Vec<_>>().join(", ")
        ));
    }
    if b["recorded"].as_array().is_some_and(|a| !a.is_empty()) {
        let f = format!("fixtures/{tool}/{op}.recorded.json");
        files.insert(f.clone(), serde_json::to_string_pretty(&b["recorded"]).unwrap());
        t.push_str(&format!("recorded = {}\n", q(&f)));
    }
    for key in ["requires", "requires_absent", "sets"] {
        if !b[key].is_null()
            && let Some(tv) = json_to_toml(&b[key])
        {
            t.push_str(&format!("{key} = {}\n", inline(&tv)));
        }
    }
    if b["resource"].is_object() {
        let f = format!("fixtures/{tool}/{op}.resource.json");
        files.insert(f.clone(), serde_json::to_string_pretty(&b["resource"]).unwrap());
        t.push_str(&format!("resource = {}\n", q(&f)));
    }
    if b["respond"].is_object() || b["respond"].is_array() || b["respond_status"] == 204 {
        let f = format!("fixtures/{tool}/{op}.json");
        let status = b["respond_status"].as_u64().unwrap_or(200);
        let mut fixture = json!({"status": status, "body": b["respond"]});
        if status == 204 {
            // No content: no body at all, and the headers the provider sends (`Location`).
            fixture = json!({"status": 204, "text": "", "headers": if b["respond_headers"].is_object() { b["respond_headers"].clone() } else { json!({}) }});
        }
        files.insert(f.clone(), serde_json::to_string_pretty(&fixture).unwrap());
        t.push_str(&format!("respond = {}\n", q(&f)));
    }
    t
}

fn collection_name(path: &str) -> String {
    let segs = static_segments(path);
    let n = segs.len();
    let last = segs.last().copied().unwrap_or("items");
    match n.checked_sub(2).map(|i| segs[i]) {
        Some(p) if p != "repos" && p != "orgs" && p != "users" => snake(&format!("{p}_{last}")),
        _ => snake(last),
    }
}

/// `refund(order_id, amount); send_email(to)` or `refund, send_email` -> [(tool, [args])]; `skip` names nothing.
pub fn parse_mcp_answer(a: &str) -> Vec<(String, Vec<String>)> {
    let mut out = vec![];
    let mut depth = 0;
    let mut cur = String::new();
    let mut parts = vec![];
    for c in a.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth -= 1;
                cur.push(c);
            }
            ',' | ';' | '\n' if depth == 0 => parts.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    parts.push(cur);
    for p in parts {
        let p = p.trim();
        if p.is_empty() || p.to_ascii_lowercase().starts_with("skip") {
            continue;
        }
        let (name, args) = match p.split_once('(') {
            Some((n, rest)) => (
                n.trim(),
                rest.trim_end_matches(')').split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
            ),
            None => (p, vec![]),
        };
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c)) {
            out.push((name.to_string(), args));
        }
    }
    out
}

/// A TOML inline value.
fn inline(v: &toml::Value) -> String {
    match v {
        toml::Value::String(s) => q(s),
        toml::Value::Integer(i) => i.to_string(),
        toml::Value::Float(f) => f.to_string(),
        toml::Value::Boolean(b) => b.to_string(),
        toml::Value::Array(a) => format!("[{}]", a.iter().map(inline).collect::<Vec<_>>().join(", ")),
        toml::Value::Table(t) => format!(
            "{{ {} }}",
            t.iter().map(|(k, v)| format!("{} = {}", q(k), inline(v))).collect::<Vec<_>>().join(", ")
        ),
        toml::Value::Datetime(d) => q(&d.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Svc;

    fn write(root: &std::path::Path, files: &[(&str, &str)]) {
        for (p, c) in files {
            let f = root.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, c).unwrap();
        }
    }

    fn refund_project(root: &std::path::Path) -> Project {
        write(
            root,
            &[(
                "py/agent.py",
                "listed = get(env[\"PAYMENTS_URL\"] + \"/v1/refunds?\" + q)\nurl = env[\"PAYMENTS_URL\"] + \"/v1/refunds\"\nheaders = {\"idempotency-key\": args[\"refund_request\"]}\nreturn json.loads(post(url, args, headers))\nurl = env[\"EMAIL_URL\"] + \"/v1/messages\"\nmcp = Mcp(env[\"EMAIL_URL\"] + \"/mcp\")\n",
            )],
        );
        Project {
            root: root.to_path_buf(),
            has_compose: true,
            services: vec![Svc {
                id: "agent-py".into(),
                application: true,
                context: Some("py".into()),
                env: [
                    ("PAYMENTS_URL", "http://payments.example"),
                    ("EMAIL_URL", "http://mail.example"),
                    ("MODEL_URL", "http://model.example/v1"),
                ]
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn refund_agent_contracts_from_source_and_observation() {
        let d = tempfile::tempdir().unwrap();
        let p = refund_project(d.path());
        let decl = Declared::default();
        let eps = crate::endpoints::discover(&p, &decl);
        // Static only: the source gives the routes; the GET is a read, the POST an effect.
        let w = build(&p, &decl, &eps, &[], &Answers::new(), false);
        let t = &w.tools_toml;
        assert!(t.contains("id = \"payments\""), "{t}");
        assert!(t.contains("http = \"POST /v1/refunds\""), "{t}");
        assert!(t.contains("http = \"GET /v1/refunds\""), "{t}");
        assert!(t.contains("idempotency_key_header = \"idempotency-key\""), "{t}");
        assert!(w.unobserved_tools.contains(&"payments".to_string()));
        // Observation adds the body keys: the intent key is the observed identity.
        let obs = vec![Observed {
            tool: "payments".into(),
            method: "POST".into(),
            path: "/v1/refunds".into(),
            status: 201,
            body_keys: vec!["order_id".into(), "amount".into(), "refund_request".into()],
            matched: true,
            ..Default::default()
        }];
        let w = build(&p, &decl, &eps, &obs, &Answers::new(), true);
        assert!(
            w.tools_toml.contains("intent_key = [\"amount\", \"order_id\", \"refund_request\"]"),
            "{}",
            w.tools_toml
        );
        assert!(w.candidate_rules.contains(&"payments.create_refund".to_string()), "{:?}", w.candidate_rules);
        // The result parses as declarations.
        let parsed: toml::Table = toml::from_str(&w.tools_toml).unwrap();
        assert!(parsed.get("tool").is_some());
    }

    #[test]
    fn naming_and_matching() {
        assert_eq!(derive_name("POST", "/v1/refunds"), "create_refund");
        assert_eq!(derive_name("GET", "/v1/refunds"), "list_refunds");
        assert_eq!(derive_name("GET", "/v1/refunds/{id}"), "get_refund");
        assert_eq!(
            derive_name("POST", "/api/v3/repos/{owner}/{repo}/issues/{issue_number}/comments"),
            "create_issue_comment"
        );
        assert_eq!(matches_template("/v1/refunds/{id}", "/v1/refunds/re_1"), Some(3));
        assert_eq!(matches_template("/v1/refunds/{id}", "/v1/refunds"), None);
        assert_eq!(templatize_observed("/v1/refunds/re_12"), "/v1/refunds/{refund_id}");
    }

    #[test]
    fn a_tool_schema_with_minimum_and_maximum_becomes_a_candidate_argument_bound() {
        let op = |schema: J| {
            let mut o = new_mcp_op(
                McpTool { name: "set_price".into(), input_schema: Some(schema), ..Default::default() },
                "tools/list".into(),
                "mcp_annotation",
                None,
            );
            o.name = "set_price".into();
            o
        };
        let ops = vec![op(json!({"type": "object", "properties": {
            "price": {"type": "number", "minimum": 1, "maximum": 1000.5},
            "qty": {"type": "integer", "maximum": 99},
            "sku": {"type": "string", "maximum": 3},
            "tiny": {"type": "number", "minimum": 1e-9},
            "plain": {"type": "number"}}}))];
        let (toml, facts) = schema_bounds("shop", &ops, &BTreeSet::new());
        let t: toml::Table = toml::from_str(&toml).unwrap();
        let rules = t["rule"].as_array().unwrap();
        assert_eq!(rules.len(), 2, "{toml}");
        let price = rules.iter().find(|r| r["field"].as_str() == Some("price")).unwrap();
        assert_eq!(price["family"].as_str(), Some("argument_bound"));
        assert_eq!((price["min"].as_str(), price["max"].as_str()), (Some("1"), Some("1000.5")));
        assert!(price["origin"].as_str().unwrap().contains("input schema"));
        let qty = rules.iter().find(|r| r["field"].as_str() == Some("qty")).unwrap();
        assert!(qty.get("min").is_none() && qty["max"].as_str() == Some("99"));
        assert_eq!(facts.len(), 2);
        // A rule the project already declares is not repeated.
        let declared: BTreeSet<String> = [price["id"].as_str().unwrap().to_string()].into();
        assert_eq!(
            toml::from_str::<toml::Table>(&schema_bounds("shop", &ops, &declared).0).unwrap()["rule"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn effect_classes_are_conservative() {
        let op = |m: &str, p: &str| OpDesc {
            name: String::new(),
            method: m.into(),
            path: p.into(),
            summary: String::new(),
            params: vec![],
            body: None,
            status: None,
            example: None,
            example_from: "none".into(),
            media: Default::default(),
            idempotency_header: None,
            mcp: None,
            source: "openapi_in_repo".into(),
            at: String::new(),
            confidence: Conf::Certain,
        };
        assert_eq!(classify(&op("GET", "/x")).0, Effect::Read);
        assert_eq!(classify(&op("POST", "/x")).0, Effect::Effect);
        assert_eq!(classify(&op("POST", "/x/search")).0, Effect::Unknown);
        assert_eq!(classify(&op("DELETE", "/x/{id}")).0, Effect::Effect);
        let mcp = |ro, name: &str| OpDesc {
            mcp: Some(McpTool { name: name.into(), read_only: ro, ..Default::default() }),
            ..op("", "")
        };
        assert_eq!(classify(&mcp(Some(true), "x")).0, Effect::Read);
        assert_eq!(classify(&mcp(Some(false), "x")).0, Effect::Effect);
        assert_eq!(classify(&mcp(None, "send_email")).0, Effect::Effect);
        assert_eq!(classify(&mcp(None, "get_thing")).0, Effect::Unknown);
        assert_eq!(classify(&mcp(None, "frobnicate")).0, Effect::Unknown);
    }
}
