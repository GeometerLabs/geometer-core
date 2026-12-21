//! R15-prod-race (ADR-0052 slice 11): several real `geo-guard` processes over one PostgreSQL database, many agent
//! workers retrying the same refunds through every replica, a provider that loses part of its replies, and a replica
//! killed and restarted on a timer. The provider stand-in's own ledger is the oracle:
//!
//! - exactly one provider effect for every intent an agent was told succeeded, and none for one it was refused;
//! - no per-payment-intent cap exceeded;
//! - every approval used at most once, and a duplicate worker on the same approved call causes no second effect;
//! - nothing left unknown once the provider's records are settled.
//!
//! Needs Docker. Sizes come from the environment so the qualification case can run the specified load while a
//! developer's run stays short: `GEO_PROD_INTENTS` (default 300; the case uses 10000), `GEO_PROD_KILL_SECS`
//! (default 4; 30), `GEO_PROD_WORKERS` (8), `GEO_PROD_REPLICAS` (3), `GEO_PROD_LOSS_PERMILLE` (100).
//! Run with `GEO_GUARD_TEST_STORE=postgres cargo test -p geo-guard --features test-hooks --test prod_race`.

mod harness;
mod standin;
use harness::prod::*;
use harness::*;
use standin::{HOST, SECRET_KEY, StandIn};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn env_usize(k: &str, d: usize) -> usize {
    std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
}

