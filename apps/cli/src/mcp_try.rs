//! `geo mcp try` (ADR-0053 slice M3): a live try of the person's own agent against a simulated service, with a fault.
//!
//! This process starts the project's pack world (the recording double, in process, on the loopback address), writes its
//! address into the modes file for the project's wrapped servers, runs the agent (or waits for the person to), and
//! judges the rules on the world's one ledger. The proxies (`mcp_wrap.rs`) only forward to the world.

use anyhow::{Context, Result, bail};
use geo_host::Home;
use geo_host::mcp_state::{self, project_root};
use geo_host::mcp_try::{self, Driven, Model};
use geo_host::mcp_world::{Fault, Settings};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// `30m`, `90s`, `2h`, or a bare number of minutes.
pub fn parse_for(s: &str) -> Result<Duration> {
    let s = s.trim();
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u64 = n.parse().with_context(|| format!("`{s}` is not a length of time. Write it like 30m, 90s or 2h."))?;
    let secs = match unit {
        "" | "m" => n * 60,
        "s" => n,
        "h" => n * 3600,
        _ => bail!("`{s}` is not a length of time. Write it like 30m, 90s or 2h."),
    };
    anyhow::ensure!(secs > 0, "the length of a try must be more than zero");
    Ok(Duration::from_secs(secs))
}

pub struct Args {
    pub pack: Option<String>,
    pub scenario: Option<String>,
    pub fault: String,
    pub tool: Option<String>,
    pub length: String,
    pub record_model: bool,
    pub command: Vec<String>,
}

static STOP: AtomicBool = AtomicBool::new(false);

fn drive(home: &Path, root: &Path, settings: Settings, command: &[String], model: Model) -> Result<Driven> {
    mcp_try::drive(home, root, settings, command, model, &STOP, &|l| println!("{l}"), false)
}

