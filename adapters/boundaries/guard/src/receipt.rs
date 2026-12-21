//! Provider-qualified outcomes (M3, ADR-0039): reading the provider's own record of an effect
//! through a declared [`ReceiptLookup`], classifying a reply, and deriving idempotency keys from
//! the stable operation identity.
//!
//! A 2xx reply is an acknowledgement. Only the provider's record, found by a lookup (prompted by
//! the next call, the background pass or a verified provider event), confirms an effect, and only
//! in a state the declaration lists as confirmed.

use crate::engine::Guard;
use crate::util;
use geo_contracts::*;
use geo_gateway::http::Request;
use serde_json::Value as J;
use std::collections::BTreeMap;

/// What the provider's record says about one effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Confirmed,
    Pending,
    Failed,
}

impl Class {
    pub fn effect(self) -> EffectStatus {
        match self {
            Class::Confirmed => EffectStatus::Committed,
            Class::Pending => EffectStatus::Pending,
            Class::Failed => EffectStatus::Aborted,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Found {
    /// The provider's id of the record.
    pub effect: String,
    pub class: Class,
    /// The record as the provider returned it.
    pub body: Vec<u8>,
    /// When the provider says it created the record (ms), if it says.
    pub created_ms: Option<u64>,
    /// How many records carry this identity (more than one is a duplicate effect).
    pub matches: usize,
    pub status: Option<String>,
}

/// How a reply to a dispatched call reads under a declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    /// 2xx: accepted by the provider; not yet a confirmed effect.
    Acknowledged,
    /// Does not establish whether an earlier attempt (or this one) took effect.
    Ambiguous,
    /// A definite refusal: this attempt had no effect.
    Refused,
    /// A server error or anything else: the outcome is not known.
    Unknown,
}

/// A dotted path into a JSON record (`metadata.refund_request`).
pub fn dotted<'a>(v: &'a J, path: &str) -> Option<&'a J> {
    path.split('.').try_fold(v, |acc, k| acc.get(k))
}

fn text(v: &J) -> Option<String> {
    match v {
        J::String(s) => Some(s.clone()),
        J::Null => None,
        other => Some(other.to_string()),
    }
}

/// Classify the provider's state field.
pub fn class_of(rl: &ReceiptLookup, record: &J) -> (Class, Option<String>) {
    let Some(f) = &rl.status_field else { return (Class::Pending, None) };
    let st = dotted(record, f).and_then(text);
    let c = match st.as_deref() {
        Some(s) if rl.confirmed.iter().any(|c| c == s) => Class::Confirmed,
        Some(s) if rl.failed.iter().any(|c| c == s) => Class::Failed,
        // Pending, or a state the declaration does not name: never read as confirmed.
        _ => Class::Pending,
    };
    (c, st)
}

/// Classify a reply status (and its error body) under a declaration.
pub fn reply_class(rl: &ReceiptLookup, status: u16, body: &[u8]) -> Reply {
    let j: J = serde_json::from_slice(body).unwrap_or(J::Null);
    let kind = dotted(&j, "error.type").and_then(text);
    let code = dotted(&j, "error.code").and_then(text);
    let ambiguous = rl.ambiguous.iter().any(|a| match a.split_once(':') {
        None => a.parse::<u16>().ok() == Some(status),
        Some((s, t)) => {
            s.parse::<u16>().ok() == Some(status) && (kind.as_deref() == Some(t) || code.as_deref() == Some(t))
        }
    });
    if ambiguous {
        Reply::Ambiguous
    } else if (200..300).contains(&status) {
        Reply::Acknowledged
    } else if (400..500).contains(&status) {
        Reply::Refused
    } else {
        Reply::Unknown
    }
}

/// The idempotency key the Guard derives for one intent and key epoch: the same logical action
/// (its intent id, not equal arguments) always gets the same key; an epoch starts a fresh key
/// after the provider definitely did not carry out the earlier attempt.
pub fn derived_key(intent: &Id, epoch: u32) -> String {
    let h = intent.as_str().strip_prefix("intent:").unwrap_or(intent.as_str());
    format!("geo-{}-{epoch}", &h[..h.len().min(32)])
}

/// The window in which a repeat with the same key is safe: the provider's declared minimum
/// retention, less a margin (a tenth, at most an hour). Measured from the first dispatch with
/// that key.
pub fn key_window_ms(lifetime_seconds: u64) -> u64 {
    let margin = (lifetime_seconds / 10).min(3600);
    lifetime_seconds.saturating_sub(margin) * 1000
}

