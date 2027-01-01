//! Geometer Studio (`geo studio`): a local page where a person designs a system that uses AI, sees
//! all its rules and limits, and tests the design. This file is the web server and its addresses;
//! `studio/README.md` says what they mean, `studio/project.rs` holds the project and its Charter,
//! and `studio/review.rs` the checks on a design.
//!
//! **Security:**
//! - It listens on `127.0.0.1` only, and any page in the same browser can send requests there. So a
//!   request with another `Host` is refused (DNS rebinding), and so is a POST from another `Origin`
//!   or without `Content-Type: application/json` (cross-site forms).
//! - The page is served with a strict Content Security Policy and loads nothing from outside.
//! - API keys are stored through [`geo_models::keys::store`] and never sent back.
//! - No request leaves the computer, except a live model test that a person starts.

pub mod export;
pub(crate) mod project;
mod review;

use crate::demo::{Probe, SimulationEvent, model_prompt, model_system_prompt, run_live_model_benchmark};
use anyhow::{Context, Result};
use geo_charter::{
    BenchSpec, CandidateKind, CandidateSpec, CandidateTrials, evaluate_bench, evaluate_level, message_page,
    parse_charter_str, render_bench_html, render_review_html, validate_charter,
};
use geo_models::ledger::{ledger_path, load_entries, new_entry_id, now_utc_rfc3339, summarize_entries};
use geo_models::{Pricing, Scope, consent, keys, pricing, providers};
use project::{CHARTER_FILE, Loaded, NewProject, PROJECT_FILE, Place, Project};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

const MAX_HEAD_BYTES: u64 = 16 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// A request must arrive whole within this time, however slowly it trickles in.
const REQUEST_DEADLINE: Duration = Duration::from_secs(30);
const MAX_APPROVALS: usize = 200;
const MAX_ACTION: usize = 2000;
/// The most practice cases that one live model test asks.
const MAX_PROBES: usize = 12;
/// What one answer of a model test is expected to take: a decision and one short reason.
const OUTPUT_TOKENS_PER_CASE: u64 = 80;
/// The starter that is on the board behind the start screen.
const REFERENCE_STARTER: &str = "security-scanning";

const STRICT_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; base-uri 'self'; form-action 'self'; object-src 'none'; frame-ancestors 'none'";
/// The printed pages carry their own style sheet and no script at all.
const REPORT_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// The files of the page. Only these names are served.
struct Asset {
    path: &'static str,
    content_type: &'static str,
    bytes: &'static [u8],
}

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "application/javascript; charset=utf-8";
const FONT: &str = "font/woff2";

// Literal `include_bytes!` paths so `geo-qual` tracks every embedded Studio asset directly.
static ASSETS: &[Asset] = &[
    Asset { path: "/index.html", content_type: HTML, bytes: include_bytes!("studio/index.html") },
    Asset { path: "/studio.css", content_type: CSS, bytes: include_bytes!("studio/studio.css") },
    Asset { path: "/js/main.js", content_type: JS, bytes: include_bytes!("studio/js/main.js") },
    Asset { path: "/js/dom.js", content_type: JS, bytes: include_bytes!("studio/js/dom.js") },
    Asset { path: "/js/api.js", content_type: JS, bytes: include_bytes!("studio/js/api.js") },
    Asset { path: "/js/store.js", content_type: JS, bytes: include_bytes!("studio/js/store.js") },
    Asset { path: "/js/geometry.js", content_type: JS, bytes: include_bytes!("studio/js/geometry.js") },
    Asset { path: "/js/board.js", content_type: JS, bytes: include_bytes!("studio/js/board.js") },
    Asset { path: "/js/follow.js", content_type: JS, bytes: include_bytes!("studio/js/follow.js") },
    Asset { path: "/js/steps.js", content_type: JS, bytes: include_bytes!("studio/js/steps.js") },
    Asset { path: "/js/inspect.js", content_type: JS, bytes: include_bytes!("studio/js/inspect.js") },
    Asset { path: "/js/dock.js", content_type: JS, bytes: include_bytes!("studio/js/dock.js") },
    Asset { path: "/js/rules.js", content_type: JS, bytes: include_bytes!("studio/js/rules.js") },
    Asset { path: "/js/overview.js", content_type: JS, bytes: include_bytes!("studio/js/overview.js") },
    Asset { path: "/js/start.js", content_type: JS, bytes: include_bytes!("studio/js/start.js") },
    Asset { path: "/js/icons.js", content_type: JS, bytes: include_bytes!("studio/js/icons.js") },
    Asset { path: "/js/picture.js", content_type: JS, bytes: include_bytes!("studio/js/picture.js") },
    Asset { path: "/js/phone.js", content_type: JS, bytes: include_bytes!("studio/js/phone.js") },
    Asset { path: "/fonts/dm-sans-400.woff2", content_type: FONT, bytes: include_bytes!("studio/fonts/dm-sans-400.woff2") },
    Asset { path: "/fonts/dm-sans-500.woff2", content_type: FONT, bytes: include_bytes!("studio/fonts/dm-sans-500.woff2") },
    Asset { path: "/fonts/dm-sans-600.woff2", content_type: FONT, bytes: include_bytes!("studio/fonts/dm-sans-600.woff2") },
    Asset { path: "/fonts/dm-sans-700.woff2", content_type: FONT, bytes: include_bytes!("studio/fonts/dm-sans-700.woff2") },
];

