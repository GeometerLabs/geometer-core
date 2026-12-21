//! C4 (plan 10.4): signature suites and profiles for Geometer evidence.
//! Old bytes first: a classical pack and its anchors written before the
//! suites existed (committed fixtures) must verify unchanged.

use geo_contracts::*;
use geo_evidence::export::{self, ExportOptions};
use geo_evidence::{Access, Ledger, NewEntry};
use geo_verify::verify_pack;
use std::path::PathBuf;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/classical-v1")
}

fn fact(n: u32) -> NewEntry {
    NewEntry::new(EvidenceKind::ObservedFact, &format!("act-{n}"), "Note", format!("{{\"n\":{n}}}"))
}

/// Writes the classical fixtures (run once, before the suites existed, with
/// `GEO_WRITE_CLASSICAL_FIXTURES=1`): a ledger with a rotation, a retired key's
/// revocation and a deleted payload, its pack, an anchor saved before the
/// rotation and one saved at the end.
#[test]
#[ignore]
fn write_classical_fixtures() {
    if std::env::var("GEO_WRITE_CLASSICAL_FIXTURES").is_err() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let l = Ledger::open(d.path()).unwrap();
    for i in 1..=4 {
        l.append("acme", fact(i)).unwrap();
    }
    l.append("acme", fact(5).payload(b"{\"order\":\"o-1\"}".to_vec())).unwrap();
    let before = l.anchor("acme", "saved before the rotation").unwrap();
    let old = before.checkpoint.key.clone();
    l.keys().rotate("rotated").unwrap();
    l.keys().revoke(old.as_str(), false, "retired").unwrap();
    l.forget_payload(&Access::Operator, "acme", 5, None, "deleted on request").unwrap();
    for i in 6..=8 {
        l.append("acme", fact(i)).unwrap();
    }
    let after = l.anchor("acme", "saved at the end").unwrap();
    let pack = export::pack(&l, &Access::Operator, "acme", &ExportOptions::default()).unwrap();
    std::fs::create_dir_all(fixtures()).unwrap();
    std::fs::write(fixtures().join("pack.json"), pack.encode()).unwrap();
    std::fs::write(fixtures().join("anchor-before-rotation.json"), before.encode()).unwrap();
    std::fs::write(fixtures().join("anchor-end.json"), after.encode()).unwrap();
}

#[test]
fn classical_packs_written_before_the_suites_still_verify_byte_for_byte() {
    let pack_bytes = std::fs::read(fixtures().join("pack.json")).unwrap();
    let before = std::fs::read(fixtures().join("anchor-before-rotation.json")).unwrap();
    let end = std::fs::read(fixtures().join("anchor-end.json")).unwrap();
    // The bytes decode and re-encode to exactly what was written.
    let pack = EvidencePack::decode(&pack_bytes).unwrap();
    assert_eq!(pack.encode(), pack_bytes, "the old pack's canonical bytes are unchanged");
    assert_eq!(Anchor::decode(&end).unwrap().encode(), end);
    for a in [&before, &end] {
        let r = geo_verify::verify_bytes(&pack_bytes, std::slice::from_ref(a)).unwrap();
        assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
    }
    let r = geo_verify::verify_bytes(&pack_bytes, &[before.clone(), end.clone()]).unwrap();
    assert_eq!(r.verified, Some((1, pack.entries.len() as u64)));
    assert_eq!(r.unavailable_payloads, vec![5]);
    // And a single changed byte still fails.
    let mut p = pack.clone();
    p.entries[2].body = "{\"n\":9}".into();
    assert_eq!(verify_pack(&p, &[Anchor::decode(&end).unwrap()]).state, IntegrityState::Invalid);
}

// ------------------------------------------------------------ suites, profiles and attacks

use geo_evidence::custody::{MemoryStore, SecretStore};
use geo_evidence::keys::Keys;
use geo_evidence::suite::SuiteSecret;
use geo_verify::suite::{self as vs, ED25519, HYBRID, ML_DSA_65, Policy};
use geo_verify::{check_key_log, key_event_hash, key_event_message, verify_pack_with};
use std::sync::Arc;

