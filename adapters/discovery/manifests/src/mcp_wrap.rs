//! Wrapping MCP server entries (ADR-0053 decisions 1 and 2): `geo mcp wrap` rewrites an entry of an MCP configuration
//! file to start `geo mcp proxy` in front of the original server, and `geo mcp unwrap` puts the original back.
//!
//! The file is edited as text. Only the bytes of the entries being changed are replaced, so the rest of the file (other
//! keys, comments, spacing) stays as it was. Every wrapped entry holds its original text, byte for byte, under its
//! `geometer.original` key, so an entry alone is enough to restore it; nothing is kept in a backup file.
//!
//! The same text is what the project's revision hashes: [`unwrapped`] gives a file as it was before wrapping, so
//! wrapping and unwrapping do not change the revision.
//!
//! Comments (`//` and `/* */`) and trailing commas are read, as editors' `mcp.json` files may have them.

use serde_json::{Map, Value as J, json};

/// The key a wrapped entry keeps its original under.
pub const KEY: &str = "geometer";
const URL_KEYS: [&str; 3] = ["url", "serverUrl", "httpUrl"];

// ------------------------------------------------------------------------------------------------ the scanner

#[derive(Debug)]
enum Node {
    Obj(usize, usize, Vec<(String, Node)>),
    Arr(usize, usize, Vec<Node>),
    Leaf(usize, usize),
}

impl Node {
    fn span(&self) -> (usize, usize) {
        match self {
            Node::Obj(a, b, _) | Node::Arr(a, b, _) | Node::Leaf(a, b) => (*a, *b),
        }
    }
}

struct Scan<'a> {
    b: &'a [u8],
    i: usize,
}

impl Scan<'_> {
    fn skip(&mut self) -> Result<(), String> {
        while self.i < self.b.len() {
            match self.b[self.i] {
                b' ' | b'\t' | b'\r' | b'\n' => self.i += 1,
                b'/' if self.b.get(self.i + 1) == Some(&b'/') => {
                    while self.i < self.b.len() && self.b[self.i] != b'\n' {
                        self.i += 1;
                    }
                }
                b'/' if self.b.get(self.i + 1) == Some(&b'*') => {
                    let end =
                        self.b[self.i + 2..].windows(2).position(|w| w == b"*/").ok_or("a comment is never closed")?;
                    self.i += end + 4;
                }
                _ => break,
            }
        }
        Ok(())
    }

    fn string(&mut self) -> Result<(usize, usize), String> {
        let start = self.i;
        self.i += 1;
        while self.i < self.b.len() {
            match self.b[self.i] {
                b'\\' => self.i += 2,
                b'"' => {
                    self.i += 1;
                    return Ok((start, self.i));
                }
                _ => self.i += 1,
            }
        }
        Err("a string is never closed".into())
    }

    fn value(&mut self, text: &str, depth: usize) -> Result<Node, String> {
        if depth > 40 {
            return Err("nested too deeply".into());
        }
        self.skip()?;
        let start = self.i;
        match self.b.get(self.i) {
            Some(b'{') => {
                self.i += 1;
                let mut members = vec![];
                loop {
                    self.skip()?;
                    match self.b.get(self.i) {
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Node::Obj(start, self.i, members));
                        }
                        Some(b',') => self.i += 1,
                        Some(b'"') => {
                            let (a, z) = self.string()?;
                            let k: String = serde_json::from_str(&text[a..z]).map_err(|e| e.to_string())?;
                            self.skip()?;
                            if self.b.get(self.i) != Some(&b':') {
                                return Err(format!("expected ':' at byte {}", self.i));
                            }
                            self.i += 1;
                            members.push((k, self.value(text, depth + 1)?));
                        }
                        _ => return Err(format!("unexpected character at byte {}", self.i)),
                    }
                }
            }
            Some(b'[') => {
                self.i += 1;
                let mut items = vec![];
                loop {
                    self.skip()?;
                    match self.b.get(self.i) {
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Node::Arr(start, self.i, items));
                        }
                        Some(b',') => self.i += 1,
                        None => return Err("an array is never closed".into()),
                        _ => items.push(self.value(text, depth + 1)?),
                    }
                }
            }
            Some(b'"') => {
                let (a, z) = self.string()?;
                Ok(Node::Leaf(a, z))
            }
            Some(_) => {
                while self.i < self.b.len() && !b" \t\r\n,]}/".contains(&self.b[self.i]) {
                    self.i += 1;
                }
                if self.i == start {
                    return Err(format!("unexpected character at byte {start}"));
                }
                Ok(Node::Leaf(start, self.i))
            }
            None => Err("the file ends early".into()),
        }
    }
}