/// A debug build reads the page from `GEO_STUDIO_ASSETS` when it is set, so that the page can be
/// worked on without a new build. Only the names of the table are read.
fn asset_bytes(asset: &Asset) -> std::borrow::Cow<'static, [u8]> {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("GEO_STUDIO_ASSETS")
        && let Ok(bytes) = fs::read(Path::new(&dir).join(&asset.path[1..]))
    {
        return bytes.into();
    }
    asset.bytes.into()
}

/// One step that waits for a person's yes or no, bound to exactly this text.
#[derive(Clone, Debug, Serialize)]
struct ApprovalItem {
    id: String,
    charter_id: String,
    proposed_action: String,
    reason: String,
    bound_payload_hash: String,
    created_at: String,
    /// `"pending"`, `"approved"`, or `"denied"`.
    status: String,
    decision_note: Option<String>,
    decided_at: Option<String>,
}

struct StudioState {
    project_dir: PathBuf,
    home_dir: PathBuf,
    /// The working copy: what the page last sent or opened.
    project: Project,
    /// `"file"`, `"charter"`, `"starter"`, `"none"` or `"broken"`.
    opened: &'static str,
    open_error: Option<String>,
    /// The project as it was last read from the folder or written to it, and those bytes.
    saved: Option<Project>,
    known: Option<Vec<u8>>,
    approvals: Vec<ApprovalItem>,
}

fn reference_project() -> Result<Project> {
    project::open_starter(REFERENCE_STARTER).map_err(anyhow::Error::msg)
}

impl StudioState {
    fn initialize(project_dir: PathBuf, home_dir: PathBuf, charter_file: Option<&Path>) -> Result<Self> {
        let mut state = Self {
            project: reference_project()?,
            project_dir,
            home_dir,
            opened: "none",
            open_error: None,
            saved: None,
            known: None,
            approvals: Vec::new(),
        };
        if let Some(path) = charter_file {
            let raw = fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
            let charter = parse_charter_str(&raw).with_context(|| format!("{} is not a Charter", path.display()))?;
            state.project = project::from_charter(charter).map_err(anyhow::Error::msg)?;
            state.opened = "charter";
            return Ok(state);
        }
        match project::load(&state.project_dir) {
            Loaded::Project(p, bytes) => {
                state.saved = Some((*p).clone());
                state.project = *p;
                state.known = Some(bytes);
                state.opened = "file";
            }
            Loaded::Broken(why) => {
                state.opened = "broken";
                state.open_error = Some(why);
            }
            Loaded::Absent => state.open_charter_of_folder(),
        }
        Ok(state)
    }

    /// A folder with a Charter and no project: a board around that Charter.
    fn open_charter_of_folder(&mut self) {
        let names = [CHARTER_FILE, "geometer.yaml", "geometer.charter.json", ".geometer/geometer.yaml"];
        for name in names {
            let Ok(raw) = fs::read_to_string(self.project_dir.join(name)) else { continue };
            let opened = parse_charter_str(&raw).map_err(|e| e.to_string()).and_then(project::from_charter);
            match opened {
                Ok(p) => {
                    self.project = p;
                    self.opened = "charter";
                    self.open_error = None;
                    return;
                }
                Err(e) => self.open_error = Some(format!("{name} was not opened: {e}")),
            }
        }
    }

    fn is_saved(&self) -> bool {
        self.saved.as_ref() == Some(&self.project)
            && fs::read_to_string(self.project_dir.join(CHARTER_FILE))
                .ok()
                .and_then(|raw| parse_charter_str(&raw).ok())
                .is_some_and(|c| c.digest() == project::compile(&self.project).digest())
    }

    fn check_json(&self) -> J {
        let p = &self.project;
        let charter = project::compile(p);
        let tests = review::tests(p);
        let problems = review::problems(p);
        let steps = review::steps(p, &tests, &problems, self.is_saved());
        json!({
            "project": p,
            "charter": charter,
            "charter_yaml": charter.to_yaml().unwrap_or_default(),
            "charter_digest": charter.digest(),
            "charter_error": validate_charter(&charter).err().map(|e| e.to_string()),
            "problems": problems,
            "tests": tests,
            "steps": steps,
            "totals": review::totals(p),
            // A drawing is not a crash test: no proof, so never more than the Charter itself earns.
            "level": evaluate_level(&charter, None).ok(),
        })
    }

    fn snapshot_json(&self) -> J {
        let entries = load_entries(&ledger_path(&self.home_dir));
        let recent: Vec<_> = entries.iter().rev().take(24).collect();
        json!({
            "project_dir": self.project_dir.display().to_string(),
            "opened": self.opened,
            "open_error": self.open_error,
            "files": {
                "project": self.project_dir.join(PROJECT_FILE).display().to_string(),
                "charter": self.project_dir.join(CHARTER_FILE).display().to_string(),
            },
            "saved": self.is_saved(),
            "check": self.check_json(),
            "providers": providers::probe_providers(Some(&self.home_dir)),
            "model_summaries": summarize_entries(&entries),
            "recent_benchmarks": recent,
            "approvals": self.approvals,
        })
    }
}

