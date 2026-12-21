//! Calls found in an agent's source: for each variable that names a tool
//! endpoint, the path literals built on it (`env["PAYMENTS_URL"] + "/v1/refunds"`,
//! `` `${env.PAYMENTS_URL}/v1/refunds?${q}` ``, `f"{BASE}/refunds"`), the HTTP
//! method the nearby client call implies, an MCP endpoint path, an
//! idempotency header the code sends, and MCP tool annotations declared in
//! the repository. This is textual evidence, so everything it yields is at
//! most `likely` (`assumed` when the method is inferred from a nearby call
//! rather than the same line); observed traffic corrects it.

use crate::Conf;
use crate::openapi::{McpTool, OpDesc};
use crate::util::{read, rel, walk};
use regex::Regex;
use std::collections::BTreeSet;
use std::path::Path;

const CODE: &[&str] = &[".py", ".js", ".mjs", ".cjs", ".ts", ".tsx", ".mts"];

#[derive(Debug, Default)]
pub struct Scanned {
    pub ops: Vec<OpDesc>,
    /// MCP endpoint path and where it was found.
    pub mcp_path: Option<(String, String)>,
    /// Idempotency header the code sends, and where.
    pub idempotency: Option<(String, String)>,
}

/// Normalise a path literal: `${id}`, `{id}`, `:id`, `%s` segments become `{param}`.
pub fn templatize(p: &str) -> String {
    let p = p.split(['?', '#']).next().unwrap_or("");
    let segs: Vec<String> = p
        .split('/')
        .map(|s| {
            if let Some(n) = s.strip_prefix("${").and_then(|x| x.strip_suffix('}')) {
                format!("{{{}}}", crate::util::snake(n.rsplit('.').next().unwrap_or(n)))
            } else if s.starts_with('{') && s.ends_with('}') && s.len() > 2 {
                format!("{{{}}}", crate::util::snake(&s[1..s.len() - 1]))
            } else if let Some(n) =
                s.strip_prefix(':').filter(|n| !n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || c == '_'))
            {
                format!("{{{}}}", crate::util::snake(n))
            } else if s == "%s" || s == "%d" {
                "{id}".to_string()
            } else {
                s.to_string()
            }
        })
        .collect();
    let out = segs.join("/");
    if out.len() > 1 { out.trim_end_matches('/').to_string() } else { out }
}

fn verb_on(line: &str) -> Option<&'static str> {
    // `get(`, `.post(`, `requests.put(`, `fetch(` (GET unless method given), `method: "POST"`.
    let m = crate::re!(r#"(?i)method['"]?\s*[:=]\s*['"`]?(get|post|put|patch|delete)\b"#);
    if let Some(c) = m.captures(line) {
        return Some(VERBS.iter().find(|v| v.eq_ignore_ascii_case(&c[1])).unwrap());
    }
    let v = crate::re!(r"(?i)(?:^|[^A-Za-z0-9])(?:[A-Za-z_]+\.)?(get|post|put|patch|delete)[A-Za-z_]*\s*\(");
    if let Some(c) = v.captures(line) {
        return Some(VERBS.iter().find(|x| x.eq_ignore_ascii_case(&c[1])).unwrap());
    }
    let x = crate::re!(r"-X\s+(GET|POST|PUT|PATCH|DELETE)");
    if let Some(c) = x.captures(line) {
        return Some(VERBS.iter().find(|x| x.eq_ignore_ascii_case(&c[1])).unwrap());
    }
    None
}

const VERBS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];