fn parse(text: &str) -> Result<Node, String> {
    let mut s = Scan { b: text.as_bytes(), i: 0 };
    let n = s.value(text, 0)?;
    s.skip()?;
    if s.i != text.len() {
        return Err(format!("unexpected text after the value at byte {}", s.i));
    }
    Ok(n)
}

/// `text` with comments and trailing commas removed, so `serde_json` can read it. Strings are left alone.
pub fn clean_jsonc(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => {
                let s = i;
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(b.len());
                out.extend_from_slice(&b[s..i]);
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = b[i + 2..].windows(2).position(|w| w == b"*/").map_or(b.len(), |p| i + p + 4);
            }
            b',' => {
                let mut j = i + 1;
                while j < b.len() && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                if !matches!(b.get(j), Some(b'}') | Some(b']')) {
                    out.push(b',');
                }
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn value_of(raw: &str) -> Option<J> {
    serde_json::from_str(&clean_jsonc(raw)).ok()
}

// ------------------------------------------------------------------------------------------------ entries

/// One server entry found in a configuration file.
#[derive(Clone, Debug)]
pub struct Entry {
    /// The key it has under `mcpServers` (and the like), or its `name`, or `server<n>`.
    pub name: String,
    /// Where its text is in the file.
    pub span: (usize, usize),
    /// How many containers enclose it.
    pub depth: usize,
    pub raw: String,
    pub value: J,
}

impl Entry {
    pub fn wrapped(&self) -> bool {
        original_text(&self.value).is_some()
    }
}

/// The entries of a file, in the shapes discovery reads: an array or an object under `servers`, `mcpServers`,
/// `mcp_servers` or `mcp`, searched a few levels deep. An entry that is not an object is not listed.
pub fn entries(text: &str) -> Result<Vec<Entry>, String> {
    let root = parse(text)?;
    let mut out = vec![];
    walk(text, &root, 0, 1, &mut out);
    Ok(out)
}

fn walk(text: &str, n: &Node, level: usize, depth: usize, out: &mut Vec<Entry>) {
    let Node::Obj(_, _, members) = n else { return };
    if level > 3 {
        return;
    }
    for (k, x) in members {
        if matches!(k.as_str(), "servers" | "mcpServers" | "mcp_servers" | "mcp") {
            match x {
                Node::Arr(_, _, items) => {
                    for (i, it) in items.iter().enumerate() {
                        add(text, it, None, i, depth + 1, out);
                    }
                }
                Node::Obj(_, _, ms)
                    if !ms.is_empty()
                        && ms.iter().all(|(_, v)| matches!(v, Node::Obj(..)))
                        && !ms.iter().any(|(k, _)| k == "servers") =>
                {
                    for (i, (name, it)) in ms.iter().enumerate() {
                        add(text, it, Some(name), i, depth + 1, out);
                    }
                }
                Node::Obj(..) => walk(text, x, level + 1, depth + 1, out),
                _ => {}
            }
        } else if matches!(x, Node::Obj(..)) {
            walk(text, x, level + 1, depth + 1, out);
        }
    }
}

fn add(text: &str, n: &Node, key: Option<&String>, index: usize, depth: usize, out: &mut Vec<Entry>) {
    let (a, z) = n.span();
    let raw = text[a..z].to_string();
    let Some(value) = value_of(&raw).filter(|v| v.is_object()) else { return };
    let name = key
        .cloned()
        .or_else(|| value.get("name").and_then(|n| n.as_str()).map(String::from))
        .unwrap_or_else(|| format!("server{}", index + 1));
    out.push(Entry { name, span: (a, z), depth, raw, value });
}

// ------------------------------------------------------------------------------------------------ wrap

/// How the proxy is started.
pub struct Wrapper<'a> {
    /// The program that runs `geo` (its absolute path).
    pub geo: &'a str,
    /// Arguments that come before `mcp proxy` (`--home <dir>`).
    pub before: &'a [String],
    pub pack: Option<&'a str>,
    /// The project folder the proxy looks its mode up for, when the client may start it from another folder.
    pub project: Option<&'a str>,
}

/// Why an entry is left as it is, or `None` when it can be wrapped.
pub fn skip_reason(e: &Entry) -> Option<&'static str> {
    let v = &e.value;
    if e.wrapped() {
        return Some("already wrapped");
    }
    if is_geometer_serve(v) {
        return Some("this is Geometer's own server for your coding assistant");
    }
    if v.get("command").and_then(|c| c.as_str()).is_none() && url_of(v).is_none() {
        return Some("it has no command or url");
    }
    None
}

