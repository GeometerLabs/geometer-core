//! Service recipes (architecture §6.1): Geometer-owned semantics for a
//! service type (readiness, state projection, targeted reset, connection
//! hints). The recipe files live in `recipes/services/` and are embedded so
//! an installed `geo` needs no source checkout.

use serde::Deserialize;
use std::collections::BTreeMap;

const SOURCES: &[(&str, &str)] = &[
    ("postgres", include_str!("../../../recipes/services/postgres.toml")),
    ("mysql", include_str!("../../../recipes/services/mysql.toml")),
    ("redis", include_str!("../../../recipes/services/redis.toml")),
    ("rabbitmq", include_str!("../../../recipes/services/rabbitmq.toml")),
    ("wiremock", include_str!("../../../recipes/services/wiremock.toml")),
];

/// The embedded recipe sources as (id, toml text): the release bundle
/// manifest (R13) records and verifies their digests.
pub fn embedded_sources() -> &'static [(&'static str, &'static str)] {
    SOURCES
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    pub id: String,
    pub title: String,
    pub images: Vec<String>,
    pub default_version: String,
    pub image_template: String,
    pub license: String,
    pub port: u16,
    /// Protocol gateway kind that can observe this service ("pg").
    #[serde(default)]
    pub gateway: Option<String>,
    /// Observer script listing primary/unique keys as `table|kind|cols`.
    #[serde(default)]
    pub keys: Option<String>,
    /// Observer script printing `db<TAB>table<TAB>json-rows` for the tables in `$GEO_TABLES`.
    #[serde(default)]
    pub rows: Option<String>,
    #[serde(default)]
    pub default_env: BTreeMap<String, String>,
    /// User that readiness/projection/reset commands run as (default: the image default).
    #[serde(default)]
    pub exec_user: Option<String>,
    pub ready: String,
    pub projection: String,
    pub digest: String,
    #[serde(default)]
    pub targeted: Option<String>,
    #[serde(default)]
    pub snapshot: Option<String>,
    #[serde(default)]
    pub restore: Option<String>,
    pub url: String,
    #[serde(default)]
    pub env_hints: Vec<String>,
    #[serde(default)]
    pub url_schemes: Vec<String>,
    #[serde(default)]
    pub libraries: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub limitations: Vec<String>,
}

pub fn all() -> Vec<Recipe> {
    SOURCES.iter().map(|(n, s)| toml::from_str(s).unwrap_or_else(|e| panic!("recipe {n}: {e}"))).collect()
}

pub fn get(id: &str) -> Option<Recipe> {
    all().into_iter().find(|r| r.id == id)
}

/// Split an image reference into (repository, tag). Digests (`@sha256:`)
/// are kept in the tag position.
pub fn split_image(image: &str) -> (String, String) {
    if let Some((repo, d)) = image.split_once('@') {
        return (repo.to_string(), format!("@{d}"));
    }
    match image.rsplit_once(':') {
        Some((repo, tag)) if !tag.contains('/') => (repo.to_string(), tag.to_string()),
        _ => (image.to_string(), String::new()),
    }
}

/// The recipe that owns this image repository, matched on the repository
/// name only (never on ports or service names).
pub fn match_image(image: &str) -> Option<Recipe> {
    let (repo, _) = split_image(image);
    let repo = repo.trim_start_matches("docker.io/");
    all().into_iter().find(|r| r.images.iter().any(|i| i == repo))
}

/// Version text from a tag: "15-alpine" -> "15", "8.4.2" -> "8.4.2", "" or
/// "latest" -> None (unpinned by the project).
pub fn version_of(tag: &str) -> Option<String> {
    if tag.is_empty() || tag == "latest" || tag.starts_with('@') {
        return None;
    }
    let v: String = tag.split('-').next().unwrap_or(tag).to_string();
    v.chars().next().filter(|c| c.is_ascii_digit()).map(|_| v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipes_parse_and_match_by_repository_only() {
        assert_eq!(all().len(), SOURCES.len());
        assert_eq!(match_image("postgres:15-alpine").unwrap().id, "postgres");
        assert_eq!(match_image("docker.io/library/postgres").unwrap().id, "postgres");
        assert_eq!(match_image("valkey/valkey:8").unwrap().id, "redis");
        assert!(match_image("nginx:alpine").is_none());
        assert!(match_image("mongo:7").is_none());
        assert_eq!(version_of("15-alpine").as_deref(), Some("15"));
        assert_eq!(version_of("alpine"), None);
        assert_eq!(version_of("latest"), None);
        assert_eq!(split_image("localhost:5000/x/y:1.2"), ("localhost:5000/x/y".into(), "1.2".into()));
    }
}
