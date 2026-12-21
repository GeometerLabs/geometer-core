//! Production operations on one machine (M5, ADR-0041): the fail-policy gaps (an unreachable store,
//! a damaged store, an evaluator that panics, a clock that goes back, a provider whose clock differs,
//! an exhausted disk), configuration schema versions, credential rotation without downtime, and a
//! backup restored and checked with geo-verify. The implementer's own tests against the payments double.

mod harness;
use geo_contracts::*;
use geo_guard::engine::{CallCtx, Eval, Evaluator};
use harness::*;
use serde_json::json;
use std::sync::Arc;

fn small(rr: &str) -> serde_json::Value {
    refund("o-1", "5.00", rr)
}

fn with_fail(d: &str, cause: FailCause, action: FailAction) -> G {
    let b = bundle(BundleOpts { fail_policy: vec![fail("*", cause, action)], ..Default::default() });
    start(Opts::new("enforce", d, b))
}

#[test]
fn an_unreachable_store_follows_the_declared_policy() {
    let d = double();
    let g = with_fail(&d, FailCause::StoreUnavailable, FailAction::FailClosed);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-1")).status, 200);
    g.guard.store.simulate_unavailable(true);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-2"));
    assert_eq!(r.status, 503);
    assert!(String::from_utf8_lossy(&r.body).contains("store cannot be used"), "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(effects(&d), 1, "fail-closed: nothing sent");
    let log = std::fs::read_to_string(g.dir.join("fallback-0.log")).unwrap();
    assert!(log.contains("store_unavailable"), "{log}");
    // Declared fail-open: forwarded without protection, and recorded where it can be.
    let open = with_fail(&d, FailCause::StoreUnavailable, FailAction::FailOpen);
    assert_eq!(post(&open.proxy, "tok-py", "/v1/refunds", &small("rr-3")).status, 200);
    open.guard.store.simulate_unavailable(true);
    assert_eq!(post(&open.proxy, "tok-py", "/v1/refunds", &small("rr-4")).status, 200);
    assert_eq!(effects(&d), 3);
    let log = std::fs::read_to_string(open.dir.join("fallback-0.log")).unwrap();
    assert!(log.contains("bypass") && log.contains("fail-open"), "{log}");
    open.guard.store.simulate_unavailable(false);
    assert_eq!(post(&open.proxy, "tok-py", "/v1/refunds", &small("rr-5")).status, 200);
}

#[test]
fn a_damaged_store_is_refused_with_the_fix() {
    let tmp = tempfile::tempdir().unwrap();
    let junk = tmp.path().join("junk.db");
    std::fs::write(&junk, b"this is not a database at all, and certainly not a Guard store".repeat(100)).unwrap();
    let e = geo_guard::store::Store::open(&junk, None).err().unwrap().to_string();
    assert!(e.contains("damaged"), "{e}");
    // A real store with a page overwritten in the middle.
    let p = tmp.path().join("state.db");
    {
        let s = geo_guard::store::Store::open(&p, None).unwrap();
        for i in 0..200 {
            s.set_agent_kill(&format!("agent-{i}"), true, &"x".repeat(200), "owner", 1).unwrap();
        }
    }
    let _ = std::fs::remove_file(tmp.path().join("state.db-wal"));
    let mut b = std::fs::read(&p).unwrap();
    assert!(b.len() > 4 * 4096);
    for x in b[2 * 4096 + 100..3 * 4096].iter_mut() {
        *x = 0xA5;
    }
    std::fs::write(&p, &b).unwrap();
    let e = geo_guard::store::Store::open(&p, None).err().unwrap().to_string();
    assert!(e.contains("damaged") || e.contains("malformed"), "{e}");
}

struct Panics;

impl Evaluator for Panics {
    fn evaluate(&self, _: &PolicyBundle, _: &CallCtx<'_>, _: &[Approval]) -> Vec<Eval> {
        panic!("rule evaluator bug");
    }
}

#[test]
fn an_evaluator_that_panics_is_answered_under_the_declared_policy_at_once() {
    let d = double();
    let b = bundle(BundleOpts { eval_timeout_ms: 30_000, ..Default::default() });
    let mut o = Opts::new("enforce", &d, b);
    o.evaluator = Some(Arc::new(Panics));
    let g = start(o);
    let t0 = std::time::Instant::now();
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-1"));
    assert!(t0.elapsed() < std::time::Duration::from_secs(5), "not left to time out");
    assert_eq!(r.status, 503, "{}", String::from_utf8_lossy(&r.body));
    let dec = g.last();
    assert_eq!(dec.fail_cause, Some(FailCause::EvaluationFailed));
    assert!(dec.reasons.iter().any(|x| x.contains("rule evaluator bug")), "{:?}", dec.reasons);
    assert_eq!(effects(&d), 0);
    // Declared hold: a person can release the exact call.
    let b = bundle(BundleOpts {
        fail_policy: vec![fail("*", FailCause::EvaluationFailed, FailAction::Hold)],
        ..Default::default()
    });
    let mut o = Opts::new("enforce", &d, b);
    o.evaluator = Some(Arc::new(Panics));
    let h = start(o);
    assert_eq!(post(&h.proxy, "tok-py", "/v1/refunds", &small("rr-2")).status, 202);
}

#[test]
fn a_clock_that_goes_back_is_not_trusted() {
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-1")).status, 200);
    g.clock.fetch_sub(60_000, std::sync::atomic::Ordering::SeqCst);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-2"));
    assert_eq!(r.status, 503, "{}", String::from_utf8_lossy(&r.body));
    assert!(String::from_utf8_lossy(&r.body).contains("clock is 60 s behind"));
    // (The refused decision carries the earlier time, so it is found by its cause.)
    assert!(g.decisions().iter().any(|d| d.fail_cause == Some(FailCause::ClockUntrusted)));
    // A small step back is within the tolerance (5 s by default).
    g.advance(57_000);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-3")).status, 200);
    // The high-water mark survives a restart (it is in the store). On Postgres each replica keeps its own check and
    // the database-disciplined clock replaces the shared mark, so there is nothing stored to survive.
    if pg::enabled() {
        return;
    }
    let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
    o.share = Some((g.tmp.clone(), 1));
    o.clock = Arc::new(std::sync::atomic::AtomicU64::new(g.now() - 120_000));
    let restarted = start(o);
    assert_eq!(post(&restarted.proxy, "tok-py", "/v1/refunds", &small("rr-4")).status, 503);
}

#[test]
fn a_provider_whose_clock_differs_is_reported() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let mut w = c.try_clone().unwrap();
            let mut r = std::io::BufReader::new(c);
            if let Ok(Some(_)) = geo_gateway::http::read_request(&mut r) {
                let date = geo_guard::util::http_date(1_800_000_000_000 - 3_600_000);
                let resp = geo_gateway::http::Response {
                    status: 200,
                    headers: vec![("Content-Type".into(), "application/json".into()), ("Date".into(), date)],
                    body: b"{\"id\":\"re_1\"}".to_vec(),
                };
                let _ = geo_gateway::http::write_response(&mut w, &resp);
            }
        }
    });
    let g = start(Opts::new("enforce", &addr, bundle(BundleOpts::default())));
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-1")).status, 200);
    let st = admin_get(&g, "/admin/status");
    assert_eq!(st["health"]["provider_clock_skew_ms"], json!("-3600000"));
    assert!(st["health"]["warnings"].to_string().contains("clock differs"), "{st}");
}

