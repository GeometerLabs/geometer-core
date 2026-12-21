//! Evidence packs and views: JSON, CSV and a trace-shaped JSON.
//!
//! These are views over the ledger, not alternative sources of truth. The
//! per-action and coverage views are derived here and ignored by the verifier.

use crate::ledger::{Access, Ledger};
use crate::{Result, now_ms};
use geo_contracts::{
    ActionEvidence, Canon, CoverageView, DispatchState, EffectState, EvidenceGap, EvidenceKind, EvidencePack,
    GuardDecision, GuardMode, GuardOutcome, LedgerEntry,
};
use geo_verify::{PACK_FORMAT, VERSION};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default)]
pub struct ExportOptions {
    pub from_seq: Option<u64>,
    pub to_seq: Option<u64>,
}

const CLAIM: &str = "A chain shows integrity relative to a trusted anchor. It does not prove that what was recorded is true, that every action was recorded, or that an explanation was the real reason. A held or blocked request is a decision, not an effect.";

/// Sign a checkpoint of the head first (so the pack carries the key log and a
/// signed statement of the head, when a key can sign), then build the pack.
/// [`pack`] alone never writes.
pub fn pack_signed(ledger: &Ledger, access: &Access, tenant: &str, opts: &ExportOptions) -> Result<EvidencePack> {
    access.allow(crate::access::Action::Export, tenant)?;
    if ledger.head(tenant)?.is_some() {
        let _ = ledger.checkpoint(tenant);
    }
    pack(ledger, access, tenant, opts)
}

/// Build the evidence pack of one tenant (read only).
pub fn pack(ledger: &Ledger, access: &Access, tenant: &str, opts: &ExportOptions) -> Result<EvidencePack> {
    access.allow(crate::access::Action::Export, tenant)?;
    let scan = ledger.scan(tenant)?;
    let all = scan.entries;
    let last = all.last().map_or(0, |e| e.seq);
    // History the retention policy removed: the pack starts after it, linked to it by the recorded hash.
    let removed_to = |s: u64| scan.removed.iter().find(|(a, b, _)| *a <= s && *b >= s).map(|(_, b, h)| (*b, h.clone()));
    let mut from = opts.from_seq.unwrap_or(1).max(1);
    let mut recorded_prev = None;
    while let Some((b, h)) = removed_to(from) {
        from = b + 1;
        recorded_prev = Some(h);
    }
    let known_end = last.max(scan.gaps.iter().filter_map(|g| g.to_seq).max().unwrap_or(0));
    let to = opts.to_seq.unwrap_or(known_end).min(known_end);
    let entries: Vec<LedgerEntry> = all.iter().filter(|e| e.seq >= from && e.seq <= to).cloned().collect();
    let base_prev =
        if from <= 1 { None } else { all.iter().find(|e| e.seq == from - 1).map(|e| e.hash.clone()).or(recorded_prev) };
    // A pack that starts after a lost range cannot name its predecessor.
    let mut gaps: Vec<EvidenceGap> = scan
        .gaps
        .iter()
        .filter(|g| g.kind == "retention" || (g.to_seq.is_none_or(|t| t >= from) && g.from_seq <= to))
        .cloned()
        .collect();
    if from > 1 && base_prev.is_none() && !entries.is_empty() {
        gaps.push(EvidenceGap {
            kind: "missing_segment".into(),
            from_seq: from - 1,
            to_seq: Some(from - 1),
            detail: "the entry before the start of this pack is not in storage".into(),
        });
    }
    // Checkpoints that fall in a range the ledger itself recorded as lost are not offered as evidence.
    let lost: Vec<(u64, u64)> = all
        .iter()
        .filter(|e| e.kind == EvidenceKind::Gap)
        .filter_map(|e| serde_json::from_str::<serde_json::Value>(&e.body).ok())
        .filter_map(|v| Some((v["lost_after"].as_u64()?, v["checkpoint_seq"].as_u64()?)))
        .collect();
    let checkpoints = ledger
        .checkpoints(tenant)?
        .into_iter()
        .filter(|c| !lost.iter().any(|(a, b)| c.seq > *a && c.seq <= *b))
        .collect::<Vec<_>>();
    let mut notes = vec![CLAIM.to_string()];
    if all.is_empty() && scan.gaps.is_empty() {
        notes.push("nothing is recorded for this tenant".into());
    }
    let (actions, coverage) = views(&all);
    Ok(EvidencePack {
        format: PACK_FORMAT.into(),
        v: VERSION,
        tenant: geo_contracts::Id::new(tenant).map_err(|e| crate::EvidenceError::Invalid(e.to_string()))?,
        ledger: ledger.id().to_string(),
        generated_ms: now_ms(),
        from_seq: from,
        to_seq: to,
        base_prev,
        entries,
        checkpoints,
        key_log: ledger.keys().events()?,
        gaps,
        actions,
        coverage,
        notes,
    })
}

