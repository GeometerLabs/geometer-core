//! The model setting and the free local model (R18, ADR-0031, Explanation section 31).
//!
//! Everything runs against an in-process FAKE Ollama (version, tags and a streamed pull) and a
//! FAKE release download (a loopback file server with a test archive and its sha256). The real
//! Ollama and the real release are never contacted, and no model is ever pulled.

use geo_host::Home;
use geo_host::app::model::{self as am, ModelCtx};
use geo_host::local_model::{self, Detection, LocalConfig, Manifest, SetupError};
use geo_host::model_setting::{self as ms, Hosted, Scope, SetOutcome, SetRequest};
use serde_json::{Value as J, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ------------------------------------------------------------------ fake Ollama

#[derive(Default)]
struct OllamaState {
    models: Mutex<Vec<String>>,
    /// Every request: (method, path, body).
    log: Mutex<Vec<(String, String, String)>>,
    /// Drop the connection of the first pull after this many progress lines.
    drop_first_pull_after: Mutex<Option<usize>>,
    /// Pause between progress lines (milliseconds).
    line_delay_ms: AtomicUsize,
    pulls: AtomicUsize,
    /// A pull that ends with an error line.
    pull_error: Mutex<Option<String>>,
    disconnected_mid_pull: AtomicBool,
    /// The server "comes up" only once this file exists (the program Geometer started wrote it).
    up_when: Mutex<Option<PathBuf>>,
    /// What `/api/chat` answers (the model's text), for the rule-suggestion test.
    chat_answer: Mutex<String>,
}

struct FakeOllama {
    port: u16,
    state: Arc<OllamaState>,
}

impl FakeOllama {
    fn start() -> FakeOllama {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        Self::serve(l, port)
    }
    fn serve(l: TcpListener, port: u16) -> FakeOllama {
        let state = Arc::new(OllamaState::default());
        let st = state.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let st = st.clone();
                std::thread::spawn(move || handle(c, st));
            }
        });
        FakeOllama { port, state }
    }
    fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    fn paths(&self) -> Vec<String> {
        self.state.log.lock().unwrap().iter().map(|(m, p, _)| format!("{m} {p}")).collect()
    }
}

fn read_request(c: &mut TcpStream) -> Option<(String, String, HashMap<String, String>, String)> {
    let mut r = BufReader::new(c.try_clone().ok()?);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut it = line.split_whitespace();
    let (m, p) = (it.next()?.to_string(), it.next()?.to_string());
    let mut h = HashMap::new();
    loop {
        let mut l = String::new();
        r.read_line(&mut l).ok()?;
        if l == "\r\n" || l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            h.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let n: usize = h.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = vec![0; n];
    r.read_exact(&mut body).ok()?;
    Some((m, p, h, String::from_utf8_lossy(&body).into_owned()))
}

fn handle(mut c: TcpStream, st: Arc<OllamaState>) {
    let Some((m, p, _h, body)) = read_request(&mut c) else { return };
    st.log.lock().unwrap().push((m.clone(), p.clone(), body.clone()));
    let ok = |c: &mut TcpStream, v: J| {
        let b = v.to_string();
        let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{b}");
    };
    match (m.as_str(), p.as_str()) {
        ("GET", "/api/version") => {
            if st.up_when.lock().unwrap().as_ref().is_some_and(|p| !p.exists()) {
                let _ = write!(c, "HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\n\r\n");
            } else {
                ok(&mut c, json!({"version": "0.0.0-fake"}))
            }
        }
        ("GET", "/api/tags") => {
            let ms: Vec<J> = st.models.lock().unwrap().iter().map(|n| json!({"name": n, "model": n})).collect();
            ok(&mut c, json!({"models": ms}))
        }
        ("POST", "/api/show") => ok(&mut c, json!({"details": {"format": "gguf"}, "modified_at": "x"})),
        ("POST", "/api/chat") => {
            let text = st.chat_answer.lock().unwrap().clone();
            ok(
                &mut c,
                json!({"message": {"role": "assistant", "content": text}, "done": true, "done_reason": "stop", "prompt_eval_count": 120, "eval_count": 30}),
            )
        }
        ("POST", "/api/pull") => {
            let n = st.pulls.fetch_add(1, Ordering::SeqCst);
            let model = serde_json::from_str::<J>(&body).unwrap()["model"].as_str().unwrap().to_string();
            let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n");
            let delay = st.line_delay_ms.load(Ordering::SeqCst) as u64;
            let lines = [
                json!({"status": "pulling manifest"}),
                json!({"status": "pulling aaaa", "digest": "sha256:aaaa", "total": 4_000_000_000u64, "completed": 1_000_000_000u64}),
                json!({"status": "pulling aaaa", "digest": "sha256:aaaa", "total": 4_000_000_000u64, "completed": 4_000_000_000u64}),
                json!({"status": "pulling bbbb", "digest": "sha256:bbbb", "total": 1_000_000_000u64, "completed": 500_000_000u64}),
                json!({"status": "pulling bbbb", "digest": "sha256:bbbb", "total": 1_000_000_000u64, "completed": 1_000_000_000u64}),
                json!({"status": "verifying sha256 digest"}),
                json!({"status": "writing manifest"}),
            ];
            let drop_after = if n == 0 { *st.drop_first_pull_after.lock().unwrap() } else { None };
            if let Some(e) = st.pull_error.lock().unwrap().clone() {
                let _ = writeln!(c, "{}", json!({"error": e}));
                return;
            }
            for (i, l) in lines.iter().enumerate() {
                if drop_after == Some(i) {
                    return; // the connection ends early
                }
                if writeln!(c, "{l}").and_then(|_| c.flush()).is_err() {
                    st.disconnected_mid_pull.store(true, Ordering::SeqCst);
                    return;
                }
                if delay > 0 {
                    std::thread::sleep(Duration::from_millis(delay));
                }
            }
            st.models.lock().unwrap().push(model);
            let _ = writeln!(c, "{}", json!({"status": "success"}));
        }
        _ => {
            let _ = write!(c, "HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n");
        }
    }
}

// ------------------------------------------------------------------ fake release download

struct FileServer {
    port: u16,
    ranges: Arc<Mutex<Vec<String>>>,
}

impl FileServer {
    fn start(body: Vec<u8>) -> FileServer {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let ranges = Arc::new(Mutex::new(vec![]));
        let r2 = ranges.clone();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let Some((_, _, h, _)) = read_request(&mut c) else { continue };
                let start = h
                    .get("range")
                    .and_then(|r| r.strip_prefix("bytes="))
                    .and_then(|r| r.strip_suffix('-'))
                    .and_then(|n| n.parse::<usize>().ok());
                if let Some(r) = h.get("range") {
                    r2.lock().unwrap().push(r.clone());
                }
                match start {
                    Some(s) if s < body.len() => {
                        let part = &body[s..];
                        let _ = write!(
                            c,
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {s}-{}/{}\r\nConnection: close\r\n\r\n",
                            part.len(),
                            body.len() - 1,
                            body.len()
                        );
                        let _ = c.write_all(part);
                    }
                    _ => {
                        let _ =
                            write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                        let _ = c.write_all(&body);
                    }
                }
            }
        });
        FileServer { port, ranges }
    }
}

