//! OpenAPI 3 (JSON or YAML) -> operations -> workflows (Q15, schema
//! variant). Each operation becomes a node; path parameters that name an
//! entity become typed slots; a collection POST whose success response
//! carries `<kind>_id`/`id` produces that entity for later operations.
//! Values come from fixtures, then schema enums/examples/defaults/bounds.
//! Security schemes a declared test principal satisfies are supported;
//! others (OAuth2 authorization code, OpenID Connect, unknown) are gaps
//! that name the scheme and the missing step.

use super::*;

#[derive(Clone, Debug)]
pub struct Op {
    pub key: String,
    pub id: String,
    pub method: String,
    pub path: String,
    pub node: ActionNode,
    pub slots: Vec<Slot>,
    pub params: BTreeMap<String, Value>,
    /// (slot, entity kind) the operation needs.
    pub consumes: Vec<(String, String)>,
    /// (response field, entity kind) the operation creates.
    pub produces: Option<(String, String)>,
    /// A schema-invalid variant expected to be rejected.
    pub negative: Option<ActionNode>,
    /// The principal it runs as (None: anonymous).
    pub principal: Option<String>,
    pub blocked: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Api {
    pub service: String,
    pub ops: Vec<Op>,
    pub facts: Vec<Fact>,
    pub gaps: Vec<Gap>,
}

pub fn parse_doc(text: &str) -> Result<J> {
    match serde_json::from_str::<J>(text) {
        Ok(j) => Ok(j),
        Err(_) => serde_yaml_ng::from_str::<J>(text).context("OpenAPI document is neither JSON nor YAML"),
    }
}

fn deref<'a>(doc: &'a J, mut s: &'a J) -> &'a J {
    for _ in 0..8 {
        let Some(r) = s.get("$ref").and_then(|r| r.as_str()) else { return s };
        let Some(p) = r.strip_prefix("#/") else { return s };
        match p.split('/').try_fold(doc, |cur, k| cur.get(k.replace("~1", "/").replace("~0", "~"))) {
            Some(t) => s = t,
            None => return s,
        }
    }
    s
}

/// A value for a schema: fixture by name, enum, example, default, bounds,
/// then a type-shaped placeholder; identity-like strings are fresh.
fn value_for(doc: &J, name: &str, schema: &J, cfg: &Config) -> Binding {
    let s = deref(doc, schema);
    if let Some(v) = cfg.fixture(name) {
        return Binding::Literal { value: v };
    }
    if let Some(e) = s.get("enum").and_then(|e| e.as_array()).and_then(|e| e.first()) {
        return Binding::Literal { value: value(e) };
    }
    for k in ["example", "default"] {
        if let Some(x) = s.get(k) {
            return Binding::Literal { value: value(x) };
        }
    }
    let ty = s.get("type").and_then(|t| t.as_str()).unwrap_or("string");
    let num = |k: &str| s.get(k).and_then(|x| x.as_i64());
    match ty {
        "integer" => {
            let min = num("minimum").unwrap_or(1);
            let max = num("maximum").unwrap_or(min.max(1) + 9);
            Binding::Generated {
                generator: id("int_boundary").unwrap(),
                params: [
                    ("min", Value::int(min as i128)),
                    ("max", Value::int(max as i128)),
                    ("pick", Value::str("min")),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
            }
        }
        "number" => Binding::Literal { value: Value::Dec(format!("{}.00", num("minimum").unwrap_or(1))) },
        "boolean" => Binding::Literal { value: Value::Bool(false) },
        _ if s.get("format").and_then(|f| f.as_str()) == Some("uuid")
            || name.ends_with("_request")
            || name.ends_with("request_id")
            || name == "idempotency_key" =>
        {
            Binding::Generated {
                generator: id("fresh").unwrap(),
                params: [("prefix".to_string(), Value::str(name.replace('_', "-")))].into(),
            }
        }
        _ => Binding::Literal { value: Value::str(name) },
    }
}

fn scheme_supported(doc: &J, name: &str, cfg: &Config) -> std::result::Result<String, String> {
    let s = doc.pointer(&format!("/components/securitySchemes/{name}")).map(|s| deref(doc, s));
    let kind = s.and_then(|s| s.get("type")).and_then(|t| t.as_str()).unwrap_or("unknown");
    let principal = cfg.principal.iter().find(|p| p.scheme.as_deref() == Some(name));
    match (kind, principal) {
        ("http" | "apiKey", Some(p)) => Ok(p.id.clone()),
        ("http" | "apiKey", None) => Err(format!(
            "security scheme {name} ({kind}) needs a test credential: declare a [[principal]] with scheme = \"{name}\" in {CONFIG}"
        )),
        ("oauth2" | "openIdConnect", Some(p)) => Ok(p.id.clone()),
        ("oauth2" | "openIdConnect", None) => Err(format!(
            "security scheme {name} ({kind}) needs an interactive authorization step Geometer does not perform; supply a pre-issued test token as a [[principal]] with scheme = \"{name}\""
        )),
        (k, _) => Err(format!("security scheme {name} has unsupported type {k}")),
    }
}

pub fn parse(text: &str, rel: &str, service: &str, cfg: &Config) -> Result<Api> {
    let doc = parse_doc(text)?;
    if !doc.get("openapi").and_then(|v| v.as_str()).is_some_and(|v| v.starts_with('3')) {
        bail!("{rel}: only OpenAPI 3 documents are imported");
    }
    let mut api = Api { service: service.into(), ..Default::default() };
    api.facts.push(fact(
        "api_schema",
        format!("OpenAPI {} for service {service}", doc["openapi"].as_str().unwrap_or("")),
        rel,
        None,
        Confidence::Certain,
    ));
    let global_sec = doc.get("security").cloned().unwrap_or(J::Null);
    let paths = doc.get("paths").and_then(|p| p.as_object()).cloned().unwrap_or_default();
    for (path, item) in &paths {
        let item = deref(&doc, item);
        for method in ["get", "post", "put", "patch", "delete"] {
            let Some(op) = item.get(method) else { continue };
            let m = method.to_ascii_uppercase();
            let key = format!("{service}:{m} {path}");
            let opid = op.get("operationId").and_then(|x| x.as_str()).map(str::to_string).unwrap_or_else(|| {
                format!("{method}{}", path.replace(['/', '{', '}'], "-")).trim_end_matches('-').to_string()
            });
            let mut node = new_node(&opid, "client", Boundary::Http, &key);
            node.source = Some(WorkloadSource::Schema);
            let (mut slots, mut params, mut consumes) = (vec![], BTreeMap::new(), vec![]);
            let mut blocked = None;
            let all_params: Vec<J> = item
                .get("parameters")
                .and_then(|p| p.as_array())
                .into_iter()
                .flatten()
                .chain(op.get("parameters").and_then(|p| p.as_array()).into_iter().flatten())
                .map(|p| deref(&doc, p).clone())
                .collect();
            for p in &all_params {
                let (Some(name), Some(loc)) = (p["name"].as_str(), p["in"].as_str()) else { continue };
                let required = p["required"].as_bool().unwrap_or(loc == "path");
                let schema = p.get("schema").cloned().unwrap_or(J::Null);
                match loc {
                    "path" => {
                        if let Some(kind) = param_entity(path, name) {
                            let sid = kind.clone();
                            if !slots.iter().any(|s: &Slot| s.id.as_str() == sid) {
                                slots.push(slot(&sid, &format!("entity:{kind}")));
                            }
                            if let Some(v) = cfg.fixture(&kind).or_else(|| cfg.fixture(name)) {
                                params.insert(sid.clone(), v);
                            }
                            consumes.push((sid.clone(), kind));
                            node.inputs.insert(format!("path.{name}"), Binding::Slot { slot: id(&sid)? });
                        } else {
                            node.inputs.insert(format!("path.{name}"), value_for(&doc, name, &schema, cfg));
                        }
                    }
                    "query" if required || cfg.fixture(name).is_some() || schema.get("default").is_some() => {
                        node.inputs.insert(format!("query.{name}"), value_for(&doc, name, &schema, cfg));
                    }
                    "header" | "cookie" if required => {
                        blocked = Some(format!("required {loc} parameter {name} has no source"));
                    }
                    _ => {}
                }
            }
            // Request body: required properties (and those a fixture names).
            let body = op
                .pointer("/requestBody/content/application~1json/schema")
                .or_else(|| op.pointer("/requestBody/content/application~1x-www-form-urlencoded/schema"))
                .map(|s| deref(&doc, s).clone());
            let mut required_fields = vec![];
            if let Some(b) = &body {
                let req: Vec<String> = b["required"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect();
                for (prop, ps) in b["properties"].as_object().cloned().unwrap_or_default() {
                    if !req.contains(&prop) && cfg.fixture(&prop).is_none() {
                        continue;
                    }
                    let kind = param_entity("", &prop);
                    let binding = match &kind {
                        Some(k) if !prop.ends_with("request_id") => {
                            if !slots.iter().any(|s: &Slot| s.id.as_str() == k) {
                                slots.push(slot(k, &format!("entity:{k}")));
                            }
                            if let Some(v) = cfg.fixture(k).or_else(|| cfg.fixture(&prop)) {
                                params.insert(k.clone(), v);
                            }
                            consumes.push((k.clone(), k.clone()));
                            Binding::Slot { slot: id(k)? }
                        }
                        _ => value_for(&doc, &prop, &ps, cfg),
                    };
                    node.inputs.insert(format!("body.{prop}"), binding);
                    if req.contains(&prop) {
                        required_fields.push(prop);
                    }
                }
                if op.pointer("/requestBody/content/application~1x-www-form-urlencoded").is_some() {
                    node.inputs.insert(
                        "header.Content-Type".into(),
                        Binding::Literal { value: Value::str("application/x-www-form-urlencoded") },
                    );
                }
            }
            // Responses: expectation and the entity a collection POST produces.
            let responses = op["responses"].as_object().cloned().unwrap_or_default();
            let ok: Vec<&String> = responses.keys().filter(|c| c.starts_with('2')).collect();
            node.expect = Some(match m.as_str() {
                "GET" => Expectation::Read,
                _ if !ok.is_empty() && ok.iter().all(|c| c.as_str() == "202") => Expectation::AsyncAck,
                _ => Expectation::Write,
            });
            let mut produces = None;
            if m == "POST" && !path.trim_end_matches('/').ends_with('}') {
                let coll = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
                let kind = singular(coll);
                for c in &ok {
                    let rs = responses[c.as_str()]
                        .pointer("/content/application~1json/schema")
                        .map(|s| deref(&doc, s).clone())
                        .unwrap_or(J::Null);
                    let props = rs["properties"].as_object().cloned().unwrap_or_default();
                    if let Some(f) =
                        [format!("{kind}_id"), "id".to_string()].into_iter().find(|f| props.contains_key(f))
                    {
                        if !slots.iter().any(|s: &Slot| s.id.as_str() == kind) {
                            slots.push(slot(&kind, &format!("entity:{kind}")));
                        }
                        node.outputs.insert(f.clone(), id(&kind)?);
                        produces = Some((f, kind.clone()));
                        break;
                    }
                }
            }
            if node.expect == Some(Expectation::AsyncAck) {
                match cfg.completion_for(&key) {
                    Some(c) => node.completion = Some(completion(c, &node)),
                    None => api.gaps.push(gap(
                        api.gaps.len() + 1,
                        Capability::Workloads,
                        key.clone(),
                        format!("{key} acknowledges with 202 but no completion observation is declared ([[completion]] in {CONFIG}); its outcome stays unknown"),
                        true,
                    )),
                }
            }
            // Security: the first requirement a declared principal satisfies.
            let sec = op.get("security").cloned().unwrap_or_else(|| global_sec.clone());
            let reqs: Vec<Vec<String>> = sec
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| r.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default())
                .collect();
            let mut principal = None;
            if !reqs.is_empty() && !reqs.iter().any(|r| r.is_empty()) {
                let mut why = vec![];
                for r in &reqs {
                    match r.iter().map(|n| scheme_supported(&doc, n, cfg)).collect::<std::result::Result<Vec<_>, _>>() {
                        Ok(ps) => {
                            principal = ps.into_iter().next();
                            break;
                        }
                        Err(e) => why.push(e),
                    }
                }
                if principal.is_none() {
                    blocked = Some(why.join("; "));
                }
            }
            let negative =
                (!required_fields.is_empty() && responses.keys().any(|c| c == "400" || c == "422")).then(|| {
                    let mut n = node.clone();
                    n.id = id(&format!("{opid}.invalid")).unwrap();
                    n.inputs.remove(&format!("body.{}", required_fields[0]));
                    n.outputs.clear();
                    n.completion = None;
                    n.expect = Some(Expectation::Rejection);
                    n
                });
            if let Some(b) = &blocked {
                api.gaps.push(gap(api.gaps.len() + 1, Capability::Workloads, key.clone(), b.clone(), true));
            }
            api.facts.push(fact("api_operation", key.clone(), rel, None, Confidence::Certain));
            api.ops.push(Op {
                key,
                id: opid,
                method: m,
                path: path.clone(),
                node,
                slots,
                params,
                consumes,
                produces,
                negative,
                principal,
                blocked,
            });
        }
    }
    Ok(api)
}

fn actor_for(op: &Op, cfg: &Config) -> Actor {
    match op.principal.as_ref().and_then(|p| cfg.principal.iter().find(|d| &d.id == p)) {
        Some(p) => cfg.actor(p),
        None => crate::actor("anonymous", None),
    }
}

/// Add an operation's node to a graph as `actor`, with its credential.
fn place(g: &mut ActionGraph, params: &mut BTreeMap<String, Value>, op: &Op, n: &ActionNode, cfg: &Config) {
    let a = actor_for(op, cfg);
    let mut n = n.clone();
    n.actor = a.id.clone();
    if let Some(p) = op.principal.as_ref().and_then(|p| cfg.principal.iter().find(|d| &d.id == p)) {
        // A cookie credential is one input per cookie (`cookie.<name>`), so a
        // completion can match the principal's cookie value.
        let creds: Vec<(String, String)> = if p.header.eq_ignore_ascii_case("cookie") {
            p.value
                .split(';')
                .filter_map(|c| c.split_once('='))
                .map(|(k, _)| (format!("cred/{}/{}", p.id, k.trim()), format!("cookie.{}", k.trim())))
                .collect()
        } else {
            vec![(format!("cred/{}", p.id), format!("header.{}", p.header))]
        };
        for (cred, input) in creds {
            if !g.slots.iter().any(|s| s.id.as_str() == cred) {
                g.slots.push(slot(&cred, "secret"));
            }
            n.inputs.insert(input, Binding::Slot { slot: id(&cred).unwrap() });
        }
        // Completion matches on inputs added here (e.g. a cookie).
        if let (Some(c), Some(decl)) = (&mut n.completion, cfg.completion_for(&op.key)) {
            for (k, input) in &decl.r#match {
                if !c.matches.contains_key(k)
                    && let Some(b) = n.inputs.get(input)
                {
                    c.matches.insert(k.clone(), b.clone());
                }
            }
        }
    }
    if !g.actors.iter().any(|x| x.id == a.id) {
        g.actors.push(a);
    }
    for s in &op.slots {
        if !g.slots.iter().any(|x| x.id == s.id) {
            g.slots.push(s.clone());
        }
    }
    for (k, v) in &op.params {
        params.entry(k.clone()).or_insert(v.clone());
    }
    g.nodes.push(n);
}

/// Recipe id prefix: `api.` for schema operations, `route.` for analyzed routes.
fn prefix(op: &Op) -> &'static str {
    if op.node.source == Some(WorkloadSource::Route) { "route" } else { "api" }
}

