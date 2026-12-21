//! `geo-guard supervise --config <guard.toml>` (M5, ADR-0041): run the Guard as a child process and
//! start it again when it stops unexpectedly, with exponential backoff. It is part of the Guard
//! program, not of the Desktop app or a website: closing either does not affect it.
//!
//! - The child is `geo-guard run --config ...` (the same program). Its `ready` line is passed on and
//!   recorded in `supervisor.json` next to the configuration, with the restart count and the last
//!   exit, so an operator (or `geo guard status`) can see what happened.
//! - Backoff starts at `--initial-backoff-ms` (default 1000) and doubles up to 60 s; it resets after
//!   the child stayed up for five minutes. `--max-restarts N` gives up after N restarts.
//! - When the Guard has a health port (`health_listen`), the supervisor asks `/healthz` every 10 s. After three
//!   failures in a row (no answer in 2 s counts) the Guard is hung rather than gone: it is stopped and started
//!   again, and the reason is recorded in `supervisor.json` (`last_exit`).
//! - SIGTERM or SIGINT stops the supervisor: the child is asked to stop (SIGTERM), then killed if it is still there
//!   after its own drain and in-flight wait plus a second (`stop_grace_ms`; five seconds when not set from the
//!   configuration), so a Guard that is finishing calls is not cut short. A restart never resends anything: the restarted Guard recovers uncertain effects
//!   from its store and the provider's records like any restart.

use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

pub struct Options {
    pub config: PathBuf,
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
    pub healthy_after_ms: u64,
    pub max_restarts: Option<u32>,
    /// How often `/healthz` is asked (default 10 s), how many failures in a row mean a hung Guard (3) and how
    /// long one answer may take (2 s).
    pub health_interval_ms: u64,
    pub health_failures: u32,
    pub health_timeout_ms: u64,
    /// How long a child asked to stop may take before it is killed.
    pub stop_grace_ms: u64,
}

impl Options {
    pub fn new(config: PathBuf) -> Options {
        Options {
            config,
            initial_backoff_ms: 1000,
            max_backoff_ms: 60_000,
            healthy_after_ms: 300_000,
            max_restarts: None,
            health_interval_ms: 10_000,
            health_failures: 3,
            health_timeout_ms: 2_000,
            stop_grace_ms: 5_000,
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Where the supervisor records its state: `supervisor.json` beside the configuration.
pub fn state_file(config: &Path) -> PathBuf {
    config.with_file_name("supervisor.json")
}

struct State {
    restarts: u32,
    child_pid: Option<u32>,
    ready: Option<String>,
    last_exit: Option<String>,
    started_ms: u64,
}

fn write_state(path: &Path, st: &State, running: bool) {
    let field = |k: &str| {
        st.ready
            .as_ref()
            .and_then(|l| l.split_whitespace().find_map(|w| w.strip_prefix(&format!("{k}="))).map(str::to_string))
    };
    let v = json!({
        "supervisor_pid": std::process::id().to_string(),
        "running": running,
        "child_pid": st.child_pid.map(|p| p.to_string()),
        "restarts": st.restarts,
        "last_exit": st.last_exit,
        "child_started_ms": st.started_ms.to_string(),
        "ready": st.ready,
        "proxy": field("proxy"),
        "admin": field("admin"),
        "at_ms": now_ms().to_string(),
    });
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_vec_pretty(&v).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn spawn(config: &Path, ready: Arc<Mutex<Option<String>>>) -> std::io::Result<Child> {
    let exe = std::env::current_exe()?;
    let mut child = Command::new(exe)
        .args(["run", "--config"])
        .arg(config)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if line.starts_with("geo-guard ready") {
                    *ready.lock().unwrap_or_else(|e| e.into_inner()) = Some(line.clone());
                }
                println!("{line}");
                let _ = std::io::stdout().flush();
            }
        });
    }
    Ok(child)
}

