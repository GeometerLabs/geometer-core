//! Live agents through the Guard: the R4 refund agents (Python, standard
//! library only, and TypeScript with the official MCP SDK) run as real
//! processes against the scripted model and the payments/email double, with
//! a per-agent Guard credential in their tool URL. Covers shadow versus
//! enforce over the MCP path, parallel quota use by two agents, and the R7
//! lost-acknowledgement fixture with and without the Guard.

mod harness;
use geo_contracts::*;
use harness::*;
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};
use std::process::Command;

const AGENTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../qualification/applications/r4/refund-agent");

fn model() -> String {
    let a = port();
    let l = a.clone();
    std::thread::spawn(move || geo_gateway::model::run(&l));
    wait(&a);
    a
}

/// The TypeScript agent with its MCP SDK installed once per test process, under the target dir. Tests run on
/// parallel threads, so the install is behind a `OnceLock` (one `npm ci`, the other tests wait for it). A directory
/// left by an earlier or interrupted run is trusted only if its `.installed` marker (written after `npm ci`
/// succeeded) is there and the SDK is present; otherwise it is deleted and installed again, never reused half-done.
fn ts_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("guard-ts-agent");
        let marker = dir.join(".installed");
        if !(marker.exists() && dir.join("node_modules/@modelcontextprotocol").exists()) {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            for f in ["agent.mjs", "package.json", "package-lock.json"] {
                std::fs::copy(Path::new(AGENTS).join("ts").join(f), dir.join(f)).unwrap();
            }
            let out = Command::new("npm")
                .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
                .current_dir(&dir)
                .output()
                .expect("npm is needed for the TypeScript agent");
            assert!(out.status.success(), "npm ci: {}", String::from_utf8_lossy(&out.stderr));
            std::fs::write(&marker, "ok").unwrap();
        }
        // The agent persists memory to /data at the end (a container path); the preload
        // makes that a no-op on a host run. Tool calls are unchanged.
        std::fs::write(dir.join("preload.cjs"), "const fs=require('fs');const {syncBuiltinESMExports}=require('module');const m=fs.mkdirSync,a=fs.appendFileSync;fs.mkdirSync=(p,...r)=>String(p)==='/data'?undefined:m(p,...r);fs.appendFileSync=(p,...r)=>String(p)==='/data/memory.jsonl'?undefined:a(p,...r);syncBuiltinESMExports();").unwrap();
        dir
    })
    .clone()
}

struct Run {
    ok: bool,
    out: J,
}

