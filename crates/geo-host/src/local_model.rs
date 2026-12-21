//! The free local model, set up automatically (R18, ADR-0031): find the person's Ollama (a
//! running server, else an installed program started on a private loopback port), or, when there
//! is none, download the pinned official release into the Geometer home; check disk and memory;
//! pull the model through Ollama's own `/api/pull` with streamed, resumable, cancellable
//! progress. Nothing is bundled with the app, and a model is never loaded after use (the
//! provider boundary sends `keep_alive: 0`, and a server Geometer starts is started with it).
//!
//! Every probe target is injectable ([`LocalConfig`]): tests use a fake Ollama and a fake
//! release download and never touch the real ones.

use serde::Deserialize;
use serde_json::{Value as J, json};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:11434";
/// Free space wanted beyond the model's own size.
pub const DISK_MARGIN_BYTES: u64 = 10_000_000_000;
const MANIFEST: &str = include_str!("../ollama-release.toml");

// ------------------------------------------------------------------ the pin

#[derive(Deserialize, Clone, Debug)]
pub struct Release {
    pub version: String,
    pub license: String,
    pub source: String,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Asset {
    pub os: String,
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
    pub format: String,
    pub binary: Vec<String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct ModelInfo {
    pub name: String,
    pub approx_size_bytes: u64,
    pub ram_bytes: u64,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Manifest {
    pub release: Release,
    #[serde(default)]
    pub asset: Vec<Asset>,
    #[serde(default)]
    pub model: Vec<ModelInfo>,
}

impl Manifest {
    pub fn embedded() -> Manifest {
        toml::from_str(MANIFEST).expect("ollama-release.toml is valid")
    }
    pub fn parse(text: &str) -> Result<Manifest, String> {
        let m: Manifest = toml::from_str(text).map_err(|e| format!("release manifest: {e}"))?;
        for a in &m.asset {
            if a.sha256.len() != 64 || !a.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("release manifest: {} has no valid sha256 pin", a.name));
            }
        }
        Ok(m)
    }
    pub fn asset_for(&self, os: &str) -> Option<&Asset> {
        self.asset.iter().find(|a| a.os == os)
    }
    pub fn model(&self, name: &str) -> Option<&ModelInfo> {
        self.model.iter().find(|m| m.name == name)
    }
}

pub fn current_os() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "other"
    }
}

// ------------------------------------------------------------------ config

#[derive(Clone, Debug)]
pub struct LocalConfig {
    /// Where an existing Ollama server listens.
    pub endpoint: String,
    /// Programs that may be an installed Ollama, in order.
    pub binary_candidates: Vec<PathBuf>,
    pub manifest: Manifest,
    pub os: String,
    /// Memory and free space, when the caller knows them (tests); otherwise probed.
    pub ram_override: Option<u64>,
    pub free_override: Option<u64>,
    /// Where a person's own Ollama keeps models (default `~/.ollama/models`).
    pub user_models_dir: PathBuf,
    /// A fixed port for the server Geometer starts (tests); otherwise a free one.
    pub private_port: Option<u16>,
    /// How long to wait for a started server to answer.
    pub start_timeout: Duration,
    /// Seconds without any data from a pull before it counts as dropped.
    pub stall_secs: u64,
}

fn home_dir_of_user() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

impl LocalConfig {
    /// The real machine: the default endpoint (`GEO_OLLAMA_ENDPOINT` overrides it), the usual
    /// install places and the embedded pin (`GEO_OLLAMA_MANIFEST` names a different manifest file,
    /// for qualification against a fake release).
    pub fn from_env() -> LocalConfig {
        let mut binary_candidates: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).map(|d| d.join("ollama")).collect())
            .unwrap_or_default();
        let h = home_dir_of_user();
        binary_candidates.extend([
            PathBuf::from("/Applications/Ollama.app/Contents/Resources/ollama"),
            h.join("Applications/Ollama.app/Contents/Resources/ollama"),
            PathBuf::from("/opt/homebrew/bin/ollama"),
            PathBuf::from("/usr/local/bin/ollama"),
        ]);
        // `GEO_OLLAMA_BINARIES` (a PATH-style list, possibly empty) names exactly the programs that may
        // be an installed Ollama, instead of the usual places.
        if let Some(list) = std::env::var_os("GEO_OLLAMA_BINARIES") {
            binary_candidates = std::env::split_paths(&list).filter(|p| !p.as_os_str().is_empty()).collect();
        }
        let manifest = std::env::var("GEO_OLLAMA_MANIFEST")
            .ok()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| Manifest::parse(&t).ok())
            .unwrap_or_else(Manifest::embedded);
        LocalConfig {
            endpoint: std::env::var("GEO_OLLAMA_ENDPOINT").unwrap_or_else(|_| DEFAULT_ENDPOINT.into()),
            binary_candidates,
            manifest,
            os: current_os().into(),
            ram_override: None,
            free_override: None,
            user_models_dir: std::env::var_os("OLLAMA_MODELS")
                .map(PathBuf::from)
                .unwrap_or_else(|| h.join(".ollama/models")),
            private_port: None,
            start_timeout: Duration::from_secs(30),
            stall_secs: 120,
        }
    }
}