fn stop_child(c: &mut Child, grace_ms: u64) {
    // SAFETY: sending signals to our own child process. SIGCONT first: a stopped process does not act on
    // SIGTERM until it continues.
    unsafe {
        libc::kill(c.id() as libc::pid_t, libc::SIGCONT);
        libc::kill(c.id() as libc::pid_t, libc::SIGTERM);
    }
    let until = Instant::now() + Duration::from_millis(grace_ms);
    while Instant::now() < until {
        if let Ok(Some(_)) = c.try_wait() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = c.kill();
    let _ = c.wait();
}

fn describe(s: std::process::ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (s.code(), s.signal()) {
        (Some(c), _) => format!("exited with code {c}"),
        (None, Some(sig)) => format!("stopped by signal {sig}"),
        _ => "stopped".into(),
    }
}

/// Run the supervisor until it is told to stop (or gives up). Returns the exit code.
pub fn run(o: &Options) -> i32 {
    // SAFETY: installing a handler that only stores into an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    let state_path = state_file(&o.config);
    let mut st = State { restarts: 0, child_pid: None, ready: None, last_exit: None, started_ms: 0 };
    let mut backoff = o.initial_backoff_ms;
    println!("geo-guard supervising pid={} config={}", std::process::id(), o.config.display());
    loop {
        let ready = Arc::new(Mutex::new(None));
        let mut child = match spawn(&o.config, ready.clone()) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("geo-guard supervise: cannot start the Guard: {e}");
                return 1;
            }
        };
        let started = Instant::now();
        st.child_pid = Some(child.id());
        st.started_ms = now_ms();
        st.ready = None;
        write_state(&state_path, &st, true);
        let mut health_bad = 0u32;
        let mut next_poll = Instant::now() + Duration::from_millis(o.health_interval_ms);
        let status = loop {
            if STOP.load(Ordering::SeqCst) {
                stop_child(&mut child, o.stop_grace_ms);
                st.child_pid = None;
                st.last_exit = Some("stopped by the supervisor".into());
                write_state(&state_path, &st, false);
                println!("geo-guard supervise: stopped");
                return 0;
            }
            if let Some(line) = ready.lock().unwrap_or_else(|e| e.into_inner()).clone()
                && st.ready.as_deref() != Some(line.as_str())
            {
                st.ready = Some(line);
                write_state(&state_path, &st, true);
            }
            match child.try_wait() {
                Ok(Some(s)) => break describe(s),
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
            let health = st.ready.as_deref().and_then(|l| l.split_whitespace().find_map(|w| w.strip_prefix("health=")));
            if let Some(addr) = health
                && Instant::now() >= next_poll
            {
                next_poll = Instant::now() + Duration::from_millis(o.health_interval_ms);
                let ok = crate::util::probe(addr, "/healthz", Duration::from_millis(o.health_timeout_ms)) == Some(200);
                health_bad = if ok { 0 } else { health_bad + 1 };
                if health_bad >= o.health_failures {
                    let why = format!(
                        "stopped by the supervisor: /healthz failed {health_bad} times in a row, so the Guard looked hung"
                    );
                    eprintln!("geo-guard supervise: {why}");
                    stop_child(&mut child, o.stop_grace_ms);
                    break why;
                }
            }
        };
        st.last_exit = Some(status.clone());
        st.child_pid = None;
        if started.elapsed() >= Duration::from_millis(o.healthy_after_ms) {
            backoff = o.initial_backoff_ms;
        }
        if o.max_restarts.is_some_and(|m| st.restarts >= m) {
            write_state(&state_path, &st, false);
            eprintln!("geo-guard supervise: the Guard {}; giving up after {} restarts", status, st.restarts);
            return 1;
        }
        eprintln!("geo-guard supervise: the Guard {}; starting it again in {} ms", status, backoff);
        write_state(&state_path, &st, true);
        let until = Instant::now() + Duration::from_millis(backoff);
        while Instant::now() < until {
            if STOP.load(Ordering::SeqCst) {
                write_state(&state_path, &st, false);
                return 0;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        backoff = (backoff * 2).min(o.max_backoff_ms);
        st.restarts += 1;
    }
}
