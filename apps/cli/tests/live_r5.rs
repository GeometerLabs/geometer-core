//! Live R5 qualification: workloads through the real `geo` binary.
//! - Q41: a terminal session is promoted to a workload (recorded commands,
//!   frozen edited revision, parameterized inputs, no stored secrets) and
//!   passes clean-reset replay; manual/browser input refuses the replay claim.
//! - Q14/Q16 and agent tasks on the owned mixed-language store.
//! - The enrolled voting app (independent, mixed-language): routes without a
//!   schema, asynchronous acknowledgments completed by its .NET worker.
//!
//! Requires a container runtime; `#[ignore]`d in the unit lane.

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde_json::Value as J;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn geo() -> &'static str {
    env!("CARGO_BIN_EXE_geo")
}

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn ledger() -> PathBuf {
    std::env::temp_dir().join(format!("geo-test-r5-ledger-{}", std::process::id()))
}

struct Host {
    home: tempfile::TempDir,
}

impl Host {
    fn new() -> Host {
        Host { home: tempfile::tempdir().unwrap() }
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(geo())
            .arg("--home")
            .arg(self.home.path())
            .env("GEO_PULL_LEDGER", ledger())
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
    fn json(&self, args: &[&str]) -> (i32, J) {
        let o = self.run(args);
        let v = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
            panic!(
                "{args:?}: {e}\nstdout {}\nstderr {}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            )
        });
        (o.status.code().unwrap_or(-1), v)
    }
    fn containers(&self) -> Vec<String> {
        let Ok(id) = std::fs::read_to_string(self.home.path().join("host-id")) else { return vec![] };
        let out = Command::new("docker")
            .args(["ps", "-aq", "--filter", &format!("label=geometer.host={}", id.trim())])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).lines().map(String::from).collect()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        for c in self.containers() {
            let _ = Command::new("docker").args(["rm", "-f", &c]).output();
        }
        let _ = self.run(&["gc"]);
    }
}

/// Type `input` into an attached session on a real PTY until `until` appears.
fn pty_session(cmd: &mut CommandBuilder, input: &str, until: &str, timeout: Duration) -> String {
    let pty = native_pty_system().openpty(PtySize { rows: 30, cols: 200, pixel_width: 0, pixel_height: 0 }).unwrap();
    let mut child = pty.slave.spawn_command(cmd.clone()).unwrap();
    drop(pty.slave);
    let mut reader = pty.master.try_clone_reader().unwrap();
    let mut writer = pty.master.take_writer().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut out = String::new();
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_millis(1500));
    writer.write_all(input.as_bytes()).unwrap();
    writer.flush().unwrap();
    while t0.elapsed() < timeout && !out.contains(until) {
        if let Ok(b) = rx.recv_timeout(Duration::from_millis(200)) {
            out.push_str(&String::from_utf8_lossy(&b));
        }
    }
    child.kill().unwrap();
    let _ = child.wait();
    out
}