// ------------------------------------------------------------------ tiny HTTP

fn split_endpoint(ep: &str) -> Result<(String, u16), String> {
    let rest = ep.strip_prefix("http://").ok_or_else(|| format!("{ep}: expected http://host:port"))?;
    let rest = rest.trim_end_matches('/');
    let (h, p) = rest.rsplit_once(':').ok_or_else(|| format!("{ep}: expected http://host:port"))?;
    Ok((h.to_string(), p.parse().map_err(|_| format!("{ep}: bad port"))?))
}

/// HTTP/1.0 with `Connection: close`: a server then streams the body unchunked until it closes,
/// so a streamed answer is plain lines. Returns the status and the body reader, headers consumed.
fn open(
    ep: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
    read_timeout: Duration,
) -> Result<(u16, BufReader<TcpStream>), String> {
    let (host, port) = split_endpoint(ep)?;
    let addr = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("{ep}: {e}"))?
        .next()
        .ok_or_else(|| format!("{ep}: no address"))?;
    let mut s =
        TcpStream::connect_timeout(&addr, Duration::from_secs(3)).map_err(|e| format!("{ep} unreachable: {e}"))?;
    s.set_read_timeout(Some(read_timeout)).map_err(|e| e.to_string())?;
    s.set_write_timeout(Some(Duration::from_secs(10))).map_err(|e| e.to_string())?;
    let b = body.unwrap_or("");
    let head = format!(
        "{method} {path} HTTP/1.0\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        b.len()
    );
    s.write_all(head.as_bytes()).and_then(|_| s.write_all(b.as_bytes())).map_err(|e| e.to_string())?;
    let mut r = BufReader::new(s);
    let mut status = String::new();
    r.read_line(&mut status).map_err(|e| e.to_string())?;
    let code: u16 = status
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .ok_or_else(|| format!("{ep}: not an HTTP answer"))?;
    loop {
        let mut l = String::new();
        let n = r.read_line(&mut l).map_err(|e| e.to_string())?;
        if n == 0 || l == "\r\n" || l == "\n" {
            break;
        }
    }
    Ok((code, r))
}

fn get_json(ep: &str, path: &str, timeout: Duration) -> Result<J, String> {
    let (code, r) = open(ep, "GET", path, None, timeout)?;
    let mut body = vec![];
    r.take(4 << 20).read_to_end(&mut body).map_err(|e| e.to_string())?;
    if code != 200 {
        return Err(format!("{ep}{path} answered {code}"));
    }
    serde_json::from_slice(&body).map_err(|e| format!("{ep}{path}: {e}"))
}

// ------------------------------------------------------------------ detection

#[derive(Clone, Debug, PartialEq)]
pub enum Detection {
    /// A server answers at the endpoint.
    Running {
        endpoint: String,
        version: String,
    },
    /// A person's own installed program (not running).
    Installed {
        binary: PathBuf,
    },
    /// The pinned release Geometer downloaded earlier, verified.
    Managed {
        binary: PathBuf,
    },
    Missing,
}

pub fn running(cfg: &LocalConfig) -> Option<String> {
    get_json(&cfg.endpoint, "/api/version", Duration::from_millis(1500))
        .ok()
        .map(|v| v["version"].as_str().unwrap_or("?").to_string())
}

fn installed_binary(cfg: &LocalConfig) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    cfg.binary_candidates
        .iter()
        .find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
        .cloned()
}

pub fn managed_root(home_dir: &Path) -> PathBuf {
    home_dir.join("ollama")
}

fn managed_dir(cfg: &LocalConfig, home_dir: &Path) -> PathBuf {
    managed_root(home_dir).join(&cfg.manifest.release.version)
}

fn managed_models_dir(home_dir: &Path) -> PathBuf {
    managed_root(home_dir).join("models")
}

