//! Q64/Q65/Q66 on the ledger and the standalone verifier: every tamper class
//! is caught against a retained anchor, unanchored history is unverifiable,
//! keys rotate and are revoked, storage loss is reported, privacy holds, and
//! decision, dispatch and effect stay apart.

use ed25519_dalek::{Signer, SigningKey};
use geo_contracts::*;
use geo_evidence::export::{self, ExportOptions};
use geo_evidence::{Access, Ledger, NewEntry};
use geo_verify::{checkpoint_message, entry_hash, key_id_of, verify_pack};

fn ledger(d: &tempfile::TempDir) -> Ledger {
    Ledger::open(d.path()).unwrap()
}

fn fact(l: &Ledger, tenant: &str, n: u32) -> LedgerEntry {
    l.append(tenant, NewEntry::new(EvidenceKind::ObservedFact, &format!("act-{n}"), "Note", format!("{{\"n\":{n}}}")))
        .unwrap()
}

fn fill(l: &Ledger, tenant: &str, n: u32) {
    for i in 1..=n {
        fact(l, tenant, i);
    }
}

fn pack(l: &Ledger, tenant: &str) -> EvidencePack {
    export::pack(l, &Access::Operator, tenant, &ExportOptions::default()).unwrap()
}

fn state(p: &EvidencePack, a: &[Anchor]) -> IntegrityState {
    verify_pack(p, a).state
}

/// Recompute hashes and links after an edit (a chain rewrite by someone who controls the store).
fn rewrite(p: &mut EvidencePack) {
    let mut prev = p.base_prev.clone();
    for e in &mut p.entries {
        e.prev = prev.clone();
        e.hash = entry_hash(e);
        prev = Some(e.hash.clone());
    }
}

fn codes(p: &EvidencePack, a: &[Anchor]) -> Vec<String> {
    verify_pack(p, a).invalid.iter().map(|f| f.code.clone()).collect()
}

#[test]
fn entries_chain_per_tenant_and_kinds_stay_separate() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d);
    let a1 = fact(&l, "acme", 1);
    let b1 = fact(&l, "beta", 1);
    let a2 = l.append("acme", NewEntry::new(EvidenceKind::GuardDecision, "gd-1", "Note", "{}")).unwrap();
    assert_eq!((a1.seq, b1.seq, a2.seq), (1, 1, 2));
    assert_eq!(a1.prev, None);
    assert_eq!(a2.prev.as_ref(), Some(&a1.hash));
    assert_ne!(a1.hash, b1.hash);
    assert_eq!(a2.kind, EvidenceKind::GuardDecision);
    assert_eq!(entry_hash(&a2), a2.hash);
    assert_eq!(l.tenants().unwrap(), vec!["acme", "beta"]);
}

#[test]
fn a_saved_anchor_verifies_and_unanchored_history_is_unverifiable() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d);
    fill(&l, "acme", 5);
    let anchor = l.anchor("acme", "test").unwrap();
    fill(&l, "acme", 0);
    let p = pack(&l, "acme");
    let r = verify_pack(&p, std::slice::from_ref(&anchor));
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
    assert_eq!(r.verified, Some((1, 5)));
    // No anchor: an isolated chain proves nothing.
    let r = verify_pack(&p, &[]);
    assert_eq!(r.state, IntegrityState::Unverifiable);
    assert_eq!(r.unverifiable, vec![(1, 5)]);
    // Entries added after the anchor are listed as unverifiable, the rest stays verified.
    fact(&l, "acme", 6);
    fact(&l, "acme", 7);
    let r = verify_pack(&pack(&l, "acme"), std::slice::from_ref(&anchor));
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint);
    assert_eq!(r.verified, Some((1, 5)));
    assert_eq!(r.unverifiable, vec![(6, 7)]);
    // Saving a newer anchor covers them.
    let a2 = l.anchor("acme", "later").unwrap();
    let r = verify_pack(&pack(&l, "acme"), &[a2]);
    assert_eq!(r.verified, Some((1, 7)));
    assert!(r.unverifiable.is_empty());
}

