//! Crash-safe publication (qualification Q03). A child process is aborted at
//! each publication boundary; the parent reopens the store, reconciles and
//! checks that no final result exists without durable evidence.

use geo_artifacts::{PublishStage, Store};
use geo_contracts::CampaignState;
use std::path::Path;
use std::process::Command;

const STAGE_ENV: &str = "GEO_TEST_CRASH_STAGE";
const ROOT_ENV: &str = "GEO_TEST_STORE_ROOT";

/// Runs only as a child of the tests below: drives a campaign into a running
/// trial and aborts the process at the requested stage.
#[test]
#[ignore = "helper: executed in a child process by the crash tests"]
fn crash_child() {
    let (Ok(stage), Ok(root)) = (std::env::var(STAGE_ENV), std::env::var(ROOT_ENV)) else { return };
    let s = Store::open(&root).unwrap();
    s.create_campaign("c1", None).unwrap();
    for st in [CampaignState::Resolved, CampaignState::Preparing, CampaignState::Running] {
        s.transition("c1", st).unwrap();
    }
    s.start_trial("t1", "c1", 1).unwrap();
    let want = match stage.as_str() {
        "tmp" => PublishStage::TmpWritten,
        "renamed" => PublishStage::Renamed,
        "row" => PublishStage::RowCommitted,
        other => panic!("unknown stage {other}"),
    };
    s.publish_with_hook(b"trial evidence bytes", "observations", &mut |at| {
        if at == want {
            std::process::abort();
        }
    })
    .unwrap();
    unreachable!("child should have aborted");
}

fn crash_at(root: &Path, stage: &str) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_child", "--ignored", "--nocapture"])
        .env(STAGE_ENV, stage)
        .env(ROOT_ENV, root)
        .output()
        .unwrap();
    assert!(!out.status.success(), "child must die by abort at {stage}");
}

#[test]
fn crash_after_tmp_write_leaves_no_object_and_interrupts_campaign() {
    let t = tempfile::tempdir().unwrap();
    crash_at(t.path(), "tmp");
    assert_eq!(std::fs::read_dir(t.path().join("tmp")).unwrap().count(), 1, "partial write present before reconcile");
    let s = Store::open(t.path()).unwrap();
    let rep = s.reconcile().unwrap();
    assert_eq!(rep.partial_writes_removed, 1);
    assert!(rep.orphans_quarantined.is_empty());
    assert_eq!(rep.campaigns_interrupted, vec!["c1".to_string()]);
    assert_eq!(s.trial("t1").unwrap().state, "invalid");
    assert_eq!(s.campaign_state("c1").unwrap(), CampaignState::Interrupted);
    // An invalid trial can never be finalized afterwards.
    let rec = s.publish(b"{}", "trial").unwrap();
    assert!(s.finalize_trial("t1", &rec).is_err());
}

#[test]
fn crash_after_rename_quarantines_unreferenced_object() {
    let t = tempfile::tempdir().unwrap();
    crash_at(t.path(), "renamed");
    let s = Store::open(t.path()).unwrap();
    let rep = s.reconcile().unwrap();
    assert_eq!(rep.orphans_quarantined.len(), 1);
    assert_eq!(std::fs::read_dir(t.path().join("orphans")).unwrap().count(), 1);
    assert_eq!(s.trial("t1").unwrap().state, "invalid");
    // The digest is not readable as durable evidence.
    let d = geo_contracts::Digest::of(b"trial evidence bytes");
    assert!(s.read(&d).is_err());
}

#[test]
fn crash_after_row_commit_keeps_object_but_no_final_trial() {
    let t = tempfile::tempdir().unwrap();
    crash_at(t.path(), "row");
    let s = Store::open(t.path()).unwrap();
    let rep = s.reconcile().unwrap();
    assert!(rep.orphans_quarantined.is_empty() && rep.missing_or_corrupt.is_empty());
    let d = geo_contracts::Digest::of(b"trial evidence bytes");
    assert_eq!(s.read(&d).unwrap(), b"trial evidence bytes");
    let tr = s.trial("t1").unwrap();
    assert_eq!((tr.state.as_str(), tr.record), ("invalid", None));
    // Resume starts from a clean reset with a new trial, never the old one.
    s.transition("c1", CampaignState::Running).unwrap();
    s.start_trial("t2", "c1", 2).unwrap();
    s.attach("trial:t2", "observations", &d).unwrap();
    let rec = s.publish(b"{\"trial\":\"t2\"}", "trial").unwrap();
    s.finalize_trial("t2", &rec).unwrap();
}

#[test]
fn corrupted_evidence_revokes_final_status() {
    let t = tempfile::tempdir().unwrap();
    let s = Store::open(t.path()).unwrap();
    s.create_campaign("c1", None).unwrap();
    for st in [CampaignState::Resolved, CampaignState::Preparing, CampaignState::Running] {
        s.transition("c1", st).unwrap();
    }
    s.start_trial("t1", "c1", 1).unwrap();
    let ev = s.publish(b"observations", "observations").unwrap();
    s.attach("trial:t1", "observations", &ev).unwrap();
    let rec = s.publish(b"record", "trial").unwrap();
    s.finalize_trial("t1", &rec).unwrap();
    let h = ev.hex();
    std::fs::write(t.path().join("objects").join(&h[..2]).join(&h[2..]), b"bit rot").unwrap();
    drop(s);
    let s = Store::open(t.path()).unwrap();
    let rep = s.reconcile().unwrap();
    assert_eq!(rep.missing_or_corrupt, vec![ev.to_string()]);
    assert_eq!(rep.trials_invalidated, vec!["t1".to_string()]);
    assert_eq!(s.trial("t1").unwrap().state, "evidence_missing");
}

#[test]
fn finalize_refuses_missing_evidence() {
    let t = tempfile::tempdir().unwrap();
    let s = Store::open(t.path()).unwrap();
    s.create_campaign("c1", None).unwrap();
    s.start_trial("t1", "c1", 1).unwrap();
    let ev = s.publish(b"obs", "observations").unwrap();
    s.attach("trial:t1", "observations", &ev).unwrap();
    let h = ev.hex();
    std::fs::remove_file(t.path().join("objects").join(&h[..2]).join(&h[2..])).unwrap();
    let rec = s.publish(b"record", "trial").unwrap();
    assert!(s.finalize_trial("t1", &rec).is_err());
    assert_eq!(s.trial("t1").unwrap().state, "running");
}
