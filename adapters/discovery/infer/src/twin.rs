//! Twins (ADR-0053 decision 7, slice M5): pack data learned from recorded calls.
//!
//! A recording is the JSON lines `geo mcp record` writes (MCP `tools/list` and `tools/call`, or HTTP requests and
//! responses of an internal REST service). [`learn`] turns recordings into a provider description in the existing
//! format (`providers::Provider`: `mcp_tools` or `operations`, each with the same `behaviour` words the compiled-in
//! descriptions use, and a `seed`) plus a small pack around it (starter rules, a ledger view). It adds no engine: the
//! recording double that runs the Stripe and Adyen packs runs a twin.
//!
//! What is inferred, and from what:
//! - **resources**: an object with an id field in a result, and the collection a tool's name or a path names;
//! - **reads and changes**: HTTP method, annotations the server listed, the tool's name, and, when those do not say,
//!   whether a later read shows a difference;
//! - **which fields a change touches**: the arguments, and the fields that differ from the version seen before;
//! - **create and list operations**: a result with a new id, a result that is a list of resources;
//! - **seeds**: the resources the recording saw that its own changes did not make.
//!
//! It is learned, not known: the label says "learned from N recorded calls on <date>", and a call the recording does
//! not cover is answered "not simulated: not in the recording" and never invented.

use crate::mcp_class::{self, Class};
use serde_json::{Map, Value as J, json};
use std::collections::{BTreeMap, BTreeSet};

type Obj = Map<String, J>;

pub const UNSEEN: &str = "not simulated: not in the recording";
const READ_VERBS: &[&str] =
    &["list", "get", "fetch", "find", "search", "read", "show", "query", "describe", "retrieve"];
const VERBS: &[&str] = &[
    "list", "get", "create", "update", "delete", "fetch", "find", "search", "add", "new", "read", "show", "remove",
    "cancel", "set", "put", "post", "patch", "query", "describe", "make", "modify", "edit", "retrieve",
];

// ------------------------------------------------------------------------------------------------ words

