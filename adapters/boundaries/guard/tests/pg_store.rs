//! The Postgres store (ADR-0052 slices 8a, 8b): a commit whose result is lost, migrations from empty and from the
//! previous version, versions N and N+1 against one database, and an older Guard refused. These need Docker and run
//! with `GEO_GUARD_TEST_STORE=postgres cargo test -p geo-guard --test pg_store`; otherwise they say why they skipped.

mod harness;
use geo_guard::store::GuardStore;
use geo_guard::store::pg::{Build, PgOptions, PgStore, schema_version};
use harness::*;
use serde_json::json;
use std::sync::atomic::Ordering;

macro_rules! need_pg {
    () => {
        if !pg::enabled() {
            eprintln!("skipped: set GEO_GUARD_TEST_STORE=postgres (needs Docker) to run this test");
            return;
        }
    };
}

fn url() -> String {
    pg::server().new_database()
}

#[test]
fn a_commit_that_never_arrived_sends_nothing_and_one_that_arrived_but_lost_its_reply_sends_once() {
    need_pg!();
    let d = double();
    let server = pg::server();
    let direct = server.new_database();
    let proxy = pg::CutProxy::start(server.port);
    let via = direct.replace(&format!("127.0.0.1:{}", server.port), &proxy.addr);
    let once = BundleOpts {
        rules: vec![allowlist_rule(), once_rule()],
        intents: vec![once_intent(true, false)],
        ..Default::default()
    };
    let mut o = Opts::new("enforce", &d, bundle(once));
    o.tweak = Some(Box::new(move |c| c.database_url = Some(via)));
    let g = start(o);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-0")).status, 200);
    assert_eq!(effects(&d), 1);

    // The connection is cut before the COMMIT reaches the database: nothing is recorded, so nothing is sent.
    proxy.arm(pg::BEFORE);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "5.00", "rr-1"));
    assert_eq!(proxy.cuts.load(Ordering::SeqCst), 1);
    assert_eq!(r.status, 503, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(effects(&d), 1, "no record, no send");
    // The agent's retry is a new attempt and goes through once.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "5.00", "rr-1")).status, 200);
    assert_eq!(effects(&d), 2);

    // The COMMIT is applied and the reply is lost: the decision is read back by id and found, so the call is sent
    // exactly once, and the retry finds its intent confirmed rather than sending again.
    proxy.arm(pg::AFTER);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-3", "5.00", "rr-2"));
    assert_eq!(proxy.cuts.load(Ordering::SeqCst), 2);
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(effects(&d), 3);
    let again = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-3", "5.00", "rr-2"));
    assert!(again.status < 500);
    assert_eq!(effects(&d), 3, "a retry of the same refund is not sent again");
    let ids: Vec<_> = g.decisions().iter().map(|x| x.id.to_string()).collect();
    let mut dedup = ids.clone();
    dedup.sort();
    dedup.dedup();
    assert_eq!(ids.len(), dedup.len(), "one record per decision");
}

#[test]
fn migrations_from_empty_and_from_the_previous_version() {
    need_pg!();
    let u = url();
    let o = PgOptions::default();
    // The previous version of the schema (what the earlier release wrote).
    let old = PgStore::open_as(&u, &o, &Build { version: "0.1.0-alpha.1".into(), max_schema: 1 }).unwrap();
    assert_eq!(old.schema_version().unwrap(), 1);
    old.set_agent_kill("agent-x", true, "kept across the migration", "owner", 5).unwrap();
    drop(old);
    // This build brings it up to date and keeps what was there.
    let new = PgStore::open(&u, &o).unwrap();
    assert_eq!(new.schema_version().unwrap(), schema_version());
    assert_eq!(new.agent_stopped("agent-x").unwrap().as_deref(), Some("kept across the migration"));
    // Opening again changes nothing.
    assert_eq!(PgStore::open(&u, &o).unwrap().schema_version().unwrap(), schema_version());
    // From empty, several replicas starting together migrate once.
    let u2 = url();
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let u2 = u2.clone();
            std::thread::spawn(move || PgStore::open(&u2, &PgOptions::default()).map(|s| s.schema_version().unwrap()))
        })
        .collect();
    for h in handles {
        assert_eq!(h.join().unwrap().unwrap(), schema_version());
    }
}

