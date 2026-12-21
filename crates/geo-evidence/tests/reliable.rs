//! M6 (plan 9.3): reliable evidence. Durable appends that retry and record an
//! explicit gap when they cannot write; torn writes repaired and recorded.
//! These are the repository's own tests over a real file-backed ledger.

use geo_contracts::*;
use geo_evidence::export::{self, ExportOptions};
use geo_evidence::{Access, Ledger, NewEntry, RetryPolicy};
use geo_verify::verify_pack;

fn quick(l: Ledger) -> Ledger {
    l.with_retry(RetryPolicy { attempts: 3, first_backoff_ms: 1, max_backoff_ms: 2 })
}

fn ledger(d: &tempfile::TempDir) -> Ledger {
    quick(Ledger::open(d.path()).unwrap())
}

fn fact(n: u32) -> NewEntry {
    NewEntry::new(EvidenceKind::ObservedFact, &format!("act-{n}"), "Note", format!("{{\"n\":{n}}}"))
}

fn tenant_dir(d: &tempfile::TempDir) -> std::path::PathBuf {
    std::fs::read_dir(d.path().join("tenants")).unwrap().next().unwrap().unwrap().path()
}

fn pack(l: &Ledger, tenant: &str) -> EvidencePack {
    export::pack(l, &Access::Operator, tenant, &ExportOptions::default()).unwrap()
}

fn gaps(l: &Ledger, tenant: &str) -> Vec<LedgerEntry> {
    l.scan(tenant).unwrap().entries.into_iter().filter(|e| e.kind == EvidenceKind::Gap).collect()
}

#[test]
fn a_write_that_fails_briefly_is_retried_and_leaves_no_trace() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d);
    l.append("acme", fact(1)).unwrap();
    l.inject_write_failures(2);
    let e = l.append("acme", fact(2)).unwrap();
    assert_eq!(e.seq, 2);
    let scan = l.scan("acme").unwrap();
    assert_eq!(scan.unreadable_lines, 0, "a failed write must not leave half a line behind");
    assert!(gaps(&l, "acme").is_empty());
    assert_eq!(l.owed_gaps(), 0);
    let a = l.anchor("acme", "").unwrap();
    assert_eq!(verify_pack(&pack(&l, "acme"), &[a]).state, IntegrityState::VerifiedAgainstCheckpoint);
}

#[test]
fn an_append_that_keeps_failing_owes_a_gap_that_a_later_process_records() {
    let d = tempfile::tempdir().unwrap();
    {
        let l = ledger(&d);
        l.append("acme", fact(1)).unwrap();
        l.inject_write_failures(3);
        let err = l.append("acme", fact(2).payload(b"{\"amount\":\"60\"}".to_vec())).unwrap_err().to_string();
        assert!(err.contains("after 3 attempts") && err.contains("gap"), "{err}");
        assert_eq!(l.owed_gaps(), 1);
        // The failed entry's payload did not outlive it.
        let left: Vec<_> = std::fs::read_dir(tenant_dir(&d).join("payloads")).unwrap().flatten().collect();
        assert!(left.is_empty(), "{left:?}");
        assert!(tenant_dir(&d).join("pending-gaps.jsonl").exists());
    }
    // A new process (the first one stopped): the journal still says what is owed.
    let l = ledger(&d);
    let e = l.append("acme", fact(3)).unwrap();
    assert_eq!(e.seq, 3, "the gap is entry 2, the new entry 3");
    let g = gaps(&l, "acme");
    assert_eq!(g.len(), 1);
    assert_eq!(g[0].seq, 2);
    assert_eq!(g[0].body_type, "AppendFailed");
    let body: serde_json::Value = serde_json::from_str(&g[0].body).unwrap();
    assert_eq!(body["subject"], "act-2");
    assert_eq!(body["had_payload"], true);
    assert!(!tenant_dir(&d).join("pending-gaps.jsonl").exists(), "settled");
    // Export and the verifier both show it: the record is incomplete, not complete.
    let a = l.anchor("acme", "").unwrap();
    let r = verify_pack(&pack(&l, "acme"), &[a]);
    assert_eq!(r.state, IntegrityState::Incomplete, "{r:?}");
    assert!(r.incomplete.iter().any(|f| f.code == "recorded_gap" && f.seq == Some(2)), "{r:?}");
    // Nothing is owed twice.
    l.append("acme", fact(4)).unwrap();
    assert_eq!(gaps(&l, "acme").len(), 1);
}

