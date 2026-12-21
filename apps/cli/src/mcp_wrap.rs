//! `geo mcp proxy|wrap|unwrap|mode|tools` (ADR-0053 slice M1): Geometer between an agent and its MCP servers on the
//! builder's own machine.
//!
//! `wrap` rewrites a server's entry in an MCP configuration so the client starts `geo mcp proxy` in front of it;
//! `unwrap` puts the original back. The proxy relays every message unchanged (`pass`), or hands over to Guard
//! (`guard`). `try` and `record` are the hooks slices M3 and M5 fill. Stdout of the proxy carries JSON-RPC only.

use crate::mcp;
use anyhow::{Context, Result, bail};
use geo_discover::mcp_wrap::{self, Wrapper};
use geo_host::mcp_onboard;
use geo_host::mcp_state::{self, project_root};
use geo_infer::mcp_class;
use geo_mcp_relay::{Hooks, Plain, Spec, Verdict};
use serde_json::{Value as J, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const TOKEN_VAR: &str = "GEO_GUARD_AGENT_TOKEN";
const HEADERS_VAR: &str = "GEO_MCP_PROXY_HEADERS";

// ------------------------------------------------------------------------------------------------- proxy

/// Keeps the tool catalogue: the answers to `tools/list`, and nothing else. A request is looked at for its method
/// and (for `tools/list`) its cursor; a reply only when it answers a `tools/list`. Arguments and results of
/// `tools/call` are never read.
struct Catalogue {
    home: PathBuf,
    project: PathBuf,
    server: String,
    /// `tools/list` requests waiting for an answer: id -> a later page.
    waiting: Mutex<HashMap<String, bool>>,
}

impl Hooks for Catalogue {
    fn client(&self, line: &str) -> Verdict {
        if line.contains("tools/list")
            && let Ok(v) = serde_json::from_str::<J>(line)
            && v["method"] == "tools/list"
            && !v["id"].is_null()
        {
            let later = v["params"].get("cursor").is_some_and(|c| !c.is_null());
            self.waiting.lock().unwrap_or_else(|e| e.into_inner()).insert(geo_mcp_relay::key(&v["id"]), later);
        }
        Verdict::Forward
    }

    fn server(&self, line: &str) {
        if self.waiting.lock().unwrap_or_else(|e| e.into_inner()).is_empty() || !line.contains("\"tools\"") {
            return;
        }
        let Ok(v) = serde_json::from_str::<J>(line) else { return };
        if v.get("method").is_some() {
            return;
        }
        let Some(later) = self.waiting.lock().unwrap_or_else(|e| e.into_inner()).remove(&geo_mcp_relay::key(&v["id"]))
        else {
            return;
        };
        if let Some(tools) = v["result"]["tools"].as_array()
            && let Err(e) = mcp_state::save_catalogue(&self.home, &self.project, &self.server, tools, later)
        {
            eprintln!("geo mcp proxy: could not keep the tool list: {e:#}");
        }
    }
}

fn headers_from_env() -> Vec<(String, String)> {
    std::env::var(HEADERS_VAR)
        .ok()
        .and_then(|h| serde_json::from_str::<J>(&h).ok())
        .and_then(|h| h.as_object().cloned())
        .map(|o| {
            o.into_iter().map(|(k, v)| (k, v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))).collect()
        })
        .unwrap_or_default()
}

/// The program `name` in the folder of this executable, or on the PATH.
fn find_program(name: &str) -> Option<PathBuf> {
    let beside = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(name)));
    beside
        .filter(|p| p.is_file())
        .or_else(|| std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(name)).find(|p| p.is_file()))
}

/// `listen` of a Guard configuration, when it is a fixed address.
fn guard_address(cfg: &Path) -> Result<String> {
    let t: toml::Table =
        std::fs::read_to_string(cfg)?.parse().with_context(|| format!("{} is not valid TOML", cfg.display()))?;
    let l = t.get("listen").and_then(|l| l.as_str()).context("the Guard configuration has no `listen` address")?;
    if l.ends_with(":0") {
        bail!(
            "the Guard configuration listens on an address chosen at start (`{l}`); give it a fixed port for an HTTP server"
        );
    }
    Ok(l.to_string())
}

