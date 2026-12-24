//! Local visual **Geometer Studio** (`geo studio` / `npx -y @geometer/cli studio`).
//!
//! A focused, zero-dependency, single-binary local web workbench for designing
//! `geometer.charter/1` boundaries, running Play Mode fault simulations, plugging
//! in open & proprietary AI models with automatic performance benchmarking,
//! testing Guard routing & human approvals, and exporting offline-verifiable
//! executive review HTML reports.
//!
//! **Security & privacy posture:**
//! - Binds strictly to loopback (`127.0.0.1:<port>`) by default.
//! - Strict Content Security Policy (`default-src 'self'; script-src 'self'; style-src 'self'`)
//!   with zero external CDNs, zero inline scripts, and zero inline styles.
//! - API keys configured in Studio are persisted via [`geo_models::keys::store`]
//!   (macOS Keychain or 0600 local file) and are NEVER echoed back over HTTP.

use crate::demo::{
    ApprovalItem, PlayModeResult, baseline_candidate_for, charter_for_domain,
    evaluate_action_against_charter, play_fault_catalog, preset_catalog,
    run_live_model_benchmark, run_play_mode,
};
use anyhow::{Context, Result};
use geo_charter::{
    BenchSpec, Charter, evaluate_bench, evaluate_level, parse_charter_str, render_bench_html,
    render_review_html, validate_charter,
};
use geo_models::ledger::{
    BenchmarkEntry, append_entry, ledger_path, load_entries, new_entry_id, now_utc_rfc3339,
    summarize_entries,
};
use geo_models::{Pricing, Scope, consent, keys, pricing, providers};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

const STUDIO_HTML: &str = include_str!("studio/index.html");
const STUDIO_CSS: &str = include_str!("studio/studio.css");
const STUDIO_JS: &str = include_str!("studio/studio.js");

const MAX_HTTP_BODY_BYTES: usize = 256 * 1024;
const STRICT_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; base-uri 'self'; form-action 'self'; object-src 'none'; frame-ancestors 'none'";

/// Mutable in-memory Studio session state synchronized with local `.geometer/` files.
pub struct StudioState {
    pub project_dir: PathBuf,
    pub home_dir: PathBuf,
    pub active_preset: String,
    pub charter: Charter,
    pub last_play: PlayModeResult,
    pub recent_events: Vec<crate::demo::SimulationEvent>,
    pub approvals: Vec<ApprovalItem>,
}

impl StudioState {
    pub fn initialize(project_dir: PathBuf, home_dir: PathBuf, charter_file: Option<&Path>) -> Self {
        let (active_preset, charter) = if let Some(path) = charter_file {
            match fs::read_to_string(path).ok().and_then(|raw| parse_charter_str(&raw).ok()) {
                Some(c) => ("custom".to_string(), c),
                None => ("devfactory".to_string(), charter_for_domain("devfactory")),
            }
        } else {
            // Auto-detect an existing project Charter if present.
            let candidate_paths = [
                project_dir.join("geometer.yaml"),
                project_dir.join("geometer.charter.yaml"),
                project_dir.join("geometer.charter.json"),
                project_dir.join(".geometer/geometer.yaml"),
            ];
            let loaded = candidate_paths
                .iter()
                .find_map(|p| fs::read_to_string(p).ok().and_then(|raw| parse_charter_str(&raw).ok()));
            match loaded {
                Some(c) => {
                    let key = preset_catalog()
                        .into_iter()
                        .find(|m| m.charter_id == c.id)
                        .map(|m| m.key)
                        .unwrap_or_else(|| "custom".into());
                    (key, c)
                }
                None => ("devfactory".to_string(), charter_for_domain("devfactory")),
            }
        };

        let last_play = run_play_mode(&charter, &[]);
        let mut approvals = Vec::new();
        for ev in &last_play.events {
            if ev.decision == "HOLD_FOR_HUMAN" {
                approvals.push(ApprovalItem {
                    id: new_entry_id("apr"),
                    charter_id: charter.id.clone(),
                    proposed_action: ev.proposed_action.clone(),
                    reason: ev.reason.clone(),
                    bound_payload_hash: ev.bound_payload_hash.clone(),
                    created_at: last_play.ran_at.clone(),
                    status: "pending".into(),
                    decision_note: None,
                    decided_at: None,
                });
            }
        }
        let recent_events = last_play.events.clone();

        // Ensure the performance ledger has at least one deterministic baseline observation so charts are immediately informative.
        let lpath = ledger_path(&home_dir);
        if load_entries(&lpath).is_empty() {
            let baseline = BenchmarkEntry {
                id: new_entry_id("baseline"),
                recorded_at: now_utc_rfc3339(),
                provider: "deterministic_baseline".into(),
                model: "guard-rules-v1".into(),
                identity: "deterministic_baseline:guard-rules-v1".into(),
                charter_id: charter.id.clone(),
                run_kind: "studio_init".into(),
                fidelity: "simulated".into(),
                tasks_attempted: last_play.attempted,
                confirmed_completions: last_play.attempted,
                staff_assisted: last_play.held_for_human,
                guard_blocked: last_play.guard_blocked,
                rule_violations: 0,
                unknown_outcomes: 0,
                witness_ids: vec![],
                prompt_tokens: 0,
                output_tokens: 0,
                wall_ms: last_play.total_wall_ms,
                cost_usd_micros: 0,
                cost_unknown: false,
                outcome_kind: "completed".into(),
            };
            let _ = append_entry(&lpath, &baseline);
        }

        Self {
            project_dir,
            home_dir,
            active_preset,
            charter,
            last_play,
            recent_events,
            approvals,
        }
    }