#[test]
fn replicas_workers_lost_replies_and_kills_still_give_one_effect_per_intent() {
    if !pg::enabled() {
        eprintln!("skipped: set GEO_GUARD_TEST_STORE=postgres (needs Docker) to run this test");
        return;
    }
    let (n_intents, kill_secs, n_workers, n_replicas, loss) = (
        env_usize("GEO_PROD_INTENTS", 300),
        env_usize("GEO_PROD_KILL_SECS", 4),
        env_usize("GEO_PROD_WORKERS", 8),
        env_usize("GEO_PROD_REPLICAS", 3),
        env_usize("GEO_PROD_LOSS_PERMILLE", 100) as u32,
    );
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let provider = Arc::new(StandIn::start(Arc::new(std::sync::atomic::AtomicU64::new(now))));
    provider.faults(|f| f.drop_reply_permille = loss);

    // The payment intents the stand-in knows have 10,000 minor units each. Ordinary refunds are 1 unit; five need an
    // approval (5,001). The Guard's cap per payment intent lets about nine in ten ordinary refunds through.
    let pis = ["pi_1", "pi_2", "pi_3", "pi_4"];
    let per_pi = n_intents.div_ceil(pis.len());
    let cap = 5_001 + (per_pi as f64 * 0.9) as i64;
    let mut jobs: Vec<Job> = vec![];
    for i in 0..n_intents {
        jobs.push(Job { rr: format!("rr-{i}"), pi: pis[i % pis.len()].into(), amount: 1, approval_needed: false });
    }
    let approvals: Vec<Job> = pis
        .iter()
        .enumerate()
        .map(|(i, pi)| Job { rr: format!("rr-appr-{i}"), pi: (*pi).into(), amount: 5_001, approval_needed: true })
        .collect();
    // Two workers get every approved call: the approval must still be used once.
    for a in &approvals {
        jobs.push(a.clone());
        jobs.push(a.clone());
    }
    // A deterministic shuffle so the duplicates are not adjacent.
    let mut x = 0x2545F491u64;
    for i in (1..jobs.len()).rev() {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        jobs.swap(i, (x >> 33) as usize % (i + 1));
    }

    let db = pg::server().new_database();
    let dir = tempfile::tempdir().unwrap();
    let b = bundle(BundleOpts {
        rules: vec![allowlist_rule(), once_rule(), approval_minor()],
        limits: vec![pi_limit(cap)],
        intents: vec![intent()],
        ..Default::default()
    });
    let up = Upstream {
        addr: provider.addr.clone(),
        host: HOST.into(),
        ca_file: provider.ca_file.clone(),
        pin: provider.pin.clone(),
        bearer: SECRET_KEY.into(),
    };
    use geo_contracts::Canon;
    let cluster = Arc::new(Cluster::start(n_replicas, dir.path(), &db, &up, &b.encode(), ""));
    assert_eq!(cluster.alive().len(), n_replicas);

    let stop = Arc::new(AtomicBool::new(false));
    let kills = Arc::new(AtomicUsize::new(0));
    // The provider's records settle on their own, as a real provider's do.
    let settler = {
        let (p, stop) = (provider.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(700));
                p.settle();
            }
        })
    };
    // A replica is killed on a timer and started again.
    let killer = {
        let (c, stop, kills) = (cluster.clone(), stop.clone(), kills.clone());
        std::thread::spawn(move || {
            let mut i = 0;
            let mut waited = 0u64;
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(100));
                waited += 100;
                if waited >= kill_secs as u64 * 1000 {
                    waited = 0;
                    c.kill(i % c.len());
                    kills.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(300));
                    c.restart(i % c.len());
                    i += 1;
                }
            }
        })
    };

    let queue = Arc::new(Mutex::new(jobs.clone()));
    let results: Arc<Mutex<Vec<(Job, End)>>> = Arc::default();
    let t0 = Instant::now();
    let workers: Vec<_> = (0..n_workers)
        .map(|_| {
            let (queue, results, cluster) = (queue.clone(), results.clone(), cluster.clone());
            std::thread::spawn(move || {
                loop {
                    let Some(job) = queue.lock().unwrap().pop() else { return };
                    let end = work(&job, &cluster, Duration::from_secs(180));
                    results.lock().unwrap().push((job, end));
                }
            })
        })
        .collect();
    for w in workers {
        w.join().unwrap();
    }
    stop.store(true, Ordering::SeqCst);
    killer.join().unwrap();
    settler.join().unwrap();
    let took = t0.elapsed();
    provider.settle();
    // Let the background pass finish what the last kills left open.
    std::thread::sleep(Duration::from_secs(4));
    provider.settle();

    // ---- the oracle: the stand-in's own ledger
    let results = results.lock().unwrap();
    let gave_up: Vec<_> = results.iter().filter(|(_, e)| matches!(e, End::GaveUp(_))).collect();
    assert!(
        gave_up.is_empty(),
        "calls that never got an answer: {:?}",
        gave_up.iter().take(5).map(|(j, e)| (&j.rr, e)).collect::<Vec<_>>()
    );
    let mut per_rr: BTreeMap<String, usize> = BTreeMap::new();
    let mut per_pi: BTreeMap<String, i64> = BTreeMap::new();
    for r in provider.refunds().iter().filter(|r| !matches!(r["status"].as_str(), Some("failed" | "canceled"))) {
        *per_rr.entry(r["metadata"]["refund_request"].as_str().unwrap().to_string()).or_default() += 1;
        *per_pi.entry(r["payment_intent"].as_str().unwrap().to_string()).or_default() += r["amount"].as_i64().unwrap();
    }
    for (rr, n) in &per_rr {
        assert_eq!(*n, 1, "{rr}: {n} provider effects for one intent");
    }
    // Per intent: told "done" by any worker means exactly one effect; refused by all means none. (Two workers on one
    // approved call may disagree: the second finds the approval already used and is refused, correctly.)
    let mut told: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for (j, e) in results.iter() {
        let t = told.entry(j.rr.as_str()).or_default();
        match e {
            End::Succeeded => t.0 += 1,
            End::Refused => t.1 += 1,
            End::GaveUp(_) => unreachable!(),
        }
    }
    for (rr, (done, refused)) in &told {
        let effects = per_rr.get(*rr).copied().unwrap_or(0);
        if *done > 0 {
            assert_eq!(effects, 1, "{rr} was reported done but the provider has {effects} effects");
        } else {
            assert_eq!((effects, *refused > 0), (0, true), "{rr} was refused but the provider has an effect");
        }
    }
    for (pi, sum) in &per_pi {
        assert!(*sum <= cap, "{pi}: {sum} units refunded, cap {cap}");
    }
    // An approval-bound refund is made once, or refused by the cap; never twice.
    let approved_done = approvals.iter().filter(|a| per_rr.contains_key(&a.rr)).count();
    assert!(
        approved_done >= approvals.len() / 2,
        "{approved_done} of {} approval-bound refunds were made",
        approvals.len()
    );

    // ---- the store: one use per approval, nothing left unknown
    let mut c = postgres::Client::connect(&db, postgres::NoTls).unwrap();
    let consumed: i64 = c.query_one("SELECT count(*) FROM approvals WHERE state='consumed'", &[]).unwrap().get(0);
    let uses: i64 = c.query_one("SELECT count(*) FROM consumptions", &[]).unwrap().get(0);
    let by: i64 =
        c.query_one("SELECT count(DISTINCT consumed_by) FROM approvals WHERE state='consumed'", &[]).unwrap().get(0);
    assert!(consumed >= approved_done as i64, "{consumed} approvals consumed for {approved_done} approved refunds");
    assert_eq!((consumed, by), (uses, uses), "every consumed approval has one use, by one decision");
    let open: i64 = c
        .query_one("SELECT count(*) FROM intents WHERE ns='enforce' AND state IN ('dispatched','outcome_unknown')", &[])
        .unwrap()
        .get(0);
    assert_eq!(open, 0, "intents still unknown after the provider settled");

    let ok = results.iter().filter(|(_, e)| *e == End::Succeeded).count();
    eprintln!(
        "R15-prod-race: {} jobs ({} intents) over {} replicas, {} workers, {}‰ replies lost, {} replica kills, {:.0}s: {} succeeded, {} refused, {} provider effects, {} replayed by key",
        jobs.len(),
        n_intents,
        n_replicas,
        n_workers,
        loss,
        kills.load(Ordering::SeqCst),
        took.as_secs_f64(),
        ok,
        results.len() - ok,
        per_rr.len(),
        provider.replayed()
    );
    assert!(kills.load(Ordering::SeqCst) >= 1 || took < Duration::from_secs(kill_secs as u64), "the killer ran");
}

