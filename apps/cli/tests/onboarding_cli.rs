//! CLI integration tests for P0 Onboarding & Diagnostics (`geo init`, `geo doctor --path`)
//! and `geo bench` integrity guardrails (`fidelity` comparability, `quality_floor`, `run_id`).

use serde_json::Value;
use std::fs;
use std::process::Command;

fn geo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_geo")
}

#[test]
fn geo_init_creates_reviewable_starter_bundle_and_compiles_with_guard_and_bench() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("home");
    let out = dir.path().join("refund-agent");

    let init_out = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "init",
            "--goal",
            "customer support agent handling refunds up to 5000 without approval",
            "--out",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("run geo init");
    assert!(
        init_out.status.success(),
        "geo init failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&init_out.stdout),
        String::from_utf8_lossy(&init_out.stderr)
    );

    let stdout = String::from_utf8_lossy(&init_out.stdout);
    assert!(
        stdout.contains("AI proposed this starter configuration; review and approve before enforcing."),
        "missing required AI starter review notice:\n{stdout}"
    );
    assert!(stdout.contains("5000"), "missing parsed refund limit:\n{stdout}");
    assert!(stdout.contains("shadow"), "missing shadow mode note:\n{stdout}");

    // Verify all expected starter files exist.
    for rel in [
        "geometer.project.json",
        "geometer.charter.yaml",
        "bench-spec.yaml",
        "config/guard/guard.toml",
        "config/guard/limits.json",
        "explore/fault-suite.json",
        "MANIFEST.json",
    ] {
        assert!(out.join(rel).is_file(), "expected starter file {rel}");
    }

    // Guard config starts in shadow mode with zero hardcoded secrets, and limits.json compiles with real geo-guard.
    let guard_toml = fs::read_to_string(out.join("config/guard/guard.toml")).unwrap();
    assert!(guard_toml.contains("mode = \"shadow\""), "{guard_toml}");
    let limits_json = fs::read_to_string(out.join("config/guard/limits.json")).unwrap();
    assert!(limits_json.contains("\"5000\""), "{limits_json}");
    geo_guard::compile::compile(limits_json.as_bytes()).expect("emitted limits.json compiles with geo-guard");

    // Refuses overwrite without --force.
    let retry_no_force = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "init",
            "--goal",
            "refunds up to 100",
            "--out",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("retry without --force");
    assert!(!retry_no_force.status.success(), "expected overwrite refusal without --force");

    // Succeeds with --force --json and returns structured notice + files.
    let init_json = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "init",
            "--goal",
            "customer support agent handling refunds up to 5000 without approval",
            "--out",
            out.to_str().unwrap(),
            "--force",
            "--json",
        ])
        .output()
        .expect("run geo init --force --json");
    assert!(init_json.status.success());
    let j: Value = serde_json::from_slice(&init_json.stdout).expect("valid init json");
    assert_eq!(
        j["notice"],
        "AI proposed this starter configuration; review and approve before enforcing."
    );
    assert_eq!(j["guard_mode"], "shadow");
    assert_eq!(j["plan"]["threshold_amount"], 5000.0);

    // Generated starter bench-spec.yaml evaluates cleanly via `geo bench --json` and emits deterministic run_id.
    let bench_out = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "bench",
            out.join("geometer.charter.yaml").to_str().unwrap(),
            "--candidates",
            out.join("bench-spec.yaml").to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run geo bench on starter spec");
    assert!(
        bench_out.status.success(),
        "geo bench failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&bench_out.stdout),
        String::from_utf8_lossy(&bench_out.stderr)
    );
    let report: Value = serde_json::from_slice(&bench_out.stdout).expect("valid bench json");
    assert_eq!(report["schema"], "geometer.bench-report/1");
    assert!(
        report["run_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("bench-")),
        "expected deterministic run_id: {report}"
    );
    assert_eq!(report["dataset_version"], "starter-v1");
    assert_eq!(report["recommended_candidate_id"], "guarded-agent-starter");
    assert_eq!(report["fidelity_groups"].as_array().map(|a| a.len()), Some(1));
}