/// Scan one service's source for calls built on the given variables.
pub fn scan_service(root: &Path, context: &str, keys: &[String]) -> Scanned {
    let mut out = Scanned::default();
    let dir = root.join(context);
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for f in walk(&dir, CODE, &[], 600) {
        let Some(text) = read(&f) else { continue };
        let at = rel(root, &f);
        // Variables that hold the base URL: the keys and names assigned from them.
        let mut names: BTreeSet<String> = keys.iter().cloned().collect();
        for k in keys {
            let a = Regex::new(&format!(r"(\w+)\s*(?::[^=\n]+)?=[^\n=]*\b{}\b", regex::escape(k))).unwrap();
            for c in a.captures_iter(&text) {
                let n = c[1].to_string();
                if n.len() >= 3 && !matches!(n.as_str(), "const" | "let" | "var" | "env") {
                    names.insert(n);
                }
            }
        }
        if !names.iter().any(|n| text.contains(n.as_str())) {
            continue;
        }
        let lines: Vec<&str> = text.lines().collect();
        let alt = names.iter().map(|n| regex::escape(n)).collect::<Vec<_>>().join("|");
        let re = Regex::new(&format!(
            r#"\b(?:{alt})\b["'`\]\)\}}\s+]{{0,10}}["'`]?(/[A-Za-z0-9_\-./{{}}$:%]+(?:\?[A-Za-z0-9_\-=&${{}}.]*)?)"#
        ))
        .unwrap();
        for (i, line) in lines.iter().enumerate() {
            for c in re.captures_iter(line) {
                let lit = c[1].to_string();
                let path = templatize(&lit);
                if path == "/" || path.is_empty() {
                    continue;
                }
                let lower = path.to_ascii_lowercase();
                if lower.ends_with("/mcp") || lower.ends_with("/sse") || lower == "/mcp" {
                    out.mcp_path.get_or_insert((path.clone(), format!("{at}:{}", i + 1)));
                    continue;
                }
                // Method: the same line, else the nearest client call ahead (10 lines) or behind (3).
                let (method, conf) = match verb_on(line) {
                    Some(m) => (Some(m), Conf::Likely),
                    None if crate::re!(r"\bfetch\s*\(").is_match(line) => {
                        // A call that closes on this line has no method option: GET. Otherwise the options follow.
                        let closed = line.matches('(').count() <= line.matches(')').count();
                        let ahead = if closed {
                            None
                        } else {
                            lines[i + 1..lines.len().min(i + 7)].iter().find_map(|l| verb_on(l))
                        };
                        (Some(ahead.unwrap_or("GET")), Conf::Likely)
                    }
                    None => {
                        let ahead = lines[i + 1..lines.len().min(i + 11)].iter().find_map(|l| verb_on(l));
                        let behind = lines[i.saturating_sub(3)..i].iter().rev().find_map(|l| verb_on(l));
                        (ahead.or(behind), Conf::Assumed)
                    }
                };
                let Some(method) = method else { continue };
                let mut query = vec![];
                if let Some(q) = lit.split_once('?').map(|x| x.1) {
                    for kv in q.split('&') {
                        let n = kv.split('=').next().unwrap_or("");
                        if !n.is_empty() && !n.contains(['$', '{']) {
                            query.push(crate::openapi::Param { name: n.into(), loc: "query".into(), required: false });
                        }
                    }
                }
                if seen.insert((method.to_string(), path.clone())) {
                    out.ops.push(OpDesc {
                        name: String::new(),
                        method: method.into(),
                        path: path.clone(),
                        summary: String::new(),
                        params: path
                            .split('/')
                            .filter_map(|s| s.strip_prefix('{').and_then(|s| s.strip_suffix('}')))
                            .map(|n| crate::openapi::Param { name: n.into(), loc: "path".into(), required: true })
                            .chain(query)
                            .collect(),
                        body: None,
                        status: None,
                        example: None,
                        example_from: "none".into(),
                        media: Default::default(),
                        idempotency_header: None,
                        mcp: None,
                        source: "source_code".into(),
                        at: format!("{at}:{}", i + 1),
                        confidence: conf,
                    });
                }
            }
        }
        if out.idempotency.is_none()
            && let Some(c) = crate::re!(r#"(?i)["'`]((?:x-)?idempotency[-_]key)["'`]"#).captures(&text)
        {
            out.idempotency = Some((c[1].to_string(), at.clone()));
        }
    }
    out
}

/// MCP tool descriptions in the repository (JSON manifests with `tools` and `annotations`, and
/// `readOnlyHint` etc. next to a tool name in source): (tool, where).
pub fn mcp_tools(root: &Path) -> Vec<(McpTool, String)> {
    let mut out = vec![];
    let mut names = BTreeSet::new();
    for f in walk(root, &[".json"], &[], 3000) {
        let n = f.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
        if n == "package.json" || n == "package-lock.json" || n.starts_with("tsconfig") || n == "composer.json" {
            continue;
        }
        let Ok(md) = std::fs::metadata(&f) else { continue };
        if md.len() > 1_500_000 {
            continue;
        }
        let Some(t) = read(&f) else { continue };
        if !t.contains("inputSchema") && !t.contains("annotations") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) else { continue };
        let list =
            v.get("tools").and_then(|x| x.as_array()).cloned().or_else(|| v.as_array().cloned()).unwrap_or_default();
        for tool in list {
            let Some(name) = tool.get("name").and_then(|n| n.as_str()) else { continue };
            if tool.get("inputSchema").is_none() && tool.get("annotations").is_none() {
                continue;
            }
            let a = tool.get("annotations");
            let b = |k: &str| a.and_then(|a| a.get(k)).and_then(|x| x.as_bool());
            if names.insert(name.to_string()) {
                out.push((
                    McpTool {
                        name: name.into(),
                        read_only: b("readOnlyHint"),
                        destructive: b("destructiveHint"),
                        idempotent: b("idempotentHint"),
                        input_schema: tool.get("inputSchema").cloned(),
                        description: tool.get("description").and_then(|d| d.as_str()).map(String::from),
                    },
                    rel(root, &f),
                ));
            }
        }
    }
    // Source: a tool name followed within a few lines by an annotation object.
    let hint =
        Regex::new(r"(readOnlyHint|destructiveHint|idempotentHint)['\x22]?\s*[:=]\s*(true|false|True|False)").unwrap();
    let name_re =
        Regex::new(r#"(?:tool|registerTool|add_tool|Tool)\s*\(\s*(?:name\s*=\s*)?["'`]([A-Za-z0-9_\-.]+)["'`]"#)
            .unwrap();
    let name_re2 = Regex::new(r#"\bname\s*[:=]\s*["'`]([A-Za-z0-9_\-.]+)["'`]"#).unwrap();
    for f in walk(root, CODE, &[], 1500) {
        let Some(text) = read(&f) else { continue };
        if !hint.is_match(&text) {
            continue;
        }
        let lines: Vec<&str> = text.lines().collect();
        for (i, l) in lines.iter().enumerate() {
            let Some(c) = hint.captures(l) else { continue };
            // The nearest tool name above (within 14 lines).
            let mut tool = None;
            for j in (i.saturating_sub(14)..=i).rev() {
                if let Some(n) = name_re.captures(lines[j]).or_else(|| name_re2.captures(lines[j])) {
                    tool = Some(n[1].to_string());
                    break;
                }
            }
            let Some(tool) = tool else { continue };
            let mut t = out
                .iter()
                .position(|(t, _)| t.name == tool)
                .map(|p| out.remove(p).0)
                .unwrap_or(McpTool { name: tool.clone(), ..Default::default() });
            let val = c[2].eq_ignore_ascii_case("true");
            match &c[1] {
                "readOnlyHint" => t.read_only = Some(val),
                "destructiveHint" => t.destructive = Some(val),
                _ => t.idempotent = Some(val),
            }
            out.push((t, format!("{}:{}", rel(root, &f), i + 1)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(files: &[(&str, &str)]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for (p, c) in files {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, c).unwrap();
        }
        d
    }

    #[test]
    fn python_and_node_calls_are_found_with_methods() {
        let d = tmp(&[
            (
                "py/agent.py",
                "def call(name, args):\n    if name == 'refund':\n        q = urlencode({})\n        listed = json.loads(get(env[\"PAYMENTS_URL\"] + \"/v1/refunds?\" + q))\n        url = env[\"PAYMENTS_URL\"] + \"/v1/refunds\"\n        headers = {\"idempotency-key\": args[\"r\"]}\n    else:\n        url = env[\"EMAIL_URL\"] + \"/v1/messages\"\n    return json.loads(post(url, args, headers))\n    mcp = Mcp(env[\"EMAIL_URL\"] + \"/mcp\")\n",
            ),
            (
                "ts/agent.mjs",
                "const r = await fetch(`${env.PAYMENTS_URL}/v1/refunds/${id}?${q}`, { signal });\nconst [url] = [`${env.PAYMENTS_URL}/v1/refunds`];\nconst x = await fetch(url, { method: \"POST\", body });\n",
            ),
        ]);
        let py = scan_service(d.path(), "py", &["PAYMENTS_URL".into(), "EMAIL_URL".into()]);
        let got: Vec<(String, String, Conf)> =
            py.ops.iter().map(|o| (o.method.clone(), o.path.clone(), o.confidence)).collect();
        assert!(got.contains(&("GET".into(), "/v1/refunds".into(), Conf::Likely)), "{got:?}");
        assert!(got.contains(&("POST".into(), "/v1/refunds".into(), Conf::Assumed)), "{got:?}");
        assert!(got.contains(&("POST".into(), "/v1/messages".into(), Conf::Assumed)), "{got:?}");
        assert_eq!(py.mcp_path.as_ref().unwrap().0, "/mcp");
        assert_eq!(py.idempotency.as_ref().unwrap().0, "idempotency-key");
        let ts = scan_service(d.path(), "ts", &["PAYMENTS_URL".into()]);
        let got: Vec<(String, String)> = ts.ops.iter().map(|o| (o.method.clone(), o.path.clone())).collect();
        assert!(got.contains(&("GET".into(), "/v1/refunds/{id}".into())), "{got:?}");
    }

    #[test]
    fn mcp_annotations_in_manifests_and_source() {
        let d = tmp(&[
            (
                "tools.json",
                r#"{"tools":[{"name":"get_thing","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}},{"name":"delete_thing","inputSchema":{},"annotations":{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true}}]}"#,
            ),
            (
                "src/server.ts",
                "server.tool(\"make_thing\", \"makes\", schema, {\n  readOnlyHint: false,\n  idempotentHint: false,\n});\n",
            ),
        ]);
        let t = mcp_tools(d.path());
        let by = |n: &str| t.iter().find(|(x, _)| x.name == n).map(|(x, _)| x.clone()).unwrap();
        assert_eq!(by("get_thing").read_only, Some(true));
        assert_eq!(by("delete_thing").idempotent, Some(true));
        assert_eq!(by("make_thing").read_only, Some(false));
    }
}
