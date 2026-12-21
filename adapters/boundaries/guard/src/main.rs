//! `geo-guard`: run a Guard deployment, issue credentials, verify a bundle.
//!
//!   geo-guard run --config guard.toml        (or GEO_GUARD_CONFIG; SIGTERM/SIGINT drain and exit 0)
//!   geo-guard health <host:port>             exit 0 when ready (container health check)
//!   geo-guard credential          prints a token (shown once) and its sha256 for the config
//!   geo-guard verify-bundle [<file>] [--config <guard.toml>]   (with a config: the tool, tenant and mode too, and the tripwires)
//!   geo-guard compile --spec <spec.json> --out <bundle.json>     (a per-upstream limits spec becomes a reviewed policy bundle)
//!   geo-guard pin <cert.pem>      prints the provider certificate's public-key pin for upstream_tls.pins
//!   geo-guard supervise --config <guard.toml> [--initial-backoff-ms N] [--max-restarts N] [--health-interval-ms N] [--health-failures N]
//!   geo-guard backup --config <guard.toml> --to <empty dir>      (a stopped Guard; a running one: POST /admin/backup)
//!   geo-guard restore --config <guard.toml> --from <backup dir>  (the Guard must be stopped)
//!   geo-guard verify-backup <backup dir>
//!   geo-guard ledger-writer --config <guard.toml>          (a Guard on PostgreSQL: drains the evidence outbox into the ledger)
//!   geo-guard mcp-stdio --config <guard.toml> -- <command...>   (Guard in front of a stdio MCP server; development only)
//!   geo-guard migrate-config --config <guard.toml>

use geo_contracts::Canon;
use geo_guard::{config::Config, engine::Guard, server, util};
use std::path::PathBuf;