#[test]
fn edit_reorder_delete_truncate_and_rewrite_are_detected_against_the_anchor() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d);
    fill(&l, "acme", 8);
    let anchor = l.anchor("acme", "").unwrap();
    let a = std::slice::from_ref(&anchor);
    let good = pack(&l, "acme");
    assert_eq!(state(&good, a), IntegrityState::VerifiedAgainstCheckpoint);

    // Edit one entry's body.
    let mut p = good.clone();
    p.entries[3].body = "{\"n\":999}".into();
    assert_eq!(state(&p, a), IntegrityState::Invalid);
    assert!(codes(&p, a).contains(&"edited".to_string()));
    assert_eq!(state(&p, &[]), IntegrityState::Invalid, "an edit is visible even without an anchor");

    // Reorder two entries.
    let mut p = good.clone();
    p.entries.swap(2, 3);
    assert_eq!(state(&p, a), IntegrityState::Invalid);
    assert!(codes(&p, a).contains(&"sequence".to_string()));

    // Delete a middle entry.
    let mut p = good.clone();
    p.entries.remove(4);
    assert_eq!(state(&p, a), IntegrityState::Invalid);
    assert!(codes(&p, a).contains(&"sequence".to_string()));

    // Truncate the tail (and claim the shorter range).
    let mut p = good.clone();
    p.entries.truncate(5);
    p.to_seq = 5;
    p.checkpoints.clear();
    let r = verify_pack(&p, a);
    assert_eq!(r.state, IntegrityState::Invalid);
    assert!(r.invalid.iter().any(|f| f.code == "truncated"), "{r:?}");
    // Without a retained anchor a cut tail is undetectable.
    assert_eq!(state(&p, &[]), IntegrityState::Unverifiable);

    // Rewrite the chain consistently (edit, recompute every hash, drop the checkpoints).
    let mut p = good.clone();
    p.entries[2].body = "{\"n\":\"forged\"}".into();
    rewrite(&mut p);
    p.checkpoints.clear();
    let r = verify_pack(&p, a);
    assert_eq!(r.state, IntegrityState::Invalid);
    assert!(r.invalid.iter().any(|f| f.code == "anchor_mismatch"), "{r:?}");
    assert_eq!(state(&p, &[]), IntegrityState::Unverifiable, "a rewritten isolated chain looks fine without an anchor");
    // With the local checkpoints still present, the rewrite disagrees with them even without an anchor.
    let mut p = good.clone();
    p.entries[2].body = "{\"n\":\"forged\"}".into();
    rewrite(&mut p);
    assert_eq!(state(&p, &[]), IntegrityState::Invalid);
}

#[test]
fn a_wrong_key_wrong_tenant_and_bad_signature_are_invalid() {
    let d1 = tempfile::tempdir().unwrap();
    let d2 = tempfile::tempdir().unwrap();
    let (l1, l2) = (ledger(&d1), ledger(&d2));
    fill(&l1, "acme", 4);
    fill(&l2, "acme", 4);
    fill(&l1, "beta", 2);
    let p = pack(&l1, "acme");
    // An anchor from another store's key.
    let other = l2.anchor("acme", "").unwrap();
    let r = verify_pack(&p, &[other]);
    assert_eq!(r.state, IntegrityState::Invalid);
    assert!(r.invalid.iter().any(|f| f.code == "wrong_key"), "{r:?}");
    // An anchor of another tenant.
    let beta = l1.anchor("beta", "").unwrap();
    assert!(codes(&p, &[beta]).contains(&"tenant".to_string()));
    // A forged signature.
    let mut anchor = l1.anchor("acme", "").unwrap();
    anchor.checkpoint.sig = "00".repeat(64);
    assert!(codes(&p, &[anchor]).contains(&"signature".to_string()));
    // An anchor whose head was changed no longer verifies.
    let mut anchor = l1.anchor("acme", "").unwrap();
    anchor.checkpoint.head = entry_hash(&p.entries[0]);
    assert_eq!(state(&p, &[anchor]), IntegrityState::Invalid);
}

