//! A PostgreSQL server for the tests that run on the shared store (`GEO_GUARD_TEST_STORE=postgres`): the official
//! image (pinned as in recipes/services/postgres.toml), started once per test process with `docker run`, one database
//! per Guard (replicas share one), removed when the test process ends (a watcher removes the container even if the
//! process is killed).
#![allow(dead_code)]

use std::process::Command;
use std::sync::OnceLock;

const IMAGE: &str = "postgres:16-alpine";

pub struct Server {
    pub name: String,
    pub port: u16,
}

/// Whether the tests should run on Postgres.
pub fn enabled() -> bool {
    std::env::var("GEO_GUARD_TEST_STORE").is_ok_and(|v| v == "postgres")
}

static SERVER: OnceLock<Server> = OnceLock::new();

pub fn server() -> &'static Server {
    SERVER.get_or_init(|| {
        let name = format!("geo-guard-pg-{}", std::process::id());
        let run = Command::new("docker")
            .args([
                "run",
                "-d",
                "--rm",
                "--name",
                &name,
                "-p",
                "127.0.0.1::5432",
                "-e",
                "POSTGRES_PASSWORD=geometer",
                IMAGE,
            ])
            .args(["-c", "fsync=off", "-c", "max_connections=400", "-c", "synchronous_commit=off"])
            .output()
            .expect("docker");
        assert!(run.status.success(), "docker run: {}", String::from_utf8_lossy(&run.stderr));
        // Remove the container when this process ends, however it ends.
        let script = format!(
            "while kill -0 {} 2>/dev/null; do sleep 2; done; docker rm -f {name} >/dev/null 2>&1",
            std::process::id()
        );
        let _ = Command::new("sh")
            .args(["-c", &script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        let port = loop_until(|| {
            let o = Command::new("docker").args(["port", &name, "5432/tcp"]).output().ok()?;
            String::from_utf8_lossy(&o.stdout).lines().next()?.rsplit(':').next()?.trim().parse::<u16>().ok()
        });
        let server = Server { name, port };
        for _ in 0..200 {
            if let Ok(mut c) = postgres::Client::connect(&server.admin_url(), postgres::NoTls)
                && c.simple_query("SELECT 1").is_ok()
            {
                return server;
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        panic!("Postgres never became ready");
    })
}

fn loop_until<T>(mut f: impl FnMut() -> Option<T>) -> T {
    for _ in 0..100 {
        if let Some(v) = f() {
            return v;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("timed out");
}

impl Server {
    pub fn admin_url(&self) -> String {
        format!("postgres://postgres:geometer@127.0.0.1:{}/postgres", self.port)
    }

    pub fn url(&self, db: &str) -> String {
        format!("postgres://postgres:geometer@127.0.0.1:{}/{db}", self.port)
    }

    /// A new empty database; its URL.
    pub fn new_database(&self) -> String {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let db = format!("g{}_{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
        let mut c = postgres::Client::connect(&self.admin_url(), postgres::NoTls).unwrap();
        c.batch_execute(&format!("CREATE DATABASE {db}")).unwrap();
        self.url(&db)
    }
}

/// The database for the Guards sharing `dir`: created on first use, remembered in the directory.
pub fn database_for(dir: &std::path::Path) -> String {
    let f = dir.join("pg_url");
    if let Ok(u) = std::fs::read_to_string(&f) {
        return u;
    }
    let u = server().new_database();
    std::fs::write(&f, &u).unwrap();
    u
}

/// A TCP relay in front of Postgres that cuts the connection at a COMMIT. `Before`: the COMMIT never reaches the
/// server (nothing is applied). `After`: the server gets it and applies it, and the reply is dropped (the client cannot
/// know). Armed once; it relays everything else untouched.
pub struct CutProxy {
    pub addr: String,
    mode: std::sync::Arc<std::sync::atomic::AtomicU8>,
    pub cuts: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

pub const OFF: u8 = 0;
pub const BEFORE: u8 = 1;
pub const AFTER: u8 = 2;

impl CutProxy {
    pub fn start(target_port: u16) -> CutProxy {
        use std::io::{Read, Write};
        use std::sync::atomic::Ordering;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("127.0.0.1:{}", l.local_addr().unwrap().port());
        let mode = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(OFF));
        let cuts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (m, c) = (mode.clone(), cuts.clone());
        std::thread::spawn(move || {
            for client in l.incoming().flatten() {
                let Ok(server) = std::net::TcpStream::connect(("127.0.0.1", target_port)) else { continue };
                let (mut cr, mut cw) = (client.try_clone().unwrap(), client);
                let (mut sr, mut sw) = (server.try_clone().unwrap(), server);
                // Server to client.
                let (m2, drop_reply) = (m.clone(), std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
                let dr = drop_reply.clone();
                let _ = m2;
                std::thread::spawn(move || {
                    let mut buf = [0u8; 16384];
                    while let Ok(n) = sr.read(&mut buf) {
                        if n == 0 || dr.load(Ordering::SeqCst) {
                            let _ = cw.shutdown(std::net::Shutdown::Both);
                            return;
                        }
                        if cw.write_all(&buf[..n]).is_err() {
                            return;
                        }
                    }
                });
                // Client to server.
                let (m, c) = (m.clone(), c.clone());
                std::thread::spawn(move || {
                    let mut buf = [0u8; 16384];
                    while let Ok(n) = cr.read(&mut buf) {
                        if n == 0 {
                            return;
                        }
                        if buf[..n].windows(7).any(|w| w == b"COMMIT\0") {
                            let mode = m.load(Ordering::SeqCst);
                            if mode != OFF && m.compare_exchange(mode, OFF, Ordering::SeqCst, Ordering::SeqCst).is_ok()
                            {
                                c.fetch_add(1, Ordering::SeqCst);
                                if mode == BEFORE {
                                    let _ = sw.shutdown(std::net::Shutdown::Both);
                                    let _ = cr.shutdown(std::net::Shutdown::Both);
                                    return;
                                }
                                // AFTER: let the server apply it, then lose the reply.
                                drop_reply.store(true, Ordering::SeqCst);
                                let _ = sw.write_all(&buf[..n]);
                                std::thread::sleep(std::time::Duration::from_millis(300));
                                let _ = sw.shutdown(std::net::Shutdown::Both);
                                let _ = cr.shutdown(std::net::Shutdown::Both);
                                return;
                            }
                        }
                        if sw.write_all(&buf[..n]).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        CutProxy { addr, mode, cuts }
    }

    /// Cut the next COMMIT that passes through.
    pub fn arm(&self, mode: u8) {
        self.mode.store(mode, std::sync::atomic::Ordering::SeqCst);
    }
}