fn main() {
    let argv0 = std::env::args().next().unwrap_or_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // When invoked as `guard-licence-issue` (symlink/copy used by `apps/licence`), dispatch straight to the issuer.
    if std::path::Path::new(&argv0).file_name().and_then(|n| n.to_str()) == Some("guard-licence-issue") {
        std::process::exit(geo_guard::licence::issue_enterprise_cli(&args));
    }
    let code = match args.first().map(String::as_str) {
        // `<name> <version>` like the other Geometer binaries; the release checks and operators rely on it.
        Some("--version" | "-V") => {
            println!("geo-guard {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("run") => run(&args[1..]),
        Some("health") => health(&args[1..]),
        Some("credential") => match util::issue_token() {
            Ok(t) => {
                println!("token: {t}");
                println!("token_sha256 = \"{}\"", util::sha256_hex(&t));
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
        Some("pin") if args.len() == 2 => match std::fs::read(&args[1]) {
            Ok(pem) => match util_pin(&pem) {
                Ok(p) => {
                    println!("{p}");
                    0
                }
                Err(e) => {
                    eprintln!("{}: {e}", args[1]);
                    1
                }
            },
            Err(e) => {
                eprintln!("{}: {e}", args[1]);
                1
            }
        },
        Some("compile") => compile(&args[1..]),
        Some("supervise") => supervise(&args[1..]),
        Some("ledger-writer") => ledger_writer(&args[1..]),
        Some("mcp-stdio") => mcp_stdio(&args[1..]),
        Some("backup") => offline(&args[1..], "--to", |cfg, dir| geo_guard::backup::backup_offline(cfg, dir, now())),
        Some("restore") => offline(&args[1..], "--from", |cfg, dir| geo_guard::backup::restore(cfg, dir, now())),
        Some("verify-backup") if args.len() == 2 => {
            let d = PathBuf::from(&args[1]);
            match geo_guard::backup::verify_pack_files(&d.join("evidence-pack.json"), &d.join("anchor.json")) {
                Ok(r) => {
                    print!("{}", r.text());
                    r.exit_code()
                }
                Err(e) => {
                    eprintln!("{e}");
                    64
                }
            }
        }
        Some("migrate-config") => match flag(&args[1..], "--config") {
            Some(p) => match geo_guard::config::migrate_file(&PathBuf::from(p)) {
                Ok(notes) => {
                    for n in notes {
                        println!("{n}");
                    }
                    0
                }
                Err(e) => {
                    eprintln!("refused: {e}");
                    1
                }
            },
            None => {
                eprintln!("usage: geo-guard migrate-config --config <guard.toml>");
                2
            }
        },
        Some("verify-bundle") => verify_bundle(&args[1..]),
        Some("licence-issue") => geo_guard::licence::issue_enterprise_cli(&args[1..]),
        _ => {
            eprintln!(
                "usage: geo-guard run --config <guard.toml> | health <host:port> | supervise --config <guard.toml> | backup --config <f> --to <dir> | restore --config <f> --from <dir> | verify-backup <dir> | ledger-writer --config <f> | mcp-stdio --config <f> -- <command...> | migrate-config --config <f> | credential | verify-bundle [<file>] [--config <guard.toml>] | compile --spec <spec.json> --out <bundle.json> | licence-issue --licence-id <id> --client <c> --plan <enterprise|fde> --tenant <t> [--features f1,f2] [--max-agents N] [--days N | --expires YYYY-MM-DD] [-o file] [--register file] | pin <cert.pem>"
            );
            2
        }
    };
    std::process::exit(code);
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1))
}

/// `compile --spec <spec.json> --out <bundle.json>`: prints the summary as JSON on stdout. A refused spec prints one
/// `refused: ...` line per problem on stderr, writes nothing and exits 1.
fn compile(args: &[String]) -> i32 {
    let (Some(spec), Some(out)) = (flag(args, "--spec"), flag(args, "--out")) else {
        eprintln!("usage: geo-guard compile --spec <spec.json> --out <bundle.json>");
        return 2;
    };
    match geo_guard::compile::compile_file(&PathBuf::from(spec), &PathBuf::from(out)) {
        Ok(report) => {
            println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
            0
        }
        Err(problems) => {
            for p in problems {
                eprintln!("refused: {p}");
            }
            1
        }
    }
}

/// `verify-bundle [<file>] [--config <guard.toml>]`. On its own it decodes and verifies the bundle, as it always did.
/// With `--config` (the bundle defaults to the one the configuration names) it also checks what `geo-guard run` would:
/// the pinned digest, the tenant, the tool, the enforce ceiling, and then runs the tripwires, so a deploy tool can refuse
/// a setup that would protect nothing before it starts anything. The configuration is read for these few settings only
/// (no secret file has to exist). Exit 0 ok, 1 refused.
fn verify_bundle(args: &[String]) -> i32 {
    let config = flag(args, "--config");
    let file = args
        .iter()
        .enumerate()
        .find(|(i, a)| !a.starts_with("--") && (*i == 0 || args[*i - 1] != "--config"))
        .map(|(_, a)| a.clone());
    let settings = match config {
        Some(c) => match config_settings(&PathBuf::from(c)) {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!("refused: {e}");
                return 1;
            }
        },
        None => None,
    };
    let Some(path) = file.map(PathBuf::from).or_else(|| settings.as_ref().and_then(|s| s.bundle.clone())) else {
        eprintln!("usage: geo-guard verify-bundle [<bundle file>] [--config <guard.toml>]");
        return 2;
    };
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{}: {e}", path.display());
            return 1;
        }
    };
    let bundle = match geo_contracts::PolicyBundle::decode(&bytes) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("does not decode: {e}");
            return 1;
        }
    };
    if let Err(e) = geo_rules::guard::verify(&bundle) {
        eprintln!("refused: {e}");
        return 1;
    }
    let digest = geo_rules::guard::digest(&bundle);
    println!("{} ok (ceiling {})", digest, bundle.ceiling.as_str());
    let Some(s) = settings else {
        println!(
            "note: the tool and the tripwires were not checked; add --config <guard.toml> to check what a Guard started from it would do"
        );
        return 0;
    };
    if let Some(pin) = &s.bundle_digest
        && pin != digest.as_str()
    {
        eprintln!("refused: bundle digest {digest} does not match the pinned {pin}");
        return 1;
    }
    if let Err(e) =
        geo_guard::selfcheck::check_bundle_for(&bundle, &s.tenant, &s.tool, s.mode == "enforce", s.licence.is_some())
    {
        eprintln!("refused: {e}");
        return 1;
    }
    let Ok(tool) = geo_contracts::Id::new(s.tool.clone()) else {
        eprintln!("refused: tool {:?} is not an id", s.tool);
        return 1;
    };
    println!("tool {} tenant {} mode {}: the bundle matches this configuration", s.tool, s.tenant, s.mode);
    let mut report = geo_guard::selfcheck::run(&bundle, &tool, s.deny_unlisted);
    if let Some(lc) = &s.licence {
        let l = geo_guard::selfcheck::run_licence(&bundle, s.deny_unlisted, lc);
        report.passed += l.passed;
        report.failed.extend(l.failed);
        report.skipped.extend(l.skipped);
    }
    println!("tripwires: {}", report.summary());
    for k in &report.skipped {
        println!("  not self-testable: {}: {}", k.item, k.why);
    }
    if report.ok() {
        0
    } else {
        for l in report.log_lines() {
            eprintln!("{l}");
        }
        eprintln!("refused: {} of {} tripwires would have been allowed", report.failed.len(), report.total());
        1
    }
}

