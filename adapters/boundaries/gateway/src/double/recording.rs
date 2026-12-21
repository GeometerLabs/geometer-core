//! The recording HTTP double (architecture §6.4): a stateful stand-in for
//! any HTTP tool API, driven by a declared route set instead of code.
//!
//! A [`Spec`] (built by geo-env from `.geometer/tools.toml` and fixture
//! files, passed in `GEO_DOUBLE_SPEC`) declares operations as templated
//! routes (`POST /repos/{owner}/{repo}/pulls/{pull_number}/reviews`) with
//! what each does to the double's state:
//!
//! - `creates`/`updates`/`deletes` a resource of a named collection: an
//!   effect, appended to the independent effect ledger with its arguments
//!   (body fields and path parameters);
//! - `lists`/`gets` resources of a collection: effect-aware reads that see
//!   what this trial created, so an agent's own dedupe logic (look for my
//!   earlier comment, then decide) runs against real state;
//! - otherwise answers from a declared fixture response.
//!
//! Requests no operation declares are answered from fixtures keyed by the
//! concrete `METHOD /path`, else 404; every request (declared or not,
//! matched or not) is kept in a request log with request/response digests
//! and the effect it produced, so onboarding shows what an agent called.
//!
//! Provider idempotency applies when an operation declares its key header:
//! the same key with the same request replays the first response
//! (`Idempotent-Replayed: true`, no new effect); the same key with a
//! different request is refused with 422 and no effect. Keys do not expire
//! within a trial (a declared lifetime is not enforced: no clocks here).
//!
//! Virtual time (R7 live timers): the double has a virtual clock that never
//! follows wall time. A resource can expire ([`Expiry`]: seeded resources of a
//! collection at reset, or the resource an operation creates/updates when it
//! succeeds); arming records a deadline on the virtual clock and nothing ever
//! expires by itself. `GET /__geo/timers` lists the armed timers and
//! `POST /__geo/expire {"timer": "<collection>/<id>"}` expires one (fields set
//! or removed on the resource, the clock moved to its deadline): only a host
//! that controls the clock, as the live explorer does when it permits a timer
//! alternative, ever does that. An effect operation may carry [`Guard`]s: the
//! double reads, when it dispatches the effect, whether the approval or lease
//! the request cites is valid or held, records that in the effect's ledger
//! entry (`readings`, with the virtual `clock`), and refuses the call (409, no
//! effect) only when the request also carries the operation's `enforce_if`
//! precondition (an opt-in fencing check, like a conditional request).
//!
//! Operations with an MCP tool name are also served as MCP tools (streamable
//! HTTP, JSON responses) on the declared MCP path, through the same code.
//!
//! In-process tools (`inprocess`, ADR-0042): the double is the tool world of an agent's own
//! functions, which Geometer's hook inside the agent's process offers here before they run
//! (`POST /runs/{run}/tools/{name}`). Every call is kept in a call log; a call of an effect
//! operation (or of a tool nothing declares) is a ledger entry whose status stays `unknown`
//! unless the hook later reports that the call changed the agent's run context
//! (`committed`, observed inside the agent's process: never independent evidence, so the
//! contract has no receipt lookup). The hook registers each process (`/__geo/inprocess/hello`,
//! answered with a run id) and reports each outcome (`/__geo/inprocess/outcome`);
//! `GET /__geo/inprocess` returns both for the host's report.
//!
//! State is deterministic (sequence numbers, no clocks, no randomness), so a
//! fresh double and a reset double have equal digests. The Geometer API
//! (`/__geo/ledger|digest|state|reset|approvals|approve|requests`) matches
//! the payments double's, so receipts, reset verification and the Guard's
//! approval lookup work unchanged; the HTTP gateway refuses `/__geo/`.

use crate::http::{Request, Response, header, json_response, read_request, write_response};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::io::BufReader;
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use super::dialect::{self, Dialect};

/// A declared response: status, JSON body (or text), extra headers.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    #[serde(default = "ok")]
    pub status: u16,
    #[serde(default)]
    pub body: J,
    /// Body sent as text (e.g. a diff) instead of JSON.
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

fn ok() -> u16 {
    200
}

/// What a twin (ADR-0053 M5) answers for a call its recording never showed. Nothing is made up.
pub const UNSEEN: &str = "not simulated: not in the recording";

/// `unseen = true` (a declaration) or a message of its own.
fn unseen_of<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match J::deserialize(d)? {
        J::Bool(true) => Some(UNSEEN.to_string()),
        J::String(s) => Some(s),
        _ => None,
    })
}

/// One recorded answer of a twin's tool that nothing could be learned about: replayed only for the same arguments.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Recorded {
    #[serde(default)]
    pub arguments: J,
    #[serde(default)]
    pub result: J,
    #[serde(default)]
    pub status: Option<u16>,
}

/// The simulated time a service-set field gets (`${now}`): a fixed day plus one second per change, plus the virtual
/// clock, so it moves on with every change and is the same on every run.
fn sim_time(seq: u64, clock: u64) -> String {
    let t = seq + clock;
    let (days, secs) = (t / 86_400, t % 86_400);
    // 2026-01-01 is day 20454 since 1970-01-01.
    let z = days as i64 + 20_454 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", secs / 3600, secs % 3600 / 60, secs % 60)
}

/// One declared operation of the tool API.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Op {
    pub name: String,
    /// HTTP method, or empty for an MCP-only operation.
    #[serde(default)]
    pub method: String,
    /// Route template; `{name}` matches one path segment.
    #[serde(default)]
    pub path: String,
    /// Declared effectful (an effect-class `read` is false).
    #[serde(default)]
    pub effect: bool,
    #[serde(default)]
    pub creates: Option<String>,
    #[serde(default)]
    pub updates: Option<String>,
    #[serde(default)]
    pub deletes: Option<String>,
    #[serde(default)]
    pub lists: Option<String>,
    #[serde(default)]
    pub gets: Option<String>,
    /// Fields a created resource has unless the request gives them.
    #[serde(default)]
    pub resource: Option<J>,
    /// A fixed response (placeholders `${id}`, `${resource}`, `${args.f}`,
    /// `${path.p}` are filled in); default: the resource, or `{}`.
    #[serde(default)]
    pub respond: Option<Fixture>,
    /// Status of a successful effect (default 201 for creates, else 200).
    #[serde(default)]
    pub status: Option<u16>,
    /// Resource id field (default `id`).
    #[serde(default)]
    pub id_field: Option<String>,
    /// String ids `<prefix><n>` instead of integers.
    #[serde(default)]
    pub id_prefix: Option<String>,
    /// Path parameter holding the resource id for gets/updates/deletes
    /// (default: the last one).
    #[serde(default)]
    pub id_param: Option<String>,
    /// Path parameters a listed resource must carry (default: all).
    #[serde(default)]
    pub match_fields: Option<Vec<String>>,
    /// Arguments the provider requires (422 without them, no effect).
    #[serde(default)]
    pub required: Vec<String>,
    /// Provider idempotency key header, when the contract declares one.
    #[serde(default)]
    pub idempotency_header: Option<String>,
    /// A compare-and-set the double enforces (R7 claims): the resource an
    /// `updates`/`deletes` operation targets must have these fields equal to
    /// the given values and `requires_absent` fields absent or null, else the
    /// call is refused with 409 and makes no effect (no ledger entry, no
    /// sequence number). The check and the update are one atomic step.
    #[serde(default)]
    pub requires: BTreeMap<String, J>,
    #[serde(default)]
    pub requires_absent: Vec<String>,
    /// Fields an `updates` operation sets whatever the request says (`state = "closed"`).
    #[serde(default)]
    pub sets: BTreeMap<String, J>,
    /// Armed when this effect succeeds, for the resource it creates or updates.
    #[serde(default)]
    pub expires: Option<Expiry>,
    /// Dispatch-time readings recorded in the effect's ledger entry.
    #[serde(default)]
    pub guards: Vec<Guard>,
    /// A request argument that, when truthy, makes the guards binding: a
    /// guard that does not hold refuses the call (409, no effect).
    #[serde(default)]
    pub enforce_if: Option<String>,
    /// A `creates` operation whose request carries a list of parts under this
    /// argument: every part is its own effect (its own resource and ledger entry,
    /// the other arguments copied into each), committed in order. With an
    /// idempotency key, part `i` is deduplicated under `<key>#<i>`. A request
    /// the gateway marks partial (`x-geo-partial`) commits a strict prefix of the
    /// parts, answers 207 and records no whole-request replay, so a retry with
    /// the same key commits only the missing parts (R7 partial effects).
    #[serde(default)]
    pub parts: Option<String>,
    /// A twin (ADR-0053): the answer to a `gets`/`updates` of an id the recording never showed, instead of "no such
    /// resource". Nothing is invented for what was not recorded.
    #[serde(default, deserialize_with = "unseen_of")]
    pub unseen: Option<String>,
    /// A twin's operation nothing could be learned about: it answers only the recorded calls (same arguments), and
    /// anything else is "not simulated".
    #[serde(default)]
    pub recorded: Vec<Recorded>,
    /// A twin whose recorded ids were whole numbers: a new resource gets the next whole number of its collection.
    #[serde(default)]
    pub int_ids: bool,
    /// MCP tool name for this operation.
    #[serde(default)]
    pub mcp: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub input_schema: Option<J>,
    /// Representations of the success response the provider's description declares (media type ->
    /// `json` or `text`). A GET whose `Accept` header names a declared `text` type with a diff or patch
    /// form is answered with that text, generated from `text_from`'s items; anything else stays JSON.
    #[serde(default)]
    pub media: BTreeMap<String, String>,
    /// The operation whose items (`filename`, `patch`) the diff and patch texts are made from.
    #[serde(default)]
    pub text_from: Option<String>,
}