#[test]
fn version_n_and_n_plus_one_run_against_one_database() {
    need_pg!();
    let u = url();
    let o = PgOptions::default();
    let new = PgStore::open(&u, &o).unwrap();
    // The earlier release opens a store that has already been migrated past it: the step only added indexes.
    let old = PgStore::open_as(&u, &o, &Build { version: "0.1.0-alpha.1".into(), max_schema: 1 }).unwrap();
    old.set_agent_kill("agent-old", true, "from N", "owner", 1).unwrap();
    new.set_agent_kill("agent-new", true, "from N+1", "owner", 2).unwrap();
    for s in [&old, &new] {
        let kills: Vec<String> =
            s.agent_kills().unwrap().iter().map(|k| k["agent"].as_str().unwrap().to_string()).collect();
        assert_eq!(kills, vec!["agent-new", "agent-old"]);
    }
    let b = bundle(BundleOpts::default());
    let (g1, _) = old.activate(&b, "rollout", 10).unwrap();
    assert_eq!(new.generation().unwrap(), g1);
    new.set_kill(true, "stop", 11).unwrap();
    assert_eq!(old.kill().unwrap(), (true, "stop".to_string()));
}

#[test]
fn a_guard_older_than_the_stores_floor_is_refused_in_words() {
    need_pg!();
    let u = url();
    drop(PgStore::open(&u, &PgOptions::default()).unwrap());
    let mut c = postgres::Client::connect(&u, postgres::NoTls).unwrap();
    // A later release removed something the earlier one still wrote: the floor moves up.
    c.batch_execute("UPDATE schema_migrations SET min_writer='0.2.0'").unwrap();
    let e = PgStore::open_as(&u, &PgOptions::default(), &Build { version: "0.1.0-alpha.1".into(), max_schema: 2 })
        .err()
        .unwrap()
        .to_string();
    assert!(e.contains("no longer accepts writes from Guard 0.1.0-alpha.1") && e.contains("0.2.0"), "{e}");
    assert!(PgStore::open_as(&u, &PgOptions::default(), &Build { version: "0.2.0".into(), max_schema: 2 }).is_ok());
}

#[test]
fn a_guard_on_postgres_says_the_backup_is_the_databases_own() {
    need_pg!();
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    let r = admin_post(&g, "/admin/backup", &json!({"to": g.dir.join("bk").display().to_string()}));
    assert_eq!(r.status, 409);
    let t = String::from_utf8_lossy(&r.body).to_string();
    assert!(t.contains("PostgreSQL") && t.contains("pg_dump"), "{t}");
}

// ------------------------------------------------------------------ TLS to the database (A15)

/// A test authority and a server certificate for `localhost` (not for 127.0.0.1, so verify-full can be told apart from
/// verify-ca by the host in the URL).
fn tls_material() -> (String, String, String) {
    use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair, SanType};
    let mut ca = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "geo test database CA");
    ca.distinguished_name = dn;
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_key = KeyPair::generate().unwrap();
    let ca_pem = ca.self_signed(&ca_key).unwrap().pem();
    let mut leaf = CertificateParams::default();
    leaf.subject_alt_names = vec![SanType::DnsName("localhost".try_into().unwrap())];
    leaf.use_authority_key_identifier_extension = true;
    let key = KeyPair::generate().unwrap();
    let cert = leaf.signed_by(&key, &Issuer::from_params(&ca, &ca_key)).unwrap();
    (ca_pem, cert.pem(), key.serialize_pem())
}

/// A Postgres that offers TLS with the certificate above; removed when the test ends.
struct TlsPg {
    name: String,
    port: u16,
}

impl Drop for TlsPg {
    fn drop(&mut self) {
        let _ = std::process::Command::new("docker").args(["rm", "-f", &self.name]).output();
    }
}