#[test]
fn key_rotation_keeps_old_anchors_valid_and_revocation_invalidates_later_signatures() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d);
    fill(&l, "acme", 3);
    let old = l.anchor("acme", "before rotation").unwrap();
    let old_id = old.checkpoint.key.clone();
    let old_secret =
        std::fs::read_to_string(d.path().join("keys").join(format!("{}.secret", old_id.as_str().replace(':', "-"))))
            .unwrap();
    let new_id = l.keys().rotate("scheduled").unwrap();
    assert_ne!(old_id, new_id);
    fact(&l, "acme", 4);
    let new = l.anchor("acme", "after rotation").unwrap();
    assert_eq!(new.checkpoint.key, new_id);
    let p = pack(&l, "acme");
    // Both anchors verify across the rotation.
    assert_eq!(state(&p, std::slice::from_ref(&old)), IntegrityState::VerifiedAgainstCheckpoint);
    assert_eq!(state(&p, std::slice::from_ref(&new)), IntegrityState::VerifiedAgainstCheckpoint);
    // A key log edit is caught (a forged rotation).
    let mut bad = p.clone();
    bad.key_log[1].note = "forged".into();
    assert!(codes(&bad, std::slice::from_ref(&new)).contains(&"key_log".to_string()));

    // Revoke the old key. A checkpoint it signs afterwards is invalid.
    l.keys().revoke(old_id.as_str(), false, "retired").unwrap();
    let p = pack(&l, "acme");
    let events = l.keys().len().unwrap();
    let sk = SigningKey::from_bytes(&hex::decode(old_secret.trim()).unwrap().try_into().unwrap());
    let head = p.entries.last().unwrap();
    let mut forged = Checkpoint {
        v: 1,
        tenant: p.tenant.clone(),
        seq: head.seq,
        head: head.hash.clone(),
        count: head.seq,
        key: old_id.clone(),
        key_log_seq: events,
        at_ms: 1,
        sig: String::new(),
        profile: None,
        sigs: None,
    };
    forged.sig = hex::encode(sk.sign(&checkpoint_message(&forged)).to_bytes());
    let mut with_forged = p.clone();
    with_forged.checkpoints.push(forged.clone());
    let r = verify_pack(&with_forged, std::slice::from_ref(&new));
    assert_eq!(r.state, IntegrityState::Invalid);
    assert!(r.invalid.iter().any(|f| f.code == "revoked_key"), "{r:?}");
    // As an anchor too.
    let forged_anchor = Anchor {
        v: 1,
        checkpoint: forged,
        public_key: old.public_key.clone(),
        key_log_head: None,
        note: String::new(),
        keys: None,
    };
    assert!(codes(&p, &[forged_anchor]).contains(&"revoked_key".to_string()));
    // The anchor saved before the revocation still verifies.
    assert_eq!(state(&p, std::slice::from_ref(&old)), IntegrityState::VerifiedAgainstCheckpoint);
    // The current key cannot be revoked alone.
    assert!(l.keys().revoke(new_id.as_str(), true, "x").is_err());
    let list = l.keys().list().unwrap();
    assert!(list.iter().any(|k| k.id == old_id.as_str() && k.revoked.is_some()));
}

#[test]
fn a_compromised_key_distrusts_what_no_anchor_pins() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d).with_checkpoint_every(2);
    fill(&l, "acme", 4);
    let old_id = l.checkpoints("acme").unwrap()[0].key.clone();
    l.keys().rotate("").unwrap();
    l.keys().revoke(old_id.as_str(), true, "leaked").unwrap();
    fact(&l, "acme", 5);
    let anchor = l.anchor("acme", "").unwrap();
    let r = verify_pack(&pack(&l, "acme"), std::slice::from_ref(&anchor));
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
    assert!(
        r.notes.iter().any(|n| n.code == "compromised_key"),
        "old checkpoints from the compromised key are untrusted: {r:?}"
    );
}