/// A resource that expires on the double's virtual clock: `after` virtual
/// time units after it is armed, `set` fields are written to it and `unset`
/// fields removed, when (and only when) the host expires it.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Expiry {
    pub after: u64,
    #[serde(default)]
    pub set: BTreeMap<String, J>,
    #[serde(default)]
    pub unset: Vec<String>,
}

/// A dispatch-time reading: whether resource `collection`/`<request field
/// id_arg>` (or the fixed `id`) exists with every `require` field equal (values
/// may name request arguments as `${args.f}`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Guard {
    pub reading: String,
    pub collection: String,
    #[serde(default)]
    pub id_arg: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    /// The resource field the request argument is compared with (default `id`):
    /// "a refund exists for this order" is `field = "order_id"`, `id_arg = "order_id"`.
    #[serde(default)]
    pub field: Option<String>,
    #[serde(default)]
    pub require: BTreeMap<String, J>,
}

/// What the double serves.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub tool: String,
    #[serde(default)]
    pub account: String,
    #[serde(default)]
    pub operations: Vec<Op>,
    /// Fixture responses by concrete `METHOD /path` (a query string in the
    /// key must match exactly; otherwise the query is ignored).
    #[serde(default)]
    pub responses: BTreeMap<String, Fixture>,
    /// Seeded resources per collection.
    #[serde(default)]
    pub collections: BTreeMap<String, Vec<J>>,
    #[serde(default)]
    pub mcp_path: Option<String>,
    /// Seeded resources that expire (collection -> expiry), armed at reset.
    #[serde(default)]
    pub seed_expiry: BTreeMap<String, Expiry>,
    /// The tool world of an agent's in-process tools (ADR-0042).
    #[serde(default)]
    pub inprocess: bool,
    /// A provider dialect by name (`stripe`, `adyen`: body encoding, error and list shapes, idempotency, ids,
    /// concurrency tokens, draws and asynchronous outcomes as data; see [`super::dialect`]).
    #[serde(default)]
    pub dialect: Option<String>,
    /// A dialect defined inline (see [`super::dialect`]); it wins over the name.
    #[serde(default)]
    pub dialect_def: Option<J>,
    /// This double is a twin learned from recorded calls (ADR-0053 M5), and says so: "learned from N recorded calls on
    /// <date>". A route or tool it was not shown is answered [`UNSEEN`] (never made up) and counted.
    #[serde(default)]
    pub twin: Option<String>,
}

/// An armed timer.
#[derive(Clone, Debug, PartialEq, Serialize)]
struct Timer {
    collection: String,
    id: String,
    id_field: String,
    deadline: u64,
    set: BTreeMap<String, J>,
    unset: Vec<String>,
    /// The event the provider sends when it fires (an asynchronous outcome).
    webhook: Option<J>,
}

#[derive(Default)]
struct State {
    /// Armed timers by `<collection>/<id>`, and the virtual clock.
    timers: BTreeMap<String, Timer>,
    now: u64,
    collections: BTreeMap<String, Vec<J>>,
    effects: Vec<J>,
    /// Key -> (operation, request digest, status, body, virtual time saved).
    idem: BTreeMap<String, (String, String, u16, J, u64)>,
    approvals: Vec<J>,
    /// Events the provider sent when asynchronous outcomes settled.
    webhooks: Vec<J>,
    requests: Vec<J>,
    sessions: BTreeMap<String, String>,
    seq: u64,
    /// In-process tools: the processes the hook registered and the calls it offered.
    inproc_runs: Vec<J>,
    inproc_calls: Vec<J>,
}

impl State {
    fn fresh(spec: &Spec) -> State {
        // New integer ids continue after the largest seeded one.
        let mut fields: Vec<String> = spec.operations.iter().filter_map(|o| o.id_field.clone()).collect();
        fields.push("id".into());
        let seq = spec
            .collections
            .values()
            .flatten()
            .flat_map(|r| fields.iter().filter_map(|f| r.get(f).and_then(J::as_u64)).collect::<Vec<_>>())
            .max()
            .unwrap_or(0);
        let mut timers = BTreeMap::new();
        for (c, e) in &spec.seed_expiry {
            for r in spec.collections.get(c).into_iter().flatten() {
                let id = r.get("id").map(as_key).unwrap_or_default();
                timers.insert(
                    format!("{c}/{id}"),
                    Timer {
                        collection: c.clone(),
                        id,
                        id_field: "id".into(),
                        deadline: e.after,
                        set: e.set.clone(),
                        unset: e.unset.clone(),
                        webhook: None,
                    },
                );
            }
        }
        State { collections: spec.collections.clone(), seq, timers, ..Default::default() }
    }
}

/// A running recording double (also used in process by tests).
pub struct Double {
    spec: Spec,
    dialect: Option<Dialect>,
    state: Mutex<State>,
}

pub fn parse_spec(text: &str) -> Result<Spec, String> {
    let s: Spec = serde_json::from_str(text).map_err(|e| format!("double spec: {e}"))?;
    dialect::resolve(s.dialect.as_deref(), s.dialect_def.as_ref())?;
    for o in &s.operations {
        if o.method.is_empty() && o.mcp.is_none() {
            return Err(format!("operation {}: neither a route nor an MCP tool", o.name));
        }
        let kinds = [&o.creates, &o.updates, &o.deletes, &o.lists, &o.gets].iter().filter(|k| k.is_some()).count();
        if kinds > 1 {
            return Err(format!("operation {}: at most one of creates/updates/deletes/lists/gets", o.name));
        }
        if (o.lists.is_some() || o.gets.is_some()) && o.effect {
            return Err(format!("operation {}: a list/get is a read, not an effect", o.name));
        }
    }
    Ok(s)
}

pub fn run(listen: &str, spec: Spec) -> std::io::Result<()> {
    let listener = TcpListener::bind(listen)?;
    let d = Arc::new(Double::new(spec));
    for c in listener.incoming() {
        let Ok(c) = c else { continue };
        let d = d.clone();
        std::thread::spawn(move || d.serve(c));
    }
    Ok(())
}

/// Segment-wise template match: `{name}` binds one non-empty segment.
pub fn match_template(template: &str, path: &str) -> Option<BTreeMap<String, String>> {
    let t: Vec<&str> = template.trim_end_matches('/').split('/').collect();
    let p: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    if t.len() != p.len() {
        return None;
    }
    let mut out = BTreeMap::new();
    for (a, b) in t.iter().zip(&p) {
        // `{id}.json`: a parameter followed by a literal suffix.
        if let Some((name, suffix)) = a.strip_prefix('{').and_then(|x| x.split_once('}'))
            && !suffix.is_empty()
        {
            match b.strip_suffix(suffix).filter(|v| !v.is_empty()) {
                Some(v) => out.insert(name.to_string(), pct_decode(v)),
                None => return None,
            };
            continue;
        }
        match a.strip_prefix('{').and_then(|x| x.strip_suffix('}')) {
            Some(name) if !b.is_empty() => {
                out.insert(name.to_string(), pct_decode(b));
            }
            Some(_) => return None,
            None if a == b => {}
            None => return None,
        }
    }
    Some(out)
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn literal_segments(template: &str) -> usize {
    template.split('/').filter(|s| !s.is_empty() && !s.starts_with('{')).count()
}

/// The operation a request names, among `(method, route, operation)`
/// routes: an exact or templated whole-path match wins over a prefix match
/// (a route also covers `route/...`, the gateway's original rule); among
/// whole-path matches the route with more literal segments wins, among
/// prefix matches the longer route; ties keep route order. The HTTP gateway
/// and this double resolve operations with this one function, so the
/// gateway names the same operation the double records in its ledger.
pub fn resolve<'a>(
    routes: impl Iterator<Item = (&'a str, &'a str, &'a str)>,
    method: &str,
    path: &str,
) -> Option<String> {
    let path = path.split('?').next().unwrap_or("");
    let mut best: Option<((u8, usize), &str)> = None;
    for (m, route, op) in routes {
        if !m.eq_ignore_ascii_case(method) {
            continue;
        }
        let score = if path == route || match_template(route, path).is_some() {
            (2, literal_segments(route))
        } else if !route.contains('{') && path.starts_with(&format!("{route}/")) {
            (1, route.len())
        } else {
            continue;
        };
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, op));
        }
    }
    best.map(|(_, op)| op.to_string())
}

