//! The evidence outbox and the one ledger writer (ADR-0052 slice 10). Replicas on PostgreSQL write their evidence
//! entries to the store's outbox in the same transaction as the decision; one writer, chosen by an advisory lock,
//! drains them into the ordinary ledger. These run with `GEO_GUARD_TEST_STORE=postgres cargo test -p geo-guard
//! --features test-hooks --test outbox` (Docker); otherwise they say why they skipped. The last test runs on SQLite
//! as well: the entry format that crosses the outbox round-trips exactly.

mod harness;
use geo_contracts::*;
use geo_evidence::export::{self, ExportOptions};
use geo_evidence::{Access, Ledger};
use geo_guard::ledger_writer::{OUTBOX_REL, Writer};
use harness::*;
use std::collections::BTreeMap;

macro_rules! need_pg {
    () => {
        if !pg::enabled() {
            eprintln!("skipped: set GEO_GUARD_TEST_STORE=postgres (needs Docker) to run this test");
            return;
        }
    };
}

fn replicas(d: &str, n: u32) -> Vec<G> {
    let mut v = vec![start(Opts::new("enforce", d, bundle(BundleOpts::default())))];
    for i in 1..n {
        let mut o = Opts::new("enforce", d, bundle(BundleOpts::default()));
        o.share = Some((v[0].tmp.clone(), i));
        v.push(start(o));
    }
    v
}

fn writer_for(g: &G, dir: &std::path::Path) -> Writer {
    let mut cfg = (*g.guard.cfg()).clone();
    cfg.evidence_dir = Some(dir.to_path_buf());
    Writer::open(&cfg).unwrap()
}

/// Every decision subject has exactly one `GuardDecision` entry, and the chain is a single gapless one.
fn assert_one_entry_per_decision(l: &Ledger, decisions: &[String]) {
    let scan = l.scan(TENANT).unwrap();
    let mut per: BTreeMap<String, usize> = BTreeMap::new();
    for e in scan.entries.iter().filter(|e| e.body_type == "GuardDecision") {
        *per.entry(e.subject.clone()).or_default() += 1;
    }
    for d in decisions {
        assert_eq!(per.get(d), Some(&1), "decision {d}: {per:?}");
    }
    let seqs: Vec<u64> = scan.entries.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<_>>(), "no gap");
    // No outbox row was appended twice.
    let mut rows: Vec<u64> =
        scan.entries.iter().flat_map(|e| e.links.iter().filter(|l| l.rel == OUTBOX_REL).map(|l| l.seq)).collect();
    let n = rows.len();
    rows.sort();
    rows.dedup();
    assert_eq!(rows.len(), n, "an outbox row is in the ledger twice");
}

#[test]
fn three_replicas_and_one_writer_give_one_verifiable_chain_with_every_decision() {
    need_pg!();
    let d = double();
    let rs = replicas(&d, 3);
    // Replicas keep no ledger of their own.
    assert!(rs.iter().all(|g| g.guard.evidence.ledger().is_none() && g.guard.evidence.outbox_mode()));
    let mut rr = 0;
    for round in 0..4 {
        for g in &rs {
            rr += 1;
            let order = format!("o-{}", 1 + round);
            assert_eq!(
                post(&g.proxy, "tok-py", "/v1/refunds", &refund(&order, "5.00", &format!("rr-{rr}"))).status,
                200
            );
        }
    }
    // A hold and a refusal reach the chain too.
    assert_eq!(post(&rs[1].proxy, "tok-py", "/v1/refunds", &refund("o-2", "60.00", "rr-hold")).status, 202);
    assert!(post(&rs[2].proxy, "tok-py", "/v1/messages", &serde_json::json!({"to": "eve@evil.example"})).status >= 400);
    assert_eq!(effects(&d), 12);
    let ids: Vec<String> = rs[0].decisions().iter().map(|x| x.id.to_string()).collect();
    assert_eq!(ids.len(), 14);

    // The writer: a directory of its own, the export, an anchor, and the independent verifier.
    let vol = tempfile::tempdir().unwrap();
    let mut w = writer_for(&rs[0], vol.path());
    assert!(w.take_over().unwrap());
    assert!(w.counts().unwrap().0 > 0, "entries waited in the outbox");
    while w.drain(100).unwrap() > 0 {}
    assert_eq!(w.counts().unwrap().0, 0);
    let l = Ledger::open(vol.path()).unwrap();
    assert_one_entry_per_decision(&l, &ids);
    let anchor = l.anchor(TENANT, "test").unwrap();
    let p = export::pack(&l, &Access::Operator, TENANT, &ExportOptions::default()).unwrap();
    assert_eq!(p.entries.iter().filter(|e| e.kind == EvidenceKind::ProviderReceipt).count(), 12);
    let r = geo_verify::verify_pack(&p, &[anchor]);
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
    // The decisions' own transactions carried the entries: nothing was written to a replica's fallback log.
    for g in &rs {
        let log = std::fs::read_to_string(g.dir.join("fallback-0.log")).unwrap_or_default();
        assert!(!log.contains("evidence_not_recorded"), "{log}");
    }
}