#[test]
fn key_loss_is_recovered_without_stopping_the_ledger() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d);
    fill(&l, "acme", 3);
    let old = l.anchor("acme", "").unwrap();
    for e in std::fs::read_dir(d.path().join("keys")).unwrap().flatten() {
        if e.file_name().to_string_lossy().ends_with(".secret") {
            std::fs::remove_file(e.path()).unwrap();
        }
    }
    // Appending still works; only signing is blocked.
    fact(&l, "acme", 4);
    assert!(l.anchor("acme", "").is_err());
    let new = l.keys().recover("secret file lost").unwrap();
    let a2 = l.anchor("acme", "after recovery").unwrap();
    assert_eq!(a2.checkpoint.key, new);
    let p = pack(&l, "acme");
    let r = verify_pack(&p, &[a2]);
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint);
    assert!(r.notes.iter().any(|n| n.code == "key_recovered"));
    // The anchor saved before the loss still verifies.
    assert_eq!(state(&p, &[old]), IntegrityState::VerifiedAgainstCheckpoint);
}

#[test]
fn a_lost_segment_is_reported_incomplete_and_a_lost_tail_is_recorded() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d).with_segment_size(3);
    fill(&l, "acme", 9);
    let anchor = l.anchor("acme", "").unwrap();
    let dir = std::fs::read_dir(d.path().join("tenants")).unwrap().next().unwrap().unwrap().path();
    let mut segs: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("seg-"))
        .collect();
    segs.sort();
    assert_eq!(segs.len(), 3);
    // Lose the middle segment: entries 4..6.
    let saved = std::fs::read(&segs[1]).unwrap();
    std::fs::remove_file(&segs[1]).unwrap();
    let scan = l.scan("acme").unwrap();
    assert_eq!(scan.gaps.len(), 1);
    assert_eq!((scan.gaps[0].from_seq, scan.gaps[0].to_seq), (4, Some(6)));
    let p = pack(&l, "acme");
    let r = verify_pack(&p, std::slice::from_ref(&anchor));
    assert_eq!(r.state, IntegrityState::Incomplete, "{r:?}");
    assert_eq!(r.verified, Some((7, 9)), "what is tied to the anchor is still verified");
    assert!(r.unverifiable.contains(&(1, 3)), "{r:?}");
    // The same deletion without the declaration is invalid.
    let mut undeclared = p.clone();
    undeclared.gaps.clear();
    assert_eq!(state(&undeclared, std::slice::from_ref(&anchor)), IntegrityState::Invalid);
    std::fs::write(&segs[1], saved).unwrap();
    assert_eq!(state(&pack(&l, "acme"), std::slice::from_ref(&anchor)), IntegrityState::VerifiedAgainstCheckpoint);

    // Lose the tail: the retained checkpoint proves entries existed.
    std::fs::remove_file(&segs[2]).unwrap();
    let scan = l.scan("acme").unwrap();
    assert!(scan.gaps.iter().any(|g| g.kind == "missing_tail"), "{scan:?}");
    let r = verify_pack(&pack(&l, "acme"), std::slice::from_ref(&anchor));
    assert_eq!(r.state, IntegrityState::Incomplete, "{r:?}");
    // The next append records the loss instead of carrying on silently.
    let e = fact(&l, "acme", 10);
    let all = l.scan("acme").unwrap().entries;
    assert!(all.iter().any(|x| x.kind == EvidenceKind::Gap && x.body_type == "StorageLoss"));
    assert!(e.seq > 7);
    // Against the anchor saved before the loss, the rebuilt history no longer matches: reported, not hidden.
    let r = verify_pack(&pack(&l, "acme"), std::slice::from_ref(&anchor));
    assert_ne!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
    assert!(r.incomplete.iter().any(|f| f.code == "recorded_gap") || r.state == IntegrityState::Invalid);
}