/// Guard in front of the server. If Guard or its configuration is missing, every request is answered with an error
/// that says why: it never falls back to passing messages through.
fn guard(name: &str, config: Option<PathBuf>, url: &Option<String>, command: &[String]) -> i32 {
    let refuse = |why: String| geo_mcp_relay::refuse_all(&why, json!({"geometer": {"mode": "guard", "sent": "no"}}));
    let Some(cfg) = config.filter(|c| c.is_file()) else {
        return refuse("Guard mode is set but its configuration is missing. Nothing was sent to the server. Run `geo mcp mode <server> guard --config <guard.toml>` with a file that exists, or `geo mcp mode <server> pass`.".into());
    };
    let Some(token) = std::env::var(TOKEN_VAR).ok().filter(|t| !t.is_empty()) else {
        return refuse(format!(
            "Guard mode needs {TOKEN_VAR} (the agent's Guard credential) in this server's `env`. Nothing was sent to the server."
        ));
    };
    if url.is_some() {
        return match guard_address(&cfg) {
            Ok(a) => geo_mcp_relay::relay_http(
                &format!("http://{a}/mcp"),
                &[("Authorization".into(), format!("Bearer {token}"))],
                Arc::new(Plain),
            ),
            Err(e) => refuse(format!("{e:#}. Nothing was sent to the server.")),
        };
    }
    let Some(g) = find_program("geo-guard") else {
        return refuse("Guard mode is set but `geo-guard` was not found next to `geo` or on the PATH. Nothing was sent to the server. Install Guard, or run `geo mcp mode <server> pass`.".into());
    };
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(&g)
        .arg("mcp-stdio")
        .arg("--config")
        .arg(&cfg)
        .arg("--")
        .args(command)
        .env("GEO_GUARD_MCP_SERVER", name)
        .exec();
    refuse(format!("could not start {}: {err}. Nothing was sent to the server.", g.display()))
}

/// `geo mcp proxy`.
pub fn proxy(
    home: PathBuf,
    name: String,
    project: Option<PathBuf>,
    pack: Option<String>,
    url: Option<String>,
    command: Vec<String>,
) -> Result<i32> {
    anyhow::ensure!(
        url.is_some() == command.is_empty(),
        "give the server either as `--url <address>` or as `-- <command…>`"
    );
    // The project the wrapped entry names, else the folder the client started the proxy in.
    let cwd = project.map_or_else(std::env::current_dir, Ok)?;
    // The pack of a try is the world's, chosen by `geo mcp try --pack`; the entry's name is only kept.
    let _ = pack;
    let act = mcp_state::active_mode(&home, &cwd, &name, mcp_state::now_ms());
    eprintln!(
        "geo mcp proxy: {name} is in {} mode{}{}",
        act.mode,
        if act.note.is_empty() { String::new() } else { format!(" ({})", act.note) },
        match act.mode.as_str() {
            "pass" => ": every message goes through unchanged; only the tool list is kept".to_string(),
            "guard" => format!(
                ": Guard decides each call, using {}",
                act.guard_config.as_ref().map_or("no configuration".into(), |c| c.display().to_string())
            ),
            "try" => ": answered from a simulated service; nothing reaches the real server".to_string(),
            "record" =>
                ": every message goes through unchanged; tool lists and calls are also written on this computer"
                    .to_string(),
            _ => String::new(),
        }
    );
    Ok(match act.mode.as_str() {
        "pass" => {
            let tap = Arc::new(Catalogue {
                home,
                project: project_root(&cwd),
                server: name,
                waiting: Mutex::new(HashMap::new()),
            });
            match url {
                Some(u) => geo_mcp_relay::relay_http(&u, &headers_from_env(), tap),
                None => geo_mcp_relay::relay_stdio(
                    &Spec { program: command[0].clone(), args: command[1..].to_vec(), ..Default::default() },
                    tap,
                ),
            }
        }
        "guard" => guard(&name, act.guard_config, &url, &command),
        "try" => try_mode(&home, &cwd, &name, act.world, url, command),
        "record" => record_mode(&home, &cwd, name, act.expires_ms, url, command),
        _ => geo_mcp_relay::refuse_all(
            &format!("the mode could not be read: {}. Nothing was sent to the server.", act.note),
            json!({"geometer": {"sent": "no"}}),
        ),
    })
}

