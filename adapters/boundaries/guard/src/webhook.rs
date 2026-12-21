//! Provider events (webhooks), M3 (ADR-0039). The provider's signed deliveries arrive on their own
//! port. Following the provider's own guidance (events can arrive late, more than once and out of
//! order), an event is only a prompt: it is verified, deduplicated by its id, and then the Guard
//! looks the record up by id and settles the intent from that record, never from the event's
//! payload or its order. An event about a record the Guard never sent is reported: something
//! reached the provider some other way.
//!
//! Signature scheme (modelled on Stripe's documented `Stripe-Signature`): `t=<unix seconds>` and
//! one or more `v1=<hex HMAC-SHA256(secret, "<t>.<raw body>")>`; other schemes are ignored; the
//! timestamp must be within the tolerance of the Guard's clock (default 300 s).

use crate::engine::Guard;
use crate::util;
use geo_contracts::*;
use geo_gateway::http::{Request, Response, header, json_response};
use serde_json::{Value as J, json};
use std::sync::Arc;

fn reply(status: u16, v: J) -> Response {
    json_response(status, &v)
}

/// Verify a `Stripe-Signature`-style header over the raw body.
pub fn verify(sig: &str, body: &[u8], secret: &str, now_s: u64, tolerance_s: u64) -> Result<u64, String> {
    let mut t: Option<u64> = None;
    let mut v1 = vec![];
    for part in sig.split(',') {
        match part.trim().split_once('=') {
            Some(("t", v)) => t = v.parse().ok(),
            Some(("v1", v)) => v1.push(v.to_string()),
            _ => {}
        }
    }
    let t = t.ok_or("the signature has no timestamp")?;
    if v1.is_empty() {
        return Err("the signature has no v1 value".into());
    }
    let mut msg = format!("{t}.").into_bytes();
    msg.extend_from_slice(body);
    let want = util::hmac_sha256_hex(secret.as_bytes(), &msg);
    if !v1.iter().any(|s| util::ct_eq(s, &want)) {
        return Err("the signature does not verify".into());
    }
    if now_s.abs_diff(t) > tolerance_s {
        return Err(format!(
            "the delivery is signed {} s away from this Guard's clock (more than {tolerance_s} s): replays are not accepted",
            now_s.abs_diff(t)
        ));
    }
    Ok(t)
}

pub fn handle(g: &Arc<Guard>, req: &Request) -> Response {
    let path = req.path.split('?').next().unwrap_or("");
    if req.method != "POST" || path != "/provider/events" {
        return reply(404, json!({"error": "no such route"}));
    }
    let Some(cfg) = &g.cfg().webhook else { return reply(404, json!({"error": "provider events are not configured"})) };
    let secret = match cfg.secret() {
        Ok(s) => s,
        Err(e) => return reply(500, json!({"error": e})),
    };
    let now = (g.clock)();
    let sig = header(&req.headers, "stripe-signature").unwrap_or("");
    if let Err(e) = verify(sig, &req.body, &secret, now / 1000, cfg.tolerance_seconds.unwrap_or(300)) {
        return reply(400, json!({"error": format!("{e}: the event is not accepted and nothing changed")}));
    }
    let ev: J = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(_) => return reply(400, json!({"error": "the event is not JSON"})),
    };
    let (Some(eid), Some(kind)) = (ev["id"].as_str(), ev["type"].as_str()) else {
        return reply(400, json!({"error": "the event has no id or type"}));
    };
    let obj = &ev["data"]["object"];
    let effect = obj["id"].as_str();
    match g.store.record_provider_event(eid, kind, now, effect, "received") {
        Ok(true) => {}
        Ok(false) => {
            return reply(200, json!({"duplicate": true, "note": "this event was already processed; nothing changed"}));
        }
        Err(e) => return reply(503, json!({"error": e.to_string()})),
    }
    let Some(effect) = effect else {
        let _ = g.store.set_provider_event_outcome(eid, "no_object");
        return reply(200, json!({"matched": false}));
    };
    let Ok(Some(active)) = g.store.active() else { return reply(503, json!({"error": "no active policy"})) };
    let row = match g.store.intent_by_effect("enforce", effect) {
        Ok(Some(r)) => Some(r),
        // The reply that would have named the record may have been lost: match an uncertain
        // intent by the identity the record carries.
        Ok(None) => by_identity(g, &active.bundle, obj),
        Err(e) => return reply(503, json!({"error": e.to_string()})),
    };
    let Some(row) = row else {
        // A record the Guard did not send (or does not know yet): reported, never acted on.
        let _ = g.store.set_provider_event_outcome(eid, "not_sent_through_this_guard");
        let _ = g.evidence.control(
            "provider_effect_not_through_guard",
            json!({"event": eid, "type": kind, "provider_effect": effect,
                "note": "the provider reports a record this Guard has no dispatch for: it may have been made some other way (direct credentials, another route), or by an attempt whose reply was lost before its id was known"}),
            now,
        );
        return reply(200, json!({"matched": false, "note": "no call through this Guard made this record"}));
    };
    let mut rep = crate::reconcile::Report::default();
    let before = row.record.state;
    let outcome = match g.reconcile_row(&active.bundle, &row, now, "webhook", &mut rep) {
        Ok(()) => {
            let after = g
                .store
                .intent("enforce", &row.record.tenant, &row.record.intent)
                .ok()
                .flatten()
                .map(|r| r.record.state)
                .unwrap_or(before);
            format!("{} -> {}", before.as_str(), after.as_str())
        }
        Err(e) => format!("lookup failed ({e}); the background pass will ask again"),
    };
    let _ = g.store.set_provider_event_outcome(eid, &outcome);
    reply(200, json!({"matched": true, "intent": row.record.intent.as_str(), "outcome": outcome}))
}

fn by_identity(g: &Arc<Guard>, bundle: &PolicyBundle, obj: &J) -> Option<crate::store::IntentRow> {
    let rows = g.store.intents_to_reconcile(u64::MAX, 500).ok()?;
    rows.into_iter().find(|row| {
        let r = &row.record;
        let Some(rl) = Guard::contract_for(bundle, &r.tool, &r.operation).and_then(|c| c.receipt.as_ref()) else {
            return false;
        };
        let got = crate::receipt::dotted(obj, &rl.identity_field).and_then(|v| v.as_str().map(str::to_string));
        let want = g
            .store
            .decision(r.decision.as_str())
            .ok()
            .flatten()
            .and_then(|d| d.arguments.get(&rl.identity_arg).and_then(util::scalar_text));
        got.is_some() && got == want
    })
}
