//! Leases and fencing tokens (ADR-0052 slice 9): a replica that comes back after its lease ran out cannot overwrite
//! the newer attempt's record, reconciliation by two replicas looks each intent up once, and several replicas of
//! several machines together send one refund once. Runs on SQLite, and on Postgres with
//! `GEO_GUARD_TEST_STORE=postgres`.

mod harness;
use geo_contracts::*;
use geo_guard::store::{Admission, FenceGuard, GuardStore, IntentClaim, IntentExpect, Writer};
use harness::*;
use std::sync::Arc;

fn once() -> BundleOpts {
    BundleOpts {
        rules: vec![allowlist_rule(), once_rule()],
        intents: vec![once_intent(true, false)],
        ..Default::default()
    }
}

/// A store (the one the harness chose) and a decision to claim intents with.
fn store_and_decision() -> (G, GuardDecision) {
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(once())));
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-seed")).status, 200);
    let dec = g.last();
    (g, dec)
}

fn claim(
    st: &Arc<dyn GuardStore>,
    base: &GuardDecision,
    id: &str,
    intent: &Id,
    expect: IntentExpect,
    now: u64,
    lease_ms: u64,
) -> Result<u64, geo_guard::store::AdmitError> {
    let mut d = base.clone();
    d.id = Id::new(id).unwrap();
    let c = IntentClaim {
        ns: "enforce".into(),
        tenant: Id::new(TENANT).unwrap(),
        intent: intent.clone(),
        tool: tool(),
        operation: "refund".into(),
        call: Digest::of(id.as_bytes()),
        expect,
        key: None,
        key_header: None,
        epoch: 0,
        fresh_window: true,
        lease_ms,
        fence: 0,
    };
    let a = Admission {
        outbox: vec![],
        decision: &d,
        generation: st.generation().unwrap(),
        approval: None,
        limits: vec![],
        intent: Some(c),
        authority_lease: None,
        now_ms: now,
    };
    st.admit(&a).map(|ad| ad.fence.unwrap())
}

const FROM: [IntentState; 2] = [IntentState::Dispatched, IntentState::OutcomeUnknown];

#[test]
fn a_replica_paused_past_its_lease_writes_late_and_is_fenced() {
    let (g, base) = store_and_decision();
    let st = &g.guard.store;
    let (t, tenant, intent) = (g.now() + 1_000_000, Id::new(TENANT).unwrap(), Id::new("intent:lease-1").unwrap());
    // Replica A claims, then is paused (a stopped thread) past its 1 s lease.
    let fa = claim(st, &base, "gd-a", &intent, IntentExpect::Absent, t, 1_000).unwrap();
    assert_eq!(fa, 1);
    let row = st.intent("enforce", &tenant, &intent).unwrap().unwrap();
    assert!(row.lease_live(t + 500) && !row.lease_live(t + 1_001));
    // While A's lease is live, B's write is refused and recorded.
    let w = |by, now| {
        st.intent_transition(
            "enforce",
            &tenant,
            &intent,
            &[IntentState::Dispatched],
            IntentState::OutcomeUnknown,
            None,
            "b marks it unknown",
            None,
            by,
            now,
        )
        .unwrap()
    };
    assert!(!w(Writer::Takeover(1), t + 500), "A's lease is live");
    assert_eq!(st.fenced_writes(10).unwrap().len(), 1);
    assert!(st.fenced_writes(10).unwrap()[0]["reason"].as_str().unwrap().contains("lease is still live"));
    // Once the lease has run out, B marks the attempt unknown and claims a newer one.
    assert!(w(Writer::Takeover(1), t + 2_000));
    let fb =
        claim(st, &base, "gd-b", &intent, IntentExpect::At(IntentState::OutcomeUnknown, 1), t + 2_000, 1_000).unwrap();
    assert_eq!(fb, 2);
    // A wakes and writes late with its own fence: refused, and the newer attempt's record is kept.
    let late = st
        .intent_transition(
            "enforce",
            &tenant,
            &intent,
            &FROM,
            IntentState::Confirmed,
            Some("re_late"),
            "a's late reply",
            Some((200, b"late")),
            Writer::Owner(fa),
            t + 2_100,
        )
        .unwrap();
    assert!(!late);
    st.settle_reservations(
        "gd-a",
        ReservationState::Committed,
        Some(FenceGuard { ns: "enforce", tenant: &tenant, intent: &intent, by: Writer::Owner(fa), now_ms: t + 2_100 }),
    )
    .unwrap();
    let row = st.intent("enforce", &tenant, &intent).unwrap().unwrap();
    assert_eq!((row.record.state, row.fence), (IntentState::Dispatched, 2));
    assert_eq!(row.record.decision.as_str(), "gd-b");
    assert!(row.response.is_none() && row.record.provider_effect.is_none());
    let fenced = st.fenced_writes(10).unwrap();
    assert!(
        fenced.iter().any(|f| f["writer"] == "owner" && f["expected_fence"] == 1 && f["current_fence"] == 2),
        "{fenced:?}"
    );
    // B, the owner of the newer attempt, settles with its own fence and ends the lease.
    assert!(
        st.intent_transition(
            "enforce",
            &tenant,
            &intent,
            &FROM,
            IntentState::Confirmed,
            Some("re_b"),
            "b's reply",
            Some((200, b"b")),
            Writer::Owner(fb),
            t + 2_200
        )
        .unwrap()
    );
    let row = st.intent("enforce", &tenant, &intent).unwrap().unwrap();
    assert_eq!((row.record.state, row.lease_until_ms), (IntentState::Confirmed, 0));
}

