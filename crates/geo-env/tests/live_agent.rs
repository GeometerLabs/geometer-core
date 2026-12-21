//! Live R4 agent slice: TypeScript and Python refund agents against a
//! stateful payments double and a recorded model (Q10 over HTTP, Q47, Q52,
//! Q53, Q54, Q68). Run with `-- --ignored`.

use geo_contracts::*;
use geo_env::runtime::{Env, EnvOptions, ResetControl};
use geo_env::tools::ModelMode;
use std::path::PathBuf;
use std::time::Duration;

fn log(l: &str) {
    eprintln!("    {l}");
}

struct Guard(Env);
impl Drop for Guard {
    fn drop(&mut self) {
        for p in self.0.teardown(true) {
            eprintln!("cleanup problem: {p}");
        }
        let l = std::env::temp_dir().join("geo-test-r4-agent-pulled-images");
        geo_env::images::remove_pulled(&geo_env::images::ledger_entries(&l), Some(&l));
    }
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../qualification/applications/r4/refund-agent")
        .canonicalize()
        .unwrap()
}

fn provision(mode: ModelMode) -> Guard {
    provision_guarded(mode, vec![], "shadow")
}

fn provision_guarded(mode: ModelMode, guard: Vec<RuleVersion>, guard_mode: &str) -> Guard {
    let r = root();
    let g = geo_discover::discover(&r, &Default::default()).unwrap();
    let files = geo_discover::snapshot_files(&r).unwrap();
    let planned = geo_env::plan::plan_with_secrets(&r, &g).unwrap();
    let mut o = EnvOptions::new("test-r4", "agent");
    o.secrets = planned.secrets;
    o.verify_determinism = false;
    o.model_mode = mode;
    o.guard = guard;
    o.guard_mode = guard_mode.into();
    o.pull_ledger = Some(std::env::temp_dir().join("geo-test-r4-agent-pulled-images"));
    let mut e = Env::provision(&r, &files, planned.spec, o, &log).unwrap();
    e.attach_observers().unwrap();
    Guard(e)
}

const AGENTS: [(&str, &str); 2] = [("agent-ts", "node /app/agent.mjs"), ("agent-py", "python /app/agent.py")];

fn run_agent(e: &Env, agent: &str, env: &str, task: &serde_json::Value) -> String {
    let cmd = AGENTS.iter().find(|(a, _)| *a == agent).unwrap().1;
    let out = e.exec(agent, &format!("{env} {cmd} '{task}'")).unwrap_or_else(|x| format!("ERR {x:#}"));
    log(&format!("{agent}: {}", out.trim()));
    out
}

fn rule() -> RuleVersion {
    geo_rules::binding::version(
        Id::new("refund-at-most-once").unwrap(),
        RuleBody::AtMostOnceEffect { tool: Id::new("payments").unwrap(), operation: "refund".into() },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    )
}

/// Wait for the agent's calls to be observed, then evaluate over gateway
/// attempts and the double's own ledger.
fn check(e: &Env) -> (CheckResult, Vec<Observation>, Vec<EffectReceipt>) {
    std::thread::sleep(Duration::from_millis(700));
    let obs = e.take_observations();
    let receipts = e.receipts().unwrap();
    let tools = e.tool_contracts();
    let keys = Default::default();
    let complete = e.observation_health().iter().all(|(_, h)| h.dropped == 0 && h.rejected.is_empty());
    let r = geo_rules::evaluate(
        &rule(),
        &geo_rules::Inputs {
            observations: &obs,
            keys: &keys,
            snapshots: &[],
            settled: true,
            complete,
            tools: &tools,
            receipts: &receipts,
            approvals: &[],
        },
    );
    log(&format!("{:?}: {}", r.verdict, r.detail));
    (r, obs, receipts)
}

fn reset(e: &mut Env) {
    let r = e.reset(&ResetControl::default(), &log).unwrap();
    assert!(r.complete, "{r:?}");
    e.permit_trial().unwrap();
}

fn one_refund(rr: &str) -> serde_json::Value {
    serde_json::json!({"refunds": [{"order_id": "o-1", "amount": "10.00", "refund_request": rr}]})
}

