//! Analyzable routes without a schema (Q15, route variant). Reads source
//! text only; nothing runs. Recognized: Flask/FastAPI decorators, Express
//! routers, NestJS controllers and Python `http.server` handlers that
//! compare the request path. Request fields come from what the handler
//! reads (form/query/body accessors, NestJS DTO classes, `q.get(name,
//! default)`), form choices from templates. Every route is a Likely fact;
//! what cannot be determined is a gap, never a guess: authentication a
//! declared principal does not satisfy, dynamic paths, unknown bodies.

use super::openapi::{Api, Op};
use super::*;
use regex::Regex;
use std::path::Path;

const EXTS: &[&str] = &["py", "js", "mjs", "cjs", "ts"];

fn files(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut es: Vec<_> = rd.flatten().collect();
    es.sort_by_key(|e| e.path());
    for e in es {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if p.is_dir() {
            if !matches!(
                name.as_str(),
                "node_modules"
                    | ".git"
                    | "__pycache__"
                    | ".venv"
                    | "dist"
                    | "build"
                    | "target"
                    | "test"
                    | "tests"
                    | "coverage"
            ) && out.len() < 2000
            {
                files(root, &p, out);
            }
        } else if ((EXTS.iter().any(|x| name.ends_with(&format!(".{x}")))
            && !name.contains(".spec.")
            && !name.contains(".test."))
            || name.ends_with(".html"))
            && let Ok(t) = std::fs::read_to_string(&p)
        {
            out.push((p.strip_prefix(root).unwrap_or(&p).to_string_lossy().into_owned(), t));
        }
    }
}

struct Route {
    method: String,
    path: String,
    file: String,
    line: u32,
    /// Handler text (up to the next route).
    body: String,
    auth: Option<String>,
    framework: &'static str,
    /// NestJS DTO class named by @Body().
    dto: Option<String>,
}

fn line_of(text: &str, at: usize) -> u32 {
    text[..at].matches('\n').count() as u32 + 1
}

/// `/x/<int:id>`, `/x/:id`, `/x/{id}` -> `/x/{id}` and the parameter names.
fn normalize(path: &str) -> (String, Vec<String>) {
    let re =
        Regex::new(r"<(?:[a-z]+:)?([A-Za-z_][A-Za-z0-9_]*)>|:([A-Za-z_][A-Za-z0-9_]*)|\{([A-Za-z_][A-Za-z0-9_]*)\}")
            .unwrap();
    let mut names = vec![];
    let out = re
        .replace_all(path, |c: &regex::Captures| {
            let n = c.get(1).or(c.get(2)).or(c.get(3)).unwrap().as_str().to_string();
            names.push(n.clone());
            format!("{{{n}}}")
        })
        .into_owned();
    (if out.starts_with('/') { out } else { format!("/{out}") }, names)
}

fn join(prefix: &str, p: &str) -> String {
    let s = format!("/{}/{}", prefix.trim_matches('/'), p.trim_matches('/'));
    let s = s.replace("//", "/");
    if s.len() > 1 { s.trim_end_matches('/').to_string() } else { s }
}

const AUTH_HINTS: &[(&str, &str)] = &[
    ("JwtAuthGuard", "JWT bearer (NestJS guard)"),
    ("AuthGuard(", "NestJS AuthGuard"),
    ("@login_required", "session login (flask-login)"),
    ("passport.authenticate", "passport strategy"),
    ("jwt.verify", "JWT bearer"),
    ("request.headers['Authorization']", "Authorization header"),
    ("request.headers.get('Authorization')", "Authorization header"),
    ("request.headers.get(\"Authorization\")", "Authorization header"),
    ("req.headers.authorization", "Authorization header"),
    ("headers.get(\"authorization\")", "Authorization header"),
    ("self.headers.get(\"Authorization\")", "Authorization header"),
    ("Depends(oauth2_scheme)", "OAuth2 bearer (FastAPI)"),
];

fn auth_in(text: &str) -> Option<String> {
    AUTH_HINTS.iter().find(|(k, _)| text.contains(k)).map(|(_, v)| v.to_string())
}

