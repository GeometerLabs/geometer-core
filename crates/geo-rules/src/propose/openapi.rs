//! OpenAPI 3 request-body constraints -> candidate rules on the table the
//! operation writes. A body sent to `POST /orders` or `PATCH
//! /orders/{order_id}` is bound to the table named like its collection
//! (`orders`, or its singular), in the one store that has it; a property is
//! bound to the column of the same name. That binding is inferred from names
//! and stated in each source's excerpt; an operation or property without
//! such a table or column is rejected as unbound, never guessed further.
//!
//! `required` (non-nullable) becomes not-null, `enum` a value domain,
//! `minimum`/`maximum` one-sided bounds (exclusive bounds only on integers).
//! Keywords no family expresses (`pattern`, lengths, `multipleOf`) are
//! rejected as unsupported. The API may or may not enforce its schema, so
//! these sources are never marked enforced.

use super::*;
use geo_contracts::json::Json;

fn get<'a>(j: &'a Json, k: &str) -> Option<&'a Json> {
    match j {
        Json::Obj(m) => m.get(k),
        _ => None,
    }
}

fn str_of(j: Option<&Json>) -> Option<&str> {
    match j {
        Some(Json::Str(s)) => Some(s),
        _ => None,
    }
}

/// Follow `$ref`s, keeping the JSON pointer of the schema reached.
fn deref<'a>(doc: &'a Json, mut s: &'a Json, mut at: Vec<String>) -> (&'a Json, Vec<String>) {
    for _ in 0..8 {
        let Some(r) = str_of(get(s, "$ref")) else { break };
        let Some(p) = r.strip_prefix("#/") else { break };
        let path: Vec<String> = p.split('/').map(|k| k.replace("~1", "/").replace("~0", "~")).collect();
        match path.iter().try_fold(doc, |cur, k| get(cur, k)) {
            Some(t) => {
                s = t;
                at = path;
            }
            None => break,
        }
    }
    (s, at)
}

/// Best-effort line of a pointer: each key found in order, as `"key"` (JSON)
/// or `key:` (YAML), after the previous one.
fn line_of(text: &str, at: &[String]) -> Option<u32> {
    let lines: Vec<&str> = text.lines().collect();
    let mut from = 0usize;
    let mut found = None;
    for k in at {
        let (q, y) = (format!("\"{k}\""), format!("{k}:"));
        let hit = (from..lines.len()).find(|&i| {
            let l = lines[i].trim_start();
            l.starts_with(&q) || l.starts_with(&y) || l.starts_with(&format!("'{k}'"))
        })?;
        found = Some(hit as u32 + 1);
        from = hit + 1;
    }
    found
}

fn pointer(at: &[String]) -> String {
    format!("#/{}", at.iter().map(|k| k.replace('~', "~0").replace('/', "~1")).collect::<Vec<_>>().join("/"))
}

fn value(j: &Json) -> Option<Value> {
    match j {
        Json::Null => None,
        j => Some(canonical_number(&Value::from_plain_json(j))),
    }
}

/// The collection an operation writes: the last literal path segment.
fn collection(path: &str) -> Option<&str> {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    segs.iter().rev().find(|s| !s.starts_with('{')).copied()
}

fn singular(s: &str) -> String {
    if let Some(x) = s.strip_suffix("ies") {
        format!("{x}y")
    } else if let Some(x) = s.strip_suffix("ses") {
        format!("{x}s")
    } else {
        s.strip_suffix('s').unwrap_or(s).to_string()
    }
}