#[test]
fn deleting_and_redacting_payloads_keeps_the_chain_and_says_what_is_unavailable() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d);
    let secret = br#"{"order":"o-1","amount":"60.00","email":"ann@shop.example"}"#.to_vec();
    let e1 = l
        .append(
            "acme",
            NewEntry::new(EvidenceKind::ObservedFact, "act-1", "Call", "{\"op\":\"refund\"}").payload(secret.clone()),
        )
        .unwrap();
    let e2 = l
        .append(
            "acme",
            NewEntry::new(EvidenceKind::ObservedFact, "act-2", "Call", "{\"op\":\"refund\"}").payload(secret.clone()),
        )
        .unwrap();
    // Two payloads with identical bytes have different salted commitments (no guessing against the digest).
    assert_ne!(e1.payload.as_ref().unwrap().digest, e2.payload.as_ref().unwrap().digest);
    let view = l.payload(&Access::Operator, "acme", 1).unwrap();
    assert_eq!(view.state, PayloadState::Present);
    assert_eq!(view.bytes.as_deref(), Some(secret.as_slice()));
    assert_eq!(view.commitment_ok, Some(true));
    let anchor = l.anchor("acme", "").unwrap();
    // Delete one, redact the other.
    let t1 = l.forget_payload(&Access::Operator, "acme", 1, None, "customer request").unwrap();
    let t2 = l
        .forget_payload(&Access::Operator, "acme", 2, Some("{\"order\":\"o-2\",\"amount\":\"[redacted]\"}"), "privacy")
        .unwrap();
    assert_eq!(t1.kind, EvidenceKind::Tombstone);
    assert_eq!(t2.seq, t1.seq + 1);
    let v1 = l.payload(&Access::Operator, "acme", 1).unwrap();
    assert_eq!(v1.state, PayloadState::Deleted);
    assert!(v1.tombstoned && v1.bytes.is_none());
    let v2 = l.payload(&Access::Operator, "acme", 2).unwrap();
    assert_eq!(v2.state, PayloadState::Redacted);
    assert!(v2.bytes.is_none() && v2.view.unwrap().contains("[redacted]"));
    // The original entries and their commitments are untouched; the chain still verifies.
    let scan = l.scan("acme").unwrap();
    assert_eq!(scan.entries[0].hash, e1.hash);
    assert_eq!(scan.entries[0].payload, e1.payload);
    let p = pack(&l, "acme");
    let r = verify_pack(&p, std::slice::from_ref(&anchor));
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
    assert_eq!(r.unavailable_payloads, vec![1, 2]);
    assert!(p.coverage.unavailable_payloads.iter().any(|u| u.contains("entry 1")));
    // The exports carry no payload, and the CSV says which are gone.
    let csv = export::csv(&p);
    assert!(!csv.contains("ann@shop.example"));
    assert!(csv.lines().nth(1).unwrap().contains(",deleted,"));
    assert!(csv.lines().nth(2).unwrap().contains(",redacted,"));
    assert!(!serde_json::to_string(&String::from_utf8(p.encode()).unwrap()).unwrap().contains("ann@shop.example"));
    // A payload removed outside the ledger is a lost payload with no tombstone, and says so.
    let e3 =
        l.append("acme", NewEntry::new(EvidenceKind::ObservedFact, "act-3", "Call", "{}").payload(secret)).unwrap();
    let f = std::fs::read_dir(d.path().join("tenants"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("payloads")
        .join(format!("{:020}.json", e3.seq));
    std::fs::remove_file(f).unwrap();
    let v3 = l.payload(&Access::Operator, "acme", e3.seq).unwrap();
    assert!(!v3.tombstoned && v3.note.contains("no tombstone"));
}

#[test]
fn a_tenant_export_holds_only_that_tenant_and_access_is_scoped() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d);
    fill(&l, "acme", 3);
    fill(&l, "beta", 2);
    l.append("beta", NewEntry::new(EvidenceKind::ObservedFact, "b", "Call", "{}").payload(b"beta-secret".to_vec()))
        .unwrap();
    let mine = Access::Tenant("acme".into());
    let p = export::pack(&l, &mine, "acme", &ExportOptions::default()).unwrap();
    assert!(p.entries.iter().all(|e| e.tenant.as_str() == "acme"));
    assert_eq!(p.entries.len(), 3);
    let text = String::from_utf8(p.encode()).unwrap();
    assert!(!text.contains("beta") && !text.contains("beta-secret"));
    assert!(export::csv(&p).lines().count() == 4);
    assert!(export::pack(&l, &mine, "beta", &ExportOptions::default()).is_err());
    assert!(l.payload(&mine, "beta", 1).is_err());
    assert!(l.forget_payload(&mine, "beta", 3, None, "x").is_err());
    // A tenant's anchor does not verify another tenant's pack.
    let a = l.anchor("acme", "").unwrap();
    let pb = export::pack(&l, &Access::Operator, "beta", &ExportOptions::default()).unwrap();
    assert!(codes(&pb, &[a]).contains(&"tenant".to_string()));
    // Moving another tenant's entry into the pack is caught.
    let mut mixed = p.clone();
    mixed.entries.push(pb.entries[0].clone());
    assert!(codes(&mixed, &[]).contains(&"tenant".to_string()));
}