#[test]
fn reconciliation_on_another_replica_settles_an_attempt_only_after_the_lease_and_looks_each_intent_up_once() {
    let (g, base) = store_and_decision();
    let st = &g.guard.store;
    let (t, tenant, intent) = (g.now() + 2_000_000, Id::new(TENANT).unwrap(), Id::new("intent:lease-2").unwrap());
    let f = claim(st, &base, "gd-r", &intent, IntentExpect::Absent, t, 1_000).unwrap();
    // Not offered for reconciliation while the claiming replica's lease is live.
    assert!(st.claim_for_reconcile(t + 500, t + 500, 10, 2_000).unwrap().is_empty());
    // After it: the first replica to ask gets the intent, the second gets nothing; later the lease on it lapses.
    let first = st.claim_for_reconcile(t + 1_500, t + 1_500, 10, 2_000).unwrap();
    assert_eq!(first.len(), 1);
    assert!(st.claim_for_reconcile(t + 1_600, t + 1_600, 10, 2_000).unwrap().is_empty(), "already being looked up");
    // Replica B settles it from the provider's record; A's lease has run out, so the write stands.
    assert!(
        st.intent_settle(
            "enforce",
            &tenant,
            &intent,
            &FROM,
            IntentState::Reconciled,
            geo_guard::store::Facts::default(),
            "found by lookup",
            None,
            Writer::Takeover(first[0].fence),
            t + 1_700
        )
        .unwrap()
    );
    assert_eq!(f, first[0].fence);
    assert!(
        st.claim_for_reconcile(t + 9_000, t + 9_000, 10, 2_000).unwrap().is_empty(),
        "settled: nothing left to look up"
    );
}

#[test]
fn several_replicas_together_send_one_refund_once() {
    let d = double();
    let first = start(Opts::new("enforce", &d, bundle(once())));
    let mut replicas = vec![first];
    for n in 1..3u32 {
        let mut o = Opts::new("enforce", &d, bundle(once()));
        o.share = Some((replicas[0].tmp.clone(), n));
        replicas.push(start(o));
    }
    let addrs: Vec<String> = replicas.iter().map(|r| r.proxy.clone()).collect();
    for round in 0..4 {
        let rr = format!("rr-race-{round}");
        let hs: Vec<_> = (0..24)
            .map(|i| {
                let a = addrs[i % addrs.len()].clone();
                let c = refund("o-2", "10.00", &rr);
                std::thread::spawn(move || {
                    post(&a, if i % 2 == 0 { "tok-py" } else { "tok-ts" }, "/v1/refunds", &c).status
                })
            })
            .collect();
        let st: Vec<u16> = hs.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(st.contains(&200), "{st:?}");
        assert_eq!(effects(&d), round + 1, "one refund per request id across all replicas: {st:?}");
    }
}
