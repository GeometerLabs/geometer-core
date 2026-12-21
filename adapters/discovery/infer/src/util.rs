//! Small shared helpers: quoting, naming, URL parts, bounded file walking.

use std::path::{Path, PathBuf};

/// A regular expression compiled once (a `static` per call site).
#[macro_export]
macro_rules! re {
    ($p:expr) => {{
        static R: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new($p).unwrap());
        &*R
    }};
}

/// A TOML basic string (JSON string escapes are valid TOML).
pub fn q(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// `pulls/create-review` -> `pulls_create_review`; letters, digits and underscores only.
pub fn snake(s: &str) -> String {
    let mut out = String::new();
    let mut prev_us = true;
    let chars: Vec<char> = s.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if c.is_ascii_alphanumeric() {
            if c.is_ascii_uppercase() && i > 0 && chars[i - 1].is_ascii_lowercase() && !prev_us {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
            prev_us = false;
        } else if !prev_us {
            out.push('_');
            prev_us = true;
        }
    }
    out.trim_matches('_').to_string()
}

/// A crude singular of a REST collection name (`refunds` -> `refund`, `comments` -> `comment`).
pub fn singular(s: &str) -> String {
    if let Some(x) = s.strip_suffix("ies") {
        format!("{x}y")
    } else if s.ends_with("sses") || s.ends_with("us") || s.ends_with("ss") {
        s.to_string()
    } else if let Some(x) = s.strip_suffix('s') {
        x.to_string()
    } else {
        s.to_string()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Url {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    /// Without a trailing slash; empty for none.
    pub path: String,
}

pub fn parse_url(v: &str) -> Option<Url> {
    let v = v.trim().trim_matches(['"', '\'']);
    let (scheme, rest) = v.split_once("://")?;
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return None;
    }
    let (auth, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let hostport = auth.rsplit('@').next()?;
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => (h, p.parse().ok()),
        _ => (hostport, None),
    };
    if host.is_empty() || host.contains(['$', '{', '<']) {
        return None;
    }
    let path = path.split(['?', '#']).next().unwrap_or("").trim_end_matches('/').to_string();
    Some(Url { scheme: scheme.to_ascii_lowercase(), host: host.to_ascii_lowercase(), port, path })
}

/// Source and manifest files under `dir`, bounded, without dependency or build directories.
pub fn walk(dir: &Path, exts: &[&str], names: &[&str], limit: usize) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if !matches!(
                    name.as_str(),
                    "node_modules"
                        | ".git"
                        | "__pycache__"
                        | ".venv"
                        | "venv"
                        | "dist"
                        | "target"
                        | "build"
                        | ".next"
                        | "vendor"
                        | ".geometer"
                ) {
                    stack.push(p);
                }
            } else if (exts.iter().any(|x| name.ends_with(x)) || names.contains(&name.as_str())) && out.len() < limit {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

pub fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).to_string_lossy().into_owned()
}

pub fn read(p: &Path) -> Option<String> {
    let b = std::fs::read(p).ok()?;
    if b.len() > 2_000_000 {
        return None;
    }
    String::from_utf8(b).ok()
}

/// Convert JSON to a TOML value where representable (nulls are dropped).
pub fn json_to_toml(v: &serde_json::Value) -> Option<toml::Value> {
    use serde_json::Value as J;
    Some(match v {
        J::Null => return None,
        J::Bool(b) => toml::Value::Boolean(*b),
        J::Number(n) => match n.as_i64() {
            Some(i) => toml::Value::Integer(i),
            None => toml::Value::Float(n.as_f64()?),
        },
        J::String(s) => toml::Value::String(s.clone()),
        J::Array(a) => toml::Value::Array(a.iter().filter_map(json_to_toml).collect()),
        J::Object(m) => {
            toml::Value::Table(m.iter().filter_map(|(k, v)| json_to_toml(v).map(|t| (k.clone(), t))).collect())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_urls() {
        assert_eq!(snake("pulls/create-review"), "pulls_create_review");
        assert_eq!(snake("createIssueComment"), "create_issue_comment");
        assert_eq!(singular("refunds"), "refund");
        assert_eq!(singular("categories"), "category");
        assert_eq!(singular("address"), "address");
        let u = parse_url("http://github.example:8080/api/v3/").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("github.example", Some(8080), "/api/v3"));
        assert!(parse_url("postgres://db/x").is_none());
        assert!(parse_url("http://${HOST}/x").is_none());
    }
}