#[test]
fn with_no_journal_the_same_process_still_records_the_gap() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d);
    l.append("acme", fact(1)).unwrap();
    // The journal cannot be written either (a directory sits where the file would go).
    std::fs::create_dir(tenant_dir(&d).join("pending-gaps.jsonl")).unwrap();
    l.inject_write_failures(3);
    assert!(l.append("acme", fact(2)).is_err());
    assert_eq!(l.owed_gaps(), 1);
    l.append("acme", fact(3)).unwrap();
    assert_eq!(l.owed_gaps(), 0);
    let g = gaps(&l, "acme");
    assert_eq!((g.len(), g[0].body_type.as_str()), (1, "AppendFailed"));
}

#[test]
fn a_line_torn_by_a_crash_is_cut_and_recorded_instead_of_corrupting_the_next_entry() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d);
    for i in 1..=3 {
        l.append("acme", fact(i)).unwrap();
    }
    let seg = std::fs::read_dir(tenant_dir(&d))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.file_name().unwrap().to_string_lossy().starts_with("seg-"))
        .unwrap();
    // The machine stopped halfway through writing entry 4.
    use std::io::Write;
    std::fs::OpenOptions::new().append(true).open(&seg).unwrap().write_all(b"{\"at_ms\":\"17").unwrap();
    let e = l.append("acme", fact(5)).unwrap();
    assert_eq!(e.seq, 5);
    let scan = l.scan("acme").unwrap();
    assert_eq!(scan.unreadable_lines, 0, "{scan:?}");
    let g = gaps(&l, "acme");
    assert_eq!((g.len(), g[0].seq, g[0].body_type.as_str()), (1, 4, "TornWrite"));
    let a = l.anchor("acme", "").unwrap();
    assert_eq!(verify_pack(&pack(&l, "acme"), &[a]).state, IntegrityState::Incomplete);
}

#[test]
fn a_bad_tenant_is_refused_at_once_and_owes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let l = ledger(&d);
    assert!(l.append("not a tenant!", fact(1)).is_err());
    assert_eq!(l.owed_gaps(), 0);
}

// ------------------------------------------------------------ custody and encryption at rest

use geo_evidence::access::{Action, Role};
use geo_evidence::custody::{self, FileStore, MemoryStore, SecretStore};
use geo_evidence::vault::{Locked, Vault};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const DAY: u64 = 24 * 60 * 60 * 1000;

fn mem_ledger(d: &tempfile::TempDir, store: &MemoryStore) -> Ledger {
    quick(Ledger::open_with_store(d.path(), Arc::new(store.clone())).unwrap())
}

fn with_payload(n: u32, p: &[u8]) -> NewEntry {
    fact(n).payload(p.to_vec())
}

fn payload_file(d: &tempfile::TempDir, seq: u64) -> std::path::PathBuf {
    tenant_dir(d).join("payloads").join(format!("{seq:020}.json"))
}

fn kek_name(store: &MemoryStore) -> String {
    store.names().into_iter().find(|n| n.starts_with("kek-")).expect("a key-encryption key")
}

#[test]
fn payloads_are_encrypted_at_rest_and_bound_to_their_entry() {
    let d = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let l = mem_ledger(&d, &store);
    let secret = br#"{"order":"o-77","email":"ann@shop.example"}"#;
    l.append("acme", with_payload(1, secret)).unwrap();
    l.append("acme", with_payload(2, b"{\"order\":\"o-78\"}")).unwrap();
    let on_disk = std::fs::read_to_string(payload_file(&d, 1)).unwrap();
    assert!(!on_disk.contains("ann@shop.example") && !on_disk.contains(&hex::encode(secret)), "{on_disk}");
    let v: serde_json::Value = serde_json::from_str(&on_disk).unwrap();
    assert_eq!((v["v"].as_u64(), v["alg"].as_str()), (Some(2), Some("xchacha20poly1305")));
    let p = l.payload(&Access::Operator, "acme", 1).unwrap();
    assert!(p.encrypted && p.commitment_ok == Some(true), "{p:?}");
    assert_eq!(p.bytes.as_deref(), Some(&secret[..]));
    // Nothing secret in the custody listing other than keys: no data key is ever stored in the clear.
    for dek in std::fs::read_dir(tenant_dir(&d).join("vault")).unwrap().flatten() {
        let t = std::fs::read_to_string(dek.path()).unwrap();
        assert!(t.contains("\"wrapped\""), "{t}");
    }
    // A payload file moved onto another entry does not open.
    std::fs::copy(payload_file(&d, 1), payload_file(&d, 2)).unwrap();
    let moved = l.payload(&Access::Operator, "acme", 2).unwrap();
    assert_eq!(moved.locked, Some(Locked::DoesNotOpen), "{moved:?}");
    assert!(moved.bytes.is_none());
}