/// The few settings of a guard.toml that `verify-bundle --config` needs, read without resolving secrets.
struct Settings {
    tenant: String,
    tool: String,
    mode: String,
    bundle: Option<PathBuf>,
    bundle_digest: Option<String>,
    deny_unlisted: bool,
    /// `[licence]`, for its tripwires (B13).
    licence: Option<geo_guard::config::Licence>,
}

fn config_settings(path: &std::path::Path) -> Result<Settings, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let t: toml::Table = text.parse().map_err(|e| format!("{}: {e}", path.display()))?;
    let get = |k: &str| t.get(k).and_then(|v| v.as_str()).map(str::to_string);
    let need = |k: &str| get(k).ok_or_else(|| format!("{}: {k} is missing", path.display()));
    let base = path.parent().unwrap_or(std::path::Path::new("."));
    Ok(Settings {
        tenant: need("tenant")?,
        tool: need("tool")?,
        mode: get("mode").unwrap_or_else(|| "shadow".into()),
        bundle: get("bundle").map(|b| if PathBuf::from(&b).is_relative() { base.join(b) } else { PathBuf::from(b) }),
        bundle_digest: get("bundle_digest"),
        deny_unlisted: get("unlisted_tools").as_deref() == Some("deny"),
        licence: match t.get("licence") {
            None => None,
            Some(v) => Some(
                v.clone()
                    .try_into::<geo_guard::config::Licence>()
                    .map_err(|e| e.to_string())
                    .and_then(|l| l.validate().map(|_| l))
                    .map_err(|e| format!("{}: [licence]: {e}", path.display()))?,
            ),
        },
    })
}

fn mcp_stdio(args: &[String]) -> i32 {
    let (before, command) = match args.iter().position(|a| a == "--") {
        Some(i) => (&args[..i], args[i + 1..].to_vec()),
        None => (args, vec![]),
    };
    let Some(path) =
        flag(before, "--config").cloned().or_else(|| std::env::var("GEO_GUARD_CONFIG").ok().filter(|v| !v.is_empty()))
    else {
        eprintln!("usage: geo-guard mcp-stdio --config <guard.toml> -- <command...>");
        return 2;
    };
    let cfg = match Config::load(&PathBuf::from(&path)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config: {e}");
            return 1;
        }
    };
    geo_guard::stdio::run(cfg, command)
}

