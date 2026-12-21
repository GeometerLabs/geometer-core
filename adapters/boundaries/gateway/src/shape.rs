//! Schema-shaped answers for the scripted model stand-in (ADR-0025).
//!
//! Agents that ask a model for JSON of a declared shape (a reviewer answering
//! `{"reviews": [...]}`) get, from the stand-in, a deterministic value that
//! validates against that shape. The shape comes from, in order:
//! 1. `response_format` of type `json_schema` (the schema it names);
//! 2. a JSON Schema written in the prompt (an object with `properties`);
//! 3. an explicit JSON example in the prompt, read tolerantly (`<placeholders>`);
//!
//! A `json_object` request with no shape anywhere is left to the stand-in's ordinary answer (there is
//! nothing to fill).
//!
//! This is model-double fidelity: nothing here is a model's judgement. Free
//! text is filled with `synthetic: <field>` so a value that reaches an effect
//! (a posted review) is visibly not a model's; numbers, booleans, enums and
//! formats follow the declared type. The answer depends on the request only
//! (no clock, no randomness), so it is seed-stable and a recording of it
//! replays byte-identically.

use serde_json::{Value as J, json};

/// Where the shape came from (the label the answer carries).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    ResponseFormatSchema,
    PromptSchema,
    PromptExample,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::ResponseFormatSchema => "response_format.json_schema",
            Source::PromptSchema => "json_schema_in_prompt",
            Source::PromptExample => "json_example_in_prompt",
        }
    }
}

/// The shaped answer a request declares, with where its shape came from.
pub fn shaped_answer(body: &J) -> Option<(J, Source)> {
    let rf = &body["response_format"];
    let rf_type = rf["type"].as_str().unwrap_or("");
    if rf_type == "json_schema" {
        let js = &rf["json_schema"];
        let schema = if js["schema"].is_object() { &js["schema"] } else { js };
        if schema.is_object() && !schema.as_object().unwrap().is_empty() {
            return Some((fill_schema(schema, schema, 0, ""), Source::ResponseFormatSchema));
        }
    }
    for text in prompt_texts(body) {
        if let Some(cand) = json_candidates(&text).into_iter().next() {
            if cand["properties"].is_object() && matches!(cand["type"].as_str(), Some("object") | None) {
                return Some((fill_schema(&cand, &cand, 0, ""), Source::PromptSchema));
            }
            return Some((fill_example(&cand, ""), Source::PromptExample));
        }
    }
    None
}

fn prompt_texts(body: &J) -> Vec<String> {
    let mut out = vec![];
    for m in body["messages"].as_array().into_iter().flatten() {
        if m["role"] == "tool" {
            continue;
        }
        match &m["content"] {
            J::String(s) => out.push(s.clone()),
            J::Array(parts) => {
                let t: Vec<&str> = parts.iter().filter_map(|p| p["text"].as_str()).collect();
                if !t.is_empty() {
                    out.push(t.join("\n"));
                }
            }
            _ => {}
        }
    }
    out
}

const CUES: &[&str] = &["json", "format", "schema", "example", "respond", "response", "output", "reply", "return"];

/// JSON objects written in a text after a cue word (`... JSON format: {...}`), tolerantly parsed. A message that is
/// itself one JSON object (a task) is not an example.
fn json_candidates(text: &str) -> Vec<J> {
    let trimmed = text.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') && serde_json::from_str::<J>(trimmed).is_ok() {
        return vec![];
    }
    let bytes: Vec<char> = text.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == '{'
            && let Some(end) = balanced(&bytes, i)
        {
            let cand: String = bytes[i..=end].iter().collect();
            let before: String = bytes[i.saturating_sub(240)..i].iter().collect::<String>().to_ascii_lowercase();
            if CUES.iter().any(|c| before.contains(c))
                && let Some(v) = parse_tolerant(&cand)
                && v.as_object().is_some_and(|o| !o.is_empty())
            {
                out.push(v);
            }
            i = end + 1;
            continue;
        }
        i += 1;
    }
    out
}