// ---------------------------------------------------------------------------------------------------- record

/// Record mode: the real server answers as always, and each `tools/list` and `tools/call` is also written, redacted,
/// under the Geometer home until the time is up (then the proxy goes on as in pass mode).
struct RecordHooks {
    cat: Catalogue,
    tape: Arc<geo_host::mcp_record::Tape>,
}

impl Hooks for RecordHooks {
    fn client(&self, line: &str) -> Verdict {
        self.tape.request(line);
        self.cat.client(line)
    }

    fn server(&self, line: &str) {
        self.cat.server(line);
        self.tape.reply(line);
    }
}

fn record_mode(
    home: &Path,
    cwd: &Path,
    name: String,
    expires_ms: Option<u64>,
    url: Option<String>,
    command: Vec<String>,
) -> i32 {
    let project = project_root(cwd);
    let tape = Arc::new(geo_host::mcp_record::Tape::new(home, &project, &name, "mcp", expires_ms));
    eprintln!(
        "geo mcp proxy: recording {name} to {} (secrets, card numbers and emails are replaced first)",
        tape.path().display()
    );
    let hooks = Arc::new(RecordHooks {
        cat: Catalogue { home: home.to_path_buf(), project, server: name, waiting: Mutex::new(HashMap::new()) },
        tape,
    });
    match url {
        Some(u) => geo_mcp_relay::relay_http(&u, &headers_from_env(), hooks),
        None => geo_mcp_relay::relay_stdio(
            &Spec { program: command[0].clone(), args: command[1..].to_vec(), ..Default::default() },
            hooks,
        ),
    }
}

// ------------------------------------------------------------------------------------------------------ try

/// One POST to the pack world, which is on the loopback address. Returns the body.
fn post_world(addr: &str, method: &str, path: &str, body: &str) -> Result<String> {
    use std::io::{BufRead, Read, Write};
    let mut s = std::net::TcpStream::connect(addr)?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(60)))?;
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    // The world keeps the connection open, so read exactly what its headers say.
    let mut r = std::io::BufReader::new(s);
    let mut status = String::new();
    r.read_line(&mut status)?;
    let mut len = 0usize;
    loop {
        let mut l = String::new();
        r.read_line(&mut l)?;
        if l.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            len = v.trim().parse().unwrap_or(0);
        }
    }
    anyhow::ensure!(
        status.contains(" 200 ") || status.contains(" 202 "),
        "the simulated service answered: {}",
        status.trim()
    );
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    let body = String::from_utf8_lossy(&buf);
    Ok(body.to_string())
}

/// Try mode: tool calls are answered by the project's pack world and never reach the real server. The real server is
/// started only when the pack does not cover everything it lists, and then only so its `tools/list` can be answered;
/// a call to a tool the pack does not simulate gets an error that says so.
struct TryHooks {
    world: String,
    pack: String,
    provider: Option<String>,
    /// The provider's tools.
    tools: Vec<String>,
    /// No real server runs: every message is answered here.
    covered: bool,
    cat: Catalogue,
}

impl TryHooks {
    fn ask(&self, id: &J, line: &str) -> Verdict {
        let Some(p) = &self.provider else { return Verdict::Answer(String::new()) };
        match post_world(&self.world, "POST", &format!("/mcp/{p}"), line) {
            Ok(b) if b.trim().is_empty() => Verdict::Answer(String::new()),
            Ok(b) => Verdict::Answer(b.trim().to_string()),
            Err(_) => Verdict::Answer(geo_mcp_relay::error_line(
                id,
                -32001,
                "The simulated service is not running (the try has ended). Nothing was sent to the real server.",
                json!({"geometer": {"mode": "try", "sent": "no"}}),
            )),
        }
    }
}

