//! The Postgres gateway proxy: accepts application connections on the
//! service's address and forwards them to the real service on an inner
//! network, decoding both directions. Bytes are forwarded unchanged except
//! for (a) SSLRequest/GSSENCRequest, answered `N` by the gateway itself so
//! the session stays decodable, and (b) statements carrying a Geometer
//! attribution comment, which is stripped.

use crate::control::{Emitter, Faults};
use crate::obs::Ctx;
use crate::pgwire::{self, Framer, GSSENC_REQUEST, SSL_REQUEST};
use crate::track::Tracker;
use geo_contracts::Id;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Config {
    pub listen: String,
    pub upstream: String,
    pub service: String,
}

fn connect_upstream(addr: &str) -> std::io::Result<TcpStream> {
    // The service may still be starting; the application sees a normal wait.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match TcpStream::connect(addr) {
            Ok(s) => return Ok(s),
            Err(e) if Instant::now() > deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

pub fn run(
    cfg: Config,
    emitter: Arc<Emitter>,
    trial: Arc<Mutex<(Id, u64)>>,
    faults: Arc<Faults>,
) -> std::io::Result<()> {
    let listener = TcpListener::bind(&cfg.listen)?;
    let conns = Arc::new(AtomicU64::new(0));
    let cfg = Arc::new(cfg);
    for client in listener.incoming() {
        let Ok(client) = client else { continue };
        let conn = conns.fetch_add(1, Ordering::Relaxed) + 1;
        let (cfg, emitter, trial, faults) = (cfg.clone(), emitter.clone(), trial.clone(), faults.clone());
        std::thread::spawn(move || {
            if let Err(e) = session(client, &cfg, conn, &emitter, &trial, faults) {
                eprintln!("geo-gateway: connection {conn}: {e}");
            }
        });
    }
    Ok(())
}

fn flush(tracker: &Mutex<Tracker>, cfg: &Config, conn: u64, emitter: &Emitter, trial: &Mutex<(Id, u64)>) {
    let evs = tracker.lock().unwrap().drain();
    if evs.is_empty() {
        return;
    }
    let t = crate::control::test_context(&trial.lock().unwrap());
    let ctx = Ctx { service: &cfg.service, context: &t, conn };
    for e in &evs {
        emitter.emit(ctx.convert(e));
    }
}

fn session(
    mut client: TcpStream,
    cfg: &Config,
    conn: u64,
    emitter: &Emitter,
    trial: &Mutex<(Id, u64)>,
    faults: Arc<Faults>,
) -> std::io::Result<()> {
    client.set_nodelay(true)?;
    let mut fe = Framer::frontend();
    let mut buf = vec![0u8; 65536];
    // Startup phase: refuse TLS/GSS so the session stays observable.
    let first = loop {
        let n = client.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        let msgs = fe.push(&buf[..n]);
        let mut rest = vec![];
        for m in msgs {
            match m.startup_code() {
                Some(SSL_REQUEST) | Some(GSSENC_REQUEST) => client.write_all(b"N")?,
                _ => rest.push(m),
            }
        }
        if !rest.is_empty() {
            break rest;
        }
    };
    let mut upstream = connect_upstream(&cfg.upstream)?;
    upstream.set_nodelay(true)?;
    let tracker = Arc::new(Mutex::new(Tracker::new()));
    for m in &first {
        let replaced = tracker.lock().unwrap().frontend(m);
        upstream.write_all(&replaced.as_ref().unwrap_or(m).raw)?;
    }
    let (mut c_read, mut u_write) = (client.try_clone()?, upstream.try_clone()?);
    let tr = tracker.clone();
    // Set before an injected fault forwards the COMMIT: nothing the server
    // sends afterwards is decoded or forwarded (Q10).
    let cut = Arc::new(AtomicBool::new(false));
    let cut2 = cut.clone();
    let c_close = client.try_clone()?;
    let c2s = std::thread::spawn(move || -> std::io::Result<()> {
        let mut buf = vec![0u8; 65536];
        let mut drop_pending = false;
        loop {
            let n = c_read.read(&mut buf)?;
            if n == 0 {
                let _ = u_write.shutdown(Shutdown::Write);
                return Ok(());
            }
            for m in fe.push(&buf[..n]) {
                let (replaced, inflight) = {
                    let mut t = tr.lock().unwrap();
                    let before = t.commit_inflight();
                    let r = t.frontend(&m);
                    (r, !before && t.commit_inflight())
                };
                if inflight && faults.drop_after_commit.swap(false, Ordering::SeqCst) {
                    drop_pending = true;
                }
                // Cut once the COMMIT is complete on the wire: a simple Query,
                // or the Sync that ends an extended-protocol batch.
                let cut_now = drop_pending && matches!(m.tag, b'Q' | b'S');
                if cut_now {
                    cut2.store(true, Ordering::SeqCst);
                }
                u_write.write_all(&replaced.as_ref().unwrap_or(&m).raw)?;
                if cut_now {
                    // Queued bytes still reach the server; its reply is lost.
                    let _ = u_write.shutdown(Shutdown::Both);
                    let _ = c_close.shutdown(Shutdown::Both);
                    return Ok(());
                }
            }
        }
    });
    let mut be = Framer::backend();
    loop {
        let n = match upstream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if cut.load(Ordering::SeqCst) {
            break;
        }
        let msgs = be.push(&buf[..n]);
        {
            let mut t = tracker.lock().unwrap();
            for m in &msgs {
                t.backend(m);
            }
        }
        // Forward the exact bytes received (framing never rewrites backend data).
        if client.write_all(&buf[..n]).is_err() {
            break;
        }
        flush(&tracker, cfg, conn, emitter, trial);
    }
    let _ = client.shutdown(Shutdown::Both);
    let _ = upstream.shutdown(Shutdown::Both);
    let _ = c2s.join();
    tracker.lock().unwrap().end();
    flush(&tracker, cfg, conn, emitter, trial);
    if cut.load(Ordering::SeqCst) {
        // Geometer's own action, recorded as observer evidence (never an actor's).
        let t = crate::control::test_context(&trial.lock().unwrap());
        emitter.emit(crate::obs::fault(&cfg.service, &t, conn, crate::control::FAULT_DROP_AFTER_COMMIT));
    }
    let _ = pgwire::MAX_DECODE;
    Ok(())
}
