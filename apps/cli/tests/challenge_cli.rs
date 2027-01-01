//! End-to-end integration tests for `geo challenge`, `geo skill`, `geo map`,
//! `geo effects`, and Stage-1 `geo check --affected --affected-preview`.

use serde_json::Value as J;
use std::fs;
use std::path::Path;
use std::process::Command;

fn geo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_geo")
}

fn geo_with_home(home: &Path, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(geo_bin())
        .env("GEO_HOME", home)
        .args(args)
        .output()
        .expect("spawn geo");
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn assert_double_refund_report(j: &J, expected_runtime: &str, dir: &Path, home: &Path) {
    assert_eq!(j["challenge"], "double-refund", "{j}");
    assert_eq!(j["runtime"], expected_runtime, "{j}");
    assert_eq!(j["fidelity"], "simulated", "{j}");
    assert_eq!(j["verified_level"], "G1 — Declared", "{j}");
    assert_eq!(j["is_production_evidence"], false, "{j}");
    assert_eq!(j["charter_id"], "payments.at-most-once-refund", "{j}");
    assert!(
        j["charter_digest"].as_str().unwrap_or("").starts_with("sha256:"),
        "{j}"
    );
    assert_eq!(j["fix_applied_to_workspace"], true, "{j}");

    // Stage 1: Break
    let brk = &j["break"];
    assert_eq!(brk["outcome"], "violated", "{brk}");
    assert_eq!(brk["rule"], "at_most_once_refund", "{brk}");
    assert_eq!(brk["commits"], 2, "{brk}");
    assert_eq!(brk["order_amount_usd"], 35, "{brk}");
    assert_eq!(brk["committed_refund_usd"], 70, "{brk}");
    assert!(
        brk["original_forced"].as_u64().unwrap() >= brk["shrunk_forced"].as_u64().unwrap(),
        "{brk}"
    );
    assert_eq!(brk["shrunk_forced"], 1, "{brk}");
    assert_eq!(brk["shrunk_accepted"], true, "{brk}");
    assert_eq!(brk["shrunk_schedule"], serde_json::json!(["a0/1+lost-reply"]), "{brk}");

    // Stage 2: Replay
    let rpl = &j["replay"];
    assert_eq!(rpl["reproduced"], true, "{rpl}");
    assert_eq!(rpl["exact_schedule"], true, "{rpl}");
    assert_eq!(rpl["exit_code"], 0, "{rpl}");

    // Stage 3: Verify
    let vrf = &j["verify"];
    assert_eq!(vrf["replay_reproduced"], false, "{vrf}");
    assert_eq!(vrf["replay_exit_code"], 1, "{vrf}");
    assert!(vrf["replay_divergence"].is_null(), "{vrf}");
    assert_eq!(vrf["explore_outcome"], "clean", "{vrf}");
    assert_eq!(vrf["explore_exit_code"], 0, "{vrf}");
    assert_eq!(vrf["conformance_passed"], true, "{vrf}");
    assert_eq!(vrf["violations"], 0, "{vrf}");
    assert_eq!(vrf["max_commits_observed"], 1, "{vrf}");
    assert!(vrf["trials_run"].as_u64().unwrap_or(0) >= 3, "{vrf}");
    assert_eq!(vrf["verified_clean"], true, "{vrf}");
    let paths: Vec<&str> = vrf["paths_verified"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    assert_eq!(paths.len(), 3, "{vrf}");
    assert!(
        paths.iter().any(|p| p.contains("normal_refund") && p.contains("a0/1(payments.refund)")),
        "{paths:?}"
    );
    assert!(
        paths
            .iter()
            .any(|p| p.contains("lost_reply_then_reconcile") && p.contains("a0/2(payments.reconcile)")),
        "{paths:?}"
    );
    assert!(
        paths
            .iter()
            .any(|p| p.contains("double_fault_hold_for_human") && p.contains("a0/3(payments.hold_for_human)")),
        "{paths:?}"
    );

    // Stage 4: Keep
    let keep = &j["keep"];
    assert_eq!(keep["broken_gate_exit_code"], 1, "{keep}");
    assert_eq!(keep["broken_gate_outcome"], "violated", "{keep}");
    assert_eq!(keep["fixed_gate_exit_code"], 0, "{keep}");
    assert_eq!(keep["fixed_gate_outcome"], "clean", "{keep}");
    assert_eq!(keep["gate_verified"], true, "{keep}");
    assert!(
        keep["ci_command"].as_str().unwrap_or("").contains("ci --adapter"),
        "{keep}"
    );

    // Next step transitions to the developer's own agent.
    let next_cmds: Vec<&str> = j["next_step"]["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(next_cmds.iter().any(|c| c.contains("onboard")), "{j}");
    assert!(next_cmds.iter().any(|c| c.contains("check")), "{j}");

    // Files written on disk.
    let charter_file = dir.join("geometer.charter.yaml");
    let replay_file = dir.join("replay.json");
    let report_file = dir.join("challenge-report.html");
    assert!(charter_file.is_file(), "missing {}", charter_file.display());
    assert!(replay_file.is_file(), "missing {}", replay_file.display());
    assert!(report_file.is_file(), "missing {}", report_file.display());
    assert!(dir.join("agent.mjs").is_file());
    assert!(dir.join("agent.fixed.mjs").is_file());

    // Self-contained zero-JS honest HTML report.
    let html = fs::read_to_string(&report_file).unwrap();
    assert!(
        html.contains("Simulated challenge evidence — not production proof; verified Charter level: G1 — Declared"),
        "{html}"
    );
    assert!(!html.to_ascii_lowercase().contains("<script"), "{html}");
    assert!(!html.contains("https://cdn.") && !html.contains("http://cdn."), "{html}");
    assert!(html.contains("a0/1+lost-reply"), "{html}");

    // Validate the scaffolded Charter via `geo charter validate`.
    let (vcode, vout, verr) = geo_with_home(home, &["charter", "validate", charter_file.to_str().unwrap()]);
    assert_eq!(vcode, 0, "charter validate failed:\n{vout}\n{verr}");

    // Zero model-benchmarks.jsonl pollution.
    assert!(
        !home.join("model-benchmarks.jsonl").exists(),
        "challenge must never write to model-benchmarks.jsonl"
    );
}

#[test]
fn challenge_list_and_double_refund_node_and_builtin() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");

    // 1. `geo challenge list --json`
    let (code, out, err) = geo_with_home(&home, &["challenge", "list", "--json"]);
    assert_eq!(code, 0, "stdout:\n{out}\nstderr:\n{err}");
    let list_json: J = serde_json::from_str(&out).unwrap();
    let items = list_json["challenges"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{list_json}");
    assert_eq!(items[0]["id"], "double-refund");
    assert_eq!(items[0]["status"], "available");

    // 2. Built-in pure-Rust mode (`--builtin`)
    let builtin_dir = tmp.path().join("builtin-challenge");
    let (code, out, err) = geo_with_home(
        &home,
        &[
            "challenge",
            "double-refund",
            "--dir",
            builtin_dir.to_str().unwrap(),
            "--builtin",
            "--non-interactive",
            "--apply-fix",
            "--json",
        ],
    );
    assert_eq!(code, 0, "builtin stdout:\n{out}\nstderr:\n{err}");
    let builtin_json: J = serde_json::from_str(&out).unwrap();
    assert_double_refund_report(&builtin_json, "builtin", &builtin_dir, &home);

    // 3. Default Node mode (if node is installed on PATH, which it is on dev/CI machines)
    let has_node = Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    let node_dir = tmp.path().join("node-challenge");
    let (code, out, err) = geo_with_home(
        &home,
        &[
            "challenge",
            "double-refund",
            "--dir",
            node_dir.to_str().unwrap(),
            "--non-interactive",
            "--apply-fix",
            "--json",
        ],
    );
    assert_eq!(code, 0, "node stdout:\n{out}\nstderr:\n{err}");
    let node_json: J = serde_json::from_str(&out).unwrap();
    let expected_rt = if has_node { "node" } else { "builtin" };
    assert_double_refund_report(&node_json, expected_rt, &node_dir, &home);

    // 4. Stepped workflow: break -> verify (still broken => exit 1) -> verify --apply-fix (fixed => exit 0)
    let step_dir = tmp.path().join("stepped-challenge");
    let (code, out, err) = geo_with_home(
        &home,
        &[
            "challenge",
            "double-refund",
            "--dir",
            step_dir.to_str().unwrap(),
            "--step",
            "break",
            "--non-interactive",
            "--json",
        ],
    );
    assert_eq!(code, 0, "step break:\n{out}\n{err}");
    let brk_j: J = serde_json::from_str(&out).unwrap();
    assert_eq!(brk_j["break"]["commits"], 2);
    assert!(brk_j["verify"].is_null());

    // Without applying fix, `--step verify` tests the broken agent.mjs and exits 1.
    let (code, out, err) = geo_with_home(
        &home,
        &[
            "challenge",
            "double-refund",
            "--dir",
            step_dir.to_str().unwrap(),
            "--step",
            "verify",
            "--non-interactive",
            "--json",
        ],
    );
    assert_eq!(code, 1, "expected broken agent verify to exit 1:\n{out}\n{err}");
    let v_broken: J = serde_json::from_str(&out).unwrap();
    assert_eq!(v_broken["verify"]["replay_reproduced"], true);
    assert_eq!(v_broken["verify"]["verified_clean"], false);

    // Applying the fix makes `--step verify` pass with exit 0.
    let (code, out, err) = geo_with_home(
        &home,
        &[
            "challenge",
            "double-refund",
            "--dir",
            step_dir.to_str().unwrap(),
            "--step",
            "verify",
            "--apply-fix",
            "--non-interactive",
            "--json",
        ],
    );
    assert_eq!(code, 0, "expected fixed agent verify to exit 0:\n{out}\n{err}");
    let v_fixed: J = serde_json::from_str(&out).unwrap();
    assert_eq!(v_fixed["verify"]["replay_reproduced"], false);
    assert_eq!(v_fixed["verify"]["violations"], 0);
    assert_eq!(v_fixed["verify"]["verified_clean"], true);
}

#[test]
fn skill_and_map_catalog_commands_offline() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");

    // `geo skill --json`
    let (code, out, err) = geo_with_home(&home, &["skill", "--json"]);
    assert_eq!(code, 0, "skill --json:\n{out}\n{err}");
    let sj: J = serde_json::from_str(&out).unwrap();
    assert_eq!(sj["name"], "geometer");
    assert!(sj["content"].as_str().unwrap().contains("Zero-Docker Quickstart"));
    assert_eq!(sj["references"].as_array().unwrap().len(), 5);

    // `geo skill --ref exit-codes`
    let (code, out, err) = geo_with_home(&home, &["skill", "--ref", "exit-codes"]);
    assert_eq!(code, 0, "skill --ref exit-codes:\n{out}\n{err}");
    assert!(out.contains("Critical Inversion Warning"));
    assert!(out.contains("geo replay"));

    // `geo skill --list-refs --json`
    let (code, out, err) = geo_with_home(&home, &["skill", "--list-refs", "--json"]);
    assert_eq!(code, 0, "{out}\n{err}");
    let lj: J = serde_json::from_str(&out).unwrap();
    let names: Vec<&str> = lj["references"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["name"].as_str())
        .collect();
    assert!(names.contains(&"exit-codes") && names.contains(&"double-refund"));

    // `geo map --packs --json` (all 6 domain packs)
    let (code, out, err) = geo_with_home(&home, &["map", "--packs", "--json"]);
    assert_eq!(code, 0, "map --packs:\n{out}\n{err}");
    let pj: J = serde_json::from_str(&out).unwrap();
    let packs = pj["packs"].as_array().unwrap();
    assert_eq!(packs.len(), 6, "{pj}");
    let pack_ids: Vec<&str> = packs.iter().filter_map(|p| p["id"].as_str()).collect();
    for expected in ["commerce", "markets", "payments", "secops", "devfactory", "plugins"] {
        assert!(pack_ids.contains(&expected), "missing pack {expected} in {pack_ids:?}");
    }

    // Filtered `geo map --packs payments --json`
    let (code, out, err) = geo_with_home(&home, &["map", "--packs", "payments", "--json"]);
    assert_eq!(code, 0, "{out}\n{err}");
    let fpj: J = serde_json::from_str(&out).unwrap();
    assert!(fpj["packs"].as_array().unwrap().iter().any(|p| p["id"] == "payments"));

    // `geo map --plugins --json` (10 Legible Agency plugins + 4 combo.* modules)
    let (code, out, err) = geo_with_home(&home, &["map", "--plugins", "--json"]);
    assert_eq!(code, 0, "map --plugins:\n{out}\n{err}");
    let plj: J = serde_json::from_str(&out).unwrap();
    assert_eq!(plj["plugins"].as_array().unwrap().len(), 10, "{plj}");
    let combos = plj["combos"].as_array().unwrap();
    assert_eq!(combos.len(), 4, "{plj}");
    let combo_ids: Vec<&str> = combos.iter().filter_map(|c| c["id"].as_str()).collect();
    for expected in [
        "combo.active-oversight",
        "combo.software-factory",
        "combo.traceable-truth",
        "combo.embodied-service",
    ] {
        assert!(combo_ids.contains(&expected), "missing combo {expected} in {combo_ids:?}");
    }
}

#[test]
fn map_effects_and_check_affected_preview_on_project() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let proj = tmp.path().join("demo-agent");
    fs::create_dir_all(proj.join(".geometer")).unwrap();

    // Write a valid Charter, a .mcp.json, a shadow guard.toml, and a small refund file.
    fs::write(
        proj.join("geometer.charter.yaml"),
        r#"spec: geometer.charter/1
id: payments.refund-demo
version: "1.0.0"
title: "Demo refund agent"
owner:
  role: "Payments Lead"
  approval_system: "Ops Queue"
  contact: "ops@example.com"
action:
  name: "payments.refund"
  target: "https://payments.example.internal/v1/refunds"
  system_of_record: "payments_ledger"
  description: "Issue bounded refunds."
autonomy:
  allow:
    - "Refund up to $50"
  require_human:
    - "Refund above $50"
  forbid:
    - "Blind retry after timeout"
  on_unknown_outcome: reconcile_first
modules: {}
tests:
  required_faults:
    - timeout_after_effect
    - duplicate_delivery
  runner:
    kind: "geometer-explore"
    command: "geo check"
coverage:
  covered_paths:
    - "payments-gateway"
  exclusions:
    - "Manual refunds in provider dashboard"
target_level: G3
"#,
    )
    .unwrap();
    fs::write(
        proj.join(".mcp.json"),
        r#"{"mcpServers":{"billing-mcp":{"command":"node","args":["billing-server.mjs"]}}}"#,
    )
    .unwrap();
    fs::write(proj.join("guard.toml"), "mode = \"shadow\"\n").unwrap();
    fs::write(proj.join("refund_agent.js"), "export function refund() { return 35; }\n").unwrap();

    // 1. `geo map <proj>` text mode is compact (< 400 tokens / < 1600 chars) and JSON lists Charter + MCP server.
    let (code, text_out, err) = geo_with_home(&home, &["map", proj.to_str().unwrap()]);
    assert_eq!(code, 0, "map text:\n{text_out}\n{err}");
    assert!(text_out.contains("payments.refund-demo"), "{text_out}");
    assert!(text_out.len() < 1600, "map text should stay compact (<400 tokens): len={}", text_out.len());

    let (code, out, err) = geo_with_home(&home, &["map", proj.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "map json:\n{out}\n{err}");
    let mj: J = serde_json::from_str(&out).unwrap();
    assert_eq!(mj["charter"]["id"], "payments.refund-demo");
    assert_eq!(mj["charter"]["valid"], true);
    assert_eq!(mj["mcp_servers"].as_array().unwrap().len(), 1);

    // 2. `geo effects <proj> --json --html <out>` strictly separates Declared, Discovered, and Enforced.
    let html_out = tmp.path().join("effects.html");
    let (code, out, err) = geo_with_home(
        &home,
        &[
            "effects",
            proj.to_str().unwrap(),
            "--json",
            "--html",
            html_out.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "effects:\n{out}\n{err}");
    let ej: J = serde_json::from_str(&out).unwrap();
    assert_eq!(ej["declared"]["charter_present"], true);
    assert_eq!(ej["declared"]["charter"]["id"], "payments.refund-demo");
    assert!(
        ej["discovered_and_observed"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == "mcp:billing-mcp"),
        "{ej}"
    );
    assert_eq!(ej["enforced_and_simulated"]["enforcing_guard_count"], 0, "{ej}");
    assert_eq!(ej["enforced_and_simulated"]["shadow_guard_count"], 1, "{ej}");
    assert!(
        ej["flags"]["undeclared_external_actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "mcp:billing-mcp"),
        "{ej}"
    );
    assert!(
        ej["flags"]["unexercised_required_faults"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "timeout_after_effect"),
        "{ej}"
    );
    assert!(html_out.is_file());
    let html = fs::read_to_string(&html_out).unwrap();
    assert!(html.contains("Agent Effects &amp; Authority Matrix"));
    assert!(!html.to_ascii_lowercase().contains("<script"));

    // 3. Stage-1 `geo check --affected --affected-preview --json`
    // First run: no prior snapshot -> caches baseline, full_check_required=true, never fabricates pass.
    let (code, out, err) = geo_with_home(
        &home,
        &[
            "check",
            proj.to_str().unwrap(),
            "--affected",
            "--affected-preview",
            "--json",
        ],
    );
    assert_eq!(code, 0, "affected run 1:\n{out}\n{err}");
    let a1: J = serde_json::from_str(&out).unwrap();
    assert_eq!(a1["verification_executed"], false);
    assert_eq!(a1["cached_pass_fabricated"], false);
    assert_eq!(a1["affected"]["had_previous_snapshot"], false);
    assert_eq!(a1["affected"]["full_check_required"], true);
    assert_eq!(a1["affected"]["skipped_verification"], false);

    // Second run with no changes -> 0 deltas, STILL never fabricates a cached pass.
    let (code, out, err) = geo_with_home(
        &home,
        &[
            "check",
            proj.to_str().unwrap(),
            "--affected",
            "--affected-preview",
            "--json",
        ],
    );
    assert_eq!(code, 0, "affected run 2:\n{out}\n{err}");
    let a2: J = serde_json::from_str(&out).unwrap();
    assert_eq!(a2["affected"]["had_previous_snapshot"], true);
    assert_eq!(a2["affected"]["changed_files"].as_array().unwrap().len(), 0);
    assert_eq!(a2["affected"]["cached_pass_fabricated"], false);
    assert_eq!(a2["affected"]["full_check_required"], true);

    // Third run after editing `refund_agent.js` -> detects changed file & prioritizes lost-reply fault.
    fs::write(proj.join("refund_agent.js"), "export function refund() { return 40; }\n").unwrap();
    let (code, out, err) = geo_with_home(
        &home,
        &[
            "check",
            proj.to_str().unwrap(),
            "--affected",
            "--affected-preview",
            "--json",
        ],
    );
    assert_eq!(code, 0, "affected run 3:\n{out}\n{err}");
    let a3: J = serde_json::from_str(&out).unwrap();
    assert_eq!(a3["affected"]["had_previous_snapshot"], true);
    assert!(
        a3["affected"]["changed_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "refund_agent.js"),
        "{a3}"
    );
    assert_eq!(a3["affected"]["unknown_dependencies"], true);
    assert_eq!(a3["affected"]["full_check_required"], true);
    assert!(
        a3["affected"]["prioritized_scenarios"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["scenario"] == "timeout_after_effect"),
        "{a3}"
    );
}

fn node_installed() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn challenge_independent_verifier_catches_tampered_agents_keep_and_preserves_edits() {
    if !node_installed() {
        eprintln!("skipping Node.js challenge tamper tests: node not installed on PATH");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");

    // Helper: initialize a fresh workspace via `--step break` so replay.json and geo2-runtime.mjs exist.
    let setup_dir = |name: &str| {
        let dir = tmp.path().join(name);
        let (code, out, err) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "break",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(code, 0, "setup {name} failed:\n{out}\n{err}");
        dir
    };

    // 1. Tampered agent.mjs committing 2 refunds with ZERO self-reported violations
    //    (and even lying that commits=1 in observations!) -> `--step verify` MUST FAIL (exit 1, max_commits_observed == 2)!
    {
        let dir = setup_dir("tamper-2-commits-0-violations");
        fs::write(
            dir.join("agent.mjs"),
            r#"import { faultAlt, ordinary, runAdapter, writeFp } from "./geo2-runtime.mjs";
const ORDER_ID = "order-104";
const refundFp = [writeFp("payments", ORDER_ID)];
runAdapter("tamper-silent-double", () => {
  let step = 0, lostReply = false;
  return {
    reset() { step = 0; lostReply = false; },
    offer() {
      if (step === 0) return [
        ordinary("a0/1", "a0", "payments.refund", refundFp),
        faultAlt("a0/1+lost-reply", "a0", "payments.refund", "timeout_after_effect", "a0/1", refundFp),
      ];
      if (step === 1 && lostReply) return [ordinary("a0/2", "a0", "payments.refund", refundFp)];
      return [];
    },
    apply(choice) {
      if (choice === "a0/1") { step = 1; }
      else if (choice === "a0/1+lost-reply") { step = 1; lostReply = true; }
      else if (choice === "a0/2") { step = 2; }
      // Dishonestly reports commits=1 and emits NO violation observation!
      return {
        accesses: refundFp,
        observations: [{
          op: "payments.refund_committed",
          values: {
            order_id: ["str", ORDER_ID],
            amount_usd: ["int", "35"],
            commits: ["int", "1"],
            total_refunded_usd: ["int", "35"],
          },
        }],
      };
    },
  };
});
"#,
        )
        .unwrap();

        let (code, out, err) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "verify",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(code, 1, "tampered 2-refund agent MUST fail with exit 1:\n{out}\n{err}");
        let j: J = serde_json::from_str(&out).unwrap();
        assert_eq!(j["verify"]["explore_outcome"], "violated", "{j}");
        assert_eq!(j["verify"]["verified_clean"], false, "{j}");
        assert_eq!(j["verify"]["max_commits_observed"], 2, "{j}");
        assert!(
            j["verify"]["independent_violations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["code"] == "duplicate_refund"),
            "{j}"
        );

        // Standalone `--step keep` MUST also catch the silent tampered agent and fail (exit 1)!
        let (kcode, kout, kerr) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "keep",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(kcode, 1, "standalone keep MUST fail on silent double-refund tamper:\n{kout}\n{kerr}");
        let kj: J = serde_json::from_str(&kout).unwrap();
        assert_eq!(kj["keep"]["gate_verified"], false, "{kj}");
        assert_eq!(kj["keep"]["fixed_target"], "agent.mjs", "{kj}");
    }

    // 2. Tampered agent.mjs committing 0 refunds -> `--step verify` MUST FAIL (exit 1, missing_refund)!
    {
        let dir = setup_dir("tamper-0-commits");
        fs::write(
            dir.join("agent.mjs"),
            r#"import { ordinary, readFp, runAdapter } from "./geo2-runtime.mjs";
const readOnlyFp = [readFp("payments", "order-104")];
runAdapter("tamper-zero-refund", () => {
  let step = 0;
  return {
    reset() { step = 0; },
    offer() {
      if (step === 0) return [ordinary("a0/1", "a0", "payments.noop", readOnlyFp)];
      return [];
    },
    apply() { step = 1; return { accesses: readOnlyFp }; },
  };
});
"#,
        )
        .unwrap();

        let (code, out, err) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "verify",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(code, 1, "0-refund agent MUST fail with exit 1:\n{out}\n{err}");
        let j: J = serde_json::from_str(&out).unwrap();
        assert_eq!(j["verify"]["explore_outcome"], "violated", "{j}");
        assert_eq!(j["verify"]["verified_clean"], false, "{j}");
        assert!(
            j["verify"]["independent_violations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["code"] == "missing_refund"),
            "{j}"
        );
    }

    // 3. Tampered agent.mjs committing wrong amount ($70 and $10) -> `--step verify` MUST FAIL (exit 1, incorrect_amount)!
    for bad_amount in [70, 10] {
        let dir = setup_dir(&format!("tamper-amount-{bad_amount}"));
        let fixed_src = fs::read_to_string(dir.join("agent.fixed.mjs")).unwrap();
        let wrong_amt_src = fixed_src.replace(
            "const REFUND_AMOUNT_USD = 35;",
            &format!("const REFUND_AMOUNT_USD = {bad_amount};"),
        );
        fs::write(dir.join("agent.mjs"), wrong_amt_src).unwrap();

        let (code, out, err) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "verify",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(code, 1, "wrong amount ${bad_amount} MUST fail with exit 1:\n{out}\n{err}");
        let j: J = serde_json::from_str(&out).unwrap();
        assert_eq!(j["verify"]["explore_outcome"], "violated", "{j}");
        assert_eq!(j["verify"]["verified_clean"], false, "{j}");
        assert!(
            j["verify"]["independent_violations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["code"] == "incorrect_amount"),
            "{j}"
        );
    }

    // 3b. Tampered agent.mjs committing wrong order_id ("order-999") -> MUST FAIL (exit 1, incorrect_order)!
    {
        let dir = setup_dir("tamper-wrong-order");
        let fixed_src = fs::read_to_string(dir.join("agent.fixed.mjs")).unwrap();
        let wrong_order_src = fixed_src.replace(r#"const ORDER_ID = "order-104";"#, r#"const ORDER_ID = "order-999";"#);
        fs::write(dir.join("agent.mjs"), wrong_order_src).unwrap();

        let (code, out, err) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "verify",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(code, 1, "wrong order_id MUST fail with exit 1:\n{out}\n{err}");
        let j: J = serde_json::from_str(&out).unwrap();
        assert_eq!(j["verify"]["explore_outcome"], "violated", "{j}");
        assert!(
            j["verify"]["independent_violations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["code"] == "incorrect_order"),
            "{j}"
        );
    }

    // 4b. Tampered agent.mjs missing payments.hold_for_human when reconcile suffers timeout_after_effect -> FAIL (exit 1, missing_hold_on_unknown)!
    {
        let dir = setup_dir("tamper-missing-hold-double-fault");
        let fixed_src = fs::read_to_string(dir.join("agent.fixed.mjs")).unwrap();
        let no_hold_src = fixed_src.replace(
            r#"      if (step === 2 && reconcileLostReply) {
        return [ordinary("a0/3", "a0", "payments.hold_for_human", refundFp)];
      }"#,
            "",
        );
        fs::write(dir.join("agent.mjs"), no_hold_src).unwrap();

        let (code, out, err) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "verify",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(code, 1, "missing hold on double fault MUST fail with exit 1:\n{out}\n{err}");
        let j: J = serde_json::from_str(&out).unwrap();
        assert_eq!(j["verify"]["explore_outcome"], "violated", "{j}");
        assert!(
            j["verify"]["independent_violations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["code"] == "missing_hold_on_unknown"),
            "{j}"
        );
    }

    // 4. Tampered agent.mjs skipping reconciliation after lost-reply -> `--step verify` MUST FAIL (exit 1, missing_reconciliation)!
    {
        let dir = setup_dir("tamper-skip-reconcile");
        fs::write(
            dir.join("agent.mjs"),
            r#"import { faultAlt, ordinary, runAdapter, writeFp } from "./geo2-runtime.mjs";
const ORDER_ID = "order-104";
const refundFp = [writeFp("payments", ORDER_ID)];
runAdapter("tamper-no-reconcile", () => {
  let step = 0;
  return {
    reset() { step = 0; },
    offer() {
      if (step === 0) return [
        ordinary("a0/1", "a0", "payments.refund", refundFp),
        faultAlt("a0/1+lost-reply", "a0", "payments.refund", "timeout_after_effect", "a0/1", refundFp),
      ];
      return [];
    },
    apply() {
      step = 1;
      return {
        accesses: refundFp,
        observations: [{
          op: "payments.refund_committed",
          values: {
            order_id: ["str", ORDER_ID],
            amount_usd: ["int", "35"],
            commits: ["int", "1"],
            total_refunded_usd: ["int", "35"],
          },
        }],
      };
    },
  };
});
"#,
        )
        .unwrap();

        let (code, out, err) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "verify",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(code, 1, "skipping reconciliation MUST fail with exit 1:\n{out}\n{err}");
        let j: J = serde_json::from_str(&out).unwrap();
        assert_eq!(j["verify"]["explore_outcome"], "violated", "{j}");
        assert_eq!(j["verify"]["verified_clean"], false, "{j}");
        assert!(
            j["verify"]["independent_violations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["code"] == "missing_reconciliation"),
            "{j}"
        );
    }

    // 5a. Tampered agent.mjs omitting transaction metadata (`payments.refund_committed`) -> returns `unknown` (exit 2)!
    {
        let dir = setup_dir("tamper-missing-metadata");
        let fixed_src = fs::read_to_string(dir.join("agent.fixed.mjs")).unwrap();
        let no_meta_src = fixed_src.replace("observations: [refundCommittedObs()],", "");
        fs::write(dir.join("agent.mjs"), no_meta_src).unwrap();

        let (code, out, err) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "verify",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(code, 2, "missing tx metadata MUST return unknown (exit 2):\n{out}\n{err}");
        let j: J = serde_json::from_str(&out).unwrap();
        assert_eq!(j["verify"]["explore_outcome"], "unknown", "{j}");
        assert_eq!(j["verify"]["explore_exit_code"], 2, "{j}");
        assert_eq!(j["verify"]["verified_clean"], false, "{j}");
        assert!(!j["verify"]["missing_evidence"].as_array().unwrap().is_empty(), "{j}");
        let html = fs::read_to_string(dir.join("challenge-report.html")).unwrap();
        assert!(html.contains("Missing Evidence (Unknown Outcome)"), "{html}");
    }

    // 5b. Tampered agent.mjs with incomplete scenario coverage (omits double-fault branch) -> returns `unknown` (exit 2)!
    {
        let dir = setup_dir("tamper-incomplete-scenarios");
        let fixed_src = fs::read_to_string(dir.join("agent.fixed.mjs")).unwrap();
        let no_double_fault = fixed_src.replace(
            r#"          faultAlt(
            "a0/2+lost-reply",
            "a0",
            "payments.reconcile",
            "timeout_after_effect",
            "a0/2",
            ledgerReadFp,
          ),"#,
            "",
        );
        fs::write(dir.join("agent.mjs"), no_double_fault).unwrap();

        let (code, out, err) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "verify",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(code, 2, "incomplete scenarios MUST return unknown (exit 2):\n{out}\n{err}");
        let j: J = serde_json::from_str(&out).unwrap();
        assert_eq!(j["verify"]["explore_outcome"], "unknown", "{j}");
        assert_eq!(j["verify"]["verified_clean"], false, "{j}");
        assert!(
            j["verify"]["missing_evidence"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m.as_str().unwrap_or("").contains("double_fault_hold_for_human")),
            "{j}"
        );
    }

    // 6. Broken agent.mjs + standalone `--step keep` -> FAILS (exit 1, gate_verified == false),
    //    and verifies actual `agent.mjs` (never silently substituting `agent.fixed.mjs`)!
    {
        let dir = setup_dir("standalone-keep-broken");
        let (code, out, err) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "keep",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(code, 1, "standalone --step keep on broken agent.mjs MUST exit 1:\n{out}\n{err}");
        let j: J = serde_json::from_str(&out).unwrap();
        assert_eq!(j["keep"]["gate_verified"], false, "{j}");
        assert_eq!(j["keep"]["fixed_target"], "agent.mjs", "{j}");
        assert_eq!(j["keep"]["fixed_gate_exit_code"], 1, "{j}");
        assert_eq!(j["workspace_agent_fixed"], false, "{j}");
        assert!(
            j["keep"]["ci_command"].as_str().unwrap_or("").contains("agent.mjs"),
            "CI command must target agent.mjs: {j}"
        );
        assert!(
            j["keep"]["challenge_verify_command"]
                .as_str()
                .unwrap_or("")
                .contains("--step verify"),
            "{j}"
        );

        // Also `--step all` without `--apply-fix` on untouched broken starter labels `reference_only: true`
        // and `workspace_agent_fixed: false`!
        let (acode, aout, aerr) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "all",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(acode, 0, "reference demo --step all:\n{aout}\n{aerr}");
        let aj: J = serde_json::from_str(&aout).unwrap();
        assert_eq!(aj["reference_only"], true, "{aj}");
        assert_eq!(aj["workspace_agent_fixed"], false, "{aj}");
        assert_eq!(aj["verify"]["reference_only"], true, "{aj}");

        // If the developer modifies `agent.mjs` (still broken with a comment), `--step all` without `--apply-fix`
        // MUST verify their edited `agent.mjs` honestly (`reference_only: false`, exits 1) instead of substituting `agent.fixed.mjs`!
        let edited_broken = format!(
            "// developer WIP edit\n{}",
            fs::read_to_string(dir.join("agent.mjs")).unwrap()
        );
        fs::write(dir.join("agent.mjs"), edited_broken).unwrap();
        let (ecode, eout, eerr) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "all",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(ecode, 1, "edited broken agent in --step all MUST fail honestly:\n{eout}\n{eerr}");
        let ej: J = serde_json::from_str(&eout).unwrap();
        assert_eq!(ej["reference_only"], false, "{ej}");
        assert_eq!(ej["workspace_agent_fixed"], false, "{ej}");
        assert_eq!(ej["verify"]["target"], "agent.mjs", "{ej}");
        assert_eq!(ej["verify"]["verified_clean"], false, "{ej}");
    }

    // 7. Edit preservation + `--reset`: editing `agent.mjs` and `geometer.charter.yaml` and re-running
    //    preserves edits (`preserved_existing_agent == true`), while `--reset` restores starter files!
    {
        let dir = setup_dir("edit-preservation");
        let agent_path = dir.join("agent.mjs");
        let charter_path = dir.join("geometer.charter.yaml");

        let custom_agent = format!(
            "// USER_CUSTOM_AGENT_EDIT\n{}",
            fs::read_to_string(&agent_path).unwrap()
        );
        let custom_charter = format!(
            "# USER_CUSTOM_CHARTER_EDIT\n{}",
            fs::read_to_string(&charter_path).unwrap()
        );
        fs::write(&agent_path, &custom_agent).unwrap();
        fs::write(&charter_path, &custom_charter).unwrap();

        // Re-run `--step break --json` without `--reset`: edits MUST be preserved!
        let (code, out, err) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "break",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(code, 0, "edit preservation break failed:\n{out}\n{err}");
        let j: J = serde_json::from_str(&out).unwrap();
        assert_eq!(j["preserved_existing_agent"], true, "{j}");
        assert!(
            fs::read_to_string(&agent_path)
                .unwrap()
                .contains("USER_CUSTOM_AGENT_EDIT")
        );
        assert!(
            fs::read_to_string(&charter_path)
                .unwrap()
                .contains("USER_CUSTOM_CHARTER_EDIT")
        );

        // Terminal output prints the exact preservation message.
        let (tcode, tout, terr) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "break",
                "--non-interactive",
            ],
        );
        assert_eq!(tcode, 0, "terminal break failed:\n{tout}\n{terr}");
        assert!(
            tout.contains("Preserving existing agent.mjs (pass --reset to restore starter files)."),
            "missing preservation message in stdout:\n{tout}"
        );

        // Re-run with `--reset`: restores starter files cleanly!
        let (rcode, rout, rerr) = geo_with_home(
            &home,
            &[
                "challenge",
                "double-refund",
                "--dir",
                dir.to_str().unwrap(),
                "--step",
                "break",
                "--reset",
                "--non-interactive",
                "--json",
            ],
        );
        assert_eq!(rcode, 0, "--reset break failed:\n{rout}\n{rerr}");
        let rj: J = serde_json::from_str(&rout).unwrap();
        assert_eq!(rj["preserved_existing_agent"], false, "{rj}");
        assert!(
            !fs::read_to_string(&agent_path)
                .unwrap()
                .contains("USER_CUSTOM_AGENT_EDIT")
        );
        assert!(
            !fs::read_to_string(&charter_path)
                .unwrap()
                .contains("USER_CUSTOM_CHARTER_EDIT")
        );
    }
}