fn pack_name(root: &Path, home: &Path, asked: Option<String>) -> Result<String> {
    if let Some(p) = asked {
        return Ok(p);
    }
    let all = geo_infer::packs::all();
    // A pack whose provider one of the project's wrapped servers is named for, or whose tools it listed. Servers
    // come from their saved tool lists, and from the wrapped entries of the project's MCP files (no list needed).
    let mut seen: Vec<(String, Vec<String>)> = mcp_state::load_catalogues(home, root)
        .iter()
        .map(|c| {
            let listed = c["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["name"].as_str().map(String::from))
                .collect();
            (c["server"].as_str().unwrap_or("").to_string(), listed)
        })
        .collect();
    for f in geo_discover::snapshot_files(root).unwrap_or_default() {
        if !geo_discover::mcp_wrap::config_name(&f) {
            continue;
        }
        let text = std::fs::read_to_string(root.join(&f)).unwrap_or_default();
        for e in geo_discover::mcp_wrap::entries(&text).unwrap_or_default() {
            if e.wrapped() && !seen.iter().any(|(s, _)| *s == e.name) {
                seen.push((e.name, vec![]));
            }
        }
    }
    let mine: Vec<&str> = all
        .iter()
        .filter(|p| seen.iter().any(|(server, listed)| mcp_try::provider_for(p, server, listed).is_some()))
        .map(|p| p.name.as_str())
        .collect();
    match (mine.as_slice(), all) {
        ([one], _) => Ok((*one).to_string()),
        ([], [only]) => Ok(only.name.clone()),
        _ => bail!(
            "Say which pack to try with: `--pack <name>`. Available: {}.",
            all.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// `geo mcp try`.
pub fn run(home: PathBuf, a: Args) -> Result<i32> {
    let root = project_root(&std::env::current_dir()?);
    let length = parse_for(&a.length)?;
    // Flags are checked before the pack is chosen, so a mistyped fault is named first.
    let fault = Fault::parse(&a.fault)?;
    let pack = pack_name(&root, &home, a.pack)?;
    // A twin learned from recordings is pack data in the home: make it known before the world is built.
    geo_host::mcp_record::ensure(&home, &pack)?;
    let settings = Settings {
        pack: pack.clone(),
        scenario: a.scenario,
        fault,
        tool: a.tool,
        expires_ms: mcp_state::now_ms() + length.as_millis() as u64,
    };
    let _ = ctrlc::set_handler(|| STOP.store(true, Ordering::SeqCst));
    println!(
        "Try, pack {pack}, fault: {}.\nYour wrapped servers answer from a simulated service for {} minute(s). Nothing is sent to your real servers.",
        fault.words(),
        length.as_secs().div_ceil(60)
    );
    let model = if a.record_model { Model::Record } else { Model::Off };
    let d = drive(&home, &root, settings, &a.command, model)?;
    let mut result = mcp_try::judge(&home, &root, &d.snapshot, d.started_ms, d.finished_ms)?;
    result["command"] = json!(a.command);
    result["recorded_model"] = json!(d.tape.is_some());
    result["model_vars"] = json!(d.model_vars);
    result["agent_exit"] = json!(d.agent_exit);
    result["restarts"] = json!(d.restarts);
    if let Some(t) = &d.tape {
        let dir = mcp_try::dir(&home, &root);
        std::fs::create_dir_all(&dir)?;
        mcp_state::write_atomic(&dir.join("tape.jsonl"), t.as_bytes())?;
        result["tape_entries"] = json!(t.lines().filter(|l| !l.trim().is_empty()).count());
    }
    let h = Home::open(&home)?;
    mcp_try::save(&h, &root, &result)?;
    print!("\n{}", mcp_try::render(&result));
    if d.tape.is_some() {
        println!(
            "Your model's answers were recorded on this computer ({} exchange(s)). To keep this as a check, run `geo mcp try keep`.",
            result["tape_entries"]
        );
    }
    println!("Saved with the project's records on this computer.");
    let broke = result["rules"].as_array().into_iter().flatten().any(|r| r["verdict"] == "broke");
    Ok(i32::from(broke))
}

/// `geo mcp try keep`: write the last recorded try into the project as a check, after a yes typed at a terminal.
/// It asks the same question as `geo regression keep` (`person_must_confirm`) and, like it, has no flag or
/// environment variable around the question: the `--yes` it used to take was dropped on the owner's answer of
/// 11 November 2026 (Deferred D90 item 2), because it let an assistant's shell keep a check without a person.
pub fn keep(home: PathBuf) -> Result<i32> {
    let root = project_root(&std::env::current_dir()?);
    let h = Home::open(&home)?;
    let last = mcp_try::last(&h, &root)
        .context("There is no try to keep yet. Run `geo mcp try --record-model -- <your agent>` first.")?;
    // The facts go to the question's own lines (stderr, where the question is asked), so a person who is shown them
    // is the person who answers; with no terminal it refuses before anything is written.
    crate::person_must_confirm(
        &[
            format!("The last try: {}", last["headline"].as_str().unwrap_or("")),
            format!(
                "Keeping it writes two files under {}/.geometer/regressions/: the check and the recorded model answers.",
                root.display()
            ),
        ],
        "Keep this check?",
    )?;
    let k = mcp_try::keep_check(&h, &root)?;
    println!(
        "Kept: {}\nRun it again with `geo mcp try replay`.\n{}",
        k["folder"].as_str().unwrap_or(""),
        geo_host::ci_snippet::kept_hint()
    );
    Ok(0)
}

/// `geo mcp try replay [id]`: run a kept check again and say whether the rules came out the same.
pub fn replay(home: PathBuf, id: Option<String>) -> Result<i32> {
    let root = project_root(&std::env::current_dir()?);
    let kept = mcp_try::kept(&root);
    let check = match &id {
        Some(i) => kept.iter().find(|c| c["id"] == i.as_str()),
        None => kept.first(),
    }
    .cloned()
    .context("There is no kept try check in this project. Keep one with `geo mcp try keep`.")?;
    println!(
        "Replaying {}: your agent runs against a fresh simulated service, and its model answers come from the tape. No model provider is reached.",
        check["id"].as_str().unwrap_or("")
    );
    let r = mcp_try::replay_check(&home, &root, &check, &STOP, &|l| println!("{l}"), false)?;
    print!("\n{}", mcp_try::render(&r.result));
    if r.normalized_matches > 0 {
        println!(
            "Note: {} model exchange(s) matched via volatile-field normalization (timestamps, UUIDs, req_/trace_ IDs).",
            r.normalized_matches
        );
    }
    if r.same() {
        println!("Same as when it was kept: {} rule(s) came out as before.", r.want.len());
        Ok(0)
    } else {
        println!("Different from when it was kept.\n  kept: {}\n  now:  {}", json!(r.want), json!(r.now));
        Ok(1)
    }
}

/// Used by `main`: the action word of `geo mcp try <action>`.
pub fn dispatch(home: PathBuf, action: Option<String>, id: Option<String>, a: Args) -> Result<i32> {
    match action.as_deref() {
        None => run(home, a),
        Some("keep") => keep(home),
        Some("replay") => replay(home, id),
        Some(other) => bail!(
            "`{other}` is not something `geo mcp try` can do. Use `geo mcp try`, `geo mcp try keep` or `geo mcp try replay`."
        ),
    }
}