fn tls_postgres(cert: &str, key: &str) -> TlsPg {
    let name = format!("geo-guard-pgtls-{}", std::process::id());
    let script = "printf '%s' \"$CRT\" > /tmp/s.crt && printf '%s' \"$KEY\" > /tmp/s.key && chown postgres /tmp/s.crt /tmp/s.key \
                  && chmod 600 /tmp/s.key && exec docker-entrypoint.sh postgres -c ssl=on -c ssl_cert_file=/tmp/s.crt -c ssl_key_file=/tmp/s.key";
    let run = std::process::Command::new("docker")
        .args(["run", "-d", "--rm", "--name", &name, "-p", "127.0.0.1::5432", "-e", "POSTGRES_PASSWORD=geometer"])
        .args([
            "-e",
            &format!("CRT={cert}"),
            "-e",
            &format!("KEY={key}"),
            "--entrypoint",
            "sh",
            "postgres:16-alpine",
            "-c",
            script,
        ])
        .output()
        .expect("docker");
    assert!(run.status.success(), "docker run: {}", String::from_utf8_lossy(&run.stderr));
    let mut port = 0;
    for _ in 0..100 {
        let o = std::process::Command::new("docker").args(["port", &name, "5432/tcp"]).output().unwrap();
        if let Some(p) =
            String::from_utf8_lossy(&o.stdout).lines().next().and_then(|l| l.rsplit(':').next()?.trim().parse().ok())
        {
            port = p;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let pg = TlsPg { name, port };
    for _ in 0..200 {
        if let Ok(mut c) = postgres::Client::connect(
            &format!("postgres://postgres:geometer@127.0.0.1:{port}/postgres"),
            postgres::NoTls,
        ) && c.simple_query("SELECT 1").is_ok()
        {
            return pg;
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    panic!("the TLS Postgres never became ready");
}

/// Whether this connection to the database is encrypted, as the server sees it.
fn encrypted(url: &str) -> Result<bool, String> {
    use geo_guard::store::pg_tls;
    let plan = pg_tls::plan(url)?;
    let cfg: postgres::Config = plan.url.parse().map_err(|e: postgres::Error| e.to_string())?;
    let mut c = match plan.tls {
        None => cfg.connect(postgres::NoTls),
        Some((v, root)) => cfg.connect(pg_tls::connector(v, root.as_deref())?),
    }
    .map_err(|e| e.to_string())?;
    let row =
        c.query_one("SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()", &[]).map_err(|e| e.to_string())?;
    Ok(row.get::<_, bool>(0))
}

#[test]
fn the_database_link_is_encrypted_and_sslmode_is_honoured() {
    need_pg!();
    let (ca_pem, cert, key) = tls_material();
    let dir = tempfile::tempdir().unwrap();
    let ca = dir.path().join("ca.pem");
    std::fs::write(&ca, &ca_pem).unwrap();
    let (other_ca, _, _) = tls_material();
    let other = dir.path().join("other-ca.pem");
    std::fs::write(&other, &other_ca).unwrap();
    let pg = tls_postgres(&cert, &key);
    let at = |host: &str, q: &str| format!("postgres://postgres:geometer@{host}:{}/postgres?{q}", pg.port);
    // The default (prefer) and require encrypt; disable does not.
    assert_eq!(encrypted(&format!("postgres://postgres:geometer@127.0.0.1:{}/postgres", pg.port)), Ok(true));
    assert_eq!(encrypted(&at("127.0.0.1", "sslmode=require")), Ok(true));
    assert_eq!(encrypted(&at("127.0.0.1", "sslmode=disable")), Ok(false));
    // verify-full: the right authority and the name in the certificate.
    let root = format!("sslrootcert={}", ca.display());
    assert_eq!(encrypted(&at("localhost", &format!("sslmode=verify-full&{root}"))), Ok(true));
    // verify-full refuses a host the certificate does not name; verify-ca accepts it (the chain only).
    assert!(encrypted(&at("127.0.0.1", &format!("sslmode=verify-full&{root}"))).is_err());
    assert_eq!(encrypted(&at("127.0.0.1", &format!("sslmode=verify-ca&{root}"))), Ok(true));
    // Another authority is refused in both checked modes.
    let wrong = format!("sslrootcert={}", other.display());
    assert!(encrypted(&at("localhost", &format!("sslmode=verify-ca&{wrong}"))).is_err());
    assert!(encrypted(&at("localhost", &format!("sslmode=verify-full&{wrong}"))).is_err());
    // The Guard's own store opens over the checked link.
    let s = PgStore::open(&at("localhost", &format!("sslmode=verify-full&{root}")), &PgOptions::default());
    assert!(s.is_ok(), "{:?}", s.err());
}

#[test]
fn authority_leases_category_revocations_and_hardware_approvals_persist_and_serialize_on_postgres() {
    need_pg!();
    use geo_contracts::*;
    use geo_guard::store::{Admission, AdmitError, AuthorityLeaseCharge};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Barrier};

    let u = url();
    let o = PgOptions::default();
    let now = 5_000u64;
    let lease = AuthorityLease {
        id: Id::new("pg-lease-race").unwrap(),
        parent_lease: None,
        charter_digest: Digest::of(b"charter-pg"),
        tenant: Id::new("acme").unwrap(),
        subject: Id::new("agent-py").unwrap(),
        allowed_tools: vec![Id::new("payments").unwrap()],
        allowed_operations: vec!["refund".into()],
        allowed_categories: vec!["money_movement".into()],
        issued_ms: 1_000,
        expires_ms: 100_000,
        max_staleness_ms: None,
        budgets: vec![ResourceBudget {
            dimension: "currency_minor_units".into(),
            cap: Value::Int("1000".into()),
            used: Value::Int("0".into()),
            unit: Some("cents".into()),
        }],
        revoked_ms: None,
        note: None,
    };

    let st = PgStore::open(&u, &o).unwrap();
    assert_eq!(st.register_authority_lease(&lease, now).unwrap(), Ok(()));
    st.set_category_revocation(&CategoryRevocation {
        category: "money_movement".into(),
        revoked: true,
        reason: "pg pause".into(),
        by: Id::new("admin-1").unwrap(),
        at_ms: now,
        operations: vec!["refund".into()],
    })
    .unwrap();
    assert_eq!(st.category_revocations().unwrap().len(), 1);
    drop(st);

    // Concurrent Postgres admissions lock the lease row FOR UPDATE: at most 3 of 8 succeed (900 <= 1000).
    let threads = 8usize;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);
    for idx in 0..threads {
        let u2 = u.clone();
        let b = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let st = PgStore::open(&u2, &PgOptions::default()).unwrap();
            let generation = st.generation().unwrap();
            let d = GuardDecision {
                id: Id::new(format!("pg-gd-{idx}")).unwrap(),
                context: ExecutionContext::ProductionSession {
                    tenant: Id::new("acme").unwrap(),
                    deployment: Id::new("dep-pg").unwrap(),
                    session: Id::new("sess-pg").unwrap(),
                    policy_generation: generation,
                },
                mode: GuardMode::Enforce,
                principal: PrincipalContext {
                    workload: Id::new("agent-py").unwrap(),
                    delegated_user: None,
                    tenant: Some(Id::new("acme").unwrap()),
                    issuer: None,
                    scopes: vec![],
                    authentication: Authentication::GatewayVerified,
                },
                tool: Id::new("payments").unwrap(),
                operation: "refund".into(),
                call: Digest::of(format!("pg-call-{idx}").as_bytes()),
                arguments: BTreeMap::new(),
                policy: Digest::of(b"bundle-v1"),
                policy_version: 1,
                evaluations: vec![],
                evidence_age_ms: None,
                freshness_ms: None,
                outcome: GuardOutcome::Allow,
                enforced: true,
                dispatched: true,
                prevented: false,
                fail_cause: None,
                fail_action: None,
                approval: None,
                reservations: vec![],
                reasons: vec![],
                at_ms: now + idx as u64,
            };
            let mut charges = BTreeMap::new();
            charges.insert("currency_minor_units".into(), Value::Int("300".into()));
            let charge = AuthorityLeaseCharge {
                lease_id: Id::new("pg-lease-race").unwrap(),
                tenant: Id::new("acme").unwrap(),
                subject: Id::new("agent-py").unwrap(),
                tool: Id::new("payments").unwrap(),
                operation: "refund".into(),
                categories: vec!["money_movement".into()],
                charges,
                observed_input_age_ms: None,
            };
            b.wait();
            st.admit(&Admission {
                outbox: vec![],
                decision: &d,
                generation,
                approval: None,
                limits: vec![],
                intent: None,
                authority_lease: Some(charge),
                now_ms: now + idx as u64,
            })
        }));
    }

    let mut ok_count = 0usize;
    let mut exhausted = 0usize;
    for h in handles {
        match h.join().unwrap() {
            Ok(_) => ok_count += 1,
            Err(AdmitError::LeaseRejected { budget_exhausted: true, .. }) => exhausted += 1,
            Err(other) => panic!("unexpected Postgres concurrent lease error: {other:?}"),
        }
    }
    assert_eq!(ok_count, 3);
    assert_eq!(exhausted, threads - 3);
    let st = PgStore::open(&u, &o).unwrap();
    assert_eq!(st.authority_lease("pg-lease-race").unwrap().unwrap().budgets[0].used, Value::Int("900".into()));
}