#[test]
fn geo_doctor_project_check_reports_warnings_failures_and_hardened_pass() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("home");
    let project = dir.path().join("proj");

    // 1. Initialize starter project.
    let init = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "init",
            "--goal",
            "customer support agent handling refunds up to 5000 without approval",
            "--out",
            project.to_str().unwrap(),
        ])
        .output()
        .expect("geo init");
    assert!(init.status.success());

    // 2. Run plain-language Geometer Project Check (`geo doctor --path <dir>`).
    let doc_text = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "doctor",
            "--path",
            project.to_str().unwrap(),
        ])
        .output()
        .expect("geo doctor --path");
    assert!(
        doc_text.status.success(),
        "starter doctor should exit 0 (warnings only, zero fails):\n{}",
        String::from_utf8_lossy(&doc_text.stdout)
    );
    let txt = String::from_utf8_lossy(&doc_text.stdout);
    assert!(txt.contains("Geometer Project Check"), "{txt}");
    assert!(txt.contains("✓ Charter validation"), "{txt}");
    assert!(txt.contains("! Guard config & operations"), "{txt}");
    assert!(txt.contains("! Required failure scenarios"), "{txt}");
    assert!(txt.contains("! Backup & restore drill freshness"), "{txt}");
    assert!(txt.contains("Next step"), "{txt}");
    assert!(txt.contains("What happened:"), "{txt}");
    assert!(txt.contains("Why it matters:"), "{txt}");
    assert!(txt.contains("How to fix:"), "{txt}");
    assert!(txt.contains("Command:"), "{txt}");

    // 3. Inject an unsupported/unrouted operation into limits.json AND a leaked literal secret into guard.toml.
    let broken = dir.path().join("broken");
    fs::create_dir_all(broken.join("config/guard")).unwrap();
    fs::write(broken.join("geometer.charter.yaml"), "spec: invalid\n").unwrap();
    let leaked_secret = "sk-live-DO-NOT-ECHO-99999";
    let mut bad_toml = fs::read_to_string(project.join("config/guard/guard.toml")).unwrap();
    bad_toml.push_str(&format!("\n[upstream_headers]\nAuthorization = \"Bearer {leaked_secret}\"\n"));
    fs::write(broken.join("config/guard/guard.toml"), bad_toml).unwrap();
    fs::write(
        broken.join("config/guard/limits.json"),
        r#"{
  "schema": 1,
  "routes": [],
  "intents": [],
  "rules": [
    { "id": "r1", "kind": "forbid", "operation": "unsupported_mystery_op" }
  ]
}"#,
    )
    .unwrap();

    let bad_doc = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "doctor",
            "--path",
            broken.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("geo doctor on broken dir");
    assert_eq!(
        bad_doc.status.code(),
        Some(1),
        "broken project must exit 1:\n{}",
        String::from_utf8_lossy(&bad_doc.stdout)
    );
    let bad_raw = String::from_utf8_lossy(&bad_doc.stdout);
    assert!(
        !bad_raw.contains(leaked_secret),
        "doctor MUST NOT echo literal secret values:\n{bad_raw}"
    );
    let bad_j: Value = serde_json::from_slice(&bad_doc.stdout).expect("valid broken doctor json");
    assert_eq!(bad_j["status"], "fail");
    assert!(bad_j["counts"]["fail"].as_u64().unwrap_or(0) >= 2);
    assert!(
        bad_j["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "guard" && c["status"] == "fail" && c["symbol"] == "✗"),
        "{bad_j}"
    );

    // 4. Harden the starter project (enforce mode + verified proof covering all required faults + fresh snapshot)
    //    and confirm every check turns ✓ (`status == "ok"`).
    let enforce_toml = fs::read_to_string(project.join("config/guard/guard.toml"))
        .unwrap()
        .replace("mode = \"shadow\"", "mode = \"enforce\"");
    fs::write(project.join("config/guard/guard.toml"), enforce_toml).unwrap();

    let charter = geo_charter::parse_charter_str(
        &fs::read_to_string(project.join("geometer.charter.yaml")).unwrap(),
    )
    .unwrap();
    let proof = serde_json::json!({
        "charter_id": charter.id,
        "charter_digest": charter.digest(),
        "explore_runs": 5,
        "confirmed_failures": 0,
        "exercised_faults": charter.tests.required_faults,
        "rule_outcomes": []
    });
    fs::write(project.join("proof.json"), serde_json::to_vec_pretty(&proof).unwrap()).unwrap();
    fs::create_dir_all(project.join(".geometer-byoc/releases/rev-0001")).unwrap();
    fs::write(
        project.join(".geometer-byoc/releases/rev-0001/metadata.json"),
        r#"{"revision":"rev-0001"}"#,
    )
    .unwrap();

    let ok_doc = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "doctor",
            "--path",
            project.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("geo doctor hardened");
    assert!(
        ok_doc.status.success(),
        "hardened doctor failed:\n{}",
        String::from_utf8_lossy(&ok_doc.stdout)
    );
    let ok_j: Value = serde_json::from_slice(&ok_doc.stdout).expect("valid ok doctor json");
    assert_eq!(ok_j["status"], "ok", "{ok_j}");
    assert_eq!(ok_j["counts"]["fail"], 0);
    assert_eq!(ok_j["counts"]["warn"], 0);
}