fn words(name: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        cur.push(c.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn singular(w: &str) -> String {
    if let Some(s) = w.strip_suffix("ies") {
        format!("{s}y")
    } else if w.ends_with("sses") || w.ends_with("xes") {
        w[..w.len() - 2].to_string()
    } else if w.ends_with('s') && !w.ends_with("ss") && w.len() > 1 {
        w[..w.len() - 1].to_string()
    } else {
        w.to_string()
    }
}

fn plural(w: &str) -> String {
    let b = w.as_bytes();
    if w.ends_with('s') {
        w.to_string()
    } else if w.ends_with('y') && b.len() > 1 && !b"aeiou".contains(&b[b.len() - 2]) {
        format!("{}ies", &w[..w.len() - 1])
    } else if w.ends_with("sh") || w.ends_with("ch") || w.ends_with('x') {
        format!("{w}es")
    } else {
        format!("{w}s")
    }
}

/// `create_refund` and `list_refunds` and `getRefundById` all name `refunds`.
fn noun_collection(name: &str) -> Option<String> {
    let mut ws = words(name);
    while ws.first().is_some_and(|w| VERBS.contains(&w.as_str())) {
        ws.remove(0);
    }
    if let Some(i) = ws.iter().position(|w| w == "by") {
        ws.truncate(i);
    }
    let last = ws.pop()?;
    ws.push(plural(&singular(&last)));
    Some(ws.join("_"))
}

fn verb_of(name: &str) -> String {
    words(name).first().cloned().unwrap_or_default()
}

fn key_text(v: &J) -> Option<String> {
    match v {
        J::String(s) => Some(s.clone()),
        J::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

// ------------------------------------------------------------------------------------------------ shapes

fn id_field_of(o: &Obj, coll: &str) -> Option<String> {
    let s = singular(coll);
    ["id", "uuid", &format!("{s}_id"), &format!("{s}Id"), "reference", "key"]
        .into_iter()
        .find(|k| o.get(*k).and_then(key_text).is_some())
        .map(String::from)
}

/// A result that is one resource (`{"id": ..}`), or one resource under one key (`{"order": {"id": ..}}`).
fn as_resource(payload: &J, coll: &str) -> Option<(Obj, Option<String>)> {
    let o = payload.as_object()?;
    if id_field_of(o, coll).is_some() {
        return Some((o.clone(), None));
    }
    let objs: Vec<(&String, &Obj)> = o.iter().filter_map(|(k, v)| v.as_object().map(|x| (k, x))).collect();
    match objs.as_slice() {
        [(k, x)] if id_field_of(x, coll).is_some() => Some(((*x).clone(), Some((*k).clone()))),
        _ => None,
    }
}

/// A result that is a list of resources: a bare array, or an object with one array of objects.
fn as_list(payload: &J) -> Option<(Vec<Obj>, Option<String>)> {
    let objs = |a: &Vec<J>| -> Option<Vec<Obj>> { a.iter().map(|x| x.as_object().cloned()).collect() };
    match payload {
        J::Array(a) => objs(a).map(|v| (v, None)),
        J::Object(o) => {
            let arrays: Vec<(&String, Vec<Obj>)> =
                o.iter().filter_map(|(k, v)| v.as_array().and_then(objs).map(|a| (k, a))).collect();
            match arrays.as_slice() {
                [(k, a)] => Some((a.clone(), Some((*k).clone()))),
                _ => None,
            }
        }
        _ => None,
    }
}

/// What a tool call or a request returned, as a value: structured content, else JSON text.
fn payload_of_result(result: &J) -> J {
    if let Some(s) = result.get("structuredContent").filter(|s| !s.is_null()) {
        return s.clone();
    }
    result["content"]
        .as_array()
        .and_then(|c| c.iter().find_map(|x| x["text"].as_str()))
        .and_then(|t| serde_json::from_str::<J>(t).ok())
        .unwrap_or(J::Null)
}

// ------------------------------------------------------------------------------------------------- calls

#[derive(Clone, Debug)]
struct Call {
    /// A tool name, or `METHOD /template/{param}`.
    op: String,
    method: String,
    template: String,
    args: Obj,
    out: J,
    failed: bool,
    status: u16,
}

fn looks_like_id(s: &str) -> bool {
    !s.is_empty()
        && (s.bytes().all(|b| b.is_ascii_digit())
            || (s.len() == 36 && s.matches('-').count() == 4)
            || (s.bytes().any(|b| b.is_ascii_digit()) && s.contains(['_', '-']) && !s.contains('.')))
}

fn walk_ids(v: &J, out: &mut BTreeSet<String>) {
    match v {
        J::Object(o) => {
            for (k, x) in o {
                if k == "id" || k.ends_with("_id") {
                    out.extend(key_text(x));
                }
                walk_ids(x, out);
            }
        }
        J::Array(a) => a.iter().for_each(|x| walk_ids(x, out)),
        _ => {}
    }
}

fn parse_calls(recordings: &[(String, Vec<J>)]) -> (Vec<Call>, BTreeMap<String, J>) {
    let mut listed: BTreeMap<String, J> = BTreeMap::new();
    let mut raw: Vec<&J> = vec![];
    for (_, lines) in recordings {
        for l in lines {
            match l["kind"].as_str() {
                Some("tools/list") => {
                    for t in l["tools"].as_array().into_iter().flatten() {
                        if let Some(n) = t["name"].as_str() {
                            listed.insert(n.to_string(), t.clone());
                        }
                    }
                }
                Some("tools/call" | "http") => raw.push(l),
                _ => {}
            }
        }
    }
    // Ids the service handed out, so a path segment that is one can be told from a word.
    let mut ids = BTreeSet::new();
    for l in &raw {
        let p = if l["kind"] == "http" { l["response"].clone() } else { payload_of_result(&l["result"]) };
        walk_ids(&p, &mut ids);
    }
    let calls = raw
        .into_iter()
        .map(|l| {
            if l["kind"] == "http" {
                let method = l["method"].as_str().unwrap_or("GET").to_ascii_uppercase();
                let mut args: Obj = l["request"].as_object().cloned().unwrap_or_default();
                let mut prev = String::new();
                let mut template = vec![];
                for seg in l["path"].as_str().unwrap_or("/").split('/').filter(|s| !s.is_empty()) {
                    if ids.contains(seg) || looks_like_id(seg) {
                        let name = if prev.is_empty() { "id".to_string() } else { format!("{}_id", singular(&prev)) };
                        args.insert(name.clone(), json!(seg));
                        template.push(format!("{{{name}}}"));
                    } else {
                        template.push(seg.to_string());
                        prev = seg.to_string();
                    }
                }
                // A query narrows a read; on a change it is not part of the resource.
                let query =
                    if matches!(method.as_str(), "GET" | "HEAD") { l["query"].as_str().unwrap_or("") } else { "" };
                for kv in query.split('&').filter(|s| !s.is_empty()) {
                    if let Some((k, v)) = kv.split_once('=') {
                        args.entry(k.to_string()).or_insert_with(|| json!(v));
                    }
                }
                let template = format!("/{}", template.join("/"));
                let status = l["status"].as_u64().unwrap_or(0) as u16;
                Call {
                    op: format!("{method} {template}"),
                    method,
                    template,
                    args,
                    out: l["response"].clone(),
                    failed: status >= 400 || status == 0,
                    status,
                }
            } else {
                let failed = !l["error"].is_null() || l["result"]["isError"] == true;
                Call {
                    op: l["tool"].as_str().unwrap_or("").to_string(),
                    method: String::new(),
                    template: String::new(),
                    args: l["arguments"].as_object().cloned().unwrap_or_default(),
                    out: payload_of_result(&l["result"]),
                    failed,
                    status: 0,
                }
            }
        })
        .filter(|c| !c.op.is_empty())
        .collect();
    (calls, listed)
}

// ---------------------------------------------------------------------------------------------- inference

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Create,
    List,
    Get,
    Update,
    Delete,
    Other,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Kind::Create => "create",
            Kind::List => "list",
            Kind::Get => "get",
            Kind::Update => "update",
            Kind::Delete => "delete",
            Kind::Other => "other",
        }
    }
}

#[derive(Debug)]
struct Plan {
    name: String,
    method: String,
    template: String,
    kind: Kind,
    changing: bool,
    collection: String,
    id_arg: Option<String>,
    id_field: String,
    touches: BTreeSet<String>,
    arg_keys: BTreeSet<String>,
    item_keys: BTreeSet<String>,
    /// Fields of a created resource that the request did not give.
    defaults: Obj,
    wrapper: Option<String>,
    envelope: Option<J>,
    ids: Vec<String>,
    status: u16,
    recorded: Vec<J>,
    prefix: Option<String>,
    /// The recorded ids of what a create made were whole numbers.
    int_ids: bool,
    /// Fields the service set by itself on a change (not in the arguments): a constant, `${now}` for a time, or
    /// `None` when different changes gave different values and none can be told.
    service_set: BTreeMap<String, Option<J>>,
}

/// An ISO 8601 date and time, as services write `created_at` and `updated_at`.
fn is_timestamp(v: &J) -> bool {
    v.as_str().is_some_and(|s| {
        let b = s.as_bytes();
        b.len() >= 16
            && b[..4].iter().all(u8::is_ascii_digit)
            && b[4] == b'-'
            && b[7] == b'-'
            && (b[10] == b'T' || b[10] == b' ')
            && b[13] == b':'
    })
}

fn obj_diff(old: &Obj, new: &Obj) -> BTreeSet<String> {
    new.iter().filter(|(k, v)| old.get(*k) != Some(*v)).map(|(k, _)| k.clone()).collect()
}

/// Does a read of the same thing, before and after a call, differ? (Reads are compared by operation and arguments.)
fn shows_difference(calls: &[Call], i: usize, reads: &BTreeSet<String>) -> bool {
    let key = |c: &Call| format!("{}|{}", c.op, J::Object(c.args.clone()));
    for j in 0..i {
        if calls[j].failed || !reads.contains(&calls[j].op) {
            continue;
        }
        for k in i + 1..calls.len() {
            if !calls[k].failed && key(&calls[k]) == key(&calls[j]) && calls[k].out != calls[j].out {
                return true;
            }
        }
    }
    false
}

/// Learn a twin from recordings: `(id, lines)` in the order they were made. `date` is `YYYY-MM-DD`.
pub fn learn(name: &str, recordings: &[(String, Vec<J>)], date: &str) -> Result<J, String> {
    let (calls, listed) = parse_calls(recordings);
    let n = calls.len();
    if n == 0 {
        return Err("those recordings hold no tool calls or requests, so there is nothing to learn from. Record a session first with `geo mcp record`.".into());
    }
    let rest = calls.iter().any(|c| !c.method.is_empty());
    // Which operations are plainly reads: a GET, an annotation, or a name that says so.
    let mut reads: BTreeSet<String> = BTreeSet::new();
    for c in &calls {
        let is_read = if rest {
            matches!(c.method.as_str(), "GET" | "HEAD")
        } else {
            let t = listed.get(&c.op);
            let tool =
                mcp_class::tool_of(&c.op, t.and_then(|t| t.get("annotations")), t.and_then(|t| t.get("inputSchema")));
            match mcp_class::classify(&tool).0 {
                Class::Reading => true,
                Class::Changing => false,
                Class::Unknown => READ_VERBS.contains(&verb_of(&c.op).as_str()),
            }
        };
        if is_read {
            reads.insert(c.op.clone());
        }
    }

    let mut plans: Vec<Plan> = vec![];
    // The latest version of each resource the recording saw, and the first (the seed).
    let mut known: BTreeMap<(String, String), Obj> = BTreeMap::new();
    let mut created: BTreeSet<(String, String)> = BTreeSet::new();
    let mut seeds: BTreeMap<String, Vec<Obj>> = BTreeMap::new();
    let mut notes: Vec<String> = vec![];

    for (i, c) in calls.iter().enumerate() {
        if c.failed {
            continue;
        }
        let existing = plans.iter().position(|p| p.name == c.op);
        // A POST to an action on one resource (`/orders/{order_id}/cancel`) that answers with that same resource, changed,
        // is an update of it, not the creation of a "cancel".
        let action = if rest && existing.is_none() { action_target(c, &known) } else { None };
        let coll = match (existing, &action) {
            (Some(x), _) => plans[x].collection.clone(),
            (None, Some(a)) => a.clone(),
            (None, None) => collection_for(c, &calls, &listed),
        };
        let list = as_list(&c.out);
        let res = as_resource(&c.out, &coll);
        let verb = verb_of(&c.op);
        let (kind, wrapper, envelope) = match existing {
            Some(x) => (plans[x].kind, plans[x].wrapper.clone(), plans[x].envelope.clone()),
            None => {
                let is_read = reads.contains(&c.op);
                let kind = if rest {
                    rest_kind(c, list.is_some(), res.is_some())
                } else if list.is_some() && (is_read || READ_VERBS.contains(&verb.as_str())) {
                    Kind::List
                } else if let Some((r, _)) = &res {
                    let rid = id_field_of(r, &coll).and_then(|f| r.get(&f).and_then(key_text)).unwrap_or_default();
                    let id_in_args = c.args.values().filter_map(key_text).any(|v| v == rid);
                    if is_read {
                        Kind::Get
                    } else if verb == "create" || verb == "add" || verb == "new" {
                        Kind::Create
                    } else if id_in_args || verb == "update" || verb == "set" || verb == "edit" || verb == "modify" {
                        Kind::Update
                    } else if verb == "delete" || verb == "remove" {
                        Kind::Delete
                    } else {
                        Kind::Create
                    }
                } else if list.is_some() {
                    Kind::List
                } else {
                    Kind::Other
                };
                // A tool nothing else says changes anything counts as one only if a later read shows it.
                let kind = if !rest
                    && !reads.contains(&c.op)
                    && mcp_class::classify(&mcp_class::tool_of(
                        &c.op,
                        listed.get(&c.op).and_then(|t| t.get("annotations")),
                        listed.get(&c.op).and_then(|t| t.get("inputSchema")),
                    ))
                    .0 == Class::Unknown
                    && !shows_difference(&calls, i, &reads)
                {
                    notes.push(format!(
                        "{} was not shown to change anything in the recording, so it is answered as a read",
                        c.op
                    ));
                    reads.insert(c.op.clone());
                    if res.is_some() {
                        Kind::Get
                    } else if list.is_some() {
                        Kind::List
                    } else {
                        Kind::Other
                    }
                } else {
                    kind
                };
                (
                    kind,
                    res.as_ref().and_then(|r| r.1.clone()),
                    list.as_ref().and_then(|l| l.1.clone()).map(|k| json!(k)),
                )
            }
        };
        let kind = if action.is_some() { Kind::Update } else { kind };
        let changing = !(matches!(kind, Kind::List | Kind::Get) || kind == Kind::Other && reads.contains(&c.op));
        let ix = match existing {
            Some(x) => x,
            None => {
                plans.push(Plan {
                    name: c.op.clone(),
                    method: c.method.clone(),
                    template: c.template.clone(),
                    kind,
                    changing,
                    collection: coll.clone(),
                    id_arg: None,
                    id_field: "id".into(),
                    touches: BTreeSet::new(),
                    arg_keys: BTreeSet::new(),
                    item_keys: BTreeSet::new(),
                    defaults: Obj::new(),
                    wrapper: wrapper.clone(),
                    envelope: envelope.clone(),
                    ids: vec![],
                    status: c.status,
                    recorded: vec![],
                    prefix: None,
                    int_ids: false,
                    service_set: BTreeMap::new(),
                });
                plans.len() - 1
            }
        };
        let p = &mut plans[ix];
        p.arg_keys.extend(c.args.keys().cloned());
        let observe = |known: &mut BTreeMap<(String, String), Obj>,
                       created: &BTreeSet<(String, String)>,
                       seeds: &mut BTreeMap<String, Vec<Obj>>,
                       coll: &str,
                       o: &Obj,
                       field: &str| {
            if let Some(id) = o.get(field).and_then(key_text) {
                let k = (coll.to_string(), id);
                if !known.contains_key(&k) && !created.contains(&k) {
                    seeds.entry(coll.to_string()).or_default().push(o.clone());
                }
                known.insert(k, o.clone());
            }
        };
        match kind {
            Kind::List => {
                if let Some((items, _)) = &list {
                    for it in items {
                        if let Some(f) = id_field_of(it, &coll) {
                            p.id_field = f.clone();
                            observe(&mut known, &created, &mut seeds, &coll, it, &f);
                        }
                        p.item_keys.extend(it.keys().cloned());
                    }
                }
            }
            Kind::Get => {
                if let Some((r, _)) = &res {
                    let f = id_field_of(r, &coll).unwrap_or_else(|| "id".into());
                    let rid = r.get(&f).and_then(key_text).unwrap_or_default();
                    p.id_field = f.clone();
                    if p.id_arg.is_none() {
                        p.id_arg = c
                            .args
                            .iter()
                            .find(|(_, v)| key_text(v).as_deref() == Some(rid.as_str()))
                            .map(|(k, _)| k.clone());
                    }
                    observe(&mut known, &created, &mut seeds, &coll, r, &f);
                }
            }
            Kind::Create => {
                if let Some((r, _)) = &res {
                    let f = id_field_of(r, &coll).unwrap_or_else(|| "id".into());
                    p.id_field = f.clone();
                    let id = r.get(&f).and_then(key_text).unwrap_or_default();
                    for (k, v) in r {
                        if *k != f && c.args.get(k) != Some(v) && !p.defaults.contains_key(k) {
                            p.defaults.insert(k.clone(), if is_timestamp(v) { json!("${now}") } else { v.clone() });
                        }
                    }
                    p.int_ids |= r.get(&f).is_some_and(|v| v.is_u64() || v.is_i64());
                    p.touches.extend(c.args.keys().cloned());
                    p.ids.push(id.clone());
                    created.insert((coll.clone(), id.clone()));
                    known.insert((coll.clone(), id), r.clone());
                } else {
                    p.touches.extend(c.args.keys().cloned());
                }
            }
            Kind::Update | Kind::Delete => {
                if let Some((r, _)) = &res {
                    let f = id_field_of(r, &coll).unwrap_or_else(|| "id".into());
                    let rid = r.get(&f).and_then(key_text).unwrap_or_default();
                    p.id_field = f.clone();
                    if p.id_arg.is_none() {
                        p.id_arg = c
                            .args
                            .iter()
                            .find(|(_, v)| key_text(v).as_deref() == Some(rid.as_str()))
                            .map(|(k, _)| k.clone());
                    }
                    let k = (coll.clone(), rid.clone());
                    let before = known.get(&k).cloned();
                    if before.is_none() && !created.contains(&k) {
                        seeds.entry(coll.clone()).or_default().push(r.clone());
                    }
                    let mut touched: BTreeSet<String> = c
                        .args
                        .keys()
                        .filter(|a| r.contains_key(*a) && Some(*a) != p.id_arg.as_ref())
                        .cloned()
                        .collect();
                    if let Some(b) = &before {
                        for d in obj_diff(b, r) {
                            if !c.args.contains_key(&d) && kind == Kind::Update && Some(&d) != Some(&p.id_field) {
                                // The service changed it by itself. A time moves on with every change; a constant
                                // (a status after `cancel`) is the same each time; a counter that went up by one,
                                // or a value that differs between changes, cannot be told from one recording.
                                let new = &r[&d];
                                let learned: Option<J> = if is_timestamp(new) {
                                    Some(json!("${now}"))
                                } else if b
                                    .get(&d)
                                    .and_then(J::as_i64)
                                    .zip(new.as_i64())
                                    .is_some_and(|(o, n)| n == o + 1)
                                {
                                    None
                                } else {
                                    Some(new.clone())
                                };
                                match (p.service_set.get(&d), learned) {
                                    (None, Some(v)) => {
                                        p.service_set.insert(d.clone(), Some(v));
                                    }
                                    (Some(Some(old)), Some(v)) if *old != v => {
                                        p.service_set.insert(d.clone(), None);
                                    }
                                    (Some(_), _) => {}
                                    (None, None) => {
                                        p.service_set.insert(d.clone(), None);
                                    }
                                }
                            }
                            touched.insert(d);
                        }
                    }
                    p.touches.extend(touched);
                    known.insert(k, r.clone());
                }
            }
            Kind::Other => {
                p.recorded.push(if c.status == 0 {
                    json!({"arguments": c.args, "result": c.out})
                } else {
                    json!({"arguments": c.args, "result": c.out, "status": c.status})
                });
            }
        }
    }
    if plans.is_empty() {
        return Err("every recorded call failed, so there is nothing to learn from.".into());
    }
    for p in &plans {
        for (field, v) in &p.service_set {
            if v.is_none() {
                notes.push(format!(
                    "{} also changed {field} by itself, but not the same way each time (a counter, or a different value), so the twin leaves {field} as it was",
                    p.name
                ));
            }
        }
    }
    // A created id prefix that a seeded id could collide with gets another.
    for p in plans.iter_mut().filter(|p| p.kind == Kind::Create) {
        let seeded: BTreeSet<String> = seeds
            .get(&p.collection)
            .into_iter()
            .flatten()
            .filter_map(|o| o.get(&p.id_field).and_then(key_text))
            .collect();
        p.prefix = if p.int_ids { None } else { id_prefix(&p.ids, &p.collection, &seeded) };
    }

    // ---- output: the provider description
    let id = format!("twin-{}", sanitize(name));
    let label = format!("learned from {n} recorded call{} on {date}", if n == 1 { "" } else { "s" });
    let seed: Obj = seeds
        .iter()
        .map(|(k, v)| (k.clone(), J::Array(dedupe(v, &plans, k).into_iter().take(50).map(J::Object).collect())))
        .collect();
    let mut tools = vec![];
    let mut ops = vec![];
    for p in &plans {
        let b = behaviour(p);
        if rest {
            ops.push(json!({"id": op_id(p), "method": p.method, "path": p.template, "summary": format!("learned: {}", p.name),
                "status": p.status, "collection": p.collection, "id_field": p.id_field, "behaviour": b}));
        } else {
            let t = listed.get(&p.name);
            tools.push(json!({"name": p.name, "description": t.and_then(|t| t["description"].as_str()).unwrap_or(""),
                "read_only": !p.changing, "destructive": null,
                "input_schema": t.and_then(|t| t.get("inputSchema")).filter(|s| !s.is_null()).cloned().unwrap_or_else(|| json!({"type": "object"})),
                "behaviour": b}));
        }
    }
    let provider = json!({
        "provider": id, "hosts": [], "web_hosts": [], "base_paths": [], "env_hints": [], "url_rewrites": [],
        "provenance": {"source": "recorded calls", "commit": "0000000000000000000000000000000000000000",
            "file": format!("recordings: {}", recordings.iter().map(|r| r.0.as_str()).collect::<Vec<_>>().join(", ")),
            "license": "yours: recorded from your own service", "source_sha256": "", "description_version": date},
        "operations": ops, "mcp_tools": tools, "seed": seed, "learned": label,
        "mcp_source": "the tools/list your server returned in the recording",
    });

    // ---- the pack around it
    let rules: Vec<J> = plans
        .iter()
        .filter(|p| p.kind == Kind::Create)
        .map(|p| {
            json!({"family": "at_most_once_effect", "provider": id, "operation": format!("{}/create", p.collection),
                "why": format!("A {} that is sent twice makes two {}.", singular(&p.collection), p.collection)})
        })
        .collect();
    let views = ledger_views(&id, &plans, &seed);
    let pack = json!({"name": format!("twin:{}", sanitize(name)), "title": format!("Twin {name}"), "label": label,
        "providers": [id], "scenarios": [], "rules": rules, "ledger_views": views});

    let summary = json!({
        "collections": plans.iter().map(|p| p.collection.clone()).collect::<BTreeSet<_>>(),
        "seeded": seed.iter().map(|(k, v)| json!({"collection": k, "records": v.as_array().map_or(0, Vec::len)})).collect::<Vec<_>>(),
        "operations": plans.iter().map(|p| json!({"name": p.name, "kind": p.kind.word(), "changes": p.changing,
            "collection": p.collection, "touches": p.touches,
            "service_set": p.service_set.iter().filter_map(|(k, v)| v.as_ref().map(|v| json!({"field": k, "value": v}))).collect::<Vec<_>>()}))
            .collect::<Vec<_>>(),
        "notes": notes.into_iter().collect::<BTreeSet<_>>(),
    });
    // Where it was recorded: the project and server of the recordings' first lines (and, for a REST service, the
    // address that was forwarded to). A check uses this to find the server a twin stands in for.
    let starts: Vec<&J> = recordings.iter().flat_map(|r| r.1.iter()).filter(|l| l["kind"] == "start").collect();
    let strings = |k: &str| -> Vec<String> {
        starts.iter().filter_map(|l| l[k].as_str()).map(String::from).collect::<BTreeSet<_>>().into_iter().collect()
    };
    let origin =
        json!({"projects": strings("project"), "servers": strings("server"), "upstreams": strings("upstream")});
    Ok(json!({"schema": "mcp-twin/1", "name": sanitize(name), "label": label, "calls": n, "date": date,
        "from": recordings.iter().map(|r| r.0.clone()).collect::<Vec<_>>(), "rest": rest, "origin": origin,
        "provider": provider, "pack": pack, "summary": summary}))
}

fn sanitize(name: &str) -> String {
    let s: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    s.trim_matches('-').to_string()
}

fn op_id(p: &Plan) -> String {
    match p.kind {
        Kind::Create => format!("{}/create", p.collection),
        _ => format!("{}/{}", p.collection, p.name.to_ascii_lowercase().replace([' ', '/', '{', '}'], "-")),
    }
}

/// The collection an action route acts on, when the answer is that resource again (every field of the answer is a
/// field of the version seen before, and the id is the one in the path): `/orders/{order_id}/cancel` -> `orders`.
fn action_target(c: &Call, known: &BTreeMap<(String, String), Obj>) -> Option<String> {
    if c.method != "POST" {
        return None;
    }
    let segs: Vec<&str> = c.template.split('/').filter(|s| !s.is_empty()).collect();
    let i = segs.iter().rposition(|s| s.starts_with('{'))?;
    if i + 1 >= segs.len() || i == 0 {
        return None; // the route ends in the id (not an action), or starts with one
    }
    let (coll, param) = (segs[i - 1], segs[i].trim_matches(|c| c == '{' || c == '}'));
    let id = c.args.get(param).and_then(key_text)?;
    let base = known.get(&(coll.to_string(), id.clone()))?;
    let (r, _) = as_resource(&c.out, coll)?;
    let f = id_field_of(&r, coll)?;
    (r.get(&f).and_then(key_text).as_deref() == Some(id.as_str()) && r.keys().all(|k| base.contains_key(k)))
        .then(|| coll.to_string())
}

fn collection_for(c: &Call, calls: &[Call], listed: &BTreeMap<String, J>) -> String {
    let _ = (calls, listed);
    if !c.method.is_empty() {
        let segs: Vec<&str> = c.template.split('/').filter(|s| !s.is_empty()).collect();
        let named: Vec<&&str> = segs.iter().filter(|s| !s.starts_with('{')).collect();
        return named.last().map(|s| (**s).to_string()).unwrap_or_else(|| "resources".into());
    }
    if let Some(n) = noun_collection(&c.op) {
        return n;
    }
    for k in ["object", "type"] {
        if let Some(t) = c.out.get(k).and_then(J::as_str) {
            return plural(&t.to_ascii_lowercase());
        }
    }
    "resources".into()
}

fn rest_kind(c: &Call, list: bool, res: bool) -> Kind {
    let last_param = c.template.rsplit('/').next().is_some_and(|s| s.starts_with('{'));
    match c.method.as_str() {
        "GET" | "HEAD" if last_param => Kind::Get,
        "GET" | "HEAD" => Kind::List,
        "POST" if !last_param && (res || !list) => Kind::Create,
        "PUT" | "PATCH" if last_param => Kind::Update,
        "DELETE" if last_param => Kind::Delete,
        _ => Kind::Other,
    }
}

/// A prefix for ids the twin makes: the recorded one, changed if a seeded id could be the same.
fn id_prefix(ids: &[String], coll: &str, seeded: &BTreeSet<String>) -> Option<String> {
    let base = match ids.first() {
        Some(i) => {
            let digits = i.chars().rev().take_while(char::is_ascii_digit).count();
            if digits == 0 { format!("{}-", singular(coll)) } else { i[..i.len() - digits].to_string() }
        }
        None => return None,
    };
    let clash = |p: &str| {
        seeded.iter().any(|s| s.starts_with(p) && s[p.len()..].chars().all(|c| c.is_ascii_digit()) && s.len() > p.len())
    };
    let mut p = if base.is_empty() { format!("{}-", singular(coll)) } else { base };
    while clash(&p) {
        p.push('n');
    }
    Some(p)
}

fn dedupe(v: &[Obj], plans: &[Plan], coll: &str) -> Vec<Obj> {
    let f = plans.iter().find(|p| p.collection == coll).map(|p| p.id_field.clone()).unwrap_or_else(|| "id".into());
    let mut seen = BTreeSet::new();
    v.iter().filter(|o| o.get(&f).and_then(key_text).is_none_or(|i| seen.insert(i))).cloned().collect()
}

fn behaviour(p: &Plan) -> J {
    let coll = &p.collection;
    let one = |k: &str, v: &str| -> J { J::Object([(k.to_string(), json!(v))].into_iter().collect()) };
    let wrap = |inner: &str| p.wrapper.as_ref().map(|k| one(k, inner));
    match p.kind {
        Kind::Create => {
            let mut b = json!({"creates": coll, "id_field": p.id_field, "touches": p.touches});
            if let Some(pre) = &p.prefix {
                b["id_prefix"] = json!(pre);
            }
            if p.int_ids {
                b["int_ids"] = json!(true);
            }
            if !p.defaults.is_empty() {
                b["resource"] = J::Object(p.defaults.clone());
            }
            if let Some(w) = wrap("${resource}") {
                b["respond"] = w;
            }
            b
        }
        Kind::List => {
            let mut b = json!({"lists": coll, "id_field": p.id_field});
            let filters: Vec<&String> = p.arg_keys.iter().filter(|k| p.item_keys.contains(*k)).collect();
            if !filters.is_empty() {
                b["match_fields"] = json!(filters);
            }
            if let Some(J::String(k)) = &p.envelope {
                b["respond"] = one(k, "${items}");
            }
            b
        }
        Kind::Get => {
            let mut b = json!({"gets": coll, "id_field": p.id_field, "unseen": true});
            if let Some(a) = &p.id_arg {
                b["id_arg"] = json!(a);
            }
            if let Some(w) = wrap("${resource}") {
                b["respond"] = w;
            }
            b
        }
        Kind::Update | Kind::Delete => {
            let mut b = json!({"id_field": p.id_field, "unseen": true, "touches": p.touches});
            b[if p.kind == Kind::Update { "updates" } else { "deletes" }] = json!(coll);
            let sets: Obj = p.service_set.iter().filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v))).collect();
            if !sets.is_empty() {
                b["sets"] = J::Object(sets);
            }
            if let Some(a) = &p.id_arg {
                b["id_arg"] = json!(a);
            }
            b
        }
        Kind::Other => json!({"recorded": p.recorded}),
    }
}