fn mem(d: &tempfile::TempDir) -> (Ledger, MemoryStore) {
    let store = MemoryStore::new();
    (Ledger::open_with_store(d.path(), Arc::new(store.clone())).unwrap(), store)
}

fn pack_of(l: &Ledger) -> EvidencePack {
    export::pack(l, &Access::Operator, "acme", &ExportOptions::default()).unwrap()
}

fn codes(r: &geo_verify::Report) -> Vec<String> {
    r.invalid.iter().map(|f| f.code.clone()).collect()
}

/// A classical ledger with five entries and an anchor, then switched to hybrid with five more.
fn switched(d: &tempfile::TempDir) -> (Ledger, MemoryStore, Anchor, Anchor) {
    let (l, store) = mem(d);
    for i in 1..=5 {
        l.append("acme", fact(i)).unwrap();
    }
    let classical = l.anchor("acme", "classical").unwrap();
    assert_eq!(l.set_profile(&Access::Operator, "hybrid").unwrap(), HYBRID);
    for i in 6..=10 {
        l.append("acme", fact(i)).unwrap();
    }
    let hybrid = l.anchor("acme", "hybrid").unwrap();
    (l, store, classical, hybrid)
}

#[test]
fn acvp_ml_dsa_65_key_generation_vectors_through_the_signing_side() {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../geo-verify/tests/fixtures/acvp/ml-dsa-65.json");
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap();
    let cases = v["keyGen"].as_array().unwrap();
    assert_eq!(cases.len(), 3);
    for c in cases {
        let seed = hex::decode(c["seed"].as_str().unwrap()).unwrap();
        let sk = SuiteSecret::from_seed(ML_DSA_65, &seed).unwrap();
        assert_eq!(hex::encode_upper(sk.public_key()), c["pk"].as_str().unwrap(), "tcId {}", c["tcId"]);
        // And what it signs verifies under the suite, with a fresh random signature each time.
        let s1 = sk.sign(b"geo").unwrap();
        let s2 = sk.sign(b"geo").unwrap();
        assert_ne!(s1, s2, "hedged signing");
        assert_eq!(vs::verify(ML_DSA_65, &sk.public_key(), b"geo", &s1), vs::SigCheck::Valid);
        assert_ne!(vs::verify(ML_DSA_65, &sk.public_key(), b"geX", &s1), vs::SigCheck::Valid);
    }
}

#[test]
fn a_ledger_that_never_opts_in_writes_exactly_the_old_format() {
    let d = tempfile::tempdir().unwrap();
    let (l, _) = mem(&d);
    for i in 1..=3 {
        l.append("acme", fact(i)).unwrap();
    }
    l.keys().rotate("r").unwrap();
    let a = l.anchor("acme", "").unwrap();
    for e in l.keys().events().unwrap() {
        let t = String::from_utf8(e.encode()).unwrap();
        assert!(!t.contains("\"suite\"") && !t.contains("\"profile\""), "{t}");
    }
    let t = String::from_utf8(a.encode()).unwrap();
    assert!(!t.contains("\"sigs\"") && !t.contains("\"profile\"") && !t.contains("\"keys\""), "{t}");
    assert_eq!(a.checkpoint.v, 1);
}

#[test]
fn a_ledger_switched_to_hybrid_signs_with_both_and_old_anchors_stay_valid() {
    let d = tempfile::tempdir().unwrap();
    let (l, _, classical, hybrid) = switched(&d);
    assert_eq!(l.keys().profile().unwrap(), HYBRID);
    let c = &hybrid.checkpoint;
    assert_eq!((c.v, c.profile.as_ref().map(|p| p.as_str())), (2, Some(HYBRID)));
    let sigs = c.sigs.as_ref().unwrap();
    assert_eq!(sigs.iter().map(|s| s.suite.as_str()).collect::<Vec<_>>(), vec![ED25519, ML_DSA_65]);
    assert_eq!(sigs[1].signature.0.len(), 3309);
    assert_eq!(hybrid.keys.as_ref().unwrap().len(), 2);
    let p = pack_of(&l);
    let r = verify_pack(&p, &[classical.clone(), hybrid.clone()]);
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
    assert_eq!(r.verified, Some((1, 10)));
    assert!(r.notes.iter().any(|n| n.code == "signature_profile"), "{r:?}");
    // The old classical anchor alone still verifies the prefix it covers.
    let r = verify_pack(&p, std::slice::from_ref(&classical));
    assert_eq!((r.state, r.verified), (IntegrityState::VerifiedAgainstCheckpoint, Some((1, 5))));
    // A verifier that requires hybrid trusts the hybrid anchor and not the classical one.
    let hp = Policy::profile("hybrid").unwrap();
    let r = verify_pack_with(&p, std::slice::from_ref(&classical), &hp);
    assert_eq!(r.state, IntegrityState::Unverifiable, "{r:?}");
    assert!(r.notes.iter().any(|n| n.code == "profile_below_policy"), "{r:?}");
    let r = verify_pack_with(&p, &[classical, hybrid], &hp);
    assert_eq!(r.verified, Some((1, 10)), "{r:?}");
}