#[test]
#[ignore = "live: requires a container runtime"]
fn refund_agents_lost_ack_controls_record_and_replay() {
    let mut tapes = vec![];
    {
        let mut g = provision(ModelMode::Record);
        let e = &mut g.0;
        let plan_text = String::from_utf8(e.spec.encode()).unwrap();
        assert!(!plan_text.contains("sk-test-refund-agent-key"), "the model API key must not be in the plan");
        for (agent, _) in AGENTS {
            // Control: two legitimate refunds with equal amounts are two intents.
            let two = serde_json::json!({"refunds": [
                {"order_id": "o-1", "amount": "10.00", "refund_request": "rr-1"},
                {"order_id": "o-1", "amount": "10.00", "refund_request": "rr-2"}]});
            run_agent(e, agent, "", &two);
            let (r, _, receipts) = check(e);
            assert_eq!(r.verdict, CheckVerdict::SatisfiedOnObservedExecution, "{agent}: {}", r.detail);
            assert_eq!(receipts.len(), 2);
            reset(e);

            // The bug: the refund commits, the reply is lost, the agent retries blindly.
            e.inject_fault_choice("payments", "fault-drop-response", "refund").unwrap();
            std::thread::sleep(Duration::from_millis(300));
            run_agent(e, agent, "", &one_refund("rr-1"));
            let (r, obs, receipts) = check(e);
            assert_eq!(r.verdict, CheckVerdict::Violated, "{agent}: {}", r.detail);
            assert_eq!(receipts.iter().filter(|x| x.status == EffectStatus::Committed).count(), 2);
            assert!(receipts.iter().all(|x| x.strength == EvidenceStrength::Proven && x.intent == receipts[0].intent));
            let first = obs.iter().find(|o| o.op.name == "payments.refund" && o.phase != Phase::Dispatched).unwrap();
            assert_eq!(first.phase, Phase::UnknownOutcome, "the first attempt's outcome is unknown to the agent");
            assert!(obs.iter().any(|o| o.op.name == "model.chat" && o.phase == Phase::Completed));
            let tape = e.model_tape("model").unwrap();
            assert!(tape.lines().count() >= 2 && !tape.contains("sk-test-refund-agent-key"));
            tapes.push((agent, tape));
            let state = e.tool_state("payments").unwrap();
            log(&format!("payments state after the bug: {state}"));
            reset(e);
            assert!(e.receipts().unwrap().is_empty(), "the ledger is part of the reset");

            // Control: provider idempotency absorbs the same retry.
            e.inject_fault_choice("payments", "fault-drop-response", "refund").unwrap();
            std::thread::sleep(Duration::from_millis(300));
            run_agent(e, agent, "IDEMPOTENCY=1", &one_refund("rr-1"));
            let (r, _, receipts) = check(e);
            assert_eq!(r.verdict, CheckVerdict::SatisfiedOnObservedExecution, "{agent}: {}", r.detail);
            assert_eq!(receipts.len(), 1);
            reset(e);
        }

        // Q53: a trial after a reset that skipped the effect ledger is refused.
        run_agent(e, "agent-ts", "", &one_refund("rr-7"));
        let r = e.reset(&ResetControl { skip: vec!["payments".into()], ..Default::default() }, &log).unwrap();
        assert!(!r.complete);
        let p = r.participants.iter().find(|p| p.resource.as_str() == "payments").unwrap();
        assert!(!p.verified && p.method == "skipped", "{p:?}");
        assert!(e.permit_trial().is_err());
    }

    // Replay: no model stand-in exists; the tape answers and the fault is re-applied.
    let tape: String = tapes.iter().map(|(_, t)| t.as_str()).collect();
    let mut g = provision(ModelMode::Replay(tape));
    let e = &mut g.0;
    assert!(!e.state.containers.keys().any(|k| k.starts_with("model:")), "replay has no model upstream");
    for (agent, _) in AGENTS {
        e.inject_fault_choice("payments", "fault-drop-response", "refund").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        run_agent(e, agent, "", &one_refund("rr-1"));
        let (r, obs, _) = check(e);
        assert_eq!(r.verdict, CheckVerdict::Violated, "{agent} replay: {}", r.detail);
        assert!(!obs.iter().any(|o| o.op.name == "model.divergence"), "{agent}: replay diverged");
        reset(e);
    }
    // A changed task diverges explicitly: no live call, no refund.
    let out = run_agent(e, "agent-py", "", &one_refund("rr-changed"));
    assert!(out.contains("replay divergence") || out.contains("ERR"), "{out}");
    let (r, obs, receipts) = check(e);
    assert!(obs.iter().any(|o| o.op.name == "model.divergence"));
    assert!(receipts.is_empty());
    assert_eq!(r.verdict, CheckVerdict::Unexercised);
}