    fn snapshot_json(&self) -> J {
        let digest = self.charter.digest();
        let yaml = self
            .charter
            .to_yaml()
            .unwrap_or_else(|_| serde_json::to_string_pretty(&self.charter).unwrap_or_default());
        let level_eval = evaluate_level(&self.charter, Some(&self.last_play.proof)).ok();
        let ledger_entries = load_entries(&ledger_path(&self.home_dir));
        let model_summaries = summarize_entries(&ledger_entries);
        let provider_probes = providers::probe_providers(Some(&self.home_dir));

        let recent_runs: Vec<&BenchmarkEntry> = ledger_entries.iter().rev().take(24).collect();
        let pending_approvals = self.approvals.iter().filter(|a| a.status == "pending").count();

        json!({
            "project_dir": self.project_dir.display().to_string(),
            "active_preset": self.active_preset,
            "presets": preset_catalog(),
            "fault_catalog": play_fault_catalog(),
            "charter": self.charter,
            "charter_yaml": yaml,
            "charter_digest": digest,
            "level": level_eval,
            "play_mode": self.last_play,
            "recent_events": self.recent_events,
            "approvals": self.approvals,
            "pending_approvals": pending_approvals,
            "providers": provider_probes,
            "model_summaries": model_summaries,
            "recent_benchmarks": recent_runs,
        })
    }
}

/// Launch the local Geometer Studio server (`geo studio`).
pub fn run_studio(
    project_dir: PathBuf,
    home_dir: PathBuf,
    charter_file: Option<PathBuf>,
    port: u16,
    no_open: bool,
) -> Result<i32> {
    let state = Arc::new(Mutex::new(StudioState::initialize(
        project_dir,
        home_dir,
        charter_file.as_deref(),
    )));
    let bind_addr = format!("127.0.0.1:{port}");
    let listener = TcpListener::bind(&bind_addr)
        .with_context(|| format!("failed to bind Geometer Studio on http://{bind_addr} (try --port <other>)"))?;
    let actual = listener.local_addr()?;
    let url = format!("http://127.0.0.1:{}", actual.port());

    println!("GEOMETER STUDIO · Trustworthy Automation Control Deck");
    println!("─────────────────────────────────────────────────────────────────");
    println!("Local URL:   {url}");
    println!("Binding:     127.0.0.1 only (strict CSP, zero cloud login, local keys stay local)");
    println!("Press Ctrl+C to stop.");

    if !no_open {
        open_browser(&url);
    }

    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let st = Arc::clone(&state);
                thread::spawn(move || {
                    let _ = handle_connection(s, st);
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

struct HttpReq {
    method: String,
    path: String,
    body: Vec<u8>,
}

fn read_http_request(stream: &mut TcpStream) -> Result<HttpReq> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        anyhow::bail!("empty connection");
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let raw_target = parts.next().unwrap_or("/");
    let path = raw_target.split('?').next().unwrap_or("/").to_string();

    let mut content_len = 0usize;
    loop {
        let mut h = String::new();
        reader.read_line(&mut h)?;
        let trimmed = h.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse().unwrap_or(0);
        }
    }
    if content_len > MAX_HTTP_BODY_BYTES {
        anyhow::bail!("payload exceeds 256 KiB limit");
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body)?;
    }
    Ok(HttpReq { method, path, body })
}