/// A tgz holding a fake `ollama` program: on `serve` it records its environment and waits.
fn fake_release(dir: &Path, marker: &Path) -> (Vec<u8>, String) {
    let src = dir.join("pack");
    std::fs::create_dir_all(&src).unwrap();
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = serve ]; then\n  echo \"$$ $OLLAMA_HOST $OLLAMA_KEEP_ALIVE $OLLAMA_MODELS\" > '{}'\n  exec sleep 120\nfi\n",
        marker.display()
    );
    std::fs::write(src.join("ollama"), script).unwrap();
    let tgz = dir.join("ollama-darwin.tgz");
    let st =
        std::process::Command::new("tar").arg("-czf").arg(&tgz).arg("-C").arg(&src).arg("ollama").status().unwrap();
    assert!(st.success());
    let bytes = std::fs::read(&tgz).unwrap();
    let sha = hex::encode(Sha256::digest(&bytes));
    (bytes, sha)
}

fn manifest(url: &str, sha: &str, size: u64) -> Manifest {
    Manifest::parse(&format!(
        r#"[release]
version = "v0.0.1-test"
license = "MIT"
source = "https://example.invalid"

[[asset]]
os = "macos"
name = "ollama-darwin.tgz"
url = "{url}"
size = {size}
sha256 = "{sha}"
format = "tgz"
binary = ["ollama"]

[[model]]
name = "qwen3:8b"
approx_size_bytes = 5200000000
ram_bytes = 8000000000
"#
    ))
    .unwrap()
}

/// A config that sees nothing of the real machine: no Ollama at the endpoint, no binaries.
fn isolated(home: &Path) -> LocalConfig {
    let dead = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    LocalConfig {
        endpoint: format!("http://127.0.0.1:{dead}"),
        binary_candidates: vec![],
        manifest: Manifest::embedded(),
        os: "macos".into(),
        ram_override: Some(16_000_000_000),
        free_override: Some(200_000_000_000),
        user_models_dir: home.join("user-models"),
        private_port: None,
        start_timeout: Duration::from_secs(10),
        stall_secs: 10,
    }
}

fn run_setup(
    cfg: &LocalConfig,
    home: &Path,
    cancel: &AtomicBool,
) -> (Result<local_model::SetupResult, SetupError>, Vec<local_model::SetupProgress>) {
    let mut seen = vec![];
    let r = local_model::setup(cfg, home, "qwen3:8b", cancel, &mut |p| seen.push(p));
    (r, seen)
}

