//! R16 automatic evidence: with no setup, the Guard appends a sequenced,
//! hash-linked ledger next to its store. Decision, dispatch and the
//! provider's receipt are separate entries, a hold has no dispatch, approvals
//! and the policy scope are recorded, and a ledger failure never changes a call.

mod harness;
use geo_contracts::*;
use geo_evidence::export::{self, ExportOptions};
use geo_evidence::{Access, Ledger};
use harness::*;
use serde_json::json;

fn ledger_of(g: &G) -> Ledger {
    g.ledger()
}

#[test]
fn the_guard_records_decisions_dispatches_receipts_approvals_and_scope_with_no_setup() {
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    // An allowed refund, a held refund, an approval and its use.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1")).status, 200);
    let held = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "60.00", "rr-2"));
    assert_eq!(held.status, 202);
    let ap = body(&held)["guard"]["detail"]["approval"].as_str().unwrap().to_string();
    assert_eq!(admin_post(&g, &format!("/admin/approvals/{ap}/approve"), &json!({})).status, 200);
    let mut retry = refund("o-2", "60.00", "rr-2");
    retry["approval"] = json!(ap);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &retry).status, 200);
    // A refused mail to a stranger.
    let r = post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "eve@evil.example", "subject": "x"}));
    assert!(r.status >= 400);
    assert_eq!(effects(&d), 2);

    let l = ledger_of(&g);
    assert_eq!(l.tenants().unwrap(), vec![TENANT]);
    let anchor = l.anchor(TENANT, "test").unwrap();
    let p = export::pack(&l, &Access::Operator, TENANT, &ExportOptions::default()).unwrap();
    let kinds = |k: EvidenceKind| p.entries.iter().filter(|e| e.kind == k).count();
    assert!(
        kinds(EvidenceKind::GuardDecision) >= 4,
        "{:?}",
        p.entries.iter().map(|e| (&e.body_type, &e.subject)).collect::<Vec<_>>()
    );
    assert_eq!(kinds(EvidenceKind::ProviderReceipt), 2, "one receipt per effect the provider confirmed");
    assert!(kinds(EvidenceKind::Approval) >= 3, "request, decision and use");
    assert!(p.entries.iter().any(|e| e.body_type == "PolicyScope"));
    // A held or refused call has no dispatch entry and is not an effect.
    let held_dec = g.decisions().into_iter().find(|x| x.outcome == GuardOutcome::Hold).unwrap();
    let a = p.actions.iter().find(|a| a.subject == held_dec.id.as_str()).unwrap();
    assert_eq!((a.dispatch, a.effect), (DispatchState::NotDispatched, EffectState::NotExecuted));
    assert!(!p.entries.iter().any(|e| e.body_type == "GuardDispatch" && e.subject == held_dec.id.as_str()));
    // Allowed and dispatched: confirmed by the provider's receipt.
    let confirmed = p.actions.iter().filter(|a| a.effect == EffectState::Confirmed).count();
    assert_eq!(confirmed, 2);
    // Chain and anchor.
    let r = geo_verify::verify_pack(&p, &[anchor]);
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
    // Arguments in the ledger are the Guard's redacted copies: no credential appears.
    let all = String::from_utf8(p.encode()).unwrap();
    assert!(!all.contains("tok-py") && !all.contains("Bearer"));
}

#[test]
fn shadow_records_the_would_result_as_watch_only_and_names_the_forwarding() {
    let d = double();
    let g = start(Opts::new("shadow", &d, bundle(BundleOpts::default())));
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "60.00", "rr-1")).status, 200);
    let p = export::pack(&ledger_of(&g), &Access::Operator, TENANT, &ExportOptions::default()).unwrap();
    let a = p.actions.iter().find(|a| a.outcome == Some(GuardOutcome::Hold)).unwrap();
    assert_eq!(a.mode, Some(GuardMode::Shadow));
    assert_eq!((a.dispatch, a.effect), (DispatchState::Dispatched, EffectState::Confirmed));
    assert!(a.notes.iter().any(|n| n.contains("watch-only")), "{:?}", a.notes);
    assert!(!p.coverage.monitor_only_rules.is_empty(), "every rule of a shadow Guard only watches");
}

#[test]
fn a_ledger_that_cannot_be_written_never_changes_what_the_guard_does() {
    if pg::enabled() {
        eprintln!("skipped on Postgres: replicas keep no ledger (the outbox test covers the writer being away)");
        return;
    }
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    // Replace the evidence directory with a file: every append now fails.
    let ev = g.dir.join("evidence");
    let _ = std::fs::remove_dir_all(&ev);
    std::fs::write(&ev, b"not a directory").unwrap();
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1")).status, 200);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "60.00", "rr-2")).status, 202);
    assert_eq!(effects(&d), 1, "the held call still is not dispatched");
    let log = std::fs::read_to_string(g.dir.join("fallback-0.log")).unwrap();
    assert!(log.contains("evidence_not_recorded"), "{log}");
}