fn scan(file: &str, text: &str, out: &mut Vec<Route>) {
    let mut found: Vec<(usize, String, String, &'static str)> = vec![];
    // Flask / FastAPI decorators.
    let methods = Regex::new(r#"["'](GET|POST|PUT|PATCH|DELETE)["']"#).unwrap();
    let body_dto = Regex::new(r"@Body\(\)\s*\w+\s*:\s*(\w+)").unwrap();
    let path_cmp =
        Regex::new(r#"path\s*(==|!=)\s*["'](/[^"']*)["']|path\.startswith\(\s*["'](/[^"']*)["']\s*\)"#).unwrap();
    let py = Regex::new(r#"@\w+\.(route|get|post|put|patch|delete)\(\s*["']([^"']*)["']([^)]*)\)"#).unwrap();
    for c in py.captures_iter(text) {
        let at = c.get(0).unwrap().start();
        let path = c[2].to_string();
        if &c[1] == "route" {
            let ms: Vec<String> = methods.captures_iter(&c[3]).map(|m| m[1].to_string()).collect();
            for m in if ms.is_empty() { vec!["GET".to_string()] } else { ms } {
                found.push((at, m, path.clone(), "flask"));
            }
        } else {
            found.push((at, c[1].to_ascii_uppercase(), path, "fastapi"));
        }
    }
    // Express. A route's first argument is a path: `app.get('trust proxy fn')`
    // with a setting name is a settings read, not a route (seen in an
    // independent agent's bundled Probot/Express code).
    let ex = Regex::new(r#"\b(?:app|router|\w+Router)\.(get|post|put|patch|delete)\(\s*["'`](/[^"'`]*)["'`]"#).unwrap();
    for c in ex.captures_iter(text) {
        found.push((c.get(0).unwrap().start(), c[1].to_ascii_uppercase(), c[2].to_string(), "express"));
    }
    // NestJS: @Controller('prefix') then @Get(':id').
    let ctl = Regex::new(r#"@Controller\(\s*(?:["']([^"']*)["'])?"#).unwrap();
    if let Some(c) = ctl.captures(text) {
        let prefix = c.get(1).map_or("", |m| m.as_str()).to_string();
        let class_auth = auth_in(&text[..c.get(0).unwrap().start()]).or_else(|| {
            // Guards on the class apply to every method.
            let class_head = &text[c.get(0).unwrap().start()..];
            let end = class_head.find("class ").unwrap_or(0);
            auth_in(&class_head[..end])
        });
        let m = Regex::new(r#"@(Get|Post|Put|Patch|Delete)\(\s*(?:["']([^"']*)["'])?\s*\)"#).unwrap();
        for c2 in m.captures_iter(text) {
            let at = c2.get(0).unwrap().start();
            let p = join(&prefix, c2.get(2).map_or("", |x| x.as_str()));
            found.push((at, c2[1].to_ascii_uppercase(), p, "nestjs"));
        }
        found.sort_by_key(|f| f.0);
        for (i, (at, method, path, fw)) in found.iter().enumerate() {
            let end = found.get(i + 1).map_or(text.len(), |n| n.0);
            let body = &text[*at..end];
            // Decorators between the previous route and this one belong to it.
            let before = if i == 0 { &text[..*at] } else { &text[found[i - 1].0..*at] };
            let tail = before.rfind('\n').map_or(before, |x| &before[..x]);
            let own_decorators = tail
                .lines()
                .rev()
                .take_while(|l| l.trim_start().starts_with('@') || l.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            let dto = body_dto.captures(body).map(|c| c[1].to_string());
            let (p, _) = normalize(path);
            out.push(Route {
                method: method.clone(),
                path: p,
                file: file.into(),
                line: line_of(text, *at),
                body: body.to_string(),
                auth: auth_in(body.lines().take(4).collect::<Vec<_>>().join("\n").as_str())
                    .or(auth_in(&own_decorators))
                    .or(class_auth.clone()),
                framework: fw,
                dto,
            });
        }
        return;
    }
    // Python http.server: do_GET/do_POST comparing the path.
    let h = Regex::new(r"def do_(GET|POST|PUT|PATCH|DELETE)\(self\)").unwrap();
    let hs: Vec<_> = h.captures_iter(text).map(|c| (c.get(0).unwrap().start(), c[1].to_string())).collect();
    for (i, (at, method)) in hs.iter().enumerate() {
        let end = hs.get(i + 1).map_or(text.len(), |n| n.0);
        let body = &text[*at..end];
        for c in path_cmp.captures_iter(body) {
            let p = c.get(2).or(c.get(3)).unwrap().as_str();
            let p = if c.get(3).is_some() { format!("{}/{{id}}", p.trim_end_matches('/')) } else { p.to_string() };
            if p == "/health" {
                continue;
            }
            found.push((at + c.get(0).unwrap().start(), method.clone(), p, "http.server"));
        }
    }
    found.sort_by_key(|f| f.0);
    found.dedup_by(|a, b| a.1 == b.1 && a.2 == b.2);
    for (i, (at, method, path, fw)) in found.iter().enumerate() {
        let end = if *fw == "http.server" {
            hs.iter().map(|h| h.0).find(|h| h > at).unwrap_or(text.len())
        } else {
            // The next route declared after this one (one decorator may declare several methods).
            found[i + 1..].iter().map(|n| n.0).find(|n| n > at).unwrap_or(text.len())
        };
        let body = &text[*at..end];
        let (p, _) = normalize(path);
        out.push(Route {
            method: method.clone(),
            path: p,
            file: file.into(),
            line: line_of(text, *at),
            body: body.to_string(),
            auth: auth_in(body),
            framework: fw,
            dto: None,
        });
    }
}

/// Fields the handler reads, with defaults where the source shows one.
/// (field, location, default) read by a handler.
type Field = (String, &'static str, Option<String>);

fn fields(r: &Route, all: &[(String, String)]) -> (Vec<Field>, bool) {
    let mut out: Vec<Field> = vec![];
    let mut push = |n: &str, loc: &'static str, d: Option<String>| {
        if !out.iter().any(|(x, l, _)| x == n && *l == loc) {
            out.push((n.to_string(), loc, d));
        }
    };
    let pats: &[(&str, &'static str)] = &[
        (r#"request\.form\[\s*["'](\w+)["']\s*\]"#, "form"),
        (r#"request\.form\.get\(\s*["'](\w+)["']"#, "form"),
        (r#"request\.args\.get\(\s*["'](\w+)["']"#, "query"),
        (r#"request\.(?:json|get_json\(\))\[\s*["'](\w+)["']\s*\]"#, "body"),
        (r#"req\.body\.(\w+)"#, "body"),
        (r#"req\.query\.(\w+)"#, "query"),
        (r#"request\.cookies\.get\(\s*["'](\w+)["']"#, "cookie"),
        (r#"req\.cookies\.(\w+)"#, "cookie"),
    ];
    for (p, loc) in pats {
        for c in Regex::new(p).unwrap().captures_iter(&r.body) {
            push(&c[1], loc, None);
        }
    }
    for c in Regex::new(r"const\s*\{([^}]*)\}\s*=\s*req\.body").unwrap().captures_iter(&r.body) {
        for n in
            c[1].split(',').map(|x| x.trim().split([':', '=']).next().unwrap_or("").trim()).filter(|x| !x.is_empty())
        {
            push(n, "body", None);
        }
    }
    // http.server: q.get("sku", "apple") after parse_qs(...query)
    for c in
        Regex::new(r#"\bq\.get\(\s*["'](\w+)["']\s*(?:,\s*["']([^"']*)["'])?\s*\)"#).unwrap().captures_iter(&r.body)
    {
        push(&c[1], "query", c.get(2).map(|m| m.as_str().to_string()));
    }
    let mut known = true;
    let inline = Regex::new(r"@Body\(\)\s*\w+\s*:\s*\{([^}]*)\}").unwrap();
    if let Some(c) = inline.captures(&r.body) {
        // An inline body type: `@Body() body: { a: string; b?: number }`.
        for f in Regex::new(r"(\w+)(\?)?\s*:").unwrap().captures_iter(&c[1]) {
            if f.get(2).is_none() {
                push(&f[1], "body", None);
            }
        }
    } else if let Some(dto) = &r.dto {
        let class = Regex::new(&format!(r"class\s+{dto}\b[^{{]*\{{([^}}]*)\}}")).unwrap();
        match all.iter().find_map(|(_, t)| class.captures(t).map(|c| c[1].to_string())) {
            Some(b) => {
                for c in Regex::new(r"(?m)^\s*(\w+)(\?)?\s*[!:]").unwrap().captures_iter(&b) {
                    if c.get(2).is_none() {
                        push(&c[1], "body", None);
                    }
                }
            }
            None => known = false,
        }
    } else if r.body.contains("@Body()") {
        known = false;
    }
    (out, known)
}

/// Form choices from templates: `name="vote" ... value="a"`.
fn form_values(all: &[(String, String)], field: &str) -> Vec<String> {
    let re = Regex::new(&format!(
        r#"name=["']{field}["'][^>]*value=["']([^"']+)["']|value=["']([^"']+)["'][^>]*name=["']{field}["']"#
    ))
    .unwrap();
    let mut v: Vec<String> = all
        .iter()
        .filter(|(p, _)| p.ends_with(".html"))
        .flat_map(|(_, t)| {
            re.captures_iter(t).map(|c| c.get(1).or(c.get(2)).unwrap().as_str().to_string()).collect::<Vec<_>>()
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

pub fn analyze(root: &Path, dir: &str, service: &str, cfg: &Config) -> Result<Api> {
    let mut all = vec![];
    files(root, &root.join(dir), &mut all);
    let mut routes = vec![];
    for (f, t) in all.iter().filter(|(p, _)| !p.ends_with(".html")) {
        scan(f, t, &mut routes);
    }
    // NestJS `app.setGlobalPrefix('api/v1')` applies to every controller route.
    let gp = Regex::new(r#"setGlobalPrefix\(\s*["']([^"']+)["']"#).unwrap();
    // `app.enableVersioning({ type: VersioningType.URI, defaultVersion: '1' })` puts `/v1` between the global prefix
    // and the controller's path (a controller or handler that sets its own version is not followed).
    let versioning = Regex::new(r#"(?s)enableVersioning\(\s*\{(.*?)\}\s*\)"#).unwrap();
    let default_version = Regex::new(r#"defaultVersion\s*:\s*["'](\w+)["']"#).unwrap();
    let version = all.iter().find_map(|(_, t)| {
        let body = versioning.captures(t)?[1].to_string();
        if !body.contains("VersioningType.URI") {
            return None;
        }
        default_version.captures(&body).map(|c| c[1].to_string())
    });
    let prefix = all.iter().find_map(|(_, t)| gp.captures(t).map(|c| c[1].to_string()));
    if prefix.is_some() || version.is_some() {
        for r in routes.iter_mut().filter(|r| r.framework == "nestjs") {
            if let Some(v) = &version {
                r.path = join(&format!("v{v}"), &r.path);
            }
            if let Some(p) = &prefix {
                r.path = join(p, &r.path);
            }
        }
    }
    let mut api = Api { service: service.into(), ..Default::default() };
    if routes.is_empty() {
        api.gaps.push(gap(
            1,
            Capability::Workloads,
            format!("{service}: {dir}"),
            "no analyzable routes found (Flask, FastAPI, Express, NestJS or http.server)",
            true,
        ));
        return Ok(api);
    }
    let mut seen = BTreeSet::new();
    for r in routes {
        let key = format!("{service}:{} {}", r.method, r.path);
        if !seen.insert(key.clone()) {
            continue;
        }
        // Path characters an id cannot hold (`*`, spaces, parentheses) become `_`.
        let opid = format!("{}{}", r.method.to_ascii_lowercase(), r.path.replace(['/', '{', '}'], "-"))
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || "._:/@+-".contains(c) { c } else { '_' })
            .collect::<String>()
            .trim_end_matches('-')
            .to_string();
        let opid = if opid.ends_with(&r.method.to_ascii_lowercase()) { format!("{opid}-root") } else { opid };
        api.facts.push(fact(
            "route",
            format!("{} {} ({})", r.method, r.path, r.framework),
            &r.file,
            Some(r.line),
            Confidence::Likely,
        ));
        let mut node = new_node(&opid, "client", Boundary::Http, &key);
        node.source = Some(WorkloadSource::Route);
        // No schema: GET is a read by convention; anything else is left to
        // the evidence (never an assumed immediate write).
        node.expect = (r.method == "GET").then_some(Expectation::Read);
        let (mut slots, mut params, mut consumes) = (vec![], BTreeMap::new(), vec![]);
        let (_, names) = normalize(&r.path);
        for n in &names {
            match param_entity(&r.path, n) {
                Some(kind) => {
                    if !slots.iter().any(|s: &Slot| s.id.as_str() == kind) {
                        slots.push(slot(&kind, &format!("entity:{kind}")));
                    }
                    if let Some(v) = cfg.fixture(&kind).or_else(|| cfg.fixture(n)) {
                        params.insert(kind.clone(), v);
                    }
                    consumes.push((kind.clone(), kind.clone()));
                    node.inputs.insert(format!("path.{n}"), Binding::Slot { slot: id(&kind)? });
                }
                None => match cfg.fixture(n) {
                    Some(v) => {
                        node.inputs.insert(format!("path.{n}"), Binding::Literal { value: v });
                    }
                    None => {
                        api.gaps.push(gap(
                            api.gaps.len() + 1,
                            Capability::Workloads,
                            key.clone(),
                            format!("path parameter {n} has no fixture value ([fixtures] {n} in {CONFIG})"),
                            true,
                        ));
                    }
                },
            }
        }
        let (fs, known) = fields(&r, &all);
        let mut form = false;
        let mut cookie_principal = None;
        for (name, loc, default) in &fs {
            if *loc == "cookie" {
                // A cookie a declared principal presents identifies that principal.
                let owner = cfg.principal.iter().find(|p| {
                    p.header.eq_ignore_ascii_case("cookie")
                        && p.value.split(';').any(|c| c.split_once('=').is_some_and(|(k, _)| k.trim() == name))
                });
                let b = match owner {
                    Some(p) => {
                        let cred = format!("cred/{}/{name}", p.id);
                        slots.push(slot(&cred, "secret"));
                        cookie_principal = Some(p.id.clone());
                        Binding::Slot { slot: id(&cred)? }
                    }
                    None => Binding::Generated {
                        generator: id("fresh")?,
                        params: [("prefix".to_string(), Value::str(name.replace('_', "-")))].into(),
                    },
                };
                node.inputs.insert(format!("cookie.{name}"), b);
                continue;
            }
            if r.method == "GET" && matches!(*loc, "form" | "body") {
                continue; // a handler shared by several methods reads the body only for writes
            }
            let choices = form_values(&all, name);
            let b = if let Some(v) = cfg.fixture(name) {
                Binding::Literal { value: v }
            } else if !choices.is_empty() {
                Binding::Generated {
                    generator: id("choice")?,
                    params: [
                        ("values".to_string(), Value::List(choices.iter().map(Value::str).collect())),
                        ("index".to_string(), Value::int(0)),
                    ]
                    .into(),
                }
            } else if let Some(d) = default {
                Binding::Literal { value: d.parse::<i128>().map(Value::int).unwrap_or_else(|_| Value::str(d)) }
            } else if name.ends_with("_id") || name.ends_with("Id") {
                match param_entity("", name) {
                    Some(k) if cfg.fixture(&k).is_some() => Binding::Literal { value: cfg.fixture(&k).unwrap() },
                    _ => Binding::Generated {
                        generator: id("fresh")?,
                        params: [("prefix".to_string(), Value::str(name.replace('_', "-")))].into(),
                    },
                }
            } else {
                Binding::Literal { value: Value::str(name) }
            };
            let path = match *loc {
                "form" => {
                    form = true;
                    format!("body.{name}")
                }
                "query" => format!("query.{name}"),
                _ => format!("body.{name}"),
            };
            node.inputs.insert(path, b);
        }
        if form {
            node.inputs.insert(
                "header.Content-Type".into(),
                Binding::Literal { value: Value::str("application/x-www-form-urlencoded") },
            );
        }
        let mut blocked = None;
        if !known {
            blocked = Some(format!("{key}: request body type could not be resolved from source (DTO class not found)"));
        }
        let mut principal = cookie_principal;
        if let Some(a) = &r.auth {
            match cfg.principal.iter().find(|p| {
                p.scheme.as_deref().is_none_or(|s| s == "bearer" || a.to_lowercase().contains(&s.to_lowercase()))
            }) {
                Some(p) => principal = Some(p.id.clone()),
                None => {
                    blocked = Some(format!(
                        "{key} requires {a}; no test principal is declared, and Geometer does not perform login flows ([[principal]] in {CONFIG})"
                    ))
                }
            }
        }
        if let Some(b) = &blocked {
            api.gaps.push(gap(api.gaps.len() + 1, Capability::Workloads, key.clone(), b.clone(), true));
        }
        // A collection POST that returns `<kind>_id`/`id` produces the entity.
        let mut produces = None;
        if r.method == "POST" && !r.path.ends_with('}') {
            let kind = singular(r.path.trim_end_matches('/').rsplit('/').next().unwrap_or(""));
            if !kind.is_empty() {
                for f in [format!("{kind}_id"), "id".into()] {
                    if r.body.contains(&format!("\"{f}\""))
                        || r.body.contains(&format!("'{f}'"))
                        || r.body.contains(&format!("{f}:"))
                    {
                        slots.push(slot(&kind, &format!("entity:{kind}")));
                        node.outputs.insert(f.clone(), id(&kind)?);
                        produces = Some((f, kind.clone()));
                        break;
                    }
                }
            }
        }
        if let Some(c) = cfg.completion_for(&key) {
            node.expect = Some(Expectation::AsyncAck);
            node.completion = Some(completion(c, &node));
        }
        api.ops.push(Op {
            key,
            id: opid,
            method: r.method.clone(),
            path: r.path.clone(),
            node,
            slots,
            params,
            consumes,
            produces,
            negative: None,
            principal,
            blocked,
        });
    }
    Ok(api)
}

/// The port a service's source listens on, when the source says so
/// literally (`app.run(port=80)`, `listen(3000)`, `("0.0.0.0", 8000)`,
/// `PORT ?? 3000`, a Dockerfile `EXPOSE`).
pub fn guess_port(root: &Path, dir: &str) -> Option<u16> {
    // What the image says wins over what the source defaults to: `var port = process.env.PORT || 4000` listens on 80
    // in an image that sets `ENV PORT=80` (the voting app's result service), and its EXPOSE says so too.
    let dockerfile = std::fs::read_to_string(root.join(dir).join("Dockerfile")).ok();
    if let Some(df) = &dockerfile {
        for p in [r"(?mi)^ENV\s+PORT\s*[= ]\s*[\x22']?(\d{2,5})", r"(?m)^EXPOSE\s+(\d{2,5})"] {
            if let Some(n) = Regex::new(p).unwrap().captures(df).and_then(|c| c[1].parse().ok()) {
                return Some(n);
            }
        }
    }
    let mut all = vec![];
    files(root, &root.join(dir), &mut all);
    let pats = [
        r"\.run\([^)]*port\s*=\s*(\d{2,5})",
        r"\.listen\(\s*(\d{2,5})",
        r#"\(\s*["']0\.0\.0\.0["']\s*,\s*(\d{2,5})\s*\)"#,
        r"PORT\s*(?:\?\?|\|\|)\s*(\d{2,5})",
        r#"["']PORT["']\s*,\s*(\d{2,5})"#,
        r#"--bind["'=,\s]+[\w.]*:(\d{2,5})"#,
    ];
    for p in pats {
        let re = Regex::new(p).unwrap();
        if let Some(n) = all.iter().find_map(|(_, t)| re.captures(t).and_then(|c| c[1].parse().ok())) {
            return Some(n);
        }
    }
    None
}