fn body_json(e: &LedgerEntry) -> Option<serde_json::Value> {
    serde_json::from_str(&e.body).ok()
}

/// Derive the per-action and coverage views from entries.
pub fn views(entries: &[LedgerEntry]) -> (Vec<ActionEvidence>, CoverageView) {
    let mut by_subject: BTreeMap<String, ActionEvidence> = BTreeMap::new();
    let mut evaluated: BTreeSet<String> = BTreeSet::new();
    let mut scope: Option<serde_json::Value> = None;
    let mut unavailable: Vec<String> = vec![];
    let mut order: Vec<String> = vec![];
    for e in entries {
        match (e.kind, e.body_type.as_str()) {
            (EvidenceKind::GuardDecision, "GuardDecision") => {
                let Ok(d) = GuardDecision::decode(e.body.as_bytes()) else { continue };
                let a = by_subject.entry(e.subject.clone()).or_insert_with(|| {
                    order.push(e.subject.clone());
                    blank(&e.subject)
                });
                a.decision_seq = Some(e.seq);
                a.outcome = Some(d.outcome);
                a.mode = Some(d.mode);
                a.seqs.push(e.seq);
                for ev in &d.evaluations {
                    if matches!(ev.decision.as_str(), "allow" | "deny" | "hold") {
                        evaluated.insert(ev.rule.to_string());
                    }
                }
                if d.mode == GuardMode::Shadow && d.outcome != GuardOutcome::Allow {
                    a.notes.push(format!(
                        "watch-only: the policy would have {} this call, but nothing was stopped and the call was forwarded",
                        if d.outcome == GuardOutcome::Deny { "refused" } else { "held" }
                    ));
                }
                if let Some(ap) = &d.approval {
                    a.notes.push(format!("used approval {ap}"));
                }
                if d.enforced && d.outcome != GuardOutcome::Allow {
                    a.dispatch = DispatchState::NotDispatched;
                    a.effect = EffectState::NotExecuted;
                }
            }
            (_, "GuardDispatch") => {
                let a = by_subject.entry(e.subject.clone()).or_insert_with(|| {
                    order.push(e.subject.clone());
                    blank(&e.subject)
                });
                a.dispatch = DispatchState::Dispatched;
                a.seqs.push(e.seq);
                if a.effect == EffectState::NotExecuted {
                    a.effect = EffectState::ReceiptMissing;
                }
            }
            (EvidenceKind::ProviderReceipt, _) => {
                let a = by_subject.entry(e.subject.clone()).or_insert_with(|| {
                    order.push(e.subject.clone());
                    blank(&e.subject)
                });
                a.effect = EffectState::Confirmed;
                a.seqs.push(e.seq);
            }
            (_, "DispatchNotSent") => {
                let a = by_subject.entry(e.subject.clone()).or_insert_with(|| {
                    order.push(e.subject.clone());
                    blank(&e.subject)
                });
                a.dispatch = DispatchState::NotDispatched;
                a.effect = EffectState::NotExecuted;
                a.seqs.push(e.seq);
                a.notes.push("the provider could not be reached: nothing was sent".into());
            }
            (_, "ProviderReply") => {
                let a = by_subject.entry(e.subject.clone()).or_insert_with(|| {
                    order.push(e.subject.clone());
                    blank(&e.subject)
                });
                a.effect = EffectState::Rejected;
                a.seqs.push(e.seq);
                if let Some(s) = body_json(e).and_then(|v| v["status"].as_u64()) {
                    a.notes.push(format!("the provider answered {s}: no effect confirmed"));
                }
            }
            (_, "ProviderOutcomeUnknown") => {
                let a = by_subject.entry(e.subject.clone()).or_insert_with(|| {
                    order.push(e.subject.clone());
                    blank(&e.subject)
                });
                a.effect = EffectState::Unknown;
                a.seqs.push(e.seq);
                a.notes.push("the outcome was not established; do not assume it happened or did not".into());
            }
            (_, "PolicyScope") => scope = body_json(e),
            (EvidenceKind::Tombstone, _) => {
                if let Some(v) = body_json(e) {
                    let state = v["state"].as_str().unwrap_or("deleted");
                    if let Some(s) = v["of_seq"].as_u64() {
                        unavailable.push(format!("entry {s} ({state})"));
                    }
                    for s in v["of_seqs"].as_array().into_iter().flatten().filter_map(|x| x.as_u64()) {
                        unavailable.push(format!("entry {s} ({state})"));
                    }
                }
            }
            _ => {}
        }
    }
    let actions: Vec<ActionEvidence> = order
        .iter()
        .filter_map(|s| by_subject.remove(s))
        .map(|mut a| {
            // A decision that was allowed but shows no dispatch is not assumed to have happened.
            if a.dispatch == DispatchState::NotObserved && a.effect == EffectState::NotExecuted {
                a.effect = EffectState::Unknown;
                a.notes.push("no dispatch record: it is not known whether the call was sent".into());
            }
            a.seqs.sort_unstable();
            a.seqs.dedup();
            a
        })
        .collect();
    let mut cov = CoverageView {
        evaluated_rules: evaluated.iter().cloned().collect(),
        unexercised_rules: vec![],
        monitor_only_rules: vec![],
        unsupported: vec![],
        missing_receipts: actions
            .iter()
            .filter(|a| a.effect == EffectState::ReceiptMissing)
            .map(|a| a.subject.clone())
            .collect(),
        unavailable_payloads: unavailable,
        notes: vec![
            "Only calls that went through the Guard are recorded. Direct use of a provider credential is not seen."
                .into(),
            "Watch-only rules record what they would have done and stop nothing.".into(),
        ],
    };
    if let Some(s) = &scope {
        let shadow = s["mode"] == "shadow";
        for r in s["rules"].as_array().cloned().unwrap_or_default() {
            let id = r["id"].as_str().unwrap_or("").to_string();
            if r["binding"] == "unsupported" {
                cov.unsupported
                    .push(format!("{id}: {}", r["reason"].as_str().unwrap_or("cannot be decided on one call")));
                continue;
            }
            if !evaluated.contains(&id) {
                cov.unexercised_rules.push(id.clone());
            }
            if shadow || r["activation"] != "production" {
                cov.monitor_only_rules.push(id);
            }
        }
        for u in s["unsupported"].as_array().cloned().unwrap_or_default() {
            if let Some(u) = u.as_str() {
                cov.unsupported.push(u.to_string());
            }
        }
    } else {
        cov.notes.push("no policy scope is recorded: which rules were in force is unknown".into());
    }
    (actions, cov)
}