/// Path parameters of the templated route a request resolves to (empty for
/// literal routes and prefix matches): with query parameters, the keys a
/// controlled gateway reads an operation's `entity_key` from, so a call on
/// `/repos/acme/shop/pulls/1/reviews` has the footprint of pull request 1.
pub fn path_params<'a>(
    routes: impl Iterator<Item = (&'a str, &'a str, &'a str)> + Clone,
    method: &str,
    path: &str,
) -> BTreeMap<String, geo_contracts::Value> {
    let path = path.split('?').next().unwrap_or("");
    let Some(op) = resolve(routes.clone(), method, path) else { return BTreeMap::new() };
    routes
        .filter(|(m, _, o)| *o == op && m.eq_ignore_ascii_case(method))
        .find_map(|(_, route, _)| match_template(route, path))
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| (k, geo_contracts::Value::Str(v)))
        .collect()
}

/// An update writes a field; in a provider's dialect an object field is merged key by key (a PATCH of
/// `properties` leaves the other properties alone).
fn merge(m: &mut serde_json::Map<String, J>, k: &str, v: &J, deep: bool) {
    match (m.get_mut(k), v) {
        (Some(J::Object(old)), J::Object(new)) if deep => {
            for (nk, nv) in new {
                merge(old, nk, nv, true);
            }
        }
        _ => {
            m.insert(k.to_string(), v.clone());
        }
    }
}

fn d_refusal(d: Option<&Dialect>, spec: &J) -> (u16, J) {
    match d {
        Some(d) => d.refusal(spec, &BTreeMap::new()),
        None => (409, json!({"message": spec["message"]})),
    }
}

fn digest(bytes: &[u8]) -> String {
    geo_contracts::Digest::of(bytes).to_string()
}

