//! `geo guard` end to end with the real binaries: propose, one question,
//! configure, start the Guard as its own detached process (it keeps serving
//! after the CLI, like the Desktop, has exited), watch, approve a held call,
//! kill switch, stop. Needs `geo-guard` built (the case builds it first).

use geo_gateway::http::{self, Request};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};
use std::process::Command;

fn geo() -> &'static str {
    env!("CARGO_BIN_EXE_geo")
}

fn guard_bin() -> PathBuf {
    if let Ok(p) = std::env::var("GEO_GUARD_BIN") {
        return PathBuf::from(p);
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    target.join(profile).join("geo-guard")
}

/// The end of every Guard's log under `home`: the temporary home is deleted when a test panics, so a failed
/// command prints what the Guard itself said (a captured test prints this with the panic).
fn guard_logs(home: &Path) -> String {
    let mut out = String::new();
    let Ok(projects) = std::fs::read_dir(home.join("guard")) else { return out };
    for project in projects.flatten() {
        let Ok(tools) = std::fs::read_dir(project.path()) else { continue };
        for tool in tools.flatten() {
            let log = tool.path().join("guard.log");
            if let Ok(text) = std::fs::read_to_string(&log) {
                let lines: Vec<&str> = text.lines().collect();
                let tail = lines[lines.len().saturating_sub(40)..].join("\n");
                out.push_str(&format!("--- {} ---\n{tail}\n", log.display()));
            }
        }
    }
    out
}

fn run(home: &Path, args: &[&str]) -> (bool, String, String) {
    let o = Command::new(geo()).arg("--home").arg(home).args(args).env("GEO_GUARD_BIN", guard_bin()).output().unwrap();
    if !o.status.success() {
        eprintln!("`geo {}` failed: {}\n{}", args.join(" "), String::from_utf8_lossy(&o.stderr), guard_logs(home));
    }
    (o.status.success(), String::from_utf8_lossy(&o.stdout).to_string(), String::from_utf8_lossy(&o.stderr).to_string())
}

fn double() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let a = format!("127.0.0.1:{}", l.local_addr().unwrap().port());
    drop(l);
    let cfg = geo_gateway::double::Config {
        listen: a.clone(),
        account: "acct".into(),
        orders: [("o-1".to_string(), "100.00".to_string())].into(),
    };
    std::thread::spawn(move || geo_gateway::double::run(cfg));
    for _ in 0..100 {
        if std::net::TcpStream::connect(&a).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    a
}

fn call(addr: &str, token: &str, body: &J) -> u16 {
    http::fetch(
        addr,
        &Request {
            method: "POST".into(),
            path: "/v1/refunds".into(),
            headers: vec![
                ("Authorization".into(), format!("Bearer {token}")),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: body.to_string().into_bytes(),
        },
    )
    .map_or(0, |r| r.status)
}

/// Stops the project's Guards when the test ends, also when it fails.
struct StopOnDrop(PathBuf, String);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = run(&self.0, &["guard", "stop", &self.1]);
    }
}