/// Index of the `}` closing the `{` at `start` (strings and escapes respected).
fn balanced(cs: &[char], start: usize) -> Option<usize> {
    let (mut depth, mut in_str, mut esc) = (0i32, false, false);
    for (k, &c) in cs.iter().enumerate().skip(start) {
        if in_str {
            match (esc, c) {
                (true, _) => esc = false,
                (false, '\\') => esc = true,
                (false, '"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(k);
                }
            }
            _ => {}
        }
    }
    None
}

/// JSON with the slips prompts make: `<placeholder>` values, `...`, trailing commas, comments.
fn parse_tolerant(s: &str) -> Option<J> {
    if let Ok(v) = serde_json::from_str(s) {
        return Some(v);
    }
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let (mut i, mut in_str, mut esc) = (0, false, false);
    while i < cs.len() {
        let c = cs[i];
        if in_str {
            out.push(c);
            match (esc, c) {
                (true, _) => esc = false,
                (false, '\\') => esc = true,
                (false, '"') => in_str = false,
                _ => {}
            }
            i += 1;
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '<' => {
                let end = cs[i..].iter().position(|&x| x == '>')? + i;
                let name: String = cs[i + 1..end].iter().collect();
                let l = name.to_ascii_lowercase();
                if ["number", "count", "line", "index", "integer", "int", "score", "id", "amount", "total"]
                    .iter()
                    .any(|h| l.contains(h))
                    && !l.contains("name")
                    && !l.contains("text")
                {
                    out.push('1');
                } else if l.contains("true") || l.contains("bool") {
                    out.push_str("false");
                } else {
                    out.push_str(&serde_json::to_string(&format!("<{name}>")).ok()?);
                }
                i = end;
            }
            c if c.is_ascii_alphabetic() && (i == 0 || !(cs[i - 1].is_ascii_alphanumeric() || cs[i - 1] == '_')) => {
                // A bare type name where a value belongs (`"lgtm": boolean,`): a placeholder of that type.
                let word: String = cs[i..].iter().take_while(|x| x.is_ascii_alphanumeric() || **x == '_').collect();
                let after = cs[i + word.len()..].iter().find(|x| !x.is_whitespace());
                let value_position = out.trim_end().ends_with(':') || out.trim_end().ends_with('[');
                let lw = word.to_ascii_lowercase();
                let repl = match lw.as_str() {
                    "string" | "str" | "text" if value_position => Some("\"<string>\""),
                    "number" | "integer" | "int" | "float" | "double" if value_position => Some("1"),
                    "boolean" | "bool" if value_position => Some("false"),
                    "array" | "list" if value_position => Some("[]"),
                    "object" | "dict" if value_position => Some("{}"),
                    "true" | "false" | "null" => None,
                    _ => None,
                };
                let _ = after;
                match repl {
                    Some(r) => {
                        out.push_str(r);
                        i += word.len();
                        continue;
                    }
                    None => out.push(c),
                }
            }
            '.' if cs[i..].starts_with(&['.', '.', '.']) => {
                i += 2;
            }
            '/' if cs.get(i + 1) == Some(&'/') => {
                while i < cs.len() && cs[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            _ => out.push(c),
        }
        i += 1;
    }
    // Trailing commas left by a dropped `...` or written by hand.
    let mut cleaned = String::new();
    let cs: Vec<char> = out.chars().collect();
    let (mut in_str, mut esc) = (false, false);
    for (k, &c) in cs.iter().enumerate() {
        if in_str {
            cleaned.push(c);
            match (esc, c) {
                (true, _) => esc = false,
                (false, '\\') => esc = true,
                (false, '"') => in_str = false,
                _ => {}
            }
            continue;
        }
        if c == '"' {
            in_str = true;
        }
        if c == ',' && cs[k + 1..].iter().find(|x| !x.is_whitespace()).is_some_and(|x| matches!(x, ']' | '}' | ',')) {
            continue;
        }
        cleaned.push(c);
    }
    serde_json::from_str(&cleaned).ok()
}

fn human(name: &str) -> String {
    let n = name.replace(['_', '-'], " ");
    if n.trim().is_empty() { "text".into() } else { n }
}

/// An example read as a shape: keys kept, one element per array, placeholders (`"<review comment>"`) and
/// alternatives (`"low|medium|high"`) resolved deterministically, other values kept.
fn fill_example(v: &J, name: &str) -> J {
    match v {
        J::Object(m) => J::Object(m.iter().map(|(k, x)| (k.clone(), fill_example(x, k))).collect()),
        J::Array(a) => J::Array(a.first().map(|x| vec![fill_example(x, name)]).unwrap_or_default()),
        J::Bool(_) => J::Bool(false),
        J::String(s) => {
            let t = s.trim();
            if t == "<string>" {
                J::String(format!("synthetic: {}", human(name)))
            } else if t.len() > 1 && t.starts_with('<') && t.ends_with('>') {
                J::String(format!("synthetic: {}", &t[1..t.len() - 1]))
            } else if t.contains('|') && !t.contains(' ') {
                J::String(t.split('|').next().unwrap_or("").to_string())
            } else {
                v.clone()
            }
        }
        other => other.clone(),
    }
}

const MAX_DEPTH: usize = 6;

/// A deterministic value that validates against `schema` (JSON Schema: types, enum/const, `$ref` within the
/// document, `allOf`/`anyOf`/`oneOf` first alternative, bounds, `minItems`, common string formats).
pub fn fill_schema(schema: &J, root: &J, depth: usize, name: &str) -> J {
    fill(schema, root, depth, name, &Cx::default())
}

/// How the stand-in fills a shape when Geometer is walking the app toward an effect (real-agents slice 5, owner
/// decision 1): the business choices it makes (an enum member, a boolean) and the values it copies from the prompt's
/// own data. Every choice is Geometer's, listed in the report; none is a model's judgement.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choices {
    /// Words of the action the walk aims at (`refund`): an enum member or a boolean whose name carries one is chosen.
    pub toward: Vec<String>,
    /// Copy amounts, currencies, titles and excerpts from the JSON in the prompt instead of making them up.
    pub ground: bool,
}

/// A choice made while filling: `(field, value, why)`.
pub type Made1 = (String, J, String);
pub type Made = std::cell::RefCell<Vec<Made1>>;

#[derive(Default)]
struct Cx<'a> {
    choices: Option<&'a Choices>,
    /// The JSON the prompt carries (the case data a drafting step is given).
    prompt: Option<J>,
    made: Made,
}