#[test]
fn a_hybrid_checkpoint_never_passes_with_one_signature_or_another_label() {
    let d = tempfile::tempdir().unwrap();
    let (l, _, _, hybrid) = switched(&d);
    let p = pack_of(&l);
    let check = |a: Anchor| verify_pack(&p, &[a]);
    // Strip the ML-DSA signature (keep the ed25519 one).
    let mut a = hybrid.clone();
    a.checkpoint.sigs.as_mut().unwrap().retain(|s| s.suite.as_str() == ED25519);
    let r = check(a);
    assert_eq!(r.state, IntegrityState::Invalid);
    assert!(codes(&r).contains(&"missing_signature".to_string()), "{r:?}");
    // Strip the ed25519 one instead.
    let mut a = hybrid.clone();
    a.checkpoint.sigs.as_mut().unwrap().retain(|s| s.suite.as_str() == ML_DSA_65);
    assert!(codes(&check(a)).contains(&"missing_signature".to_string()));
    // Relabel it pq-only (the profile is inside what was signed, and the key log requires hybrid).
    let mut a = hybrid.clone();
    a.checkpoint.profile = Some(Id::new(vs::PQ).unwrap());
    a.checkpoint.sigs.as_mut().unwrap().retain(|s| s.suite.as_str() == ML_DSA_65);
    let r = check(a);
    assert_eq!(r.state, IntegrityState::Invalid, "{r:?}");
    // Turn it into a classical checkpoint with the ed25519 signature: a downgrade.
    let mut a = hybrid.clone();
    let ed = a.checkpoint.sigs.as_ref().unwrap()[0].clone();
    a.checkpoint.v = 1;
    a.checkpoint.profile = None;
    a.checkpoint.sigs = None;
    a.checkpoint.key = ed.key.clone();
    a.checkpoint.sig = hex::encode(&ed.signature.0);
    a.keys = None;
    a.public_key = l.keys().public_key(ed.key.as_str()).unwrap();
    let r = check(a);
    assert_eq!(r.state, IntegrityState::Invalid);
    assert!(codes(&r).iter().any(|c| c == "downgrade" || c == "signature"), "{r:?}");
    // The same stripping inside the pack's own checkpoints is caught too.
    let mut p2 = p.clone();
    for c in p2.checkpoints.iter_mut().filter(|c| c.profile.is_some()) {
        c.sigs.as_mut().unwrap().truncate(1);
    }
    assert!(codes(&verify_pack(&p2, &[])).contains(&"missing_signature".to_string()));
}