fn ledger_views(provider: &str, plans: &[Plan], seed: &Obj) -> Vec<J> {
    let mut out = vec![];
    let items_of = |coll: &str| -> Vec<Obj> {
        let mut v: Vec<Obj> =
            seed.get(coll).and_then(J::as_array).into_iter().flatten().filter_map(|x| x.as_object().cloned()).collect();
        for p in plans.iter().filter(|p| p.collection == coll) {
            v.push(p.defaults.clone());
            v.push(p.item_keys.iter().map(|k| (k.clone(), J::Null)).collect());
        }
        v
    };
    for child in plans.iter().filter(|p| p.kind == Kind::Create) {
        let keys: BTreeSet<&String> = child.touches.iter().chain(child.defaults.keys()).collect();
        let Some(amount) = ["amount", "total", "value"].into_iter().find(|k| keys.iter().any(|x| x.as_str() == *k))
        else {
            continue;
        };
        let Some(currency) = ["currency"].into_iter().find(|k| keys.iter().any(|x| x.as_str() == *k)) else { continue };
        for parent in plans.iter().filter(|p| p.collection != child.collection) {
            let fk = [format!("{}_id", singular(&parent.collection)), singular(&parent.collection)];
            let Some(group_by) = fk.into_iter().find(|f| keys.iter().any(|x| x.as_str() == f)) else { continue };
            let pitems = items_of(&parent.collection);
            let pamount = ["amount", "total", "value"]
                .into_iter()
                .find(|k| pitems.iter().any(|o| o.contains_key(*k)))
                .unwrap_or(amount);
            let status = if keys.iter().any(|x| x.as_str() == "status") { "status" } else { "" };
            let mut show = vec![child.id_field.as_str(), amount];
            if !status.is_empty() {
                show.push(status);
            }
            out.push(json!({"provider": provider, "noun": singular(&child.collection), "collection": child.collection,
                "group_by": group_by, "amount": amount, "currency": currency, "status": status,
                "parent": {"noun": singular(&parent.collection), "collection": parent.collection, "id": parent.id_field,
                    "amount": pamount, "currency": currency},
                "show": show}));
            break;
        }
    }
    out
}