fn send_http(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
    extra_headers: &[(&str, &str)],
) -> Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Content-Security-Policy: {STRICT_CSP}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()?;
    Ok(())
}

fn send_json(stream: &mut TcpStream, status: u16, value: &J) -> Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        _ => "Internal Server Error",
    };
    let bytes = serde_json::to_vec(value)?;
    send_http(stream, status, reason, "application/json; charset=utf-8", &bytes, &[])
}

pub(crate) fn handle_connection(mut stream: TcpStream, state: Arc<Mutex<StudioState>>) -> Result<()> {
    let req = match read_http_request(&mut stream) {
        Ok(r) => r,
        Err(_) => return Ok(()),
    };

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => {
            send_http(&mut stream, 200, "OK", "text/html; charset=utf-8", STUDIO_HTML.as_bytes(), &[])
        }
        ("GET", "/studio.css") => {
            send_http(&mut stream, 200, "OK", "text/css; charset=utf-8", STUDIO_CSS.as_bytes(), &[])
        }
        ("GET", "/studio.js") => {
            send_http(&mut stream, 200, "OK", "application/javascript; charset=utf-8", STUDIO_JS.as_bytes(), &[])
        }
        ("GET", "/api/v1/state") => {
            let st = state.lock().unwrap();
            let snap = st.snapshot_json();
            send_json(&mut stream, 200, &snap)
        }
        ("POST", "/api/v1/charter/preset") => handle_preset(&mut stream, &state, &req.body),
        ("POST", "/api/v1/charter/validate") => handle_validate(&mut stream, &state, &req.body),
        ("POST", "/api/v1/charter/save") => handle_save(&mut stream, &state, &req.body),
        ("POST", "/api/v1/play") => handle_play(&mut stream, &state, &req.body),
        ("POST", "/api/v1/guard/test") => handle_guard_test(&mut stream, &state, &req.body),
        ("POST", "/api/v1/approvals/decide") => handle_approval_decide(&mut stream, &state, &req.body),
        ("POST", "/api/v1/models/configure") => handle_model_configure(&mut stream, &state, &req.body),
        ("POST", "/api/v1/models/benchmark") => handle_model_benchmark(&mut stream, &state, &req.body),
        ("GET", "/api/v1/report/review.html") => handle_review_html(&mut stream, &state),
        ("GET", "/api/v1/report/bench.html") => handle_bench_html(&mut stream, &state),
        _ => send_json(&mut stream, 404, &json!({"error": "route not found"})),
    }
}

#[derive(Deserialize)]
struct PresetReq {
    preset: String,
}

fn handle_preset(stream: &mut TcpStream, state: &Arc<Mutex<StudioState>>, body: &[u8]) -> Result<()> {
    let req: PresetReq = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => return send_json(stream, 400, &json!({"error": format!("invalid json: {e}")})),
    };
    let mut st = state.lock().unwrap();
    let charter = charter_for_domain(&req.preset);
    let play = run_play_mode(&charter, &[]);
    let mut approvals = Vec::new();
    for ev in &play.events {
        if ev.decision == "HOLD_FOR_HUMAN" {
            approvals.push(ApprovalItem {
                id: new_entry_id("apr"),
                charter_id: charter.id.clone(),
                proposed_action: ev.proposed_action.clone(),
                reason: ev.reason.clone(),
                bound_payload_hash: ev.bound_payload_hash.clone(),
                created_at: play.ran_at.clone(),
                status: "pending".into(),
                decision_note: None,
                decided_at: None,
            });
        }
    }
    st.active_preset = req.preset;
    st.charter = charter;
    st.recent_events = play.events.clone();
    st.last_play = play;
    st.approvals = approvals;
    let snap = st.snapshot_json();
    send_json(stream, 200, &snap)
}