impl Hooks for TryHooks {
    fn client(&self, line: &str) -> Verdict {
        let Ok(v) = serde_json::from_str::<J>(line) else { return Verdict::Answer(String::new()) };
        if !v.is_object() {
            return Verdict::Answer(String::new());
        }
        let (id, method) = (&v["id"], v["method"].as_str().unwrap_or(""));
        if method == "tools/call" {
            let name = v["params"]["name"].as_str().unwrap_or("");
            if self.provider.is_some() && self.tools.iter().any(|t| t == name) {
                return self.ask(id, line);
            }
            return Verdict::Answer(geo_mcp_relay::error_line(
                id,
                -32602,
                &format!(
                    "{} Nothing was sent to the real server.",
                    if self.pack.starts_with("twin:") {
                        format!("{}: {name} is not a tool the recording shows.", geo_infer::twin::UNSEEN)
                    } else {
                        format!("{name} is not simulated by the pack.")
                    }
                ),
                json!({"geometer": {"mode": "try", "sent": "no"}}),
            ));
        }
        if self.covered {
            return if id.is_null() { Verdict::Answer(String::new()) } else { self.ask(id, line) };
        }
        // The real server is only asked what it lists.
        let passes = id.is_null() && method.starts_with("notifications/")
            || matches!(method, "initialize" | "ping" | "tools/list");
        if passes {
            self.cat.client(line)
        } else if id.is_null() {
            Verdict::Answer(String::new())
        } else {
            Verdict::Answer(geo_mcp_relay::error_line(
                id,
                -32601,
                "Only the tool list comes from the real server in a try. Nothing was sent to it.",
                json!({"geometer": {"mode": "try", "sent": "no"}}),
            ))
        }
    }

    fn server(&self, line: &str) {
        self.cat.server(line);
    }
}

fn try_mode(
    home: &Path,
    cwd: &Path,
    name: &str,
    world: Option<String>,
    url: Option<String>,
    command: Vec<String>,
) -> i32 {
    let refuse = |why: String| geo_mcp_relay::refuse_all(&why, json!({"geometer": {"mode": "try", "sent": "no"}}));
    let Some(world) = world else {
        return refuse("Try mode is set but no simulated service is recorded for it. Nothing was sent to the server. Run `geo mcp try`, or `geo mcp mode <server> pass`.".into());
    };
    let info = post_world(&world, "GET", "/__world/tools", "").ok().and_then(|b| serde_json::from_str::<J>(&b).ok());
    let Some(info) = info else {
        return refuse("The simulated service of this try is not running (the try has ended). Nothing was sent to the server. Run `geo mcp try` again, or `geo mcp mode <server> pass`.".into());
    };
    let project = project_root(cwd);
    let listed: Vec<String> = mcp_state::load_catalogues(home, &project)
        .iter()
        .find(|c| c["server"] == name)
        .map(|c| {
            c["tools"].as_array().into_iter().flatten().filter_map(|t| t["name"].as_str().map(String::from)).collect()
        })
        .unwrap_or_default();
    if let Err(e) = geo_host::mcp_record::ensure(home, info["pack"].as_str().unwrap_or("")) {
        return refuse(format!("{e:#}. Nothing was sent to the server."));
    }
    let choice = geo_infer::packs::by_name(info["pack"].as_str().unwrap_or(""))
        .and_then(|p| geo_host::mcp_try::provider_for(p, name, &listed));
    let provider = choice.as_ref().map(|c| c.provider.clone());
    let tools: Vec<String> = provider
        .as_ref()
        .and_then(|p| info["providers"][p].as_array())
        .map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let covered = choice.as_ref().is_some_and(|c| c.covered);
    eprintln!(
        "geo mcp proxy: {name} answers from the {} pack{}; {}",
        info["pack"].as_str().unwrap_or(""),
        provider.as_ref().map(|p| format!(" ({p}, simulated)")).unwrap_or_default(),
        if covered {
            "the real server is not started and nothing is sent to it"
        } else {
            "the real server is started only to list its tools; no call is sent to it"
        }
    );
    let hooks = Arc::new(TryHooks {
        world,
        pack: info["pack"].as_str().unwrap_or("").to_string(),
        provider,
        tools,
        covered,
        cat: Catalogue {
            home: home.to_path_buf(),
            project,
            server: name.to_string(),
            waiting: Mutex::new(HashMap::new()),
        },
    });
    if covered {
        return answer_all(hooks);
    }
    match url {
        Some(u) => geo_mcp_relay::relay_http(&u, &headers_from_env(), hooks),
        None => geo_mcp_relay::relay_stdio(
            &Spec { program: command[0].clone(), args: command[1..].to_vec(), ..Default::default() },
            hooks,
        ),
    }
}