#[test]
fn another_replica_saving_a_decision_again_does_not_repeat_its_entries() {
    need_pg!();
    let d = double();
    let rs = replicas(&d, 2);
    assert_eq!(post(&rs[0].proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-x")).status, 200);
    let dec = rs[0].last();
    // Replica B settles the same decision (as a takeover or a reconciliation would): its memory of what was recorded
    // is empty, so it plans every stage again. The store's dedupe keys keep them out.
    let errs = rs[1].guard.evidence.decision(&dec, true, Some(200), false);
    assert!(errs.is_empty(), "{errs:?}");
    let vol = tempfile::tempdir().unwrap();
    let mut w = writer_for(&rs[0], vol.path());
    assert!(w.take_over().unwrap());
    while w.drain(100).unwrap() > 0 {}
    let l = Ledger::open(vol.path()).unwrap();
    assert_one_entry_per_decision(&l, &[dec.id.to_string()]);
    let kinds: Vec<String> = l
        .scan(TENANT)
        .unwrap()
        .entries
        .iter()
        .filter(|e| e.subject == dec.id.as_str())
        .map(|e| e.body_type.clone())
        .collect();
    assert_eq!(kinds, ["GuardDecision", "GuardDispatch", "ProviderReceipt"], "{kinds:?}");
}

#[test]
fn a_killed_writer_is_replaced_by_one_that_continues_without_a_gap_or_a_repeat_and_the_outbox_waits_for_it() {
    need_pg!();
    let d = double();
    let rs = replicas(&d, 3);
    // No writer is running at all while the first calls are made: nothing is lost, it waits in the outbox.
    for i in 0..6 {
        let g = &rs[i % 3];
        assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-3", "5.00", &format!("rr-a{i}"))).status, 200);
    }
    let vol = tempfile::tempdir().unwrap();
    let mut w1 = writer_for(&rs[0], vol.path());
    assert!(w1.take_over().unwrap());
    let (waiting, _) = w1.counts().unwrap();
    assert!(waiting >= 18, "6 calls leave at least 3 entries each in the outbox: {waiting}");
    // Only one writer at a time.
    let mut rival = writer_for(&rs[1], vol.path());
    assert!(!rival.take_over().unwrap(), "a second writer must not get the role while the first holds it");
    // The first writer appends a few, then dies between an append and its mark.
    assert_eq!(w1.drain(4).unwrap(), 4);
    w1.crash_before_mark = true;
    assert!(w1.drain(1).is_err());
    drop(w1);
    // New calls arrive while no writer holds the role.
    for (i, g) in rs.iter().enumerate() {
        assert_eq!(post(&g.proxy, "tok-ts", "/v1/refunds", &refund("o-4", "5.00", &format!("rr-b{i}"))).status, 200);
    }
    // The second writer takes the lock, finds the dead writer's last append already in the ledger, and continues.
    let mut w2 = rival;
    for _ in 0..50 {
        if w2.take_over().unwrap() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(w2.holds(), "the lock is released when the first writer's connection ends");
    while w2.drain(100).unwrap() > 0 {}
    assert_eq!(w2.counts().unwrap().0, 0);
    let ids: Vec<String> = rs[0].decisions().iter().map(|x| x.id.to_string()).collect();
    assert_eq!(ids.len(), 9);
    let l = Ledger::open(vol.path()).unwrap();
    assert_one_entry_per_decision(&l, &ids);
    let anchor = l.anchor(TENANT, "test").unwrap();
    let p = export::pack(&l, &Access::Operator, TENANT, &ExportOptions::default()).unwrap();
    let r = geo_verify::verify_pack(&p, &[anchor]);
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{r:?}");
}

#[test]
fn an_entry_survives_the_outbox_exactly() {
    use geo_evidence::NewEntry;
    let e = NewEntry::new(EvidenceKind::GuardDecision, "gd-1", "GuardDecision", "{\"a\":1}")
        .payload(vec![0, 1, 254])
        .at(77);
    let back = geo_guard::evidence::decode_entry(&geo_guard::evidence::encode_entry(&e)).unwrap();
    assert_eq!(
        (back.kind, back.subject, back.body_type, back.body, back.payload, back.at_ms),
        (e.kind, e.subject, e.body_type, e.body, e.payload, e.at_ms)
    );
    let bare = NewEntry::new(EvidenceKind::ObservedFact, "s", "T", "{}");
    let back = geo_guard::evidence::decode_entry(&geo_guard::evidence::encode_entry(&bare)).unwrap();
    assert!(back.payload.is_none() && back.at_ms.is_none());
}