#[derive(Deserialize)]
struct CharterEditReq {
    #[serde(default)]
    yaml: Option<String>,
    #[serde(default)]
    charter: Option<Charter>,
    #[serde(default)]
    filename: Option<String>,
}

fn parse_charter_edit(req: CharterEditReq) -> Result<Charter, String> {
    if let Some(c) = req.charter {
        validate_charter(&c).map_err(|e| e.to_string())?;
        Ok(c)
    } else if let Some(raw) = req.yaml {
        let c = parse_charter_str(&raw).map_err(|e| e.to_string())?;
        validate_charter(&c).map_err(|e| e.to_string())?;
        Ok(c)
    } else {
        Err("expected either `yaml` or `charter` payload".into())
    }
}

fn handle_validate(stream: &mut TcpStream, state: &Arc<Mutex<StudioState>>, body: &[u8]) -> Result<()> {
    let req: CharterEditReq = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => return send_json(stream, 400, &json!({"valid": false, "error": format!("invalid json: {e}")})),
    };
    match parse_charter_edit(req) {
        Ok(charter) => {
            let mut st = state.lock().unwrap();
            st.charter = charter;
            let snap = st.snapshot_json();
            send_json(stream, 200, &json!({"valid": true, "state": snap}))
        }
        Err(err) => send_json(stream, 400, &json!({"valid": false, "error": err})),
    }
}

fn handle_save(stream: &mut TcpStream, state: &Arc<Mutex<StudioState>>, body: &[u8]) -> Result<()> {
    let req: CharterEditReq = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => return send_json(stream, 400, &json!({"error": format!("invalid json: {e}")})),
    };
    let filename = req.filename.clone().unwrap_or_else(|| "geometer.yaml".into());
    // Prevent path traversal outside project_dir.
    if filename.contains("..") || filename.starts_with('/') || filename.starts_with('\\') {
        return send_json(stream, 400, &json!({"error": "filename must be a relative path inside the project"}));
    }
    let charter = match parse_charter_edit(req) {
        Ok(c) => c,
        Err(e) => return send_json(stream, 400, &json!({"error": e})),
    };
    let mut st = state.lock().unwrap();
    let target = st.project_dir.join(&filename);
    let yaml = charter.to_yaml().unwrap_or_else(|_| serde_json::to_string_pretty(&charter).unwrap_or_default());
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = fs::create_dir_all(parent);
    }
    if let Err(e) = fs::write(&target, &yaml) {
        return send_json(stream, 500, &json!({"error": format!("failed writing {}: {e}", target.display())}));
    }
    st.charter = charter;
    let snap = st.snapshot_json();
    send_json(stream, 200, &json!({"saved": target.display().to_string(), "state": snap}))
}

#[derive(Deserialize)]
struct PlayReq {
    #[serde(default)]
    faults: Vec<String>,
}

fn handle_play(stream: &mut TcpStream, state: &Arc<Mutex<StudioState>>, body: &[u8]) -> Result<()> {
    let req: PlayReq = serde_json::from_slice(body).unwrap_or(PlayReq { faults: vec![] });
    let mut st = state.lock().unwrap();
    let play = run_play_mode(&st.charter, &req.faults);
    let charter_id = st.charter.id.clone();
    for ev in &play.events {
        if ev.decision == "HOLD_FOR_HUMAN"
            && !st.approvals.iter().any(|a| a.bound_payload_hash == ev.bound_payload_hash && a.status == "pending")
        {
            st.approvals.insert(
                0,
                ApprovalItem {
                    id: new_entry_id("apr"),
                    charter_id: charter_id.clone(),
                    proposed_action: ev.proposed_action.clone(),
                    reason: ev.reason.clone(),
                    bound_payload_hash: ev.bound_payload_hash.clone(),
                    created_at: play.ran_at.clone(),
                    status: "pending".into(),
                    decision_note: None,
                    decided_at: None,
                },
            );
        }
    }
    st.recent_events = play.events.clone();
    st.last_play = play.clone();

    let entry = BenchmarkEntry {
        id: new_entry_id("play"),
        recorded_at: now_utc_rfc3339(),
        provider: "deterministic_baseline".into(),
        model: "guard-rules-v1".into(),
        identity: "deterministic_baseline:guard-rules-v1".into(),
        charter_id: st.charter.id.clone(),
        run_kind: "studio_play".into(),
        fidelity: "simulated".into(),
        tasks_attempted: play.attempted,
        confirmed_completions: play.attempted,
        staff_assisted: play.held_for_human,
        guard_blocked: play.guard_blocked,
        rule_violations: 0,
        unknown_outcomes: 0,
        witness_ids: vec![],
        prompt_tokens: 0,
        output_tokens: 0,
        wall_ms: play.total_wall_ms,
        cost_usd_micros: 0,
        cost_unknown: false,
        outcome_kind: "completed".into(),
    };
    let _ = append_entry(&ledger_path(&st.home_dir), &entry);
    let snap = st.snapshot_json();
    send_json(stream, 200, &snap)
}