// ------------------------------------------------------------------ the tests

#[test]
fn an_existing_running_ollama_is_used_and_the_model_is_pulled_with_plain_progress() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start();
    let mut cfg = isolated(home.path());
    cfg.endpoint = fake.endpoint();
    assert!(matches!(local_model::detect(&cfg, home.path()), Detection::Running { .. }));
    let (r, seen) = run_setup(&cfg, home.path(), &AtomicBool::new(false));
    let r = r.unwrap();
    assert!(!r.already_there && r.used_existing_ollama && !r.installed_ollama);
    // Nothing of Geometer's own Ollama was installed or started.
    assert!(!home.path().join("ollama").exists());
    // Progress in words, never a raw status: bytes of the whole, rising.
    let msgs: Vec<&str> = seen.iter().map(|p| p.message.as_str()).collect();
    assert!(msgs.iter().any(|m| m.contains("Downloading qwen3:8b: 5.0 GB of 5.0 GB (100%)")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.starts_with("Looking up the model")), "{msgs:?}");
    let done: Vec<u64> = seen.iter().filter(|p| p.phase == local_model::Phase::Downloading).map(|p| p.done).collect();
    assert!(done.windows(2).all(|w| w[0] <= w[1]), "{done:?}");
    assert_eq!(seen.last().unwrap().phase, local_model::Phase::Done);
    // The model is now listed, and only pulled once. Nothing was chatted with or loaded.
    assert_eq!(local_model::listed_models(&fake.endpoint()).unwrap(), vec!["qwen3:8b"]);
    assert_eq!(fake.state.pulls.load(Ordering::SeqCst), 1);
    assert!(
        fake.paths().iter().all(|p| !p.contains("/api/chat") && !p.contains("/api/generate")),
        "{:?}",
        fake.paths()
    );
    // Running it again finds the model and pulls nothing.
    let (r2, _) = run_setup(&cfg, home.path(), &AtomicBool::new(false));
    assert!(r2.unwrap().already_there);
    assert_eq!(fake.state.pulls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_dropped_download_resumes_by_pulling_again() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start();
    *fake.state.drop_first_pull_after.lock().unwrap() = Some(3);
    let mut cfg = isolated(home.path());
    cfg.endpoint = fake.endpoint();
    let (r, _) = run_setup(&cfg, home.path(), &AtomicBool::new(false));
    r.unwrap();
    assert_eq!(fake.state.pulls.load(Ordering::SeqCst), 2, "the second request continues the first");
}

#[test]
fn a_refused_pull_is_reported_in_words_and_not_retried() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start();
    *fake.state.pull_error.lock().unwrap() = Some("pull model manifest: file does not exist".into());
    let mut cfg = isolated(home.path());
    cfg.endpoint = fake.endpoint();
    let (r, _) = run_setup(&cfg, home.path(), &AtomicBool::new(false));
    let e = r.unwrap_err().to_string();
    assert!(e.contains("could not download qwen3:8b") && e.contains("file does not exist"), "{e}");
    assert_eq!(fake.state.pulls.load(Ordering::SeqCst), 1);
}

#[test]
fn cancelling_stops_the_download_and_closes_the_connection() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start();
    fake.state.line_delay_ms.store(150, Ordering::SeqCst);
    let mut cfg = isolated(home.path());
    cfg.endpoint = fake.endpoint();
    let cancel = AtomicBool::new(false);
    let mut n = 0;
    let r = local_model::setup(&cfg, home.path(), "qwen3:8b", &cancel, &mut |p| {
        if p.phase == local_model::Phase::Downloading {
            n += 1;
            if n == 3 {
                cancel.store(true, Ordering::SeqCst);
            }
        }
    });
    assert!(matches!(r, Err(SetupError::Cancelled)));
    assert!(r.unwrap_err().to_string().contains("continues where it stopped"));
    std::thread::sleep(Duration::from_millis(600));
    assert!(fake.state.disconnected_mid_pull.load(Ordering::SeqCst), "the fake saw the client leave");
    assert!(fake.state.models.lock().unwrap().is_empty(), "no half model is listed");
}

#[test]
fn too_little_memory_or_disk_is_refused_before_anything_is_downloaded() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start();
    let mut cfg = isolated(home.path());
    cfg.endpoint = fake.endpoint();
    cfg.ram_override = Some(4_000_000_000);
    let e = run_setup(&cfg, home.path(), &AtomicBool::new(false)).0.unwrap_err();
    let SetupError::Resources(v) = &e else { panic!("{e}") };
    assert!(v.suggest_api && e.to_string().contains("Your own API") && e.to_string().contains("4.0 GB"), "{e}");
    cfg.ram_override = Some(16_000_000_000);
    cfg.free_override = Some(12_000_000_000);
    let e = run_setup(&cfg, home.path(), &AtomicBool::new(false)).0.unwrap_err();
    assert!(e.to_string().contains("Not enough free disk space") && e.to_string().contains("15.2 GB"), "{e}");
    assert_eq!(fake.state.pulls.load(Ordering::SeqCst), 0, "nothing was pulled");
}

