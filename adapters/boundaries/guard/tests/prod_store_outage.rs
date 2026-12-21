//! R15-prod-store-outage (ADR-0052 slice 11): the shared database goes away while Guards are taking calls, in the
//! ways a database goes away, and a failover from a primary to a synchronous standby. Real `geo-guard` processes, one
//! PostgreSQL container of the test's own per scenario, the stand-in provider's ledger as the oracle.
//!
//! - **Stopped, paused, partitioned** (the relay swallows traffic): the declared policy for the refund operation when
//!   the store is unavailable is fail-closed, so once calls in flight have finished the provider sees no new request
//!   while the database is down; when it is back every call completes, with one effect per intent.
//! - **Failover**: the primary is killed, the standby (synchronous replication) is promoted, the relay is pointed at
//!   it; every refund an agent was told succeeded has one effect, none has two, and the new primary has a record of
//!   every effect.
//!
//! Needs Docker. `GEO_GUARD_TEST_STORE=postgres cargo test -p geo-guard --features test-hooks --test prod_store_outage`.

mod harness;
mod standin;
use harness::prod::*;
use harness::*;
use standin::{HOST, SECRET_KEY, StandIn};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static SERIAL: Mutex<()> = Mutex::new(());

fn enabled() -> bool {
    if !pg::enabled() {
        eprintln!("skipped: set GEO_GUARD_TEST_STORE=postgres (needs Docker) to run this test");
    }
    pg::enabled()
}

fn provider() -> (Arc<StandIn>, Upstream) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let p = Arc::new(StandIn::start(Arc::new(std::sync::atomic::AtomicU64::new(now))));
    let up = Upstream {
        addr: p.addr.clone(),
        host: HOST.into(),
        ca_file: p.ca_file.clone(),
        pin: p.pin.clone(),
        bearer: SECRET_KEY.into(),
    };
    (p, up)
}

fn bundle_bytes() -> Vec<u8> {
    use geo_contracts::Canon;
    use geo_contracts::{FailAction, FailCause};
    bundle(BundleOpts {
        rules: vec![allowlist_rule(), once_rule()],
        intents: vec![intent()],
        // Declared, not left to the default: with the store down a refund is refused.
        fail_policy: vec![fail("refund", FailCause::StoreUnavailable, FailAction::FailClosed)],
        ..Default::default()
    })
    .encode()
}

fn settle_in_background(p: &Arc<StandIn>, stop: &Arc<std::sync::atomic::AtomicBool>) -> std::thread::JoinHandle<()> {
    let (p, stop) = (p.clone(), stop.clone());
    std::thread::spawn(move || {
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(700));
            p.settle();
        }
    })
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    Stopped,
    Paused,
    Partitioned,
}

fn outage(fault: Fault) {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let name = format!("geo-outage-{}-{:?}", std::process::id(), fault).to_lowercase();
    let db = Pg::start(&name, None, true, &["-c", "fsync=off", "-c", "max_connections=200"]);
    db.wait_ready();
    let relay = PgRelay::start(&format!("127.0.0.1:{}", db.host_port()));
    let (p, up) = provider();
    let dir = tempfile::tempdir().unwrap();
    let cluster = Arc::new(Cluster::start(2, dir.path(), &db_url_for(&relay.addr), &up, &bundle_bytes(), ""));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let settler = settle_in_background(&p, &stop);

    let driver = {
        let c = cluster.clone();
        std::thread::spawn(move || drive(&c, 4, Duration::from_secs(14), 40, "out"))
    };
    std::thread::sleep(Duration::from_secs(3));
    let before = p.executed();
    assert!(before > 0, "calls were flowing before the fault");
    match fault {
        Fault::Stopped => {
            db.stop();
            relay.sever();
        }
        Fault::Paused => {
            db.pause();
            relay.sever();
        }
        Fault::Partitioned => relay.set_mode(BLACKHOLE),
    }
    // Calls already past admission finish (the provider timeout is 2 s); after that nothing may be sent.
    std::thread::sleep(Duration::from_millis(3_200));
    let quiet_from = p.executed();
    std::thread::sleep(Duration::from_secs(3));
    let quiet_to = p.executed();
    assert_eq!(
        quiet_from,
        quiet_to,
        "{fault:?}: the provider received {} requests while the store was down",
        quiet_to - quiet_from
    );
    match fault {
        Fault::Stopped => {
            db.start_again();
            db.wait_ready();
            relay.set_target(&format!("127.0.0.1:{}", db.host_port()));
        }
        Fault::Paused => db.unpause(),
        Fault::Partitioned => relay.set_mode(PASS),
    }
    let results = driver.join().unwrap();
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    settler.join().unwrap();
    p.settle();
    std::thread::sleep(Duration::from_secs(3));
    p.settle();
    let per_rr = one_effect_per_intent(&p.refunds(), &results);
    assert!(per_rr.len() > before / 2, "work went on after the outage");
    // Everything settled afterwards: no intent is left unknown, no decision left open.
    let open = db.psql("SELECT count(*) FROM intents WHERE ns='enforce' AND state IN ('dispatched','outcome_unknown')");
    assert_eq!(open, "0", "{fault:?}: intents still unknown after the store came back");
    let refused = results.iter().filter(|(_, e)| *e == End::Refused).count();
    eprintln!(
        "R15-prod-store-outage {fault:?}: {} intents told, {} refused, {} provider effects, none received while the store was down",
        results.len(),
        refused,
        per_rr.len()
    );
}