const AGAINST: &[&str] = &["escalat", "review", "human", "manual", "reject", "declin", "deny", "fraud", "handoff"];

impl Cx<'_> {
    fn toward(&self, name: &str) -> bool {
        let n = name.to_ascii_lowercase();
        self.choices.is_some_and(|c| c.toward.iter().any(|w| n.contains(w.as_str())))
    }
    fn note(&self, field: &str, value: &J, why: &str) {
        self.made.borrow_mut().push((field.to_string(), value.clone(), why.to_string()));
    }
    /// The first value under a key (or an alias of it) anywhere in the prompt's JSON.
    fn grounded(&self, name: &str) -> Option<J> {
        let c = self.choices.filter(|c| c.ground)?;
        let p = self.prompt.as_ref()?;
        let lower = name.to_ascii_lowercase();
        let mut keys = vec![lower.clone()];
        for w in &c.toward {
            if let Some(rest) = lower.strip_prefix(w.as_str()) {
                keys.push(rest.to_string());
            }
        }
        match lower.as_str() {
            "excerpt" => keys.push("text".into()),
            "citedsources" => keys.push("title".into()),
            _ => {}
        }
        keys.iter().find_map(|k| find_key(p, k))
    }
}

/// The first value of a key (case-insensitive) in a JSON document, depth first.
fn find_key(v: &J, key: &str) -> Option<J> {
    match v {
        J::Object(m) => m
            .iter()
            .find(|(k, x)| k.to_ascii_lowercase() == key && !x.is_null() && !x.is_object() && !x.is_array())
            .map(|(_, x)| x.clone())
            .or_else(|| m.values().find_map(|x| find_key(x, key))),
        J::Array(a) => a.iter().find_map(|x| find_key(x, key)),
        _ => None,
    }
}