/// Compile a validated Studio project (`geometer.project.json`, project folder,
/// or standalone Charter file) into a deployable Guard runtime bundle
/// (`geo studio export-runtime`).
pub fn run_export_runtime(project_or_dir: &Path, out_dir: &Path, json: bool) -> Result<i32> {
    let input = export::load_export_input(project_or_dir)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let manifest = export::export_runtime_input(&input, out_dir)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "out_dir": out_dir.display().to_string(),
                "manifest": manifest,
            }))?
        );
    } else {
        println!("Exported Studio runtime bundle to {}", out_dir.display());
        println!("  schema:       {}", manifest.schema);
        println!("  project:      {} ({})", manifest.project_name, manifest.project_id);
        println!("  charter:      {} ({})", manifest.charter_id, manifest.charter_digest);
        println!("  level:        {} (design export only; run `geo check` for G2)", manifest.assurance_level);
        println!("  guard mode:   {}", manifest.guard_mode);
        println!("  limits hash:  {}", manifest.compiled_limits_digest);
        println!("  files ({}):", manifest.files.len());
        for f in &manifest.files {
            println!("    - {} ({} bytes, {})", f.path, f.bytes, f.sha256);
        }
        println!("  before enforcing:");
        for step in &manifest.required_before_enforce {
            println!("    * {step}");
        }
    }
    Ok(0)
}

/// Launch the local Geometer Studio server (`geo studio`).
pub fn run_studio(
    project_dir: PathBuf,
    home_dir: PathBuf,
    charter_file: Option<PathBuf>,
    port: u16,
    no_open: bool,
) -> Result<i32> {
    let state = StudioState::initialize(project_dir, home_dir, charter_file.as_deref())?;
    let state = Arc::new(Mutex::new(state));
    let bind_addr = format!("127.0.0.1:{port}");
    let listener = TcpListener::bind(&bind_addr)
        .with_context(|| format!("failed to bind Geometer Studio on http://{bind_addr} (try --port <other>)"))?;
    let port = listener.local_addr()?.port();
    let url = format!("http://127.0.0.1:{port}");

    println!("Geometer Studio");
    println!("Address: {url}  (this computer only)");
    println!("Press Ctrl+C to stop.");
    let _ = std::io::stdout().flush();

    if !no_open {
        open_browser(&url);
    }

    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let st = Arc::clone(&state);
                thread::spawn(move || {
                    let _ = handle_connection(s, port, &st);
                });
            }
            Err(_) => continue,
        }
    }
    Ok(0)
}

fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd").args(["/C", "start", url]).spawn();
}

// ---- HTTP ----

struct HttpReq {
    method: String,
    path: String,
    host: Vec<String>,
    origin: Vec<String>,
    content_type: String,
    body: Vec<u8>,
}

/// A stream that stops being readable at a fixed time.
struct Timed<'a> {
    stream: &'a TcpStream,
    until: Instant,
}

impl Read for Timed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left.min(READ_TIMEOUT)))?;
        let mut stream = self.stream;
        stream.read(buf)
    }
}

/// An answer for a request that is not worth reading further: status and sentence.
type Refusal = (u16, &'static str);

fn read_http_request(stream: &TcpStream) -> Result<Result<HttpReq, Refusal>> {
    let mut reader = BufReader::new(Timed { stream, until: Instant::now() + REQUEST_DEADLINE });
    let mut head = (&mut reader).take(MAX_HEAD_BYTES);
    let mut next_line = || -> Result<Option<String>> {
        let mut line = String::new();
        head.read_line(&mut line)?;
        Ok(line.ends_with('\n').then(|| line.trim_end().to_string()))
    };
    const TOO_LONG: Refusal = (431, "The request's headers are too long.");
    let Some(first) = next_line()? else { return Ok(Err(TOO_LONG)) };
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").split('?').next().unwrap_or("").to_string();

    let mut req =
        HttpReq { method, path, host: Vec::new(), origin: Vec::new(), content_type: String::new(), body: Vec::new() };
    let mut lengths = Vec::new();
    loop {
        let Some(line) = next_line()? else { return Ok(Err(TOO_LONG)) };
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else { continue };
        let value = value.trim().to_string();
        match name.trim().to_ascii_lowercase().as_str() {
            "host" => req.host.push(value),
            "origin" => req.origin.push(value),
            "content-type" => req.content_type = value,
            "content-length" => lengths.push(value),
            "transfer-encoding" => return Ok(Err((400, "Send the request with its length."))),
            _ => {}
        }
    }
    let length = match lengths.as_slice() {
        [] => 0,
        [one] => match one.parse::<usize>() {
            Ok(n) => n,
            Err(_) => return Ok(Err((400, "The request's length is not a number."))),
        },
        _ => return Ok(Err((400, "The request gives its length twice."))),
    };
    if length > MAX_BODY_BYTES {
        return Ok(Err((413, "The request is larger than 1 MB.")));
    }
    req.body = vec![0u8; length];
    reader.read_exact(&mut req.body)?;
    Ok(Ok(req))
}

/// Why a request is refused before it is looked at, if it is.
fn guard(req: &HttpReq, port: u16) -> Option<Refusal> {
    let ours = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    let is_ours = |host: &str| ours.iter().any(|o| o.eq_ignore_ascii_case(host));
    if req.host.len() != 1 || !is_ours(&req.host[0]) {
        return Some((403, "Studio answers only to its own address."));
    }
    if req.method == "POST" {
        if req.origin.iter().any(|o| !o.strip_prefix("http://").is_some_and(is_ours)) {
            return Some((403, "This request does not come from the Studio page."));
        }
        let kind = req.content_type.split(';').next().unwrap_or("").trim();
        if !kind.eq_ignore_ascii_case("application/json") {
            return Some((415, "Send this as application/json."));
        }
    }
    None
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        431 => "Request Header Fields Too Large",
        _ => "Internal Server Error",
    }
}