#[test]
fn an_exhausted_disk_follows_the_ledger_full_policy_before_anything_is_written() {
    if pg::enabled() {
        eprintln!(
            "skipped on Postgres: free space is read from the SQLite file's disk; a full Postgres disk is error 53100, mapped to the same StoreError::Full"
        );
        return;
    }
    let d = double();
    let floor = |action: FailAction| {
        let b =
            bundle(BundleOpts { fail_policy: vec![fail("*", FailCause::LedgerFull, action)], ..Default::default() });
        let mut o = Opts::new("enforce", &d, b);
        o.tweak = Some(Box::new(|c| c.min_free_mb = Some(u64::MAX / (1024 * 1024 * 2))));
        start(o)
    };
    let g = floor(FailAction::FailClosed);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-1"));
    assert_eq!(r.status, 503);
    assert!(String::from_utf8_lossy(&r.body).contains("MB free"), "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(effects(&d), 0);
    let st = admin_get(&g, "/admin/status");
    assert!(st["health"]["warnings"].to_string().contains("nearly full"), "{st}");
    let open = floor(FailAction::FailOpen);
    assert_eq!(post(&open.proxy, "tok-py", "/v1/refunds", &small("rr-2")).status, 200);
    assert_eq!(effects(&d), 1);
    assert!(std::fs::read_to_string(open.dir.join("fallback-0.log")).unwrap().contains("bypass"));
}

#[test]
fn configuration_schema_versions_are_migrated_and_newer_ones_refused() {
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    let mut c = g.guard.cfg().as_ref().clone();
    c.schema = Some(geo_guard::config::CONFIG_SCHEMA + 1);
    let e = c.validate().unwrap_err();
    assert!(e.contains("newer Guard"), "{e}");
    // A file from before versions: migrated in place, the earlier file kept, the notes in words.
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("guard.toml");
    std::fs::write(
        &p,
        format!(
            "listen = \"127.0.0.1:0\"\nadmin_listen = \"127.0.0.1:0\"\ndeployment = \"d\"\ntenant = \"acme\"\ntool = \"payments\"\nmode = \"enforce\"\nupstream = \"{d}\"\nstate = \"state.db\"\nbundle = \"bundle.json\"\n\n[[admins]]\nid = \"owner\"\ntoken_sha256 = \"{}\"\n",
            geo_guard::util::sha256_hex(ADMIN)
        ),
    )
    .unwrap();
    let notes = geo_guard::config::migrate_file(&p).unwrap();
    assert!(notes.iter().any(|n| n.contains("schema 1 -> 2")), "{notes:?}");
    assert!(notes.iter().any(|n| n.contains("nobody can approve")), "{notes:?}");
    assert!(std::fs::read_to_string(&p).unwrap().starts_with("schema = 2\n"));
    assert!(tmp.path().join("guard.toml.schema1.bak").exists());
    let again = geo_guard::config::migrate_file(&p).unwrap();
    assert!(again[0].contains("nothing changed"));
    // A configuration from a newer Guard is refused, not misread.
    std::fs::write(&p, std::fs::read_to_string(&p).unwrap().replace("schema = 2", "schema = 9")).unwrap();
    assert!(geo_guard::config::Config::load(&p).unwrap_err().contains("newer Guard"));
}

#[test]
fn admin_and_agent_credentials_rotate_without_downtime() {
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    // Admin: issue a new credential, check it works, then retire the configured one at once.
    let r = admin_post(&g, "/admin/credentials", &json!({"kind": "admin", "subject": "owner", "note": "rotation"}));
    let new_admin = body(&r)["token"].as_str().unwrap().to_string();
    let st =
        send(&g.admin, "GET", "/admin/status", &[("Authorization", &format!("Bearer {new_admin}"))], None).unwrap();
    assert_eq!(st.status, 200);
    let r = send(
        &g.admin,
        "POST",
        "/admin/credentials/retire-static",
        &[("Authorization", &format!("Bearer {new_admin}"))],
        Some(&json!({"kind": "admin", "subject": "owner"})),
    )
    .unwrap();
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let old = send(&g.admin, "GET", "/admin/status", &[("Authorization", &format!("Bearer {ADMIN}"))], None).unwrap();
    assert!(
        old.status == 401 || old.status == 403,
        "the old admin credential no longer operates the Guard: {}",
        old.status
    );
    // Agent: a new credential, the configured one retired after a one-minute overlap. Calls keep
    // working throughout with either credential, and only the new one after the overlap.
    let auth = |t: &str| format!("Bearer {t}");
    let r = send(
        &g.admin,
        "POST",
        "/admin/credentials",
        &[("Authorization", &auth(&new_admin))],
        Some(&json!({"kind": "agent", "subject": "agent-py"})),
    )
    .unwrap();
    let new_agent = body(&r)["token"].as_str().unwrap().to_string();
    let r = send(
        &g.admin,
        "POST",
        "/admin/credentials/retire-static",
        &[("Authorization", &auth(&new_admin))],
        Some(&json!({"kind": "agent", "subject": "agent-py", "after_seconds": 60})),
    )
    .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-1")).status, 200, "old, during the overlap");
    assert_eq!(post(&g.proxy, &new_agent, "/v1/refunds", &small("rr-2")).status, 200, "new");
    g.advance(61_000);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-3")).status, 401, "old, after the overlap");
    assert_eq!(post(&g.proxy, &new_agent, "/v1/refunds", &small("rr-4")).status, 200);
    assert_eq!(post(&g.proxy, "tok-ts", "/v1/refunds", &small("rr-5")).status, 200, "other agents unaffected");
    assert_eq!(effects(&d), 4);
}

#[test]
fn a_backup_is_restored_and_checked_with_geo_verify() {
    if pg::enabled() {
        eprintln!(
            "skipped on Postgres: the backup of a Guard on Postgres is the database's own (see pg_store.rs for the wording)"
        );
        return;
    }
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    for i in 0..3 {
        assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small(&format!("rr-{i}"))).status, 200);
    }
    let bk = tempfile::tempdir().unwrap();
    let to = bk.path().join("b1");
    let r = admin_post(&g, "/admin/backup", &json!({"to": to.to_string_lossy()}));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let m = body(&r);
    assert_eq!(m["verification"]["result"], json!("VERIFIED"), "{m}");
    assert!(to.join("state.db").exists() && to.join("anchor.json").exists() && to.join("evidence-pack.json").exists());
    // A non-empty target is refused.
    assert_eq!(admin_post(&g, "/admin/backup", &json!({"to": to.to_string_lossy()})).status, 409);
    // Work after the backup, then the store is lost: restore into a stopped Guard's place.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-after")).status, 200);
    let decisions_before = g.guard.store.count_decisions().unwrap();
    let cfg = g.guard.cfg().as_ref().clone();
    // A tampered backup is refused before anything is touched.
    let bad = bk.path().join("b-bad");
    std::fs::create_dir_all(&bad).unwrap();
    for e in std::fs::read_dir(&to).unwrap().flatten() {
        if e.path().is_file() {
            std::fs::copy(e.path(), bad.join(e.file_name())).unwrap();
        }
    }
    let src = to.join("evidence");
    copy(&src, &bad.join("evidence"));
    let mut a = std::fs::read(bad.join("anchor.json")).unwrap();
    a[10] ^= 1;
    std::fs::write(bad.join("anchor.json"), a).unwrap();
    assert!(geo_guard::backup::restore(&cfg, &bad, g.now()).unwrap_err().contains("changed since the backup"));
    let out = geo_guard::backup::restore(&cfg, &to, g.now()).unwrap();
    assert_eq!(out["verification"]["result"], json!("VERIFIED"), "{out}");
    assert_eq!(out["store_schema"], json!(geo_guard::store::SCHEMA_VERSION));
    let restored = geo_guard::store::Store::open(&cfg.state, None).unwrap();
    assert!(restored.count_decisions().unwrap() < decisions_before, "the call after the backup is not in it");
    assert!(
        std::fs::read_dir(g.dir.clone())
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains("before-restore"))
    );
    // The standalone check of a backup folder.
    let r = geo_guard::backup::verify_pack_files(&to.join("evidence-pack.json"), &to.join("anchor.json")).unwrap();
    assert_eq!(r.exit_code(), 0);
}