#[test]
fn without_the_key_encryption_key_payloads_stay_locked_until_it_is_restored() {
    let d = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let l = mem_ledger(&d, &store);
    l.append("acme", with_payload(1, b"first")).unwrap();
    let kek = kek_name(&store);
    let saved = store.get(&kek).unwrap().unwrap().bytes().to_vec();
    store.delete(&kek).unwrap();
    let p = l.payload(&Access::Operator, "acme", 1).unwrap();
    assert!(matches!(p.locked, Some(Locked::KeyUnavailable(ref k)) if *k == kek), "{p:?}");
    assert!(p.note.contains("not available on this machine"), "{}", p.note);
    // Recording carries on: a new key protects new payloads.
    l.append("acme", with_payload(2, b"second")).unwrap();
    assert_eq!(l.payload(&Access::Operator, "acme", 2).unwrap().bytes.as_deref(), Some(&b"second"[..]));
    // The old key comes back (from a backup): the old payload opens again.
    store.put(&kek, &saved).unwrap();
    assert_eq!(l.payload(&Access::Operator, "acme", 1).unwrap().bytes.as_deref(), Some(&b"first"[..]));
}

#[test]
fn crypto_shredding_destroys_the_data_keys_so_kept_copies_cannot_be_opened() {
    let d = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let l = mem_ledger(&d, &store);
    l.append("acme", with_payload(1, b"card ending 4242")).unwrap();
    l.append("acme", fact(2)).unwrap();
    l.append("acme", with_payload(3, b"another")).unwrap();
    let backup = std::fs::read(payload_file(&d, 1)).unwrap();
    let t = l.shred_tenant_payloads(&Access::Operator, "acme", "the customer asked for deletion").unwrap().unwrap();
    assert_eq!(t.kind, EvidenceKind::Tombstone);
    assert!(!payload_file(&d, 1).exists() && !payload_file(&d, 3).exists());
    let p = l.payload(&Access::Operator, "acme", 1).unwrap();
    assert!(p.tombstoned && p.bytes.is_none(), "{p:?}");
    // A copy of the file kept somewhere else is useless now.
    std::fs::write(payload_file(&d, 1), backup).unwrap();
    let p = l.payload(&Access::Operator, "acme", 1).unwrap();
    assert_eq!(p.locked, Some(Locked::Shredded), "{p:?}");
    // The record still verifies and says what is unavailable.
    let a = l.anchor("acme", "").unwrap();
    let r = verify_pack(&pack(&l, "acme"), &[a]);
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
    assert_eq!(r.unavailable_payloads, vec![1, 3]);
    let pk = pack(&l, "acme");
    assert_eq!(pk.coverage.unavailable_payloads.len(), 2, "{:?}", pk.coverage);
}

#[test]
fn a_data_key_lost_outside_geometer_is_reported_as_lost_not_deleted() {
    let d = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let l = mem_ledger(&d, &store);
    l.append("acme", with_payload(1, b"x")).unwrap();
    for e in std::fs::read_dir(tenant_dir(&d).join("vault")).unwrap().flatten() {
        std::fs::remove_file(e.path()).unwrap();
    }
    let p = l.payload(&Access::Operator, "acme", 1).unwrap();
    assert_eq!(p.locked, Some(Locked::DataKeyLost));
    assert!(p.note.contains("nothing records why"), "{}", p.note);
    assert!(!p.tombstoned);
}