fn decision(id: &str, outcome: GuardOutcome, mode: GuardMode, enforced: bool) -> GuardDecision {
    GuardDecision {
        id: Id::new(id).unwrap(),
        context: ExecutionContext::ProductionSession {
            tenant: Id::new("acme").unwrap(),
            deployment: Id::new("d").unwrap(),
            session: Id::new("s").unwrap(),
            policy_generation: 1,
        },
        mode,
        principal: PrincipalContext {
            workload: Id::new("agent").unwrap(),
            delegated_user: None,
            tenant: Some(Id::new("acme").unwrap()),
            issuer: None,
            scopes: vec![],
            authentication: Authentication::GatewayVerified,
        },
        tool: Id::new("payments").unwrap(),
        operation: "refund".into(),
        call: Digest::of(id.as_bytes()),
        arguments: Default::default(),
        policy: Digest::of(b"policy"),
        policy_version: 1,
        evaluations: vec![RuleEvaluation {
            rule: Id::new("large-refunds-need-approval").unwrap(),
            rule_digest: Digest::of(b"r"),
            decision: outcome.as_str().into(),
            reason: "".into(),
        }],
        evidence_age_ms: None,
        freshness_ms: None,
        outcome,
        enforced,
        dispatched: false,
        prevented: enforced && outcome != GuardOutcome::Allow,
        fail_cause: None,
        fail_action: None,
        approval: None,
        reservations: vec![],
        reasons: vec![],
        at_ms: 1,
    }
}