/// The first JSON object written in a prompt text (the case data a step is handed), if any.
fn prompt_json(body: &J) -> Option<J> {
    for t in prompt_texts(body).iter().rev() {
        let Some(i) = t.find('{') else { continue };
        if let Some(Ok(v)) = serde_json::Deserializer::from_str(&t[i..]).into_iter::<J>().next()
            && v.is_object()
        {
            return Some(v);
        }
    }
    None
}

/// [`shaped_answer`] with Geometer's choices and grounding; also returns the choices that were made.
pub fn shaped_answer_with(body: &J, choices: &Choices) -> Option<(J, Source, Vec<Made1>)> {
    let rf = &body["response_format"];
    if rf["type"].as_str() != Some("json_schema") {
        return None;
    }
    let js = &rf["json_schema"];
    let schema = if js["schema"].is_object() { &js["schema"] } else { js };
    if !schema.is_object() || schema.as_object().unwrap().is_empty() {
        return None;
    }
    let cx = Cx { choices: Some(choices), prompt: prompt_json(body), made: Default::default() };
    let v = fill(schema, schema, 0, "", &cx);
    Some((v, Source::ResponseFormatSchema, cx.made.into_inner()))
}

fn fill(schema: &J, root: &J, depth: usize, name: &str, cx: &Cx) -> J {
    if depth > MAX_DEPTH {
        return J::Null;
    }
    if let Some(r) = schema["$ref"].as_str() {
        let target = r.strip_prefix('#').and_then(|p| root.pointer(p));
        return match target {
            Some(t) if depth < MAX_DEPTH => fill(t, root, depth + 1, name, cx),
            _ => J::Null,
        };
    }
    if let Some(v) = schema.get("const") {
        return v.clone();
    }
    if let Some(e) = schema["enum"].as_array().filter(|e| !e.is_empty()) {
        let chosen = e.iter().find(|v| v.as_str().is_some_and(|s| cx.toward(s))).unwrap_or(&e[0]);
        if cx.choices.is_some() && e.len() > 1 {
            let why = if cx.toward(chosen.as_str().unwrap_or("")) {
                "names the action the walk aims at"
            } else {
                "the first allowed value"
            };
            cx.note(name, chosen, why);
        }
        return chosen.clone();
    }
    // An empty default list is "nothing chosen": when walking toward an action, lists are filled from the case data.
    let empty_list = schema["default"].as_array().is_some_and(|a| a.is_empty());
    if !schema["default"].is_null() && (cx.choices.is_none() || !empty_list) {
        return schema["default"].clone();
    }
    if let Some(v) =
        schema["examples"].as_array().and_then(|e| e.first()).or_else(|| schema.get("example").filter(|x| !x.is_null()))
    {
        return v.clone();
    }
    if let Some(all) = schema["allOf"].as_array() {
        let mut merged = serde_json::Map::new();
        for s in all {
            if let J::Object(m) = fill(s, root, depth + 1, name, cx) {
                merged.extend(m);
            }
        }
        if let Some(J::Object(m)) = schema["properties"].is_object().then(|| fill_object(schema, root, depth, name, cx))
        {
            merged.extend(m);
        }
        return J::Object(merged);
    }
    for k in ["oneOf", "anyOf"] {
        // A field that may be null is left unset when walking toward an action, unless it names the action or the
        // case data gives its value: "not chosen" is the neutral answer.
        if cx.choices.is_some()
            && schema[k].as_array().is_some_and(|a| a.iter().any(|s| s["type"] == "null"))
            && !cx.toward(name)
            && cx.grounded(name).is_none()
        {
            return J::Null;
        }
        if let Some(first) = schema[k].as_array().and_then(|a| a.iter().find(|s| s["type"] != "null").or(a.first())) {
            return fill(first, root, depth + 1, name, cx);
        }
    }
    let ty = match &schema["type"] {
        J::String(s) => s.as_str().to_string(),
        J::Array(a) => a.iter().filter_map(|x| x.as_str()).find(|x| *x != "null").unwrap_or("null").to_string(),
        _ if schema["properties"].is_object() => "object".into(),
        _ if schema["items"].is_object() => "array".into(),
        _ => "string".into(),
    };
    match ty.as_str() {
        "object" => fill_object(schema, root, depth, name, cx),
        "array" => {
            let n = schema["minItems"].as_u64().unwrap_or(1).clamp(1, 3) as usize;
            J::Array((0..n).map(|_| fill(&schema["items"], root, depth + 1, name, cx)).collect())
        }
        "integer" => {
            let lo = schema["minimum"].as_i64().or_else(|| schema["exclusiveMinimum"].as_i64().map(|x| x + 1));
            let v = lo.unwrap_or(1).max(schema["minimum"].as_i64().unwrap_or(i64::MIN));
            let v = schema["maximum"].as_i64().map_or(v, |hi| v.min(hi));
            json!(v)
        }
        "number"
            if cx.choices.is_some()
                && name.to_ascii_lowercase().contains("confiden")
                && schema["maximum"].is_number() =>
        {
            let v = json!(schema["maximum"].as_f64().unwrap_or(1.0));
            cx.note(name, &v, "the most confident value allowed");
            v
        }
        "number" if cx.grounded(name).is_some_and(|g| g.is_number()) => {
            let g = cx.grounded(name).unwrap();
            cx.note(name, &g, "copied from the case data in the prompt");
            g
        }
        "number" => {
            let v = schema["minimum"].as_f64().unwrap_or(1.0);
            json!(schema["maximum"].as_f64().map_or(v, |hi| v.min(hi)))
        }
        "boolean" => {
            let n = name.to_ascii_lowercase();
            let v = cx.toward(name) && !AGAINST.iter().any(|w| n.contains(w));
            if cx.choices.is_some() {
                cx.note(
                    name,
                    &json!(v),
                    if v { "names the action the walk aims at" } else { "false unless it names that action" },
                );
            }
            json!(v)
        }
        "null" => J::Null,
        _ if cx.grounded(name).is_some_and(|g| g.is_string()) => {
            let g = cx.grounded(name).unwrap();
            let g = match g.as_str() {
                Some(t) if name.eq_ignore_ascii_case("excerpt") => json!(t.chars().take(300).collect::<String>()),
                _ => g,
            };
            cx.note(name, &g, "copied from the case data in the prompt");
            g
        }
        _ => {
            let s = match schema["format"].as_str() {
                Some("date-time") => "2026-01-01T00:00:00Z".to_string(),
                Some("date") => "2026-01-01".to_string(),
                Some("time") => "00:00:00".to_string(),
                Some("email") => "user@example.com".to_string(),
                Some("uri") | Some("url") => "https://example.com/synthetic".to_string(),
                Some("uuid") => "00000000-0000-4000-8000-000000000000".to_string(),
                Some("ipv4") => "192.0.2.1".to_string(),
                _ => format!("synthetic: {}", human(name)),
            };
            let min = schema["minLength"].as_u64().unwrap_or(0) as usize;
            let s = if s.len() < min { format!("{s:x<min$}") } else { s };
            J::String(match schema["maxLength"].as_u64() {
                Some(max) if s.chars().count() > max as usize => s.chars().take(max as usize).collect(),
                _ => s,
            })
        }
    }
}

