//! `geo mcp record` and `geo mcp twin` (ADR-0053 slice M5).
//!
//! `record` sets a wrapped server's mode to record for a while (the proxy, `mcp_wrap.rs`, does the recording), or runs a
//! local forward proxy in front of an internal REST service (`--http`). `twin` turns recordings into pack data
//! ([`geo_infer::twin`]) kept in the Geometer home, never in the project.

use anyhow::{Context, Result, bail};
use geo_host::mcp_record::{self as store, Tape};
use geo_host::mcp_state::{self, now_ms, project_root};
use serde_json::Value as J;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

static STOP: AtomicBool = AtomicBool::new(false);

pub struct RecordArgs {
    pub server: Option<String>,
    pub all: bool,
    pub length: String,
    pub yes: bool,
    pub list: bool,
    pub delete: Option<String>,
    pub http: Option<String>,
    pub listen: Option<String>,
}

fn at(ms: u64) -> String {
    let (_, _, _, h, mi, _) = store::civil(ms);
    format!("{h:02}:{mi:02} UTC")
}

fn kept_words(dir: &Path) -> String {
    format!(
        "What is kept, on this computer only, under {}:\n  - every tool list and every tool call: the arguments, the result or error, and the time\n  - values that look like secrets (keys, tokens, card numbers, emails) are replaced before anything is written\n  - never your credentials or headers",
        dir.display()
    )
}

pub fn record(home: PathBuf, a: RecordArgs) -> Result<i32> {
    let root = project_root(&std::env::current_dir()?);
    if a.list {
        return list(&home, &root);
    }
    if let Some(id) = &a.delete {
        let p = store::delete(&home, &root, id)?;
        println!("Deleted {} ({}).", id, p.display());
        return Ok(0);
    }
    let length = crate::mcp_try::parse_for(&a.length)?;
    if let Some(base) = &a.http {
        return record_http(&home, &root, base, a.listen.as_deref(), length, a.yes);
    }
    let cats = mcp_state::load_catalogues(&home, &root);
    let servers: Vec<String> = if a.all {
        let v: Vec<String> = cats.iter().filter_map(|c| c["server"].as_str().map(String::from)).collect();
        anyhow::ensure!(
            !v.is_empty(),
            "No wrapped servers are known for this project yet. Wrap them (`geo mcp wrap --write`), use your agent once, or name the server: `geo mcp record <server>`."
        );
        v
    } else {
        vec![a.server.clone().context(
            "Say which server to record: `geo mcp record <server>` (the names are in `geo mcp tools`), or `--all`.",
        )?]
    };
    let cwd = std::env::current_dir()?;
    for s in &servers {
        if mcp_state::active_mode(&home, &cwd, s, now_ms()).mode == "guard" {
            bail!(
                "{s} is in guard mode, and recording would replace Guard. Run `geo mcp mode {s} pass` first if that is what you want."
            );
        }
    }
    if !a.all && !cats.iter().any(|c| c["server"] == servers[0].as_str()) {
        println!(
            "Note: no tool list is kept for {} yet. Check that it is wrapped (`geo mcp wrap --write`).\n",
            servers[0]
        );
    }
    let dir = store::project_dir(&home, &root);
    println!(
        "Record {} in {} for {} minute(s), until {}.\n{}\nIt stops by itself and the server goes back to pass. Delete a recording any time with `geo mcp record --delete <id>`.",
        servers.join(", "),
        root.display(),
        length.as_secs().div_ceil(60),
        at(now_ms() + length.as_millis() as u64),
        kept_words(&dir)
    );
    if !crate::mcp::confirmed(a.yes, "Start recording?") {
        return Ok(0);
    }
    for s in &servers {
        mcp_state::set_mode(&home, &root, s, "record", None, Some(length.as_millis() as u64))?;
    }
    println!(
        "Recording is set. Restart your assistant or agent so it starts the servers again, then use it as you normally would."
    );
    println!("Afterwards: `geo mcp record --list`, then `geo mcp twin {}` to learn a twin from it.", servers[0]);
    Ok(0)
}

fn list(home: &Path, root: &Path) -> Result<i32> {
    let recs = store::list(home, root);
    if recs.is_empty() {
        println!("No recordings for {}. Start one with `geo mcp record <server>`.", root.display());
        return Ok(0);
    }
    println!("Recordings for {} (kept under {}):", root.display(), store::project_dir(home, root).display());
    for r in &recs {
        println!("  {:<44} {:>5} call(s)  {:>8} bytes", r.id, r.calls, r.bytes);
    }
    println!(
        "Delete one with `geo mcp record --delete <id>`; learn a twin from them with `geo mcp twin <id or server>`."
    );
    Ok(0)
}