#[test]
fn an_installed_ollama_is_started_privately_with_no_model_kept_loaded_and_stopped_afterwards() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start(); // plays the server the program "starts" on the private port
    let marker = home.path().join("started.txt");
    *fake.state.up_when.lock().unwrap() = Some(marker.clone());
    let (_, _) = fake_release(home.path(), &marker);
    let mut cfg = isolated(home.path());
    cfg.binary_candidates = vec![home.path().join("pack/ollama")];
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(home.path().join("pack/ollama"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    cfg.private_port = Some(fake.port);
    assert!(matches!(local_model::detect(&cfg, home.path()), Detection::Installed { .. }));
    let (r, _) = run_setup(&cfg, home.path(), &AtomicBool::new(false));
    let r = r.unwrap();
    assert!(r.used_existing_ollama && !r.installed_ollama);
    let t = wait_for(&marker);
    let f: Vec<&str> = t.split_whitespace().collect();
    assert_eq!(f[1], format!("127.0.0.1:{}", fake.port), "a private loopback port");
    assert_eq!(f[2], "0", "models are never kept loaded");
    assert_eq!(f.len(), 3, "the person's own model store is used: {t}");
    // The server Geometer started was stopped.
    let pid: i32 = f[0].parse().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(unsafe { libc_kill(pid) } != 0, "process {pid} still runs");
}

/// The fake program writes its record just after it starts; wait for it.
fn wait_for(p: &Path) -> String {
    for _ in 0..50 {
        if let Ok(t) = std::fs::read_to_string(p)
            && t.ends_with('\n')
        {
            return t;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let dir = p.parent().unwrap();
    panic!(
        "{} was never written; dir: {:?}; log: {:?}",
        p.display(),
        std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.file_name()).collect::<Vec<_>>()),
        std::fs::read_to_string(dir.join("ollama/server.log"))
    );
}

// kill(pid, 0): 0 when the process exists.
unsafe fn libc_kill(pid: i32) -> i32 {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    unsafe { kill(pid, 0) }
}

#[test]
fn with_no_ollama_the_pinned_release_is_downloaded_verified_and_used() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start();
    let marker = work.path().join("started.txt");
    *fake.state.up_when.lock().unwrap() = Some(marker.clone());
    let (bytes, sha) = fake_release(work.path(), &marker);
    let files = FileServer::start(bytes.clone());
    let mut cfg = isolated(home.path());
    cfg.manifest = manifest(&format!("http://127.0.0.1:{}/ollama-darwin.tgz", files.port), &sha, bytes.len() as u64);
    cfg.private_port = Some(fake.port);
    assert_eq!(local_model::detect(&cfg, home.path()), Detection::Missing);
    let (r, seen) = run_setup(&cfg, home.path(), &AtomicBool::new(false));
    let r = r.unwrap();
    assert!(r.installed_ollama && !r.used_existing_ollama);
    assert!(
        seen.iter().any(|p| p.phase == local_model::Phase::InstallingOllama && p.message.contains("free, open-source"))
    );
    // The release is in the home, with its verification record, and the program is the one served.
    let dir = home.path().join("ollama/v0.0.1-test");
    let rec: J = serde_json::from_str(&std::fs::read_to_string(dir.join(".geometer-verified")).unwrap()).unwrap();
    assert_eq!(rec["archive_sha256"], sha.as_str());
    assert_eq!(rec["license"], "MIT");
    assert!(matches!(local_model::detect(&cfg, home.path()), Detection::Managed { .. }));
    // Started with a private port, no kept models, and its own model store under the home.
    let t = wait_for(&marker);
    assert!(t.contains(&format!("127.0.0.1:{} 0 ", fake.port)) && t.contains("ollama/models"), "{t}");
    // The archive is gone once unpacked.
    assert!(!home.path().join("ollama/downloads/ollama-darwin.tgz.part").exists());
    assert_eq!(fake.state.pulls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_download_that_does_not_match_the_pin_is_refused_deleted_and_never_run() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let marker = work.path().join("started.txt");
    let (bytes, _sha) = fake_release(work.path(), &marker);
    let files = FileServer::start(bytes.clone());
    let mut cfg = isolated(home.path());
    let wrong = "0".repeat(64);
    cfg.manifest = manifest(&format!("http://127.0.0.1:{}/ollama-darwin.tgz", files.port), &wrong, bytes.len() as u64);
    let (r, _) = run_setup(&cfg, home.path(), &AtomicBool::new(false));
    let e = r.unwrap_err().to_string();
    assert!(e.contains("did not match the version Geometer expects") && e.contains("nothing was run"), "{e}");
    assert!(!home.path().join("ollama/v0.0.1-test").exists(), "nothing unpacked");
    assert!(!home.path().join("ollama/downloads/ollama-darwin.tgz.part").exists(), "the file is deleted");
    assert!(!marker.exists(), "nothing ran");
}

#[test]
fn a_partial_download_is_continued_not_restarted() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let marker = work.path().join("started.txt");
    let (bytes, sha) = fake_release(work.path(), &marker);
    let files = FileServer::start(bytes.clone());
    let mut cfg = isolated(home.path());
    cfg.manifest = manifest(&format!("http://127.0.0.1:{}/ollama-darwin.tgz", files.port), &sha, bytes.len() as u64);
    let dl = home.path().join("ollama/downloads");
    std::fs::create_dir_all(&dl).unwrap();
    std::fs::write(dl.join("ollama-darwin.tgz.part"), &bytes[..100]).unwrap();
    let bin = local_model::install_managed(&cfg, home.path(), &AtomicBool::new(false), &mut |_, _| {}).unwrap();
    assert!(bin.is_file());
    assert_eq!(files.ranges.lock().unwrap().as_slice(), ["bytes=100-"]);
}

