//! API descriptions: the operation model shared by every source, and a reader
//! for OpenAPI 3 / Swagger 2 documents found in the repository.

use crate::Conf;
use crate::util::{parse_url, rel, walk};
use serde::{Deserialize, Serialize};
use serde_json::Value as J;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    #[serde(rename = "in")]
    pub loc: String,
    #[serde(default)]
    pub required: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Body {
    #[serde(default)]
    pub encoding: String,
    #[serde(default)]
    pub required: Vec<String>,
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
}

/// MCP tool annotations (`readOnlyHint`, `destructiveHint`, `idempotentHint`), as read from a description.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct McpTool {
    pub name: String,
    pub read_only: Option<bool>,
    pub destructive: Option<bool>,
    pub idempotent: Option<bool>,
    pub input_schema: Option<J>,
    pub description: Option<String>,
}

/// One operation of an API, whatever described it.
#[derive(Clone, Debug, PartialEq)]
pub struct OpDesc {
    /// The description's operation id (may be empty: a name is then derived from method and path).
    pub name: String,
    /// Empty for an MCP-only operation.
    pub method: String,
    pub path: String,
    pub summary: String,
    pub params: Vec<Param>,
    pub body: Option<Body>,
    pub status: Option<u16>,
    pub example: Option<J>,
    /// `description_example`, `schema_synthesized`, `none`.
    pub example_from: String,
    /// Representations of the success response the description declares or names (media type -> `json` or
    /// `text`), when more than the JSON one.
    pub media: BTreeMap<String, String>,
    /// Header a description declares for provider idempotency.
    pub idempotency_header: Option<String>,
    pub mcp: Option<McpTool>,
    pub source: String,
    pub at: String,
    pub confidence: Conf,
}

impl OpDesc {
    pub fn path_params(&self) -> Vec<String> {
        let mut v = vec![];
        for seg in self.path.split('/') {
            if let Some(n) = seg.strip_prefix('{').and_then(|s| s.split('}').next()) {
                v.push(n.to_string());
            }
        }
        v
    }
}

pub struct Spec {
    pub at: String,
    pub servers: Vec<String>,
    pub title: String,
    pub ops: Vec<OpDesc>,
}

fn deref<'a>(doc: &'a J, mut n: &'a J) -> &'a J {
    for _ in 0..16 {
        match n.get("$ref").and_then(|r| r.as_str()) {
            Some(r) if r.starts_with("#/") => {
                let mut cur = doc;
                for part in r[2..].split('/') {
                    match cur.get(part.replace("~1", "/").replace("~0", "~")) {
                        Some(x) => cur = x,
                        None => return n,
                    }
                }
                n = cur;
            }
            _ => return n,
        }
    }
    n
}