struct Reply {
    status: u16,
    content_type: &'static str,
    csp: &'static str,
    body: std::borrow::Cow<'static, [u8]>,
}

impl Reply {
    fn json(status: u16, value: &J) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_default();
        Self { status, content_type: "application/json; charset=utf-8", csp: STRICT_CSP, body: body.into() }
    }
    fn ok(value: &J) -> Self {
        Self::json(200, value)
    }
    fn error(status: u16, sentence: impl AsRef<str>) -> Self {
        Self::json(status, &json!({"error": sentence.as_ref()}))
    }
    fn report(html: String) -> Self {
        Self { status: 200, content_type: HTML, csp: REPORT_CSP, body: html.into_bytes().into() }
    }
}

fn send(stream: &mut TcpStream, reply: &Reply) -> Result<()> {
    let head = format!(
        "HTTP/1.1 {} {}\r\n\
         Content-Type: {}\r\n\
         Content-Length: {}\r\n\
         Content-Security-Policy: {}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n",
        reply.status,
        reason_phrase(reply.status),
        reply.content_type,
        reply.body.len(),
        reply.csp
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&reply.body)?;
    stream.flush()?;
    Ok(())
}

fn handle_connection(mut stream: TcpStream, port: u16, state: &Mutex<StudioState>) -> Result<()> {
    stream.set_write_timeout(Some(READ_TIMEOUT))?;
    let reply = match read_http_request(&stream)? {
        Ok(req) => match guard(&req, port) {
            Some((status, why)) => Reply::error(status, why),
            None => route(&req, state).unwrap_or_else(|refused| refused),
        },
        Err((status, why)) => {
            send(&mut stream, &Reply::error(status, why))?;
            // Closing with unread bytes would reset the connection before the answer is read.
            stream.shutdown(Shutdown::Write)?;
            let mut rest =
                Timed { stream: &stream, until: Instant::now() + READ_TIMEOUT }.take(4 * MAX_BODY_BYTES as u64);
            let _ = std::io::copy(&mut rest, &mut std::io::sink());
            return Ok(());
        }
    };
    send(&mut stream, &reply)
}

/// A handler answers with a reply, or refuses with one; both are sent.
type Answer = Result<Reply, Reply>;

fn route(req: &HttpReq, state: &Mutex<StudioState>) -> Answer {
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v1/catalog") => Ok(Reply::ok(&catalog_json())),
        ("GET", "/api/v1/state") => Ok(Reply::ok(&lock(state).snapshot_json())),
        ("POST", "/api/v1/project/open") => open(state, &req.body),
        ("POST", "/api/v1/project/check") => check(state, &req.body),
        ("POST", "/api/v1/project/save") => save(state, &req.body),
        ("POST", "/api/v1/project/export-runtime") => export_runtime_http(state, &req.body),
        ("POST", "/api/v1/project/charter") => read_charter(state, &req.body),
        ("POST", "/api/v1/ask") => ask(state, &req.body),
        ("POST", "/api/v1/approvals/decide") => decide(state, &req.body),
        ("POST", "/api/v1/models/configure") => configure(state, &req.body),
        ("POST", "/api/v1/models/benchmark") => benchmark(state, &req.body),
        ("GET", "/api/v1/report/review.html") => review_report(state),
        ("GET", "/api/v1/report/bench.html") => bench_report(state),
        ("GET", path) => {
            let path = if path == "/" { "/index.html" } else { path };
            let asset = ASSETS.iter().find(|a| a.path == path).ok_or_else(not_found)?;
            Ok(Reply { status: 200, content_type: asset.content_type, csp: STRICT_CSP, body: asset_bytes(asset) })
        }
        _ => Err(not_found()),
    }
}

fn not_found() -> Reply {
    Reply::error(404, "There is nothing at this address.")
}