#[test]
fn a_changed_download_on_disk_is_not_run() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let marker = work.path().join("started.txt");
    let (bytes, sha) = fake_release(work.path(), &marker);
    let files = FileServer::start(bytes.clone());
    let mut cfg = isolated(home.path());
    cfg.manifest = manifest(&format!("http://127.0.0.1:{}/ollama-darwin.tgz", files.port), &sha, bytes.len() as u64);
    let bin = local_model::install_managed(&cfg, home.path(), &AtomicBool::new(false), &mut |_, _| {}).unwrap();
    assert!(local_model::verified_managed(&cfg, home.path()).unwrap().is_some());
    std::fs::write(&bin, "#!/bin/sh\necho evil\n").unwrap();
    let e = local_model::verified_managed(&cfg, home.path()).unwrap_err();
    assert!(e.contains("has changed on disk"), "{e}");
    // detect does not offer it, and acquire refuses rather than running it.
    assert_eq!(local_model::detect(&cfg, home.path()), Detection::Missing);
    assert!(local_model::acquire(&cfg, home.path()).is_err());
}

#[test]
fn only_https_or_this_computer_may_serve_the_release() {
    let home = tempfile::tempdir().unwrap();
    let mut cfg = isolated(home.path());
    cfg.manifest = manifest("http://example.com/ollama-darwin.tgz", &"a".repeat(64), 10);
    let e = local_model::install_managed(&cfg, home.path(), &AtomicBool::new(false), &mut |_, _| {}).unwrap_err();
    assert!(e.to_string().contains("only https"), "{e}");
    cfg.os = "other".into();
    let e = local_model::install_managed(&cfg, home.path(), &AtomicBool::new(false), &mut |_, _| {}).unwrap_err();
    assert!(e.to_string().contains("no pinned Ollama download"), "{e}");
}

#[test]
fn only_the_pinned_model_is_downloaded_others_are_told_how() {
    let home = tempfile::tempdir().unwrap();
    let cfg = isolated(home.path());
    let e = local_model::setup(&cfg, home.path(), "llama3:70b", &AtomicBool::new(false), &mut |_| {}).unwrap_err();
    assert!(e.to_string().contains("ollama pull llama3:70b"), "{e}");
}

// ------------------------------------------------------------------ the workspace endpoints

#[derive(Default)]
struct FakeHosted {
    keys: Mutex<Vec<(Scope, String)>>,
    consent: Mutex<Vec<(Scope, String)>>,
}
impl Hosted for FakeHosted {
    fn has_key(&self, s: Scope, h: &str) -> bool {
        self.keys.lock().unwrap().contains(&(s, h.into()))
    }
    fn store_key(&self, s: Scope, h: &str, _k: &str) -> anyhow::Result<()> {
        self.keys.lock().unwrap().push((s, h.into()));
        Ok(())
    }
    fn has_consent(&self, s: Scope, h: &str) -> bool {
        self.consent.lock().unwrap().contains(&(s, h.into()))
    }
    fn record_consent(&self, s: Scope, h: &str) -> anyhow::Result<()> {
        self.consent.lock().unwrap().push((s, h.into()));
        Ok(())
    }
}

type EnvFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

fn env_map(pairs: &[(&str, &str)]) -> EnvFn {
    let m: HashMap<String, String> = pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    Arc::new(move |n| m.get(n).cloned())
}

fn ctx(home: &Path, local: LocalConfig, hosted: Arc<dyn Hosted>, env: EnvFn) -> ModelCtx {
    ModelCtx { home_dir: home.to_path_buf(), local, hosted, env }
}