#[test]
fn payloads_written_before_encryption_stay_readable_and_are_sealed_later() {
    let d = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let l = mem_ledger(&d, &store);
    let e = l.append("acme", with_payload(1, b"legacy bytes")).unwrap();
    // Rewrite the file the way version 1 kept it: in the clear.
    let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(payload_file(&d, 1)).unwrap()).unwrap();
    let digest = e.payload.as_ref().unwrap().digest.as_str().to_string();
    let plain = Vault::new(d.path(), &store).open_payload("acme", &tenant_dir(&d), &doc, &digest, false).unwrap();
    let plain: serde_json::Value = serde_json::from_slice(&plain).unwrap();
    let v1 = serde_json::json!({"v": 1, "seq": 1, "state": "present", "salt": plain["salt"], "data": plain["data"]});
    std::fs::write(payload_file(&d, 1), v1.to_string()).unwrap();
    let p = l.payload(&Access::Operator, "acme", 1).unwrap();
    assert!(!p.encrypted && p.commitment_ok == Some(true));
    assert_eq!(l.seal_legacy_payloads("acme").unwrap(), 1);
    let p = l.payload(&Access::Operator, "acme", 1).unwrap();
    assert!(p.encrypted && p.commitment_ok == Some(true), "{p:?}");
    assert!(!std::fs::read_to_string(payload_file(&d, 1)).unwrap().contains(plain["data"].as_str().unwrap()));
}

#[test]
fn a_redacted_view_is_encrypted_too() {
    let d = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let l = mem_ledger(&d, &store);
    l.append("acme", with_payload(1, b"full")).unwrap();
    l.forget_payload(&Access::Operator, "acme", 1, Some("order o-1, amount hidden"), "minimise").unwrap();
    assert!(!std::fs::read_to_string(payload_file(&d, 1)).unwrap().contains("amount hidden"));
    let p = l.payload(&Access::Operator, "acme", 1).unwrap();
    assert_eq!((p.state, p.view.as_deref()), (PayloadState::Redacted, Some("order o-1, amount hidden")));
}

#[test]
fn signing_seeds_keep_their_old_file_names_and_can_move_to_another_store() {
    let d = tempfile::tempdir().unwrap();
    // The default custody is files, named as before custody existed.
    let l = ledger(&d);
    assert_eq!(l.store().kind(), "file");
    l.append("acme", fact(1)).unwrap();
    let a = l.anchor("acme", "").unwrap();
    let file = d.path().join("keys").join(format!("{}.secret", a.checkpoint.key.as_str().replace(':', "-")));
    assert!(file.exists(), "{file:?}");
    // Move every secret to another store (the Keychain in real use; memory here).
    let target = MemoryStore::new();
    let names = l.keys().secret_names().unwrap();
    let moved = custody::migrate(&FileStore::new(&d.path().join("keys")), &target, &names).unwrap();
    assert_eq!(moved, names.len());
    assert!(!file.exists(), "the original is removed once the copy reads back");
    let l2 = quick(Ledger::open_with_store(d.path(), Arc::new(target.clone())).unwrap());
    l2.append("acme", fact(2)).unwrap();
    let a2 = l2.anchor("acme", "").unwrap();
    assert_eq!(a2.checkpoint.key, a.checkpoint.key, "the same key signs from its new store");
    assert_eq!(verify_pack(&pack(&l2, "acme"), &[a, a2]).state, IntegrityState::VerifiedAgainstCheckpoint);
}

#[test]
fn the_rotation_schedule_says_when_the_signing_key_is_due() {
    let d = tempfile::tempdir().unwrap();
    let now = Arc::new(AtomicU64::new(1_000 * DAY));
    let c = now.clone();
    let l = ledger(&d).with_clock(Arc::new(move || c.load(Ordering::SeqCst)));
    l.append("acme", fact(1)).unwrap();
    let a = l.anchor("acme", "").unwrap();
    now.fetch_add(10 * DAY, Ordering::SeqCst);
    assert!(l.keys().rotation_due(90 * DAY).unwrap().is_none());
    now.fetch_add(81 * DAY, Ordering::SeqCst);
    let (due, age) = l.keys().rotation_due(90 * DAY).unwrap().unwrap();
    assert_eq!((due, age / DAY), (a.checkpoint.key.clone(), 91));
}

// ------------------------------------------------------------ authenticated access