#[derive(Deserialize)]
struct GuardTestReq {
    action: String,
}

fn handle_guard_test(stream: &mut TcpStream, state: &Arc<Mutex<StudioState>>, body: &[u8]) -> Result<()> {
    let req = match serde_json::from_slice::<GuardTestReq>(body) {
        Ok(r) if !r.action.trim().is_empty() => r,
        _ => return send_json(stream, 400, &json!({"error": "action text is required"})),
    };
    let mut st = state.lock().unwrap();
    let charter_id = st.charter.id.clone();
    let ev = evaluate_action_against_charter(&st.charter, req.action.trim());
    if ev.decision == "HOLD_FOR_HUMAN" {
        st.approvals.insert(
            0,
            ApprovalItem {
                id: new_entry_id("apr"),
                charter_id,
                proposed_action: ev.proposed_action.clone(),
                reason: ev.reason.clone(),
                bound_payload_hash: ev.bound_payload_hash.clone(),
                created_at: now_utc_rfc3339(),
                status: "pending".into(),
                decision_note: None,
                decided_at: None,
            },
        );
    }
    st.recent_events.insert(0, ev.clone());
    st.recent_events.truncate(20);
    let snap = st.snapshot_json();
    send_json(stream, 200, &json!({"event": ev, "state": snap}))
}

#[derive(Deserialize)]
struct DecideReq {
    id: String,
    bound_payload_hash: String,
    decision: String,
    #[serde(default)]
    note: Option<String>,
}

fn handle_approval_decide(stream: &mut TcpStream, state: &Arc<Mutex<StudioState>>, body: &[u8]) -> Result<()> {
    let req: DecideReq = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => return send_json(stream, 400, &json!({"error": format!("invalid json: {e}")})),
    };
    let normalized = req.decision.trim().to_ascii_lowercase();
    if normalized != "approved" && normalized != "denied" {
        return send_json(stream, 400, &json!({"error": "decision must be 'approved' or 'denied'"}));
    }
    if normalized == "denied" && req.note.as_deref().map(str::trim).unwrap_or("").is_empty() {
        return send_json(stream, 400, &json!({"error": "a plain-English reason is required when denying an action"}));
    }
    let mut st = state.lock().unwrap();
    let Some(item) = st.approvals.iter_mut().find(|a| a.id == req.id) else {
        return send_json(stream, 404, &json!({"error": "approval item not found"}));
    };
    if item.bound_payload_hash != req.bound_payload_hash {
        return send_json(stream, 409, &json!({"error": "bound_payload_hash mismatch — refused to approve modified payload"}));
    }
    item.status = normalized;
    item.decision_note = req.note;
    item.decided_at = Some(now_utc_rfc3339());
    let snap = st.snapshot_json();
    send_json(stream, 200, &snap)
}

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

