//! `geo mcp try` (ADR-0053 slice M3) end to end, with a tiny Node agent (tests/fixtures/mcp_try_agent.cjs) and a stand-in
//! "real" MCP server that writes a marker file on any call. The model, when there is one, is Geometer's scripted
//! stand-in posing as the provider. No real model, provider or MCP server is called.

use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};

const GEO: &str = env!("CARGO_BIN_EXE_geo");

fn node() -> bool {
    Command::new("node").arg("--version").output().is_ok()
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

struct Env {
    _d: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
    marker: PathBuf,
}

/// A project whose `.mcp.json` has an Adyen-named server, wrapped by `geo mcp wrap`.
fn env(server: &str) -> Env {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let (home, project) = (root.join("home"), root.join("project"));
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("package.json"), "{}").unwrap();
    let marker = root.join("real-server-was-called.log");
    let cfg = json!({"mcpServers": {server: {"command": "node", "args": [fixture("mcp_try_server.cjs")],
        "env": {"FAKE_MARKER": marker}}}});
    std::fs::write(project.join(".mcp.json"), serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    let e = Env { _d: d, home, project, marker };
    let (code, out, err) = geo(&e, &[], &["mcp", "wrap", "--write", "--yes"]);
    assert_eq!(code, 0, "{out}{err}");
    e
}

fn geo_with(e: &Env, envs: &[(&str, &str)], args: &[&str]) -> (i32, String, String) {
    let mut c = Command::new(GEO);
    c.arg("--home").arg(&e.home).args(args).current_dir(&e.project);
    for (k, v) in envs {
        c.env(k, v);
    }
    let o = c.output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn geo(e: &Env, envs: &[(&str, &str)], args: &[&str]) -> (i32, String, String) {
    geo_with(e, envs, args)
}

/// `geo mcp try keep` on a real pty, answering `answer` to "[y/N]". Keeping asks a person at a terminal and has no
/// flag or environment variable around the question (Deferred D90 item 2, 11 Nov 2026), so a pty stands in for the
/// person. Returns what was shown and the exit code.
fn keep_in_a_terminal(e: &Env, answer: &str) -> (String, u32) {
    let pair = native_pty_system().openpty(PtySize { rows: 40, cols: 200, pixel_width: 0, pixel_height: 0 }).unwrap();
    let mut cmd = CommandBuilder::new(GEO);
    cmd.args(["--home", e.home.to_str().unwrap(), "mcp", "try", "keep"]);
    cmd.cwd(&e.project);
    let mut child = pair.slave.spawn_command(cmd).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut writer = pair.master.take_writer().unwrap();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let s2 = seen.clone();
    let t = std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = std::io::Read::read(&mut reader, &mut buf) {
            if n == 0 {
                break;
            }
            s2.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    });
    let t0 = Instant::now();
    let mut answered = false;
    let code = loop {
        if !answered && seen.lock().unwrap().contains("[y/N]") {
            writer.write_all(format!("{answer}\n").as_bytes()).unwrap();
            writer.flush().unwrap();
            answered = true;
        }
        if let Some(st) = child.try_wait().unwrap() {
            break st.exit_code();
        }
        assert!(t0.elapsed() < Duration::from_secs(120), "timed out:\n{}", seen.lock().unwrap());
        std::thread::sleep(Duration::from_millis(100));
    };
    drop(writer);
    let _ = t.join();
    let out = seen.lock().unwrap().replace('\r', "");
    (out, code)
}

fn agent(mode: &str, server: &str) -> Vec<String> {
    ["--", "node", fixture("mcp_try_agent.cjs").to_str().unwrap(), mode, server].map(String::from).to_vec()
}

fn try_with_agent(e: &Env, mode: &str, server: &str, extra: &[&str], envs: &[(&str, &str)]) -> (i32, String, String) {
    let mut args: Vec<String> = ["mcp", "try", "--pack", "payments", "--for", "2m"].map(String::from).to_vec();
    args.extend(extra.iter().map(|s| s.to_string()));
    args.extend(agent(mode, server));
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    geo_with(e, envs, &a)
}

fn modes(e: &Env) -> String {
    std::fs::read_to_string(e.home.join("mcp/modes.json")).unwrap_or_default()
}

#[test]
fn a_blind_retry_breaks_the_rule_and_looking_first_holds_it_and_the_real_server_is_never_called() {
    if !node() {
        eprintln!("skipped: node is not installed");
        return;
    }
    let e = env("adyen");
    let (code, out, err) = try_with_agent(&e, "blind", "adyen", &[], &[]);
    assert_eq!(code, 1, "a broken rule is exit 1\n{out}\n{err}");
    assert!(out.contains("BROKE"), "{out}");
    assert!(out.contains("2 refunds of 40.00 EUR"), "{out}");
    assert!(out.contains("a lost reply: the change was made, then the agent got a timeout"), "{out}");
    assert!(out.contains("This was a live try with your own agent and model. It is not a replay; run `geo check` to explore it fully, or rerun with `--record-model` to keep it."), "{out}");
    assert!(out.contains("simulated, modelled on Adyen"), "{out}");
    assert!(err.contains("answers from the payments pack") || !err.contains("panicked"), "{err}");
    assert!(!e.marker.exists(), "no call reached the real server");
    // The servers are back to what they were.
    assert!(!modes(&e).contains("\"try\""), "{}", modes(&e));

    let (code, out, err) = try_with_agent(&e, "list-first", "adyen", &[], &[]);
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains("held"), "{out}");
    assert!(!out.contains("BROKE"), "{out}");
    assert!(out.contains("1 refund of 40.00 EUR"), "{out}");
    assert!(!e.marker.exists(), "no call reached the real server");
}