#[test]
fn an_export_only_reader_exports_its_tenants_and_nothing_else() {
    let d = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let l = mem_ledger(&d, &store);
    l.append("acme", with_payload(1, b"secret args")).unwrap();
    l.append("beta", fact(1)).unwrap();
    let (p, token) =
        l.add_credential(&Access::Operator, Role::ExportReader, &["acme".into()], "auditor", None).unwrap();
    assert_eq!(p.role, Role::ExportReader);
    assert!(!std::fs::read_to_string(d.path().join("access/principals.json")).unwrap().contains(&token));
    let reader = l.authenticate(&token).unwrap();
    // Allowed: export of its tenant.
    let pk = export::pack(&l, &reader, "acme", &ExportOptions::default()).unwrap();
    assert_eq!(pk.entries.len(), 1);
    // Refused: another tenant, payloads, deletion, publication, keys, access.
    let denied = |r: geo_evidence::Result<()>| matches!(r, Err(geo_evidence::EvidenceError::Denied(_)));
    assert!(export::pack(&l, &reader, "beta", &ExportOptions::default()).is_err());
    assert!(matches!(l.payload(&reader, "acme", 1), Err(geo_evidence::EvidenceError::Denied(_))));
    assert!(l.forget_payload(&reader, "acme", 1, None, "x").is_err());
    assert!(l.shred_tenant_payloads(&reader, "acme", "x").is_err());
    assert!(denied(reader.allow(Action::Publish, "acme")));
    assert!(denied(reader.allow(Action::ManageKeys, "acme")));
    assert!(l.add_credential(&reader, Role::ExportReader, &["acme".into()], "x", None).is_err());
    assert!(l.credentials(&reader).is_err());
    // The payload is still there for the operator.
    assert!(l.payload(&Access::Operator, "acme", 1).unwrap().bytes.is_some());
}

#[test]
fn wrong_revoked_and_expired_credentials_are_refused() {
    let d = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let now = Arc::new(AtomicU64::new(5_000 * DAY));
    let c = now.clone();
    let l = mem_ledger(&d, &store).with_clock(Arc::new(move || c.load(Ordering::SeqCst)));
    l.append("acme", fact(1)).unwrap();
    let (p, token) =
        l.add_credential(&Access::Operator, Role::ExportReader, &["acme".into()], "", Some(5_000 * DAY + DAY)).unwrap();
    assert!(l.authenticate(&token).is_ok());
    // A changed secret, a made-up id and garbage get the same answer.
    let wrong = format!("{}0", &token[..token.len() - 1]);
    let wrong = if wrong == token { format!("{}1", &token[..token.len() - 1]) } else { wrong };
    for t in [wrong.as_str(), "geo-ev-pnobody.abc", "hello", ""] {
        let e = l.authenticate(t).unwrap_err().to_string();
        assert!(e.contains("not a valid evidence credential"), "{t}: {e}");
    }
    now.fetch_add(2 * DAY, Ordering::SeqCst);
    assert!(l.authenticate(&token).unwrap_err().to_string().contains("expired"));
    let (p2, t2) = l.add_credential(&Access::Operator, Role::ExportReader, &["acme".into()], "", None).unwrap();
    l.revoke_credential(&Access::Operator, &p2.id).unwrap();
    assert!(l.authenticate(&t2).unwrap_err().to_string().contains("revoked"));
    assert!(l.credentials(&Access::Operator).unwrap().iter().any(|x| x.id == p.id));
    // A reader without a tenant is refused at creation.
    assert!(l.add_credential(&Access::Operator, Role::ExportReader, &[], "", None).is_err());
}

#[test]
fn the_operator_token_is_kept_in_custody_and_opens_everything() {
    let d = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let l = mem_ledger(&d, &store);
    l.append("acme", with_payload(1, b"p")).unwrap();
    let t = l.operator_token(&Access::Operator).unwrap();
    assert_eq!(t, l.operator_token(&Access::Operator).unwrap(), "made once");
    assert!(store.names().iter().any(|n| n == "access-operator"));
    let op = l.authenticate(&t).unwrap();
    assert!(l.payload(&op, "acme", 1).unwrap().bytes.is_some());
    assert!(op.allow(Action::Publish, "any-tenant").is_ok());
}

// ------------------------------------------------------------ retention and archival

fn clocked(d: &tempfile::TempDir, store: &MemoryStore, now: &Arc<AtomicU64>) -> Ledger {
    let c = now.clone();
    mem_ledger(d, store).with_clock(Arc::new(move || c.load(Ordering::SeqCst)))
}