fn record_http(
    home: &Path,
    root: &Path,
    base: &str,
    listen: Option<&str>,
    length: std::time::Duration,
    yes: bool,
) -> Result<i32> {
    let target = store::parse_target(base)?;
    let listener = std::net::TcpListener::bind(listen.unwrap_or("127.0.0.1:0"))
        .with_context(|| format!("could not listen on {}", listen.unwrap_or("127.0.0.1:0")))?;
    let local = listener.local_addr()?;
    anyhow::ensure!(local.ip().is_loopback(), "the recording proxy listens on the loopback address only (127.0.0.1)");
    let expires = now_ms() + length.as_millis() as u64;
    let dir = store::project_dir(home, root);
    println!(
        "Record the requests and responses of {base} for {} minute(s), until {}.\n{}\nThe requests come to a local address, http://{local}, and are forwarded to {base}; point your agent's base URL at it.",
        length.as_secs().div_ceil(60),
        at(expires),
        kept_words(&dir).replace(
            "every tool list and every tool call: the arguments, the result or error, and the time",
            "every request and response: method, path, query, body, status and the time"
        )
    );
    if !crate::mcp::confirmed(yes, "Start recording?") {
        return Ok(0);
    }
    let server: String = target.upstream.replace(':', "-");
    let tape = Arc::new(Tape::new(home, root, &server, "http", Some(expires)).with_upstream(&target.upstream));
    let _ = ctrlc::set_handler(|| STOP.store(true, Ordering::SeqCst));
    println!("Listening on http://{local}. It stops at {} or on Ctrl-C.", at(expires));
    {
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }
    store::http_proxy_target(listener, &target, tape.clone(), &STOP)?;
    let n = store::read(tape.path()).map(|l| l.iter().filter(|x| x["kind"] == "http").count()).unwrap_or(0);
    println!(
        "Stopped. {n} request(s) recorded{}.",
        if n > 0 { format!(" in {}", tape.path().display()) } else { String::new() }
    );
    if n > 0 {
        println!("Learn a twin with `geo mcp twin {server}`.");
    }
    Ok(0)
}

// ------------------------------------------------------------------------------------------------- twin

pub fn twin(home: PathBuf, recordings: Vec<String>, name: Option<String>, list: bool) -> Result<i32> {
    if list {
        let twins = store::list_twins(&home);
        if twins.is_empty() {
            println!("No twins yet. Record a session (`geo mcp record <server>`), then `geo mcp twin <server>`.");
        }
        for t in &twins {
            println!(
                "  twin:{:<20} {}  ({} operation(s), {})",
                t["name"].as_str().unwrap_or("?"),
                t["label"].as_str().unwrap_or(""),
                t["summary"]["operations"].as_array().map_or(0, Vec::len),
                store::twin_dir(&home).join(format!("{}.json", t["name"].as_str().unwrap_or(""))).display()
            );
        }
        return Ok(0);
    }
    anyhow::ensure!(
        !recordings.is_empty(),
        "Name the recordings to learn from: `geo mcp twin <server or recording id…>`. `geo mcp record --list` shows them."
    );
    let root = project_root(&std::env::current_dir()?);
    let mut recs = vec![];
    for r in &recordings {
        recs.extend(store::resolve(&home, &root, r)?);
    }
    let name = name.unwrap_or_else(|| recs[0].server.clone());
    let input: Vec<(String, Vec<J>)> =
        recs.iter().map(|r| Ok((r.id.clone(), store::read(&r.path)?))).collect::<Result<_>>()?;
    let doc = geo_infer::twin::learn(&name, &input, &store::today()).map_err(anyhow::Error::msg)?;
    let replaced = store::twin_dir(&home).join(format!("{}.json", doc["name"].as_str().unwrap_or(""))).exists();
    let path = store::save_twin(&home, &doc)?;
    let label = doc["label"].as_str().unwrap_or("");
    println!(
        "Twin twin:{} {} ({}).",
        doc["name"].as_str().unwrap_or(""),
        if replaced { "replaced" } else { "made" },
        label
    );
    println!("Kept in your Geometer home, not in the project: {}", path.display());
    let s = &doc["summary"];
    println!(
        "Resources: {}",
        s["collections"].as_array().into_iter().flatten().filter_map(|c| c.as_str()).collect::<Vec<_>>().join(", ")
    );
    for o in s["operations"].as_array().into_iter().flatten() {
        let touches = o["touches"].as_array().into_iter().flatten().filter_map(|t| t.as_str()).collect::<Vec<_>>();
        println!(
            "  {:<28} {:<7} {}{}",
            o["name"].as_str().unwrap_or(""),
            o["kind"].as_str().unwrap_or(""),
            if o["changes"] == true { "changes" } else { "reads" },
            if touches.is_empty() { String::new() } else { format!(" ({})", touches.join(", ")) }
        );
    }
    for o in s["operations"].as_array().into_iter().flatten() {
        let sets: Vec<String> = o["service_set"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|x| {
                let v = &x["value"];
                if v == "${now}" {
                    format!("{} (a time)", x["field"].as_str().unwrap_or(""))
                } else {
                    format!("{} = {}", x["field"].as_str().unwrap_or(""), v)
                }
            })
            .collect();
        if !sets.is_empty() {
            println!("  {} also sets by itself: {} (service-set)", o["name"].as_str().unwrap_or(""), sets.join(", "));
        }
    }
    for x in s["seeded"].as_array().into_iter().flatten() {
        println!("  starts with {} {} it saw", x["records"], x["collection"].as_str().unwrap_or(""));
    }
    for n in s["notes"].as_array().into_iter().flatten().filter_map(|n| n.as_str()) {
        println!("  note: {n}");
    }
    println!("Anything the recording does not show is answered \"{}\" and is never made up.", geo_infer::twin::UNSEEN);
    let n = doc["name"].as_str().unwrap_or("");
    if doc["rest"] == true {
        println!(
            "This twin is of a REST service. Use it in a check with `geo check --pack twin:{n}` (`geo mcp try` is for MCP servers)."
        );
    } else {
        println!("Try it: `geo mcp try --pack twin:{n} -- <your agent>`, or in a check: `geo check --pack twin:{n}`.");
    }
    Ok(0)
}
