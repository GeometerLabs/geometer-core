//! Pinned public API descriptions of well-known providers, shipped with
//! Geometer (see `descriptions/*.json`, produced by
//! `tools/vendor_api_descriptions.py`; each carries its provenance and license).

use crate::openapi::{Body, OpDesc, Param};
use crate::{Conf, Fact, fact};
use serde::Deserialize;
use serde_json::Value as J;
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Debug, Deserialize)]
pub struct Provenance {
    pub source: String,
    pub commit: String,
    pub file: String,
    pub license: String,
    pub source_sha256: String,
    pub description_version: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct POp {
    pub id: Option<String>,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub params: Vec<Param>,
    pub body: Option<Body>,
    pub status: Option<u16>,
    pub example: Option<J>,
    #[serde(default)]
    pub example_from: String,
    #[serde(default)]
    pub media: BTreeMap<String, String>,
    #[serde(default)]
    pub media_described: BTreeMap<String, String>,
    /// The header the provider documents for idempotent POSTs.
    #[serde(default)]
    pub idempotency_header: Option<String>,
    /// The collection a creating operation makes, when the path does not say it (`refunds` for
    /// `/payments/{psp}/refunds`), and the field that holds the new resource's id.
    #[serde(default)]
    pub collection: Option<String>,
    #[serde(default)]
    pub id_field: Option<String>,
    /// What the simulated provider does with this call, when the path and method do not say it, in the words of an
    /// MCP tool's `behaviour` (`creates`, `updates`, `deletes`, `lists`, `gets`, `id_param`, `id_field`, `match_fields`,
    /// `requires`, `requires_absent`, `status`, `resource`, `respond`, `id_prefix`). Packs and twins (ADR-0053 M4, M5) use it.
    #[serde(default)]
    pub behaviour: J,
}

/// One tool of a provider's hosted MCP server, with what the simulated server does when it is called
/// (`behaviour`: `creates`/`lists` a collection, or `respond` with a fixed body).
#[derive(Debug, Deserialize)]
pub struct PTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub read_only: Option<bool>,
    pub destructive: Option<bool>,
    pub input_schema: J,
    #[serde(default)]
    pub behaviour: J,
}

#[derive(Debug, Deserialize)]
pub struct Hook {
    pub event: String,
    pub action: Option<String>,
    pub payload: J,
}

#[derive(Debug, Deserialize)]
pub struct Provider {
    pub provider: String,
    pub hosts: Vec<String>,
    pub web_hosts: Vec<String>,
    pub base_paths: Vec<String>,
    pub env_hints: Vec<String>,
    pub url_rewrites: Vec<[String; 2]>,
    pub provenance: Provenance,
    pub operations: Vec<POp>,
    #[serde(default)]
    pub webhooks: BTreeMap<String, Hook>,
    /// Hosts of the provider that serve MCP tools (at the root path) instead of the REST operations.
    #[serde(default)]
    pub mcp_hosts: Vec<String>,
    /// The dialect of the recording double that imitates this provider (`stripe`).
    #[serde(default)]
    pub dialect: Option<String>,
    #[serde(default)]
    pub mcp_tools: Vec<PTool>,
    /// Seeded collections of the simulated provider.
    #[serde(default)]
    pub seed: Option<J>,
    /// A twin's label ("learned from N recorded calls on <date>"), which replaces "modelled on <provider>'s public docs".
    #[serde(default)]
    pub learned: Option<String>,
    /// The provider's name as written ("NetSuite"); absent: the id with a capital.
    #[serde(default)]
    pub display: Option<String>,
    /// Where the MCP tool catalogue comes from, in words (absent: the provider's own source).
    #[serde(default)]
    pub mcp_source: Option<String>,
}

/// Twins learned from recordings (`geo mcp twin`): leaked once, for the life of the process, and found like the
/// compiled-in descriptions.
static TWINS: std::sync::RwLock<Vec<&'static Provider>> = std::sync::RwLock::new(Vec::new());