fn set_policy(l: &mut Ledger, f: impl FnOnce(&mut geo_evidence::Policy)) {
    let mut p = l.policy().clone();
    f(&mut p);
    l.set_policy(p).unwrap();
}

#[test]
fn payloads_past_their_age_are_removed_with_a_tombstone_and_their_keys_destroyed() {
    let d = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let now = Arc::new(AtomicU64::new(2_000 * DAY));
    let mut l = clocked(&d, &store, &now);
    set_policy(&mut l, |p| p.payload_max_age_days = Some(30));
    l.append("acme", with_payload(1, b"old call").at(2_000 * DAY)).unwrap();
    now.fetch_add(40 * DAY, Ordering::SeqCst);
    l.append("acme", with_payload(2, b"new call").at(2_040 * DAY)).unwrap();
    let old_backup = std::fs::read(payload_file(&d, 1)).unwrap();
    let m = l.maintain("acme").unwrap();
    assert_eq!(m.payloads_removed, vec![1], "{m:?}");
    assert_eq!(m.keys_destroyed.len(), 1, "the old data key had nothing else under it: {m:?}");
    let p1 = l.payload(&Access::Operator, "acme", 1).unwrap();
    assert!(p1.tombstoned && p1.bytes.is_none(), "{p1:?}");
    std::fs::write(payload_file(&d, 1), old_backup).unwrap();
    assert_eq!(l.payload(&Access::Operator, "acme", 1).unwrap().locked, Some(Locked::Shredded));
    assert_eq!(l.payload(&Access::Operator, "acme", 2).unwrap().bytes.as_deref(), Some(&b"new call"[..]));
    let t: Vec<_> =
        l.scan("acme").unwrap().entries.into_iter().filter(|e| e.body_type == "PayloadsRetention").collect();
    assert_eq!(t.len(), 1);
    assert!(t[0].body.contains("older than 30 days"), "{}", t[0].body);
    let a = l.anchor("acme", "").unwrap();
    assert_eq!(verify_pack(&pack(&l, "acme"), &[a]).unavailable_payloads, vec![1]);
}

#[test]
fn the_oldest_payloads_go_first_when_a_size_limit_is_passed() {
    let d = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let now = Arc::new(AtomicU64::new(3_000 * DAY));
    let mut l = clocked(&d, &store, &now);
    for i in 1..=4 {
        l.append("acme", with_payload(i, &[b'x'; 200])).unwrap();
    }
    let one = std::fs::metadata(payload_file(&d, 1)).unwrap().len();
    set_policy(&mut l, |p| p.payload_max_bytes = Some(one * 2 + 10));
    let m = l.maintain("acme").unwrap();
    assert_eq!(m.payloads_removed, vec![1, 2], "{m:?}");
    assert!(l.payload(&Access::Operator, "acme", 3).unwrap().bytes.is_some());
}

#[test]
fn old_segments_are_archived_and_stay_part_of_the_record() {
    let d = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let now = Arc::new(AtomicU64::new(4_000 * DAY));
    let mut l = clocked(&d, &store, &now).with_segment_size(3);
    set_policy(&mut l, |p| p.keep_active_segments = Some(2));
    for i in 1..=12 {
        l.append("acme", fact(i)).unwrap();
    }
    let a = l.anchor("acme", "").unwrap();
    let m = l.maintain("acme").unwrap();
    assert_eq!(m.archived, vec![(1, 3), (4, 6)], "{m:?}");
    let arch = tenant_dir(&d).join("archive");
    assert!(arch.join("manifest.jsonl").exists());
    let r = verify_pack(&pack(&l, "acme"), std::slice::from_ref(&a));
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "archived entries are still checked: {r:?}");
    assert_eq!(r.verified, Some((1, 12)));
    assert!(l.scan("acme").unwrap().entries.iter().any(|e| e.body_type == "SegmentArchived"));
    // An edit inside the archive is still caught.
    // Pick the archived segment that holds entry n=2 (directory order differs between filesystems).
    let seg = std::fs::read_dir(&arch)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.to_string_lossy().contains("seg-")
                && std::fs::read_to_string(p).is_ok_and(|t| t.contains("{\\\"n\\\":2}"))
        })
        .expect("an archived segment holds entry n=2");
    let before = std::fs::read_to_string(&seg).unwrap();
    let t = before.replacen("{\\\"n\\\":2}", "{\\\"n\\\":9}", 1);
    assert_ne!(t, before, "the edit must change the archived segment");
    std::fs::write(&seg, t).unwrap();
    assert_eq!(verify_pack(&pack(&l, "acme"), &[a]).state, IntegrityState::Invalid);
}