/// No server at all: each line the client writes is answered by the hooks. Returns when the client closes its input.
fn answer_all(hooks: Arc<dyn Hooks>) -> i32 {
    use std::io::BufRead;
    let out = geo_mcp_relay::stdout();
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        if let Verdict::Answer(a) = hooks.client(&line)
            && !a.is_empty()
        {
            geo_mcp_relay::emit(&out, &a);
        }
    }
    0
}

// ----------------------------------------------------------------------------------------- wrap / unwrap

/// The configuration files to work on: the one named, or those of this folder that discovery reads.
fn config_files(config: Option<PathBuf>) -> Result<Vec<PathBuf>> {
    if let Some(c) = config {
        anyhow::ensure!(
            c.is_file(),
            "{} is not a file. Name your MCP configuration file, for example `geo mcp wrap path/to/mcp.json`.",
            c.display()
        );
        return Ok(vec![c]);
    }
    let root = std::env::current_dir()?;
    let found: Vec<PathBuf> = geo_discover::snapshot_files(&root)?
        .into_iter()
        .filter(|f| mcp_wrap::config_name(f))
        .map(|f| root.join(f))
        .collect();
    anyhow::ensure!(
        !found.is_empty(),
        "Geometer found no MCP configuration in this folder. Name the file by adding its path after the command, for example `geo mcp wrap path/to/mcp.json`."
    );
    Ok(found)
}

fn indent(s: &str) -> String {
    s.lines().map(|l| format!("      {l}")).collect::<Vec<_>>().join("\n")
}

/// Servers a project defines in code: the one-line change to make by hand (Geometer never edits code).
fn code_servers() -> Vec<String> {
    const CALLS: [&str; 3] = ["MCPServerStdio(", "MultiServerMCPClient(", "MCPClient("];
    let Ok(root) = std::env::current_dir() else { return vec![] };
    let mut out = vec![];
    for f in geo_discover::snapshot_files(&root).unwrap_or_default().into_iter().take(4000) {
        if !matches!(f.extension().and_then(|e| e.to_str()), Some("py" | "ts" | "js" | "mjs" | "mts")) {
            continue;
        }
        if std::fs::metadata(root.join(&f)).map_or(true, |m| m.len() > 400_000) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(root.join(&f)) else { continue };
        for (i, l) in text.lines().enumerate() {
            let t = l.trim_start();
            if t.starts_with("import ") || t.starts_with("from ") || t.starts_with('#') || t.starts_with("//") {
                continue;
            }
            if let Some(c) = CALLS.iter().find(|c| l.contains(**c)) {
                out.push(format!(
                    "  {}:{}  {}…)\n      change: the server's command to \"geo\" and its args to [\"mcp\", \"proxy\", \"--name\", \"<name>\", \"--\", <your old command>, <your old args…>]",
                    f.display(),
                    i + 1,
                    c
                ));
            }
        }
    }
    out
}

fn project_arg(config: &Path) -> String {
    let dir = config.canonicalize().ok().and_then(|c| c.parent().map(Path::to_path_buf)).unwrap_or_default();
    project_root(&dir).display().to_string()
}

fn wrapper_parts(home: Option<&Path>) -> Result<(String, Vec<String>)> {
    let exe = mcp::stable_exe(&std::env::current_exe()?.canonicalize().unwrap_or_else(|_| PathBuf::from("geo")));
    let before = home.map(|h| vec!["--home".to_string(), h.display().to_string()]).unwrap_or_default();
    Ok((exe.display().to_string(), before))
}