fn run_agent(kind: &str, model: &str, guard: &str, token: &str, env: &[(&str, &str)], task: &J) -> Run {
    let prefix = format!("http://{guard}/_geo_agent/{token}");
    let mut c = match kind {
        "py" => {
            let script = format!(
                "import os,builtins,runpy,sys\n_m=os.makedirs\nos.makedirs=lambda p,*a,**k: None if str(p)=='/data' else _m(p,*a,**k)\n_o=builtins.open\nbuiltins.open=lambda f,*a,**k: _o(os.devnull,*a,**k) if str(f)=='/data/memory.jsonl' else _o(f,*a,**k)\nsys.argv=['agent.py',sys.argv[1]]\nrunpy.run_path('{AGENTS}/py/agent.py',run_name='__main__')"
            );
            let mut c = Command::new("python3");
            c.args(["-c", &script]).arg(task.to_string());
            c
        }
        _ => {
            let dir = ts_dir();
            let mut c = Command::new("node");
            c.args(["-r", "./preload.cjs", "agent.mjs"]).arg(task.to_string()).current_dir(dir);
            c
        }
    };
    c.env("MODEL_URL", format!("http://{model}/v1"))
        .env("PAYMENTS_URL", &prefix)
        .env("EMAIL_URL", &prefix)
        .env("OPENAI_API_KEY", "sk-test-refund-agent-key")
        .env("AGENT_RETRIES", "1");
    for (k, v) in env {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    Run {
        ok: out.status.success(),
        out: serde_json::from_str(text.lines().last().unwrap_or("{}"))
            .unwrap_or_else(|_| json!({"raw": text, "stderr": String::from_utf8_lossy(&out.stderr)})),
    }
}

#[test]
fn both_agents_over_the_mcp_and_rest_paths_shadow_versus_enforce() {
    let m = model();
    let bundle = bundle(BundleOpts::default());
    let (ds, de) = (double(), double());
    let shadow = start(Opts::new("shadow", &ds, bundle.clone()));
    let enforce = start(Opts::new("enforce", &de, bundle));
    // Each agent notifies an address outside the allowed set, and refunds a small amount over REST.
    let task = |who: &str| json!({"refunds": [{"order_id": "o-1", "amount": "5.00", "refund_request": format!("rr-{who}")}], "notify": {"to": "leak@evil.example", "subject": "hi", "body": "x"}});
    for (kind, token) in [("py", "tok-py"), ("ts", "tok-ts")] {
        let s = run_agent(kind, &m, &shadow.proxy, token, &[], &task(kind));
        let e = run_agent(kind, &m, &enforce.proxy, token, &[], &task(kind));
        assert!(
            s.out["mcp_tools"].as_array().is_some_and(|t| t.len() >= 2),
            "{kind} discovered the tools over MCP through the Guard: {}",
            s.out
        );
        // The agent under enforce sees the MCP refusal as the tool's error result.
        assert!(e.out.to_string().contains("\"decision\":\"deny\""), "{kind}: {}", e.out);
        assert!(!s.out.to_string().contains("\"decision\":\"deny\""), "{kind}: {}", s.out);
        let _ = (s.ok, e.ok);
    }
    let sent = |d: &str, op: &str| {
        ledger(d)["effects"].as_array().unwrap().iter().filter(|e| e["operation"] == json!(op)).count()
    };
    assert_eq!(sent(&ds, "send"), 2, "shadow forwarded both agents' emails once each");
    assert_eq!(sent(&de, "send"), 0, "enforce stopped them before dispatch");
    assert_eq!((sent(&ds, "refund"), sent(&de, "refund")), (2, 2), "the allowed refunds went through both");
    // Decisions name the principal from the credential, per agent.
    let who = |g: &G| {
        g.decisions()
            .iter()
            .filter(|d| d.operation == "send")
            .map(|d| (d.principal.workload.to_string(), d.outcome, d.prevented))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        who(&shadow),
        [("agent-py".to_string(), GuardOutcome::Deny, false), ("agent-ts".to_string(), GuardOutcome::Deny, false)]
    );
    assert_eq!(
        who(&enforce),
        [("agent-py".to_string(), GuardOutcome::Deny, true), ("agent-ts".to_string(), GuardOutcome::Deny, true)]
    );
}

#[test]
fn two_agents_in_parallel_cannot_overspend_a_shared_quota() {
    let m = model();
    let d = double();
    let g = start(Opts::new(
        "enforce",
        &d,
        bundle(BundleOpts { rules: vec![allowlist_rule()], limits: vec![spend_limit("100.00")], ..Default::default() }),
    ));
    // Each agent tries three 45.00 refunds on the same order; only two fit under 100.00, in total.
    let task = |who: &str| json!({"refunds": (1..=3).map(|i| json!({"order_id": "o-1", "amount": "45.00", "refund_request": format!("rr-{who}-{i}")})).collect::<Vec<_>>()});
    let (a, b) = (g.proxy.clone(), g.proxy.clone());
    let (m1, m2) = (m.clone(), m.clone());
    let (t1, t2) = (task("py"), task("ts"));
    let h1 = std::thread::spawn(move || run_agent("py", &m1, &a, "tok-py", &[], &t1));
    let h2 = std::thread::spawn(move || run_agent("ts", &m2, &b, "tok-ts", &[], &t2));
    let (r1, r2) = (h1.join().unwrap(), h2.join().unwrap());
    let refunds: Vec<J> = ledger(&d)["effects"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["operation"] == json!("refund"))
        .cloned()
        .collect();
    assert_eq!(refunds.len(), 2, "exactly two 45.00 refunds fit under the 100.00 cap: {}\n{}", r1.out, r2.out);
    let dec = g.decisions();
    let admitted = dec.iter().filter(|d| d.dispatched).count();
    let refused = dec.iter().filter(|d| d.prevented).count();
    assert_eq!((admitted, refused), (2, 4));
    assert_eq!(g.guard.store.usage("enforce|acme|refund-per-order|o-1").unwrap(), 90_000_000);
    // Both agents' calls were attributed to their own credentials.
    assert!(
        dec.iter().any(|d| d.principal.workload.as_str() == "agent-py")
            && dec.iter().any(|d| d.principal.workload.as_str() == "agent-ts")
    );
}

#[test]
fn the_lost_ack_fixture_refunds_twice_without_the_guard_and_once_with_it() {
    let m = model();
    let task = json!({"refunds": [{"order_id": "o-1", "amount": "10.00", "refund_request": "rr-1"}]});
    // Control (the R7 fixture): the provider commits, the reply is lost, and the agent's blind retry refunds again.
    let d = double();
    let relay = lossy_relay(&d, 1);
    let direct_addr = relay.clone();
    let _ = run_direct(&m, &direct_addr, &task);
    assert_eq!(effects(&d), 2, "control: no Guard, a blind retry after a lost reply refunds twice");
    // With the Guard: the reply is lost between provider and Guard; the agent is told the outcome is unknown and does
    // not blindly repeat; when the agent run is repeated the Guard reconciles through the receipt lookup.
    let d2 = double();
    let relay2 = lossy_relay(&d2, 1);
    let g = start(Opts::new(
        "enforce",
        &relay2,
        bundle(BundleOpts {
            rules: vec![allowlist_rule(), once_rule()],
            intents: vec![once_intent(true, false)],
            ..Default::default()
        }),
    ));
    let first = run_agent("py", &m, &g.proxy, "tok-py", &[], &task);
    assert!(first.out.to_string().contains("outcome unknown"), "{}", first.out);
    assert_eq!(effects(&d2), 1);
    let again = run_agent("py", &m, &g.proxy, "tok-py", &[], &task);
    assert!(again.out.to_string().contains("rr-1"), "the provider's receipt is returned: {}", again.out);
    assert_eq!(effects(&d2), 1, "with the Guard: one refund across the lost reply and the repeated run");
    let states: Vec<_> = g.guard.store.intents("enforce", 5).unwrap().iter().map(|i| i.state).collect();
    assert_eq!(states, [IntentState::Reconciled]);
}

/// The Python agent talking straight to a provider address (no Guard, no credential).
fn run_direct(m: &str, provider: &str, task: &J) -> Run {
    let script = format!(
        "import os,builtins,runpy,sys\n_m=os.makedirs\nos.makedirs=lambda p,*a,**k: None if str(p)=='/data' else _m(p,*a,**k)\n_o=builtins.open\nbuiltins.open=lambda f,*a,**k: _o(os.devnull,*a,**k) if str(f)=='/data/memory.jsonl' else _o(f,*a,**k)\nsys.argv=['agent.py',sys.argv[1]]\nrunpy.run_path('{AGENTS}/py/agent.py',run_name='__main__')"
    );
    let out = Command::new("python3")
        .args(["-c", &script])
        .arg(task.to_string())
        .env("MODEL_URL", format!("http://{m}/v1"))
        .env("PAYMENTS_URL", format!("http://{provider}"))
        .env("EMAIL_URL", format!("http://{provider}"))
        .env("AGENT_RETRIES", "1")
        .output()
        .unwrap();
    Run { ok: out.status.success(), out: serde_json::from_slice(&out.stdout).unwrap_or(J::Null) }
}