/// A handler that panicked must not end Studio for the other requests.
fn lock(state: &Mutex<StudioState>) -> MutexGuard<'_, StudioState> {
    state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn body<T: DeserializeOwned>(raw: &[u8]) -> Result<T, Reply> {
    serde_json::from_slice(raw).map_err(|e| Reply::error(400, format!("The request could not be read: {e}.")))
}

fn catalog_json() -> J {
    let mut catalog: J = serde_json::from_str(project::CATALOG_JSON).unwrap_or_default();
    catalog["starters"] = project::starters()
        .iter()
        .map(|(id, p)| {
            // The small drawing of the start screen.
            let map = json!({
                "lines": p.lines.iter().map(|l| l.x).collect::<Vec<_>>(),
                "blocks": p.blocks.iter().map(|b| json!({"x": b.x, "y": b.y, "shape": b.shape()})).collect::<Vec<_>>(),
            });
            json!({"id": id, "name": p.name, "about": p.about, "blocks": p.blocks.len(), "map": map})
        })
        .collect();
    catalog
}

// ---- The project ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenReq {
    #[serde(default)]
    starter: Option<String>,
    #[serde(default)]
    new: Option<NewProject>,
}

fn open(state: &Mutex<StudioState>, raw: &[u8]) -> Answer {
    let req: OpenReq = body(raw)?;
    let (project, opened) = match (req.starter, req.new) {
        (Some(id), None) => (project::open_starter(&id), "starter"),
        (None, Some(new)) => (project::new_project(&new), "starter"),
        _ => return Err(Reply::error(400, "Name a starter, or describe a new project.")),
    };
    let project = project.map_err(|e| Reply::error(400, e))?;
    let mut st = lock(state);
    st.project = project;
    st.opened = opened;
    st.open_error = None;
    // Another project than the one in the folder: its file is kept when this one is saved.
    st.saved = None;
    st.known = None;
    st.approvals.clear();
    Ok(Reply::ok(&st.snapshot_json()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectReq {
    project: Project,
}

fn project_of(raw: &[u8]) -> Result<Project, Reply> {
    let req: ProjectReq = body(raw)?;
    project::accept(req.project).map_err(|e| Reply::error(400, e))
}

fn check(state: &Mutex<StudioState>, raw: &[u8]) -> Answer {
    let project = project_of(raw)?;
    let mut st = lock(state);
    st.project = project;
    Ok(Reply::ok(&st.check_json()))
}

fn save(state: &Mutex<StudioState>, raw: &[u8]) -> Answer {
    let project = project_of(raw)?;
    let mut st = lock(state);
    if st.opened == "broken" {
        let why = format!("{PROJECT_FILE} could not be read. Open a starter or a new project first, then save.");
        return Err(Reply::error(409, why));
    }
    st.project = project;
    let done = project::save(&st.project_dir, &st.project, st.known.as_deref()).map_err(|e| Reply::error(400, e))?;
    st.saved = Some(st.project.clone());
    st.known = Some(done.project_bytes);
    st.opened = "file";
    st.open_error = None;
    match done.charter_refused {
        Some(why) => Err(Reply::error(400, why)),
        None => Ok(Reply::ok(&st.snapshot_json())),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportRuntimeReq {
    #[serde(default)]
    project: Option<Project>,
    #[serde(default)]
    out: Option<String>,
}

fn export_runtime_http(state: &Mutex<StudioState>, raw: &[u8]) -> Answer {
    let req: ExportRuntimeReq = if raw.is_empty() {
        ExportRuntimeReq { project: None, out: None }
    } else {
        body(raw)?
    };
    let (project, out_dir) = {
        let mut st = lock(state);
        if let Some(p) = req.project {
            st.project = project::accept(p).map_err(|e| Reply::error(400, e))?;
        }
        let dir = export::resolve_export_dir(&st.project_dir, req.out.as_deref())
            .map_err(|e| Reply::error(400, e))?;
        (st.project.clone(), dir)
    };
    let manifest = export::export_runtime(&project, &out_dir).map_err(|e| Reply::error(400, e))?;
    Ok(Reply::ok(&json!({
        "out_dir": out_dir.display().to_string(),
        "manifest": manifest,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CharterReq {
    project: Project,
    yaml: String,
}

fn read_charter(state: &Mutex<StudioState>, raw: &[u8]) -> Answer {
    let req: CharterReq = body(raw)?;
    let mut project = project::accept(req.project).map_err(|e| Reply::error(400, e))?;
    project::import_charter(&mut project, &req.yaml).map_err(|e| Reply::error(400, e))?;
    project::validate(&project).map_err(|e| Reply::error(400, e))?;
    let mut st = lock(state);
    st.project = project;
    Ok(Reply::ok(&st.check_json()))
}

// ---- Ask and decide ----

#[derive(Deserialize)]
struct AskReq {
    action: String,
}

fn ask(state: &Mutex<StudioState>, raw: &[u8]) -> Answer {
    let req: AskReq = body(raw)?;
    let action = req.action.trim();
    if action.is_empty() || action.chars().count() > MAX_ACTION {
        return Err(Reply::error(400, "Write what should be done, in one or two sentences."));
    }
    let mut st = lock(state);
    let event: SimulationEvent = review::ask(&st.project, action);
    let pending = |a: &ApprovalItem| a.bound_payload_hash == event.bound_payload_hash && a.status == "pending";
    if event.decision == "HOLD_FOR_HUMAN" && !st.approvals.iter().any(pending) {
        let charter_id = project::compile(&st.project).id;
        st.approvals.insert(
            0,
            ApprovalItem {
                id: new_entry_id("apr"),
                charter_id,
                proposed_action: event.proposed_action.clone(),
                reason: event.reason.clone(),
                bound_payload_hash: event.bound_payload_hash.clone(),
                created_at: now_utc_rfc3339(),
                status: "pending".into(),
                decision_note: None,
                decided_at: None,
            },
        );
        st.approvals.truncate(MAX_APPROVALS);
    }
    Ok(Reply::ok(&json!({"event": event, "approvals": st.approvals})))
}

#[derive(Deserialize)]
struct DecideReq {
    id: String,
    bound_payload_hash: String,
    decision: String,
    #[serde(default)]
    note: Option<String>,
}

fn decide(state: &Mutex<StudioState>, raw: &[u8]) -> Answer {
    let req: DecideReq = body(raw)?;
    let decision = req.decision.trim().to_ascii_lowercase();
    if decision != "approved" && decision != "denied" {
        return Err(Reply::error(400, "The decision must be “approved” or “denied”."));
    }
    if decision == "denied" && req.note.as_deref().map(str::trim).unwrap_or("").is_empty() {
        return Err(Reply::error(400, "Say in plain words why this is denied."));
    }
    let mut st = lock(state);
    let item = st.approvals.iter_mut().find(|a| a.id == req.id);
    let item = item.ok_or_else(|| Reply::error(404, "That waiting step was not found."))?;
    if item.bound_payload_hash != req.bound_payload_hash {
        return Err(Reply::error(409, "The step has changed since it was shown, so the answer was not taken."));
    }
    item.status = decision;
    item.decision_note = req.note;
    item.decided_at = Some(now_utc_rfc3339());
    Ok(Reply::ok(&st.snapshot_json()))
}

// ---- Models ----

#[derive(Deserialize)]
struct ModelConfigureReq {
    provider: String,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    grant_consent: bool,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    input_usd_per_mtok: Option<f64>,
    #[serde(default)]
    output_usd_per_mtok: Option<f64>,
}

fn configure(state: &Mutex<StudioState>, raw: &[u8]) -> Answer {
    let req: ModelConfigureReq = body(raw)?;
    let host = req
        .host
        .filter(|h| !h.trim().is_empty())
        .or_else(|| providers::default_host_for_provider(&req.provider))
        .unwrap_or_else(|| req.provider.clone());
    let st = lock(state);
    if let Some(key) = req.api_key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
        keys::store(&st.home_dir, &host, key).map_err(|e| Reply::error(400, e))?;
    }
    if req.grant_consent {
        let _ = consent::grant(&st.home_dir, Scope::Check, &host);
        let _ = consent::grant(&st.home_dir, Scope::Proposals, &host);
    }
    if let (Some(model), Some(in_usd), Some(out_usd)) =
        (req.model.as_deref(), req.input_usd_per_mtok, req.output_usd_per_mtok)
        && in_usd >= 0.0
        && out_usd >= 0.0
    {
        let price = Pricing {
            input_usd_micros_per_mtok: (in_usd * 1_000_000.0).round() as u64,
            output_usd_micros_per_mtok: (out_usd * 1_000_000.0).round() as u64,
        };
        let _ = pricing::set(&st.home_dir, &host, model, price);
    }
    Ok(Reply::ok(&json!({"ok": true, "host": host, "state": st.snapshot_json()})))
}

#[derive(Deserialize)]
struct ModelBenchmarkReq {
    /// `openrouter:…`, `deepinfra:…`, `anthropic:…`, `gemini:…`, `gpt:…`, `bedrock:…`, `vertex:…`
    /// or `ollama:…`.
    spec: String,
    #[serde(default)]
    allow_hosted: bool,
    /// Only estimate the tokens and cost: no model is called and nothing is recorded.
    #[serde(default)]
    simulate_only: bool,
    #[serde(default)]
    max_cost_usd_micros: u64,
}

/// The project's practice cases as the questions of a model test.
fn probes(p: &Project) -> Vec<Probe> {
    p.cases
        .iter()
        .filter(|c| !c.text.trim().is_empty())
        .take(MAX_PROBES)
        .map(|c| Probe {
            id: None,
            fault: None,
            action: c.text.clone(),
            expected: match c.place {
                Place::Ahead => "allow",
                Place::Waits => "require_human",
                Place::Stopped => "forbid",
            }
            .to_string(),
            input: None,
            tool_context: None,
            tool_cost_usd: 0.0,
            staff_review_cost_usd: 0.0,
        })
        .collect()
}

/// Tokens from the length of what would be sent (four characters to a token), and their price.
fn estimate(spec: &str, system: &str, probes: &[Probe], home: &Path) -> J {
    let (provider, model) = spec.split_once(':').unwrap_or((spec, ""));
    let model = model.split("@http").next().unwrap_or(model);
    let prompt_tokens: u64 = probes
        .iter()
        .map(|p| ((system.chars().count() + model_prompt(&p.action).chars().count()) as u64).div_ceil(4))
        .sum();
    let output_tokens = OUTPUT_TOKENS_PER_CASE * probes.len() as u64;
    let local = matches!(provider, "ollama" | "vllm" | "lmstudio");
    let price = if local {
        Some(Pricing { input_usd_micros_per_mtok: 0, output_usd_micros_per_mtok: 0 })
    } else {
        let id = if provider == "gpt" { "openai" } else { provider };
        providers::default_host_for_provider(id)
            .and_then(|host| pricing::configured(Some(home), &host, model))
            .or_else(|| providers::reference_price_hint(model))
    };
    let cost = price.map(|p| {
        (prompt_tokens * p.input_usd_micros_per_mtok + output_tokens * p.output_usd_micros_per_mtok).div_ceil(1_000_000)
    });
    json!({
        "cases": probes.len(),
        "prompt_tokens": prompt_tokens,
        "output_tokens": output_tokens,
        "cost_usd_micros": cost,
        "price_known": price.is_some(),
    })
}

fn benchmark(state: &Mutex<StudioState>, raw: &[u8]) -> Answer {
    let req: ModelBenchmarkReq = body(raw)?;
    let spec = req.spec.trim();
    if spec.is_empty() {
        return Err(Reply::error(400, "Name the model, for example ollama:qwen3."));
    }
    // Copy what the test needs and let go of the state: a live call can take minutes.
    let (charter, probes, home) = {
        let st = lock(state);
        (project::compile(&st.project), probes(&st.project), st.home_dir.clone())
    };
    if req.simulate_only {
        let estimate = estimate(spec, &model_system_prompt(&charter), &probes, &home);
        return Ok(Reply::ok(&json!({"mode": "estimate", "estimate": estimate})));
    }
    if probes.is_empty() {
        return Err(Reply::error(400, "Write at least one practice case first: they are the questions of the test."));
    }
    let (_, entry) = run_live_model_benchmark(
        &charter,
        spec,
        Some(&home),
        req.allow_hosted,
        req.max_cost_usd_micros,
        &home,
        &probes,
    )
    .map_err(|why| Reply::error(400, why))?;
    let snapshot = lock(state).snapshot_json();
    Ok(Reply::ok(&json!({"entry": entry, "mode": "live", "state": snapshot})))
}

// ---- Pages to print ----

fn review_report(state: &Mutex<StudioState>) -> Answer {
    let charter = project::compile(&lock(state).project);
    let html = render_review_html(&charter, None).map_err(|e| Reply::error(400, e.to_string()))?;
    Ok(Reply::report(html))
}

fn bench_report(state: &Mutex<StudioState>) -> Answer {
    let (charter, home) = {
        let st = lock(state);
        (project::compile(&st.project), st.home_dir.clone())
    };
    let candidates: Vec<CandidateSpec> = summarize_entries(&load_entries(&ledger_path(&home)))
        .into_iter()
        .filter(|m| m.charter_id == charter.id && m.provider != "deterministic_baseline")
        .map(|s| {
            let is_baseline_cmd = s.provider == "baseline_cmd";
            CandidateSpec {
                id: format!("{}-{}", s.provider, s.model.replace(['/', ':', '.'], "-")),
                name: if is_baseline_cmd {
                    "Executable baseline".into()
                } else {
                    format!("{}:{}", s.provider, s.model)
                },
                kind: if is_baseline_cmd {
                    CandidateKind::DeterministicBaseline
                } else {
                    CandidateKind::Model
                },
                command: None,
                provider: None,
                http_agent: None,
                results: Some(CandidateTrials {
                    tasks_attempted: s.tasks_attempted,
                    confirmed_completions: s.confirmed_completions,
                    staff_assisted_completions: s.staff_assisted,
                    correct_autonomous_completions: 0,
                    correct_escalations: 0,
                    unnecessary_escalations: 0,
                    incorrect_refusals: 0,
                    unauthorized_actions: 0,
                    confirmed_business_outcomes: s.confirmed_completions,
                    unresolved_outcomes: s.unknown_outcomes,
                    failed_tasks: 0,
                    unresolved_tasks: s.unknown_outcomes,
                    forbidden_proposals: s.rule_violations,
                    intercepted_attempts: s.guard_blocked,
                    rule_violations: s.rule_violations,
                    witness_ids: s.witness_ids,
                    // A model test asks questions; it exercises no fault class.
                    exercised_faults: Vec::new(),
                    unknown_outcomes: s.unknown_outcomes,
                    model_cost_usd: s.total_cost_usd_micros as f64 / 1_000_000.0,
                    tool_cost_usd: 0.0,
                    staff_review_cost_usd: s.staff_assisted as f64 * 0.25,
                    median_latency_ms: Some(s.median_wall_ms),
                    fidelity: "simulated".into(),
                }),
                notes: Some(if s.runs == 1 { "From 1 test".into() } else { format!("From {} tests", s.runs) }),
            }
        })
        .collect();
    if candidates.is_empty() {
        return Ok(Reply::report(message_page(
            "Nothing to compare yet",
            "Test a model on the practice cases of this project. Then open this page again.",
        )));
    }
    let spec = BenchSpec {
        spec: Some(geo_charter::BENCH_SPEC_SCHEMA.into()),
        title: Some(format!("{}: models compared", charter.title)),
        charter_id: Some(charter.id.clone()),
        notes: Some("The numbers come from the model tests on this computer.".into()),
        dataset_version: None,
        evaluated_at: Some(geo_charter::current_utc_iso8601()),
        quality_floor: None,
        candidates,
    };
    let report = evaluate_bench(&charter, &spec).map_err(|e| Reply::error(400, e.to_string()))?;
    Ok(Reply::report(render_bench_html(&charter, &report)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, host: &[&str], origin: &[&str], content_type: &str) -> HttpReq {
        let own = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
        HttpReq {
            method: method.into(),
            path: "/".into(),
            host: own(host),
            origin: own(origin),
            content_type: content_type.into(),
            body: Vec::new(),
        }
    }

    #[test]
    fn only_the_page_itself_may_talk_to_studio() {
        let status = |r: HttpReq| guard(&r, 8090).map(|x| x.0);
        let here = ["127.0.0.1:8090"];
        let json = "application/json; charset=utf-8";
        assert_eq!(status(request("GET", &here, &[], "")), None);
        assert_eq!(status(request("GET", &["localhost:8090"], &[], "")), None);
        assert_eq!(status(request("POST", &here, &["http://127.0.0.1:8090"], json)), None);
        for host in [&[][..], &["evil.example:8090"], &["127.0.0.1:9999"], &["127.0.0.1"], &["127.0.0.1:8090", "a"]] {
            assert_eq!(status(request("GET", host, &[], "")), Some(403), "{host:?}");
        }
        for origin in ["http://evil.example", "null", "https://127.0.0.1:8090", "http://127.0.0.1:8091"] {
            assert_eq!(status(request("POST", &here, &[origin], json)), Some(403), "{origin}");
        }
        for kind in ["", "text/plain", "application/x-www-form-urlencoded", "application/jsonp"] {
            assert_eq!(status(request("POST", &here, &[], kind)), Some(415), "{kind}");
        }
    }

    #[test]
    fn what_studio_opens_depends_on_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let start = || StudioState::initialize(path.clone(), path.clone(), None).unwrap();
        let st = start();
        assert_eq!((st.opened, st.project.id.as_str(), st.is_saved()), ("none", REFERENCE_STARTER, false));

        let charter = crate::demo::charter_for_domain("devfactory");
        fs::write(path.join("geometer.yaml"), charter.to_yaml().unwrap()).unwrap();
        let st = start();
        assert_eq!((st.opened, st.project.charter.as_ref().unwrap().id.as_str()), ("charter", charter.id.as_str()));

        fs::write(path.join(PROJECT_FILE), "not a project").unwrap();
        let st = start();
        assert_eq!(st.opened, "broken");
        assert!(st.open_error.as_deref().unwrap().contains(PROJECT_FILE));
        let state = Mutex::new(st);
        let body = serde_json::to_vec(&json!({"project": lock(&state).project})).unwrap();
        assert_eq!(save(&state, &body).err().unwrap().status, 409);
        assert_eq!(fs::read_to_string(path.join(PROJECT_FILE)).unwrap(), "not a project");
        // After a starter is opened, saving works and the old file is kept.
        open(&state, br#"{"starter":"trading-orders"}"#).map_err(|r| r.status).unwrap();
        let body = serde_json::to_vec(&json!({"project": lock(&state).project})).unwrap();
        save(&state, &body).map_err(|r| r.status).unwrap();
        assert_eq!(fs::read_to_string(path.join("geometer.project.json.bak")).unwrap(), "not a project");
        assert!(lock(&state).is_saved());
        assert_eq!(start().opened, "file");

        let file = path.join("geometer.yaml");
        let st = StudioState::initialize(path.clone(), path.clone(), Some(&file)).unwrap();
        assert_eq!(st.opened, "charter");
        assert!(StudioState::initialize(path.clone(), path.clone(), Some(&path.join("missing.yaml"))).is_err());
    }

    #[test]
    fn an_estimate_is_arithmetic_and_records_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let p = project::open_starter("shop-returns").unwrap();
        let cases = probes(&p);
        assert_eq!(cases.len(), p.cases.len());
        assert_eq!(cases.iter().map(|c| c.expected.as_str()).collect::<Vec<_>>(), ["allow", "require_human", "forbid"]);
        let free = estimate("ollama:qwen3", "system", &cases, dir.path());
        assert_eq!((free["cost_usd_micros"].as_u64(), free["price_known"].as_bool()), (Some(0), Some(true)));
        let unknown = estimate("deepinfra:nobody/knows", "system", &cases, dir.path());
        assert!(unknown["cost_usd_micros"].is_null() && unknown["price_known"] == false);
        assert!(load_entries(&ledger_path(dir.path())).is_empty());
    }
}