/// Make a learned provider findable by [`by_id`]. A provider of the same id is replaced.
pub fn register(p: Provider) -> &'static Provider {
    let p: &'static Provider = Box::leak(Box::new(p));
    let mut w = TWINS.write().unwrap_or_else(|e| e.into_inner());
    w.retain(|x| x.provider != p.provider);
    w.push(p);
    p
}

static ALL: OnceLock<Vec<Provider>> = OnceLock::new();

pub fn all() -> &'static [Provider] {
    ALL.get_or_init(|| {
        [
            include_str!("../descriptions/github.json"),
            include_str!("../descriptions/stripe.json"),
            include_str!("../descriptions/adyen.json"),
        ]
        .iter()
        .filter_map(|t| serde_json::from_str::<Provider>(t).ok())
        .collect()
    })
}

pub fn by_id(id: &str) -> Option<&'static Provider> {
    all()
        .iter()
        .find(|p| p.provider == id)
        .or_else(|| TWINS.read().unwrap_or_else(|e| e.into_inner()).iter().find(|p| p.provider == id).copied())
}

/// A host of the provider; `*.example.com` stands for every subdomain (a shop, a tenant, an account).
fn host_is(pattern: &str, host: &str) -> bool {
    match pattern.strip_prefix("*.") {
        Some(suffix) => host.ends_with(&format!(".{suffix}")),
        None => pattern == host,
    }
}

/// A provider a tool endpoint belongs to: its canonical host, or a variable named for it.
pub fn detect<'a>(host: &str, keys: impl IntoIterator<Item = &'a str>, _base_path: &str) -> Option<&'static Provider> {
    let keys: Vec<String> = keys.into_iter().map(|k| k.to_ascii_uppercase()).collect();
    all().iter().find(|p| {
        p.hosts.iter().any(|h| host_is(h, host))
            || keys.iter().any(|k| p.env_hints.iter().any(|h| k.contains(h.as_str())))
    })
}

impl Provider {
    /// How every answer of the simulated provider says what it is.
    pub fn label(&self) -> String {
        if let Some(l) = &self.learned {
            return l.clone();
        }
        let mut c = self.provider.chars();
        let name: String = self
            .display
            .clone()
            .unwrap_or_else(|| c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default());
        format!("simulated, modelled on {name}'s public docs")
    }

    /// True for a host of this provider that serves MCP tools.
    pub fn is_mcp_host(&self, host: &str) -> bool {
        self.mcp_hosts.iter().any(|h| h == host)
    }

    /// The tools of the provider's hosted MCP server as tool descriptions.
    pub fn mcp_catalogue(&self) -> Vec<crate::openapi::McpTool> {
        self.mcp_tools
            .iter()
            .map(|t| crate::openapi::McpTool {
                name: t.name.clone(),
                read_only: t.read_only,
                destructive: t.destructive,
                idempotent: None,
                input_schema: Some(t.input_schema.clone()),
                description: Some(t.description.clone()),
            })
            .collect()
    }

    /// What the simulated server does when it is called: `creates`, `lists` or `respond`.
    pub fn mcp_behaviour(&self, tool: &str) -> Option<&J> {
        self.mcp_tools.iter().find(|t| t.name == tool).map(|t| &t.behaviour).filter(|b| b.is_object())
    }

    /// The public web host that goes with an API host: `github.com` for `api.github.com`; an enterprise
    /// host serves both.
    pub fn web_host_for(&self, host: &str) -> String {
        if self.hosts.iter().any(|h| host_is(h, host)) {
            self.web_hosts.first().cloned().unwrap_or_else(|| host.to_string())
        } else {
            host.to_string()
        }
    }