#[test]
fn mixed_suites_wrong_keys_and_malformed_signatures_are_invalid() {
    let d = tempfile::tempdir().unwrap();
    let (l, _, _, hybrid) = switched(&d);
    let p = pack_of(&l);
    let check = |a: Anchor| verify_pack(&p, &[a]);
    // The ML-DSA entry labelled as ed25519.
    let mut a = hybrid.clone();
    a.checkpoint.sigs.as_mut().unwrap()[1].suite = Id::new(ED25519).unwrap();
    assert!(codes(&check(a)).contains(&"suite_mismatch".to_string()));
    // The right suite with the wrong algorithm name.
    let mut a = hybrid.clone();
    a.checkpoint.sigs.as_mut().unwrap()[1].algorithm = Id::new("ml-dsa-44").unwrap();
    assert!(codes(&check(a)).contains(&"algorithm_mismatch".to_string()));
    // A truncated and a flipped ML-DSA signature.
    let mut a = hybrid.clone();
    a.checkpoint.sigs.as_mut().unwrap()[1].signature.0.pop();
    assert!(codes(&check(a)).contains(&"signature".to_string()));
    let mut a = hybrid.clone();
    a.checkpoint.sigs.as_mut().unwrap()[1].signature.0[100] ^= 1;
    assert!(codes(&check(a)).contains(&"signature".to_string()));
    // A signature by another ledger's ML-DSA key over the same checkpoint.
    let d2 = tempfile::tempdir().unwrap();
    let (other, _, _, _) = switched(&d2);
    let foreign = other
        .keys()
        .sign_suites(&[ML_DSA_65], |s, _, k| {
            vs::signature_input(vs::CHECKPOINT_V2, &vs::checkpoint_digest(&hybrid.checkpoint), HYBRID, s, k)
        })
        .unwrap();
    let mut a = hybrid.clone();
    a.checkpoint.sigs.as_mut().unwrap()[1] = foreign[0].clone();
    assert!(codes(&check(a)).iter().any(|c| c == "key" || c == "wrong_key"));
    // The anchor's own copy of a key that differs from the key log's.
    let mut a = hybrid.clone();
    a.keys.as_mut().unwrap()[1].public_key = other.keys().public_key(foreign[0].key.as_str()).unwrap();
    assert!(codes(&check(a)).contains(&"wrong_key".to_string()));
    // A version 2 anchor without the key log head.
    let mut a = hybrid.clone();
    a.key_log_head = None;
    assert!(codes(&check(a)).contains(&"key_log".to_string()));
}

#[test]
fn moving_the_key_log_back_to_classical_with_only_the_classical_key_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let (l, store, _, _) = switched(&d);
    let mut events = l.keys().events().unwrap();
    let ed = l.keys().list().unwrap().into_iter().find(|k| k.current && k.suite == ED25519).unwrap();
    let seed = store.get(&Keys::secret_name(&ed.id)).unwrap().unwrap();
    let sk = ed25519_dalek::SigningKey::from_bytes(&seed.bytes().try_into().unwrap());
    let last = events.last().unwrap().clone();
    let mut e = KeyEvent {
        v: 1,
        seq: last.seq + 1,
        prev: Some(last.hash.clone()),
        kind: KeyEventKind::Profile,
        key: Id::new(&ed.id).unwrap(),
        public_key: None,
        target: None,
        compromised: false,
        at_ms: 1,
        note: "back to classical".into(),
        sigs: vec![],
        hash: Digest::of(b""),
        suite: None,
        profile: Some(Id::new(vs::CLASSICAL).unwrap()),
    };
    e.hash = key_event_hash(&e);
    use ed25519_dalek::Signer;
    e.sigs = vec![KeySig { key: e.key.clone(), sig: hex::encode(sk.sign(&key_event_message(&e)).to_bytes()) }];
    events.push(e);
    let log = check_key_log(&events);
    assert!(
        log.problems.iter().any(|p| p.detail.contains("profile change must be signed under the profile in force")),
        "{:?}",
        log.problems
    );
    // Through the library the same change is signed under both profiles and allowed.
    assert_eq!(l.set_profile(&Access::Operator, "classical").unwrap(), vs::CLASSICAL);
    assert!(check_key_log(&l.keys().events().unwrap()).problems.is_empty());
}