pub fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Fill `{arg}` placeholders from the call's arguments (and `{effect}`).
pub fn fill(tmpl: &str, args: &BTreeMap<String, Value>, effect: Option<&str>) -> Result<String, String> {
    let mut path = tmpl.to_string();
    if let Some(e) = effect {
        path = path.replace("{effect}", &pct(e));
    }
    for (k, v) in args {
        if let Some(t) = util::scalar_text(v) {
            path = path.replace(&format!("{{{k}}}"), &pct(&t));
        }
    }
    if path.contains('{') {
        return Err("the lookup needs an argument the call does not carry".into());
    }
    Ok(path)
}

impl Guard {
    fn lookup_get(&self, path: String) -> Result<(u16, J), String> {
        let mut headers: Vec<(String, String)> =
            self.cfg().upstream_headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        headers.push(("Accept".into(), "application/json".into()));
        let req = Request { method: "GET".into(), path, headers, body: vec![] };
        let resp = self.fetch_upstream(&req).map_err(|e| format!("the provider could not be asked: {e}"))?;
        let j: J = serde_json::from_slice(&resp.body).unwrap_or(J::Null);
        Ok((resp.status, j))
    }

    /// Ask the provider for its own record of the effect: by its id when known, else by the
    /// operation's stable identity (list, match the identity field, follow `has_more`).
    /// `Ok(None)`: the provider shows no record for this identity.
    pub fn lookup_declared(
        &self,
        rl: &ReceiptLookup,
        args: &BTreeMap<String, Value>,
        known_effect: Option<&str>,
    ) -> Result<Option<Found>, String> {
        let want = args.get(&rl.identity_arg).and_then(util::scalar_text);
        let found = |item: &J, matches: usize| -> Found {
            let (class, status) = class_of(rl, item);
            Found {
                effect: item["id"].as_str().unwrap_or("unknown").to_string(),
                class,
                body: serde_json::to_vec(item).unwrap_or_default(),
                created_ms: item["created"].as_u64().map(|s| s * 1000),
                matches,
                status,
            }
        };
        if let (Some(t), Some(e)) = (&rl.by_id, known_effect) {
            let (status, item) = self.lookup_get(fill(t, args, Some(e))?)?;
            if (200..300).contains(&status) {
                // A record found by id must still carry this call's identity.
                let ok = match (&want, dotted(&item, &rl.identity_field).and_then(text)) {
                    (Some(w), Some(got)) => *w == got,
                    (None, _) => true,
                    (Some(_), None) => false,
                };
                if ok {
                    return Ok(Some(found(&item, 1)));
                }
                return Err(format!("the provider's record {e} does not carry this call's identity"));
            }
            if status != 404 {
                return Err(format!("the provider answered {status} to the lookup by id"));
            }
        }
        let Some(want) = want else {
            return Err(format!(
                "the call lacks {}, the identity the provider's records are matched on",
                rl.identity_arg
            ));
        };
        let base = fill(&rl.by_identity, args, None)?;
        let mut path = base.clone();
        let mut hits: Vec<J> = vec![];
        for _page in 0..20 {
            let (status, j) = self.lookup_get(path.clone())?;
            if !(200..300).contains(&status) {
                return Err(format!("the provider answered {status} to the lookup"));
            }
            let items: Vec<J> = match &j {
                J::Array(a) => a.clone(),
                J::Object(o) => o.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_else(|| vec![j.clone()]),
                _ => vec![],
            };
            for it in &items {
                if dotted(it, &rl.identity_field).and_then(text).as_deref() == Some(want.as_str()) {
                    hits.push(it.clone());
                }
            }
            let more = j["has_more"].as_bool() == Some(true);
            match (&rl.page_cursor, more, items.last().and_then(|l| l["id"].as_str())) {
                (Some(c), true, Some(last)) => {
                    let sep = if base.contains('?') { '&' } else { '?' };
                    path = format!("{base}{sep}{c}={}", pct(last));
                }
                (None, true, _) => {
                    return Err("the provider has more records than one page and no cursor is declared".into());
                }
                _ => break,
            }
        }
        if hits.is_empty() {
            return Ok(None);
        }
        // Prefer a record that moved money; report how many share the identity.
        let n = hits.len();
        let best = hits.iter().find(|h| class_of(rl, h).0 != Class::Failed).unwrap_or(&hits[0]);
        Ok(Some(found(best, n)))
    }
}