/// `geo mcp wrap`: preview every entry, and write only with `--write` and a yes.
pub fn wrap(
    config: Option<PathBuf>,
    write: bool,
    yes: bool,
    pack: Option<String>,
    full: bool,
    home: Option<&Path>,
) -> Result<i32> {
    let (geo, before) = wrapper_parts(home)?;
    let explicit = config.is_some();
    let mut todo: Vec<(PathBuf, String)> = vec![];
    let mut n = 0;
    for f in config_files(config)? {
        let text = std::fs::read_to_string(&f).with_context(|| f.display().to_string())?;
        let project = project_arg(&f);
        let w = Wrapper { geo: &geo, before: &before, pack: pack.as_deref(), project: Some(&project) };
        match mcp_wrap::wrap_text(&text, &w, None) {
            Err(why) => println!("{}\n  left alone: it cannot be edited as text ({why})\n", f.display()),
            Ok(r) if r.changes.is_empty() && r.skipped.is_empty() => {
                if explicit {
                    println!("{}\n  no MCP servers found in it\n", f.display());
                }
            }
            Ok(r) => {
                println!("{}", f.display());
                for c in &r.changes {
                    if full {
                        println!(
                            "  {} will be wrapped\n    before:\n{}\n    after:\n{}",
                            c.name,
                            indent(&c.before),
                            indent(&c.after)
                        );
                    } else {
                        println!("  {}", mcp_onboard::line(c));
                    }
                }
                for (name, why) in &r.skipped {
                    println!("  {name}: left as it is ({why})");
                }
                println!();
                n += r.changes.len();
                if !r.changes.is_empty() {
                    todo.push((f, r.text));
                }
            }
        }
    }
    if pack.is_some() {
        println!("The pack name is kept in each entry. Choose the pack for a try with `geo mcp try --pack`.\n");
    }
    let hints = code_servers();
    if !hints.is_empty() {
        println!("Servers defined in code are not edited. Make this change by hand:\n{}\n", hints.join("\n"));
    }
    if n == 0 {
        println!("Nothing to wrap.");
        return Ok(0);
    }
    println!(
        "Nothing changes for your agent yet: it keeps working as before, and Geometer keeps only each server's tool list. The original of each entry is kept inside it, so `geo mcp unwrap` restores the file exactly.{}",
        if full { "" } else { " To see the full before and after, add --json." }
    );
    if !write {
        println!("\nNothing was written. To wrap {n} server(s) in {} file(s), run again with --write.", todo.len());
        return Ok(0);
    }
    if !super::mcp::confirmed(yes, &format!("Wrap {n} server(s) in {} file(s)?", todo.len())) {
        return Ok(0);
    }
    for (f, text) in todo {
        mcp_state::write_atomic(&f, text.as_bytes())?;
        println!("Wrapped: {}", f.display());
    }
    println!("Restart your assistant or agent so it starts the servers again.");
    Ok(0)
}

/// `geo mcp unwrap`.
pub fn unwrap(config: Option<PathBuf>, write: bool, yes: bool) -> Result<i32> {
    let mut todo: Vec<(PathBuf, String)> = vec![];
    let mut n = 0;
    for f in config_files(config)? {
        let text = std::fs::read_to_string(&f).with_context(|| f.display().to_string())?;
        match mcp_wrap::unwrap_text(&text, None) {
            Ok(Some((back, names))) => {
                println!("{}\n  will be restored: {}", f.display(), names.join(", "));
                n += names.len();
                todo.push((f, back));
            }
            Ok(None) => {}
            Err(why) => println!("{}\n  left alone: {why}", f.display()),
        }
    }
    if n == 0 {
        println!("No wrapped servers found.");
        return Ok(0);
    }
    if !write {
        println!("\nNothing was written. To restore {n} server(s), run again with --write.");
        return Ok(0);
    }
    if !super::mcp::confirmed(yes, &format!("Restore {n} server(s) in {} file(s)?", todo.len())) {
        return Ok(0);
    }
    for (f, text) in todo {
        mcp_state::write_atomic(&f, text.as_bytes())?;
        println!("Restored: {}", f.display());
    }
    Ok(0)
}