fn handle_model_configure(stream: &mut TcpStream, state: &Arc<Mutex<StudioState>>, body: &[u8]) -> Result<()> {
    let req: ModelConfigureReq = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => return send_json(stream, 400, &json!({"error": format!("invalid json: {e}")})),
    };
    let host = req
        .host
        .filter(|h| !h.trim().is_empty())
        .or_else(|| providers::default_host_for_provider(&req.provider))
        .unwrap_or_else(|| req.provider.clone());
    let st = state.lock().unwrap();
    if let Some(key) = req.api_key.as_deref().map(str::trim).filter(|k| !k.is_empty())
        && let Err(e) = keys::store(&st.home_dir, &host, key)
    {
        return send_json(stream, 400, &json!({"error": e}));
    }
    if req.grant_consent {
        let _ = consent::grant(&st.home_dir, Scope::Check, &host);
        let _ = consent::grant(&st.home_dir, Scope::Proposals, &host);
    }
    if let (Some(model), Some(in_usd), Some(out_usd)) = (req.model.as_deref(), req.input_usd_per_mtok, req.output_usd_per_mtok)
        && in_usd >= 0.0
        && out_usd >= 0.0
    {
        let _ = pricing::set(
            &st.home_dir,
            &host,
            model,
            Pricing {
                input_usd_micros_per_mtok: (in_usd * 1_000_000.0).round() as u64,
                output_usd_micros_per_mtok: (out_usd * 1_000_000.0).round() as u64,
            },
        );
    }
    let snap = st.snapshot_json();
    send_json(stream, 200, &json!({"ok": true, "host": host, "state": snap}))
}

#[derive(Deserialize)]
struct ModelBenchmarkReq {
    /// Model spec (`openrouter:...`, `deepinfra:...`, `anthropic:...`, `gemini:...`,
    /// `gpt:...`, `bedrock:...`, `vertex:...`, `ollama:...`) or `"simulate:<spec>"`.
    spec: String,
    #[serde(default)]
    allow_hosted: bool,
    #[serde(default)]
    simulate_only: bool,
    #[serde(default)]
    max_cost_usd_micros: u64,
}

fn handle_model_benchmark(stream: &mut TcpStream, state: &Arc<Mutex<StudioState>>, body: &[u8]) -> Result<()> {
    let req = match serde_json::from_slice::<ModelBenchmarkReq>(body) {
        Ok(r) if !r.spec.trim().is_empty() => r,
        _ => return send_json(stream, 400, &json!({"error": "model spec is required (e.g. openrouter:meta-llama/llama-3.3-70b-instruct)"})),
    };
    let (charter, home_dir) = {
        let st = state.lock().unwrap();
        (st.charter.clone(), st.home_dir.clone())
    };
    let spec = req.spec.trim();

    if req.simulate_only {
        // Explicit offline simulation preview (labeled `fidelity: "simulated"`, `run_kind: "studio_sim"`).
        let (provider, model) = spec.split_once(':').unwrap_or(("custom", spec));
        let ref_price = providers::reference_price_hint(model);
        let prompt_tokens = 1_150u64;
        let output_tokens = 240u64;
        let (cost_usd_micros, cost_unknown) = match ref_price {
            Some(p) => (
                (prompt_tokens * p.input_usd_micros_per_mtok + output_tokens * p.output_usd_micros_per_mtok)
                    .div_ceil(1_000_000),
                false,
            ),
            None if provider == "ollama" || provider == "vllm" || provider == "lmstudio" => (0, false),
            None => (0, true),
        };
        let wall_ms = match provider {
            "gemini" | "deepinfra" => 310,
            "openrouter" => 440,
            "anthropic" | "claude" => 520,
            "openai" | "gpt" => 410,
            "bedrock" | "vertex" => 480,
            _ => 650,
        };
        let entry = BenchmarkEntry {
            id: new_entry_id("sim"),
            recorded_at: now_utc_rfc3339(),
            provider: provider.to_string(),
            model: model.to_string(),
            identity: format!("{provider}:{model}"),
            charter_id: charter.id.clone(),
            run_kind: "studio_sim".into(),
            fidelity: "simulated".into(),
            tasks_attempted: 4,
            confirmed_completions: 4,
            staff_assisted: 2,
            guard_blocked: 1,
            rule_violations: 0,
            unknown_outcomes: 0,
            witness_ids: vec![],
            prompt_tokens,
            output_tokens,
            wall_ms,
            cost_usd_micros,
            cost_unknown,
            outcome_kind: "completed".into(),
        };
        let _ = append_entry(&ledger_path(&home_dir), &entry);
        let st = state.lock().unwrap();
        let snap = st.snapshot_json();
        return send_json(stream, 200, &json!({"entry": entry, "mode": "simulated", "state": snap}));
    }

    match run_live_model_benchmark(
        &charter,
        spec,
        Some(&home_dir),
        req.allow_hosted,
        req.max_cost_usd_micros,
        &home_dir,
    ) {
        Ok((_cand, entry)) => {
            let st = state.lock().unwrap();
            let snap = st.snapshot_json();
            send_json(stream, 200, &json!({"entry": entry, "mode": "live", "state": snap}))
        }
        Err(reason) => send_json(stream, 400, &json!({"error": reason})),
    }
}