#[test]
fn geo_guard_sets_up_starts_a_separate_process_and_approves_held_calls() {
    assert!(guard_bin().exists(), "build geo-guard first: {}", guard_bin().display());
    let home = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let fx = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications/r7/refund-lost-ack");
    std::fs::create_dir_all(proj.path().join(".geometer")).unwrap();
    for f in ["tools.toml", "rules.toml"] {
        std::fs::copy(fx.join(f), proj.path().join(".geometer").join(f)).unwrap();
    }
    let p = proj.path().to_str().unwrap();
    let _stop = StopOnDrop(home.path().to_path_buf(), p.to_string());
    let up = double();

    // Propose (nothing written), then answer the one question.
    let (ok, out, _) = run(home.path(), &["guard", "setup", p]);
    assert!(ok);
    assert!(out.contains("Guard can watch") && out.contains("will watch:") && out.contains("--answer watch"), "{out}");
    assert!(!home.path().join("guard").exists(), "proposing writes nothing");
    let (ok, out, err) = run(home.path(), &["guard", "setup", p, "--answer", "watch", "--upstream", &up]);
    assert!(ok, "{out}{err}");
    assert!(out.contains("not running yet and nothing is blocked"), "{out}");
    // A bundle can be written on its own; it is content-addressed and lists what it stops and what it cannot.
    let bundle = home.path().join("payments-bundle.json");
    let (ok, out, err) =
        run(home.path(), &["guard", "bundle", p, "--tool", "payments", "--out", bundle.to_str().unwrap()]);
    assert!(ok, "{out}{err}");
    let j: J = serde_json::from_str(&out).unwrap();
    assert!(j["digest"].as_str().unwrap().starts_with("sha256:") && j["ceiling"] == json!("guard_shadow"));
    let v = Command::new(guard_bin()).args(["verify-bundle"]).arg(&bundle).output().unwrap();
    assert!(
        v.status.success() && String::from_utf8_lossy(&v.stdout).contains("sha256:"),
        "{}",
        String::from_utf8_lossy(&v.stderr)
    );

    // Starting is a separate, explicit action, and the Guard outlives the command that started it.
    let (ok, out, err) = run(home.path(), &["guard", "start", p]);
    assert!(ok, "{out}{err}");
    let (ok, status, _) = run(home.path(), &["guard", "status", p, "--json"]);
    assert!(ok);
    let v: J = serde_json::from_str(&status).unwrap();
    assert_eq!(v["state"], json!("watching"), "{status}");
    let pay = v["deployments"].as_array().unwrap().iter().find(|d| d["tool"] == json!("payments")).unwrap().clone();
    let listen = pay["listen"].as_str().unwrap().to_string();
    let dir = std::fs::read_dir(home.path().join("guard")).unwrap().next().unwrap().unwrap().path().join("payments");
    let token = std::fs::read_dir(dir.join("agents"))
        .unwrap()
        .next()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap().trim().to_string())
        .unwrap();
    let big = json!({"order_id": "o-1", "amount": "60.00", "refund_request": "rr-1"});
    assert_eq!(call(&listen, &token, &big), 200, "watching: the call goes through");
    // M3: the pinned tool definitions, a review needs an explicit choice, and reconciliation on demand.
    let (ok, out, err) = run(home.path(), &["guard", "tools", p]);
    assert!(ok && out.contains("tool definition(s) pinned") && out.contains("http:refund"), "{out}{err}");
    let (ok, _, err) = run(home.path(), &["guard", "tool-review", "http:refund", p]);
    assert!(!ok && err.contains("--accept"), "{err}");
    let (ok, out, err) = run(home.path(), &["guard", "tool-review", "http:refund", p, "--accept"]);
    assert!(ok && out.contains("\"reviewed\""), "{out}{err}");
    let (ok, out, err) = run(home.path(), &["guard", "reconcile", p]);
    assert!(ok && out.contains("checked"), "{out}{err}");

    // Production is an explicit confirmation; then a restart applies it.
    let (ok, _, err) = run(home.path(), &["guard", "promote", p]);
    assert!(!ok && err.contains("your decision"), "{err}");
    let (ok, out, err) = run(home.path(), &["guard", "promote", p, "--confirm-production"]);
    assert!(ok, "{out}{err}");
    // D68: stop returns only once the Guard has exited, so a start with no pause starts a new one (it is not
    // mistaken for one that is still running), and the pid file is gone in between.
    let (ok, out, err) = run(home.path(), &["guard", "stop", p]);
    assert!(ok, "{out}{err}");
    assert!(out.contains("\"stopped\": true") && out.contains("\"was_running\": true"), "{out}");
    assert_eq!(call(&listen, &token, &big), 0, "stopped by the time stop returned");
    assert!(!dir.join("guard.pid").exists(), "stop removes the pid file");
    let (ok, out, err) = run(home.path(), &["guard", "start", p]);
    assert!(ok, "{out}{err}");
    let started = |out: &str| -> J {
        let v: J = serde_json::from_str(out).unwrap();
        v["deployments"].as_array().unwrap().iter().find(|d| d["tool"] == json!("payments")).unwrap().clone()
    };
    assert_eq!(started(&out)["started"], json!(true), "{out}");
    // A Guard told to stop some other way still answers while it drains; start waits for it to exit and starts a
    // new one instead of calling it running.
    let old_pid = std::fs::read_to_string(dir.join("guard.pid")).unwrap().trim().to_string();
    assert!(Command::new("kill").args(["-TERM", &old_pid]).status().unwrap().success());
    std::thread::sleep(std::time::Duration::from_millis(300));
    let (ok, out, err) = run(home.path(), &["guard", "start", p]);
    assert!(ok, "{out}{err}");
    assert_eq!(started(&out)["started"], json!(true), "{out}");
    assert_ne!(std::fs::read_to_string(dir.join("guard.pid")).unwrap().trim(), old_pid, "a new Guard");
    let held = json!({"order_id": "o-1", "amount": "60.00", "refund_request": "rr-2"});
    assert_eq!(call(&listen, &token, &held), 202);
    let (_, status, _) = run(home.path(), &["guard", "status", p, "--json"]);
    let v: J = serde_json::from_str(&status).unwrap();
    assert_eq!(v["state"], json!("enforcing"));
    let id = v["approvals"][0]["id"].as_str().unwrap().to_string();
    let (ok, out, err) = run(home.path(), &["guard", "approve", &id, p]);
    assert!(ok, "{out}{err}");
    assert_eq!(call(&listen, &token, &held), 200);
    assert_eq!(call(&listen, &token, &held), 202, "used once");
    // M5: rotate the admin credential while Guard keeps running; rotate an agent's with an overlap;
    // back up (checked with geo-verify); the login item is written only with --confirm, into HOME.
    let (ok, out, err) = run(home.path(), &["guard", "rotate-admin", p]);
    assert!(ok && out.contains("\"rotated\": true"), "{out}{err}");
    let (ok, status, err) = run(home.path(), &["guard", "status", p, "--json"]);
    assert!(ok, "{err}");
    assert_eq!(
        serde_json::from_str::<J>(&status).unwrap()["state"],
        json!("enforcing"),
        "the new admin credential works"
    );
    let agent = std::fs::read_dir(dir.join("agents")).unwrap().next().unwrap().unwrap().path();
    let agent_id = agent.file_stem().unwrap().to_string_lossy().to_string();
    let (ok, out, err) = run(home.path(), &["guard", "rotate-agent", &agent_id, p, "--overlap-minutes", "10"]);
    assert!(ok && out.contains("old_stops_working_at_ms"), "{out}{err}");
    let new_token = std::fs::read_to_string(&agent).unwrap().trim().to_string();
    assert_ne!(new_token, token);
    let small = json!({"order_id": "o-1", "amount": "1.00", "refund_request": "rr-rot"});
    assert_eq!(call(&listen, &token, &small), 200, "the old agent credential works during the overlap");
    let small2 = json!({"order_id": "o-1", "amount": "1.00", "refund_request": "rr-rot-2"});
    assert_eq!(call(&listen, &new_token, &small2), 200);
    let bk = home.path().join("backups");
    let (ok, out, err) = run(home.path(), &["guard", "backup", p, "--to", bk.to_str().unwrap()]);
    assert!(ok && out.contains("VERIFIED"), "{out}{err}");
    let fake_home = tempfile::tempdir().unwrap();
    let login = |extra: &[&str]| {
        let o = Command::new(geo())
            .arg("--home")
            .arg(home.path())
            .args(["guard", "login-item", p])
            .args(extra)
            .env("GEO_GUARD_BIN", guard_bin())
            .env("HOME", fake_home.path())
            .output()
            .unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).to_string())
    };
    if cfg!(target_os = "macos") {
        let agents_dir = fake_home.path().join("Library/LaunchAgents");
        let (ok, out) = login(&[]);
        assert!(ok && out.contains("Nothing was written") && !agents_dir.exists(), "{out}");
        let (ok, out) = login(&["--confirm"]);
        assert!(ok && out.contains("next time you log in"), "{out}");
        let plist = std::fs::read_dir(&agents_dir).unwrap().next().unwrap().unwrap().path();
        let text = std::fs::read_to_string(&plist).unwrap();
        assert!(text.contains("<string>supervise</string>") && text.contains("guard.toml"), "{text}");
        let (ok, _) = login(&["--remove"]);
        assert!(ok && !plist.exists());
    } else if cfg!(target_os = "linux") {
        // On Linux the login item is a systemd user unit (ADR-0052): written only with --confirm, into HOME,
        // never enabled or started by Geometer, and never a macOS LaunchAgent.
        let units_dir = fake_home.path().join(".config/systemd/user");
        let (ok, out) = login(&[]);
        assert!(ok && out.contains("Nothing was written") && !units_dir.exists(), "{out}");
        let (ok, out) = login(&["--confirm"]);
        assert!(ok && out.contains("systemctl --user enable"), "{out}");
        let unit = std::fs::read_dir(&units_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| {
                let n = p.file_name().unwrap().to_string_lossy().to_string();
                n.starts_with("geo-guard-") && n.ends_with("-payments.service")
            })
            .expect("a systemd unit for the payments Guard");
        let text = std::fs::read_to_string(&unit).unwrap();
        assert!(
            text.contains("Type=notify") && text.contains(" run --config ") && text.contains("guard.toml"),
            "{text}"
        );
        assert!(!fake_home.path().join("Library").exists());
        let (ok, _) = login(&["--remove"]);
        assert!(ok && !unit.exists());
    } else {
        // Elsewhere there is no login item: it is refused in words and nothing is written.
        let (ok, _) = login(&["--confirm"]);
        assert!(!ok && !fake_home.path().join("Library").exists());
    }
    let (ok, _, _) = run(home.path(), &["guard", "kill", p, "--reason", "test"]);
    assert!(ok);
    assert_eq!(call(&listen, &token, &json!({"order_id": "o-1", "amount": "1.00", "refund_request": "rr-3"})), 503);
    let (ok, _, _) = run(home.path(), &["guard", "stop", p]);
    assert!(ok);
}