fn db_url_for(addr: &str) -> String {
    format!("postgres://postgres:geometer@{addr}/postgres")
}

#[test]
fn a_stopped_database_refuses_new_work_sends_nothing_and_everything_settles_when_it_returns() {
    if enabled() {
        outage(Fault::Stopped);
    }
}

#[test]
fn a_paused_database_refuses_new_work_sends_nothing_and_everything_settles_when_it_returns() {
    if enabled() {
        outage(Fault::Paused);
    }
}

#[test]
fn a_partitioned_database_refuses_new_work_sends_nothing_and_everything_settles_when_it_returns() {
    if enabled() {
        outage(Fault::Partitioned);
    }
}

#[test]
fn a_failover_to_a_synchronous_standby_loses_no_admitted_call_and_repeats_none() {
    if !enabled() {
        return;
    }
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let tag = format!("geo-fo-{}", std::process::id());
    let net = Net::create(&tag);
    let primary = Pg::start(
        &format!("{tag}-primary"),
        Some(&net.0),
        true,
        &[
            "-c",
            "wal_level=replica",
            "-c",
            "max_wal_senders=5",
            "-c",
            "fsync=off",
            "-c",
            "max_connections=200",
            "-c",
            "listen_addresses=*",
        ],
    );
    primary.wait_ready();
    primary.psql("ALTER SYSTEM SET password_encryption='scram-sha-256'");
    // Let the standby connect for replication from the test network.
    let hba = "echo 'host replication all all scram-sha-256' >> \"$PGDATA/pg_hba.conf\"";
    assert!(
        std::process::Command::new("docker").args(["exec", &primary.name, "sh", "-c", hba]).status().unwrap().success()
    );
    primary.psql("SELECT pg_reload_conf()");
    // The standby: a base backup of the primary, then a server in recovery. Its own container, own anonymous volume.
    let sname = format!("{tag}-standby");
    let script = format!(
        "until pg_isready -h {tag}-primary -U postgres; do sleep 1; done; \
         rm -rf /var/lib/postgresql/data/* ; chown postgres:postgres /var/lib/postgresql/data; chmod 700 /var/lib/postgresql/data; \
         su-exec postgres pg_basebackup -D /var/lib/postgresql/data -R -X stream -d 'host={tag}-primary user=postgres password=geometer application_name=standby1' && \
         exec su-exec postgres postgres -c hot_standby=on -c fsync=off -c max_connections=200 -c listen_addresses=*"
    );
    let o = std::process::Command::new("docker")
        .args([
            "run",
            "-d",
            "--name",
            &sname,
            "--network",
            &net.0,
            "-p",
            "127.0.0.1::5432",
            "--entrypoint",
            "sh",
            Pg::IMAGE,
            "-c",
            &script,
        ])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let standby = Pg { name: sname, network: Some(net.0.clone()) };
    for _ in 0..150 {
        if primary.psql("SELECT count(*) FROM pg_stat_replication WHERE application_name='standby1'") == "1" {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    primary.psql("ALTER SYSTEM SET synchronous_standby_names='standby1'");
    primary.psql("SELECT pg_reload_conf()");
    for _ in 0..50 {
        if primary.psql("SELECT sync_state FROM pg_stat_replication WHERE application_name='standby1'") == "sync" {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(
        primary.psql("SELECT sync_state FROM pg_stat_replication WHERE application_name='standby1'"),
        "sync",
        "the standby is synchronous"
    );
    let relay = PgRelay::start(&format!("127.0.0.1:{}", primary.host_port()));
    let (p, up) = provider();
    let dir = tempfile::tempdir().unwrap();
    let cluster = Arc::new(Cluster::start(2, dir.path(), &db_url_for(&relay.addr), &up, &bundle_bytes(), ""));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let settler = settle_in_background(&p, &stop);
    let driver = {
        let c = cluster.clone();
        std::thread::spawn(move || drive(&c, 4, Duration::from_secs(18), 40, "fo"))
    };
    std::thread::sleep(Duration::from_secs(4));
    let before = p.executed();
    assert!(before > 0);
    // The primary dies; the standby is promoted; the Guards' address now leads to it.
    primary.kill();
    relay.sever();
    standby.psql("SELECT pg_promote()");
    for _ in 0..100 {
        if standby.psql("SELECT pg_is_in_recovery()") == "f" {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(standby.psql("SELECT pg_is_in_recovery()"), "f", "the standby was promoted");
    relay.set_target(&format!("127.0.0.1:{}", standby.host_port()));
    let results = driver.join().unwrap();
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    settler.join().unwrap();
    p.settle();
    std::thread::sleep(Duration::from_secs(3));
    p.settle();
    let per_rr = one_effect_per_intent(&p.refunds(), &results);
    assert!(per_rr.len() > before, "work continued on the promoted standby");
    // The new primary has a record of every effect the provider made: nothing admitted was lost in the failover.
    let recorded: usize = standby.psql("SELECT count(*) FROM intents WHERE ns='enforce'").parse().unwrap();
    assert!(
        recorded >= per_rr.len(),
        "the promoted standby knows {recorded} intents, the provider made {}",
        per_rr.len()
    );
    assert_eq!(
        standby.psql("SELECT count(*) FROM intents WHERE ns='enforce' AND state IN ('dispatched','outcome_unknown')"),
        "0"
    );
    eprintln!(
        "R15-prod-store-outage failover: {} intents told, {} provider effects, {recorded} intents on the promoted standby",
        results.len(),
        per_rr.len()
    );
    drop(primary);
    drop(standby);
}