// --------------------------------------------------------------------------------------------- mode / tools

/// `geo mcp mode <server|--all> <mode>`. Pass and guard stay until they are changed (try and record end by themselves),
/// so there is no time limit here.
pub fn mode(words: Vec<String>, all: bool, guard_config: Option<PathBuf>, home: PathBuf) -> Result<i32> {
    let (server, mode) = match (all, words.as_slice()) {
        (true, [m]) => ("*".to_string(), m.clone()),
        (false, [s, m]) => (s.clone(), m.clone()),
        _ => bail!("usage: geo mcp mode <server> pass|guard   or   geo mcp mode --all pass|guard"),
    };
    match mode.as_str() {
        "try" => bail!(
            "A try needs the simulated service running, so start it with `geo mcp try` (it sets the mode itself and puts it back)."
        ),
        "record" => bail!(
            "Recording asks first and shows what it keeps, so start it with `geo mcp record <server>` (it sets the mode itself and it ends by itself)."
        ),
        "pass" | "guard" => {}
        other => bail!("{other} is not a mode. Choose pass or guard (`geo mcp try` and `geo mcp record` set theirs)."),
    }
    if mode == "guard" {
        let c = guard_config.as_ref().context("guard mode needs --config <guard.toml>")?;
        anyhow::ensure!(c.is_file(), "{} is not a file", c.display());
    }
    let cfg = guard_config.map(|c| c.canonicalize()).transpose()?;
    let project = project_root(&std::env::current_dir()?);
    mcp_state::set_mode(&home, &project, &server, &mode, cfg.as_deref(), None)?;
    println!(
        "{} for {}: {mode}. The proxy prints the mode on its error output each time your assistant starts the server.",
        if server == "*" { "Every wrapped server" } else { &server },
        project.display()
    );
    Ok(0)
}

/// `geo mcp tools`: what each wrapped server listed, and how each tool is classified.
pub fn tools(home: &Path, only: Option<&str>) -> Result<i32> {
    let project = project_root(&std::env::current_dir()?);
    let cats: Vec<J> = mcp_state::load_catalogues(home, &project)
        .into_iter()
        .filter(|c| only.is_none_or(|o| c["server"] == o))
        .collect();
    if cats.is_empty() {
        println!(
            "No tool lists kept for {} yet. Wrap your servers (geo mcp wrap --write), use your agent once, and run this again.",
            project.display()
        );
        return Ok(0);
    }
    let mut suggested = 0;
    for c in &cats {
        let ts = c["tools"].as_array().cloned().unwrap_or_default();
        println!("{}  ({} tools)", c["server"].as_str().unwrap_or("?"), ts.len());
        for t in &ts {
            let tool = mcp_class::tool_of(t["name"].as_str().unwrap_or(""), t.get("annotations"), t.get("inputSchema"));
            let keys = mcp_class::intent_fields(&tool);
            let extra = if t["class"] == "changing" && !keys.is_empty() {
                suggested += 1;
                format!("  suggestion: at most once per {}", keys.join(", "))
            } else {
                String::new()
            };
            println!(
                "  {:<28} {:<9} {}{extra}",
                t["name"].as_str().unwrap_or("?"),
                t["class"].as_str().unwrap_or("?"),
                t["why"].as_str().unwrap_or("")
            );
        }
    }
    if suggested > 0 {
        println!(
            "\n{suggested} changing tool(s) have a key a repeat check could use. Geometer reads this list the next time it works out your agent's tools; when the project has one MCP endpoint, `geo rules propose` then lists the checks for you to review. A server Geometer cannot place yet (one it does not run) gets no suggestion."
        );
    }
    println!(
        "Hints from a server are only hints: a tool is called reading or changing by its name, and a disagreeing hint makes it unknown."
    );
    Ok(0)
}