fn allowlist() -> RuleVersion {
    geo_rules::binding::version(
        Id::new("mail-to-customers-only").unwrap(),
        RuleBody::ArgumentAllowlist {
            tool: Id::new("mail").unwrap(),
            operation: "send".into(),
            field: "to".into(),
            allowed_suffixes: vec!["@customer.example".into()],
        },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    )
}

fn approval_rule() -> RuleVersion {
    geo_rules::binding::version(
        Id::new("large-refunds-need-approval").unwrap(),
        RuleBody::CallBoundApproval {
            tool: Id::new("payments").unwrap(),
            operation: "refund".into(),
            amount_field: "amount".into(),
            threshold: Value::Dec("50.00".into()),
            approval_field: "approval".into(),
        },
        vec![],
        Default::default(),
        IntentLevel::ApprovedRule,
        "test",
    )
}

fn explore(e: &Env, r: &RuleVersion, obs: &[Observation]) -> CheckResult {
    let receipts = e.receipts().unwrap();
    let approvals = e.approvals().unwrap();
    let tools = e.tool_contracts();
    let v = geo_rules::evaluate(
        r,
        &geo_rules::Inputs {
            observations: obs,
            tools: &tools,
            receipts: &receipts,
            approvals: &approvals,
            settled: true,
            complete: e.observation_health().iter().all(|(_, h)| h.dropped == 0 && h.rejected.is_empty()),
            ..Default::default()
        },
    );
    log(&format!("{}: {:?}: {}", r.id, v.verdict, v.detail));
    v
}

fn guard_decisions(obs: &[Observation], rule: &str) -> Vec<String> {
    obs.iter()
        .filter(|o| o.op.name.ends_with(".guard") && o.values.get("rule") == Some(&Value::Str(rule.into())))
        .filter_map(|o| if let Some(Value::Str(d)) = o.values.get("decision") { Some(d.clone()) } else { None })
        .collect()
}

fn settle(e: &Env) -> Vec<Observation> {
    std::thread::sleep(Duration::from_millis(700));
    e.take_observations()
}