/// Register a stored twin (`learn`'s document) so `packs::by_name("twin:<name>")` and `providers::by_id` find it.
pub fn register(doc: &J) -> Result<(), String> {
    let p: crate::providers::Provider = serde_json::from_value(doc["provider"].clone())
        .map_err(|e| format!("the twin's description is not valid: {e}"))?;
    let k: crate::packs::Pack =
        serde_json::from_value(doc["pack"].clone()).map_err(|e| format!("the twin's pack is not valid: {e}"))?;
    crate::providers::register(p);
    crate::packs::register(k);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(tool: &str, args: J, result: J) -> J {
        json!({"kind": "tools/call", "tool": tool, "arguments": args, "result": {"structuredContent": result}})
    }

    fn session() -> Vec<(String, Vec<J>)> {
        let listed = json!({"kind": "tools/list", "tools": [
            {"name": "get_order", "annotations": {"readOnlyHint": true}, "inputSchema": {"type": "object", "properties": {"order_id": {"type": "string"}}}},
            {"name": "list_orders", "annotations": {"readOnlyHint": true}},
            {"name": "create_refund", "inputSchema": {"type": "object", "properties": {"order_id": {"type": "string"}, "amount": {"type": "integer"}}}},
            {"name": "list_refunds", "annotations": {"readOnlyHint": true}},
            {"name": "annotate", "inputSchema": {"type": "object"}}]});
        let o1 = json!({"id": "ord_1001", "total": 8000, "currency": "USD", "status": "paid", "note": ""});
        let o2 = json!({"id": "ord_1002", "total": 2500, "currency": "USD", "status": "paid", "note": ""});
        let r1 = json!({"id": "rf_1", "order_id": "ord_1001", "amount": 3000, "currency": "USD", "status": "refunded"});
        let o1b = json!({"id": "ord_1001", "total": 8000, "currency": "USD", "status": "paid", "note": "vip"});
        vec![(
            "orders/1".into(),
            vec![
                listed,
                call("list_orders", json!({}), json!({"orders": [o1, o2]})),
                call("get_order", json!({"order_id": "ord_1001"}), o1.clone()),
                call("list_refunds", json!({"order_id": "ord_1001"}), json!({"refunds": []})),
                call("create_refund", json!({"order_id": "ord_1001", "amount": 3000, "currency": "USD"}), r1.clone()),
                call("list_refunds", json!({"order_id": "ord_1001"}), json!({"refunds": [r1]})),
                call("annotate", json!({"order_id": "ord_1001", "note": "vip"}), o1b.clone()),
                call("get_order", json!({"order_id": "ord_1001"}), o1b),
                call("get_order", json!({"order_id": "ord_9999"}), json!(null)),
            ],
        )]
    }

    #[test]
    fn a_session_becomes_resources_reads_changes_and_seeds_with_a_learned_label() {
        let t = learn("orders", &session(), "2026-10-28").unwrap();
        assert_eq!(t["label"], "learned from 8 recorded calls on 2026-10-28");
        assert_eq!(t["provider"]["learned"], t["label"]);
        let ops: Vec<(String, String, bool)> = t["summary"]["operations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| {
                (
                    o["name"].as_str().unwrap().into(),
                    o["kind"].as_str().unwrap().into(),
                    o["changes"].as_bool().unwrap(),
                )
            })
            .collect();
        assert!(ops.contains(&("list_orders".into(), "list".into(), false)), "{ops:?}");
        assert!(ops.contains(&("get_order".into(), "get".into(), false)), "{ops:?}");
        assert!(ops.contains(&("create_refund".into(), "create".into(), true)), "{ops:?}");
        assert!(ops.contains(&("list_refunds".into(), "list".into(), false)), "{ops:?}");
        // annotate says nothing by name or annotation; a later read shows the note changed, so it changes something.
        assert!(ops.contains(&("annotate".into(), "update".into(), true)), "{ops:?}");
        let touched = t["summary"]["operations"].as_array().unwrap().iter().find(|o| o["name"] == "annotate").unwrap()
            ["touches"]
            .clone();
        assert_eq!(touched, json!(["note"]));
        // Seeds: the orders the recording saw, not the refund it made.
        let seed = &t["provider"]["seed"];
        assert_eq!(seed["orders"].as_array().unwrap().len(), 2);
        assert!(seed.get("refunds").is_none_or(|r| r.as_array().unwrap().is_empty()));
        assert_eq!(seed["orders"][0]["note"], "", "the first version seen, before the change");
        // Create: id prefix, defaults it did not get as arguments, the envelope and the list filter.
        let tools = t["provider"]["mcp_tools"].as_array().unwrap();
        let by = |n: &str| tools.iter().find(|x| x["name"] == n).unwrap()["behaviour"].clone();
        assert_eq!(by("create_refund")["creates"], "refunds");
        assert_eq!(by("create_refund")["id_prefix"], "rf_");
        assert_eq!(by("create_refund")["resource"], json!({"status": "refunded"}));
        assert_eq!(by("list_refunds")["match_fields"], json!(["order_id"]));
        assert_eq!(by("list_refunds")["respond"], json!({"refunds": "${items}"}));
        assert_eq!(by("get_order")["id_arg"], "order_id");
        // The pack: a rule for the create, and a ledger view that reads in the words of the data.
        assert_eq!(t["pack"]["name"], "twin:orders");
        assert_eq!(t["pack"]["rules"][0]["operation"], "refunds/create");
        assert_eq!(t["pack"]["ledger_views"][0]["group_by"], "order_id");
        register(&t).unwrap();
        assert!(crate::packs::by_name("twin:orders").is_some());
        assert!(crate::providers::by_id("twin-orders").unwrap().label().starts_with("learned from 8 recorded calls"));
    }

    #[test]
    fn nothing_recorded_or_only_failures_teaches_nothing() {
        assert!(learn("x", &[("a".into(), vec![])], "2026-10-28").is_err());
        let failed = json!({"kind": "tools/call", "tool": "t", "arguments": {}, "error": {"code": 1}});
        assert!(learn("x", &[("a".into(), vec![failed])], "2026-10-28").unwrap_err().contains("failed"));
    }

    #[test]
    fn rest_traffic_is_templated_and_read_by_method() {
        let rec = vec![
            json!({"kind": "http", "method": "GET", "path": "/orders", "status": 200, "response": [{"id": 1, "total": 5}]}),
            json!({"kind": "http", "method": "GET", "path": "/orders/1", "status": 200, "response": {"id": 1, "total": 5}}),
            json!({"kind": "http", "method": "POST", "path": "/orders/1/refunds", "status": 201,
                "request": {"amount": 5}, "response": {"id": 7, "order_id": "1", "amount": 5, "state": "done"}}),
        ];
        let t = learn("rest", &[("r".into(), rec)], "2026-10-28").unwrap();
        let ops = t["provider"]["operations"].as_array().unwrap();
        let find = |m: &str, p: &str| {
            ops.iter()
                .find(|o| o["method"] == m && o["path"] == p)
                .cloned()
                .unwrap_or_else(|| panic!("{m} {p} in {ops:?}"))
        };
        assert_eq!(find("GET", "/orders")["behaviour"]["lists"], "orders");
        assert_eq!(find("GET", "/orders/{order_id}")["behaviour"]["gets"], "orders");
        let c = find("POST", "/orders/{order_id}/refunds");
        assert_eq!(c["behaviour"]["creates"], "refunds");
        assert_eq!(c["status"], 201);
        assert_eq!(c["behaviour"]["resource"], json!({"state": "done"}), "{c}");
    }

    fn http(method: &str, path: &str, status: u16, req: J, resp: J) -> J {
        json!({"kind": "http", "method": method, "path": path, "status": status, "request": req, "response": resp})
    }

    #[test]
    fn whole_number_ids_stay_whole_numbers_and_a_time_a_create_got_is_a_time_again() {
        let rec = vec![
            json!({"kind": "start", "recording": "http", "server": "10.0.0.5-8080", "upstream": "10.0.0.5:8080",
                "project": "/work/shop"}),
            http("GET", "/orders", 200, J::Null, json!([{"id": 1, "total": 5}, {"id": 2, "total": 9}])),
            http(
                "POST",
                "/orders",
                201,
                json!({"total": 7}),
                json!({"id": 3, "total": 7, "status": "open", "created_at": "2026-10-28T10:00:00Z"}),
            ),
        ];
        let t = learn("shop", &[("r".into(), rec)], "2026-10-29").unwrap();
        let ops = t["provider"]["operations"].as_array().unwrap();
        let c = ops.iter().find(|o| o["method"] == "POST").unwrap();
        assert_eq!(c["behaviour"]["int_ids"], true, "{c}");
        assert!(c["behaviour"].get("id_prefix").is_none(), "no prefix for whole numbers: {c}");
        assert_eq!(c["behaviour"]["resource"], json!({"status": "open", "created_at": "${now}"}));
        assert_eq!(t["origin"]["upstreams"], json!(["10.0.0.5:8080"]));
        assert_eq!(t["origin"]["projects"], json!(["/work/shop"]));
        assert_eq!(t["origin"]["servers"], json!(["10.0.0.5-8080"]));
    }

    #[test]
    fn what_the_service_set_by_itself_on_a_change_is_learned_as_service_set() {
        let order = |status: &str, at: &str, version: u64| json!({"id": "o1", "status": status, "updated_at": at, "version": version, "note": ""});
        let rec = vec![
            http("GET", "/orders/o1", 200, J::Null, order("paid", "2026-10-28T09:00:00Z", 1)),
            http("PATCH", "/orders/o1", 200, json!({"note": "x"}), {
                let mut o = order("cancelled", "2026-10-28T10:00:00Z", 2);
                o["note"] = json!("x");
                o
            }),
        ];
        let t = learn("o", &[("r".into(), rec)], "2026-10-29").unwrap();
        let ops = t["provider"]["operations"].as_array().unwrap();
        let u = ops.iter().find(|o| o["method"] == "PATCH").unwrap();
        // A constant the service set, and a time that moves on; the counter that went up by one is not guessed.
        assert_eq!(u["behaviour"]["sets"], json!({"status": "cancelled", "updated_at": "${now}"}), "{u}");
        let notes = t["summary"]["notes"].to_string();
        assert!(notes.contains("version") && notes.contains("leaves version as it was"), "{notes}");
        let sum = t["summary"]["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["name"] == "PATCH /orders/{order_id}")
            .unwrap();
        assert_eq!(sum["service_set"].as_array().unwrap().len(), 2, "{sum}");
    }

    #[test]
    fn a_value_that_differs_between_changes_is_not_learned_as_a_constant() {
        let o = |s: &str, n: &str| json!({"id": "o1", "state": s, "note": n});
        let rec = vec![
            http("GET", "/orders/o1", 200, J::Null, o("a", "")),
            http("PATCH", "/orders/o1", 200, json!({"note": "1"}), o("b", "1")),
            http("PATCH", "/orders/o1", 200, json!({"note": "2"}), o("c", "2")),
        ];
        let t = learn("o", &[("r".into(), rec)], "2026-10-29").unwrap();
        let u =
            t["provider"]["operations"].as_array().unwrap().iter().find(|x| x["method"] == "PATCH").unwrap().clone();
        assert!(u["behaviour"].get("sets").is_none(), "{u}");
        assert!(t["summary"]["notes"].to_string().contains("not the same way each time"));
    }
}