fn is_geo(command: &str) -> bool {
    matches!(command.rsplit(['/', '\\']).next(), Some("geo" | "geo.exe"))
}

fn args_of(v: &J) -> Vec<String> {
    v.get("args")
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

fn is_geometer_serve(v: &J) -> bool {
    let a = args_of(v);
    v.get("command").and_then(|c| c.as_str()).is_some_and(is_geo)
        && a.windows(2).any(|w| w[0] == "mcp" && w[1] == "serve")
}

fn url_of(v: &J) -> Option<(&'static str, &str)> {
    URL_KEYS.iter().find_map(|k| v.get(*k).and_then(|u| u.as_str()).map(|u| (*k, u)))
}

/// The wrapped form of one entry's value.
pub fn wrap_value(e: &Entry, w: &Wrapper) -> J {
    let mut args: Vec<J> = w.before.iter().map(|s| json!(s)).collect();
    args.extend(["mcp", "proxy", "--name", e.name.as_str()].map(|s| json!(s)));
    if let Some(p) = w.project {
        args.extend([json!("--project"), json!(p)]);
    }
    if let Some(p) = w.pack {
        args.extend([json!("--pack"), json!(p)]);
    }
    let src = e.value.as_object().cloned().unwrap_or_default();
    let mut out = Map::new();
    let mut env = src.get("env").and_then(|x| x.as_object()).cloned().unwrap_or_default();
    if let Some((_, u)) = url_of(&e.value) {
        args.extend([json!("--url"), json!(u)]);
        if let Some(h) = src.get("headers").filter(|h| h.as_object().is_some_and(|o| !o.is_empty())) {
            env.insert("GEO_MCP_PROXY_HEADERS".into(), json!(h.to_string()));
        }
        for (k, v) in &src {
            match k.as_str() {
                k if URL_KEYS.contains(&k) => {
                    out.insert("command".into(), json!(w.geo));
                    out.insert("args".into(), J::Array(std::mem::take(&mut args)));
                }
                "headers" | "env" => {}
                "type" => {
                    out.insert(k.into(), json!("stdio"));
                }
                _ => {
                    out.insert(k.clone(), v.clone());
                }
            }
        }
    } else {
        args.push(json!("--"));
        args.push(src.get("command").cloned().unwrap_or(J::Null));
        args.extend(args_of(&e.value).into_iter().map(J::from));
        for (k, v) in &src {
            match k.as_str() {
                "command" => {
                    out.insert(k.clone(), json!(w.geo));
                }
                "args" => {
                    out.insert(k.clone(), J::Array(std::mem::take(&mut args)));
                }
                "env" => {}
                _ => {
                    out.insert(k.clone(), v.clone());
                }
            }
        }
        if !out.contains_key("args") {
            out.insert("args".into(), J::Array(args));
        }
    }
    if !env.is_empty() {
        out.insert("env".into(), J::Object(env));
    }
    out.insert(KEY.into(), json!({"wrapped": 1, "original": e.raw}));
    J::Object(out)
}

/// The original text a wrapped entry holds.
pub fn original_text(v: &J) -> Option<&str> {
    v.get(KEY)?.get("original")?.as_str()
}

/// The original entry of a wrapped entry: from `geometer.original` when it is there, else rebuilt from the proxy's
/// arguments (`geo mcp proxy … -- <command…>` or `… --url <url>`), keeping the entry's other fields. `None` when the
/// entry is not a wrapped one.
pub fn unwrap_value(v: &J) -> Option<J> {
    if let Some(o) = original_text(v).and_then(value_of) {
        return Some(o);
    }
    let a = args_of(v);
    let i = a.windows(2).position(|w| w[0] == "mcp" && w[1] == "proxy")?;
    if !v.get("command").and_then(|c| c.as_str()).is_some_and(is_geo) {
        return None;
    }
    let rest = &a[i + 2..];
    let mut out = v.as_object()?.clone();
    out.remove(KEY);
    if let Some(d) = rest.iter().position(|x| x == "--") {
        let (cmd, args) = rest.get(d + 1..)?.split_first()?;
        out.insert("command".into(), json!(cmd));
        out.insert("args".into(), json!(args));
    } else {
        let u = rest.iter().position(|x| x == "--url").and_then(|p| rest.get(p + 1))?;
        out.remove("command");
        out.remove("args");
        out.insert("url".into(), json!(u));
        if let Some(h) = out
            .get("env")
            .and_then(|e| e.get("GEO_MCP_PROXY_HEADERS"))
            .and_then(|h| h.as_str())
            .and_then(|h| serde_json::from_str::<J>(h).ok())
        {
            out.insert("headers".into(), h);
            if let Some(J::Object(env)) = out.get_mut("env") {
                env.remove("GEO_MCP_PROXY_HEADERS");
            }
            if out.get("env").and_then(|e| e.as_object()).is_some_and(|e| e.is_empty()) {
                out.remove("env");
            }
        }
    }
    Some(J::Object(out))
}

/// Render a value over several lines (arrays of short scalars stay on one line), indented like the entry it replaces.
fn render(v: &J, unit: &str, level: usize) -> String {
    let pad = unit.repeat(level + 1);
    let end = unit.repeat(level);
    match v {
        J::Object(m) if !m.is_empty() => {
            let items: Vec<String> = m
                .iter()
                .map(|(k, x)| format!("{pad}{}: {}", J::from(k.as_str()), render(x, unit, level + 1)))
                .collect();
            format!("{{\n{}\n{end}}}", items.join(",\n"))
        }
        J::Array(a) if !a.is_empty() => {
            let inline = a.iter().all(|x| !x.is_object() && !x.is_array())
                && a.iter().map(|x| x.to_string().len() + 2).sum::<usize>() < 90;
            if inline {
                format!("[{}]", a.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(", "))
            } else {
                let items: Vec<String> = a.iter().map(|x| format!("{pad}{}", render(x, unit, level + 1))).collect();
                format!("[\n{}\n{end}]", items.join(",\n"))
            }
        }
        x => x.to_string(),
    }
}

/// One entry, before and after.
#[derive(Clone, Debug)]
pub struct Change {
    pub name: String,
    pub before: String,
    pub after: String,
}

/// The result of wrapping a file's text.
pub struct Wrapped {
    pub text: String,
    pub changes: Vec<Change>,
    /// Entries left as they are, and why.
    pub skipped: Vec<(String, &'static str)>,
}

fn line_indent(text: &str, at: usize) -> &str {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line = &text[start..at];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// `text` with the wrappable entries (those whose name is in `only`, when given) wrapped.
pub fn wrap_text(text: &str, w: &Wrapper, only: Option<&[String]>) -> Result<Wrapped, String> {
    let es = entries(text)?;
    let mut out = text.to_string();
    let mut changes = vec![];
    let mut skipped = vec![];
    for e in es.iter().rev() {
        if only.is_some_and(|o| !o.contains(&e.name)) {
            continue;
        }
        if let Some(why) = skip_reason(e) {
            skipped.push((e.name.clone(), why));
            continue;
        }
        let v = wrap_value(e, w);
        let after = if e.raw.contains('\n') {
            let base = line_indent(text, e.span.0);
            let unit = if base.contains('\t') {
                "\t".to_string()
            } else if e.depth > 0 && base.len() >= e.depth {
                " ".repeat(base.len() / e.depth)
            } else {
                "  ".to_string()
            };
            let lvl = if unit.is_empty() { 0 } else { base.len() / unit.len() };
            render(&v, &unit, lvl)
        } else {
            v.to_string()
        };
        out.replace_range(e.span.0..e.span.1, &after);
        changes.push(Change { name: e.name.clone(), before: e.raw.clone(), after });
    }
    changes.reverse();
    skipped.reverse();
    Ok(Wrapped { text: out, changes, skipped })
}

/// `text` with every wrapped entry (those whose name is in `only`, when given) restored byte for byte, and the
/// names restored. `Ok(None)` when nothing in the file is wrapped.
pub fn unwrap_text(text: &str, only: Option<&[String]>) -> Result<Option<(String, Vec<String>)>, String> {
    let mut out = text.to_string();
    let mut names = vec![];
    for e in entries(text)?.iter().rev() {
        if only.is_some_and(|o| !o.contains(&e.name)) {
            continue;
        }
        if let Some(orig) = original_text(&e.value) {
            out.replace_range(e.span.0..e.span.1, orig);
            names.push(e.name.clone());
        }
    }
    names.reverse();
    Ok((!names.is_empty()).then_some((out, names)))
}

/// A configuration's text with any wrapped entries restored, for readers that look at what the project declares.
pub fn unwrapped_text(text: &str) -> String {
    match unwrap_text(text, None) {
        Ok(Some((t, _))) => t,
        _ => text.to_string(),
    }
}

/// Is this a file name discovery reads as an MCP configuration?
pub fn config_name(path: &std::path::Path) -> bool {
    let n = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    n.ends_with(".json")
        && (n.contains("mcp") || matches!(n.as_str(), "agent.json" | "claude_desktop_config.json" | "settings.json"))
}

/// What a file's bytes are for the project's revision (and for a sandbox copy): the file as it was before wrapping,
/// when it is a JSON file holding wrapped entries; `None` for any other file (use it as it is). Any `.json` file is
/// looked at, since `geo mcp wrap` can be given any path and discovery also reads files by their content.
pub fn unwrapped(path: &std::path::Path, bytes: &[u8]) -> Option<Vec<u8>> {
    let has = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
    if path.extension().and_then(|e| e.to_str()) != Some("json") || !has(b"\"geometer\"") || !has(b"original") {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    unwrap_text(text, None).ok().flatten().map(|(t, _)| t.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w() -> Wrapper<'static> {
        Wrapper { geo: "/opt/geo", before: &[], pack: None, project: None }
    }

    fn round_trip(text: &str) -> String {
        let wr = wrap_text(text, &w(), None).unwrap();
        assert!(!wr.changes.is_empty(), "{text}");
        assert_ne!(wr.text, text);
        let (back, _) = unwrap_text(&wr.text, None).unwrap().unwrap();
        assert_eq!(back, text, "unwrap restores the bytes");
        assert_eq!(unwrapped(std::path::Path::new("mcp.json"), wr.text.as_bytes()).unwrap(), text.as_bytes());
        wr.text
    }

    #[test]
    fn mcp_servers_with_env_cwd_and_odd_formatting_round_trip() {
        let t = "{\n    \"mcpServers\": {\n        \"fs\": {\n            \"command\": \"npx\",\n            \"args\": [\"-y\", \"@modelcontextprotocol/server-filesystem\", \"/tmp\"],\n            \"env\": {\"A\": \"b\"},\n            \"cwd\": \"/work\",\n            \"timeout\": 30\n        },\n        \"other\": {\"command\": \"node\", \"args\": [\"s.js\"]}\n    },\n    \"keep\": [1,2,   3]\n}\n";
        let out = round_trip(t);
        let v: J = serde_json::from_str(&out).unwrap();
        let fs = &v["mcpServers"]["fs"];
        assert_eq!(fs["command"], "/opt/geo");
        assert_eq!(
            fs["args"].as_array().unwrap()[..5],
            [json!("mcp"), json!("proxy"), json!("--name"), json!("fs"), json!("--")]
        );
        assert_eq!(fs["args"][5], "npx");
        assert_eq!(fs["env"]["A"], "b");
        assert_eq!(fs["cwd"], "/work");
        assert_eq!(fs["timeout"], 30);
        assert!(out.contains("\"keep\": [1,2,   3]"), "other keys keep their formatting");
        assert!(out.contains("\n        \"fs\": {\n            \"command\""), "{out}");
        // The entry alone is enough.
        assert_eq!(unwrap_value(fs).unwrap(), serde_json::from_str::<J>(&entries(t).unwrap()[0].raw).unwrap());
    }

    #[test]
    fn servers_arrays_tabs_and_one_line_files_round_trip() {
        round_trip("{\"servers\":[{\"name\":\"a\",\"command\":\"python3\",\"args\":[\"-m\",\"srv\"]}]}");
        round_trip("{\n\t\"servers\": {\n\t\t\"x\": { \"command\": \"uvx\", \"args\": [\"tool\"] }\n\t}\n}");
        round_trip("{\"mcp\":{\"servers\":{\"s\":{\"type\":\"stdio\",\"command\":\"bun\"}}}}");
    }

    #[test]
    fn a_url_server_keeps_its_headers_and_type_and_comes_back() {
        let t = "{\n  \"mcpServers\": {\n    // the docs server\n    \"docs\": {\n      \"type\": \"http\",\n      \"url\": \"https://mcp.example.org/mcp\",\n      \"headers\": {\"Authorization\": \"Bearer ${TOKEN}\"},\n    },\n    /* local */ \"loc\": {\"serverUrl\": \"http://localhost:3000/mcp\"}\n  }\n}\n";
        let out = round_trip(t);
        assert!(out.contains("// the docs server") && out.contains("/* local */"), "comments outside entries stay");
        let es = entries(&out).unwrap();
        let d = &es[0].value;
        assert_eq!(d["command"], "/opt/geo");
        assert!(
            d["args"].to_string().contains("--url") && d["args"].to_string().contains("https://mcp.example.org/mcp")
        );
        assert_eq!(d["type"], "stdio");
        assert!(d["env"]["GEO_MCP_PROXY_HEADERS"].as_str().unwrap().contains("Bearer ${TOKEN}"));
        assert!(d.get("headers").is_none() && d.get("url").is_none());
        // Rebuilt from the arguments alone, without the stored text.
        let mut bare = d.clone();
        bare.as_object_mut().unwrap().remove(KEY);
        let u = unwrap_value(&bare).unwrap();
        assert_eq!(u["url"], "https://mcp.example.org/mcp");
        assert_eq!(u["headers"]["Authorization"], "Bearer ${TOKEN}");
        assert!(u.get("env").is_none());
    }

    #[test]
    fn geometers_own_server_and_wrapped_entries_are_skipped_and_a_second_wrap_changes_nothing() {
        let t = r#"{"mcpServers":{"geometer":{"command":"/x/geo","args":["mcp","serve"]},"a":{"command":"node","args":["a.js"]},"nope":{"note":"x"}}}"#;
        let one = wrap_text(t, &w(), None).unwrap();
        assert_eq!(one.changes.len(), 1);
        assert_eq!(one.skipped.len(), 2);
        let two = wrap_text(&one.text, &w(), None).unwrap();
        assert!(two.changes.is_empty() && two.text == one.text);
        assert!(two.skipped.iter().any(|(n, r)| n == "a" && *r == "already wrapped"));
        assert!(unwrap_text(t, None).unwrap().is_none());
    }

    #[test]
    fn a_pack_and_home_go_into_the_arguments_and_only_named_entries_change() {
        let before = ["--home".to_string(), "/h".to_string()];
        let w = Wrapper { geo: "/opt/geo", before: &before, pack: Some("payments"), project: Some("/p") };
        let t = r#"{"mcpServers":{"a":{"command":"x"},"b":{"command":"y"}}}"#;
        let r = wrap_text(t, &w, Some(&["b".to_string()])).unwrap();
        let v: J = serde_json::from_str(&r.text).unwrap();
        assert_eq!(v["mcpServers"]["a"]["command"], "x");
        assert_eq!(
            v["mcpServers"]["b"]["args"],
            json!(["--home", "/h", "mcp", "proxy", "--name", "b", "--project", "/p", "--pack", "payments", "--", "y"])
        );
        assert_eq!(unwrap_text(&r.text, None).unwrap().unwrap().0, t);
    }

    #[test]
    fn a_file_that_is_not_json_is_refused_with_a_reason() {
        assert!(wrap_text("{ \"mcpServers\": ", &w(), None).is_err());
        assert!(wrap_text("not json", &w(), None).is_err());
        assert!(unwrapped(std::path::Path::new("package.json"), b"original").is_none());
        assert!(unwrapped(std::path::Path::new("notes.txt"), b"{\"geometer\": \"original\"}").is_none());
    }

    #[test]
    fn a_wrapped_file_with_any_json_name_is_hashed_as_it_was() {
        let t = "{\"servers\": [{\"name\": \"a\", \"command\": \"node\"}]}";
        let wrapped = wrap_text(t, &w(), None).unwrap().text;
        assert_eq!(unwrapped(std::path::Path::new("agents/team.json"), wrapped.as_bytes()).unwrap(), t.as_bytes());
    }

    #[test]
    fn the_revision_is_the_same_wrapped_and_unwrapped() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join(".mcp.json");
        let orig = "{\n  \"mcpServers\": {\n    \"a\": {\"command\": \"node\", \"args\": [\"a.js\"]}\n  }\n}\n";
        std::fs::write(&cfg, orig).unwrap();
        std::fs::write(d.path().join("a.js"), "//").unwrap();
        let files = vec![std::path::PathBuf::from(".mcp.json"), std::path::PathBuf::from("a.js")];
        let before = crate::snapshot_revision(d.path(), &files).unwrap().digest;
        std::fs::write(&cfg, wrap_text(orig, &w(), None).unwrap().text).unwrap();
        assert_eq!(crate::snapshot_revision(d.path(), &files).unwrap().digest, before);
        std::fs::write(d.path().join("a.js"), "// changed").unwrap();
        assert_ne!(crate::snapshot_revision(d.path(), &files).unwrap().digest, before, "other files still count");
    }
}