/// Analyze one OpenAPI document (already parsed; `text` locates lines).
pub fn analyze(doc: &Json, text: &str, path: &str, cat: &Catalog) -> Found {
    let mut found = Found::default();
    let src = |at: &[String], excerpt: String| {
        source(path, line_of(text, at), "openapi-schema", RuleBasis::DeclaredConstraint, excerpt)
    };
    let Some(Json::Obj(paths)) = get(doc, "paths") else { return found };
    for (route, item) in paths {
        let (item, item_at) = deref(doc, item, vec!["paths".into(), route.clone()]);
        for method in ["post", "put", "patch"] {
            let Some(op) = get(item, method) else { continue };
            let Some(schema) = ["application/json", "application/x-www-form-urlencoded"]
                .iter()
                .find_map(|ct| {
                    get(op, "requestBody").and_then(|b| get(b, "content")).and_then(|c| get(c, ct)).map(|c| (ct, c))
                })
                .and_then(|(ct, c)| get(c, "schema").map(|s| (ct, s)))
            else {
                continue;
            };
            let body_at: Vec<String> = item_at
                .iter()
                .cloned()
                .chain([
                    method.to_string(),
                    "requestBody".into(),
                    "content".into(),
                    schema.0.to_string(),
                    "schema".into(),
                ])
                .collect();
            let (schema, schema_at) = deref(doc, schema.1, body_at);
            let Some(Json::Obj(props)) = get(schema, "properties") else { continue };
            let required: Vec<&str> = match get(schema, "required") {
                Some(Json::Arr(xs)) => xs.iter().filter_map(|x| str_of(Some(x))).collect(),
                _ => vec![],
            };
            let what = format!("{} {route}", method.to_ascii_uppercase());
            // Constraints this body declares, before binding.
            let mut wanted: Vec<(String, Vec<String>, String, RuleBody)> = vec![];
            let mut unsupported: Vec<(Vec<String>, String, String)> = vec![];
            for (prop, ps) in props {
                let prop_at: Vec<String> =
                    schema_at.iter().cloned().chain(["properties".into(), prop.clone()]).collect();
                let (ps, prop_at) = deref(doc, ps, prop_at);
                let at = |k: &str| prop_at.iter().cloned().chain([k.to_string()]).collect::<Vec<_>>();
                let nullable = matches!(get(ps, "nullable"), Some(Json::Bool(true)))
                    || matches!(get(ps, "type"), Some(Json::Arr(ts)) if ts.contains(&Json::Str("null".into())));
                let ty = str_of(get(ps, "type")).unwrap_or("");
                // Placeholders: ns/column are filled once the table is bound.
                if required.contains(&prop.as_str()) && !nullable {
                    wanted.push((
                        prop.clone(),
                        schema_at.iter().cloned().chain(["required".into()]).collect(),
                        format!("{what} body: {prop} required"),
                        RuleBody::NotNull { ns: String::new(), column: prop.clone() },
                    ));
                }
                if let Some(Json::Arr(xs)) = get(ps, "enum") {
                    wanted.push((
                        prop.clone(),
                        at("enum"),
                        format!("{what} body: {prop} enum"),
                        RuleBody::ValueDomain {
                            ns: String::new(),
                            column: prop.clone(),
                            allowed: xs.iter().filter_map(value).collect(),
                        },
                    ));
                }
                for (k, is_min) in [("minimum", true), ("maximum", false)] {
                    let Some(n) = get(ps, k).and_then(value) else { continue };
                    let ek = if is_min { "exclusiveMinimum" } else { "exclusiveMaximum" };
                    // 3.0: a boolean flag on the bound; 3.1: its own number.
                    let exclusive = matches!(get(ps, ek), Some(Json::Bool(true)));
                    let bound = if exclusive {
                        match (ty, n.as_i128()) {
                            ("integer", Some(i)) => Some(Value::int(if is_min { i + 1 } else { i - 1 })),
                            _ => {
                                unsupported.push((
                                    at(ek),
                                    prop.clone(),
                                    format!(
                                        "{k} {} exclusive on a non-integer has no inclusive equivalent",
                                        String::from_utf8_lossy(&n.encode())
                                    ),
                                ));
                                None
                            }
                        }
                    } else {
                        Some(n)
                    };
                    if let Some(b) = bound {
                        let (min, max) = if is_min { (Some(b), None) } else { (None, Some(b)) };
                        wanted.push((
                            prop.clone(),
                            at(k),
                            format!("{what} body: {prop} {k}"),
                            RuleBody::NumericBound { ns: String::new(), column: prop.clone(), min, max },
                        ));
                    }
                }
                for k in ["exclusiveMinimum", "exclusiveMaximum"] {
                    // 3.1 form only (a number); the 3.0 boolean flag is handled with its bound.
                    if let Some(n) = get(ps, k).filter(|j| matches!(j, Json::Num(_))).and_then(value) {
                        let is_min = k == "exclusiveMinimum";
                        match (ty, n.as_i128()) {
                            ("integer", Some(i)) => {
                                let b = Value::int(if is_min { i + 1 } else { i - 1 });
                                let (min, max) = if is_min { (Some(b), None) } else { (None, Some(b)) };
                                wanted.push((
                                    prop.clone(),
                                    at(k),
                                    format!("{what} body: {prop} {k}"),
                                    RuleBody::NumericBound { ns: String::new(), column: prop.clone(), min, max },
                                ));
                            }
                            _ => unsupported.push((
                                at(k),
                                prop.clone(),
                                format!("{k} on a non-integer has no inclusive equivalent"),
                            )),
                        }
                    }
                }
                for k in ["pattern", "minLength", "maxLength", "multipleOf", "minItems", "maxItems", "uniqueItems"] {
                    if get(ps, k).is_some() {
                        unsupported.push((at(k), prop.clone(), format!("{k} has no rule family")));
                    }
                }
            }
            if wanted.is_empty() && unsupported.is_empty() {
                continue;
            }
            // Bind the body to one table.
            let coll = collection(route).unwrap_or("");
            let mut tables = cat.tables_named(coll);
            if tables.is_empty() && !coll.is_empty() {
                tables = cat.tables_named(&singular(coll));
            }
            let target = match tables.as_slice() {
                [(svc, t)] => Ok(format!("{svc}.{t}")),
                [] => Err(format!("{what}: no table named {coll} (or {}) in any store", singular(coll))),
                many => Err(format!(
                    "{what}: {coll} names tables in several stores ({})",
                    many.iter().map(|(s, t)| format!("{s}.{t}")).collect::<Vec<_>>().join(", ")
                )),
            };
            for (at, prop, detail) in unsupported {
                let subject =
                    target.as_ref().map(|ns| format!("{ns}.{prop}")).unwrap_or_else(|_| format!("{what} {prop}"));
                found.reject(
                    src(&at, format!("{what} body: {} ({})", prop, pointer(&at))),
                    RejectionClass::UnsupportedSemantics,
                    subject,
                    detail,
                );
            }
            for (prop, at, excerpt, body) in wanted {
                let ns = match &target {
                    Ok(ns) => ns.clone(),
                    Err(why) => {
                        found.reject(
                            src(&at, format!("{excerpt} ({})", pointer(&at))),
                            RejectionClass::Unbound,
                            format!("{what} {prop}"),
                            why.clone(),
                        );
                        continue;
                    }
                };
                let (_, _, table) = cat.table(&ns).expect("bound above");
                if !table.columns.contains_key(&prop) {
                    found.reject(
                        src(&at, format!("{excerpt} ({})", pointer(&at))),
                        RejectionClass::Unbound,
                        format!("{ns}.{prop}"),
                        format!("request field {prop} of {what} is not stored under that name in {ns}"),
                    );
                    continue;
                }
                let body = match body {
                    RuleBody::NotNull { column, .. } => RuleBody::NotNull { ns: ns.clone(), column },
                    RuleBody::ValueDomain { column, allowed, .. } => {
                        RuleBody::ValueDomain { ns: ns.clone(), column, allowed }
                    }
                    RuleBody::NumericBound { column, min, max, .. } => {
                        RuleBody::NumericBound { ns: ns.clone(), column, min, max }
                    }
                    other => other,
                };
                let excerpt = format!("{excerpt} ({}; bound by name to {ns}.{prop})", pointer(&at));
                found.proposals.push(Proposal::new(body, vec![], src(&at, excerpt)));
            }
        }
    }
    found
}