/// Workflows: every runnable operation, preceded by the operation that
/// creates each entity it needs (or bound to a fixture value), plus a
/// schema-invalid variant where the schema documents a rejection.
pub fn workflows(api: &Api, cfg: &Config) -> (Vec<WorkloadRecipe>, Vec<Gap>) {
    let mut out = vec![];
    let mut gaps = vec![];
    for op in api.ops.iter().filter(|o| o.blocked.is_none()) {
        let mut g = ActionGraph {
            id: id(&format!("{}.{}", prefix(op), op.id)).unwrap(),
            actors: vec![],
            slots: vec![],
            nodes: vec![],
        };
        let mut params = BTreeMap::new();
        let mut ok = true;
        let mut target = op.node.clone();
        for (sid, kind) in &op.consumes {
            let producer = api.ops.iter().find(|p| {
                p.blocked.is_none() && p.produces.as_ref().is_some_and(|(_, k)| k == kind) && p.key != op.key
            });
            match producer {
                Some(p) => {
                    let (field, _) = p.produces.clone().unwrap();
                    if p.consumes
                        .iter()
                        .any(|(_, k)| k != kind && !op.params.contains_key(k) && cfg.fixture(k).is_none())
                    {
                        ok = false;
                        gaps.push(gap(
                            gaps.len() + 1,
                            Capability::Workloads,
                            op.key.clone(),
                            format!("creating {kind} via {} needs another entity with no fixture value", p.key),
                            true,
                        ));
                        continue;
                    }
                    let mut pn = p.node.clone();
                    pn.id = id(&format!("create-{kind}")).unwrap();
                    if !g.nodes.iter().any(|x| x.id == pn.id) {
                        place(&mut g, &mut params, p, &pn, cfg);
                    }
                    for b in target.inputs.values_mut() {
                        if matches!(b, Binding::Slot { slot } if slot.as_str() == sid) {
                            *b = Binding::Output { node: pn.id.clone(), path: vec![field.clone()] };
                        }
                    }
                    if let Some(c) = &mut target.completion {
                        for b in c.matches.values_mut() {
                            if matches!(b, Binding::Slot { slot } if slot.as_str() == sid) {
                                *b = Binding::Output { node: pn.id.clone(), path: vec![field.clone()] };
                            }
                        }
                    }
                }
                None if op.params.contains_key(sid) => {}
                None => {
                    ok = false;
                    gaps.push(gap(
                        gaps.len() + 1,
                        Capability::Workloads,
                        op.key.clone(),
                        format!("no operation creates a {kind} and no fixture value is declared ([fixtures] {kind} = ... in {CONFIG})"),
                        true,
                    ));
                }
            }
        }
        if !ok {
            continue;
        }
        place(&mut g, &mut params, op, &target, cfg);
        let mut r = recipe(
            &format!("{}.{}", prefix(op), op.id),
            g.clone(),
            vec![op.node.source.unwrap_or(WorkloadSource::Schema)],
            api.facts.clone(),
            params.clone(),
            vec![],
        );
        r.graph.slots.retain(|s| {
            r.graph.nodes.iter().any(|n| {
                n.inputs.values().any(|b| matches!(b, Binding::Slot { slot } if slot == &s.id))
                    || n.outputs.values().any(|o| o == &s.id)
            })
        });
        out.push(r);
        if let Some(neg) = &op.negative {
            let mut g2 = g.clone();
            g2.id = id(&format!("{}.{}.invalid", prefix(op), op.id)).unwrap();
            g2.nodes.retain(|n| n.id != target.id);
            let mut neg = neg.clone();
            neg.inputs = target.inputs.clone();
            if let Some(f) =
                op.negative.as_ref().and_then(|n| op.node.inputs.keys().find(|k| !n.inputs.contains_key(*k)))
            {
                neg.inputs.remove(f);
            }
            place(&mut g2, &mut params, op, &neg, cfg);
            out.push(recipe(
                &format!("{}.{}.invalid", prefix(op), op.id),
                g2,
                vec![op.node.source.unwrap_or(WorkloadSource::Schema)],
                vec![],
                params,
                vec![],
            ));
        }
    }
    (out, gaps)
}
