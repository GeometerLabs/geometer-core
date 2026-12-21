//! Observation loss is counted, never silent: buffer overflow and the
//! injected drop fault take the same path.

use geo_contracts::*;
use geo_gateway::control::{Faults, channel};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

fn obs(n: u64) -> Observation {
    Observation {
        id: Id::new(format!("o{n}")).unwrap(),
        context: ExecutionContext::TestTrial { campaign: None, trial: Id::new("gen-1").unwrap(), generation: Some(1) },
        seq: 0,
        phase: Phase::Completed,
        source: Id::new("gw").unwrap(),
        actor: None,
        principal: None,
        action: None,
        intent: None,
        attempt: None,
        op: OperationRef { boundary: Boundary::Sql, name: "select".into() },
        footprints: vec![],
        entities: vec![],
        values: BTreeMap::new(),
        txn: None,
        causes: vec![],
        observer: false,
    }
}

#[test]
fn overflow_counts_lost_observations() {
    let (e, rx) = channel(2, Arc::new(Faults::default()));
    for n in 0..5 {
        e.emit(obs(n));
    }
    assert_eq!(e.emitted.load(Ordering::Relaxed), 2);
    assert_eq!(e.lost.load(Ordering::Relaxed), 3);
    assert_eq!(rx.try_iter().count(), 2);
}

#[test]
fn injected_drop_counts_exactly_n() {
    let faults = Arc::new(Faults::default());
    let (e, rx) = channel(16, faults.clone());
    faults.drop_observations.store(2, Ordering::SeqCst);
    for n in 0..5 {
        e.emit(obs(n));
    }
    assert_eq!(e.lost.load(Ordering::Relaxed), 2);
    assert_eq!(rx.try_iter().map(|o| o.id.to_string()).collect::<Vec<_>>(), ["o2", "o3", "o4"]);
}