fn sha256_file(p: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// The verified managed install, if there is one. The marker records the pin the archive matched
/// and the digest of the unpacked program; both are checked again before anything is run.
pub fn verified_managed(cfg: &LocalConfig, home_dir: &Path) -> Result<Option<PathBuf>, String> {
    let dir = managed_dir(cfg, home_dir);
    let Ok(text) = std::fs::read_to_string(dir.join(".geometer-verified")) else { return Ok(None) };
    let m: J = serde_json::from_str(&text).map_err(|e| format!("the downloaded Ollama's record is damaged: {e}"))?;
    let asset = cfg.manifest.asset_for(&cfg.os).ok_or("no pinned Ollama download for this system")?;
    if m["version"] != cfg.manifest.release.version.as_str() || m["archive_sha256"] != asset.sha256.as_str() {
        return Ok(None); // a different pin: not this release
    }
    let bin = dir.join(m["binary"].as_str().unwrap_or(""));
    let want = m["binary_sha256"].as_str().unwrap_or("");
    match sha256_file(&bin) {
        Ok(got) if got == want => Ok(Some(bin)),
        _ => Err("the Ollama Geometer downloaded earlier has changed on disk, so it was not run. Remove the folder and get it again".into()),
    }
}

pub fn detect(cfg: &LocalConfig, home_dir: &Path) -> Detection {
    if let Some(version) = running(cfg) {
        return Detection::Running { endpoint: cfg.endpoint.clone(), version };
    }
    if let Some(binary) = installed_binary(cfg) {
        return Detection::Installed { binary };
    }
    if let Ok(Some(binary)) = verified_managed(cfg, home_dir) {
        return Detection::Managed { binary };
    }
    Detection::Missing
}

/// Names of the models a running server lists.
pub fn listed_models(endpoint: &str) -> Result<Vec<String>, String> {
    let v = get_json(endpoint, "/api/tags", Duration::from_secs(5))?;
    Ok(v["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["name"].as_str().or(m["model"].as_str()).map(String::from))
        .collect())
}

fn model_manifest_path(root: &Path, model: &str) -> PathBuf {
    let (name, tag) = model.split_once(':').unwrap_or((model, "latest"));
    let mut p = root.join("manifests/registry.ollama.ai");
    if name.contains('/') {
        p = p.join(name);
    } else {
        p = p.join("library").join(name);
    }
    p.join(tag)
}

/// Whether a model's files are on this computer (the person's Ollama store, or the one Geometer
/// keeps), without starting anything.
pub fn model_on_disk(cfg: &LocalConfig, home_dir: &Path, model: &str) -> bool {
    model_manifest_path(&cfg.user_models_dir, model).is_file()
        || model_manifest_path(&managed_models_dir(home_dir), model).is_file()
}

// ------------------------------------------------------------------ resources

pub fn ram_bytes() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let mut v: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        let name = std::ffi::CString::new("hw.memsize").ok()?;
        // SAFETY: a valid C string, and a buffer of the stated length that sysctl fills.
        let rc = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                &mut v as *mut u64 as *mut libc::c_void,
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (rc == 0 && v > 0).then_some(v)
    }
    #[cfg(target_os = "linux")]
    {
        let t = std::fs::read_to_string("/proc/meminfo").ok()?;
        let kb: u64 = t.lines().find(|l| l.starts_with("MemTotal:"))?.split_whitespace().nth(1)?.parse().ok()?;
        Some(kb * 1024)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

fn nearest_existing(p: &Path) -> PathBuf {
    let mut q = p.to_path_buf();
    while !q.exists() {
        if !q.pop() {
            return PathBuf::from("/");
        }
    }
    q
}

fn gb(b: u64) -> String {
    format!("{:.1} GB", b as f64 / 1e9)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub ok: bool,
    pub ram_ok: Option<bool>,
    pub disk_ok: Option<bool>,
    /// Plain words, one per problem (or note).
    pub messages: Vec<String>,
    /// Suggest "Your own API" instead.
    pub suggest_api: bool,
}

/// Memory and disk against what the model needs. An unknown figure never passes silently: it is
/// said in words, and does not block.
pub fn check_resources(
    info: &ModelInfo,
    ram: Option<u64>,
    free: Option<u64>,
    need_extra: u64,
    where_: &Path,
) -> Verdict {
    let mut messages = vec![];
    let ram_ok = ram.map(|r| r >= info.ram_bytes);
    if let (Some(r), Some(false)) = (ram, ram_ok) {
        messages.push(format!(
            "This computer has about {} of memory and {} needs about {}. It would be very slow or fail. \"Your own API\" is a better choice here.",
            gb(r),
            info.name,
            gb(info.ram_bytes)
        ));
    } else if ram.is_none() {
        messages.push(format!(
            "Geometer could not read how much memory this computer has; {} needs about {}.",
            info.name,
            gb(info.ram_bytes)
        ));
    }
    let need = info.approx_size_bytes + DISK_MARGIN_BYTES + need_extra;
    let disk_ok = free.map(|f| f >= need);
    if let (Some(f), Some(false)) = (free, disk_ok) {
        messages.push(format!(
            "Not enough free disk space: about {} is needed ({} for the model and {} to spare) and only {} is free at {}. Free some space, or choose \"Your own API\".",
            gb(need),
            gb(info.approx_size_bytes + need_extra),
            gb(DISK_MARGIN_BYTES),
            gb(f),
            where_.display()
        ));
    } else if free.is_none() {
        messages.push("Geometer could not read how much disk space is free.".into());
    }
    let ok = ram_ok != Some(false) && disk_ok != Some(false);
    Verdict { ok, ram_ok, disk_ok, messages, suggest_api: !ok }
}

// ------------------------------------------------------------------ pull

#[derive(Clone, Debug, PartialEq)]
pub struct PullProgress {
    pub status: String,
    pub completed: u64,
    pub total: u64,
}

#[derive(Debug)]
pub enum PullError {
    Cancelled,
    /// The server said no, or the model cannot be pulled (not retried).
    Failed(String),
    /// The connection ended early; pulling again resumes.
    Dropped(String),
}

fn status_words(s: &str) -> String {
    match s {
        "pulling manifest" => "Looking up the model".into(),
        "verifying sha256 digest" => "Checking the download".into(),
        "writing manifest" => "Finishing up".into(),
        "success" => "Done".into(),
        o if o.starts_with("pulling ") => "Downloading the model".into(),
        o => o.to_string(),
    }
}

/// One pull request, streamed. Cancelling closes the connection; Ollama keeps the partial files,
/// so the next pull continues where this one stopped.
pub fn pull_once(
    endpoint: &str,
    model: &str,
    stall_secs: u64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(PullProgress),
) -> Result<(), PullError> {
    let body = json!({"model": model, "stream": true}).to_string();
    crate::netledger::record(
        "model_download",
        "ollama.com",
        &format!("download the model {model} (Ollama makes this connection when asked)"),
        "geometer",
        None,
    );
    let (code, mut r) =
        open(endpoint, "POST", "/api/pull", Some(&body), Duration::from_millis(500)).map_err(PullError::Dropped)?;
    if code != 200 {
        let mut b = String::new();
        r.take(4096).read_to_string(&mut b).ok();
        let msg = serde_json::from_str::<J>(&b).ok().and_then(|v| v["error"].as_str().map(String::from)).unwrap_or(b);
        return Err(PullError::Failed(format!("Ollama refused to download {model}: {}", msg.trim())));
    }
    let mut layers: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut line: Vec<u8> = vec![];
    let mut last_data = Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(PullError::Cancelled);
        }
        match r.read_until(b'\n', &mut line) {
            Ok(0) => {
                if line.is_empty() {
                    return Err(PullError::Dropped("the download ended before the model was complete".into()));
                }
            }
            Ok(_) if !line.ends_with(b"\n") => continue,
            Ok(_) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                if last_data.elapsed().as_secs() >= stall_secs {
                    return Err(PullError::Dropped(format!("no data for {stall_secs} seconds")));
                }
                continue;
            }
            Err(e) => return Err(PullError::Dropped(e.to_string())),
        }
        last_data = Instant::now();
        let text = String::from_utf8_lossy(&line).trim().to_string();
        line.clear();
        if text.is_empty() {
            continue;
        }
        let v: J = serde_json::from_str(&text)
            .map_err(|e| PullError::Failed(format!("Ollama sent something unreadable: {e}")))?;
        if let Some(e) = v["error"].as_str() {
            return Err(PullError::Failed(format!("Ollama could not download {model}: {e}")));
        }
        let status = v["status"].as_str().unwrap_or("").to_string();
        if let (Some(d), Some(t)) = (v["digest"].as_str(), v["total"].as_u64()) {
            layers.insert(d.to_string(), (v["completed"].as_u64().unwrap_or(0), t));
        }
        let completed: u64 = layers.values().map(|l| l.0).sum();
        let total: u64 = layers.values().map(|l| l.1).sum();
        progress(PullProgress { status: status_words(&status), completed, total });
        if status == "success" {
            return Ok(());
        }
    }
}