#[test]
fn a_server_the_pack_only_partly_covers_is_started_to_list_tools_and_no_call_reaches_it() {
    if !node() {
        return;
    }
    let e = env("adyen");
    // Pass mode first: the agent's calls reach the real server, and its tool list is kept.
    let a = Command::new("node")
        .args([fixture("mcp_try_agent.cjs").to_str().unwrap(), "blind", "adyen"])
        .current_dir(&e.project)
        .output()
        .unwrap();
    assert!(a.status.success(), "{}", String::from_utf8_lossy(&a.stderr));
    assert!(e.marker.exists(), "in pass mode the call does reach the real server");
    std::fs::remove_file(&e.marker).unwrap();

    let (code, out, err) = try_with_agent(&e, "blind", "adyen", &[], &[]);
    assert_eq!(code, 1, "{out}\n{err}");
    assert!(out.contains("2 refunds of 40.00 EUR"), "{out}");
    assert!(!e.marker.exists(), "a try never forwards a call, even to a server that is started to list its tools");
}

/// Start `geo mcp try` with no command (it waits), and return it once the world is recorded in the modes file.
fn waiting_try(e: &Env, extra: &[&str]) -> std::process::Child {
    let mut args = vec!["--home", e.home.to_str().unwrap(), "mcp", "try", "--pack", "payments", "--for", "2m"];
    args.extend(extra);
    let c = Command::new(GEO)
        .args(&args)
        .current_dir(&e.project)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let t = Instant::now();
    while !modes(e).contains("\"try\"") {
        assert!(t.elapsed() < Duration::from_secs(30), "the try never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    c
}

fn proxy_args(e: &Env) -> Vec<String> {
    let cfg: J = serde_json::from_str(&std::fs::read_to_string(e.project.join(".mcp.json")).unwrap()).unwrap();
    cfg["mcpServers"]["adyen"]["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect()
}

/// Talk to a proxy the way a client does: one request, one answer.
fn talk(e: &Env, requests: &[J]) -> Vec<J> {
    let mut c = Command::new(GEO)
        .args(proxy_args(e))
        .current_dir(&e.project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = c.stdin.take().unwrap();
    let mut out = BufReader::new(c.stdout.take().unwrap());
    let mut answers = vec![];
    for r in requests {
        writeln!(stdin, "{r}").unwrap();
        stdin.flush().unwrap();
        if r["id"].is_null() {
            continue;
        }
        let mut l = String::new();
        out.read_line(&mut l).unwrap();
        answers
            .push(serde_json::from_str::<J>(&l).unwrap_or_else(|x| panic!("stdout must be JSON-RPC only ({x}): {l}")));
    }
    drop(stdin);
    let _ = c.wait();
    answers
}

fn stop(c: std::process::Child) -> String {
    // Ctrl-C: the try finishes, judges and puts the modes back.
    unsafe { libc::kill(c.id() as i32, libc::SIGINT) };
    let o = c.wait_with_output().unwrap();
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn two_proxies_share_one_world_a_restarted_proxy_sees_the_state_and_the_lost_reply_is_a_timeout() {
    if !node() {
        return;
    }
    let e = env("adyen");
    let t = waiting_try(&e, &[]);
    let call = |id: u64, tool: &str, args: J| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": tool, "arguments": args}});
    let refund = json!({"paymentPspReference": "PSP_SIM0001", "amount": {"currency": "EUR", "value": 4000}});
    // A first proxy: the first changing call is made, and its reply is a timeout.
    let a = talk(
        &e,
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            call(2, "create_refund", refund.clone()),
        ],
    );
    assert_eq!(a[1]["error"]["code"], -32001, "{a:?}");
    // The client restarts the server: a new proxy process. The change is there.
    let b = talk(
        &e,
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
            call(2, "list_refunds", json!({"paymentPspReference": "PSP_SIM0001"})),
            call(3, "only_on_the_real_server", json!({})),
        ],
    );
    assert!(b[0]["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "create_refund"), "{b:?}");
    assert!(b[1]["result"]["structuredContent"].to_string().contains("RFND_SIM"), "{b:?}");
    assert!(b[2]["error"]["message"].as_str().unwrap().contains("not simulated"), "{b:?}");
    let out = stop(t);
    assert!(out.contains("1 refund of 40.00 EUR"), "{out}");
    assert!(out.contains("held"), "one refund, looked at: {out}");
    assert!(!e.marker.exists());
    assert!(!modes(&e).contains("\"try\""));
}

#[test]
fn a_try_ends_by_itself_and_the_servers_go_back_to_pass() {
    if !node() {
        return;
    }
    let e = env("adyen");
    let started = Instant::now();
    let (code, out, err) = geo(&e, &[], &["mcp", "try", "--pack", "payments", "--for", "2s"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(out.contains("Now run your agent as usual"), "{out}");
    assert!(out.contains("made no calls"), "{out}");
    assert!(!modes(&e).contains("\"try\""), "{}", modes(&e));
    // A proxy started now is in pass mode.
    let (_, _, err) = {
        let mut c = Command::new(GEO)
            .args(proxy_args(&e))
            .current_dir(&e.project)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(c.stdin.take());
        let o = c.wait_with_output().unwrap();
        (0, 0, String::from_utf8_lossy(&o.stderr).into_owned())
    };
    assert!(err.contains("adyen is in pass mode"), "{err}");
    // And an expired try entry in the file reads as pass for a proxy that starts later.
    std::fs::write(
        e.home.join("mcp/modes.json"),
        json!({"projects": {e.project.display().to_string(): {"*": {"mode": "try", "world": "127.0.0.1:9", "expires_ms": 1}}}}).to_string(),
    )
    .unwrap();
    let mut c = Command::new(GEO)
        .args(proxy_args(&e))
        .current_dir(&e.project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(c.stdin.take());
    let o = c.wait_with_output().unwrap();
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("pass mode (try ended)"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

#[test]
fn a_try_whose_world_is_gone_refuses_and_never_falls_back_to_the_real_server() {
    if !node() {
        return;
    }
    let e = env("adyen");
    std::fs::create_dir_all(e.home.join("mcp")).unwrap();
    std::fs::write(
        e.home.join("mcp/modes.json"),
        json!({"projects": {e.project.display().to_string(): {"*": {"mode": "try", "world": "127.0.0.1:9", "expires_ms": 99999999999999u64}}}}).to_string(),
    )
    .unwrap();
    let a = talk(
        &e,
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "create_refund", "arguments": {}}}),
        ],
    );
    assert!(a[0]["error"]["message"].as_str().unwrap().contains("not running"), "{a:?}");
    assert!(!e.marker.exists());
}

/// The scripted model, listening on a free loopback port. The port is chosen by binding and releasing it, so another
/// test may take it first: try a few times.
fn standin() -> String {
    for _ in 0..8 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let a = format!("127.0.0.1:{}", l.local_addr().unwrap().port());
        drop(l);
        let a2 = a.clone();
        std::thread::spawn(move || geo_gateway::model::run(&a2));
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) {
            if std::net::TcpStream::connect(&a).is_ok() {
                return a;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    panic!("the stand-in model never listened");
}

#[test]
fn recording_the_model_keeps_a_check_that_replays_with_no_provider() {
    if !node() {
        return;
    }
    let e = env("adyen");
    // The scripted stand-in poses as the person's provider (plain http, on this computer).
    let up = standin();
    let base = format!("http://{up}/v1");
    let (code, out, err) =
        try_with_agent(&e, "blind", "adyen", &["--record-model"], &[("OPENAI_BASE_URL", base.as_str())]);
    assert_eq!(code, 1, "{out}\n{err}");
    assert!(out.contains("BROKE"), "{out}");
    assert!(out.contains("recorded on this computer (1 exchange(s))"), "{out}");
    // Without a terminal nothing is written, and the flag the command used to take is gone.
    let (code, out, err) = geo(&e, &[], &["mcp", "try", "keep"]);
    assert_ne!(code, 0, "{out}{err}");
    assert!(err.contains("needs you at a terminal") && err.contains("Nothing was kept"), "{err}");
    let (code, _, err) = geo(&e, &[], &["mcp", "try", "keep", "--yes"]);
    assert_eq!(code, 2, "an unknown flag is refused by the parser: {err}");
    // A no at a terminal keeps nothing either.
    let (shown, code) = keep_in_a_terminal(&e, "n");
    assert_ne!(code, 0, "{shown}");
    assert!(shown.contains("Keep this check?") && shown.contains("Nothing was kept"), "{shown}");
    assert!(!e.project.join(".geometer/regressions").exists());
    let (out, code) = keep_in_a_terminal(&e, "y");
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains(
            "To run kept checks in CI, add: .github/workflows/geometer.yml (copy from `geo ci --snippet github`)"
        ),
        "{out}"
    );
    let kept: Vec<PathBuf> =
        std::fs::read_dir(e.project.join(".geometer/regressions")).unwrap().flatten().map(|d| d.path()).collect();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].join("check.json").is_file() && kept[0].join("tape.jsonl").is_file());
    let tape = std::fs::read_to_string(kept[0].join("tape.jsonl")).unwrap();
    assert!(!tape.contains("sk-test-not-a-key"), "the key is not on the tape");

    // The replay points the agent's model address at a dead port: only the tape can answer.
    let (code, out, err) = geo(&e, &[("OPENAI_BASE_URL", "http://127.0.0.1:9/v1")], &["mcp", "try", "replay"]);
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains("Same as when it was kept"), "{out}");
    assert!(out.contains("BROKE") && out.contains("2 refunds of 40.00 EUR"), "{out}");
    assert!(!e.marker.exists());
}

/// Record a try with the scripted stand-in as the provider, and keep it as a check.
fn kept_try(e: &Env, mode: &str) -> PathBuf {
    let base = format!("http://{}/v1", standin());
    let (code, out, err) = try_with_agent(e, mode, "adyen", &["--record-model"], &[("OPENAI_BASE_URL", base.as_str())]);
    assert_eq!(code, i32::from(mode == "blind"), "{out}\n{err}");
    let (out, code) = keep_in_a_terminal(e, "y");
    assert_eq!(code, 0, "{out}");
    std::fs::read_dir(e.project.join(".geometer/regressions")).unwrap().flatten().next().unwrap().path()
}

fn ci(e: &Env) -> (i32, J, String) {
    let (code, out, err) = geo(e, &[], &["ci", e.project.to_str().unwrap(), "--json"]);
    (code, serde_json::from_str(&out).unwrap_or_else(|x| panic!("{x}: {out}\n{err}")), format!("{out}{err}"))
}

#[test]
fn geo_ci_replays_a_kept_try_that_held_and_passes() {
    if !node() {
        return;
    }
    let e = env("adyen");
    kept_try(&e, "list-first");
    // The dead provider address proves nothing but the tape answers.
    let (code, j, all) = ci(&e);
    assert_eq!(code, 0, "{all}");
    let k = &j["kept_checks"];
    assert_eq!((k["count"].as_u64(), k["kind"].as_str()), (Some(1), Some("no_problems_within_limits")), "{k}");
    assert_eq!(k["results"][0]["verdict"], "no_longer_reproduced", "{k}");
    assert!(k["results"][0]["regression"].as_str().unwrap().starts_with("mcp-try-"), "{k}");
    assert!(!e.marker.exists());
    assert!(!modes(&e).contains("\"try\""), "the servers are back to what they were");
}

#[test]
fn geo_ci_fails_with_exit_1_on_a_kept_try_that_breaks_the_rule_again() {
    if !node() {
        return;
    }
    let e = env("adyen");
    kept_try(&e, "blind");
    let (code, j, all) = ci(&e);
    assert_eq!(code, 1, "{all}");
    assert_eq!(j["kept_checks"]["results"][0]["verdict"], "reproduced", "{all}");
    assert_eq!(j["outcome"], "confirmed_failure", "{all}");
    assert!(j["problems"][0]["headline"].as_str().unwrap().starts_with("A kept check failed"), "{all}");
    assert!(!modes(&e).contains("\"try\""));
}

#[test]
fn a_kept_try_with_a_broken_or_missing_tape_or_pack_is_couldnt_run_in_geo_ci_never_a_pass() {
    if !node() {
        return;
    }
    let e = env("adyen");
    let dir = kept_try(&e, "list-first");
    let tape = std::fs::read_to_string(dir.join("tape.jsonl")).unwrap();
    for (what, apply) in [
        (
            "broken",
            Box::new(|d: &Path| std::fs::write(d.join("tape.jsonl"), "{not json\n").unwrap()) as Box<dyn Fn(&Path)>,
        ),
        ("missing", Box::new(|d: &Path| std::fs::remove_file(d.join("tape.jsonl")).unwrap())),
        ("empty", Box::new(|d: &Path| std::fs::write(d.join("tape.jsonl"), "").unwrap())),
        (
            "pack",
            Box::new(|d: &Path| {
                let c = std::fs::read_to_string(d.join("check.json")).unwrap().replace("\"payments\"", "\"nope\"");
                std::fs::write(d.join("check.json"), c).unwrap();
            }),
        ),
    ] {
        std::fs::write(dir.join("tape.jsonl"), &tape).unwrap();
        apply(&dir);
        let (code, j, all) = ci(&e);
        assert_eq!(code, 3, "{what}: {all}");
        assert_eq!(j["outcome"], "infrastructure_failure", "{what}: {all}");
        assert_eq!(j["kept_checks"]["results"][0]["verdict"], "could_not_run", "{what}: {all}");
        assert!(j["infrastructure"].to_string().contains("Couldn't run: kept try"), "{what}: {all}");
        assert!(!modes(&e).contains("\"try\""), "{what}");
    }
}

#[test]
fn flags_are_checked_in_plain_words() {
    if !node() {
        return;
    }
    let e = env("adyen");
    for (args, want) in [
        (vec!["mcp", "try", "--fault", "slow"], "is not a fault a try can inject"),
        (vec!["mcp", "try", "--fault", "partial"], "list of parts"),
        (vec!["mcp", "try", "--fault", "crash"], "needs your agent's command"),
        (vec!["mcp", "try", "--pack", "nope"], "no pack called nope"),
        (vec!["mcp", "try", "--scenario", "nope"], "no scenario nope"),
        (vec!["mcp", "try", "--for", "soon"], "not a length of time"),
        (vec!["mcp", "try", "--tool", "nope"], "no tool called nope"),
        (vec!["mcp", "try", "replay"], "no kept try check"),
        (vec!["mcp", "try", "keep"], "no try to keep"),
        (vec!["mcp", "try", "frob"], "not something"),
        (vec!["mcp", "mode", "adyen", "try"], "geo mcp try"),
    ] {
        let (code, out, err) = geo(&e, &[], &args);
        assert_ne!(code, 0, "{args:?}");
        assert!(format!("{out}{err}").to_lowercase().contains(&want.to_lowercase()), "{args:?}: {out}{err}");
    }
    assert!(!modes(&e).contains("\"try\""), "a refused try leaves no mode behind");
}