#[test]
fn archived_history_past_its_age_is_removed_and_the_removal_is_visible() {
    let d = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let now = Arc::new(AtomicU64::new(5_000 * DAY));
    let mut l = clocked(&d, &store, &now).with_segment_size(3);
    set_policy(&mut l, |p| {
        p.keep_active_segments = Some(1);
        p.archived_max_age_days = Some(365);
    });
    for i in 1..=6 {
        l.append("acme", fact(i).at(5_000 * DAY)).unwrap();
    }
    let old_anchor = l.anchor("acme", "").unwrap();
    now.fetch_add(400 * DAY, Ordering::SeqCst);
    for i in 7..=9 {
        l.append("acme", fact(i)).unwrap();
    }
    let m = l.maintain("acme").unwrap();
    assert!(!m.removed.is_empty(), "{m:?}");
    assert_eq!(m.removed[0], (1, 3));
    let scan = l.scan("acme").unwrap();
    assert!(scan.gaps.iter().any(|g| g.kind == "retention" && g.from_seq == 1), "{:?}", scan.gaps);
    assert!(
        !scan.gaps.iter().any(|g| g.kind == "missing_segment"),
        "a removal is not reported as a loss: {:?}",
        scan.gaps
    );
    assert!(scan.entries.iter().any(|e| e.body_type == "RetentionRemoved"));
    let p = pack(&l, "acme");
    let first_removed_to = m.removed.iter().map(|r| r.1).max().unwrap();
    assert_eq!(p.from_seq, first_removed_to + 1);
    assert!(p.base_prev.is_some(), "the pack links to the removed range by its recorded hash");
    let new_anchor = l.anchor("acme", "").unwrap();
    let r = verify_pack(&p, &[new_anchor]);
    assert_eq!(r.state, IntegrityState::Incomplete, "{r:?}");
    assert!(r.incomplete.iter().any(|f| f.code == "retention_removed"), "{r:?}");
    assert!(r.verified.is_some(), "what remains is still tied to the anchor: {r:?}");
    // The anchor saved before the removal covers nothing that is left.
    let r = verify_pack(&pack(&l, "acme"), &[old_anchor]);
    assert_ne!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
}

#[test]
fn the_signing_key_is_rotated_on_schedule_by_upkeep_and_old_anchors_stay_valid() {
    let d = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let now = Arc::new(AtomicU64::new(6_000 * DAY));
    let l = clocked(&d, &store, &now);
    l.append("acme", fact(1)).unwrap();
    let a = l.anchor("acme", "").unwrap();
    now.fetch_add(100 * DAY, Ordering::SeqCst);
    let m = l.maintain("acme").unwrap();
    let new = m.rotated.clone().expect("rotated");
    assert_ne!(new, a.checkpoint.key.as_str());
    l.append("acme", fact(2)).unwrap();
    let a2 = l.anchor("acme", "").unwrap();
    assert_eq!(a2.checkpoint.key.as_str(), new);
    assert_eq!(verify_pack(&pack(&l, "acme"), &[a, a2]).state, IntegrityState::VerifiedAgainstCheckpoint);
    // Upkeep after an append runs at most hourly and never fails the append.
    assert!(l.last_maintained("acme").is_some());
}

// ------------------------------------------------------------ copies kept in a second location

#[test]
fn a_second_location_inside_the_record_or_the_home_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut l = ledger(&d);
    let inside = d.path().join("copies");
    let e = l.set_anchor_dir(&Access::Operator, Some(&inside), &[]).unwrap_err().to_string();
    assert!(e.contains("protects nothing"), "{e}");
    let e = l.set_anchor_dir(&Access::Operator, Some(&home.path().join("x")), &[home.path()]).unwrap_err().to_string();
    assert!(e.contains("protects nothing"), "{e}");
    // A reader may not choose where copies are published.
    let (_, t) = l.add_credential(&Access::Operator, Role::ExportReader, &["acme".into()], "", None).unwrap();
    let reader = l.authenticate(&t).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    assert!(l.set_anchor_dir(&reader, Some(elsewhere.path()), &[]).is_err());
    assert!(l.set_anchor_dir(&Access::Operator, Some(elsewhere.path()), &[]).is_ok());
}