/// An example value for a schema: its own example/default/enum, else built from its types.
pub fn example_of(doc: &J, schema: &J, depth: usize, required_only: bool) -> J {
    let s = deref(doc, schema);
    if depth > 6 {
        return J::Null;
    }
    for k in ["example", "default", "const"] {
        if let Some(v) = s.get(k).filter(|v| !v.is_null()) {
            return v.clone();
        }
    }
    if let Some(v) = s.get("enum").and_then(|e| e.as_array()).and_then(|e| e.first()) {
        return v.clone();
    }
    if let Some(all) = s.get("allOf").and_then(|a| a.as_array()) {
        let mut out = serde_json::Map::new();
        for x in all {
            if let J::Object(m) = example_of(doc, x, depth + 1, required_only) {
                out.extend(m);
            }
        }
        return J::Object(out);
    }
    for k in ["oneOf", "anyOf"] {
        if let Some(x) = s.get(k).and_then(|a| a.as_array()).and_then(|a| a.first()) {
            return example_of(doc, x, depth + 1, required_only);
        }
    }
    let ty = match s.get("type") {
        Some(J::String(t)) => t.as_str(),
        Some(J::Array(a)) => a.iter().filter_map(|x| x.as_str()).find(|t| *t != "null").unwrap_or("null"),
        _ if s.get("properties").is_some() => "object",
        _ => "",
    };
    match ty {
        "object" => {
            let req: Vec<&str> = s
                .get("required")
                .and_then(|r| r.as_array())
                .map(|r| r.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            let mut out = serde_json::Map::new();
            for (k, v) in s.get("properties").and_then(|p| p.as_object()).into_iter().flatten() {
                if required_only && !req.contains(&k.as_str()) {
                    continue;
                }
                out.insert(k.clone(), example_of(doc, v, depth + 1, required_only));
            }
            J::Object(out)
        }
        "array" => {
            let item = example_of(doc, s.get("items").unwrap_or(&J::Null), depth + 1, required_only);
            if item.is_null() { J::Array(vec![]) } else { J::Array(vec![item]) }
        }
        "string" => J::String(match s.get("format").and_then(|f| f.as_str()) {
            Some("date-time") => "2024-01-01T00:00:00Z".into(),
            Some("date") => "2024-01-01".into(),
            Some("uri") | Some("url") => "http://example.test/".into(),
            Some("email") => "user@example.test".into(),
            _ => "string".into(),
        }),
        "integer" => J::from(1),
        "number" => J::from(1.0),
        "boolean" => J::Bool(false),
        _ => J::Null,
    }
}

fn prop_type(doc: &J, s: &J) -> String {
    let d = deref(doc, s);
    match d.get("type") {
        Some(J::String(t)) => t.clone(),
        Some(J::Array(a)) => a.iter().filter_map(|x| x.as_str()).find(|t| *t != "null").unwrap_or("object").to_string(),
        _ => "object".into(),
    }
}

/// Parse a document; None when it is not an OpenAPI/Swagger description.
pub fn parse(text: &str, at: &str) -> Option<Spec> {
    let doc: J = serde_json::from_str(text).ok().or_else(|| serde_yaml_ng::from_str::<J>(text).ok())?;
    if doc.get("openapi").is_none() && doc.get("swagger").is_none() {
        return None;
    }
    let paths = doc.get("paths")?.as_object()?;
    let mut servers: Vec<String> = doc
        .get("servers")
        .and_then(|s| s.as_array())
        .into_iter()
        .flatten()
        .filter_map(|s| s.get("url").and_then(|u| u.as_str()).map(String::from))
        .collect();
    if let Some(h) = doc.get("host").and_then(|h| h.as_str()) {
        let scheme = doc
            .get("schemes")
            .and_then(|s| s.as_array())
            .and_then(|s| s.first())
            .and_then(|s| s.as_str())
            .unwrap_or("http");
        servers.push(format!("{scheme}://{h}{}", doc.get("basePath").and_then(|b| b.as_str()).unwrap_or("")));
    }
    let mut ops = vec![];
    for (path, item) in paths {
        let common = item.get("parameters").and_then(|p| p.as_array()).cloned().unwrap_or_default();
        for m in ["get", "post", "put", "patch", "delete"] {
            let Some(op) = item.get(m) else { continue };
            let mut params = vec![];
            let mut idem = None;
            let mut body = None;
            for p in common.iter().chain(op.get("parameters").and_then(|p| p.as_array()).into_iter().flatten()) {
                let p = deref(&doc, p);
                let (Some(name), Some(loc)) =
                    (p.get("name").and_then(|n| n.as_str()), p.get("in").and_then(|n| n.as_str()))
                else {
                    continue;
                };
                match loc {
                    "path" | "query" => params.push(Param {
                        name: name.into(),
                        loc: loc.into(),
                        required: p.get("required").and_then(|r| r.as_bool()).unwrap_or(false) || loc == "path",
                    }),
                    "header" if name.to_ascii_lowercase().contains("idempotency") => idem = Some(name.to_string()),
                    "body" => {
                        // Swagger 2 body parameter.
                        if let Some(s) = p.get("schema") {
                            let d = deref(&doc, s);
                            body = Some(Body {
                                encoding: "json".into(),
                                required: d
                                    .get("required")
                                    .and_then(|r| r.as_array())
                                    .map(|r| r.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                                    .unwrap_or_default(),
                                properties: d
                                    .get("properties")
                                    .and_then(|p| p.as_object())
                                    .map(|p| p.iter().map(|(k, v)| (k.clone(), prop_type(&doc, v))).collect())
                                    .unwrap_or_default(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            if let Some(rb) = op.get("requestBody").map(|r| deref(&doc, r)) {
                let content = rb.get("content").and_then(|c| c.as_object());
                let media = content.and_then(|c| c.get("application/json").or_else(|| c.values().next()));
                let enc = match content {
                    Some(c) if c.contains_key("application/json") => "json",
                    Some(c) if c.contains_key("application/x-www-form-urlencoded") => "form",
                    Some(_) => "other",
                    None => "json",
                };
                if let Some(s) = media.and_then(|m| m.get("schema")) {
                    let d = deref(&doc, s);
                    body = Some(Body {
                        encoding: enc.into(),
                        required: d
                            .get("required")
                            .and_then(|r| r.as_array())
                            .map(|r| r.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                            .unwrap_or_default(),
                        properties: d
                            .get("properties")
                            .and_then(|p| p.as_object())
                            .map(|p| p.iter().map(|(k, v)| (k.clone(), prop_type(&doc, v))).collect())
                            .unwrap_or_default(),
                    });
                }
            }
            let (mut status, mut example, mut how) = (None, None, "none".to_string());
            if let Some(rs) = op.get("responses").and_then(|r| r.as_object()) {
                let mut keys: Vec<&String> = rs.keys().filter(|k| k.starts_with('2')).collect();
                keys.sort();
                if let Some(k) = keys.first() {
                    status = k.parse().ok();
                    let r = deref(&doc, &rs[*k]);
                    let media = r
                        .get("content")
                        .and_then(|c| c.as_object())
                        .and_then(|c| c.get("application/json").or_else(|| c.values().next()));
                    let sw2 = r.get("examples").and_then(|e| e.get("application/json"));
                    if let Some(m) = media {
                        if let Some(v) = m.get("example") {
                            (example, how) = (Some(v.clone()), "description_example".into());
                        } else if let Some(v) = m
                            .get("examples")
                            .and_then(|e| e.as_object())
                            .and_then(|e| e.values().next())
                            .map(|e| deref(&doc, e))
                            .and_then(|e| e.get("value"))
                        {
                            (example, how) = (Some(v.clone()), "description_example".into());
                        } else if let Some(s) = m.get("schema") {
                            (example, how) = (Some(example_of(&doc, s, 0, true)), "schema_synthesized".into());
                        }
                    } else if let Some(v) = sw2 {
                        (example, how) = (Some(v.clone()), "description_example".into());
                    } else if let Some(s) = r.get("schema") {
                        (example, how) = (Some(example_of(&doc, s, 0, true)), "schema_synthesized".into());
                    }
                }
            }
            ops.push(OpDesc {
                name: op.get("operationId").and_then(|o| o.as_str()).unwrap_or("").to_string(),
                method: m.to_ascii_uppercase(),
                path: path.clone(),
                summary: op.get("summary").and_then(|s| s.as_str()).unwrap_or("").to_string(),
                params,
                body,
                status,
                example,
                example_from: how,
                media: Default::default(),
                idempotency_header: idem,
                mcp: None,
                source: "openapi_in_repo".into(),
                at: at.into(),
                confidence: Conf::Certain,
            });
        }
    }
    Some(Spec {
        at: at.into(),
        servers,
        title: doc.get("info").and_then(|i| i.get("title")).and_then(|t| t.as_str()).unwrap_or("").into(),
        ops,
    })
}

/// OpenAPI/Swagger documents in the project (by name, then confirmed by content).
pub fn find(root: &Path) -> Vec<Spec> {
    let mut out = vec![];
    for f in walk(root, &[".json", ".yaml", ".yml"], &[], 4000) {
        let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
        if !(name.contains("openapi")
            || name.contains("swagger")
            || name.starts_with("api.")
            || name.contains("api-spec")
            || name.contains("apispec"))
        {
            continue;
        }
        let Ok(md) = std::fs::metadata(&f) else { continue };
        if md.len() > 6_000_000 {
            continue;
        }
        if let Some(t) = crate::util::read(&f)
            && let Some(s) = parse(&t, &rel(root, &f))
        {
            out.push(s);
        }
    }
    out
}

/// Whether a spec's `servers` name this host (or a relative URL, which names the service that serves it).
pub fn serves_host(spec: &Spec, host: &str) -> bool {
    spec.servers.iter().any(|s| parse_url(s).is_some_and(|u| u.host == host))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r##"
openapi: 3.0.0
info: {title: Payments}
servers: [{url: "http://payments.example/v1"}]
paths:
  /refunds:
    post:
      operationId: createRefund
      parameters:
        - {name: Idempotency-Key, in: header}
      requestBody:
        content:
          application/json:
            schema: {$ref: "#/components/schemas/RefundIn"}
      responses:
        "201":
          content:
            application/json:
              schema: {$ref: "#/components/schemas/Refund"}
  /refunds/{refund_id}:
    get:
      parameters: [{name: refund_id, in: path, required: true}]
      responses:
        "200":
          content:
            application/json:
              example: {id: re_1}
components:
  schemas:
    RefundIn:
      type: object
      required: [order_id]
      properties: {order_id: {type: string}, amount: {type: integer}}
    Refund:
      type: object
      required: [id]
      properties: {id: {type: string}, status: {type: string, enum: [succeeded]}}
"##;

    #[test]
    fn reads_operations_keys_and_idempotency() {
        let s = parse(DOC, "openapi.yaml").unwrap();
        assert!(serves_host(&s, "payments.example"));
        let p = s.ops.iter().find(|o| o.method == "POST").unwrap();
        assert_eq!(p.idempotency_header.as_deref(), Some("Idempotency-Key"));
        assert_eq!(p.body.as_ref().unwrap().required, ["order_id"]);
        assert_eq!(p.status, Some(201));
        assert_eq!(p.example.as_ref().unwrap()["id"], "string");
        let g = s.ops.iter().find(|o| o.method == "GET").unwrap();
        assert_eq!(g.path_params(), ["refund_id"]);
        assert_eq!(g.example.as_ref().unwrap()["id"], "re_1");
        assert!(parse("just: yaml", "x.yaml").is_none());
    }
}