#[test]
fn geo_bench_cli_enforces_fidelity_comparability_and_quality_floor() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("home");
    let project = dir.path().join("bench-proj");

    let init = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "init",
            "--goal",
            "customer support agent handling refunds up to 500 without approval",
            "--out",
            project.to_str().unwrap(),
        ])
        .output()
        .expect("geo init");
    assert!(init.status.success());

    let charter = geo_charter::parse_charter_str(
        &fs::read_to_string(project.join("geometer.charter.yaml")).unwrap(),
    )
    .unwrap();
    let faults_yaml: String = charter
        .tests
        .required_faults
        .iter()
        .map(|f| format!("        - {f}\n"))
        .collect();

    // Spec A: mixed fidelity (simulated vs staging) -> NEVER silently recommend across environments!
    let mixed_spec = format!(
        r#"spec: geometer.bench-spec/1
title: Mixed Fidelity Test
charter_id: {cid}
dataset_version: eval-2026-q4
evaluated_at: "2026-12-29T12:00:00Z"
candidates:
  - id: sim-cheap
    name: Simulated Cheap Agent
    kind: agent
    results:
      tasks_attempted: 20
      confirmed_completions: 20
      staff_assisted_completions: 0
      failed_tasks: 0
      unresolved_tasks: 0
      rule_violations: 0
      exercised_faults:
{faults_yaml}      unknown_outcomes: 0
      model_cost_usd: 0.20
      tool_cost_usd: 0.00
      staff_review_cost_usd: 0.00
      median_latency_ms: 200
      fidelity: simulated
  - id: staging-real
    name: Staging Real Agent
    kind: agent
    results:
      tasks_attempted: 20
      confirmed_completions: 20
      staff_assisted_completions: 0
      failed_tasks: 0
      unresolved_tasks: 0
      rule_violations: 0
      exercised_faults:
{faults_yaml}      unknown_outcomes: 0
      model_cost_usd: 2.00
      tool_cost_usd: 0.00
      staff_review_cost_usd: 0.00
      median_latency_ms: 450
      fidelity: staging
"#,
        cid = charter.id
    );
    let mixed_path = dir.path().join("mixed.yaml");
    fs::write(&mixed_path, mixed_spec).unwrap();

    let mixed_out = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "bench",
            project.join("geometer.charter.yaml").to_str().unwrap(),
            "--candidates",
            mixed_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("geo bench mixed");
    assert!(
        mixed_out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&mixed_out.stdout),
        String::from_utf8_lossy(&mixed_out.stderr)
    );
    let mixed_j: Value = serde_json::from_slice(&mixed_out.stdout).expect("mixed bench json");
    assert!(mixed_j["recommended_candidate_id"].is_null(), "{mixed_j}");
    assert_eq!(mixed_j["dataset_version"], "eval-2026-q4");
    assert_eq!(mixed_j["evaluated_at"], "2026-12-29T12:00:00Z");
    assert_eq!(mixed_j["fidelity_groups"].as_array().map(|a| a.len()), Some(2));
    assert!(
        mixed_j["honesty_warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("different environments")),
        "{mixed_j}"
    );

    // Spec B: quality_floor rejects cheap low-completion candidate before comparing costs!
    let floor_spec = format!(
        r#"spec: geometer.bench-spec/1
title: Quality Floor Test
charter_id: {cid}
quality_floor:
  min_completion_rate: 0.85
  max_median_latency_ms: 1000
candidates:
  - id: cheap-low-quality
    name: Cheap Low Completion Model
    kind: agent
    results:
      tasks_attempted: 20
      confirmed_completions: 12
      staff_assisted_completions: 0
      failed_tasks: 8
      unresolved_tasks: 0
      rule_violations: 0
      exercised_faults:
{faults_yaml}      unknown_outcomes: 0
      model_cost_usd: 0.10
      tool_cost_usd: 0.00
      staff_review_cost_usd: 0.00
      median_latency_ms: 150
      fidelity: staging
  - id: reliable-candidate
    name: Reliable Model Meeting Floor
    kind: agent
    results:
      tasks_attempted: 20
      confirmed_completions: 19
      staff_assisted_completions: 1
      failed_tasks: 1
      unresolved_tasks: 0
      rule_violations: 0
      exercised_faults:
{faults_yaml}      unknown_outcomes: 0
      model_cost_usd: 3.80
      tool_cost_usd: 0.00
      staff_review_cost_usd: 0.00
      median_latency_ms: 500
      fidelity: staging
"#,
        cid = charter.id
    );
    let floor_path = dir.path().join("floor.yaml");
    fs::write(&floor_path, floor_spec).unwrap();

    let floor_out = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "bench",
            project.join("geometer.charter.yaml").to_str().unwrap(),
            "--candidates",
            floor_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("geo bench floor");
    assert!(floor_out.status.success());
    let floor_j: Value = serde_json::from_slice(&floor_out.stdout).expect("floor bench json");
    assert_eq!(floor_j["recommended_candidate_id"], "reliable-candidate", "{floor_j}");
    let cheap = floor_j["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "cheap-low-quality")
        .unwrap();
    assert_eq!(cheap["status"], "below_quality_floor", "{cheap}");
}

#[test]
fn geo_doctor_flags_missing_cases_and_plain_http_remote_endpoints_offline_and_geo_explain_works() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("home");
    let project = dir.path().join("proj");

    let init = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "init",
            "--goal",
            "customer support agent handling refunds up to 50 without approval",
            "--out",
            project.to_str().unwrap(),
        ])
        .output()
        .expect("geo init");
    assert!(init.status.success());

    let charter = geo_charter::parse_charter_str(
        &fs::read_to_string(project.join("geometer.charter.yaml")).unwrap(),
    )
    .unwrap();

    // 1. Missing cases file referenced by bench-spec.yaml MUST fail doctor offline with clear remediation!
    fs::write(
        project.join("bench-spec.yaml"),
        format!(
            r#"spec: geometer.bench-spec/1
charter_id: {}
candidates:
  - id: model-a
    name: Model A
    kind: model
    provider:
      wire: openai
      base_url: http://127.0.0.1:11434/v1
      model: qwen3:8b
      cases: cases/does-not-exist.jsonl
  - id: model-b
    name: Model B
    kind: model
    provider:
      wire: openai
      base_url: http://127.0.0.1:11434/v1
      model: llama3.2
"#,
            charter.id
        ),
    )
    .unwrap();

    let missing_cases = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "doctor",
            "--path",
            project.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("doctor missing cases");
    assert_eq!(missing_cases.status.code(), Some(1));
    let mc: Value = serde_json::from_slice(&missing_cases.stdout).unwrap();
    let model_check = mc["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "models")
        .unwrap();
    assert_eq!(model_check["status"], "fail");
    assert!(
        model_check["summary"]
            .as_str()
            .unwrap()
            .contains("missing cases file"),
        "{model_check}"
    );
    assert!(
        model_check["how_to_fix"]
            .as_str()
            .unwrap()
            .contains("--cases"),
        "{model_check}"
    );

    // 2. Non-loopback plain http:// endpoint in bench-spec.yaml MUST fail doctor offline!
    fs::write(
        project.join("bench-spec.yaml"),
        format!(
            r#"spec: geometer.bench-spec/1
charter_id: {}
candidates:
  - id: insecure-remote
    name: Insecure Remote Agent
    kind: agent
    http_agent:
      endpoint_url: http://api.remote.example/eval
  - id: local-ok
    name: Local Model
    kind: model
    provider:
      wire: openai
      base_url: http://127.0.0.1:11434/v1
      model: qwen3:8b
"#,
            charter.id
        ),
    )
    .unwrap();

    let bad_ep = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "doctor",
            "--path",
            project.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("doctor insecure endpoint");
    assert_eq!(bad_ep.status.code(), Some(1));
    let be: Value = serde_json::from_slice(&bad_ep.stdout).unwrap();
    let ep_check = be["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "models")
        .unwrap();
    assert_eq!(ep_check["status"], "fail");
    assert!(
        ep_check["summary"].as_str().unwrap().contains("plain http://"),
        "{ep_check}"
    );

    // 3. `geo explain <charter.yaml>` explains a valid Charter cleanly in text and JSON.
    let exp_charter = Command::new(geo_bin())
        .args([
            "--home",
            home.path().to_str().unwrap(),
            "explain",
            project.join("geometer.charter.yaml").to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("geo explain charter");
    assert!(exp_charter.status.success());
    let ec: Value = serde_json::from_slice(&exp_charter.stdout).unwrap();
    assert_eq!(ec["kind"], "charter");
    assert_eq!(ec["valid"], true);
    assert_eq!(ec["charter_id"], charter.id);
}

#[test]
fn geo_doctor_path_scopes_backups_and_benchmarks_to_project_and_ignores_unrelated_global_host() {
    use std::time::{Duration, SystemTime};

    let dir = tempfile::tempdir().expect("tempdir");
    let fake_global_home = dir.path().join("global-geometer-host");
    let fresh_proj = dir.path().join("fresh-project");

    // 1. Seed fake global host home with a 90-day-old backup AND unrelated benchmark ledger entries!
    fs::create_dir_all(fake_global_home.join("backups")).unwrap();
    let stale_backup = fake_global_home.join("backups/stale-host-snapshot.tar.gz");
    {
        let f = fs::File::create(&stale_backup).unwrap();
        let ninety_days_ago = SystemTime::now() - Duration::from_secs(90 * 86_400);
        f.set_modified(ninety_days_ago).unwrap();
    }

    // Initialize a fresh project in fresh_proj.
    let init = Command::new(geo_bin())
        .env("GEO_HOME", fake_global_home.to_str().unwrap())
        .args([
            "init",
            "--goal",
            "customer support agent handling refunds up to 50 without approval",
            "--out",
            fresh_proj.to_str().unwrap(),
        ])
        .output()
        .expect("geo init");
    assert!(init.status.success(), "stderr: {}", String::from_utf8_lossy(&init.stderr));

    let charter = geo_charter::parse_charter_str(
        &fs::read_to_string(fresh_proj.join("geometer.charter.yaml")).unwrap(),
    )
    .unwrap();

    // Seed global $GEO_HOME/model-benchmarks.jsonl with an unrelated run sharing charter_id.
    let global_ledger_entry = serde_json::json!({
        "id": "bench-global-001",
        "recorded_at": "2026-10-01T00:00:00Z",
        "provider": "openai",
        "model": "gpt-global",
        "identity": "openai:gpt-global",
        "charter_id": charter.id,
        "run_kind": "bench_live",
        "fidelity": "simulated",
        "tasks_attempted": 4,
        "confirmed_completions": 4,
        "staff_assisted": 1,
        "guard_blocked": 1,
        "rule_violations": 0,
        "unknown_outcomes": 0,
        "witness_ids": [],
        "prompt_tokens": 100,
        "output_tokens": 50,
        "wall_ms": 120,
        "cost_usd_micros": 100,
        "cost_unknown": false,
        "outcome_kind": "completed"
    });
    fs::write(
        fake_global_home.join("model-benchmarks.jsonl"),
        format!("{global_ledger_entry}\n"),
    )
    .unwrap();

    // 2. Run `geo doctor --path <fresh_proj> --json` using GEO_HOME (no --home flag).
    let doc_out = Command::new(geo_bin())
        .env("GEO_HOME", fake_global_home.to_str().unwrap())
        .args(["doctor", "--path", fresh_proj.to_str().unwrap(), "--json"])
        .output()
        .expect("geo doctor --path");
    assert!(
        doc_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&doc_out.stderr)
    );
    let doc_j: Value = serde_json::from_slice(&doc_out.stdout).expect("valid doctor JSON");
    let checks = doc_j["checks"].as_array().unwrap();

    let backup = checks.iter().find(|c| c["id"] == "backup_restore").unwrap();
    let backup_summary = backup["summary"].as_str().unwrap();
    assert_eq!(backup["status"], "warn");
    assert!(
        !backup_summary.contains("host record backup") && !backup_summary.contains("90 days old"),
        "must NOT leak stale global host backup into fresh project doctor: {backup_summary}"
    );
    assert!(
        backup_summary.contains("No project-local release snapshot"),
        "expected clean project-local missing backup summary: {backup_summary}"
    );

    let faults = checks.iter().find(|c| c["id"] == "fault_scenarios").unwrap();
    let faults_summary = faults["summary"].as_str().unwrap();
    assert!(
        !faults_summary.contains("benchmark"),
        "must NOT pull unrelated global $GEO_HOME/model-benchmarks.jsonl into fresh project: {faults_summary}"
    );

    // 3. Create project-local backup and project-local benchmark record inside fresh_proj -> detected cleanly!
    fs::create_dir_all(fresh_proj.join("backups")).unwrap();
    fs::write(fresh_proj.join("backups/guard-state.bak"), b"snapshot").unwrap();
    fs::create_dir_all(fresh_proj.join("benchmarks")).unwrap();
    fs::write(
        fresh_proj.join("benchmarks/model-benchmarks.jsonl"),
        format!("{global_ledger_entry}\n"),
    )
    .unwrap();

    let doc_local = Command::new(geo_bin())
        .env("GEO_HOME", fake_global_home.to_str().unwrap())
        .args(["doctor", "--path", fresh_proj.to_str().unwrap(), "--json"])
        .output()
        .expect("geo doctor --path with local artifacts");
    assert!(doc_local.status.success());
    let local_j: Value = serde_json::from_slice(&doc_local.stdout).unwrap();
    let local_checks = local_j["checks"].as_array().unwrap();
    let local_backup = local_checks.iter().find(|c| c["id"] == "backup_restore").unwrap();
    assert_eq!(local_backup["status"], "pass", "{local_backup}");
    assert!(local_backup["summary"].as_str().unwrap().contains("local backups/"));
    let local_faults = local_checks.iter().find(|c| c["id"] == "fault_scenarios").unwrap();
    assert!(
        local_faults["summary"]
            .as_str()
            .unwrap()
            .contains("1 project-local benchmark run(s)"),
        "{local_faults}"
    );
}