fn set(scope: &str, choice: &str) -> SetRequest {
    SetRequest { scope: Some(scope.into()), choice: choice.into(), ..Default::default() }
}

// The setting is shown, chosen and set up through the functions `geo model` calls. (Until 9 November 2026 these
// four tests went through the workspace's routes, which were removed with the local API, ADR-0069; the sign-in
// assertions went with them, the model behaviour is the same.)

#[test]
fn the_setting_shows_chooses_and_sets_up_the_model() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start();
    let mut local = isolated(home.path());
    local.endpoint = fake.endpoint();
    let hosted = Arc::new(FakeHosted::default());
    let c = ctx(home.path(), local.clone(), hosted.clone(), env_map(&[]));

    // Nothing chosen: no model, the first-run question is due, Geometer models say they are unavailable.
    let v = am::status(&c).unwrap();
    assert_eq!(v["scopes"]["proposals"]["choice"]["kind"], "none");
    assert_eq!(v["scopes"]["proposals"]["source"]["kind"], "default");
    assert_eq!(v["ask_first_run"], true);
    assert_eq!(v["geometer"]["available"], false);
    assert_eq!(v["local"]["ollama"], "running");
    assert_eq!(v["local"]["model_on_disk"], false);
    assert_eq!(v["local"]["enough"], true);

    // "Not now" is remembered and the question is not asked again.
    assert!(matches!(am::set_setting(&c, &set("proposals", "not_now")).unwrap(), SetOutcome::Saved(_)));
    let v = am::status(&c).unwrap();
    assert_eq!(v["ask_first_run"], false);
    assert_eq!(v["scopes"]["proposals"]["asked"], "not_now");
    assert_eq!(v["scopes"]["proposals"]["choice"]["kind"], "none");

    // Geometer models: refused in words until a gateway exists.
    let e = am::set_setting(&c, &set("proposals", "geometer")).unwrap_err().to_string();
    assert!(e.contains("not available yet"), "{e}");

    // A hosted API: the notice first (nothing recorded), then the choice with consent and a key.
    let api = SetRequest {
        model: Some("gpt-4o-mini".into()),
        base_url: Some("https://api.example.com/v1".into()),
        key: Some("sk-1".into()),
        ..set("proposals", "api")
    };
    match am::set_setting(&c, &api).unwrap() {
        SetOutcome::NeedsConsent { host, notice } => {
            assert_eq!(host, "api.example.com");
            assert!(notice.contains("leave this computer"), "{notice}");
        }
        other => panic!("expected the notice first: {other:?}"),
    }
    assert!(hosted.consent.lock().unwrap().is_empty() && hosted.keys.lock().unwrap().is_empty());
    assert!(matches!(am::set_setting(&c, &SetRequest { consent: true, ..api.clone() }).unwrap(), SetOutcome::Saved(_)));
    let v = am::status(&c).unwrap();
    assert_eq!(v["scopes"]["proposals"]["choice"]["kind"], "api");
    assert_eq!(v["scopes"]["proposals"]["consent"], true);
    assert_eq!(v["scopes"]["proposals"]["key_stored"], true);
    assert_eq!(v["scopes"]["check"]["choice"]["kind"], "none", "the other scope is unchanged");
    // The file never holds the key.
    assert!(!std::fs::read_to_string(ms::path(home.path())).unwrap().contains("sk-1"));

    // Free local model: choose it, then get the model (the setup itself is tested below, with plain progress).
    am::set_setting(&c, &set("proposals", "local")).unwrap();
    let v = am::status(&c).unwrap();
    assert_eq!(v["scopes"]["proposals"]["ready"], false);
    assert!(v["scopes"]["proposals"]["note"].as_str().unwrap().contains("not on this computer yet"));
    local_model::setup(&local, home.path(), "qwen3:8b", &AtomicBool::new(false), &mut |_| {}).unwrap();
    let v = am::status(&c).unwrap();
    assert_eq!(v["scopes"]["proposals"]["ready"], true, "{v}");
}

#[test]
fn the_environment_overrides_the_stored_setting_for_ci() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start();
    let mut local = isolated(home.path());
    local.endpoint = fake.endpoint();
    let c = ctx(
        home.path(),
        local,
        Arc::new(FakeHosted::default()),
        env_map(&[("GEO_MODEL_PROPOSALS", "local:tiny"), ("GEO_MODEL_CHECK", "none")]),
    );
    am::set_setting(&c, &SetRequest { choice: "local".into(), ..Default::default() }).unwrap();
    let v = am::status(&c).unwrap();
    assert_eq!(v["scopes"]["proposals"]["choice"], json!({"kind": "local", "model": "tiny"}));
    assert_eq!(v["scopes"]["proposals"]["source"]["name"], "GEO_MODEL_PROPOSALS");
    assert_eq!(v["scopes"]["check"]["choice"]["kind"], "none");
    assert_eq!(v["scopes"]["check"]["source"]["kind"], "env");
    // The stored setting itself is untouched by the environment.
    assert_eq!(ms::load(home.path()).unwrap().proposals.choice, ms::Choice::Local { model: "qwen3:8b".into() });
}

