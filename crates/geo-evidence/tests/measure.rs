//! Measured append and scan costs of the evidence ledger (plan 9.3 M6; R13
//! measured costs). Ignored by default: run with
//! `cargo test --release -p geo-evidence --test measure -- --ignored --nocapture`.
//! `GEO_MEASURE_ENTRIES` sets the volume (default 20000). Every fourth entry
//! carries an encrypted payload, as a Guard decision does. The numbers are one
//! run on the machine it ran on (state the build profile with them); they are
//! measurements, not guarantees.

use geo_contracts::*;
use geo_evidence::custody::MemoryStore;
use geo_evidence::export::{self, ExportOptions};
use geo_evidence::{Access, Ledger, NewEntry};
use std::sync::Arc;
use std::time::Instant;

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

fn dir_bytes(p: &std::path::Path) -> u64 {
    let mut n = 0;
    for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
        let m = e.metadata().unwrap();
        n += if m.is_dir() { dir_bytes(&e.path()) } else { m.len() };
    }
    n
}

#[test]
#[ignore]
fn measure_append_and_scan_costs() {
    let n: u64 = std::env::var("GEO_MEASURE_ENTRIES").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000);
    let d = tempfile::tempdir().unwrap();
    let l = Ledger::open_with_store(d.path(), Arc::new(MemoryStore::new())).unwrap();
    let body = r#"{"decision":"gd-000000","tool":"payments","operation":"refund","mode":"enforce","rules":["refund-needs-approval","refund-once"],"outcome":"allow"}"#;
    let payload =
        br#"{"order":"o-123456","amount":"60.00","currency":"EUR","reason":"damaged item","customer":"c-998877"}"#;
    let mut lat = Vec::with_capacity(n as usize);
    let t0 = Instant::now();
    for i in 1..=n {
        let mut e = NewEntry::new(EvidenceKind::GuardDecision, &format!("gd-{i}"), "GuardDecision", body);
        if i % 4 == 0 {
            e = e.payload(payload.to_vec());
        }
        let s = Instant::now();
        l.append("acme", e).unwrap();
        lat.push(s.elapsed().as_secs_f64() * 1e6);
    }
    let append_total = t0.elapsed().as_secs_f64();
    let t = Instant::now();
    let scan = l.scan("acme").unwrap();
    let scan_s = t.elapsed().as_secs_f64();
    assert_eq!(scan.entries.len() as u64, n);
    let t = Instant::now();
    let pack = export::pack(&l, &Access::Operator, "acme", &ExportOptions::default()).unwrap();
    let pack_s = t.elapsed().as_secs_f64();
    let anchor = l.anchor("acme", "").unwrap();
    let t = Instant::now();
    let r = geo_verify::verify_pack(&pack, &[anchor]);
    let verify_s = t.elapsed().as_secs_f64();
    assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint);
    let t = Instant::now();
    let _ = l.head("acme").unwrap();
    let head_us = t.elapsed().as_secs_f64() * 1e6;
    let t = Instant::now();
    let m = l.maintain("acme").unwrap();
    let maintain_s = t.elapsed().as_secs_f64();
    let t = Instant::now();
    let p = l.payload(&Access::Operator, "acme", 4).unwrap();
    let payload_us = t.elapsed().as_secs_f64() * 1e6;
    assert!(p.bytes.is_some());
    let bytes = dir_bytes(d.path());
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    let mean = lat.iter().sum::<f64>() / lat.len() as f64;
    let (p50, p99, max) = (pct(&mut lat, 0.5), pct(&mut lat, 0.99), pct(&mut lat, 1.0));
    let report = serde_json::json!({
        "entries": n, "profile": profile, "host": std::env::consts::OS, "arch": std::env::consts::ARCH,
        "append": {"total_s": append_total, "mean_us": mean, "p50_us": p50, "p99_us": p99, "max_us": max},
        "scan_s": scan_s, "pack_s": pack_s, "verify_s": verify_s, "head_us": head_us,
        "maintain_s": maintain_s, "archived_segments": m.archived.len(), "payload_read_us": payload_us,
        "bytes_on_disk": bytes, "bytes_per_entry": bytes as f64 / n as f64,
        "note": "one run on one machine, temporary directory on the internal disk; every append is synced (sync_data); a measurement, not a guarantee",
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    if let Ok(dir) = std::env::var("GEO_QUAL_RUN_DIR") {
        let cases = serde_json::json!({"cases": [{"id": "append-and-scan-costs", "outcome": "pass",
            "detail": format!("{n} entries ({profile}): append mean {mean:.0} us, p99 {p99:.0} us; scan {scan_s:.2} s, pack {pack_s:.2} s, verify {verify_s:.2} s, head {head_us:.0} us")}],
            "measurements": report});
        std::fs::write(std::path::Path::new(&dir).join("report.json"), serde_json::to_vec_pretty(&cases).unwrap())
            .unwrap();
    }
}

/// C4: sign and verify times of each suite, and what a hybrid profile costs in
/// pack and anchor size at a stated volume. Ignored by default (release):
/// `cargo test --release -p geo-evidence --test measure -- --ignored measure_signature_suites --nocapture`.
#[test]
#[ignore]
fn measure_signature_suites() {
    use geo_evidence::suite::SuiteSecret;
    use geo_verify::suite::{self, ED25519, ML_DSA_65};
    let n = 200;
    let msg = vec![7u8; 400];
    let mut out = serde_json::Map::new();
    for s in [ED25519, ML_DSA_65] {
        let sk = SuiteSecret::from_seed(s, &[9u8; 32]).unwrap();
        let pk = sk.public_key();
        let t = Instant::now();
        let sigs: Vec<Vec<u8>> = (0..n).map(|_| sk.sign(&msg).unwrap()).collect();
        let sign_us = t.elapsed().as_secs_f64() * 1e6 / n as f64;
        let t = Instant::now();
        for sig in &sigs {
            assert_eq!(suite::verify(s, &pk, &msg, sig), suite::SigCheck::Valid);
        }
        let verify_us = t.elapsed().as_secs_f64() * 1e6 / n as f64;
        out.insert(
            s.into(),
            serde_json::json!({"sign_us": sign_us, "verify_us": verify_us,
            "public_key_bytes": pk.len(), "signature_bytes": sigs[0].len()}),
        );
    }
    // Pack and anchor sizes, classical and hybrid, at the same volume.
    let entries: u64 = std::env::var("GEO_MEASURE_ENTRIES").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000);
    let mut sizes = serde_json::Map::new();
    for profile in ["classical", "hybrid"] {
        let d = tempfile::tempdir().unwrap();
        let l = Ledger::open_with_store(d.path(), Arc::new(MemoryStore::new())).unwrap();
        l.append("acme", NewEntry::new(EvidenceKind::ObservedFact, "s", "Note", "{}")).unwrap();
        if profile == "hybrid" {
            l.set_profile(&Access::Operator, "hybrid").unwrap();
        }
        let t = Instant::now();
        for i in 2..=entries {
            l.append("acme", NewEntry::new(EvidenceKind::ObservedFact, &format!("s{i}"), "Note", "{\"n\":1}")).unwrap();
        }
        let append_s = t.elapsed().as_secs_f64();
        let a = l.anchor("acme", "").unwrap();
        let p = export::pack(&l, &Access::Operator, "acme", &ExportOptions::default()).unwrap();
        let t = Instant::now();
        let r = geo_verify::verify_pack(&p, std::slice::from_ref(&a));
        let verify_s = t.elapsed().as_secs_f64();
        assert_eq!(r.state, IntegrityState::VerifiedAgainstCheckpoint, "{profile}");
        let key_log: usize = p.key_log.iter().map(|e| e.encode().len()).sum();
        sizes.insert(
            profile.into(),
            serde_json::json!({"entries": entries, "checkpoints": p.checkpoints.len(),
            "pack_bytes": p.encode().len(), "anchor_bytes": a.encode().len(), "key_log_bytes": key_log,
            "append_s": append_s, "verify_s": verify_s}),
        );
    }
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    let report = serde_json::json!({"profile": profile, "host": std::env::consts::OS, "arch": std::env::consts::ARCH,
        "iterations": n, "message_bytes": msg.len(), "suites": out, "sizes": sizes,
        "note": "one run on one machine; ML-DSA-65 signing is hedged (fresh randomness each time); a measurement, not a guarantee"});
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    if let Ok(dir) = std::env::var("GEO_QUAL_RUN_DIR") {
        let ml = &report["suites"][ML_DSA_65];
        let ed = &report["suites"][ED25519];
        let cases = serde_json::json!({"cases": [{"id": "signature-suite-costs", "outcome": "pass",
            "detail": format!("{profile}: ed25519 sign {:.0} us verify {:.0} us; ML-DSA-65 sign {:.0} us verify {:.0} us; pack at {entries} entries: classical {} bytes, hybrid {} bytes",
                ed["sign_us"].as_f64().unwrap(), ed["verify_us"].as_f64().unwrap(), ml["sign_us"].as_f64().unwrap(), ml["verify_us"].as_f64().unwrap(),
                report["sizes"]["classical"]["pack_bytes"], report["sizes"]["hybrid"]["pack_bytes"])}], "measurements": report});
        std::fs::write(std::path::Path::new(&dir).join("report.json"), serde_json::to_vec_pretty(&cases).unwrap())
            .unwrap();
    }
}