    /// The path prefix clients use on this host: the URL's own base path, else the provider's
    /// convention for a non-canonical (enterprise) host.
    pub fn prefix(&self, host: &str, url_base_path: &str) -> String {
        if !url_base_path.is_empty() {
            url_base_path.to_string()
        } else if self.hosts.iter().any(|h| host_is(h, host)) {
            String::new()
        } else {
            self.base_paths.first().cloned().unwrap_or_default()
        }
    }

    /// Absolute URLs of the description's examples rewritten to the tool world's base URLs.
    pub fn rewrite(&self, v: &J, api_base: &str, web_base: &str) -> J {
        match v {
            J::String(s) => {
                let mut s = s.clone();
                for [from, to] in &self.url_rewrites {
                    let to = to.replace("{api_base}", api_base).replace("{web_base}", web_base);
                    s = s.replace(from.as_str(), &to);
                }
                J::String(s)
            }
            J::Array(a) => J::Array(a.iter().map(|x| self.rewrite(x, api_base, web_base)).collect()),
            J::Object(m) => {
                J::Object(m.iter().map(|(k, x)| (k.clone(), self.rewrite(x, api_base, web_base))).collect())
            }
            other => other.clone(),
        }
    }

    /// The description's operations as [`OpDesc`]s under `prefix`.
    pub fn ops(&self, prefix: &str, api_base: &str, web_base: &str) -> Vec<OpDesc> {
        let at = format!("{}@{}", self.provenance.file, &self.provenance.commit[..12]);
        self.operations
            .iter()
            .map(|o| OpDesc {
                name: o.id.clone().unwrap_or_default(),
                method: o.method.clone(),
                path: format!("{prefix}{}", o.path),
                summary: o.summary.clone(),
                params: o.params.clone(),
                body: o.body.clone(),
                status: o.status,
                example: o.example.as_ref().map(|e| self.rewrite(e, api_base, web_base)),
                example_from: o.example_from.clone(),
                media: o.media.iter().chain(o.media_described.iter()).map(|(k, v)| (k.clone(), v.clone())).collect(),
                idempotency_header: o.idempotency_header.clone(),
                mcp: None,
                source: if self.learned.is_some() { "recorded_calls" } else { "provider_description" }.into(),
                at: at.clone(),
                confidence: Conf::Likely,
            })
            .collect()
    }

    pub fn provenance_fact(&self, tool: &str) -> Fact {
        if let Some(label) = &self.learned {
            return fact(
                "tool",
                tool,
                format!(
                    "answered by a twin {label}: its routes, tools and starting records are what the recording showed, kept in your Geometer home and not in this project"
                ),
                "recorded_calls",
                self.provenance.file.clone(),
                Conf::Certain,
            );
        }
        fact(
            "tool",
            tool,
            format!(
                "operations, response examples and webhook payloads come from {} description {} ({} license), commit {}",
                self.provider,
                self.provenance.description_version.clone().unwrap_or_default(),
                self.provenance.license,
                &self.provenance.commit[..12]
            ),
            "provider_description",
            format!("{} {}", self.provenance.source, self.provenance.file),
            Conf::Certain,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_description_is_recognised_and_rewritten() {
        let p = detect("github.example", ["GITHUB__BASE_URL"], "/api/v3").expect("github");
        assert_eq!(p.provider, "github");
        assert_eq!(p.prefix("github.example", ""), "/api/v3");
        assert_eq!(p.prefix("api.github.com", ""), "");
        let ops = p.ops("/api/v3", "http://github.example/api/v3", "http://github.example");
        let get = ops
            .iter()
            .find(|o| o.method == "GET" && o.path == "/api/v3/repos/{owner}/{repo}/pulls/{pull_number}")
            .unwrap();
        let s = get.example.as_ref().unwrap().to_string();
        assert!(s.contains("http://github.example/api/v3/repos/octocat/Hello-World/pulls/1347"), "{s}");
        assert!(!s.contains("https://api.github.com"));
        assert!(detect("example.org", ["FOO_URL"], "").is_none());
    }
}