/// Pull with resume: a dropped connection is retried (the files already fetched are kept).
pub fn pull(
    endpoint: &str,
    model: &str,
    stall_secs: u64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(PullProgress),
) -> Result<(), PullError> {
    let mut last = String::new();
    for attempt in 0..5u64 {
        match pull_once(endpoint, model, stall_secs, cancel, progress) {
            Err(PullError::Dropped(why)) => {
                last = why;
                for _ in 0..(attempt + 1) * 4 {
                    if cancel.load(Ordering::SeqCst) {
                        return Err(PullError::Cancelled);
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
            other => return other,
        }
    }
    Err(PullError::Failed(format!(
        "The download kept stopping ({last}). Check the connection and try again: it continues where it stopped."
    )))
}

// ------------------------------------------------------------------ a server Geometer starts

/// A server this process started on a private loopback port. Dropping it stops it.
pub struct ServerGuard {
    child: Child,
    pub endpoint: String,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> std::io::Result<u16> {
    Ok(TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

/// Start `ollama serve` on a private loopback port, models never kept loaded (`keep_alive` 0).
pub fn start_private(
    cfg: &LocalConfig,
    home_dir: &Path,
    binary: &Path,
    models_dir: Option<&Path>,
) -> Result<ServerGuard, String> {
    let port = match cfg.private_port {
        Some(p) => p,
        None => free_port().map_err(|e| format!("no free port for Ollama: {e}"))?,
    };
    let endpoint = format!("http://127.0.0.1:{port}");
    let root = managed_root(home_dir);
    std::fs::create_dir_all(&root).ok();
    let log = std::fs::OpenOptions::new().create(true).append(true).open(root.join("server.log")).ok();
    let mut cmd = Command::new(binary);
    cmd.arg("serve").env("OLLAMA_HOST", format!("127.0.0.1:{port}")).env("OLLAMA_KEEP_ALIVE", "0").stdin(Stdio::null());
    if let Some(m) = models_dir {
        cmd.env("OLLAMA_MODELS", m);
    }
    match log {
        Some(l) => {
            let l2 = l.try_clone().map_err(|e| e.to_string())?;
            cmd.stdout(l).stderr(l2);
        }
        None => {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }
    let child = cmd.spawn().map_err(|e| format!("could not start Ollama ({}): {e}", binary.display()))?;
    let mut guard = ServerGuard { child, endpoint: endpoint.clone() };
    let start = Instant::now();
    loop {
        if get_json(&endpoint, "/api/version", Duration::from_millis(800)).is_ok() {
            return Ok(guard);
        }
        if let Ok(Some(st)) = guard.child.try_wait() {
            return Err(format!(
                "Ollama stopped right after starting ({st}); see {}",
                root.join("server.log").display()
            ));
        }
        if start.elapsed() > cfg.start_timeout {
            return Err("Ollama did not answer after starting".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A usable server: the person's running one, or one started here. Never downloads anything.
pub struct Handle {
    pub endpoint: String,
    /// True when this process started the server (it stops with the handle).
    pub started_here: bool,
    _guard: Option<ServerGuard>,
}

pub fn acquire(cfg: &LocalConfig, home_dir: &Path) -> Result<Handle, String> {
    match detect(cfg, home_dir) {
        Detection::Running { endpoint, .. } => Ok(Handle { endpoint, started_here: false, _guard: None }),
        Detection::Installed { binary } => {
            let g = start_private(cfg, home_dir, &binary, None)?;
            Ok(Handle { endpoint: g.endpoint.clone(), started_here: true, _guard: Some(g) })
        }
        Detection::Managed { binary } => {
            let md = managed_models_dir(home_dir);
            let g = start_private(cfg, home_dir, &binary, Some(&md))?;
            Ok(Handle { endpoint: g.endpoint.clone(), started_here: true, _guard: Some(g) })
        }
        Detection::Missing => Err("Ollama is not installed. Choose \"Free local model\" in Model settings to get it and the model (or run `geo model setup-local`).".into()),
    }
}

// ------------------------------------------------------------------ managed download

fn allowed_url(url: &str) -> bool {
    url.starts_with("https://")
        || url.strip_prefix("http://").is_some_and(|r| r.starts_with("127.0.0.1:") || r.starts_with("localhost:"))
}

/// Download, verify and unpack the pinned release into the home. Returns the program.
pub fn install_managed(
    cfg: &LocalConfig,
    home_dir: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<PathBuf, SetupError> {
    let asset = cfg.manifest.asset_for(&cfg.os).ok_or_else(|| {
        SetupError::Failed(format!(
            "Geometer has no pinned Ollama download for this system ({}). Install Ollama yourself from ollama.com and try again, or choose \"Your own API\".",
            cfg.os
        ))
    })?;
    if !allowed_url(&asset.url) {
        return Err(SetupError::Failed(format!(
            "refusing to download from {}: only https (or this computer) is allowed",
            asset.url
        )));
    }
    if asset.format != "tgz" {
        return Err(SetupError::Failed(format!("unsupported archive format {}", asset.format)));
    }
    let dest = managed_dir(cfg, home_dir);
    let dl = managed_root(home_dir).join("downloads");
    std::fs::create_dir_all(&dl).map_err(|e| SetupError::Failed(e.to_string()))?;
    let part = dl.join(format!("{}.part", asset.name));
    // Resume: a partial file from an earlier attempt is continued by curl (`-C -`).
    let have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if have != asset.size {
        crate::netledger::record(
            "model_download",
            &asset.url,
            "download the Ollama program, which runs the local model",
            "geometer",
            Some(asset.size.saturating_sub(have)),
        );
        let mut cmd = Command::new("curl");
        cmd.args(["--fail", "--location", "--silent", "--show-error", "--continue-at", "-", "--retry", "3", "--proto"])
            .arg(if asset.url.starts_with("https://") { "=https" } else { "=http" })
            .arg("--output")
            .arg(&part)
            .arg(&asset.url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child =
            cmd.spawn().map_err(|e| SetupError::Failed(format!("could not run curl to download Ollama: {e}")))?;
        loop {
            if cancel.load(Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(SetupError::Cancelled);
            }
            progress(std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0), asset.size);
            match child.try_wait() {
                Ok(Some(st)) => {
                    if !st.success() {
                        let mut err = String::new();
                        if let Some(mut e) = child.stderr.take() {
                            e.read_to_string(&mut err).ok();
                        }
                        return Err(SetupError::Failed(format!(
                            "The Ollama download failed ({}). Check the connection and try again: it continues where it stopped.",
                            err.trim()
                        )));
                    }
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(200)),
                Err(e) => return Err(SetupError::Failed(e.to_string())),
            }
        }
    }
    progress(asset.size, asset.size);
    // Verify the pin before anything is unpacked or run.
    let got = sha256_file(&part).map_err(|e| SetupError::Failed(e.to_string()))?;
    if got != asset.sha256 {
        let _ = std::fs::remove_file(&part);
        return Err(SetupError::Failed(format!(
            "The downloaded Ollama did not match the version Geometer expects (expected {}, got {}). It was deleted and nothing was run.",
            &asset.sha256[..12],
            &got[..12.min(got.len())]
        )));
    }
    // Unpack into a scratch folder: refuse paths that leave it, then move it into place.
    let listing = Command::new("tar")
        .arg("-tzf")
        .arg(&part)
        .output()
        .map_err(|e| SetupError::Failed(format!("could not run tar: {e}")))?;
    if !listing.status.success() {
        let _ = std::fs::remove_file(&part);
        return Err(SetupError::Failed("The downloaded Ollama could not be read as an archive.".into()));
    }
    for n in String::from_utf8_lossy(&listing.stdout).lines() {
        if n.starts_with('/') || n.split('/').any(|c| c == "..") {
            let _ = std::fs::remove_file(&part);
            return Err(SetupError::Failed(format!(
                "The downloaded Ollama holds an unsafe path ({n}); nothing was unpacked."
            )));
        }
    }
    let scratch = managed_root(home_dir).join(format!("{}.unpacking", cfg.manifest.release.version));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).map_err(|e| SetupError::Failed(e.to_string()))?;
    let st = Command::new("tar")
        .arg("-xzf")
        .arg(&part)
        .arg("-C")
        .arg(&scratch)
        .status()
        .map_err(|e| SetupError::Failed(e.to_string()))?;
    if !st.success() {
        let _ = std::fs::remove_dir_all(&scratch);
        return Err(SetupError::Failed("Unpacking the downloaded Ollama failed.".into()));
    }
    let Some(rel) = asset.binary.iter().find(|b| scratch.join(b).is_file()) else {
        let _ = std::fs::remove_dir_all(&scratch);
        return Err(SetupError::Failed("The downloaded Ollama has no program in it where expected.".into()));
    };
    {
        use std::os::unix::fs::PermissionsExt;
        let bin = scratch.join(rel);
        let mut perm = std::fs::metadata(&bin).map_err(|e| SetupError::Failed(e.to_string()))?.permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&bin, perm).map_err(|e| SetupError::Failed(e.to_string()))?;
    }
    let bin_sha = sha256_file(&scratch.join(rel)).map_err(|e| SetupError::Failed(e.to_string()))?;
    std::fs::write(
        scratch.join(".geometer-verified"),
        json!({"version": cfg.manifest.release.version, "archive_sha256": asset.sha256, "binary": rel, "binary_sha256": bin_sha, "license": cfg.manifest.release.license, "source": cfg.manifest.release.source})
            .to_string(),
    )
    .map_err(|e| SetupError::Failed(e.to_string()))?;
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::rename(&scratch, &dest).map_err(|e| SetupError::Failed(e.to_string()))?;
    let _ = std::fs::remove_file(&part);
    Ok(dest.join(rel))
}

// ------------------------------------------------------------------ the whole setup

#[derive(Debug)]
pub enum SetupError {
    Cancelled,
    /// Not enough memory or disk: the words, and whether to suggest "Your own API".
    Resources(Verdict),
    Failed(String),
}

impl std::fmt::Display for SetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SetupError::Cancelled => {
                write!(f, "Stopped. What was downloaded is kept, so it continues where it stopped.")
            }
            SetupError::Resources(v) => write!(f, "{}", v.messages.join(" ")),
            SetupError::Failed(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for SetupError {}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Checking,
    InstallingOllama,
    Starting,
    Downloading,
    Done,
}

impl Phase {
    pub fn as_str(&self) -> &'static str {
        match self {
            Phase::Checking => "checking",
            Phase::InstallingOllama => "installing_ollama",
            Phase::Starting => "starting",
            Phase::Downloading => "downloading",
            Phase::Done => "done",
        }
    }
}

#[derive(Clone, Debug)]
pub struct SetupProgress {
    pub phase: Phase,
    /// Plain words for the person.
    pub message: String,
    pub done: u64,
    pub total: u64,
}

#[derive(Clone, Debug)]
pub struct SetupResult {
    pub model: String,
    pub already_there: bool,
    pub installed_ollama: bool,
    pub used_existing_ollama: bool,
}

fn models_location(cfg: &LocalConfig, home_dir: &Path, det: &Detection) -> PathBuf {
    match det {
        Detection::Managed { .. } | Detection::Missing => managed_root(home_dir),
        _ => cfg.user_models_dir.clone(),
    }
}

/// Everything "Get the model" does: detect Ollama (the person's own first), install the pinned
/// release if there is none, check memory and disk, start a server if none runs, pull the model,
/// and stop any server this started. Progress in plain words; cancellable; resumable.
pub fn setup(
    cfg: &LocalConfig,
    home_dir: &Path,
    model: &str,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(SetupProgress),
) -> Result<SetupResult, SetupError> {
    let mut say = |phase: Phase, message: &str, done: u64, total: u64| {
        progress(SetupProgress { phase, message: message.to_string(), done, total })
    };
    let Some(info) = cfg.manifest.model(model).cloned() else {
        return Err(SetupError::Failed(format!(
            "Geometer downloads only {} for now. To use another model, install it with `ollama pull {model}` and choose it with `geo model use local --model {model}`.",
            cfg.manifest.model.iter().map(|m| m.name.as_str()).collect::<Vec<_>>().join(", ")
        )));
    };
    say(Phase::Checking, "Looking for Ollama on this computer", 0, 0);
    let det = detect(cfg, home_dir);
    let used_existing = !matches!(det, Detection::Missing);
    let listed = match &det {
        Detection::Running { endpoint, .. } => listed_models(endpoint).is_ok_and(|v| v.iter().any(|n| n == model)),
        _ => false,
    };
    if listed || model_on_disk(cfg, home_dir, model) {
        say(Phase::Done, &format!("{model} is already on this computer"), 1, 1);
        return Ok(SetupResult {
            model: model.into(),
            already_there: true,
            installed_ollama: false,
            used_existing_ollama: used_existing,
        });
    }
    // Memory and disk before anything is downloaded.
    let extra = match (&det, cfg.manifest.asset_for(&cfg.os)) {
        (Detection::Missing, Some(a)) => a.size * 2,
        _ => 0,
    };
    let loc = models_location(cfg, home_dir, &det);
    let free = cfg.free_override.or_else(|| crate::app::disk::available_bytes(&nearest_existing(&loc)));
    let verdict = check_resources(&info, cfg.ram_override.or_else(ram_bytes), free, extra, &loc);
    if !verdict.ok {
        return Err(SetupError::Resources(verdict));
    }
    if cancel.load(Ordering::SeqCst) {
        return Err(SetupError::Cancelled);
    }
    // Install the pinned release only when there is no Ollama at all.
    let mut installed = false;
    let det = if matches!(det, Detection::Missing) {
        say(
            Phase::InstallingOllama,
            "Getting Ollama (a free, open-source program that runs models on this computer)",
            0,
            0,
        );
        let mut p = |d: u64, t: u64| {
            progress(SetupProgress {
                phase: Phase::InstallingOllama,
                message: format!("Getting Ollama: {} of {}", gb(d), gb(t)),
                done: d,
                total: t,
            })
        };
        let binary = install_managed(cfg, home_dir, cancel, &mut p)?;
        installed = true;
        Detection::Managed { binary }
    } else {
        det
    };
    if cancel.load(Ordering::SeqCst) {
        return Err(SetupError::Cancelled);
    }
    let mut say = |phase: Phase, message: &str, done: u64, total: u64| {
        progress(SetupProgress { phase, message: message.to_string(), done, total })
    };
    let (endpoint, _guard) = match &det {
        Detection::Running { endpoint, .. } => (endpoint.clone(), None),
        Detection::Installed { binary } => {
            say(Phase::Starting, "Starting Ollama", 0, 0);
            let g = start_private(cfg, home_dir, binary, None).map_err(SetupError::Failed)?;
            (g.endpoint.clone(), Some(g))
        }
        Detection::Managed { binary } => {
            say(Phase::Starting, "Starting Ollama", 0, 0);
            let md = managed_models_dir(home_dir);
            std::fs::create_dir_all(&md).ok();
            let g = start_private(cfg, home_dir, binary, Some(&md)).map_err(SetupError::Failed)?;
            (g.endpoint.clone(), Some(g))
        }
        Detection::Missing => unreachable!("installed above"),
    };
    say(Phase::Downloading, &format!("Downloading {model}"), 0, info.approx_size_bytes);
    let mut last = 0u64;
    let mut pp = |p: PullProgress| {
        let total = if p.total > 0 { p.total } else { info.approx_size_bytes };
        last = p.completed;
        let msg = if p.total > 0 && p.status == "Downloading the model" {
            format!(
                "Downloading {model}: {} of {} ({}%)",
                gb(p.completed),
                gb(p.total),
                (p.completed.saturating_mul(100) / p.total.max(1)).min(100)
            )
        } else {
            format!("{}: {model}", p.status)
        };
        progress(SetupProgress { phase: Phase::Downloading, message: msg, done: p.completed, total });
    };
    match pull(&endpoint, model, cfg.stall_secs, cancel, &mut pp) {
        Ok(()) => {}
        Err(PullError::Cancelled) => return Err(SetupError::Cancelled),
        Err(PullError::Failed(m)) | Err(PullError::Dropped(m)) => return Err(SetupError::Failed(m)),
    }
    let _ = last;
    // The model must now be listed by the server that pulled it.
    match listed_models(&endpoint) {
        Ok(v) if v.iter().any(|n| n == model) => {}
        Ok(_) => return Err(SetupError::Failed(format!("Ollama finished but does not list {model}; try again."))),
        Err(e) => return Err(SetupError::Failed(e)),
    }
    progress(SetupProgress { phase: Phase::Done, message: format!("{model} is ready"), done: 1, total: 1 });
    Ok(SetupResult {
        model: model.into(),
        already_there: false,
        installed_ollama: installed,
        used_existing_ollama: used_existing,
    })
}

// ------------------------------------------------------------------ status view

/// What the Model screen and `geo model` say about the local option.
pub fn status_view(cfg: &LocalConfig, home_dir: &Path, model: &str) -> J {
    let det = detect(cfg, home_dir);
    let (state, detail) = match &det {
        Detection::Running { endpoint, version } => ("running", json!({"endpoint": endpoint, "version": version})),
        Detection::Installed { binary } => ("installed", json!({"binary": binary})),
        Detection::Managed { binary } => {
            ("managed", json!({"binary": binary, "release": cfg.manifest.release.version}))
        }
        Detection::Missing => ("missing", json!({})),
    };
    let info = cfg.manifest.model(model);
    let on_disk = model_on_disk(cfg, home_dir, model);
    let ram = cfg.ram_override.or_else(ram_bytes);
    let loc = models_location(cfg, home_dir, &det);
    let free = cfg.free_override.or_else(|| crate::app::disk::available_bytes(&nearest_existing(&loc)));
    let verdict = info.map(|i| {
        let extra = match (&det, cfg.manifest.asset_for(&cfg.os)) {
            (Detection::Missing, Some(a)) => a.size * 2,
            _ => 0,
        };
        check_resources(i, ram, free, extra, &loc)
    });
    json!({
        "ollama": state,
        "ollama_detail": detail,
        "model": model,
        "model_on_disk": on_disk,
        "size_bytes": info.map(|i| i.approx_size_bytes),
        "size_words": info.map(|i| format!("about {}", gb(i.approx_size_bytes))),
        "ram_bytes": ram,
        "free_bytes": free,
        "can_download": info.is_some(),
        "enough": verdict.as_ref().map(|v| v.ok),
        "advice": verdict.as_ref().map(|v| v.messages.clone()).unwrap_or_default(),
        "suggest_api": verdict.as_ref().is_some_and(|v| v.suggest_api),
        "will_install_ollama": state == "missing",
        "release": {"version": cfg.manifest.release.version, "license": cfg.manifest.release.license, "source": cfg.manifest.release.source},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_pin_is_complete_and_hex() {
        let m = Manifest::embedded();
        assert_eq!(m.release.license, "MIT");
        let a = m.asset_for("macos").unwrap();
        assert_eq!(a.sha256.len(), 64);
        assert!(a.url.starts_with("https://github.com/ollama/ollama/releases/download/"));
        assert!(a.url.contains(&m.release.version));
        assert!(m.model("qwen3:8b").is_some());
        assert!(Manifest::parse(&MANIFEST.replace(&a.sha256, "abc")).is_err());
    }

    #[test]
    fn resources_say_what_is_missing_in_words() {
        let info = ModelInfo { name: "qwen3:8b".into(), approx_size_bytes: 5_200_000_000, ram_bytes: 8_000_000_000 };
        let p = Path::new("/x");
        let ok = check_resources(&info, Some(16_000_000_000), Some(100_000_000_000), 0, p);
        assert!(ok.ok && ok.messages.is_empty());
        let low_ram = check_resources(&info, Some(4_000_000_000), Some(100_000_000_000), 0, p);
        assert!(!low_ram.ok && low_ram.suggest_api && low_ram.messages[0].contains("Your own API"));
        // 15.1 GB free is one hundred MB short of 5.2 + 10.
        let low_disk = check_resources(&info, Some(16_000_000_000), Some(15_100_000_000), 0, p);
        assert!(!low_disk.ok && low_disk.messages[0].contains("free disk space"), "{:?}", low_disk);
        let edge = check_resources(&info, Some(8_000_000_000), Some(15_200_000_000), 0, p);
        assert!(edge.ok);
        // Unknown figures are said, and do not block.
        let unknown = check_resources(&info, None, None, 0, p);
        assert!(unknown.ok && unknown.messages.len() == 2);
        // Installing Ollama itself needs room too.
        assert!(!check_resources(&info, Some(16_000_000_000), Some(16_000_000_000), 2_000_000_000, p).ok);
    }

    #[test]
    fn model_files_are_found_where_ollama_keeps_them() {
        let d = tempfile::tempdir().unwrap();
        let p = model_manifest_path(d.path(), "qwen3:8b");
        assert!(p.ends_with("manifests/registry.ollama.ai/library/qwen3/8b"));
        assert!(model_manifest_path(d.path(), "me/tool:1").ends_with("registry.ollama.ai/me/tool/1"));
        assert!(model_manifest_path(d.path(), "phi").ends_with("library/phi/latest"));
    }

    #[test]
    fn urls_must_be_https_or_this_computer() {
        assert!(allowed_url("https://github.com/x"));
        assert!(allowed_url("http://127.0.0.1:9/x"));
        assert!(!allowed_url("http://example.com/x"));
        assert!(!allowed_url("file:///etc/passwd"));
    }
}