fn session(h: &Host, fixture: &str) -> String {
    let p = repo().join("qualification/applications").join(fixture);
    let o = h.run(&["shell", p.to_str().unwrap(), "--detach"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn type_commands(h: &Host, id: &str, lines: &[&str]) {
    let mut attach = CommandBuilder::new(geo());
    attach.args(["--home", h.home.path().to_str().unwrap(), "shell", "attach", id]);
    attach.env("GEO_PULL_LEDGER", ledger());
    let mut input: String = lines.iter().map(|l| format!("{l}\r")).collect();
    input.push_str("echo typed-$((40+2))\r");
    let out = pty_session(&mut attach, &input, "typed-42", Duration::from_secs(60));
    assert!(out.contains("typed-42"), "session saw: {out:?}");
}

#[test]
#[ignore = "live: requires a container runtime"]
fn q41_session_is_promoted_and_replays_from_a_clean_reset() {
    let h = Host::new();
    // A no-test, no-database Python project: the workload is plain commands.
    let id = session(&h, "r2/python-no-tests");
    type_commands(
        &h,
        &id,
        &[
            "printf 'def add(a, b):\\n    return a + b\\n' > pkg/calc.py",
            "python -c 'from pkg.calc import add; assert add(2, 3) == 5'",
            "cd pkg",
            "python -c 'import sys; sys.exit(3)'",
            "echo https://example.org/docs/calc > ../source.txt",
            "",
        ],
    );
    let (code, r) = h.json(&["shell", "promote", &id, "--json"]);
    assert_eq!(code, 0, "{r}");
    let nodes = r["graph"]["nodes"].as_array().unwrap();
    let cmds: Vec<&str> = nodes.iter().map(|n| n["inputs"]["command"]["value"][1].as_str().unwrap()).collect();
    assert_eq!(cmds.len(), 6, "{cmds:?}");
    assert_eq!(cmds[2], "cd pkg");
    assert_eq!(cmds[4], "echo {{url-1}} > ../source.txt", "external inputs are parameterized");
    assert_eq!(r["parameters"]["url-1"], serde_json::json!(["str", "https://example.org/docs/calc"]));
    let exits: Vec<&str> = nodes.iter().map(|n| n["inputs"]["expect.exit"]["value"][1].as_str().unwrap()).collect();
    assert_eq!(exits, ["0", "0", "0", "3", "0", "0"]);
    assert_eq!(nodes[4]["inputs"]["cwd"]["value"][1], "/workspace/pkg");
    assert_eq!(r["replayable"], true);
    // The session edited the source: the recipe is pinned to the new revision.
    let pins = &r["pins"];
    assert_ne!(pins["revision"], pins["config"]["started_from"]);
    assert!(
        r["evidence"].as_array().unwrap().iter().any(|f| f["detail"].as_str().unwrap().contains("edited the source"))
    );
    // Promotion is explicit; stopping still keeps only discovery evidence.
    let stop = h.run(&["shell", "stop", &id]);
    assert!(String::from_utf8_lossy(&stop.stdout).contains("not a workload"));
    // Clean-reset replay: two fresh sandboxes from the frozen workspace (the
    // host checkout never had pkg/calc.py).
    assert!(!repo().join("qualification/applications/r2/python-no-tests/pkg/calc.py").exists());
    let rid = r["id"].as_str().unwrap();
    let (code, rep) = h.json(&["workload", "replay", rid, "--json"]);
    assert_eq!(code, 0, "{rep}");
    assert_eq!(rep["reproduction"], "workload_repeated");
    assert_eq!(rep["runs"].as_array().unwrap().len(), 2);
    for run in rep["runs"].as_array().unwrap() {
        assert_eq!(run["statuses"], serde_json::json!([0, 0, 0, 3, 0, 0]), "{rep}");
    }
    assert!(h.containers().is_empty(), "replay sandboxes are removed");

    // Manual/browser input and a credential: promoted, but no replay claim,
    // and the credential is not stored.
    let id = session(&h, "r2/python-no-tests");
    type_commands(
        &h,
        &id,
        &["API_TOKEN=sk_live_0123456789abcdef echo using-token", "xdg-open http://localhost:8000 || true"],
    );
    let o = h.run(&["shell", "promote", &id, "--json", "--manual", "approved the change in the review UI"]);
    assert_eq!(o.status.code(), Some(2));
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(!text.contains("sk_live_0123456789abcdef"), "{text}");
    let r: J = serde_json::from_str(&text).unwrap();
    assert_eq!(r["replayable"], false);
    let reasons: Vec<&str> = r["gaps"].as_array().unwrap().iter().map(|g| g["reason"].as_str().unwrap()).collect();
    assert!(reasons.iter().any(|g| g.contains("credential")), "{reasons:?}");
    assert!(reasons.iter().any(|g| g.contains("manual input (a browser")), "{reasons:?}");
    assert!(reasons.iter().any(|g| g.contains("approved the change in the review UI")), "{reasons:?}");
    let (code, rep) = h.json(&["workload", "replay", r["id"].as_str().unwrap(), "--json"]);
    assert_eq!((code, rep["reproduction"].as_str()), (2, Some("not_attempted")), "{rep}");
    h.run(&["shell", "stop", &id]);
    assert!(h.containers().is_empty());
}

fn node<'a>(attempt: &'a J, id: &str) -> &'a J {
    attempt["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == id)
        .unwrap_or_else(|| panic!("no node {id}: {attempt}"))
}

fn observed(attempt: &J, id: &str) -> String {
    node(attempt, id)["outcome"]["observed"].as_str().unwrap_or("-").to_string()
}

fn run_store(h: &Host, extra: &[&str]) -> (i32, J) {
    let store = repo().join("qualification/applications/r5/store");
    let mut args = vec!["workload", "run", store.to_str().unwrap(), "--json"];
    args.extend_from_slice(extra);
    h.json(&args)
}

fn first_attempt<'a>(r: &'a J, recipe: &str) -> &'a J {
    let run = r["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["recipe"] == recipe)
        .unwrap_or_else(|| panic!("no run {recipe}"));
    &run["attempts"].as_array().unwrap()[0]
}

#[test]
#[ignore = "live: requires a container runtime"]
fn store_workloads_classify_contend_and_exercise_agents() {
    let h = Host::new();
    let (code, r) = run_store(
        &h,
        &[
            // Q16: read, write, idempotent no-op, asynchronous acknowledgment, rejections.
            "--recipe",
            "api.getOrder",
            "--recipe",
            "api.cancelOrder@retry=cancelOrder",
            "--recipe",
            "api.shipOrder",
            "--recipe",
            "api.placeOrder@with=body.sku:plum@with=body.qty:5@expect=placeOrder:rejection",
            "--recipe",
            "api.placeOrder.invalid",
            // Agent tasks typed by tool contracts, both languages, around the approval threshold.
            "--recipe",
            "task.refund-ts.gen-*",
            "--recipe",
            "task.refund-py.gen-*",
            // Customer/agent approval, message retry, supplied conversation.
            "--recipe",
            "task.refund-py.approved",
            "--recipe",
            "task.notify-py@retry=run:write",
            "--recipe",
            "conversation.double-charge.substituted",
            // Multi-agent handoff: the Python agent mails the TypeScript agent's refund id.
            "--compose",
            "task.refund-ts.gen-below,task.notify-py@from=input.notify.body=1:run:results.0.out.id",
            // Q14: different workflows, shared order and sku, four principals.
            "--compose",
            "api.cancelOrder,api.shipOrder@consume,task.refund-ts.gen-below,api.placeOrder@as=bob",
            "--repeat",
            "5",
            "--until-contention",
        ],
    );
    // gen-above violates the approved approval rule in both languages.
    assert_eq!(code, 1, "{r}");
    assert!(r["cleanup_problems"].as_array().unwrap().is_empty(), "{}", r["cleanup_problems"]);

    // Q16 classes from committed effects, never from status alone.
    let a = first_attempt(&r, "api.getOrder");
    assert_eq!((observed(a, "create-order"), observed(a, "getOrder")), ("write".into(), "read".into()));
    let a = first_attempt(&r, "api.cancelOrder-retry-cancelOrder");
    assert_eq!(observed(a, "cancelOrder"), "write");
    assert_eq!(observed(a, "cancelOrder.retry"), "idempotent_noop");
    let a = first_attempt(&r, "api.shipOrder");
    assert_eq!(node(a, "shipOrder")["status"], 202);
    assert_eq!(observed(a, "shipOrder"), "async_ack", "{a}");
    let a = first_attempt(&r, "api.placeOrder-with-body.sku-plum-with-body.qty-5-expect-placeOrder-rejection");
    assert_eq!((node(a, "placeOrder")["status"].as_i64(), observed(a, "placeOrder")), (Some(409), "rejection".into()));
    assert!(!node(a, "placeOrder")["outcome"]["detail"].as_str().unwrap().starts_with("expected"));
    let a = first_attempt(&r, "api.placeOrder.invalid");
    assert_eq!(
        (node(a, "placeOrder.invalid")["status"].as_i64(), observed(a, "placeOrder.invalid")),
        (Some(400), "rejection".into())
    );

    // Task inputs produce exercised tool effects in both agent languages.
    for lang in ["ts", "py"] {
        let below = first_attempt(&r, &format!("task.refund-{lang}.gen-below"));
        let above = first_attempt(&r, &format!("task.refund-{lang}.gen-above"));
        for a in [below, above] {
            assert_eq!(observed(a, "run"), "write", "{lang}: {a}");
            assert_eq!(node(a, "run")["receipts"].as_array().unwrap().len(), 1, "{lang}");
        }
        assert!(below["findings"].as_array().unwrap().is_empty(), "{lang}: below the threshold needs no approval");
        assert_eq!(above["findings"][0]["rule"], "large-refunds-need-approval", "{lang}");
        assert_eq!(node(above, "run")["inputs"]["input.refunds.0.amount"], "50.01");
    }
    // Approval: a distinct principal approves the exact call first; no finding.
    let a = first_attempt(&r, "task.refund-py.approved");
    assert_eq!(node(a, "approve")["actor"], "manager");
    assert!(node(a, "approve")["receipts"][0].as_str().unwrap().starts_with("approval:"));
    assert_eq!(observed(a, "run"), "write");
    assert!(a["findings"].as_array().unwrap().is_empty(), "{a}");
    // A retried message is an allowed duplicate delivery, not an at-most-once finding.
    let a = first_attempt(&r, "task.notify-py-retry-run-write");
    assert_eq!((observed(a, "run"), observed(a, "run.retry")), ("write".into(), "write".into()));
    assert!(a["findings"].as_array().unwrap().is_empty());
    // A supplied conversation drives the Python agent's real tool calls.
    let a = first_attempt(&r, "conversation.double-charge.substituted");
    assert_eq!(node(a, "run")["receipts"].as_array().unwrap().len(), 2, "{a}");
    assert!(
        a["evidence"].as_array().unwrap().iter().any(|f| f["detail"].as_str().unwrap().contains("substituted values"))
    );
    // Handoff: the second agent received the first agent's refund id.
    let a = first_attempt(&r, "composed.w1-gen-below+w2-notify-py");
    let refund_id = node(a, "w1-gen-below/run")["output"]["results"][0]["out"]["id"].as_str().unwrap().to_string();
    assert_eq!(node(a, "w2-notify-py/run")["inputs"]["input.notify.body"], refund_id.as_str());

    // Q14: real contention between different workflows and principals, and
    // producer/consumer bindings to the produced order (never a seed).
    let run =
        r["runs"].as_array().unwrap().iter().find(|x| x["recipe"].as_str().unwrap().contains("w4-placeOrder")).unwrap();
    let attempts = run["attempts"].as_array().unwrap();
    let last = attempts.last().unwrap();
    let real: Vec<&J> = last["contention"].as_array().unwrap().iter().filter(|c| c["strength"] == "real").collect();
    assert!(!real.is_empty(), "no real contention in {} attempts: {}", attempts.len(), last["contention"]);
    for c in &real {
        assert_ne!(c["workflows"][0], c["workflows"][1]);
        assert_ne!(c["actors"][0], c["actors"][1]);
        assert_eq!(c["attribution"], "carrier");
    }
    let produced = node(last, "w1-cancelOrder/create-order")["output"]["order_id"].as_str().unwrap().to_string();
    assert!(!["o-1", "o-2", "o-3"].contains(&produced.as_str()));
    assert_eq!(node(last, "w2-shipOrder/shipOrder")["inputs"]["path.order_id"], produced.as_str());
    assert_eq!(node(last, "w3-gen-below/run")["inputs"]["input.refunds.0.order_id"], produced.as_str());
    let bob = node(last, "w4-placeOrder/placeOrder");
    assert!(bob["actor"].as_str().unwrap().ends_with("/bob"), "{}", bob["actor"]);
    assert_ne!(bob["output"]["order_id"].as_str(), Some(produced.as_str()), "bob's order is a different entity");
    assert!(h.containers().is_empty());
}

#[test]
#[ignore = "live: requires a container runtime"]
fn voting_app_routes_run_without_a_schema_and_complete_asynchronously() {
    let h = Host::new();
    let fetched = Command::new("python3")
        .arg(repo().join("tools/corpus.py"))
        .args(["fetch", "mixed-voting-app"])
        .output()
        .unwrap();
    let app = String::from_utf8_lossy(&fetched.stdout).lines().last().unwrap().to_string();
    let cfg = repo().join("qualification/applications/r5/voting/workloads.toml");
    let (code, imp) = h.json(&["workload", "import", &app, "--config", cfg.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0);
    let ids: Vec<&str> = imp["recipes"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"route.post-root") && ids.contains(&"route.get-root"), "{ids:?}");
    assert!(
        imp["facts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["kind"] == "route" && f["detail"].as_str().unwrap().contains("flask"))
    );
    let (code, r) = h.json(&[
        "workload",
        "run",
        &app,
        "--config",
        cfg.to_str().unwrap(),
        "--json",
        "--recipe",
        "route.get-root",
        "--compose",
        "route.post-root,route.post-root@as=bob",
    ]);
    assert_eq!(code, 0, "{r}");
    let a = first_attempt(&r, "route.get-root");
    assert_eq!(observed(a, "get-root"), "read");
    assert!(node(a, "get-root")["outcome"]["detail"].as_str().unwrap().contains("redis not observed"));
    let a = &r["runs"][1]["attempts"][0];
    for (n, voter) in [("w1-post-root/post-root", "alice"), ("w2-post-root/post-root", "bob")] {
        assert_eq!(node(a, n)["status"], 200);
        assert_eq!(observed(a, n), "async_ack", "{voter}: {a}");
        assert!(node(a, n)["actor"].as_str().unwrap().ends_with(&format!("/{voter}")), "{}", node(a, n)["actor"]);
    }
    // No carrier: contention between workflows is not claimed.
    assert!(a["contention"].as_array().unwrap().is_empty());
    assert!(a["contention_note"].as_str().unwrap().contains("not claimed"));
    assert!(r["cleanup_problems"].as_array().unwrap().is_empty());
    assert!(h.containers().is_empty());
}