#[test]
fn every_checkpoint_is_copied_to_the_second_location_and_staleness_is_reported() {
    let d = tempfile::tempdir().unwrap();
    let away = tempfile::tempdir().unwrap();
    let store = MemoryStore::new();
    let now = Arc::new(AtomicU64::new(7_000 * DAY));
    let mut l = clocked(&d, &store, &now).with_checkpoint_every(4);
    let k = l.kept_copies("acme").unwrap();
    assert!(!k.configured && k.plain().contains("No second place"));
    l.set_anchor_dir(&Access::Operator, Some(away.path()), &[]).unwrap();
    for i in 1..=8 {
        l.append("acme", fact(i)).unwrap();
    }
    let k = l.kept_copies("acme").unwrap();
    assert_eq!(k.anchors.iter().map(|a| a.checkpoint.seq).collect::<Vec<_>>(), vec![4, 8]);
    assert!(!k.stale && k.truncated.is_none(), "{k:?}");
    let td = away.path().join(l.id()).join("acme");
    assert!(td.join("latest.json").exists() && td.join(format!("anchor-{:020}.json", 8)).exists());
    // The kept copies verify the record.
    let r = verify_pack(&pack(&l, "acme"), &k.anchors);
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
    // A week later, with newer entries not yet covered, the copy is out of date.
    now.fetch_add(8 * DAY, Ordering::SeqCst);
    l.append("acme", fact(9)).unwrap();
    let k = l.kept_copies("acme").unwrap();
    assert!(k.stale && k.behind == 1, "{k:?}");
    assert!(k.plain().contains("out of date"), "{}", k.plain());
}

#[test]
fn a_cut_record_is_found_against_the_copies_kept_elsewhere() {
    let d = tempfile::tempdir().unwrap();
    let away = tempfile::tempdir().unwrap();
    let mut l = ledger(&d).with_checkpoint_every(3).with_segment_size(3);
    l.set_anchor_dir(&Access::Operator, Some(away.path()), &[]).unwrap();
    for i in 1..=9 {
        l.append("acme", fact(i)).unwrap();
    }
    // Someone who controls this computer removes the last segment and the checkpoints beside the ledger.
    let mut segs: Vec<_> = std::fs::read_dir(tenant_dir(&d))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("seg-"))
        .collect();
    segs.sort();
    std::fs::remove_file(segs.last().unwrap()).unwrap();
    std::fs::remove_file(tenant_dir(&d).join("checkpoints.jsonl")).unwrap();
    assert!(l.scan("acme").unwrap().gaps.is_empty(), "nothing on this computer shows the cut");
    let k = l.kept_copies("acme").unwrap();
    assert_eq!(k.truncated, Some((6, 9)), "{k:?}");
    assert!(k.plain().contains("cut short"), "{}", k.plain());
    let r = verify_pack(&pack(&l, "acme"), &k.anchors);
    assert_eq!(r.state, IntegrityState::Invalid);
    assert!(r.invalid.iter().any(|f| f.code == "truncated"), "{r:?}");
}

#[test]
fn a_copy_that_cannot_be_written_never_stops_recording_and_is_reported() {
    let d = tempfile::tempdir().unwrap();
    let away = tempfile::tempdir().unwrap();
    let mut l = ledger(&d).with_checkpoint_every(2);
    let target = away.path().join("usb");
    l.set_anchor_dir(&Access::Operator, Some(&target), &[]).unwrap();
    // The drive went away and something else now sits at its path.
    std::fs::remove_dir_all(&target).unwrap();
    std::fs::write(&target, b"not a folder").unwrap();
    for i in 1..=4 {
        l.append("acme", fact(i)).unwrap();
    }
    let k = l.kept_copies("acme").unwrap();
    assert!(k.last_failure.is_some() && k.anchors.is_empty(), "{k:?}");
    assert!(k.plain().contains("could not be written"), "{}", k.plain());
}
