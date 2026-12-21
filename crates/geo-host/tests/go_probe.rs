//! A protocol probe adapter written in Go (qualification/probes/go-adapter)
//! speaks framed geo/2 envelopes over stdio and runs through the same
//! conformance harness as the Rust adapters (plan R6: a JVM/Go protocol
//! control probe before the adapter interface freezes; Q19). Its broken
//! variants (a retransmitted permit dispatched again, a permit settled
//! twice) are rejected for exactly that reason. Needs the Go toolchain.

use geo_contracts::*;
use geo_host::stdio::StdioAdapter;
use geo_search::{Adapter, Config, Dependence, End, Explorer, conformance};
use std::path::PathBuf;
use std::process::Command as Process;
use std::sync::OnceLock;

fn probe() -> &'static PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/probes/go-adapter");
        let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("go-adapter");
        let st = Process::new("go")
            .arg("build")
            .arg("-o")
            .arg(&out)
            .arg(".")
            .current_dir(&src)
            .status()
            .expect("the Go toolchain (go) is needed for the protocol probe");
        assert!(st.success(), "go build failed");
        out
    })
}

fn adapter(broken: Option<&str>) -> StdioAdapter {
    let mut c = Process::new(probe());
    if let Some(b) = broken {
        c.arg(format!("-broken={b}"));
    }
    StdioAdapter::spawn(&mut c).unwrap()
}

fn budget(trials: u64) -> SearchBudget {
    SearchBudget { trials, permits: 1_000, depth: 16 }
}

fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

#[test]
fn the_go_adapter_passes_conformance_and_earns_reduction_evidence() {
    let mut a = adapter(None);
    let r = conformance::check("go-probe", &mut a, budget(50));
    assert!(r.passed(), "{:?}", r.findings);
    assert!(a.undecodable.is_empty(), "{:?}", a.undecodable);
    assert_eq!(
        r.probes,
        [
            "retransmitted-permit",
            "second-permit",
            "unoffered-decision",
            "ineligible-choice",
            "stale-permit",
            "out-of-order-permit"
        ]
    );
    // a0 reads then writes k, a1 writes k: three interleavings, all explored.
    assert!(r.reach.finished);
    assert_eq!((r.reach.trials, r.reach.complete), (3, 3));
    let ev = r.evidence().expect("conformance evidence");
    // With that evidence a sleep-set search over the same adapter keeps every
    // interleaving (all steps conflict on k) and prunes nothing it needs.
    let mut x = Explorer::new(Config {
        campaign: id("go-sleep"),
        strategy: SearchStrategy::SleepSets,
        seed: 0,
        budget: budget(50),
        dependence: Dependence::default().with_evidence(ev),
    })
    .unwrap();
    let mut schedules = vec![];
    while let Some(t) = x.next_trial(&mut a) {
        assert!(matches!(t.end, End::Complete | End::SleepBlocked), "{:?}", t.end);
        if t.end == End::Complete {
            schedules.push(t.schedule.iter().map(|s| s.id.to_string()).collect::<Vec<_>>().join(" "));
        }
    }
    schedules.sort();
    assert_eq!(schedules, ["a0/1 a0/2 a1/1", "a0/1 a1/1 a0/2", "a1/1 a0/1 a0/2"]);
    assert!(a.undecodable.is_empty(), "{:?}", a.undecodable);
}

#[test]
fn a_go_adapter_that_dispatches_a_retransmitted_permit_again_is_rejected() {
    let mut a = adapter(Some("double-dispatch"));
    let r = conformance::check("go-probe-double-dispatch", &mut a, budget(50));
    assert!(!r.passed());
    assert!(r.evidence().is_none());
    assert!(
        r.findings.iter().any(|f| f.contains("retransmitted permit") && f.contains("dispatched again")),
        "{:?}",
        r.findings
    );
    // Everything else about it conforms: the exhaustive part passed.
    assert!(r.reach.halted.is_none() && r.reach.finished, "{:?}", r.reach);
}

#[test]
fn a_go_adapter_that_settles_twice_is_rejected() {
    let mut a = adapter(Some("extra-settle"));
    let r = conformance::check("go-probe-extra-settle", &mut a, budget(50));
    assert!(!r.passed());
    assert!(r.evidence().is_none());
    assert!(r.findings.iter().any(|f| f.contains("settled twice")), "{:?}", r.findings);
}

#[test]
fn stale_resets_and_out_of_order_permits_have_no_effect() {
    let mut a = adapter(None);
    let session = id("s");
    let ctx = a.begin(&session, &id("t1")).unwrap();
    let first = a.exchange(&[]);
    let Some(Command::Offer { decision }) = first.first().map(|e| e.body.clone()) else { panic!("{first:?}") };
    assert_eq!(decision.context, ctx);
    assert!(decision.eligible.iter().all(|x| x.enabled_by == Some(vec![]) && x.actor.is_some()));
    // A permit that skips a sequence number is refused without dispatch.
    let skip = Envelope {
        protocol: PROTOCOL.into(),
        session: session.clone(),
        context: ctx.clone(),
        seq: 3,
        command: id("c3"),
        body: Command::Apply { decision: decision.id.clone(), choice: decision.eligible[0].id.clone() },
    };
    let r = a.exchange(&[skip]);
    assert!(
        matches!(&r[..], [Envelope { body: Command::Ack { status: CommandStatus::RejectedOutOfOrder, .. }, .. }]),
        "{r:?}"
    );
    // A reset that does not advance the generation is refused and changes nothing.
    let stale_reset = Envelope {
        protocol: PROTOCOL.into(),
        session: session.clone(),
        context: ctx.clone(),
        seq: 0,
        command: id("r0"),
        body: Command::Reset { generation: 1 },
    };
    let r = a.exchange(&[stale_reset]);
    assert!(
        matches!(&r[..], [Envelope { body: Command::Ack { status: CommandStatus::RejectedStale, .. }, .. }]),
        "{r:?}"
    );
    // The trial goes on: the in-order permit dispatches once and settles.
    let permit = Envelope {
        protocol: PROTOCOL.into(),
        session,
        context: ctx,
        seq: 0,
        command: id("c0"),
        body: Command::Apply { decision: decision.id.clone(), choice: decision.eligible[0].id.clone() },
    };
    let r = a.exchange(&[permit]);
    assert!(matches!(&r[0].body, Command::Ack { status: CommandStatus::Applied, .. }), "{r:?}");
    assert!(matches!(&r[1].body, Command::Settle { accesses: Some(x), .. } if !x.is_empty()), "{r:?}");
    assert!(a.undecodable.is_empty(), "{:?}", a.undecodable);
}