/// A rolling upgrade, as far as processes can show it without a cluster: each replica in turn is told to stop (SIGTERM,
/// it drains) and a new one is started, while the others keep serving and the same load runs. Every call completes
/// with one effect. (The Kubernetes `RollingUpdate` itself, in kind, has not been run: see Deferred.)
#[test]
fn replicas_restarted_one_at_a_time_under_load_complete_every_call_once() {
    if !pg::enabled() {
        eprintln!("skipped: set GEO_GUARD_TEST_STORE=postgres (needs Docker) to run this test");
        return;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let provider = Arc::new(StandIn::start(Arc::new(std::sync::atomic::AtomicU64::new(now))));
    provider.faults(|f| f.drop_reply_permille = 50);
    let db = pg::server().new_database();
    let dir = tempfile::tempdir().unwrap();
    let b = bundle(BundleOpts {
        rules: vec![allowlist_rule(), once_rule()],
        intents: vec![intent()],
        ..Default::default()
    });
    let up = Upstream {
        addr: provider.addr.clone(),
        host: HOST.into(),
        ca_file: provider.ca_file.clone(),
        pin: provider.pin.clone(),
        bearer: SECRET_KEY.into(),
    };
    use geo_contracts::Canon;
    let cluster = Arc::new(Cluster::start(3, dir.path(), &db, &up, &b.encode(), ""));
    let stop = Arc::new(AtomicBool::new(false));
    let settler = {
        let (p, stop) = (provider.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(700));
                p.settle();
            }
        })
    };
    let driver = {
        let c = cluster.clone();
        std::thread::spawn(move || drive(&c, 4, Duration::from_secs(16), 30, "roll"))
    };
    std::thread::sleep(Duration::from_secs(2));
    let mut codes = vec![];
    for i in 0..3 {
        codes.push(cluster.terminate(i));
        cluster.restart(i);
        std::thread::sleep(Duration::from_millis(1500));
    }
    let results = driver.join().unwrap();
    stop.store(true, Ordering::SeqCst);
    settler.join().unwrap();
    provider.settle();
    std::thread::sleep(Duration::from_secs(3));
    provider.settle();
    assert!(codes.iter().all(|c| *c == Some(0)), "each replica drained and exited cleanly: {codes:?}");
    let per = one_effect_per_intent(&provider.refunds(), &results);
    assert!(results.iter().all(|(_, e)| *e == End::Succeeded), "every call completed");
    assert_eq!(per.len(), results.len());
    let mut c = postgres::Client::connect(&db, postgres::NoTls).unwrap();
    let open: i64 = c
        .query_one("SELECT count(*) FROM intents WHERE ns='enforce' AND state IN ('dispatched','outcome_unknown')", &[])
        .unwrap()
        .get(0);
    assert_eq!(open, 0);
    eprintln!(
        "R15-prod-race rolling restart: {} calls, {} provider effects, exit codes {codes:?}",
        results.len(),
        per.len()
    );
}