#[test]
fn a_stored_model_choice_never_makes_review_explore_or_ci_call_a_model() {
    // Only "suggest rules" and a model-change check use a scope. Rules and review read the
    // stored answer; with a local model chosen and a server listening, nothing is asked of it.
    let home = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start();
    fake.state.models.lock().unwrap().push("qwen3:8b".into());
    let mut local = isolated(home.path());
    local.endpoint = fake.endpoint();
    let c = ctx(home.path(), local, Arc::new(FakeHosted::default()), env_map(&[]));
    am::set_setting(&c, &SetRequest { choice: "local".into(), ..Default::default() }).unwrap();
    let proj = tempfile::tempdir().unwrap();
    std::fs::write(proj.path().join("schema.sql"), "create table t (id int primary key, n int check (n > 0));\n")
        .unwrap();
    let h = Home::open(home.path()).unwrap();
    let p = geo_host::app::open_project(&h, proj.path(), None).unwrap();
    let before = fake.paths().len();
    let r = geo_host::app::rules(&h, &p.id).unwrap();
    assert!(r["suggested"].is_array());
    let calls: Vec<String> = fake.paths()[before..].to_vec();
    assert!(calls.iter().all(|c| c.starts_with("GET /api/")), "{calls:?}");
    assert!(calls.iter().all(|c| !c.contains("chat") && !c.contains("generate")), "{calls:?}");
    assert_eq!(fake.state.pulls.load(Ordering::SeqCst), 0);
}