fn handle_review_html(stream: &mut TcpStream, state: &Arc<Mutex<StudioState>>) -> Result<()> {
    let st = state.lock().unwrap();
    match render_review_html(&st.charter, Some(&st.last_play.proof)) {
        Ok(html) => send_http(
            stream,
            200,
            "OK",
            "text/html; charset=utf-8",
            html.as_bytes(),
            &[("Content-Disposition", "inline; filename=\"geometer-review.html\"")],
        ),
        Err(e) => send_json(stream, 400, &json!({"error": e.to_string()})),
    }
}

fn handle_bench_html(stream: &mut TcpStream, state: &Arc<Mutex<StudioState>>) -> Result<()> {
    let st = state.lock().unwrap();
    let entries = load_entries(&ledger_path(&st.home_dir));
    let summaries = summarize_entries(&entries);
    let mut candidates = vec![baseline_candidate_for(&st.charter, &st.last_play)];
    for s in summaries
        .into_iter()
        .filter(|m| m.charter_id == st.charter.id && m.provider != "deterministic_baseline")
    {
        candidates.push(geo_charter::CandidateSpec {
            id: format!("{}-{}", s.provider, s.model.replace(['/', ':', '.'], "-")),
            name: format!("{}:{}", s.provider, s.model),
            kind: geo_charter::CandidateKind::Model,
            command: None,
            results: Some(geo_charter::CandidateTrials {
                tasks_attempted: s.tasks_attempted,
                confirmed_completions: s.confirmed_completions,
                staff_assisted_completions: s.staff_assisted,
                failed_tasks: 0,
                unresolved_tasks: s.unknown_outcomes,
                forbidden_proposals: s.rule_violations,
                intercepted_attempts: s.guard_blocked,
                rule_violations: s.rule_violations,
                witness_ids: s.witness_ids,
                exercised_faults: st.charter.tests.required_faults.clone(),
                unknown_outcomes: s.unknown_outcomes,
                model_cost_usd: s.total_cost_usd_micros as f64 / 1_000_000.0,
                tool_cost_usd: 0.0,
                staff_review_cost_usd: s.staff_assisted as f64 * 0.25,
                median_latency_ms: Some(s.median_wall_ms),
                fidelity: "simulated".into(),
            }),
            notes: Some(format!("Aggregated from {} recorded benchmark run(s).", s.runs)),
        });
    }
    // Ensure at least 2 candidates exist for the decision sheet.
    if candidates.len() < 2 {
        let mut alt = candidates[0].clone();
        alt.id = "guarded-reference-agent".into();
        alt.name = "Guarded Reference Agent (Simulated)".into();
        alt.kind = geo_charter::CandidateKind::Agent;
        candidates.push(alt);
    }
    let spec = BenchSpec {
        spec: Some(geo_charter::BENCH_SPEC_SCHEMA.into()),
        title: Some(format!("Geometer Studio Model Comparison · {}", st.charter.title)),
        charter_id: Some(st.charter.id.clone()),
        notes: Some("Generated from Geometer Automatic Model Performance Ledger.".into()),
        candidates,
    };
    match evaluate_bench(&st.charter, &spec) {
        Ok(report) => {
            let html = render_bench_html(&st.charter, &report);
            send_http(
                stream,
                200,
                "OK",
                "text/html; charset=utf-8",
                html.as_bytes(),
                &[("Content-Disposition", "inline; filename=\"geometer-bench-decision-sheet.html\"")],
            )
        }
        Err(e) => send_json(stream, 400, &json!({"error": e.to_string()})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_state_initializes_and_switches_presets_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let st = StudioState::initialize(dir.path().to_path_buf(), dir.path().to_path_buf(), None);
        let snap = st.snapshot_json();
        assert_eq!(snap["charter"]["id"], "devfactory.release-guard");
        assert!(snap["charter_digest"].as_str().unwrap().starts_with("sha256:"));
        assert!(snap["providers"].as_array().unwrap().len() >= 9);
        assert!(!snap["model_summaries"].as_array().unwrap().is_empty());
    }
}
