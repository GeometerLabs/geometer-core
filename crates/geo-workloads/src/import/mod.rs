//! Importers: each reads one kind of source and returns workload recipes
//! (workflows) with the facts they rest on and the gaps that stop them.
//! Developer inputs Geometer cannot infer (which service serves an API,
//! valid fixture values, test credentials, how an asynchronous
//! acknowledgment completes) come from `.geometer/workloads.toml`.

pub mod conversation;
pub mod openapi;
pub mod routes;
pub mod tasks;
pub mod tests;

use crate::*;
use serde::Deserialize;

pub const CONFIG: &str = ".geometer/workloads.toml";

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// API services: which planned service answers which schema or routes.
    #[serde(default)]
    pub api: Vec<ApiDecl>,
    /// Values of the valid fixture state, by slot/parameter name.
    #[serde(default)]
    pub fixtures: BTreeMap<String, toml::Value>,
    /// Test principals and the credential each presents.
    #[serde(default)]
    pub principal: Vec<PrincipalDecl>,
    /// How asynchronous acknowledgments complete.
    #[serde(default)]
    pub completion: Vec<CompletionDecl>,
    /// Supplied agent conversations (JSON files).
    #[serde(default)]
    pub conversation: Vec<ConversationDecl>,
    /// How the application carries the node id to its stores, if it does.
    #[serde(default)]
    pub carrier: Option<CarrierDecl>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct ApiDecl {
    pub service: String,
    /// Port the service listens on inside its network.
    pub port: u16,
    /// OpenAPI document (JSON or YAML), relative to the project root.
    #[serde(default)]
    pub schema: Option<String>,
    /// Source directory to analyze for routes when there is no schema.
    #[serde(default)]
    pub source: Option<String>,
    /// Ignore the schema even if present (the "no schema" variant).
    #[serde(default)]
    pub routes_only: bool,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct PrincipalDecl {
    pub id: String,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub tenant: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Security scheme name this credential satisfies (OpenAPI) or `bearer`.
    #[serde(default)]
    pub scheme: Option<String>,
    /// Header carrying the credential (Authorization, Cookie, X-Api-Key, ...).
    pub header: String,
    /// Credential value: a test token, never a production secret.
    pub value: String,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct CompletionDecl {
    /// The acknowledging operation (`<service>:<METHOD> <path>`).
    pub operation: String,
    /// The observation that settles it (e.g. `insert:shipments`).
    pub op: String,
    #[serde(default = "sql")]
    pub boundary: String,
    /// Observation value -> node input path (`param` = any statement parameter).
    #[serde(default)]
    pub r#match: BTreeMap<String, String>,
    #[serde(default = "within")]
    pub within_ms: u64,
}

fn sql() -> String {
    "sql".into()
}
fn within() -> u64 {
    10_000
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct ConversationDecl {
    pub file: String,
    /// The agent service and how to run it (as in tasks.toml).
    pub agent: String,
    pub run: String,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct CarrierDecl {
    /// Request header the application propagates to its stores as a
    /// `/*geo:action=<id>*/` comment (sqlcommenter-style instrumentation).
    pub header: String,
}

pub fn parse_config(text: &str) -> Result<Config> {
    toml::from_str(text).context("parsing .geometer/workloads.toml")
}

pub fn toml_value(v: &toml::Value) -> Value {
    match v {
        toml::Value::String(s) => Value::str(s),
        toml::Value::Integer(n) => Value::int(*n as i128),
        toml::Value::Float(f) => Value::Dec(f.to_string()),
        toml::Value::Boolean(b) => Value::Bool(*b),
        toml::Value::Array(a) => Value::List(a.iter().map(toml_value).collect()),
        toml::Value::Table(t) => Value::Map(t.iter().map(|(k, v)| (k.clone(), toml_value(v))).collect()),
        toml::Value::Datetime(d) => Value::str(d.to_string()),
    }
}

impl Config {
    pub fn fixture(&self, name: &str) -> Option<Value> {
        self.fixtures.get(name).map(toml_value)
    }

    /// The actor for a principal, with the authority the executor presents.
    pub fn actor(&self, p: &PrincipalDecl) -> Actor {
        crate::actor(
            &p.id,
            Some(PrincipalContext {
                workload: Id::new(format!("workload-{}", p.id)).unwrap(),
                delegated_user: p.user.as_ref().and_then(|u| Id::new(u.clone()).ok()),
                tenant: p.tenant.as_ref().and_then(|t| Id::new(t.clone()).ok()),
                issuer: Some("fixture".into()),
                scopes: p.scopes.clone(),
                // The executor presents a declared fixture credential; the
                // application, not the workload, authenticates it.
                authentication: Authentication::WrapperVerified,
            }),
        )
    }

    pub fn completion_for(&self, operation: &str) -> Option<&CompletionDecl> {
        self.completion.iter().find(|c| c.operation == operation)
    }
}

/// A completion from its declaration, with match values bound to the node's
/// own inputs (so a completion only matches this node's entity).
pub fn completion(c: &CompletionDecl, n: &ActionNode) -> Completion {
    let boundary = Boundary::parse(&c.boundary).unwrap_or(Boundary::Sql);
    Completion {
        op: OperationRef { boundary, name: c.op.clone() },
        matches: c
            .r#match
            .iter()
            .filter_map(|(k, input)| n.inputs.get(input).map(|b| (k.clone(), b.clone())))
            .collect(),
        within_ms: c.within_ms,
    }
}

/// Singular resource name from a collection segment (`orders` -> `order`).
pub fn singular(seg: &str) -> String {
    let s = seg.trim_matches(|c: char| !c.is_ascii_alphanumeric()).to_ascii_lowercase();
    // Nouns whose singular ends in "ie" (movies -> movie, not "movy"), and ones that do not change.
    const IE: &[&str] = &[
        "movie", "cookie", "zombie", "rookie", "calorie", "selfie", "freebie", "genie", "goalie", "pie", "tie", "lie",
        "brownie", "smoothie", "prairie", "sortie", "auntie", "hoodie", "indie", "newbie", "techie", "veggie",
    ];
    if s == "series" || s == "species" {
        s
    } else if let Some(w) = IE.iter().find(|w| s.strip_suffix('s') == Some(**w)) {
        w.to_string()
    } else if let Some(x) = s.strip_suffix("ies") {
        format!("{x}y")
    } else if s.ends_with("ss") || s.ends_with("us") {
        s
    } else if s.ends_with("sses") || s.ends_with("xes") {
        s[..s.len() - 2].to_string()
    } else if let Some(x) = s.strip_suffix('s') {
        x.to_string()
    } else {
        s
    }
}

/// The entity kind a path parameter names: `order_id`/`orderId` -> order;
/// `id` -> the collection segment before it; anything else is not an entity.
pub fn param_entity(path: &str, param: &str) -> Option<String> {
    if let Some(x) = param.strip_suffix("_id").or_else(|| param.strip_suffix("Id")).filter(|x| !x.is_empty()) {
        return Some(x.to_ascii_lowercase());
    }
    if param.eq_ignore_ascii_case("id") {
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let i = segs.iter().position(|s| s.contains(param))?;
        return (i > 0).then(|| singular(segs[i - 1]));
    }
    None
}

/// Run-time values of credential slots (`cred/<principal>` for a header,
/// `cred/<principal>/<cookie>` for each cookie). They are resolved when a
/// workload runs and never stored in a recipe.
pub fn credentials(cfg: &Config) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for p in &cfg.principal {
        if p.header.eq_ignore_ascii_case("cookie") {
            for (k, v) in p.value.split(';').filter_map(|c| c.split_once('=')) {
                out.insert(format!("cred/{}/{}", p.id, k.trim()), Value::str(v.trim()));
            }
        } else {
            out.insert(format!("cred/{}", p.id), Value::str(&p.value));
        }
    }
    out
}

#[cfg(test)]
mod singular_tests {
    use super::singular;

    #[test]
    fn singular_nouns_from_path_segments() {
        for (plural, one) in [
            ("movies", "movie"),
            ("cookies", "cookie"),
            ("categories", "category"),
            ("bookings", "booking"),
            ("addresses", "address"),
            ("boxes", "box"),
            ("status", "status"),
            ("series", "series"),
            ("{userId}", "userid"),
        ] {
            assert_eq!(singular(plural), one, "{plural}");
        }
    }
}