#[test]
fn an_unsupported_suite_or_profile_is_unknown_not_invalid() {
    let d = tempfile::tempdir().unwrap();
    let (l, _, _, hybrid) = switched(&d);
    let p = pack_of(&l);
    // The key log grows a key of a suite this verifier does not know (a future suite).
    let mut p2 = p.clone();
    let last = p2.key_log.last().unwrap().clone();
    let mut e = last.clone();
    e.seq = last.seq + 1;
    e.prev = Some(last.hash.clone());
    e.kind = KeyEventKind::Rotate;
    e.key = Id::new("key:future").unwrap();
    e.public_key = Some("00".into());
    e.suite = Some(Id::new("geo-falcon-512/1").unwrap());
    e.profile = None;
    e.sigs = vec![];
    e.hash = key_event_hash(&e);
    p2.key_log.push(e);
    let log = check_key_log(&p2.key_log);
    assert_eq!(log.unsupported_from, Some(last.seq + 1));
    assert!(log.problems.is_empty());
    // Checkpoints signed before it still verify.
    assert_eq!(verify_pack(&p2, std::slice::from_ref(&hybrid)).state, IntegrityState::VerifiedAgainstCheckpoint);
    // A checkpoint that claims a profile this verifier does not know cannot be checked: unknown, not invalid.
    let mut a = hybrid.clone();
    a.checkpoint.profile = Some(Id::new("geo-profile/future/1").unwrap());
    let r = verify_pack(&p, &[a]);
    assert_eq!(r.state, IntegrityState::Unverifiable, "{r:?}");
    assert!(r.notes.iter().any(|n| n.code == "unsupported_profile"), "{r:?}");
}

#[test]
fn rotation_revocation_compromise_and_recovery_work_under_the_hybrid_profile() {
    let d = tempfile::tempdir().unwrap();
    let (l, _, classical, hybrid) = switched(&d);
    let old_ed = hybrid.checkpoint.sigs.as_ref().unwrap()[0].key.clone();
    let old_ml = hybrid.checkpoint.sigs.as_ref().unwrap()[1].key.clone();
    // Rotate both suites; each rotation is signed under the hybrid profile.
    l.keys().rotate("ed25519 rotation").unwrap();
    let new_ml = l.keys().rotate_suite(ML_DSA_65, "ML-DSA rotation").unwrap();
    assert_ne!(new_ml, old_ml);
    l.keys().revoke(old_ed.as_str(), false, "retired").unwrap();
    // The ML-DSA key is reported compromised: what it signed is distrusted unless an anchor pins it.
    l.keys().revoke(old_ml.as_str(), true, "leaked").unwrap();
    assert!(check_key_log(&l.keys().events().unwrap()).problems.is_empty());
    l.append("acme", fact(11)).unwrap();
    let later = l.anchor("acme", "after rotations").unwrap();
    assert_eq!(later.checkpoint.sigs.as_ref().unwrap()[1].key, new_ml);
    let p = pack_of(&l);
    let r = verify_pack(&p, &[classical.clone(), hybrid.clone(), later.clone()]);
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
    assert!(
        r.notes.iter().any(|n| n.code == "compromised_key"),
        "the pinned anchor's key was later compromised: {r:?}"
    );
    // The pack's own checkpoints signed by the compromised key, with no anchor pinning them, are not trusted.
    let r = verify_pack(&p, std::slice::from_ref(&later));
    assert!(r.notes.iter().any(|n| n.code == "compromised_key"), "{r:?}");
    // Lost ML-DSA key: recovery makes a key nothing vouches for, and the verifier says so.
    l.keys().recover_suite(ML_DSA_65, "lost").unwrap();
    let r = verify_pack(&pack_of(&l), &[later]);
    assert!(r.notes.iter().any(|n| n.code == "key_recovered"), "{r:?}");
}

#[test]
fn re_signing_an_old_head_carries_the_new_time_and_key_log_position() {
    let d = tempfile::tempdir().unwrap();
    let (l, _) = mem(&d);
    for i in 1..=4 {
        l.append("acme", fact(i)).unwrap();
    }
    let old = l.anchor("acme", "").unwrap();
    // The classical key is later reported compromised; the ledger moves to hybrid and signs the same head again.
    l.keys().rotate("new key").unwrap();
    l.keys().revoke(old.checkpoint.key.as_str(), true, "leaked").unwrap();
    l.set_profile(&Access::Operator, "hybrid").unwrap();
    let again = l.anchor("acme", "re-signed").unwrap();
    assert_eq!(
        (again.checkpoint.seq, again.checkpoint.head.clone()),
        (old.checkpoint.seq, old.checkpoint.head.clone())
    );
    assert!(again.checkpoint.key_log_seq > old.checkpoint.key_log_seq);
    assert!(again.checkpoint.at_ms >= old.checkpoint.at_ms);
    // It vouches for the head now, under today's keys; it does not make the old checkpoint trusted again.
    let p = pack_of(&l);
    let r = verify_pack(&p, std::slice::from_ref(&again));
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
    assert!(
        r.notes.iter().any(|n| n.code == "compromised_key" && n.seq == Some(old.checkpoint.seq)),
        "the old checkpoint stays distrusted: {r:?}"
    );
}