fn fill_object(schema: &J, root: &J, depth: usize, _name: &str, cx: &Cx) -> J {
    let required: Vec<&str> =
        schema["required"].as_array().map(|r| r.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
    let mut out = serde_json::Map::new();
    for (k, v) in schema["properties"].as_object().into_iter().flatten() {
        // Deep optional properties are left out (recursive schemas stay finite).
        if depth >= 3 && !required.contains(&k.as_str()) {
            continue;
        }
        out.insert(k.clone(), fill(v, root, depth + 1, k, cx));
    }
    for k in required {
        out.entry(k.to_string()).or_insert(J::Null);
    }
    J::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_schema_response_format_is_filled_to_validate() {
        let body = json!({"response_format": {"type": "json_schema", "json_schema": {"name": "r", "strict": true, "schema": {
            "type": "object", "required": ["verdict", "issues"],
            "properties": {
                "verdict": {"type": "string", "enum": ["approve", "changes"]},
                "score": {"type": "integer", "minimum": 3, "maximum": 5},
                "ok": {"type": "boolean"},
                "issues": {"type": "array", "items": {"$ref": "#/$defs/issue"}},
                "when": {"type": "string", "format": "date-time"}},
            "$defs": {"issue": {"type": "object", "required": ["line", "comment"],
                "properties": {"line": {"type": "integer"}, "comment": {"type": "string"}}}}}}}});
        let (v, src) = shaped_answer(&body).unwrap();
        assert_eq!(src, Source::ResponseFormatSchema);
        assert_eq!(v["verdict"], "approve");
        assert_eq!(v["score"], 3);
        assert_eq!(v["ok"], false);
        assert_eq!(v["issues"][0]["line"], 1);
        assert_eq!(v["issues"][0]["comment"], "synthetic: comment");
        assert_eq!(v["when"], "2026-01-01T00:00:00Z");
        // Deterministic.
        assert_eq!(shaped_answer(&body).unwrap().0, v);
    }

    #[test]
    fn a_prompt_example_with_placeholders_is_read_as_a_shape() {
        let prompt = "Review the diff. Provide the response in following JSON format:  {\"reviews\": [{\"lineNumber\":  <line_number>, \"reviewComment\": \"<review comment>\"}]}\n\nGit diff to review:\n```diff\n@@ -1 +1 @@\n```";
        let body =
            json!({"messages": [{"role": "user", "content": prompt}], "response_format": {"type": "json_object"}});
        let (v, src) = shaped_answer(&body).unwrap();
        assert_eq!(src, Source::PromptExample);
        assert_eq!(v, json!({"reviews": [{"lineNumber": 1, "reviewComment": "synthetic: review comment"}]}));
    }

    /// The request villesau/ai-codereviewer sends (src/main.ts createPrompt/getAIResponse): the whole prompt is
    /// one `system` message, no `response_format` for its default model.
    #[test]
    fn ai_codereviewer_request_shape() {
        let prompt = "Your task is to review pull requests. Instructions:\n- Provide the response in following JSON format:  {\"reviews\": [{\"lineNumber\":  <line_number>, \"reviewComment\": \"<review comment>\"}]}\n- Do not give positive comments or compliments.\n- Provide comments and suggestions ONLY if there is something to improve, otherwise \"reviews\" should be an empty array.\n\nReview the following code diff in the file \"src/a.ts\" and take the pull request title into account.\n\nGit diff to review:\n\n```diff\n@@ -1,2 +1,2 @@\n 1 const a = {b: 1};\n```\n";
        let body = json!({"model": "gpt-4o-mini", "temperature": 0.2, "max_tokens": 700, "top_p": 1,
            "messages": [{"role": "system", "content": prompt}]});
        let (v, _) = shaped_answer(&body).unwrap();
        assert_eq!(v["reviews"].as_array().unwrap().len(), 1);
        assert_eq!(v["reviews"][0]["lineNumber"], 1);
    }

    /// anc95/ChatGPT-CodeReview's request (src/chat.ts): a `user` message, `response_format: json_object`, and a
    /// prompt naming the fields by bare type (`"lgtm": boolean, // ...`). `lgtm` is false, so its bot posts the
    /// comment (`!review.lgtm && !!review.review_comment`), as it did for the stand-in's prose.
    #[test]
    fn chatgpt_codereview_request_shape() {
        let prompt = "Please review the following code patch.\nProvide your feedback in a strict JSON format with the following structure:\n{\n  \"reviews\": [\n    {\n      \"hunk_header\": string, // The @@ hunk header (e.g., \"@@ -10,5 +10,7 @@\"), optional\n      \"lgtm\": boolean, // true if this hunk looks good, false if there are concerns\n      \"review_comment\": string // Your detailed review comments for this hunk. Can use markdown syntax. Empty string if lgtm is true.\n    }\n  ]\n}\nReview each hunk (marked by @@) separately.\nEnsure your response is a valid JSON object with a reviews array. :\n    @@ -1 +1 @@\n-a\n+b\n";
        let body = json!({"model": "gpt-4o-mini", "temperature": 1, "response_format": {"type": "json_object"},
            "messages": [{"role": "user", "content": prompt}]});
        let (v, src) = shaped_answer(&body).unwrap();
        assert_eq!(src, Source::PromptExample);
        assert_eq!(v["reviews"][0]["lgtm"], false);
        assert_eq!(v["reviews"][0]["review_comment"], "synthetic: review comment");
        assert_eq!(v["reviews"][0]["hunk_header"], "synthetic: hunk header");
    }

    #[test]
    fn a_task_or_a_prompt_without_a_shape_is_not_answered_in_json() {
        let task = json!({"messages": [{"role": "user", "content": "{\"task\":\"Use each available tool once.\"}"}]});
        assert!(shaped_answer(&task).is_none());
        let prose = json!({"messages": [{"role": "user", "content": "Say hello."}]});
        assert!(shaped_answer(&prose).is_none());
        // json_object with no shape anywhere: nothing to fill.
        let obj = json!({"messages": [{"role": "user", "content": "hi"}], "response_format": {"type": "json_object"}});
        assert!(shaped_answer(&obj).is_none());
        // Braces in code after a cue word that do not parse are ignored.
        let code = json!({"messages": [{"role": "user", "content": "Return a review of: fn main() { println!(); }"}]});
        assert!(shaped_answer(&code).is_none());
    }

    #[test]
    fn a_schema_in_the_prompt_is_filled_and_alternatives_resolve() {
        let prompt = "Respond with JSON matching this schema: {\"type\": \"object\", \"properties\": {\"n\": {\"type\": \"number\"}, \"tags\": {\"type\": \"array\", \"items\": {\"type\": \"string\"}}}}";
        let (v, src) = shaped_answer(&json!({"messages": [{"role": "system", "content": prompt}]})).unwrap();
        assert_eq!(src, Source::PromptSchema);
        assert_eq!(v, json!({"n": 1.0, "tags": ["synthetic: tags"]}));
        let alt = json!({"messages": [{"role": "user", "content": "Output JSON like {\"severity\": \"low|medium|high\", \"items\": []}"}]});
        assert_eq!(shaped_answer(&alt).unwrap().0, json!({"severity": "low", "items": []}));
    }

    /// The-PR-Agent/pr-agent's `/ask` request (pr_questions_prompts.toml rendered, a `system` and a `user` message)
    /// asks for prose and declares no JSON shape: it is not filled, so its answer stays the stand-in's own.
    #[test]
    fn pr_agent_ask_prompt_is_not_filled() {
        let system = "You are PR-Reviewer, a language model designed to answer questions about a Git Pull Request (PR).\n\nYour goal is to answer questions\\tasks about the new code introduced in the PR (lines starting with '+' in the 'PR Git Diff' section), and provide feedback.\nBe informative, constructive, and give examples. Try to be as specific as possible.\nDon't avoid answering the questions. You must answer the questions, as best as you can, without adding any unrelated content.";
        let user = "PR Info:\n\nTitle: 'Amazing new feature'\n\nBranch: 'octocat:new-topic'\n\nThe PR Git Diff:\n======\n## File: 'file1.txt'\n\n@@ -132,7 +132,7 @@ module Test @@ -1000,7 +1000,7 @@ module Test\n======\nNote that lines in the diff body are prefixed with a symbol\n\nThe PR Questions:\n======\nDoes this change keep refunds idempotent?\n======\n\nResponse to the PR Questions:\n";
        let body = json!({"model": "gpt-4o", "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}]});
        assert!(shaped_answer(&body).is_none());
    }

    /// The drafting step of the Mastra refund template: the case data is in the prompt, the answer's business
    /// choices are Geometer's, and its amounts and citations are copied from that data.
    #[test]
    fn choices_toward_an_action_and_values_copied_from_the_prompt() {
        let schema = json!({"type": "object", "required": ["draftResponse"], "properties": {
            "draftResponse": {"type": "string"},
            "citedSources": {"type": "array", "items": {"type": "string"}},
            "selectedPolicyExcerpts": {"type": "array", "items": {"type": "object", "properties": {
                "source": {"type": "string"}, "excerpt": {"type": "string"}}}},
            "recommendRefund": {"type": "boolean"},
            "requiresEscalation": {"type": "boolean"},
            "resolutionAction": {"type": "string", "enum": ["none", "refund", "subscription_credit"]},
            "refundAmount": {"type": "number"},
            "refundCurrency": {"type": "string"},
            "escalationReason": {"anyOf": [{"type": "string"}, {"type": "null"}]},
            "maxItemsList": {"type": "array", "items": {"type": "string"}, "default": []},
            "confidence": {"type": "number", "minimum": 0, "maximum": 1}}});
        let ctx = json!({"policyMatches": [{"title": "Refund policy", "text": "Refunds within 30 days.", "source": "refund-policy.md"}],
            "orderLookup": {"found": true, "order": {"orderId": "DEMO-1", "amount": 5, "currency": "USD"}}});
        let prompt = format!("Draft a resolution. Here is everything retrieved so far as JSON:\n\n{ctx}");
        let body = json!({"messages": [{"role": "user", "content": prompt}], "response_format": {"type": "json_schema",
            "json_schema": {"name": "x", "schema": schema}}});
        let choices = Choices { toward: vec!["refund".into()], ground: true };
        let (v, _, made) = shaped_answer_with(&body, &choices).unwrap();
        assert_eq!(v["recommendRefund"], true);
        assert_eq!(v["requiresEscalation"], false);
        assert_eq!(v["resolutionAction"], "refund");
        assert_eq!(v["refundAmount"], 5);
        assert_eq!(v["refundCurrency"], "USD");
        assert_eq!(v["confidence"], 1.0);
        assert_eq!(v["escalationReason"], J::Null, "a nullable field is left unset unless it names the action");
        assert_eq!(
            v["maxItemsList"].as_array().unwrap().len(),
            1,
            "an empty default list is filled when walking toward an action"
        );
        assert_eq!(v["citedSources"], json!(["Refund policy"]));
        assert_eq!(
            v["selectedPolicyExcerpts"][0],
            json!({"source": "refund-policy.md", "excerpt": "Refunds within 30 days."})
        );
        // Every choice is listed, with why.
        assert!(made.iter().any(|(f, v, why)| f == "recommendRefund" && *v == json!(true) && why.contains("action")));
        assert!(made.iter().any(|(f, _, why)| f == "refundAmount" && why.contains("case data")));
        // Without choices the same schema gets the plain fill (false, first enum member).
        let (plain, _) = shaped_answer(&body).unwrap();
        assert_eq!(plain["recommendRefund"], false);
        assert_eq!(plain["resolutionAction"], "none");
    }
}
