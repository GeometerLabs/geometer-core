//! End-to-end CLI and MCP server tests for `--adapter` exploration, CI,
//! frontier persistence, shrinking, replay bundles, and `geo mcp serve`.

use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

fn example_adapter() -> &'static PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let go_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contracts/go");
        let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("cli-example-go-adapter");
        let st = Command::new("go")
            .args(["build", "-o"])
            .arg(&out)
            .arg("./cmd/example-adapter")
            .current_dir(&go_root)
            .status()
            .expect("Go toolchain needed for adapter CLI test");
        assert!(st.success(), "go build ./cmd/example-adapter failed");
        out
    })
}

fn geo(args: &[&str]) -> (i32, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_geo")).args(args).output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

#[test]
fn cli_explore_shrink_replay_and_frontier_resume() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = example_adapter().to_str().unwrap();
    let bundle = tmp.path().join("bundle.json");
    let frontier = tmp.path().join("frontier.json");

    // 1. Explore race adapter with --shrink --save-replay -> exit 1.
    let (code, out, err) = geo(&[
        "explore",
        "--adapter",
        bin,
        "--adapter-arg",
        "-mode=race",
        "--adapter-arg",
        "-extra=2",
        "--strategy",
        "dpor",
        "--trials",
        "64",
        "--depth",
        "16",
        "--shrink",
        "--save-replay",
        bundle.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 1, "stdout:\n{out}\nstderr:\n{err}");
    let j: J = serde_json::from_str(&out).unwrap();
    assert_eq!(j["outcome"], "violated");
    assert_eq!(j["shrunk"]["accepted"], true);
    assert!(j["shrunk"]["shrunk_forced"].as_u64().unwrap() < j["shrunk"]["original_forced"].as_u64().unwrap());
    assert!(bundle.exists());

    // 2. Replay bundle against buggy adapter -> exit 0 (reproduced).
    let (code, out, err) = geo(&[
        "replay",
        "--adapter",
        bin,
        "--adapter-arg",
        "-mode=race",
        "--adapter-arg",
        "-extra=2",
        "--bundle",
        bundle.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0, "stdout:\n{out}\nstderr:\n{err}");
    let rj: J = serde_json::from_str(&out).unwrap();
    assert_eq!(rj["reproduced"], true);

    // 3. Replay bundle against clean (fixed) adapter -> exit 1 (not reproduced).
    let (code, out, err) = geo(&[
        "replay",
        "--adapter",
        bin,
        "--adapter-arg",
        "-mode=clean",
        "--adapter-arg",
        "-extra=2",
        "--bundle",
        bundle.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 1, "stdout:\n{out}\nstderr:\n{err}");
    let rj2: J = serde_json::from_str(&out).unwrap();
    assert_eq!(rj2["reproduced"], false);

    // 4. Frontier resume: 1 trial -> exit 2, then 10 trials -> exit 0.
    let (code1, out1, err1) = geo(&[
        "explore",
        "--adapter",
        bin,
        "--adapter-arg",
        "-mode=clean",
        "--strategy",
        "exhaustive",
        "--trials",
        "1",
        "--frontier",
        frontier.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code1, 2, "stdout:\n{out1}\nstderr:\n{err1}");
    let f1: J = serde_json::from_str(&out1).unwrap();
    assert_eq!(f1["resumed_from_frontier"], false);

    let (code2, out2, err2) = geo(&[
        "explore",
        "--adapter",
        bin,
        "--adapter-arg",
        "-mode=clean",
        "--strategy",
        "exhaustive",
        "--trials",
        "10",
        "--frontier",
        frontier.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code2, 0, "stdout:\n{out2}\nstderr:\n{err2}");
    let f2: J = serde_json::from_str(&out2).unwrap();
    assert_eq!(f2["resumed_from_frontier"], true);
    assert_eq!(f2["reach"]["finished"], true);
}

#[test]
fn cli_ci_adapter_exit_codes_order_sensitive_and_junit() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = example_adapter().to_str().unwrap();
    let junit = tmp.path().join("junit.xml");

    // Clean -> exit 0.
    let (code, out, err) = geo(&[
        "ci",
        "--adapter",
        bin,
        "--adapter-arg",
        "-mode=clean",
        "--strategy",
        "sleep",
        "--trials",
        "16",
        "--junit",
        junit.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0, "stdout:\n{out}\nstderr:\n{err}");
    let xml = std::fs::read_to_string(&junit).unwrap();
    assert!(xml.contains("failures=\"0\" errors=\"0\""), "{xml}");

    // Disjoint + --order-sensitive ledger -> exit 1 + JUnit failure.
    let (code, out, err) = geo(&[
        "ci",
        "--adapter",
        bin,
        "--adapter-arg",
        "-mode=disjoint",
        "--strategy",
        "dpor",
        "--order-sensitive",
        "ledger",
        "--trials",
        "16",
        "--junit",
        junit.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 1, "stdout:\n{out}\nstderr:\n{err}");
    let xml = std::fs::read_to_string(&junit).unwrap();
    assert!(xml.contains("refund_after_charge") && xml.contains("<failure"), "{xml}");

    // Exhausted budget -> exit 2.
    let (code, _, _) = geo(&[
        "ci",
        "--adapter",
        bin,
        "--adapter-arg",
        "-mode=clean",
        "--strategy",
        "exhaustive",
        "--trials",
        "1",
        "--json",
    ]);
    assert_eq!(code, 2);

    // Nonexistent binary -> exit 3.
    let (code, _, _) = geo(&["ci", "--adapter", "/no/such/geometer-adapter", "--json"]);
    assert_eq!(code, 3);
}

#[test]
fn mcp_serve_try_fault_and_check_fix_with_stdio_adapter() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let proj = tmp.path().join("project");
    std::fs::create_dir_all(&proj).unwrap();
    let bundle = home.join("replays/mcp-replay.json");
    let escaped_bundle = tmp.path().join("escaped-replay.json");
    let bin = example_adapter().to_str().unwrap();

    // 1. Default `geo mcp serve` (without --allow-adapter) refuses adapter execution.
    {
        let mut child = Command::new(env!("CARGO_BIN_EXE_geo"))
            .args(["--home", home.to_str().unwrap(), "mcp", "serve"])
            .current_dir(&proj)
            .env_remove("GEO_MCP_ALLOW_ADAPTERS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut rpc = |id: u64, method: &str, params: J| -> J {
            writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).unwrap();
            stdin.flush().unwrap();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let v: J = serde_json::from_str(line.trim()).unwrap();
                if v.get("id") == Some(&json!(id)) {
                    return v;
                }
            }
        };
        let _ = rpc(1, "initialize", json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}));
        let refused_try = rpc(
            2,
            "tools/call",
            json!({
                "name": "try_fault",
                "arguments": {"adapter": [bin, "-mode=race"]}
            }),
        );
        assert_eq!(refused_try["result"]["isError"], true, "{refused_try}");
        assert!(
            refused_try["result"]["structuredContent"]["summary"].as_str().unwrap().contains("--allow-adapter"),
            "{refused_try}"
        );
        let refused_fix = rpc(
            3,
            "tools/call",
            json!({
                "name": "check_fix",
                "arguments": {"adapter": [bin, "-mode=clean"]}
            }),
        );
        assert_eq!(refused_fix["result"]["isError"], true, "{refused_fix}");
        drop(stdin);
        let _ = child.wait();
    }

    // 2. `geo mcp serve --allow-adapter <bin>` allows only the allowlisted binary and confines paths.
    let mut child = Command::new(env!("CARGO_BIN_EXE_geo"))
        .args(["--home", home.to_str().unwrap(), "mcp", "serve", "--allow-adapter", bin])
        .current_dir(&proj)
        .env_remove("GEO_MCP_ALLOW_ADAPTERS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    let mut next_id = 1u64;
    let mut rpc = |method: &str, params: J| -> J {
        let id = next_id;
        next_id += 1;
        writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).unwrap();
        stdin.flush().unwrap();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let v: J = serde_json::from_str(line.trim()).unwrap();
            if v.get("id") == Some(&json!(id)) {
                return v;
            }
        }
    };

    let init = rpc("initialize", json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}));
    assert!(init["result"]["protocolVersion"].is_string(), "{init}");

    // Unallowlisted binary is refused even when another binary is allowlisted.
    let bad_bin = rpc(
        "tools/call",
        json!({
            "name": "try_fault",
            "arguments": {"adapter": ["/bin/sh", "-c", "exit 0"]}
        }),
    );
    assert_eq!(bad_bin["result"]["isError"], true, "{bad_bin}");

    // Path-escaping save_replay (outside .geometer/ and home) and `..` traversal are refused.
    for bad_path in [escaped_bundle.to_str().unwrap(), ".geometer/../escape.json", "/etc/geometer-nope.json"] {
        let bad_save = rpc(
            "tools/call",
            json!({
                "name": "try_fault",
                "arguments": {
                    "adapter": [bin, "-mode=race", "-extra=2"],
                    "save_replay": bad_path
                }
            }),
        );
        assert_eq!(bad_save["result"]["isError"], true, "expected refusal for {bad_path}: {bad_save}");
        assert!(!escaped_bundle.exists());
    }

    // try_fault with allowlisted adapter + confined save_replay -> finds violation & saves replay bundle.
    let try_res = rpc(
        "tools/call",
        json!({
            "name": "try_fault",
            "arguments": {
                "adapter": [bin, "-mode=race", "-extra=2"],
                "strategy": "dpor",
                "trials": 32,
                "shrink": true,
                "save_replay": bundle.to_str().unwrap()
            }
        }),
    );
    let r = &try_res["result"];
    assert_eq!(r["isError"], false, "{try_res}");
    assert_eq!(r["structuredContent"]["cell"], "broke", "{try_res}");
    assert!(bundle.exists());

    // Path-escaping bundle in check_fix is refused.
    std::fs::copy(&bundle, &escaped_bundle).unwrap();
    let bad_bundle = rpc(
        "tools/call",
        json!({
            "name": "check_fix",
            "arguments": {
                "adapter": [bin, "-mode=race", "-extra=2"],
                "bundle": escaped_bundle.to_str().unwrap()
            }
        }),
    );
    assert_eq!(bad_bundle["result"]["isError"], true, "{bad_bundle}");

    // check_fix with buggy adapter + confined bundle -> reproduced.
    let fix1 = rpc(
        "tools/call",
        json!({
            "name": "check_fix",
            "arguments": {
                "adapter": [bin, "-mode=race", "-extra=2"],
                "bundle": bundle.to_str().unwrap()
            }
        }),
    );
    assert_eq!(fix1["result"]["isError"], false, "{fix1}");
    assert_eq!(fix1["result"]["structuredContent"]["verdict"], "reproduced", "{fix1}");

    // check_fix with clean (fixed) adapter + confined bundle -> no_longer_reproduced.
    let fix2 = rpc(
        "tools/call",
        json!({
            "name": "check_fix",
            "arguments": {
                "adapter": [bin, "-mode=clean", "-extra=2"],
                "bundle": bundle.to_str().unwrap()
            }
        }),
    );
    assert_eq!(fix2["result"]["isError"], false, "{fix2}");
    assert_eq!(fix2["result"]["structuredContent"]["verdict"], "no_longer_reproduced", "{fix2}");

    drop(stdin);
    let _ = child.wait();
}