fn copy(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        if e.path().is_dir() {
            copy(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

#[test]
fn a_replica_behind_another_is_not_refused_after_a_restart() {
    let d = double();
    let replica = |n: u32, id: &'static str, share: Option<Arc<tempfile::TempDir>>, at: u64| {
        let mut o = Opts::new("enforce", &d, bundle(BundleOpts::default()));
        if let Some(t) = share {
            o.share = Some((t, n));
        }
        o.clock = Arc::new(std::sync::atomic::AtomicU64::new(at));
        o.tweak = Some(Box::new(move |c| c.replica_id = Some(id.into())));
        start(o)
    };
    let a = replica(0, "a", None, 1_800_000_000_000 + 120_000);
    assert_eq!(post(&a.proxy, "tok-py", "/v1/refunds", &small("rr-1")).status, 200);
    // Replica b's clock is two minutes behind a's reading: before the fix its restart was refused.
    let b = replica(1, "b", Some(a.tmp.clone()), 1_800_000_000_000);
    assert_eq!(post(&b.proxy, "tok-py", "/v1/refunds", &small("rr-2")).status, 200);
    // b's own mark still guards b: its clock stepping back is not trusted, also after a restart.
    if pg::enabled() {
        return; // no shared mark on Postgres: each replica checks its own clock in memory
    }
    let b2 = replica(2, "b", Some(a.tmp.clone()), 1_800_000_000_000 - 60_000);
    assert_eq!(post(&b2.proxy, "tok-py", "/v1/refunds", &small("rr-3")).status, 503);
}