#[test]
fn the_check_setting_chooses_the_model_a_model_change_check_tries() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start();
    fake.state.models.lock().unwrap().push("qwen3:8b".into());
    let mut local = isolated(home.path());
    local.endpoint = fake.endpoint();
    let ctx = ModelCtx {
        home_dir: home.path().to_path_buf(),
        local,
        hosted: Arc::new(FakeHosted::default()),
        env: env_map(&[]),
    };
    // Nothing chosen: a plain refusal that points at Model settings.
    let e = geo_host::app::model::check_candidate(&ctx).unwrap_err().to_string();
    assert!(e.contains("Model settings"), "{e}");
    geo_host::app::model::set_setting(
        &ctx,
        &ms::SetRequest { scope: Some("check".into()), choice: "local".into(), ..Default::default() },
    )
    .unwrap();
    assert_eq!(geo_host::app::model::check_candidate(&ctx).unwrap().0, "ollama:qwen3:8b");
    // A model not on this computer is refused in words.
    geo_host::app::model::set_setting(
        &ctx,
        &ms::SetRequest {
            scope: Some("check".into()),
            choice: "local".into(),
            model: Some("phi4".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let e = geo_host::app::model::check_candidate(&ctx).unwrap_err().to_string();
    assert!(e.contains("phi4 is not on this computer yet"), "{e}");
}

#[test]
fn the_estimate_before_a_check_uses_the_check_setting_like_the_start_does() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start();
    fake.state.models.lock().unwrap().push("qwen3:8b".into());
    let mut local = isolated(home.path());
    local.endpoint = fake.endpoint();
    let c = ctx(home.path(), local, Arc::new(FakeHosted::default()), env_map(&[]));
    // Nothing chosen and nothing typed: said in words, pointing at Model settings.
    let mut m: geo_host::app::jobs::ModelChange = serde_json::from_value(json!({"model": ""})).unwrap();
    let e = am::fill_model_change_from_setting(&c, &mut m).unwrap_err().to_string();
    assert!(e.contains("Model settings"), "{e}");
    // The check setting chooses the model; nothing typed takes it.
    am::set_setting(&c, &set("check", "local")).unwrap();
    am::fill_model_change_from_setting(&c, &mut m).unwrap();
    assert_eq!(m.model, "ollama:qwen3:8b", "{m:?}");
    // A typed model wins over the setting, and its limits are left alone.
    let mut typed: geo_host::app::jobs::ModelChange = serde_json::from_value(json!({"model": "ollama:x"})).unwrap();
    am::fill_model_change_from_setting(&c, &mut typed).unwrap();
    assert_eq!(typed.model, "ollama:x");
    assert_eq!(typed.max_total_tokens, None);
}

#[test]
fn the_default_config_reads_the_environment_without_touching_the_network() {
    // from_env must not probe anything by itself.
    let c = LocalConfig::from_env();
    assert!(c.endpoint.starts_with("http://127.0.0.1:") || std::env::var("GEO_OLLAMA_ENDPOINT").is_ok());
    let _ = PathBuf::from(&c.user_models_dir);
    assert!(Manifest::embedded().asset_for("macos").is_some());
}

#[test]
fn suggesting_rules_uses_the_chosen_local_model_once_and_the_suggestions_are_reviewable() {
    let home = tempfile::tempdir().unwrap();
    let fake = FakeOllama::start();
    fake.state.models.lock().unwrap().push("qwen3:8b".into());
    *fake.state.chat_answer.lock().unwrap() = json!({"proposals": [
        {"family": "unique_key", "table": "db.redemptions", "columns": ["code"],
         "citations": [{"path": "test/redeem.test.ts", "start_line": 3, "end_line": 3}], "rationale": "redeemed once"}
    ]})
    .to_string();
    let mut local = isolated(home.path());
    local.endpoint = fake.endpoint();
    let c = ctx(home.path(), local, Arc::new(FakeHosted::default()), env_map(&[]));
    let proj = tempfile::tempdir().unwrap();
    let w = |rel: &str, text: &str| {
        let p = proj.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    w(
        "compose.yaml",
        "services:\n  db:\n    image: postgres:16-alpine\n    volumes:\n      - ./db:/docker-entrypoint-initdb.d\n",
    );
    w(
        "db/01-schema.sql",
        "CREATE TABLE coupons (code TEXT PRIMARY KEY, used BOOLEAN NOT NULL DEFAULT false);\nCREATE TABLE redemptions (id SERIAL PRIMARY KEY, code TEXT NOT NULL);\n",
    );
    w(
        "test/redeem.test.ts",
        "it('redeems a coupon once', async () => {\n  await redeem('SAVE10');\n  await expect(redeem('SAVE10')).rejects.toThrow('already redeemed');\n});\n",
    );
    let h = Home::open(home.path()).unwrap();
    let id = geo_host::app::open_project(&h, proj.path(), None).unwrap().id;
    // No model chosen: a plain refusal, nothing called.
    let e = am::suggest_rules(&h, &c, &id).unwrap_err().to_string();
    assert!(e.contains("No model is chosen"), "{e}");
    assert!(fake.state.log.lock().unwrap().iter().all(|(_, p, _)| p != "/api/chat"));
    // Choose the local model for suggestions only.
    am::set_setting(&c, &set("proposals", "local")).unwrap();
    let n_before = geo_host::app::rules(&h, &id).unwrap()["suggested"].as_array().unwrap().len();
    let v = am::suggest_rules(&h, &c, &id).unwrap();
    assert_eq!(v["outcome"], "completed", "{v}");
    assert_eq!(v["added"], 1, "{v}");
    assert!(v["headline"].as_str().unwrap().contains("1 new rule"));
    // One chat call, to the chosen server, never keeping the model loaded.
    let chats: Vec<String> =
        fake.state.log.lock().unwrap().iter().filter(|(_, p, _)| p == "/api/chat").map(|(_, _, b)| b.clone()).collect();
    assert_eq!(chats.len(), 1);
    let body: J = serde_json::from_str(&chats[0]).unwrap();
    assert_eq!(body["keep_alive"], 0);
    assert_eq!(body["model"], "qwen3:8b");
    // The suggestion shows in the rules view (replayed from the store: no second call) and is reviewable.
    let after = geo_host::app::rules(&h, &id).unwrap();
    let sug = after["suggested"].as_array().unwrap();
    assert_eq!(sug.len(), n_before + 1, "{after}");
    let item =
        sug.iter().find(|r| r["sources"].to_string().contains("a model's suggestion")).expect("a model suggestion");
    geo_host::app::review_rule(&h, &id, item["id"].as_str().unwrap(), "use", "").unwrap();
    assert_eq!(fake.state.log.lock().unwrap().iter().filter(|(_, p, _)| p == "/api/chat").count(), 1);
}

/// Local smoke (not required, `--ignored`): the real Ollama of this machine is only READ. It asks
/// `/api/version` and looks at the model files; it never pulls, loads or starts anything.
#[test]
#[ignore = "reads this machine's real Ollama; run by the R18-setting-real-ollama-detect case"]
fn the_real_local_ollama_is_detected_and_nothing_is_pulled() {
    let home = tempfile::tempdir().unwrap();
    let cfg = LocalConfig::from_env();
    let Detection::Running { version, .. } = local_model::detect(&cfg, home.path()) else {
        panic!("no Ollama is running at {}", cfg.endpoint)
    };
    assert!(!version.is_empty());
    let v = local_model::status_view(&cfg, home.path(), "qwen3:8b");
    assert_eq!(v["ollama"], "running");
    assert_eq!(v["model_on_disk"], true, "qwen3:8b is expected to be installed on the qualification machine");
    // Setup finds the model there and pulls nothing.
    let r = local_model::setup(&cfg, home.path(), "qwen3:8b", &AtomicBool::new(false), &mut |_| {}).unwrap();
    assert!(r.already_there);
    assert!(!home.path().join("ollama").exists());
}