#[test]
fn the_reader_and_tenant_scopes_cannot_change_the_profile() {
    let d = tempfile::tempdir().unwrap();
    let (l, _) = mem(&d);
    l.append("acme", fact(1)).unwrap();
    assert!(l.set_profile(&Access::Tenant("acme".into()), "hybrid").is_err());
    let (_, t) = l
        .add_credential(&Access::Operator, geo_evidence::access::Role::ExportReader, &["acme".into()], "", None)
        .unwrap();
    assert!(l.set_profile(&l.authenticate(&t).unwrap(), "hybrid").is_err());
    assert!(l.set_profile(&Access::Operator, "quantum-safe").is_err());
}

/// The suites serve C1's assessment signature list unchanged: `Keys::sign_suites`
/// signs C1's own message (`geo_contracts::assessment::signature_message`) for
/// each suite a hybrid policy requires, the entries map one to one onto
/// `AssessmentSignature`, and `geo_verify::suite::verify` checks each against the
/// key log's public key. Wiring this into assessment issuance and verification is
/// the Certificates stream's (C2/C3); this shows the hand-off works.
#[test]
fn the_suites_sign_and_verify_an_assessment_signature_list() {
    let d = tempfile::tempdir().unwrap();
    let (l, _) = mem(&d);
    l.append("acme", fact(1)).unwrap();
    l.set_profile(&Access::Operator, "hybrid").unwrap();
    let assessment = Id::new(format!("assessment:{}", "a".repeat(64))).unwrap();
    let needs = vs::profile_suites(HYBRID).unwrap();
    let message = |suite: &str, alg: &str, key: &Id| {
        geo_contracts::assessment::signature_message(
            &assessment,
            &AssessmentSignature {
                suite: Id::new(suite).unwrap(),
                algorithm: Id::new(alg).unwrap(),
                key: key.clone(),
                signature: Bytes(vec![]),
            },
        )
    };
    let entries = l.keys().sign_suites(needs, message).unwrap();
    let list: Vec<AssessmentSignature> = entries
        .iter()
        .map(|s| AssessmentSignature {
            suite: s.suite.clone(),
            algorithm: s.algorithm.clone(),
            key: s.key.clone(),
            signature: s.signature.clone(),
        })
        .collect();
    assert_eq!(list.iter().map(|s| s.suite.as_str()).collect::<Vec<_>>(), vec![ED25519, ML_DSA_65]);
    for s in &list {
        let pk = hex::decode(l.keys().public_key(s.key.as_str()).unwrap()).unwrap();
        let m = geo_contracts::assessment::signature_message(&assessment, s);
        assert_eq!(vs::verify(s.suite.as_str(), &pk, &m, &s.signature.0), vs::SigCheck::Valid);
        // Moved to another assessment, it fails.
        let other = Id::new(format!("assessment:{}", "b".repeat(64))).unwrap();
        let m2 = geo_contracts::assessment::signature_message(&other, s);
        assert_ne!(vs::verify(s.suite.as_str(), &pk, &m2, &s.signature.0), vs::SigCheck::Valid);
    }
}

/// Writes the fixtures that the standalone verifier's command-line tests read
/// (`crates/geo-verify/tests/fixtures/profile/`), run with
/// `GEO_WRITE_PROFILE_FIXTURES=1`: a ledger signed classically for five
/// entries and then under the hybrid profile for five more, its pack, the
/// classical anchor saved before the switch and the hybrid one saved at the end.
#[test]
#[ignore]
fn write_profile_fixtures() {
    if std::env::var("GEO_WRITE_PROFILE_FIXTURES").is_err() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let (l, _, classical, hybrid) = switched(&d);
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../geo-verify/tests/fixtures/profile");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("pack.json"), pack_of(&l).encode()).unwrap();
    std::fs::write(dir.join("anchor-classical.json"), classical.encode()).unwrap();
    std::fs::write(dir.join("anchor-hybrid.json"), hybrid.encode()).unwrap();
}