#[test]
fn decision_dispatch_and_confirmed_effect_are_kept_apart() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d);
    let scope = serde_json::json!({"mode": "shadow", "rules": [
        {"id": "large-refunds-need-approval", "activation": "guard_shadow", "binding": "supported"},
        {"id": "mail-to-customers-only", "activation": "guard_shadow", "binding": "supported"},
        {"id": "refund-at-most-once", "activation": "guard_shadow", "binding": "unsupported", "reason": "needs an intent contract"}],
        "unsupported": []});
    l.append("acme", NewEntry::new(EvidenceKind::ObservedFact, "policy:p1", "PolicyScope", scope.to_string())).unwrap();
    let add = |dec: &GuardDecision| {
        l.append(
            "acme",
            NewEntry::new(
                EvidenceKind::GuardDecision,
                dec.id.as_str(),
                "GuardDecision",
                String::from_utf8(dec.encode()).unwrap(),
            ),
        )
        .unwrap();
    };
    let dispatch = |id: &str| {
        l.append("acme", NewEntry::new(EvidenceKind::ObservedFact, id, "GuardDispatch", "{}")).unwrap();
    };
    // 1: enforced hold, never sent.
    add(&decision("gd-1", GuardOutcome::Hold, GuardMode::Enforce, true));
    // 2: allowed, sent, provider receipt.
    add(&decision("gd-2", GuardOutcome::Allow, GuardMode::Enforce, false));
    dispatch("gd-2");
    l.append("acme", NewEntry::new(EvidenceKind::ProviderReceipt, "gd-2", "ProviderReceipt", "{\"status\":200}"))
        .unwrap();
    // 3: allowed, sent, no receipt.
    add(&decision("gd-3", GuardOutcome::Allow, GuardMode::Enforce, false));
    dispatch("gd-3");
    // 4: watch-only would-hold, forwarded, provider refused.
    add(&decision("gd-4", GuardOutcome::Hold, GuardMode::Shadow, false));
    dispatch("gd-4");
    l.append("acme", NewEntry::new(EvidenceKind::ObservedFact, "gd-4", "ProviderReply", "{\"status\":422}")).unwrap();
    // 5: allowed, outcome unknown.
    add(&decision("gd-5", GuardOutcome::Allow, GuardMode::Enforce, false));
    dispatch("gd-5");
    l.append("acme", NewEntry::new(EvidenceKind::ObservedFact, "gd-5", "ProviderOutcomeUnknown", "{}")).unwrap();
    // 6: decision with no dispatch record at all.
    add(&decision("gd-6", GuardOutcome::Allow, GuardMode::Enforce, false));
    let p = pack(&l, "acme");
    let by = |s: &str| p.actions.iter().find(|a| a.subject == s).unwrap();
    assert_eq!((by("gd-1").dispatch, by("gd-1").effect), (DispatchState::NotDispatched, EffectState::NotExecuted));
    assert_eq!((by("gd-2").dispatch, by("gd-2").effect), (DispatchState::Dispatched, EffectState::Confirmed));
    assert_eq!((by("gd-3").dispatch, by("gd-3").effect), (DispatchState::Dispatched, EffectState::ReceiptMissing));
    assert_eq!(by("gd-4").effect, EffectState::Rejected);
    assert!(by("gd-4").notes.iter().any(|n| n.contains("watch-only")));
    assert_eq!(by("gd-5").effect, EffectState::Unknown);
    assert_eq!((by("gd-6").dispatch, by("gd-6").effect), (DispatchState::NotObserved, EffectState::Unknown));
    // Unexercised, watch-only and unsupported scope, and missing receipts, stay visible.
    let c = &p.coverage;
    assert_eq!(c.evaluated_rules, vec!["large-refunds-need-approval"]);
    assert_eq!(c.unexercised_rules, vec!["mail-to-customers-only"]);
    assert_eq!(c.monitor_only_rules.len(), 2);
    assert!(c.unsupported.iter().any(|u| u.contains("refund-at-most-once")));
    assert_eq!(c.missing_receipts, vec!["gd-3"]);
    // Every view also survives the CSV and the trace.
    let t = export::trace(&p);
    // OTLP/JSON: one span per action, one event per entry.
    let spans = t["resourceSpans"][0]["scopeSpans"][0]["spans"].as_array().unwrap();
    let subjects: std::collections::BTreeSet<&str> = p.entries.iter().map(|e| e.subject.as_str()).collect();
    assert_eq!(spans.len(), subjects.len());
    assert_eq!(spans.iter().map(|s| s["events"].as_array().unwrap().len()).sum::<usize>(), p.entries.len());
    assert!(export::csv(&p).contains("guard_decision"));
}

#[test]
fn csv_cells_cannot_run_as_formulas() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d);
    l.append("acme", NewEntry::new(EvidenceKind::ObservedFact, "=HYPERLINK(\"x\")", "Note", "a,b\"c")).unwrap();
    let csv = export::csv(&pack(&l, "acme"));
    assert!(csv.contains("'=HYPERLINK"));
    assert!(csv.contains("\"a,b\"\"c\""));
}

#[test]
fn packs_round_trip_through_bytes_and_the_key_id_is_the_key_digest() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d);
    fill(&l, "acme", 3);
    let anchor = l.anchor("acme", "note").unwrap();
    let p = pack(&l, "acme");
    let r = geo_verify::verify_bytes(&p.encode(), &[anchor.encode()]).unwrap();
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint);
    assert_eq!(key_id_of(&anchor.public_key).unwrap(), anchor.checkpoint.key);
    assert!(geo_verify::verify_bytes(b"{}", &[]).is_err());
}

#[test]
fn appends_from_several_threads_keep_one_unbroken_chain() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().to_path_buf();
    let handles: Vec<_> = (0..4)
        .map(|t| {
            let path = path.clone();
            std::thread::spawn(move || {
                let l = Ledger::open(&path).unwrap();
                for i in 0..10 {
                    fact(&l, "acme", t * 100 + i);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let l = Ledger::open(&path).unwrap();
    let a = l.anchor("acme", "").unwrap();
    let p = pack(&l, "acme");
    assert_eq!(p.entries.len(), 40);
    assert_eq!(state(&p, &[a]), IntegrityState::VerifiedAgainstCheckpoint);
}