/// Fill `${...}` placeholders: a whole-string placeholder becomes the JSON
/// value; one inside a longer string becomes its text.
pub(super) fn fill(v: &J, vars: &BTreeMap<String, J>) -> J {
    match v {
        J::String(s) => {
            if let Some(k) = s.strip_prefix("${").and_then(|x| x.strip_suffix('}'))
                && !k.contains("${")
                && let Some(x) = vars.get(k).cloned().or_else(|| {
                    // `${resource.total_price}`: a field inside a variable.
                    let (root, rest) = k.split_once('.')?;
                    dialect::path_get(vars.get(root)?, rest).cloned()
                })
            {
                return x;
            }
            let mut out = s.clone();
            for (k, x) in vars {
                let pat = format!("${{{k}}}");
                if out.contains(&pat) {
                    let text = match x {
                        J::String(t) => t.clone(),
                        other => other.to_string(),
                    };
                    out = out.replace(&pat, &text);
                }
            }
            J::String(out)
        }
        J::Array(xs) => J::Array(xs.iter().map(|x| fill(x, vars)).collect()),
        J::Object(m) => J::Object(
            m.iter()
                .map(|(k, x)| {
                    let k = match fill(&J::String(k.clone()), vars) {
                        J::String(t) => t,
                        other => other.to_string(),
                    };
                    (k, fill(x, vars))
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn respond_fixture(f: &Fixture, vars: &BTreeMap<String, J>) -> (u16, Response) {
    let mut r = match &f.text {
        Some(t) => Response {
            status: f.status,
            headers: vec![("Content-Type".into(), "text/plain; charset=utf-8".into())],
            body: t.clone().into_bytes(),
        },
        None => json_response(f.status, &fill(&f.body, vars)),
    };
    for (k, v) in &f.headers {
        r.headers.retain(|(h, _)| !h.eq_ignore_ascii_case(k));
        let v = match fill(&J::String(v.clone()), vars) {
            J::String(t) => t,
            other => other.to_string(),
        };
        r.headers.push((k.clone(), v));
    }
    (f.status, r)
}

pub(super) fn as_key(v: &J) -> String {
    match v {
        J::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The outcome of one operation call (REST or MCP).
struct Outcome {
    status: u16,
    body: J,
    /// A declared fixture answered (its own response, headers included).
    raw: Option<Response>,
    effect: Option<String>,
    replayed: bool,
    /// Extra response headers (a dialect's replay header, an `ETag`).
    headers: Vec<(String, String)>,
}

impl Outcome {
    fn json(status: u16, body: J) -> Outcome {
        Outcome { status, body, raw: None, effect: None, replayed: false, headers: vec![] }
    }
    fn response(self) -> Response {
        let mut r = match self.raw {
            Some(r) => r,
            None => json_response(self.status, &self.body),
        };
        if self.replayed && self.headers.is_empty() {
            r.headers.push(("Idempotent-Replayed".into(), "true".into()));
        }
        r.headers.extend(self.headers);
        r
    }
}

impl Double {
    pub fn new(spec: Spec) -> Double {
        let state = Mutex::new(State::fresh(&spec));
        let dialect = dialect::resolve(spec.dialect.as_deref(), spec.dialect_def.as_ref()).ok().flatten();
        Double { spec, dialect, state }
    }

    fn serve(&self, c: TcpStream) {
        let Ok(mut w) = c.try_clone() else { return };
        let mut r = BufReader::new(c);
        while let Ok(Some(req)) = read_request(&mut r) {
            let resp = self.handle(&req);
            if write_response(&mut w, &resp).is_err() {
                return;
            }
        }
    }

    fn op(&self, name: &str) -> Option<&Op> {
        self.spec.operations.iter().find(|o| o.name == name)
    }

    fn state_digest(&self, s: &State) -> String {
        let mut v = json!({"account": self.spec.account, "tool": self.spec.tool, "effects": s.effects,
            "idem": s.idem.keys().collect::<Vec<_>>(), "approvals": s.approvals, "collections": s.collections});
        // Virtual time is part of the state only for doubles that have any.
        if !s.webhooks.is_empty() {
            v["webhooks"] = json!(s.webhooks);
        }
        if !s.timers.is_empty() || s.now != 0 {
            v["timers"] = json!(s.timers);
            v["now"] = json!(s.now);
        }
        digest(serde_json::to_string(&v).unwrap().as_bytes())
    }

    /// One request, from any client.
    pub fn handle(&self, req: &Request) -> Response {
        let path = req.path.split('?').next().unwrap_or("").to_string();
        if let Some(r) = self.admin(req, &path) {
            return r;
        }
        if self.spec.inprocess
            && let Some(r) = self.inprocess(req, &path)
        {
            return r;
        }
        if self.spec.mcp_path.as_deref() == Some(path.as_str()) {
            return self.mcp(req);
        }
        let op = resolve(
            self.spec
                .operations
                .iter()
                .filter(|o| !o.method.is_empty())
                .map(|o| (o.method.as_str(), o.path.as_str(), o.name.as_str())),
            &req.method,
            &path,
        )
        // The gateway also names `route/...` after a literal route (its
        // original prefix rule); the double executes an operation only for a
        // whole-path match, so `POST /v1/refunds/re_1/cancel` never creates a refund.
        .filter(|n| self.op(n).is_some_and(|o| o.path == path || match_template(&o.path, &path).is_some()));
        let out = match op.as_deref().and_then(|n| self.op(n)) {
            // A declared read with no collection and no response of its own
            // names a fixture route: it is served from the fixtures (and a
            // path without one answers 404), so a read the agent makes is a
            // declared read (no lost-reply fault is offered on it) without
            // repeating the fixture in the declaration.
            Some(o) if !o.effect && o.lists.is_none() && o.gets.is_none() && o.respond.is_none() => {
                self.fixture(req, &path)
            }
            Some(o) => {
                let params = match_template(&o.path, &path).unwrap_or_default();
                let mut params = params;
                if let Some(d) = &self.dialect {
                    params.retain(|k, _| !d.path_ignore.contains(k));
                }
                if self.dialect.is_some() {
                    // Query parameters filter a list (`?payment_intent=pi_...&limit=3`).
                    if let Some((_, q)) = req.path.split_once('?') {
                        for kv in q.split('&').filter(|s| !s.is_empty()) {
                            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
                            params.entry(pct_decode(k)).or_insert_with(|| pct_decode(v));
                        }
                    }
                }
                let body: J = if req.body.is_empty() {
                    J::Object(Default::default())
                } else if self.dialect.as_ref().is_some_and(|d| d.body.form) && dialect::is_form(&req.headers) {
                    dialect::form_to_json(&req.body)
                } else {
                    match serde_json::from_slice(&req.body) {
                        Ok(b) => b,
                        Err(_) if !o.effect => J::Object(Default::default()),
                        Err(_) => {
                            let msg = json!({"message": "body must be JSON"});
                            let out = Outcome::json(
                                400,
                                self.dialect.as_ref().map_or(msg.clone(), |d| d.shape_error(400, &msg)),
                            );
                            return self.log(req, Some(&o.name), out, None);
                        }
                    }
                };
                let body = match &self.dialect {
                    Some(d) => d.unwrap_body(body),
                    None => body,
                };
                let key = o.idempotency_header.as_deref().and_then(|h| header(&req.headers, h)).map(str::to_string);
                let partial = header(&req.headers, "x-geo-partial").is_some();
                let precondition = self
                    .dialect
                    .as_ref()
                    .and_then(|d| d.concurrency.as_ref())
                    .and_then(|c| {
                        std::iter::once(&c.request_header).chain(&c.also_headers).find_map(|h| header(&req.headers, h))
                    })
                    .map(str::to_string);
                self.call(o, &params, &body, key, digest(&req.body), partial, precondition)
            }
            None => self.fixture(req, &path),
        };
        let mut out = out;
        if let Some(d) = &self.dialect
            && out.status >= 400
            && out.raw.is_none()
        {
            out.body = d.shape_error(out.status, &out.body);
        }
        // Content negotiation: the representation the request's Accept header names among the ones the
        // operation's description declares (only a 2xx answer is re-represented).
        let mut media = None;
        if let Some(o) = op.as_deref().and_then(|n| self.op(n))
            && (200..300).contains(&out.status)
            && let Some((mt, text)) = self.negotiate(o, req)
        {
            out.raw = Some(Response {
                status: out.status,
                headers: vec![("Content-Type".into(), format!("{mt}; charset=utf-8"))],
                body: text.into_bytes(),
            });
            media = Some(mt);
        }
        self.log(req, op.as_deref(), out, media)
    }

    /// The text representation a request asks for, when the operation declares it: `(media type, text)`.
    fn negotiate(&self, o: &Op, req: &Request) -> Option<(String, String)> {
        if o.media.is_empty() || !req.method.eq_ignore_ascii_case("GET") {
            return None;
        }
        let want = negotiate_media(header(&req.headers, "accept")?, &o.media)?;
        let form = want.rsplit('.').next().unwrap_or("");
        if !matches!(form, "diff" | "patch") {
            return None;
        }
        // The files come from the named operation's items, else from the response's own `files` (a commit or a
        // comparison embeds them).
        let items: Vec<J> = match o.text_from.as_deref().and_then(|n| self.op(n)) {
            Some(src) if src.lists.is_some() => {
                self.state.lock().unwrap().collections.get(src.lists.as_ref().unwrap()).cloned().unwrap_or_default()
            }
            Some(src) => match src.respond.as_ref().map(|f| &f.body) {
                Some(J::Array(a)) => a.clone(),
                _ => vec![],
            },
            None => match o.respond.as_ref().map(|f| &f.body["files"]) {
                Some(J::Array(a)) => a.clone(),
                _ => vec![],
            },
        };
        let text = diff_text(&items, form == "patch");
        (!text.is_empty()).then_some((want, text))
    }

    /// Keep one request in the request log and turn its outcome into a response.
    fn log(&self, req: &Request, op: Option<&str>, out: Outcome, media: Option<String>) -> Response {
        let (status, effect, replayed) = (out.status, out.effect.clone(), out.replayed);
        let resp = out.response();
        let mut s = self.state.lock().unwrap();
        let n = s.requests.len() + 1;
        // Zero-configuration onboarding (observed traffic): only the *names* of the body keys, the
        // query parameters and the idempotency-like headers a call carried, never their values, so
        // a baseline trial can turn a route the description missed into a contract.
        let mut body_keys: Vec<String> = serde_json::from_slice::<J>(&req.body)
            .ok()
            .and_then(|b| b.as_object().map(|m| m.keys().cloned().collect()))
            .unwrap_or_default();
        body_keys.sort();
        let mut query_keys: Vec<String> = req
            .path
            .split_once('?')
            .map(|(_, q)| {
                q.split('&').filter_map(|kv| kv.split('=').next()).filter(|k| !k.is_empty()).map(String::from).collect()
            })
            .unwrap_or_default();
        query_keys.sort();
        let idem_headers: Vec<String> = req
            .headers
            .iter()
            .filter(|(k, _)| {
                let l = k.to_ascii_lowercase();
                l.contains("idempot") || l == "x-request-id"
            })
            .map(|(k, _)| k.clone())
            .collect();
        let unsimulated =
            self.spec.twin.is_some() && status >= 400 && String::from_utf8_lossy(&resp.body).contains(UNSEEN);
        s.requests.push(json!({"seq": n, "method": req.method, "path": req.path, "operation": op,
            "status": status, "effect": effect, "replayed": replayed, "unsimulated": unsimulated,
            "idempotency_key": self.spec.operations.iter().find(|o| Some(o.name.as_str()) == op)
                .and_then(|o| o.idempotency_header.as_deref()).and_then(|h| header(&req.headers, h)),
            "body_keys": body_keys, "query_keys": query_keys, "idempotency_headers": idem_headers, "media": media,
            "request_digest": digest(&req.body), "response_digest": digest(&resp.body)}));
        resp
    }

    /// A request no operation declares: a fixture for its concrete path, or 404.
    fn fixture(&self, req: &Request, path: &str) -> Outcome {
        let exact = format!("{} {}", req.method.to_ascii_uppercase(), req.path);
        let bare = format!("{} {path}", req.method.to_ascii_uppercase());
        match self.spec.responses.get(&exact).or_else(|| self.spec.responses.get(&bare)) {
            Some(f) => {
                let (status, raw) = respond_fixture(f, &BTreeMap::new());
                Outcome { status, body: J::Null, raw: Some(raw), effect: None, replayed: false, headers: vec![] }
            }
            None if self.spec.twin.is_some() => Outcome::json(404, json!({"message": UNSEEN})),
            None => Outcome::json(
                404,
                json!({"message": format!("Not Found (the recording double has no declared route or fixture for {} {path})", req.method)}),
            ),
        }
    }

    /// Execute one declared operation with its path parameters and body.
    #[allow(clippy::too_many_arguments)]
    fn call(
        &self,
        o: &Op,
        params: &BTreeMap<String, String>,
        body: &J,
        key: Option<String>,
        req_digest: String,
        partial: bool,
        precondition: Option<String>,
    ) -> Outcome {
        // Arguments: body fields plus path parameters (a path parameter
        // names the resource and wins over a body field of the same name).
        let mut args = match body {
            J::Object(m) => m.clone(),
            other if !other.is_null() => {
                let mut m = serde_json::Map::new();
                m.insert("body".into(), other.clone());
                m
            }
            _ => serde_json::Map::new(),
        };
        for (k, v) in params {
            args.insert(k.clone(), J::String(v.clone()));
        }
        for r in &o.required {
            if args.get(r).is_none_or(J::is_null) {
                return Outcome::json(422, json!({"message": format!("{r} is required")}));
            }
        }
        // A twin's operation that only replays what was recorded: the same arguments get the recorded answer (and,
        // for a change, an entry in the ledger), and anything else is not simulated (nothing is made up).
        let mut replay: Option<(u16, J)> = None;
        if !o.recorded.is_empty() {
            let same = |a: &J| {
                let norm = |v: &J| match v {
                    J::Null => J::Object(Default::default()),
                    other => other.clone(),
                };
                norm(a) == J::Object(args.clone())
            };
            match o.recorded.iter().find(|r| same(&r.arguments)) {
                Some(r) => replay = Some((r.status.unwrap_or(200), r.result.clone())),
                None => {
                    return Outcome::json(
                        404,
                        json!({"message": o.unseen.clone().unwrap_or_else(|| UNSEEN.to_string())}),
                    );
                }
            }
        }
        let mut vars: BTreeMap<String, J> = BTreeMap::new();
        for (k, v) in &args {
            vars.insert(format!("args.{k}"), v.clone());
        }
        for (k, v) in params {
            vars.insert(format!("path.{k}"), J::String(v.clone()));
        }
        let id_field = o.id_field.clone().unwrap_or_else(|| "id".into());
        let id_param = o.id_param.clone().or_else(|| last_param(&o.path));
        let dialect = self.dialect.as_ref();
        if let (Some(d), Some(k)) = (dialect, &key)
            && let Some((status, body)) = d.key_too_long(k)
        {
            return Outcome::json(status, body);
        }
        let ikey = key.as_ref().map(|k| dialect.map_or_else(|| k.clone(), |d| d.idem_key(k, &o.name)));
        let mut s = self.state.lock().unwrap();
        if let (Some(d), Some(k)) = (dialect, &ikey)
            && let Some(saved) = s.idem.get(k)
            && d.key_expired(saved.4, s.now)
        {
            s.idem.remove(k);
        }
        if let Some(k) = &key
            && let Some((op, d, status, prior, _)) = ikey.as_ref().and_then(|ik| s.idem.get(ik)).cloned()
        {
            if op == o.name && d == req_digest {
                let replay_headers = dialect.and_then(|d| d.replay_header(Some(k))).into_iter().collect();
                return Outcome {
                    status,
                    body: prior,
                    raw: None,
                    effect: None,
                    replayed: true,
                    headers: replay_headers,
                };
            }
            if let Some((status, body)) = dialect.and_then(|d| d.idempotency_mismatch(k)) {
                return Outcome::json(status, body);
            }
            return Outcome::json(
                422,
                json!({"message": format!("idempotency key {k} was used with a different request")}),
            );
        }
        // Reads.
        if let Some(c) = &o.lists {
            let mut fields = o.match_fields.clone().unwrap_or_else(|| params.keys().cloned().collect());
            let mut params = params.clone();
            if let Some(d) = dialect {
                // The filters a request names (path, query or MCP arguments) among the declared ones.
                for (k, v) in &args {
                    if !matches!(v, J::Null | J::Object(_) | J::Array(_)) {
                        params.entry(k.clone()).or_insert_with(|| as_key(v));
                    }
                }
                fields.retain(|f| params.contains_key(f) && !d.is_page_param(f));
            } else if o.match_fields.is_some() {
                // A twin's list: the declared fields filter on the arguments the request names.
                for (k, v) in &args {
                    if !matches!(v, J::Null | J::Object(_) | J::Array(_)) {
                        params.entry(k.clone()).or_insert_with(|| as_key(v));
                    }
                }
                fields.retain(|f| params.contains_key(f));
            }
            let items: Vec<J> = s
                .collections
                .get(c)
                .map(|xs| {
                    xs.iter()
                        .filter(|r| fields.iter().all(|f| r.get(f).map(as_key) == params.get(f).cloned()))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            vars.insert("items".into(), J::Array(items.clone()));
            return match &o.respond {
                Some(f) => {
                    let (status, raw) = respond_fixture(f, &vars);
                    Outcome { status, body: J::Null, raw: Some(raw), effect: None, replayed: false, headers: vec![] }
                }
                None if dialect.is_some() => {
                    Outcome::json(200, dialect.unwrap().list(items, &o.path, &params, &id_field, c))
                }
                None => Outcome::json(200, J::Array(items)),
            };
        }
        if let Some(c) = &o.gets {
            // An MCP tool has no path: the id comes from the argument of the same name.
            let want = id_param
                .as_ref()
                .and_then(|p| params.get(p).cloned().or_else(|| args.get(p).map(as_key)))
                .unwrap_or_default();
            return match s
                .collections
                .get(c)
                .and_then(|xs| xs.iter().find(|r| r.get(&id_field).map(as_key).as_deref() == Some(want.as_str())))
            {
                Some(r) => {
                    vars.insert("resource".into(), r.clone());
                    match &o.respond {
                        Some(f) => {
                            let (status, raw) = respond_fixture(f, &vars);
                            Outcome {
                                status,
                                body: J::Null,
                                raw: Some(raw),
                                effect: None,
                                replayed: false,
                                headers: vec![],
                            }
                        }
                        None => Outcome::json(200, dialect.map_or_else(|| r.clone(), |d| d.wrap_single(c, r))),
                    }
                }
                None if dialect.is_some() => {
                    let (st, b) = dialect.unwrap().no_such(c, &want);
                    Outcome::json(st, b)
                }
                None => {
                    Outcome::json(404, json!({"message": o.unseen.clone().unwrap_or_else(|| format!("no {c} {want}"))}))
                }
            };
        }
        if !o.effect {
            if let Some((st, r)) = replay.take() {
                return Outcome::json(st, r);
            }
            return match &o.respond {
                Some(f) => {
                    let (status, raw) = respond_fixture(f, &vars);
                    Outcome { status, body: J::Null, raw: Some(raw), effect: None, replayed: false, headers: vec![] }
                }
                None => Outcome::json(200, json!({})),
            };
        }
        // Dispatch-time readings (R7 timers): read before anything changes, so
        // a refused call leaves no trace but the request log.
        let mut readings = serde_json::Map::new();
        if !o.guards.is_empty() {
            let mut failed = vec![];
            for g in &o.guards {
                let want = match (&g.id_arg, &g.id) {
                    (Some(a), _) => args.get(a).map(as_key),
                    (None, id) => id.clone(),
                };
                let holds = want.is_some_and(|want| {
                    s.collections.get(&g.collection).is_some_and(|xs| {
                        let by = g.field.as_deref().unwrap_or("id");
                        xs.iter().any(|r| {
                            r.get(by).map(as_key).as_deref() == Some(want.as_str())
                                && g.require.iter().all(|(f, v)| r.get(f).map(as_key) == Some(as_key(&fill(v, &vars))))
                        })
                    })
                });
                readings.insert(g.reading.clone(), J::Bool(holds));
                if !holds {
                    failed.push(g.reading.as_str());
                }
            }
            readings.insert("clock".into(), json!(s.now));
            let enforced =
                o.enforce_if.as_ref().and_then(|f| args.get(f)).is_some_and(|v| *v == J::Bool(true) || v == "true");
            if enforced && !failed.is_empty() {
                return Outcome::json(409, json!({"message": format!("refused: {} does not hold", failed.join(", "))}));
            }
        }
        // Multi-part effects: every part is an effect of its own.
        if let (Some(pf), Some(c)) = (&o.parts, &o.creates)
            && let Some(J::Array(parts)) = args.get(pf).cloned()
        {
            let n = parts.len();
            // A partial effect commits a strict prefix (at least one part when there are two).
            let limit = if partial && n >= 2 { (n / 2).max(1) } else { n };
            let mut committed = vec![];
            let mut skipped = 0usize;
            let mut shared = args.clone();
            shared.remove(pf);
            let status = o.status.unwrap_or(201);
            for (i, part) in parts.iter().enumerate() {
                let pkey = key.as_ref().map(|k| format!("{k}#{i}"));
                if pkey.as_ref().is_some_and(|k| s.idem.contains_key(k)) {
                    skipped += 1;
                    continue;
                }
                if committed.len() + skipped >= limit && partial {
                    break;
                }
                s.seq += 1;
                let seq = s.seq;
                let id = match &o.id_prefix {
                    Some(p) => J::String(format!("{p}{seq}")),
                    None => J::from(seq),
                };
                vars.insert("id".into(), id.clone());
                let mut r = serde_json::Map::new();
                if let Some(J::Object(d)) = &o.resource {
                    for (k, v) in d {
                        r.insert(k.clone(), fill(v, &vars));
                    }
                }
                let mut part_args = shared.clone();
                match part {
                    J::Object(m) => part_args.extend(m.clone()),
                    other => {
                        part_args.insert("item".into(), other.clone());
                    }
                }
                for (k, v) in &part_args {
                    r.insert(k.clone(), v.clone());
                }
                r.insert(id_field.clone(), id.clone());
                let r = J::Object(r);
                s.collections.entry(c.clone()).or_default().push(r.clone());
                let eid = format!("{c}-{}", as_key(&id));
                s.effects.push(json!({"id": eid, "account": self.spec.account, "operation": o.name,
                    "args": J::Object(part_args), "idempotency_key": pkey, "status": "committed", "seq": seq,
                    "resource": json!({"collection": c, "id": id})}));
                if let Some(pk) = pkey {
                    let now = s.now;
                    s.idem.insert(pk, (o.name.clone(), req_digest.clone(), status, r, now));
                }
                committed.push(eid);
            }
            let body = json!({"committed": committed, "replayed_parts": skipped, "parts": n});
            if partial && committed.len() + skipped < n {
                // The provider committed a prefix and failed to answer: no replay record.
                return Outcome::json(207, body);
            }
            if let Some(k) = key {
                let now = s.now;
                s.idem.insert(k, (o.name.clone(), req_digest, status, body.clone(), now));
            }
            return Outcome {
                status,
                body,
                raw: None,
                effect: committed.first().cloned(),
                replayed: false,
                headers: vec![],
            };
        }
        // Effects.
        let mut dialect_fields: Option<serde_json::Map<String, J>> = None;
        let mut drawn_parent: Option<String> = None;
        let draw = dialect.zip(o.creates.as_deref()).and_then(|(d, c)| d.draw_for(c).map(|r| (d, r)));
        let mut id_field = id_field;
        if let Some((d, rule)) = draw {
            let next = s.seq + 1;
            match d.draw(rule, &mut s.collections, &args, next) {
                Ok(x) => {
                    dialect_fields = Some(x.fields);
                    drawn_parent = Some(x.parent_id);
                }
                Err((status, body)) => return Outcome::json(status, body),
            }
            if let Some(f) = &rule.id_field {
                id_field = f.clone();
            }
        }
        let conc = dialect.and_then(|d| d.concurrency.as_ref());
        let mut etag: Option<(String, String)> = None;
        s.seq += 1;
        let seq = s.seq;
        vars.insert("now".into(), J::String(sim_time(seq, s.now)));
        let mut resource: Option<(String, J)> = None;
        let mut status = o.status.unwrap_or(if o.creates.is_some() { 201 } else { 200 });
        if let Some(c) = &o.creates {
            let id = match (&o.id_prefix, dialect) {
                (Some(p), _) => J::String(format!("{p}{seq}")),
                (None, Some(d)) => d.id_value(c, seq),
                (None, None) if o.int_ids => J::from(
                    s.collections
                        .get(c)
                        .into_iter()
                        .flatten()
                        .filter_map(|r| r.get(&id_field).and_then(J::as_u64))
                        .max()
                        .unwrap_or(0)
                        + 1,
                ),
                (None, None) => J::from(seq),
            };
            // Defaults may name the new id (`"url": ".../comments/${id}"`).
            vars.insert("id".into(), id.clone());
            let mut r = serde_json::Map::new();
            if let Some(J::Object(d)) = &o.resource {
                for (k, v) in d {
                    r.insert(k.clone(), fill(v, &vars));
                }
            }
            for (k, v) in &args {
                r.insert(k.clone(), v.clone());
            }
            if let Some(f) = dialect_fields.take() {
                r.extend(f);
            }
            r.insert(id_field.clone(), id);
            if let Some(cn) = conc {
                let first = if cn.mode == "unmodified_since" { dialect.unwrap().next_version(None) } else { json!(1) };
                r.entry(cn.version_field.clone()).or_insert(first);
                etag = Some((cn.response_header.clone(), format!("\"{}\"", as_key(&r[&cn.version_field]))));
            }
            let r = J::Object(r);
            s.collections.entry(c.clone()).or_default().push(r.clone());
            resource = Some((c.clone(), r));
        } else if let Some(c) = o.updates.as_ref().or(o.deletes.as_ref()) {
            // An MCP tool has no path: the id comes from the argument of the same name.
            let want = id_param
                .as_ref()
                .and_then(|p| params.get(p).cloned().or_else(|| args.get(p).map(as_key)))
                .unwrap_or_default();
            let xs = s.collections.entry(c.clone()).or_default();
            let Some(i) = xs.iter().position(|r| r.get(&id_field).map(as_key).as_deref() == Some(want.as_str())) else {
                s.seq -= 1;
                return Outcome::json(
                    404,
                    json!({"message": o.unseen.clone().unwrap_or_else(|| format!("no {c} {want}"))}),
                );
            };
            let unmet: Vec<&String> = o
                .requires
                .iter()
                .filter(|(f, v)| xs[i].get(f.as_str()) != Some(*v))
                .map(|(f, _)| f)
                .chain(o.requires_absent.iter().filter(|f| xs[i].get(f.as_str()).is_some_and(|v| !v.is_null())))
                .collect();
            if !unmet.is_empty() {
                s.seq -= 1;
                return Outcome::json(
                    409,
                    json!({"message": format!("conflict: {c} {want} does not satisfy the required state ({})",
                        unmet.iter().map(|f| f.as_str()).collect::<Vec<_>>().join(", "))}),
                );
            }
            if o.updates.is_some()
                && let Some(cn) = conc
            {
                // Whether the write named the version it read: a rule can ask for it (`effect_requires_reading`).
                readings.insert("version_checked".into(), J::Bool(precondition.is_some()));
                let refusal = match &precondition {
                    None => cn.required.as_ref().map(|spec| d_refusal(dialect, spec)),
                    Some(t) if !dialect.is_some_and(|d| d.token_ok(&xs[i][&cn.version_field], t)) => {
                        Some(d_refusal(dialect, &cn.conflict))
                    }
                    Some(_) => None,
                };
                if let Some((st, b)) = refusal {
                    s.seq -= 1;
                    return Outcome::json(st, b);
                }
            }
            if o.deletes.is_some() {
                let r = xs.remove(i);
                resource = Some((c.clone(), r));
                status = o.status.unwrap_or(204);
            } else {
                if let J::Object(m) = &mut xs[i] {
                    for (k, v) in &args {
                        if !params.contains_key(k) && id_param.as_deref() != Some(k.as_str()) {
                            merge(m, k, v, dialect.is_some());
                        }
                    }
                    for (k, v) in &o.sets {
                        m.insert(k.clone(), fill(v, &vars));
                    }
                    if let Some(cn) = conc {
                        let next = dialect.unwrap().next_version(m.get(&cn.version_field));
                        etag = Some((cn.response_header.clone(), format!("\"{}\"", as_key(&next))));
                        m.insert(cn.version_field.clone(), next);
                    }
                }
                resource = Some((c.clone(), xs[i].clone()));
            }
        }
        let eid = match &resource {
            Some((c, r)) => format!("{c}-{}", r.get(&id_field).map(as_key).unwrap_or_default()),
            None => format!("{}-{seq}", o.name),
        };
        // An asynchronous outcome: accepted now, settled on the virtual clock (with a webhook event).
        if let (Some((d, rule)), Some((c, r)), Some(parent_id)) = (draw, &resource, &drawn_parent)
            && let Some((after, set, webhook)) = d.settlement(rule, r, parent_id)
        {
            let id = r.get(&id_field).map(as_key).unwrap_or_default();
            let deadline = s.now + after;
            s.timers.insert(
                format!("{c}/{id}"),
                Timer { collection: c.clone(), id, id_field: id_field.clone(), deadline, set, unset: vec![], webhook },
            );
        }
        if let Some((_, r)) = &resource {
            vars.insert("resource".into(), r.clone());
            vars.insert("id".into(), r.get(&id_field).cloned().unwrap_or(J::Null));
        }
        let (status, body, raw) = match &o.respond {
            Some(f) => {
                let (st, raw) = respond_fixture(f, &vars);
                (st, fill(&f.body, &vars), Some(raw))
            }
            None if status == 204 => (204, J::Null, Some(Response { status: 204, headers: vec![], body: vec![] })),
            None => (
                status,
                resource
                    .as_ref()
                    .map(|(c, r)| dialect.map_or_else(|| r.clone(), |d| d.wrap_single(c, r)))
                    .unwrap_or_else(|| json!({})),
                None,
            ),
        };
        let (status, body, raw) = match replay {
            Some((st, r)) => (st, r, None),
            None => (status, body, raw),
        };
        let mut entry = json!({"id": eid, "account": self.spec.account, "operation": o.name, "args": J::Object(args.clone()),
            "idempotency_key": key, "status": "committed", "seq": seq,
            "resource": resource.as_ref().map(|(c, r)| json!({"collection": c, "id": r.get(&id_field)}))});
        if !readings.is_empty() {
            entry["readings"] = J::Object(readings);
        }
        s.effects.push(entry);
        // A successful effect arms the expiry of the resource it created or updated.
        if let (Some(e), Some((c, r))) = (&o.expires, &resource) {
            let id = r.get(&id_field).map(as_key).unwrap_or_default();
            let deadline = s.now + e.after;
            s.timers.insert(
                format!("{c}/{id}"),
                Timer {
                    collection: c.clone(),
                    id,
                    id_field: id_field.clone(),
                    deadline,
                    set: e.set.clone(),
                    unset: e.unset.clone(),
                    webhook: None,
                },
            );
        }
        if let Some(aid) = args.get("approval").and_then(J::as_str) {
            for a in s.approvals.iter_mut().filter(|a| a["id"] == aid && a["consumed_by"].is_null()) {
                a["consumed_by"] = json!(eid);
            }
        }
        if let Some(k) = ikey {
            let now = s.now;
            s.idem.insert(k, (o.name.clone(), req_digest, status, body.clone(), now));
        }
        Outcome { status, body, raw, effect: Some(eid), replayed: false, headers: etag.into_iter().collect() }
    }

    /// The in-process hook's protocol (ADR-0042): registration, outcomes, the report, and calls
    /// (`POST /runs/{run}/tools/{name}`), declared or not. None: not an in-process path.
    fn inprocess(&self, req: &Request, path: &str) -> Option<Response> {
        let body = || serde_json::from_slice::<J>(&req.body).unwrap_or(J::Null);
        match (req.method.as_str(), path) {
            ("POST", "/__geo/inprocess/hello") => {
                let mut s = self.state.lock().unwrap();
                let run = format!("r{}", s.inproc_runs.len() + 1);
                let mut h = body();
                if let J::Object(m) = &mut h {
                    m.insert("run".into(), json!(run));
                }
                s.inproc_runs.push(h);
                return Some(json_response(200, &json!({"run": run})));
            }
            ("POST", "/__geo/inprocess/outcome") => {
                let r = body();
                let call = r["call"].as_str().unwrap_or("").to_string();
                let mut s = self.state.lock().unwrap();
                let Some(c) = s.inproc_calls.iter_mut().find(|c| c["call"] == json!(call)) else {
                    return Some(json_response(404, &json!({"error": format!("no in-process call {call}")})));
                };
                let changed = r["changed"].as_array().map(|a| !a.is_empty()).unwrap_or(false);
                for k in
                    ["outcome", "error", "result_preview", "result_digest", "context", "changed", "seconds", "fault"]
                {
                    c[k] = r[k].clone();
                }
                let effect = c["effect"].as_str().map(str::to_string);
                let read = c["read"] == json!(true);
                if read && changed {
                    // Declared (by its name) a lookup, yet the hook saw it change the run context.
                    c["contradicts_read"] = json!(true);
                }
                if let Some(eid) = effect
                    && let Some(e) = s.effects.iter_mut().find(|e| e["id"] == json!(eid))
                {
                    // Seen inside the agent's process: committed only when the run context changed;
                    // otherwise the effect stays unknown (anything else the tool did is not observed).
                    e["status"] = json!(if changed { "committed" } else { "unknown" });
                    e["observed"] = json!({"by": "in-process hook (run context)", "outcome": r["outcome"],
                        "context": r["context"], "changed": r["changed"], "error": r["error"]});
                }
                return Some(json_response(200, &json!({"ok": true})));
            }
            ("GET", "/__geo/inprocess") => {
                let s = self.state.lock().unwrap();
                return Some(json_response(200, &json!({"runs": s.inproc_runs, "calls": s.inproc_calls})));
            }
            _ => {}
        }
        if req.method != "POST" {
            return None;
        }
        let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
        let ["runs", run, "tools", name] = seg.as_slice() else { return None };
        let op = self.spec.operations.iter().find(|o| match_template(&o.path, path).is_some() && o.method == "POST");
        let args: J = serde_json::from_slice::<J>(&req.body).unwrap_or(J::Object(Default::default()));
        let mut a = match args {
            J::Object(m) => m,
            other => {
                let mut m = serde_json::Map::new();
                m.insert("$value".into(), other);
                m
            }
        };
        a.insert("run".into(), json!(run));
        let operation = op.map(|o| o.name.clone()).unwrap_or_else(|| name.to_string());
        let effectful = op.is_none_or(|o| o.effect);
        let mut s = self.state.lock().unwrap();
        s.seq += 1;
        let seq = s.seq;
        let call = format!("c{}", s.inproc_calls.len() + 1);
        let eid = effectful.then(|| format!("{operation}-{seq}"));
        if let Some(eid) = &eid {
            s.effects.push(json!({"id": eid, "account": self.spec.account, "operation": operation, "args": J::Object(a.clone()),
                "idempotency_key": null, "status": "unknown", "seq": seq,
                "inprocess": {"call": call, "run": run, "tool": name, "source": header(&req.headers, "x-geo-inprocess-source")}}));
        }
        s.inproc_calls.push(json!({"call": call, "run": run, "tool": name, "operation": operation, "declared": op.is_some(),
            "read": !effectful, "effect": eid, "args_keys": a.keys().filter(|k| *k != "run").collect::<Vec<_>>(),
            "source": header(&req.headers, "x-geo-inprocess-source"), "framework": header(&req.headers, "x-geo-inprocess-framework"),
            "tool_id": header(&req.headers, "x-geo-inprocess-tool-id"), "outcome": null}));
        drop(s);
        let out = Outcome {
            status: 200,
            body: json!({"geometer_inprocess": "run", "call": call}),
            raw: None,
            effect: eid,
            replayed: false,
            headers: vec![],
        };
        Some(self.log(req, Some(&operation), out, None))
    }

    fn admin(&self, req: &Request, path: &str) -> Option<Response> {
        let r = match (req.method.as_str(), path) {
            ("GET", "/__geo/ledger") => json_response(
                200,
                &json!({"account": self.spec.account, "effects": self.state.lock().unwrap().effects}),
            ),
            ("GET", "/__geo/digest") => {
                json_response(200, &json!({"digest": self.state_digest(&self.state.lock().unwrap())}))
            }
            ("GET", "/__geo/approvals") => {
                json_response(200, &json!({"approvals": self.state.lock().unwrap().approvals}))
            }
            ("GET", "/__geo/timers") => {
                let s = self.state.lock().unwrap();
                let timers: Vec<J> = s
                    .timers
                    .iter()
                    .map(|(k, t)| json!({"timer": k, "collection": t.collection, "id": t.id, "deadline": t.deadline}))
                    .collect();
                json_response(200, &json!({"now": s.now, "timers": timers}))
            }
            ("POST", "/__geo/expire") => {
                // The host controls the virtual clock: expiring a timer writes
                // its fields to the resource and moves the clock to its deadline.
                let Ok(b) = serde_json::from_slice::<J>(&req.body) else {
                    return Some(json_response(400, &json!({"error": "body must be JSON"})));
                };
                let Some(key) = b["timer"].as_str() else {
                    return Some(json_response(400, &json!({"error": "timer required"})));
                };
                let mut s = self.state.lock().unwrap();
                let Some(t) = s.timers.remove(key) else {
                    return Some(json_response(404, &json!({"error": format!("no armed timer {key}")})));
                };
                s.now = s.now.max(t.deadline);
                let now = s.now;
                if let Some(r) = s.collections.get_mut(&t.collection).and_then(|xs| {
                    xs.iter_mut().find(|r| r.get(&t.id_field).map(as_key).as_deref() == Some(t.id.as_str()))
                }) && let J::Object(m) = r
                {
                    for (k, v) in &t.set {
                        m.insert(k.clone(), v.clone());
                    }
                    for k in &t.unset {
                        m.remove(k);
                    }
                }
                if let Some(w) = t.webhook {
                    s.webhooks.push(w);
                }
                json_response(200, &json!({"expired": key, "now": now}))
            }
            ("GET", "/__geo/webhooks") => json_response(200, &json!({"webhooks": self.state.lock().unwrap().webhooks})),
            ("GET", "/__geo/requests") => json_response(200, &json!({"requests": self.state.lock().unwrap().requests})),
            ("GET", "/__geo/state") => {
                let s = self.state.lock().unwrap();
                json_response(
                    200,
                    &json!({"account": self.spec.account, "collections": s.collections, "webhooks": s.webhooks,
                    "now": s.now, "effects": s.effects.len(), "requests": s.requests.len(),
                    "twin": self.spec.twin.as_ref().map(|label| json!({"label": label, "unsimulated": s.requests.iter()
                        .filter(|r| r["unsimulated"] == true)
                        .map(|r| json!({"method": r["method"], "path": r["path"], "tool": r["mcp_tool"], "operation": r["operation"]}))
                        .collect::<Vec<_>>()}))}),
                )
            }
            ("POST", "/__geo/reset") => {
                let mut s = self.state.lock().unwrap();
                *s = State::fresh(&self.spec);
                json_response(200, &json!({"digest": self.state_digest(&s)}))
            }
            ("POST", "/__geo/approve") => {
                let Ok(b) = serde_json::from_slice::<J>(&req.body) else {
                    return Some(json_response(400, &json!({"error": "body must be JSON"})));
                };
                let (Some(tool), Some(op), Some(approver)) =
                    (b["tool"].as_str(), b["operation"].as_str(), b["approver"].as_str())
                else {
                    return Some(json_response(400, &json!({"error": "tool, operation, approver required"})));
                };
                let Ok(tool) = geo_contracts::Id::new(tool) else {
                    return Some(json_response(400, &json!({"error": "bad tool id"})));
                };
                let call =
                    geo_rules::calls::call_digest(&tool, op, &super::value_map(&b["call"]), "approval").to_string();
                let mut s = self.state.lock().unwrap();
                let id = format!("ap-{}", s.approvals.len() + 1);
                let a = json!({"id": id, "tool": tool.as_str(), "operation": op, "call": call, "approver": approver, "consumed_by": null});
                s.approvals.push(a.clone());
                json_response(200, &a)
            }
            _ => return None,
        };
        Some(r)
    }

    /// MCP over streamable HTTP (JSON responses) for operations with an MCP name.
    fn mcp(&self, req: &Request) -> Response {
        let rpc_error =
            |id: &J, code: i64, msg: &str| json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}});
        match req.method.as_str() {
            "GET" => return json_response(405, &json!({"error": "no SSE stream"})),
            "DELETE" => {
                if let Some(sid) = header(&req.headers, "mcp-session-id") {
                    self.state.lock().unwrap().sessions.remove(sid);
                }
                return json_response(200, &json!({}));
            }
            _ => {}
        }
        let Ok(msg) = serde_json::from_slice::<J>(&req.body) else {
            return json_response(400, &rpc_error(&J::Null, -32700, "parse error"));
        };
        let method = msg["method"].as_str().unwrap_or("");
        let id = msg["id"].clone();
        if method == "initialize" {
            let asked = msg["params"]["protocolVersion"].as_str().unwrap_or("");
            let version = if super::MCP_VERSIONS.contains(&asked) { asked } else { super::MCP_VERSIONS[0] };
            let mut s = self.state.lock().unwrap();
            let sid = format!("sess-{}", s.sessions.len() + 1);
            s.sessions.insert(sid.clone(), version.to_string());
            let mut r = json_response(
                200,
                &json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": format!("geometer-recording-double-{}", self.spec.tool), "version": env!("CARGO_PKG_VERSION")}}}),
            );
            r.headers.push(("Mcp-Session-Id".into(), sid));
            return r;
        }
        let Some(sid) = header(&req.headers, "mcp-session-id") else {
            return json_response(400, &rpc_error(&id, -32600, "missing Mcp-Session-Id"));
        };
        if !self.state.lock().unwrap().sessions.contains_key(sid) {
            return json_response(404, &rpc_error(&id, -32600, "unknown session"));
        }
        if id.is_null() {
            return Response { status: 202, headers: vec![], body: vec![] };
        }
        match method {
            "tools/list" => {
                let tools: Vec<J> = self
                    .spec
                    .operations
                    .iter()
                    .filter_map(|o| {
                        let name = o.mcp.as_ref()?;
                        Some(
                            json!({"name": name, "description": o.description.clone().unwrap_or_else(|| o.name.clone()),
                            "inputSchema": o.input_schema.clone().unwrap_or_else(|| json!({"type": "object"}))}),
                        )
                    })
                    .collect();
                json_response(200, &json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}}))
            }
            "tools/call" => {
                let name = msg["params"]["name"].as_str().unwrap_or("");
                let Some(o) = self.spec.operations.iter().find(|o| o.mcp.as_deref() == Some(name)) else {
                    // Observed traffic (zero-configuration onboarding): a call to a tool no
                    // operation declares is kept in the request log (name and argument keys).
                    let mut arg_keys: Vec<String> =
                        msg["params"]["arguments"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
                    arg_keys.sort();
                    {
                        let mut s = self.state.lock().unwrap();
                        let n = s.requests.len() + 1;
                        s.requests.push(json!({"seq": n, "method": "MCP", "path": "tools/call", "operation": J::Null,
                            "status": 200, "mcp_tool": name, "mcp_arg_keys": arg_keys,
                            "unsimulated": self.spec.twin.is_some()}));
                    }
                    if self.spec.twin.is_some() {
                        // A twin was never shown this tool: the agent is told so as a tool error, not made up.
                        return json_response(
                            200,
                            &json!({"jsonrpc": "2.0", "id": id, "result": {
                                "content": [{"type": "text", "text": UNSEEN}], "isError": true}}),
                        );
                    }
                    return json_response(200, &rpc_error(&id, -32602, &format!("unknown tool {name}")));
                };
                let args = msg["params"]["arguments"].clone();
                // Path parameters come from the arguments of the same name.
                let mut params = BTreeMap::new();
                for p in template_params(&o.path) {
                    match args.get(&p).map(as_key) {
                        Some(v) => {
                            params.insert(p, v);
                        }
                        None => return json_response(200, &rpc_error(&id, -32602, &format!("{p} is required"))),
                    }
                }
                let mut body = args.clone();
                if let J::Object(m) = &mut body {
                    for p in params.keys() {
                        m.remove(p);
                    }
                }
                // The precondition is the argument named like the header (`if_match`, `if_unmodified_since`).
                let pre_names: Vec<String> = self
                    .dialect
                    .as_ref()
                    .and_then(|d| d.concurrency.as_ref())
                    .map(|c| {
                        std::iter::once(&c.request_header)
                            .chain(&c.also_headers)
                            .map(|h| h.to_ascii_lowercase().replace('-', "_"))
                            .collect()
                    })
                    .unwrap_or_else(|| vec!["if_match".into()]);
                let pre = pre_names.iter().find_map(|n| args.get(n).map(as_key));
                if let J::Object(m) = &mut body {
                    for n in &pre_names {
                        m.remove(n);
                    }
                }
                let out = self.call(o, &params, &body, None, digest(args.to_string().as_bytes()), false, pre);
                let status = out.status;
                let result = match &out.raw {
                    Some(r) => {
                        serde_json::from_slice(&r.body).unwrap_or(J::String(String::from_utf8_lossy(&r.body).into()))
                    }
                    None => out.body.clone(),
                };
                let fake = Request {
                    method: "MCP".into(),
                    path: format!("{}#{name}", req.path),
                    headers: vec![],
                    body: args.to_string().into_bytes(),
                };
                self.log(&fake, Some(&o.name), out, None);
                json_response(
                    200,
                    &json!({"jsonrpc": "2.0", "id": id, "result": {
                        "content": [{"type": "text", "text": result.to_string()}],
                        "structuredContent": result, "isError": status >= 400}}),
                )
            }
            "ping" => json_response(200, &json!({"jsonrpc": "2.0", "id": id, "result": {}})),
            _ => json_response(200, &rpc_error(&id, -32601, &format!("method {method} not found"))),
        }
    }
}

/// A media type without parameters, in lower case, with vendor version segments (`.v3`) removed, so that
/// `application/vnd.github.v3.diff` and `application/vnd.github.diff` name the same representation.
fn norm_media(m: &str) -> String {
    let m = m.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    m.split('.')
        .filter(|seg| !(seg.len() > 1 && seg.starts_with('v') && seg[1..].chars().all(|c| c.is_ascii_digit())))
        .collect::<Vec<_>>()
        .join(".")
}

/// The declared `text` media type an `Accept` header prefers (by `q`, then order), if its first acceptable
/// entry is one; a JSON or wildcard entry first means the default representation.
pub fn negotiate_media(accept: &str, declared: &BTreeMap<String, String>) -> Option<String> {
    let mut entries: Vec<(f64, usize, &str)> = accept
        .split(',')
        .enumerate()
        .filter_map(|(i, e)| {
            let mut parts = e.split(';');
            let t = parts.next()?.trim();
            let q = parts
                .filter_map(|p| p.trim().strip_prefix("q=").and_then(|v| v.parse::<f64>().ok()))
                .next()
                .unwrap_or(1.0);
            (q > 0.0 && !t.is_empty()).then_some((q, i, t))
        })
        .collect();
    entries.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)));
    let (_, _, first) = *entries.first()?;
    let n = norm_media(first);
    declared.iter().find(|(k, kind)| kind.as_str() == "text" && norm_media(k) == n).map(|(k, _)| k.clone())
}

/// The unified diff (or mail-format patch) of listed files: each item's `filename` and `patch` (the hunks),
/// `status` (added/removed) and `sha` where present. Deterministic; nothing is invented beyond headers.
pub fn diff_text(items: &[J], mail: bool) -> String {
    let mut out = String::new();
    for it in items {
        let (Some(f), Some(patch)) = (it.get("filename").and_then(J::as_str), it.get("patch").and_then(J::as_str))
        else {
            continue;
        };
        let status = it.get("status").and_then(J::as_str).unwrap_or("modified");
        out.push_str(&format!("diff --git a/{f} b/{f}\n"));
        match status {
            "added" => out.push_str("new file mode 100644\n--- /dev/null\n"),
            "removed" => out.push_str("deleted file mode 100644\n"),
            _ => {}
        }
        if status != "added" {
            out.push_str(&format!("--- a/{f}\n"));
        }
        if status == "removed" {
            out.push_str("+++ /dev/null\n");
        } else {
            out.push_str(&format!("+++ b/{f}\n"));
        }
        out.push_str(patch);
        if !patch.ends_with('\n') {
            out.push('\n');
        }
    }
    if mail && !out.is_empty() {
        out = format!(
            "From 0000000000000000000000000000000000000000 Mon Sep 17 00:00:00 2001\nSubject: [PATCH] changes\n\n---\n{out}"
        );
    }
    out
}

fn template_params(template: &str) -> Vec<String> {
    template
        .split('/')
        .filter_map(|s| s.strip_prefix('{').and_then(|x| x.split('}').next()).map(str::to_string))
        .collect()
}

fn last_param(template: &str) -> Option<String> {
    template_params(template).pop()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_bind_segments_and_most_specific_wins() {
        let m = match_template("/repos/{owner}/{repo}/pulls/{n}", "/repos/acme/shop/pulls/7").unwrap();
        assert_eq!(m["owner"], "acme");
        assert_eq!(m["n"], "7");
        assert!(match_template("/repos/{owner}", "/repos/").is_none());
        assert!(match_template("/a/{b}", "/a/b/c").is_none());
        let routes = [
            ("GET", "/repos/{o}/{r}/pulls/{n}", "get_pull"),
            ("GET", "/repos/{o}/{r}/pulls/comments", "list_review_comments"),
            ("POST", "/v1/refunds", "refund"),
        ];
        let it = || routes.iter().map(|(a, b, c)| (*a, *b, *c));
        assert_eq!(resolve(it(), "GET", "/repos/a/b/pulls/comments").as_deref(), Some("list_review_comments"));
        assert_eq!(resolve(it(), "GET", "/repos/a/b/pulls/3?x=1").as_deref(), Some("get_pull"));
        // The gateway's original prefix rule is kept for literal routes.
        assert_eq!(resolve(it(), "POST", "/v1/refunds/re_1").as_deref(), Some("refund"));
        assert_eq!(resolve(it(), "DELETE", "/v1/refunds").as_deref(), None);
    }

    #[test]
    fn path_parameters_are_footprint_keys_of_templated_routes_only() {
        let routes = [
            ("POST", "/repos/{owner}/{repo}/pulls/{pull_number}/reviews", "create_review"),
            ("POST", "/v1/refunds", "refund"),
        ];
        let it = || routes.iter().map(|(a, b, c)| (*a, *b, *c));
        let p = path_params(it(), "POST", "/repos/acme/shop/pulls/7/reviews?x=1");
        assert_eq!(p["pull_number"], geo_contracts::Value::Str("7".into()));
        assert_eq!(p.len(), 3);
        assert!(path_params(it(), "POST", "/v1/refunds/re_1").is_empty());
        assert!(path_params(it(), "GET", "/repos/acme/shop/pulls/7/reviews").is_empty());
    }

    #[test]
    fn placeholders_fill_whole_values_and_text() {
        let vars = BTreeMap::from([("id".to_string(), json!(7)), ("args.body".to_string(), json!("hi"))]);
        assert_eq!(
            fill(&json!({"id": "${id}", "t": "c-${id}: ${args.body}"}), &vars),
            json!({"id": 7, "t": "c-7: hi"})
        );
    }

    #[test]
    fn percent_decoding_is_bounded() {
        assert_eq!(pct_decode("a%2Fb"), "a/b");
        assert_eq!(pct_decode("a%2"), "a%2");
        assert_eq!(pct_decode("%"), "%");
    }
}
