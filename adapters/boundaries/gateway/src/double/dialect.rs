//! The pack engine's dialect: a provider's behaviour as data, run by the recording double.
//!
//! A dialect is a JSON document (`dialects/*.json`, compiled in; or `Spec.dialect_def` inline) saying how a simulated
//! provider differs from the generic double: body encoding, the error envelope, the idempotency rules (header
//! length, scope, expiry, the mismatch error), the list envelope and pagination, id prefixes, how money is written,
//! concurrency tokens (`If-Match` and `ETag` over a version field), and "draws": a request that takes an amount
//! from a parent (a refund against a charge) with its refusals, the fields of the resource it makes, and an
//! asynchronous outcome (`settles`: accepted now, settled later on the virtual clock, with a webhook event).
//!
//! Everything here is **simulated, modelled on the provider's public documentation** (each file names its source).
//! Not modelled: authentication, rate limits, API versions, anything a file does not say.

use super::recording::fill;
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;

type Obj = serde_json::Map<String, J>;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Dialect {
    pub name: String,
    pub label: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub body: Body,
    pub error: ErrorShape,
    pub idempotency: Option<Idempotency>,
    pub list: ListShape,
    #[serde(default)]
    pub ids: Ids,
    #[serde(default)]
    pub money: Money,
    pub concurrency: Option<Concurrency>,
    /// How one resource is answered (`{"${singular}": "${resource}"}`); absent: the bare resource.
    #[serde(default)]
    pub single: Option<J>,
    /// Path parameters that name no resource (`api_version`): not part of a call's arguments.
    #[serde(default)]
    pub path_ignore: Vec<String>,
    #[serde(default)]
    pub draws: BTreeMap<String, Draw>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Body {
    /// `application/x-www-form-urlencoded` bodies are read as the object they spell.
    #[serde(default)]
    pub form: bool,
    /// Wrapper keys (`refund`, `ticket`): a body that is one such key holding an object is read as that object.
    #[serde(default)]
    pub unwrap: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ErrorShape {
    /// The body of an error, with `${type}`, `${message}`, `${code}`, `${param}` and `${status}`; null fields are dropped.
    pub envelope: J,
    /// A body that already has this key is in the provider's shape.
    pub keep_if_present: String,
    /// Error type by status (`"401"`, `"5xx"`, `"default"`).
    pub types: BTreeMap<String, String>,
    /// An unknown resource of a `gets` read: status, message, code, param.
    pub not_found: J,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Idempotency {
    pub max_key_len: usize,
    /// `account` (a key names one request whatever the operation) or `operation` (per operation).
    #[serde(default)]
    pub scope: String,
    /// Virtual-clock units a key is honoured for; absent means for ever.
    #[serde(default)]
    pub ttl: Option<u64>,
    pub replay_header: [String; 2],
    pub too_long: J,
    /// The same key with different parameters.
    pub mismatch: J,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ListShape {
    pub envelope: J,
    pub limit: String,
    pub cursor: String,
    pub default_limit: usize,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Ids {
    #[serde(default)]
    pub prefixes: BTreeMap<String, String>,
    #[serde(default)]
    pub fallback_chars: usize,
    #[serde(default)]
    pub fallback_suffix: String,
    /// Ids are numbers, not strings (Shopify).
    #[serde(default)]
    pub numeric: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Money {
    /// Currency (lower case) -> symbol written before the amount in messages; others print `1000 EUR`.
    #[serde(default)]
    pub symbols: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Concurrency {
    pub request_header: String,
    pub response_header: String,
    pub version_field: String,
    /// Answer when the token is stale.
    pub conflict: J,
    /// Answer when an update carries no token (absent: updates without a token are allowed).
    #[serde(default)]
    pub required: Option<J>,
    /// Other request headers that carry the token (`If-Unmodified-Since`).
    #[serde(default)]
    pub also_headers: Vec<String>,
    /// `equals` (default: the token is the version) or `unmodified_since` (the version is a timestamp and the
    /// token, an HTTP date, must not be earlier than it). An update then moves the timestamp on by a minute.
    #[serde(default)]
    pub mode: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Parent {
    pub collection: String,
    #[serde(default)]
    pub id_field: Option<String>,
    pub id_args: Vec<String>,
    /// Arguments that name the parent through another resource (`payment_intent` -> its `latest_charge`).
    #[serde(default)]
    pub via: Vec<Via>,
    pub none: J,
    #[serde(default)]
    pub missing: Option<J>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Via {
    pub arg: String,
    pub collection: String,
    pub field: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Settles {
    pub after: u64,
    pub set: BTreeMap<String, J>,
    #[serde(default)]
    pub webhook: Option<J>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct EnumRule {
    pub allowed: Vec<String>,
    pub error: J,
}

/// A request that takes an amount from a parent record.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Draw {
    #[serde(default)]
    pub id_field: Option<String>,
    pub parent: Parent,
    /// Dotted path of the parent's total, the flat field that counts what was taken, and the flag set when all is taken.
    pub total: String,
    pub used: String,
    pub done: String,
    /// A flat field of the parent kept as the decimal text of what is left (`"39.99"`), with `scale`.
    #[serde(default)]
    pub left_field: Option<String>,
    pub amount_arg: String,
    /// Amounts are decimals (`"10.50"`) counted in 1/`scale` units (100: cents); absent: whole minor units.
    #[serde(default)]
    pub scale: Option<i64>,
    pub default_remainder: bool,
    /// Dotted path of the parent's currency; `currency_arg` is the request's own, which must match.
    pub currency: String,
    #[serde(default)]
    pub currency_arg: Option<String>,
    #[serde(default)]
    pub created_base: u64,
    pub errors: BTreeMap<String, J>,
    #[serde(default)]
    pub enums: BTreeMap<String, EnumRule>,
    #[serde(default)]
    pub arg_defaults: BTreeMap<String, J>,
    pub fields: Obj,
    #[serde(default)]
    pub settles: Option<Settles>,
}

/// A refusal: status and body.
pub type Refusal = (u16, J);

/// What a draw made: the resource's fields, the parent as it was found, and the asynchronous outcome to arm.
pub struct Drawn {
    pub fields: Obj,
    pub parent: J,
    pub parent_id: String,
}

/// The dialect a spec names (a built-in one) or defines inline.
pub fn resolve(name: Option<&str>, inline: Option<&J>) -> Result<Option<Dialect>, String> {
    let text = match (inline, name) {
        (Some(j), _) => j.to_string(),
        (None, Some(n)) => match builtin(n) {
            Some(t) => t.to_string(),
            None => return Err(format!("unknown dialect {n}")),
        },
        (None, None) => return Ok(None),
    };
    serde_json::from_str(&text).map(Some).map_err(|e| format!("dialect: {e}"))
}

pub fn builtin(name: &str) -> Option<&'static str> {
    match name {
        "stripe" => Some(include_str!("dialects/stripe.json")),
        "adyen" => Some(include_str!("dialects/adyen.json")),
        _ => None,
    }
}

/// True for a form body.
pub fn is_form(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("content-type")
            && v.to_ascii_lowercase().starts_with("application/x-www-form-urlencoded")
    })
}

fn unpct(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < b.len() => {
                let h = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
                match h {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A form body as JSON: `a=1&metadata[k]=v&expand[]=x&expand[]=y` is
/// `{"a": "1", "metadata": {"k": "v"}, "expand": ["x", "y"]}`. Values stay strings, as on the wire.
pub fn form_to_json(body: &[u8]) -> J {
    let text = String::from_utf8_lossy(body);
    let mut root = Obj::new();
    for kv in text.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        let (k, v) = (unpct(k), unpct(v));
        // Segments: `a[b][c]` -> a, b, c; `a[]` -> a, "" (an array element).
        let mut segs: Vec<String> = vec![];
        match k.split_once('[') {
            Some((head, rest)) => {
                segs.push(head.to_string());
                for part in rest.split('[') {
                    segs.push(part.trim_end_matches(']').to_string());
                }
            }
            None => segs.push(k.clone()),
        }
        insert(&mut root, &segs, J::String(v));
    }
    J::Object(root)
}

fn insert(m: &mut Obj, segs: &[String], v: J) {
    let Some((head, rest)) = segs.split_first() else { return };
    if rest.is_empty() {
        m.insert(head.clone(), v);
        return;
    }
    let entry = m.entry(head.clone()).or_insert_with(|| if rest[0].is_empty() { json!([]) } else { json!({}) });
    match (entry, rest) {
        (J::Array(a), [last]) if last.is_empty() => a.push(v),
        (J::Object(o), _) => insert(o, rest, v),
        _ => {}
    }
}

/// A value at a dotted path (`amount.value`).
pub fn path_get<'a>(v: &'a J, path: &str) -> Option<&'a J> {
    path.split('.').try_fold(v, |v, k| match v {
        J::Array(a) => k.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => v.get(k),
    })
}

/// A whole number, or with `scale` a decimal (`"10.50"`, `10.5`) in 1/scale units.
fn int_of(v: &J, scale: Option<i64>) -> Option<i64> {
    match (v, scale) {
        (J::Number(n), None) => n.as_i64(),
        (J::String(s), None) => s.trim().parse().ok(),
        (J::Number(n), Some(sc)) => n.as_f64().map(|f| (f * sc as f64).round() as i64),
        (J::String(s), Some(sc)) => s.trim().parse::<f64>().ok().map(|f| (f * sc as f64).round() as i64),
        _ => None,
    }
}

fn singular(collection: &str) -> &str {
    collection.strip_suffix('s').unwrap_or(collection)
}

fn vars_of(pairs: &[(&str, J)]) -> BTreeMap<String, J> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

impl Dialect {
    /// An error in the provider's envelope from a `{status, message, code, param, type}` spec (placeholders filled).
    pub fn refusal(&self, spec: &J, vars: &BTreeMap<String, J>) -> Refusal {
        let spec = fill(spec, vars);
        let status = spec["status"].as_u64().unwrap_or(400) as u16;
        let kind = match spec["type"].as_str() {
            Some(t) => t.to_string(),
            None => self.error_type(status),
        };
        let ev = vars_of(&[
            ("status", json!(status)),
            ("type", json!(kind)),
            ("message", spec["message"].clone()),
            ("code", spec["code"].clone()),
            ("param", spec["param"].clone()),
        ]);
        let mut body = fill(&self.error.envelope, &ev);
        prune_nulls(&mut body);
        (status, body)
    }

    fn error_type(&self, status: u16) -> String {
        let t = &self.error.types;
        t.get(&status.to_string())
            .or_else(|| (status >= 500).then(|| t.get("5xx")).flatten())
            .or_else(|| t.get("default"))
            .cloned()
            .unwrap_or_default()
    }

    /// An error the generic double produced (`{"message": ...}`) in the provider's shape.
    pub fn shape_error(&self, status: u16, body: &J) -> J {
        if body.is_array() || body.get(&self.error.keep_if_present).is_some() {
            return body.clone();
        }
        let msg = body["message"].as_str().unwrap_or("The request could not be processed.");
        self.refusal(&json!({"status": status, "message": msg}), &BTreeMap::new()).1
    }

    pub fn no_such(&self, collection: &str, id: &str) -> Refusal {
        self.refusal(
            &self.error.not_found,
            &vars_of(&[
                ("singular", json!(singular(collection))),
                ("id", json!(id)),
                ("collection", json!(collection)),
            ]),
        )
    }

    pub fn key_too_long(&self, key: &str) -> Option<Refusal> {
        let i = self.idempotency.as_ref()?;
        (key.len() > i.max_key_len).then(|| self.refusal(&i.too_long, &vars_of(&[("key", json!(key))])))
    }

    pub fn idempotency_mismatch(&self, key: &str) -> Option<Refusal> {
        let i = self.idempotency.as_ref()?;
        Some(self.refusal(&i.mismatch, &vars_of(&[("key", json!(key))])))
    }

    /// The key as stored: per account, or per operation.
    pub fn idem_key(&self, key: &str, operation: &str) -> String {
        match self.idempotency.as_ref().map(|i| i.scope.as_str()) {
            Some("operation") => format!("{operation}\u{0}{key}"),
            _ => key.to_string(),
        }
    }

    pub fn replay_header(&self, key: Option<&str>) -> Option<(String, String)> {
        let i = self.idempotency.as_ref()?;
        let v = i.replay_header[1].replace("${key}", key.unwrap_or(""));
        Some((i.replay_header[0].clone(), v))
    }

    /// True when a key saved at `at` is no longer honoured at `now`.
    pub fn key_expired(&self, at: u64, now: u64) -> bool {
        self.idempotency.as_ref().and_then(|i| i.ttl).is_some_and(|ttl| now.saturating_sub(at) >= ttl)
    }

    /// The id of the `seq`-th resource of a collection.
    pub fn id_for(&self, collection: &str, seq: u64) -> String {
        let p = self.ids.prefixes.get(collection).cloned().unwrap_or_else(|| {
            format!(
                "{}{}",
                collection.chars().take(self.ids.fallback_chars).collect::<String>(),
                self.ids.fallback_suffix
            )
        });
        format!("{p}{seq}")
    }

    /// The id of the `seq`-th resource as it is written in a body.
    pub fn id_value(&self, collection: &str, seq: u64) -> J {
        if self.ids.numeric { json!(seq) } else { J::String(self.id_for(collection, seq)) }
    }

    /// A list answer: the filters have been applied; `limit` and the cursor page it.
    pub fn list(
        &self,
        items: Vec<J>,
        url: &str,
        args: &BTreeMap<String, String>,
        id_field: &str,
        collection: &str,
    ) -> J {
        let l = &self.list;
        let mut items = items;
        if let Some(after) = args.get(&l.cursor)
            && let Some(i) =
                items.iter().position(|r| r.get(id_field).map(super::recording::as_key).as_deref() == Some(after))
        {
            items.drain(..=i);
        }
        let limit = args.get(&l.limit).and_then(|v| v.parse::<usize>().ok()).unwrap_or(l.default_limit).max(1);
        let has_more = items.len() > limit;
        items.truncate(limit);
        let total = items.len();
        fill(
            &l.envelope,
            &vars_of(&[
                ("items", J::Array(items)),
                ("has_more", json!(has_more)),
                ("url", json!(url)),
                ("total", json!(total)),
                ("collection", json!(collection)),
            ]),
        )
    }

    /// Names of the list parameters, which are not filters.
    pub fn is_page_param(&self, name: &str) -> bool {
        name == self.list.limit || name == self.list.cursor
    }

    pub fn money(&self, amount: i64, currency: &str) -> String {
        match self.money.symbols.get(&currency.to_ascii_lowercase()) {
            Some(sym) => format!("{sym}{}.{:02}", amount / 100, amount % 100),
            None => format!("{amount} {}", currency.to_ascii_uppercase()),
        }
    }

    /// `If-Match: "3"` and `W/"3"` name version 3; in `unmodified_since` mode the token is an HTTP date and the
    /// record may not have been modified after it.
    pub fn token_ok(&self, version: &J, token: &str) -> bool {
        let mode = self.concurrency.as_ref().map(|c| c.mode.as_str()).unwrap_or_default();
        if mode == "unmodified_since" {
            return match (parse_time(&super::recording::as_key(version)), parse_time(token)) {
                (Some(modified), Some(given)) => modified <= given,
                _ => false,
            };
        }
        let t = token.trim().trim_start_matches("W/").trim_matches('"');
        t == super::recording::as_key(version)
    }

    /// The version after an update: one more, or in `unmodified_since` mode a minute later.
    pub fn next_version(&self, version: Option<&J>) -> J {
        let mode = self.concurrency.as_ref().map(|c| c.mode.as_str()).unwrap_or_default();
        if mode == "unmodified_since" {
            let at = version.and_then(|v| parse_time(&super::recording::as_key(v))).unwrap_or(1_793_000_000);
            return json!(iso_time(at + 60));
        }
        json!(version.and_then(J::as_i64).unwrap_or(0) + 1)
    }

    /// A body without its wrapper key (`{"refund": {...}}` is `{...}`).
    pub fn unwrap_body(&self, body: J) -> J {
        if let J::Object(m) = &body
            && m.len() == 1
            && let Some((k, v)) = m.iter().next()
            && v.is_object()
            && self.body.unwrap.contains(k)
        {
            return v.clone();
        }
        body
    }

    /// One resource in the provider's answer shape.
    pub fn wrap_single(&self, collection: &str, resource: &J) -> J {
        match &self.single {
            Some(t) => fill(t, &vars_of(&[("resource", resource.clone()), ("singular", json!(singular(collection)))])),
            None => resource.clone(),
        }
    }

    /// The draw rule of a collection a request creates.
    pub fn draw_for(&self, collection: &str) -> Option<&Draw> {
        self.draws.get(collection)
    }

    /// Check a draw against the collections, take the amount from the parent and return the new resource's fields
    /// (everything but its id). `Err` is the refusal; nothing has changed then.
    pub fn draw(
        &self,
        d: &Draw,
        collections: &mut BTreeMap<String, Vec<J>>,
        args: &Obj,
        seq: u64,
    ) -> Result<Drawn, Refusal> {
        let text = |k: &str| args.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
        let p = &d.parent;
        let pid_field = p.id_field.as_deref().unwrap_or("id");
        let not_found = |coll: &str, id: &str| match &p.missing {
            Some(m) if coll == p.collection => self.refusal(m, &vars_of(&[("id", json!(id))])),
            _ => self.no_such(coll, id),
        };
        let mut parent_id = p.id_args.iter().find_map(|a| text(a));
        if parent_id.is_none() {
            for v in &p.via {
                if let Some(x) = text(&v.arg) {
                    let rec = collections.get(&v.collection).and_then(|xs| xs.iter().find(|r| r["id"] == x));
                    let Some(rec) = rec else { return Err(self.no_such(&v.collection, &x)) };
                    parent_id = Some(rec[&v.field].as_str().unwrap_or_default().to_string());
                    break;
                }
            }
        }
        let Some(parent_id) = parent_id else { return Err(self.refusal(&p.none, &BTreeMap::new())) };
        let Some(parent) = collections.get_mut(&p.collection).and_then(|xs| {
            xs.iter_mut()
                .find(|r| r.get(pid_field).map(super::recording::as_key).as_deref() == Some(parent_id.as_str()))
        }) else {
            return Err(not_found(&p.collection, &parent_id));
        };
        let total = path_get(parent, &d.total).and_then(|v| int_of(v, d.scale)).unwrap_or(0);
        let used = parent.get(&d.used).and_then(|v| int_of(v, None)).unwrap_or(0);
        let currency = path_get(parent, &d.currency).and_then(J::as_str).unwrap_or_default().to_string();
        let left = total - used;
        let mut vars = vars_of(&[
            ("parent_id", json!(parent_id)),
            ("currency", json!(currency)),
            ("left", json!(left)),
            ("left_money", json!(self.money(left, &currency))),
        ]);
        let err = |k: &str, vars: &BTreeMap<String, J>| self.refusal(&d.errors[k], vars);
        let amount = match path_get(&J::Object(args.clone()), &d.amount_arg) {
            None | Some(J::Null) if d.default_remainder => left,
            None | Some(J::Null) => return Err(err("missing_amount", &vars)),
            Some(v) => match int_of(v, d.scale) {
                Some(a) if a > 0 => a,
                Some(_) => return Err(err("non_positive", &vars)),
                None => {
                    vars.insert("value".into(), json!(v.as_str().unwrap_or_default()));
                    return Err(err("not_integer", &vars));
                }
            },
        };
        if let Some(ca) = &d.currency_arg
            && let Some(c) = path_get(&J::Object(args.clone()), ca).and_then(J::as_str)
            && !c.eq_ignore_ascii_case(&currency)
        {
            vars.insert("arg_currency".into(), json!(c));
            return Err(err("currency_mismatch", &vars));
        }
        vars.insert("amount".into(), json!(amount));
        vars.insert("amount_money".into(), json!(self.money(amount, &currency)));
        if left <= 0 {
            return Err(err("already_done", &vars));
        }
        if amount > left {
            return Err(err("exceeds", &vars));
        }
        for (field, rule) in &d.enums {
            if let Some(r) = text(field)
                && !rule.allowed.contains(&r)
            {
                return Err(self.refusal(&rule.error, &vars));
            }
        }
        let snapshot = parent.clone();
        parent[&d.used] = json!(used + amount);
        parent[&d.done] = json!(used + amount >= total);
        if let Some(f) = &d.left_field {
            parent[f] = json!(decimal_text(total - used - amount, d.scale.unwrap_or(100)));
        }
        vars.insert("amount_text".into(), json!(decimal_text(amount, d.scale.unwrap_or(100))));
        vars.insert("created".into(), json!(d.created_base + seq));
        for (k, default) in &d.arg_defaults {
            vars.insert(format!("args.{k}"), args.get(k).cloned().unwrap_or_else(|| default.clone()));
        }
        // Every `${parent.x}` a field names reads null when the parent has no such field.
        let text_fields = J::Object(d.fields.clone()).to_string();
        for (i, _) in text_fields.match_indices("${parent.") {
            if let Some(end) = text_fields[i..].find('}') {
                let k = &text_fields[i + 2..i + end];
                vars.insert(k.to_string(), path_get(&snapshot, &k["parent.".len()..]).cloned().unwrap_or(J::Null));
            }
        }
        let fields = d.fields.iter().map(|(k, v)| (k.clone(), fill(v, &vars))).collect();
        Ok(Drawn { fields, parent: snapshot, parent_id })
    }

    /// The asynchronous outcome of a made resource: the fields it settles to and the webhook event, placeholders
    /// filled from the resource (`${id}`, `${amount}`...) and its parent (`${parent_id}`).
    pub fn settlement(&self, d: &Draw, resource: &J, parent_id: &str) -> Option<(u64, BTreeMap<String, J>, Option<J>)> {
        let s = d.settles.as_ref()?;
        let mut vars = vars_of(&[("parent_id", json!(parent_id))]);
        if let J::Object(m) = resource {
            for (k, v) in m {
                vars.insert(k.clone(), v.clone());
            }
        }
        let id = resource.get(d.id_field.as_deref().unwrap_or("id")).cloned().unwrap_or(J::Null);
        vars.insert("id".into(), id);
        if let Some(v) = path_get(resource, &d.amount_arg) {
            vars.insert("amount".into(), v.clone());
        }
        if let Some(v) = path_get(resource, &d.currency_arg.clone().unwrap_or_else(|| d.currency.clone())) {
            vars.insert("currency".into(), v.clone());
        }
        Some((s.after, s.set.clone(), s.webhook.as_ref().map(|w| fill(w, &vars))))
    }
}

/// `3999` in cents is `39.99`.
fn decimal_text(units: i64, scale: i64) -> String {
    let digits = scale.max(1).ilog10() as usize;
    if digits == 0 {
        return units.to_string();
    }
    format!("{}{}.{:0w$}", if units < 0 { "-" } else { "" }, units.abs() / scale, units.abs() % scale, w = digits)
}

/// Seconds since 1970 of `2026-10-28T10:00:00.000+0000` or `Wed, 28 Oct 2026 10:00:00 GMT` (zone names ignored).
fn parse_time(t: &str) -> Option<i64> {
    let t = t.trim();
    let days = |y: i64, m: i64, d: i64| {
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
        era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
    };
    let hms = |s: &str| -> Option<i64> {
        let mut p = s.split(':').map(|x| x.get(..2).and_then(|x| x.parse::<i64>().ok()));
        Some(p.next()?? * 3600 + p.next()?? * 60 + p.next()??)
    };
    if t.as_bytes().get(10) == Some(&b'T')
        && let Some((date, time)) = t.split_once('T')
    {
        let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
        let (y, m, dd) = (d.next()??, d.next()??, d.next()??);
        return Some(days(y, m, dd) * 86400 + hms(time)?);
    }
    let w: Vec<&str> = t.split_whitespace().collect();
    let (dd, mon, y, time) = match w.as_slice() {
        [_, dd, mon, y, time, ..] => (dd, mon, y, time),
        _ => return None,
    };
    let m = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"]
        .iter()
        .position(|x| mon.to_ascii_lowercase().starts_with(x))? as i64
        + 1;
    Some(days(y.parse().ok()?, m, dd.parse().ok()?) * 86400 + hms(time)?)
}

fn iso_time(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000+0000", rem / 3600, rem % 3600 / 60, rem % 60)
}

fn prune_nulls(v: &mut J) {
    if let J::Object(m) = v {
        m.retain(|_, x| !x.is_null());
        for x in m.values_mut() {
            prune_nulls(x);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stripe() -> Dialect {
        resolve(Some("stripe"), None).unwrap().unwrap()
    }
    fn world() -> BTreeMap<String, Vec<J>> {
        serde_json::from_value(super::super::stripe::seed()).unwrap()
    }
    fn args(v: J) -> Obj {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn form_bodies_nest_like_stripes() {
        let j = form_to_json(b"amount=1000&payment_intent=pi_sim0001&metadata%5Border_id%5D=6735&expand[]=charge&expand[]=customer&reason=requested_by_customer");
        assert_eq!(j["amount"], "1000");
        assert_eq!(j["metadata"], json!({"order_id": "6735"}));
        assert_eq!(j["expand"], json!(["charge", "customer"]));
        assert!(is_form(&[("Content-Type".into(), "application/x-www-form-urlencoded; charset=utf-8".into())]));
        assert_eq!(form_to_json(b"note=a+b%21")["note"], "a b!");
    }

    #[test]
    fn a_draw_defaults_to_the_remainder_and_cannot_exceed_it() {
        let (d, mut w) = (stripe(), world());
        let rule = d.draw_for("refunds").unwrap();
        let r =
            d.draw(rule, &mut w, &args(json!({"payment_intent": "pi_sim0001", "amount": "1000"})), 1).unwrap().fields;
        assert_eq!(
            (r["amount"].clone(), r["charge"].clone(), r["status"].clone()),
            (json!(1000), json!("ch_sim0001"), json!("succeeded"))
        );
        assert_eq!(w["charges"][0]["amount_refunded"], 1000);
        let (st, b) =
            d.draw(rule, &mut w, &args(json!({"payment_intent": "pi_sim0001", "amount": 4000})), 2).err().unwrap();
        assert_eq!(st, 400);
        assert_eq!(
            b["error"]["message"],
            "Refund amount ($40.00) is greater than unrefunded amount on charge ($39.99)"
        );
        assert_eq!(w["charges"][0]["amount_refunded"], 1000);
        let r = d.draw(rule, &mut w, &args(json!({"charge": "ch_sim0001"})), 3).unwrap().fields;
        assert_eq!(r["amount"], 3999);
        assert_eq!(w["charges"][0]["refunded"], true);
        let (_, b) = d.draw(rule, &mut w, &args(json!({"charge": "ch_sim0001"})), 4).err().unwrap();
        assert_eq!(b["error"]["code"], "charge_already_refunded");
    }

    #[test]
    fn refusals_use_the_providers_error_shape() {
        let (d, mut w) = (stripe(), world());
        let rule = d.draw_for("refunds").unwrap();
        let (st, b) = d.draw(rule, &mut w, &args(json!({"payment_intent": "pi_nope"})), 1).err().unwrap();
        assert_eq!(
            (st, b["error"]["code"].clone(), b["error"]["type"].clone()),
            (404, json!("resource_missing"), json!("invalid_request_error"))
        );
        assert_eq!(b["error"]["message"], "No such payment_intent: 'pi_nope'");
        let (_, b) = d.draw(rule, &mut w, &args(json!({})), 1).err().unwrap();
        assert!(b["error"]["message"].as_str().unwrap().contains("charge or a payment_intent"));
        let (_, b) = d.draw(rule, &mut w, &args(json!({"charge": "ch_sim0002", "amount": "ten"})), 1).err().unwrap();
        assert_eq!(b["error"]["param"], "amount");
        assert_eq!(d.shape_error(422, &json!({"message": "x"}))["error"]["type"], "invalid_request_error");
        assert_eq!(d.id_for("refunds", 7), "re_sim7");
        assert_eq!(d.id_for("widgets", 7), "widg_sim7");
    }
}