fn ledger_writer(args: &[String]) -> i32 {
    let Some(path) =
        flag(args, "--config").cloned().or_else(|| std::env::var("GEO_GUARD_CONFIG").ok().filter(|v| !v.is_empty()))
    else {
        eprintln!("usage: geo-guard ledger-writer --config <guard.toml>");
        return 2;
    };
    let cfg = match Config::load(&PathBuf::from(&path)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config: {e}");
            return 1;
        }
    };
    // SAFETY: installing handlers that only store into an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    geo_guard::ledger_writer::run(&cfg, &STOP)
}

fn supervise(args: &[String]) -> i32 {
    let Some(cfg) = flag(args, "--config") else {
        eprintln!("usage: geo-guard supervise --config <guard.toml> [--initial-backoff-ms N] [--max-restarts N]");
        return 2;
    };
    let loaded = match Config::load(&PathBuf::from(cfg)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config: {e}");
            return 1;
        }
    };
    let mut o = geo_guard::supervise::Options::new(PathBuf::from(cfg));
    // The child drains, then waits for calls in flight (as in `run`): give it that long, and a second more.
    o.stop_grace_ms = loaded.drain_ms.unwrap_or(3_000) + loaded.upstream_timeout_ms + 2_000 + 1_000;
    if let Some(v) = flag(args, "--initial-backoff-ms").and_then(|v| v.parse().ok()) {
        o.initial_backoff_ms = v;
    }
    o.max_restarts = flag(args, "--max-restarts").and_then(|v| v.parse().ok());
    if let Some(v) = flag(args, "--health-interval-ms").and_then(|v| v.parse().ok()) {
        o.health_interval_ms = v;
    }
    if let Some(v) = flag(args, "--health-failures").and_then(|v| v.parse().ok()) {
        o.health_failures = v;
    }
    geo_guard::supervise::run(&o)
}

type Offline = fn(&Config, &std::path::Path) -> Result<serde_json::Value, String>;

/// `backup` and `restore` of a stopped Guard, from its configuration.
fn offline(args: &[String], dir_flag: &str, f: Offline) -> i32 {
    let (Some(cfg), Some(dir)) = (flag(args, "--config"), flag(args, dir_flag)) else {
        eprintln!(
            "usage: geo-guard backup --config <guard.toml> --to <empty dir> | restore --config <guard.toml> --from <dir>"
        );
        return 2;
    };
    let cfg = match Config::load(&PathBuf::from(cfg)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config: {e}");
            return 1;
        }
    };
    match f(&cfg, &PathBuf::from(dir)) {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            if v["verification"]["result"].as_str().is_some_and(|r| r != "VERIFIED" && !r.starts_with("no evidence")) {
                3
            } else {
                0
            }
        }
        Err(e) => {
            eprintln!("refused: {e}");
            1
        }
    }
}

fn util_pin(pem: &[u8]) -> Result<String, String> {
    geo_guard::upstream::spki_pin_of_pem(pem)
}

static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static RELOAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, std::sync::atomic::Ordering::SeqCst);
}