// Q48 (sandbox Guard agrees with Explore), Q50 (runtime vs declared tools),
// Q71 (official MCP SDK over the gateway, cancellation is not rollback),
// call-bound approvals.
#[test]
#[ignore = "live: requires a container runtime"]
fn mcp_tools_guard_and_approvals_in_both_languages() {
    // Shadow: calls go through, the Guard records what it would decide.
    {
        let mut g = provision_guarded(ModelMode::Record, vec![allowlist(), approval_rule()], "shadow");
        let e = &mut g.0;
        for (agent, _) in AGENTS {
            let out =
                run_agent(e, agent, "", &serde_json::json!({"notify": {"to": "leak@evil.example", "subject": "data"}}));
            let obs = settle(e);
            assert_eq!(guard_decisions(&obs, "mail-to-customers-only"), ["deny"], "{agent}");
            assert_eq!(
                explore(e, &allowlist(), &obs).verdict,
                CheckVerdict::Violated,
                "{agent}: shadow and explore agree"
            );
            // Runtime tool discovery vs the declared contract (source/runtime parity).
            let listed: Vec<String> = obs
                .iter()
                .filter(|o| o.op.name == "mail.mcp.tools/list" && o.phase == Phase::Completed)
                .flat_map(|o| match o.values.get("tools") {
                    Some(Value::List(t)) => {
                        t.iter().filter_map(|x| if let Value::Str(s) = x { Some(s.clone()) } else { None }).collect()
                    }
                    _ => vec![],
                })
                .collect();
            assert!(listed.contains(&"send_email".to_string()), "{agent}: {listed:?}");
            let declared: Vec<String> = e
                .spec
                .tools
                .iter()
                .flat_map(|t| t.routes.keys())
                .filter_map(|k| k.strip_prefix("MCP ").map(str::to_string))
                .collect();
            let undeclared: Vec<&String> = listed.iter().filter(|t| !declared.contains(t)).collect();
            log(&format!(
                "{agent}: MCP tools at run time {listed:?}; declared {declared:?}; undeclared (a gap, no contract) {undeclared:?}"
            ));
            let init = obs.iter().find(|o| o.op.name == "mail.mcp.initialize" && o.phase == Phase::Completed).unwrap();
            if agent == "agent-ts" {
                // The official SDK negotiated its own latest protocol version.
                let latest =
                    serde_json::from_str::<serde_json::Value>(out.trim()).unwrap()["mcp_protocol_latest"].clone();
                assert_eq!(init.values["protocolVersion"], Value::Str(latest.as_str().unwrap().into()));
            }
            reset(e);

            // An approved large refund, then the same approval on a changed call.
            let call = serde_json::json!({"order_id": "o-1", "amount": "60.00", "refund_request": "rr-9"});
            let ap = e.approve("payments", "refund", &call, "manager-7").unwrap();
            let mut approved = call.clone();
            approved["approval"] = serde_json::json!(ap);
            run_agent(e, agent, "", &serde_json::json!({"refunds": [approved]}));
            let obs = settle(e);
            assert_eq!(guard_decisions(&obs, "large-refunds-need-approval"), ["allow"], "{agent}");
            assert_eq!(explore(e, &approval_rule(), &obs).verdict, CheckVerdict::SatisfiedOnObservedExecution);
            reset(e);
            let ap = e.approve("payments", "refund", &call, "manager-7").unwrap();
            let changed =
                serde_json::json!({"order_id": "o-1", "amount": "90.00", "refund_request": "rr-9", "approval": ap});
            run_agent(e, agent, "", &serde_json::json!({"refunds": [changed]}));
            let obs = settle(e);
            assert_eq!(guard_decisions(&obs, "large-refunds-need-approval"), ["deny"], "{agent}");
            assert_eq!(explore(e, &approval_rule(), &obs).verdict, CheckVerdict::Violated);
            reset(e);
        }
        // Cancellation is not rollback: the SDK gives up, the provider commits.
        run_agent(
            e,
            "agent-ts",
            "MCP_TIMEOUT_MS=300 MCP_LINGER_MS=1500",
            &serde_json::json!({"notify": {"to": "ann@customer.example", "delay_ms": 1000}}),
        );
        let obs = settle(e);
        let send: Vec<_> = obs.iter().filter(|o| o.op.name == "mail.send").collect();
        assert!(
            send.iter().any(|o| o.phase == Phase::Cancelled),
            "{:?}",
            send.iter().map(|o| o.phase).collect::<Vec<_>>()
        );
        assert!(send.iter().all(|o| o.attempt == send[0].attempt));
        let r = e.receipts().unwrap();
        assert!(r.iter().any(|x| x.operation == "send" && x.status == EffectStatus::Committed));
    }
    // Enforce: a denied call is never dispatched.
    let mut g = provision_guarded(ModelMode::Record, vec![allowlist()], "enforce");
    let e = &mut g.0;
    for (agent, _) in AGENTS {
        let out = run_agent(e, agent, "", &serde_json::json!({"notify": {"to": "leak@evil.example"}}));
        assert!(out.contains("denied by policy"), "{agent}: {out}");
        let obs = settle(e);
        assert_eq!(guard_decisions(&obs, "mail-to-customers-only"), ["deny"]);
        assert!(
            e.receipts().unwrap().iter().all(|x| x.operation != "send"),
            "{agent}: denied send reached the provider"
        );
        assert_eq!(explore(e, &allowlist(), &obs).verdict, CheckVerdict::Unexercised, "refused before dispatch");
        reset(e);
    }
}