fn blank(subject: &str) -> ActionEvidence {
    ActionEvidence {
        subject: subject.into(),
        decision_seq: None,
        outcome: None,
        mode: None,
        dispatch: DispatchState::NotObserved,
        effect: EffectState::NotExecuted,
        seqs: vec![],
        notes: vec![],
    }
}

fn csv_cell(s: &str) -> String {
    let mut t = s.replace(['\n', '\r'], " ");
    // A spreadsheet must not run a recorded value as a formula.
    if t.starts_with(['=', '+', '-', '@', '\t']) {
        t.insert(0, '\'');
    }
    if t.contains([',', '"']) { format!("\"{}\"", t.replace('"', "\"\"")) } else { t }
}

/// One row per entry. `payload` is `none`, `committed` (a commitment exists;
/// the ledger, not the CSV, holds the payload) or `deleted`/`redacted`.
pub fn csv(p: &EvidencePack) -> String {
    let mut gone: BTreeMap<u64, String> = BTreeMap::new();
    for e in &p.entries {
        if e.kind == EvidenceKind::Tombstone
            && let Some(v) = body_json(e)
        {
            let state = v["state"].as_str().unwrap_or("deleted").to_string();
            for of in v["of_seq"]
                .as_u64()
                .into_iter()
                .chain(v["of_seqs"].as_array().into_iter().flatten().filter_map(|x| x.as_u64()))
            {
                gone.insert(of, state.clone());
            }
        }
    }
    let mut out = String::from("seq,at_ms,kind,subject,body_type,payload,links,entry_hash,previous_hash,summary\n");
    for e in &p.entries {
        let payload = match (&e.payload, gone.get(&e.seq)) {
            (None, _) => "none".to_string(),
            (Some(_), Some(s)) => s.clone(),
            (Some(_), None) => "committed".into(),
        };
        let links = e.links.iter().map(|l| format!("{}:{}:{}", l.rel, l.tenant, l.seq)).collect::<Vec<_>>().join(" ");
        let summary: String = e.body.chars().take(200).collect();
        let row = [
            e.seq.to_string(),
            e.at_ms.to_string(),
            e.kind.as_str().to_string(),
            e.subject.clone(),
            e.body_type.clone(),
            payload,
            links,
            e.hash.to_string(),
            e.prev.as_ref().map(|d| d.to_string()).unwrap_or_default(),
            summary,
        ];
        out.push_str(&row.iter().map(|c| csv_cell(c)).collect::<Vec<_>>().join(","));
        out.push('\n');
    }
    out
}