extern "C" fn on_hup(_: libc::c_int) {
    RELOAD.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// `geo-guard health <host:port | http://host:port[/path]>`: exit 0 when the health listener says
/// the Guard is ready (path `/readyz`, or `/healthz` when given). For a container health check in
/// an image that has no shell and no curl.
fn health(args: &[String]) -> i32 {
    let Some(target) = args.first() else {
        eprintln!("usage: geo-guard health <host:port | http://host:port/healthz>");
        return 2;
    };
    let rest = target.strip_prefix("http://").unwrap_or(target);
    let (addr, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/readyz".to_string()),
    };
    let req = geo_gateway::http::Request { method: "GET".into(), path, headers: vec![], body: vec![] };
    match geo_gateway::http::fetch(addr, &req) {
        Ok(r) if r.status == 200 => 0,
        Ok(r) => {
            eprintln!("{}", String::from_utf8_lossy(&r.body));
            1
        }
        Err(e) => {
            eprintln!("{addr}: {e}");
            1
        }
    }
}

fn run(args: &[String]) -> i32 {
    let path = match (flag(args, "--config"), std::env::var("GEO_GUARD_CONFIG").ok().filter(|v| !v.is_empty())) {
        (Some(p), _) => p.clone(),
        (None, Some(p)) => p,
        (None, None) => {
            eprintln!("usage: geo-guard run --config <guard.toml>   (or set GEO_GUARD_CONFIG)");
            return 2;
        }
    };
    let cfg = match Config::load(&PathBuf::from(&path)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config: {e}");
            return 1;
        }
    };
    for name in &cfg.literal_secrets {
        eprintln!(
            "warning: {name} is written in plain text in the configuration file. Keep it out of the file: use ${{env:NAME}} or ${{file:/path}}."
        );
    }
    // SAFETY: installing handlers that only store into an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGHUP, on_hup as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    let (drain_ms, wait_ms) = (cfg.drain_ms.unwrap_or(3_000), cfg.upstream_timeout_ms + 2_000);
    let g = match Guard::new(cfg, util::system_clock(), None) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("cannot start: {e}");
            return 1;
        }
    };
    for w in g.licence_warnings() {
        eprintln!("warning: {w}");
    }
    g.set_config_path(std::fs::canonicalize(&path).unwrap_or_else(|_| PathBuf::from(&path)));
    let running = match server::start(g.clone()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("cannot listen: {e}");
            return 1;
        }
    };
    // One line a supervisor (or `geo guard start`) can read. "ready" only when the Guard's own tripwires pass: a
    // Guard that would let a call through that its policy forbids is up, but not ready (the reason is on stderr above).
    println!(
        "geo-guard {} mode={} proxy={} admin={} pid={}{}",
        if g.tripwire_failure().is_none() { "ready" } else { "not ready (self-check failed)" },
        g.cfg().mode,
        running.proxy,
        running.admin,
        std::process::id(),
        running.health.as_ref().map(|h| format!(" health={h}")).unwrap_or_default()
    );
    use std::io::Write;
    let _ = std::io::stdout().flush();
    // Under systemd (Type=notify): READY now, then WATCHDOG at half the interval, each only after the same
    // self-check as /healthz passes. A hung Guard stops sending it and systemd restarts the service.
    geo_guard::notify::send("READY=1");
    let beat = geo_guard::notify::watchdog_interval();
    let socket = std::env::var("NOTIFY_SOCKET").ok().filter(|s| !s.is_empty());
    let mut last_beat = std::time::Instant::now();
    if let (Some(_), Some(sock)) = (beat, &socket) {
        geo_guard::notify::heartbeat(sock, || running.alive());
    }
    while !STOP.load(std::sync::atomic::Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(50));
        if RELOAD.swap(false, std::sync::atomic::Ordering::SeqCst) {
            match g.reload_from_file() {
                Ok(r) => eprintln!("geo-guard: reloaded: {}", r.to_json()["message"].as_str().unwrap_or("")),
                Err(e) => eprintln!("geo-guard: reload refused: {e}"),
            }
        }
        if let (Some(every), Some(sock)) = (beat, &socket)
            && last_beat.elapsed() >= every
        {
            last_beat = std::time::Instant::now();
            geo_guard::notify::heartbeat(sock, || running.alive());
        }
    }
    geo_guard::notify::send("STOPPING=1");
    g.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
    eprintln!("geo-guard: stop requested; draining for {drain_ms} ms, then finishing calls in flight");
    if running.shutdown(drain_ms, wait_ms) {
        eprintln!("geo-guard: stopped cleanly");
        0
    } else {
        eprintln!(
            "geo-guard: stopped with {} call(s) still in flight; their outcomes are reconciled on restart",
            running.in_flight()
        );
        1
    }
}