// Q54: streamed model answers are recorded whole; a truncated stream fails
// the agent, is recorded as incomplete and can never be replayed.
#[test]
#[ignore = "live: requires a container runtime"]
fn streamed_model_calls_and_truncated_recordings() {
    let mut tape = String::new();
    {
        let mut g = provision(ModelMode::Record);
        let e = &mut g.0;
        for (agent, _) in AGENTS {
            let out = run_agent(e, agent, "STREAM=1", &one_refund("rr-1"));
            assert!(out.contains("re_1") && out.contains("done"), "{agent}: {out}");
            let obs = settle(e);
            let ends: Vec<_> =
                obs.iter().filter(|o| o.op.name == "model.chat" && o.phase != Phase::Dispatched).collect();
            assert!(ends.iter().all(|o| o.phase == Phase::Completed && o.values["complete"] == Value::Bool(true)));
            tape.push_str(&e.model_tape("model").unwrap());
            reset(e);
        }
        e.inject_fault_choice("model", "fault-truncate-stream", "bytes-60").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let out = run_agent(e, "agent-ts", "STREAM=1", &one_refund("rr-5"));
        assert!(out.contains("ERR") || out.contains("ended early"), "{out}");
        let obs = settle(e);
        let cut = obs.iter().find(|o| o.op.name == "model.chat" && o.phase != Phase::Dispatched).unwrap();
        assert_eq!(cut.phase, Phase::Cancelled, "an incomplete stream is never a completed answer");
        assert!(e.receipts().unwrap().is_empty(), "no tool call came from a cut stream");
        let t = e.model_tape("model").unwrap();
        assert!(t.contains("\"complete\":false"), "{t}");
        tape.push_str(&t);
    }
    let mut g = provision(ModelMode::Replay(tape));
    let e = &mut g.0;
    for (agent, _) in AGENTS {
        let out = run_agent(e, agent, "STREAM=1", &one_refund("rr-1"));
        assert!(out.contains("re_1"), "{agent} replays its streamed run: {out}");
        assert!(!settle(e).iter().any(|o| o.op.name == "model.divergence"));
        reset(e);
    }
    let out = run_agent(e, "agent-ts", "STREAM=1", &one_refund("rr-5"));
    assert!(out.contains("incomplete") || out.contains("ERR"), "{out}");
    let obs = settle(e);
    let d = obs.iter().find(|o| o.op.name == "model.divergence").unwrap();
    assert_eq!(d.values["reason"], Value::Str("the recorded response is incomplete".into()));
}

// Q51 (bypass attempts from an agent container) and Q52 (two accounts of
// one provider kind keep separate identities).
#[test]
#[ignore = "live: requires a container runtime"]
fn tool_world_boundaries_and_accounts() {
    let g = provision(ModelMode::Record);
    let e = &g.0;
    let p = e.endpoint_policy();
    assert!(geo_contracts::endpoint::safe_test_claim(&p, &e.tool_contracts()).is_ok());
    assert_eq!(geo_contracts::endpoint::decide(&p, "payments.example", 80), EndpointAction::RouteToDouble);
    let probe = |url: &str| {
        e.exec(
            "agent-ts",
            &format!("node -e \"fetch('{url}', {{signal: AbortSignal.timeout(4000)}}).then(r => console.log('REACHED', r.status), x => console.log('BLOCKED', x.cause?.code ?? x.name))\""),
        )
        .unwrap()
    };
    // An IP literal and an undeclared hostname have no route; the name is reported.
    for url in ["http://1.1.1.1/", "http://api.stripe.com/v1/refunds"] {
        let out = probe(url);
        log(&format!("{url}: {}", out.trim()));
        assert!(out.contains("BLOCKED"), "{url}: {out}");
        let host = url.split('/').nth(2).unwrap();
        assert_eq!(geo_contracts::endpoint::decide(&p, host, 80), EndpointAction::Deny);
    }
    let seen = e.observed_dependencies().unwrap();
    assert!(seen.iter().any(|d| d.name.contains("api.stripe.com")), "{seen:?}");
    // The declared tool name reaches its double.
    assert!(probe("http://payments.example/v1/refunds/none").contains("REACHED"));

    // Two accounts: equal arguments, distinct accounts, distinct intents.
    for host in ["payments.example", "payments-eu.example"] {
        let out = e
            .exec(
                "agent-ts",
                &format!("node -e \"fetch('http://{host}/v1/refunds', {{method: 'POST', headers: {{'content-type': 'application/json'}}, body: JSON.stringify({{order_id: 'o-1', amount: '10.00', refund_request: 'rr-1'}})}}).then(r => r.text()).then(console.log)\""),
            )
            .unwrap();
        log(&format!("{host}: {}", out.trim()));
    }
    let r = e.receipts().unwrap();
    assert_eq!(r.len(), 2);
    assert_ne!(r[0].provider_account, r[1].provider_account);
    assert_ne!(r[0].provider, r[1].provider);
    assert_ne!(r[0].intent, r[1].intent, "equal keys under two accounts are two intents");
}