/// The OpenTelemetry semantic conventions this export follows: the general
/// conventions (resource, span status, `error.type`) at this release, and the
/// GenAI `execute_tool` span conventions, which moved to
/// open-telemetry/semantic-conventions-genai and had no release when this was
/// written (read at commit f3c6d0c, status Development).
pub const OTEL_SEMCONV: &str = "1.44.0";
pub const OTEL_SCHEMA_URL: &str = "https://opentelemetry.io/schemas/1.44.0";
pub const OTEL_GENAI_SEMCONV: &str = "open-telemetry/semantic-conventions-genai@f3c6d0c (unreleased, Development)";

/// An OTLP/JSON trace export (`ExportTraceServiceRequest` in the OTLP JSON
/// encoding: hex trace and span ids, integer enums, nanosecond times as
/// strings), accepted by an OpenTelemetry Collector's OTLP/HTTP receiver.
///
/// - One trace per subject (an action: a Guard decision and what followed),
///   trace id from the ledger, tenant and subject. One span per subject,
///   from its first to its last entry; each entry is a span event
///   (`geometer.seq`, `geometer.kind`, `geometer.entry_hash`).
/// - A subject with a Guard decision is a tool call: span name
///   `execute_tool {tool}`, `gen_ai.operation.name = execute_tool`,
///   `gen_ai.tool.name` (GenAI conventions, see [`OTEL_GENAI_SEMCONV`]); a
///   provider's non-2xx answer sets `error.type` to its status and the span
///   status to error. Nothing else is labelled GenAI: other subjects are plain
///   internal spans named by their record type.
/// - Payloads (call arguments) are never exported, so the opt-in
///   `gen_ai.tool.call.arguments` is not set.
///
/// A trace is a view of the evidence, not the evidence: verify the pack.
pub fn otlp(p: &EvidencePack) -> serde_json::Value {
    use serde_json::json;
    use sha2::Digest as _;
    let s = |k: &str, v: &str| json!({"key": k, "value": {"stringValue": v}});
    let i = |k: &str, v: u64| json!({"key": k, "value": {"intValue": v.to_string()}});
    let mut by: BTreeMap<&str, Vec<&LedgerEntry>> = BTreeMap::new();
    let mut order: Vec<&str> = vec![];
    for e in &p.entries {
        if !by.contains_key(e.subject.as_str()) {
            order.push(e.subject.as_str());
        }
        by.entry(e.subject.as_str()).or_default().push(e);
    }
    let mut spans = vec![];
    for subject in order {
        let es = &by[subject];
        let first = es[0];
        let last = es[es.len() - 1];
        let tid = hex::encode(
            &sha2::Sha256::digest(format!("geo-otlp/1\n{}\n{}\n{subject}", p.ledger, p.tenant).as_bytes())[..16],
        );
        let sid = first.hash.hex()[..16].to_string();
        let ns = |ms: u64| (ms as u128 * 1_000_000).to_string();
        let decision = es
            .iter()
            .find(|e| e.kind == EvidenceKind::GuardDecision && e.body_type == "GuardDecision")
            .and_then(|e| GuardDecision::decode(e.body.as_bytes()).ok());
        let mut attrs = vec![
            s("geometer.subject", subject),
            s("geometer.ledger", &p.ledger),
            s("geometer.tenant", p.tenant.as_str()),
            i("geometer.first_seq", first.seq),
            i("geometer.last_seq", last.seq),
        ];
        let mut status = json!({"code": 0});
        let name = match &decision {
            Some(d) => {
                attrs.push(s("gen_ai.operation.name", "execute_tool"));
                attrs.push(s("gen_ai.tool.name", d.tool.as_str()));
                attrs.push(s("geometer.operation", &d.operation));
                attrs.push(s("geometer.guard.outcome", d.outcome.as_str()));
                attrs.push(s("geometer.guard.mode", d.mode.as_str()));
                attrs.push(json!({"key": "geometer.guard.enforced", "value": {"boolValue": d.enforced}}));
                attrs.push(s("geometer.call_digest", d.call.as_str()));
                if let Some(reply) = es.iter().find(|e| e.body_type == "ProviderReply")
                    && let Some(code) = body_json(reply).and_then(|v| v["status"].as_u64())
                {
                    attrs.push(s("error.type", &code.to_string()));
                    status = json!({"code": 2, "message": format!("the provider answered {code}")});
                }
                format!("execute_tool {}", d.tool)
            }
            None => first.body_type.clone(),
        };
        let events: Vec<serde_json::Value> = es
            .iter()
            .map(|e| {
                json!({"timeUnixNano": ns(e.at_ms), "name": format!("{} {}", e.kind.as_str(), e.body_type),
                    "attributes": [i("geometer.seq", e.seq), s("geometer.kind", e.kind.as_str()), s("geometer.entry_hash", e.hash.as_str())]})
            })
            .collect();
        spans.push(json!({
            "traceId": tid, "spanId": sid, "name": name, "kind": 1,
            "startTimeUnixNano": ns(first.at_ms), "endTimeUnixNano": ns(last.at_ms.max(first.at_ms)),
            "attributes": attrs, "events": events, "status": status,
        }));
    }
    json!({"resourceSpans": [{
        "resource": {"attributes": [
            s("service.name", "geometer-evidence"),
            s("geometer.ledger", &p.ledger),
            s("geometer.tenant", p.tenant.as_str()),
            i("geometer.from_seq", p.from_seq),
            i("geometer.to_seq", p.to_seq),
            s("geometer.genai_conventions", OTEL_GENAI_SEMCONV),
            s("geometer.note", "A view of the evidence, not the evidence: verify the pack with geo-verify. Call arguments are not exported."),
        ]},
        "scopeSpans": [{"scope": {"name": "geometer.evidence", "version": env!("CARGO_PKG_VERSION")}, "spans": spans, "schemaUrl": OTEL_SCHEMA_URL}],
        "schemaUrl": OTEL_SCHEMA_URL,
    }]})
}

/// The trace export of a pack: [`otlp`].
pub fn trace(p: &EvidencePack) -> serde_json::Value {
    otlp(p)
}
