//! A Guard that looks healthy and protects nothing, caught two ways (ADR-0056 addendum): a bundle whose tool is not the Guard's
//! is refused wherever a bundle is loaded, and the tripwires (calls derived from the rules that must not be allowed) run
//! through the decision path real calls use, so a setup that slipped past every load check still turns the Guard
//! not-ready and refusing until a later run passes.

mod harness;
use geo_contracts::*;
use geo_gateway::http::{self, Response};
use geo_guard::selfcheck;
use geo_rules::binding;
use harness::*;
use serde_json::{Value as J, json};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

// ------------------------------------------------------------------ helpers

fn rule(id: &str, body: RuleBody, unless: Vec<Condition>) -> RuleVersion {
    binding::version(Id::new(id).unwrap(), body, unless, Default::default(), IntentLevel::ApprovedRule, "test")
}

fn tool_of(name: &str) -> Id {
    Id::new(name).unwrap()
}

fn dec(s: &str) -> Value {
    Value::Dec(s.into())
}

/// One rule of every kind a tripwire can be derived from, on the harness routes, for `tool`, plus two things it cannot
/// test (the at-most-once rule and a limit).
fn every_kind(tool: &str) -> Vec<RuleVersion> {
    let t = tool_of(tool);
    vec![
        rule(
            "refund-range",
            RuleBody::ArgumentBound {
                tool: t.clone(),
                operation: "refund".into(),
                field: "amount".into(),
                min: Some(dec("1.00")),
                max: Some(dec("500.00")),
                encoding: None,
            },
            vec![],
        ),
        rule(
            "batch-size",
            RuleBody::ArgumentBound {
                tool: t.clone(),
                operation: "send".into(),
                field: "limits.count".into(),
                min: Some(Value::int(1)),
                max: Some(Value::int(10)),
                encoding: None,
            },
            vec![],
        ),
        rule(
            "large-refund-approval",
            RuleBody::CallBoundApproval {
                tool: t.clone(),
                operation: "refund".into(),
                amount_field: "amount".into(),
                threshold: dec("50.00"),
                approval_field: "approval".into(),
            },
            vec![],
        ),
        rule(
            "mail-allowed-recipients",
            RuleBody::ArgumentAllowlist {
                tool: t.clone(),
                operation: "send".into(),
                field: "to".into(),
                allowed_suffixes: vec!["@shop.example".into(), "x".into()],
            },
            vec![],
        ),
        rule("no-lookups", RuleBody::ForbiddenCall { tool: t.clone(), operation: "refund_lookup".into() }, vec![]),
        // An exact allowlist is a forbidden call unless the field is exactly one of the values.
        rule(
            "exact-recipient",
            RuleBody::ForbiddenCall { tool: t.clone(), operation: "send".into() },
            vec![
                Condition { column: "to".into(), equals: Value::Str("ann@shop.example".into()) },
                Condition { column: "to".into(), equals: Value::Str("bob@shop.example".into()) },
            ],
        ),
        rule("refund-once", RuleBody::AtMostOnceEffect { tool: t, operation: "refund".into() }, vec![]),
    ]
}

fn with_tool(mut l: GuardLimit, tool: &str) -> GuardLimit {
    l.tool = tool_of(tool);
    l
}

fn intent_for(tool: &str) -> GuardIntent {
    let mut i = once_intent(false, false);
    i.tool = tool_of(tool);
    i
}

fn sound_bundle() -> PolicyBundle {
    bundle(BundleOpts {
        rules: every_kind("payments"),
        limits: vec![spend_limit("100.00")],
        intents: vec![intent_for("payments")],
        ..Default::default()
    })
}

/// A policy for a tool the Guard does not front, at a version above the running one.
fn elsewhere(version: u64) -> PolicyBundle {
    bundle(BundleOpts {
        version,
        rules: every_kind("elsewhere"),
        intents: vec![intent_for("elsewhere")],
        ..Default::default()
    })
}

fn good(version: u64) -> PolicyBundle {
    bundle(BundleOpts { version, ..Default::default() })
}

fn readyz(g: &G) -> Response {
    send(g.health.as_ref().expect("a health listener"), "GET", "/readyz", &[], None).unwrap()
}

fn with_health(c: &mut geo_guard::config::Config) {
    c.health_listen = Some("127.0.0.1:0".into());
}

/// A provider that counts every request it receives.
fn counting_stub() -> (String, Arc<AtomicUsize>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let seen = Arc::new(AtomicUsize::new(0));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let seen = s2.clone();
            std::thread::spawn(move || {
                let mut w = c.try_clone().unwrap();
                let mut r = std::io::BufReader::new(c);
                while let Ok(Some(_)) = http::read_request(&mut r) {
                    seen.fetch_add(1, Ordering::SeqCst);
                    let _ = http::write_response(&mut w, &http::json_response(200, &json!({"ok": true})));
                }
            });
        }
    });
    (addr, seen)
}

fn status(g: &G) -> J {
    admin_get(g, "/admin/status")
}

// ------------------------------------------------------------------ the tool check

#[test]
fn a_bundle_for_another_tool_stops_the_guard_starting() {
    let mut o = Opts::new("enforce", "127.0.0.1:9", good(1));
    o.tweak = Some(Box::new(|c| c.tool = "whatsapp".into()));
    let e = try_start(o).err().expect("a Guard whose tool is not the bundle's must not start");
    assert!(e.contains("\"payments\"") && e.contains("\"whatsapp\""), "both tools are named: {e}");
    assert!(e.contains("nothing would be protected") && !e.contains('\n'), "{e}");
    assert!(!e.contains("takes effect at"), "the not-yet-effective branch must not swallow it: {e}");
}

#[test]
fn any_rule_limit_or_intent_that_names_another_tool_is_enough() {
    // The check itself, on bundles that mix a matching tool with one that does not.
    let mut rules = every_kind("payments");
    rules.push(rule("stray", RuleBody::ForbiddenCall { tool: tool_of("elsewhere"), operation: "send".into() }, vec![]));
    let b = bundle(BundleOpts { rules, ..Default::default() });
    let m = selfcheck::tool_mismatch("the policy bundle", &b, "payments").expect("a stray rule");
    assert!(m.contains("rule stray") && m.contains("\"elsewhere\""), "{m}");

    let b = bundle(BundleOpts { limits: vec![with_tool(spend_limit("10.00"), "elsewhere")], ..Default::default() });
    let m = selfcheck::tool_mismatch("the policy bundle", &b, "payments").expect("a stray limit");
    assert!(m.contains("limit refund-per-order"), "{m}");

    let b = bundle(BundleOpts {
        rules: vec![once_rule(), allowlist_rule()],
        intents: vec![intent_for("elsewhere")],
        ..Default::default()
    });
    let m = selfcheck::tool_mismatch("the policy bundle", &b, "payments").expect("a stray intent");
    assert!(m.contains("the intent on refund"), "{m}");

    // Several strays are counted once, naming the first.
    let b = elsewhere(1);
    let m = selfcheck::tool_mismatch("the policy bundle", &b, "payments").unwrap();
    assert!(m.contains(" more)"), "{m}");
    // A bundle that names only its own tool is fine, and so is one that names no tool at all.
    assert!(selfcheck::tool_mismatch("the policy bundle", &sound_bundle(), "payments").is_none());
}

#[test]
fn the_stores_active_policy_with_another_tool_is_refused_too() {
    // The store's policy wins over a file that is not newer. A Guard started for another tool on that store must not
    // run it, even though its own file is for the right tool.
    let a = start(Opts::new("enforce", "127.0.0.1:9", good(1)));
    let mut o = Opts::new("enforce", "127.0.0.1:9", elsewhere(1));
    o.share = Some((a.tmp.clone(), 1));
    o.tweak = Some(Box::new(|c| c.tool = "elsewhere".into()));
    let e = try_start(o).err().expect("the store's policy is for another tool");
    assert!(e.contains("the store's active policy names tool \"payments\""), "{e}");
    assert!(e.contains("tool = \"elsewhere\""), "{e}");
}

#[test]
fn a_rollout_for_another_tool_is_refused_and_changes_nothing() {
    let g = start(Opts::new("enforce", "127.0.0.1:9", good(1)));
    let before = status(&g)["policy"]["digest"].clone();
    let r = admin_post(
        &g,
        "/admin/policy",
        &json!({"bundle": serde_json::from_slice::<J>(&elsewhere(2).encode()).unwrap()}),
    );
    assert_eq!(r.status, 409, "{}", String::from_utf8_lossy(&r.body));
    let why = body(&r)["error"].as_str().unwrap().to_string();
    assert!(why.contains("names tool \"elsewhere\"") && why.contains("tool = \"payments\""), "{why}");
    assert_eq!(status(&g)["policy"]["digest"], before, "the policy in force did not change");
    // A rollout for the right tool still works.
    assert_eq!(
        admin_post(&g, "/admin/policy", &json!({"bundle": serde_json::from_slice::<J>(&good(3).encode()).unwrap()}))
            .status,
        200
    );
}

// ---- the real binary: the start-up line, and verify-bundle

fn guard_bin() -> &'static str {
    env!("CARGO_BIN_EXE_geo-guard")
}

/// A minimal guard.toml (no secret files) beside a bundle file.
fn config_beside(dir: &std::path::Path, tool: &str, bundle: &PolicyBundle, mode: &str) -> std::path::PathBuf {
    std::fs::write(dir.join("bundle.json"), bundle.encode()).unwrap();
    let text = format!(
        "listen = \"127.0.0.1:0\"\nadmin_listen = \"127.0.0.1:0\"\ndeployment = \"guard-bin\"\ntenant = \"acme\"\ntool = \"{tool}\"\nmode = \"{mode}\"\nupstream = \"127.0.0.1:9\"\nstate = \"state.db\"\nbundle = \"bundle.json\"\nbundle_digest = \"{}\"\n\n[[agents]]\nid = \"agent-py\"\ntoken_sha256 = \"{}\"\ntenant = \"acme\"\n\n[[admins]]\nid = \"owner\"\ntoken_sha256 = \"{}\"\n",
        geo_rules::guard::digest(bundle),
        geo_guard::util::sha256_hex("tok-py"),
        geo_guard::util::sha256_hex(ADMIN),
    );
    let p = dir.join("guard.toml");
    std::fs::write(&p, text).unwrap();
    p
}

#[test]
fn the_binary_will_not_start_on_a_mismatch_and_says_so_in_one_line() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_beside(dir.path(), "whatsapp", &good(1), "enforce");
    let out = Command::new(guard_bin()).args(["run", "--config"]).arg(&cfg).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", String::from_utf8_lossy(&out.stderr));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let lines: Vec<&str> = err.lines().collect();
    assert_eq!(lines.len(), 1, "one plain line: {err}");
    assert!(
        lines[0].starts_with("cannot start: ")
            && lines[0].contains("\"payments\"")
            && lines[0].contains("\"whatsapp\""),
        "{err}"
    );
    assert!(out.stdout.is_empty(), "no ready line on stdout");
    eprintln!("START-UP REFUSAL: {}", lines[0]);
}

#[test]
fn verify_bundle_with_a_config_checks_the_tool_and_runs_the_tripwires_offline() {
    let dir = tempfile::tempdir().unwrap();
    let b = sound_bundle();
    let cfg = config_beside(dir.path(), "payments", &b, "enforce");
    let ok = Command::new(guard_bin()).args(["verify-bundle", "--config"]).arg(&cfg).output().unwrap();
    let out = String::from_utf8_lossy(&ok.stdout).to_string();
    assert!(ok.status.success(), "{} {}", out, String::from_utf8_lossy(&ok.stderr));
    assert!(out.contains("ok (ceiling production)") && out.contains("the bundle matches this configuration"), "{out}");
    assert!(out.contains("tripwires: passed 10 of 10, not self-testable 2"), "{out}");
    assert!(
        out.contains("not self-testable: rule refund-once")
            && out.contains("not self-testable: limit refund-per-order"),
        "{out}"
    );
    eprintln!("VERIFY-BUNDLE:\n{out}");

    // The same bundle against a configuration of another tool: refused before anything starts.
    let cfg = config_beside(dir.path(), "whatsapp", &b, "enforce");
    let bad = Command::new(guard_bin())
        .args(["verify-bundle"])
        .arg(dir.path().join("bundle.json"))
        .arg("--config")
        .arg(&cfg)
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1));
    let err = String::from_utf8_lossy(&bad.stderr).to_string();
    assert!(
        err.starts_with("refused: ") && err.contains("\"payments\"") && err.contains("tool = \"whatsapp\""),
        "{err}"
    );

    // A bundle that decodes and verifies but whose rule admits every value: the tripwires refuse it.
    let weak = bundle(BundleOpts {
        rules: vec![rule(
            "everything-goes",
            RuleBody::ArgumentAllowlist {
                tool: tool_of("payments"),
                operation: "send".into(),
                field: "to".into(),
                allowed_suffixes: vec!["".into()],
            },
            vec![],
        )],
        ..Default::default()
    });
    let cfg = config_beside(dir.path(), "payments", &weak, "enforce");
    let bad = Command::new(guard_bin()).args(["verify-bundle", "--config"]).arg(&cfg).output().unwrap();
    assert_eq!(bad.status.code(), Some(1));
    let err = String::from_utf8_lossy(&bad.stderr).to_string();
    assert!(err.contains("tripwire failed: rule everything-goes") && err.contains("expected refuse"), "{err}");
    assert!(err.contains("refused: 1 of 1 tripwires would have been allowed"), "{err}");

    // Without --config it only verifies the bundle, as before, and says what it did not check.
    let plain = Command::new(guard_bin()).args(["verify-bundle"]).arg(dir.path().join("bundle.json")).output().unwrap();
    assert!(plain.status.success());
    assert!(String::from_utf8_lossy(&plain.stdout).contains("were not checked"));
}

// ------------------------------------------------------------------ the tripwires

#[test]
fn every_rule_kind_has_a_tripwire_and_what_cannot_be_tested_is_counted_not_passed() {
    let b = sound_bundle();
    let r = selfcheck::run(&b, &tool_of("payments"), false);
    // refund-range (3), batch-size (3), approval (1), allowlist (1), forbidden (1), exact (1) = 10, plus the
    // at-most-once rule and the limit that cannot be probed without writing.
    assert!(r.ok(), "{:?}", r.failed);
    assert_eq!((r.passed, r.total()), (10, 10));
    let skipped: Vec<&str> = r.skipped.iter().map(|s| s.item.as_str()).collect();
    assert_eq!(skipped, vec!["rule refund-once", "limit refund-per-order"], "{:?}", r.skipped);
    assert_eq!(r.summary(), "passed 10 of 10, not self-testable 2");
}

#[test]
fn the_tool_mismatch_fails_every_tripwire() {
    // The bundle is sound for "payments"; run as a Guard for another tool, every rule is "not applicable" and every
    // tripwire would have been allowed: the failure that D75 recorded, found by the check that does not know its cause.
    let r = selfcheck::run(&sound_bundle(), &tool_of("not-payments"), false);
    assert_eq!((r.passed, r.failed.len()), (0, 10), "{:?}", r.failed);
    assert!(r.failed.iter().all(|f| f.actual == "not_applicable"), "{:?}", r.failed);
    let line = &r.log_lines()[0];
    assert!(
        line.starts_with("geo-guard: tripwire failed: rule refund-range") && line.contains("expected refuse"),
        "{line}"
    );
}

#[test]
fn a_rule_that_admits_everything_fails_its_tripwire() {
    let weak = rule(
        "everything-goes",
        RuleBody::ArgumentAllowlist {
            tool: tool_of("payments"),
            operation: "send".into(),
            field: "to".into(),
            allowed_suffixes: vec!["".into()],
        },
        vec![],
    );
    let r =
        selfcheck::run(&bundle(BundleOpts { rules: vec![weak], ..Default::default() }), &tool_of("payments"), false);
    assert_eq!(r.failed.len(), 1);
    assert_eq!((r.failed[0].rule.as_str(), r.failed[0].actual.as_str()), ("everything-goes", "allow"));
}

#[test]
fn an_operation_nobody_can_reach_is_not_self_testable_never_passed() {
    let ghost =
        rule("ghost-rule", RuleBody::ForbiddenCall { tool: tool_of("payments"), operation: "ghost".into() }, vec![]);
    let r =
        selfcheck::run(&bundle(BundleOpts { rules: vec![ghost], ..Default::default() }), &tool_of("payments"), false);
    assert_eq!((r.passed, r.failed.len(), r.skipped.len()), (0, 0, 1));
    assert!(r.skipped[0].why.contains("no route reaches operation ghost"), "{:?}", r.skipped);
}

#[test]
fn a_tripwire_is_a_real_request_on_the_rules_own_route() {
    // Path parameters are filled and the rule's field goes where the route takes it.
    let spec = json!({
        "schema": 1, "tenant": "glow-salon", "tool": "whatsapp", "name": "wa", "version": 1, "reviewed_by": "me",
        "routes": [{"method": "POST", "path": "/{version}/{phone_number_id}/messages", "operation": "send"},
                   {"method": "GET", "path": "/v1/things/{id}/items", "operation": "items"}],
        "rules": [{"id": "own-number", "kind": "argument_allowlist", "operation": "send", "field": "phone_number_id",
                   "allowed_suffixes": ["123456789012345"]},
                  {"id": "page-size", "kind": "argument_bound", "operation": "items", "field": "limit", "min": "1", "max": "50",
                   "encoding": "string"}],
    });
    // A query string is text, so the bound says it reads text (ADR-0060; without it the spec is refused).
    let compiled = geo_guard::compile::compile(spec.to_string().as_bytes()).unwrap();
    let r = selfcheck::run(&compiled.bundle, &tool_of("whatsapp"), true);
    assert!(r.ok(), "{:?}", r.failed);
    // own-number (1), page-size (2 out of range, and "+50" in range but not written plainly) = 4.
    assert_eq!((r.passed, r.skipped.len()), (4, 0), "{:?}", r.skipped);
    // And run for the wrong tool, the same bundle fails them all.
    let r = selfcheck::run(&compiled.bundle, &tool_of("model"), true);
    assert_eq!(r.failed.len(), 4);
}

#[test]
fn a_bound_has_a_tripwire_for_its_own_edge_written_the_wrong_way() {
    // ADR-0060: the maximum is inside the range, so only the way it is written can refuse it.
    let b = bundle(BundleOpts { rules: every_kind("payments")[..1].to_vec(), ..Default::default() });
    let r = selfcheck::run(&b, &tool_of("payments"), false);
    assert!(r.ok(), "{:?}", r.failed);
    assert_eq!(r.total(), 3, "max + 1, min - 1, and the max written as text");
    // A Guard that read any text spelling a number would let "500.00" through: rebuild the rule as one that declares
    // text, and the same edge with a plus sign is what it must refuse.
    let RuleBody::ArgumentBound { tool, operation, field, min, max, .. } =
        every_kind("payments")[0].meaning.body.clone()
    else {
        unreachable!()
    };
    let text = rule(
        "refund-range",
        RuleBody::ArgumentBound { tool, operation, field, min, max, encoding: Some("string".into()) },
        vec![],
    );
    let r =
        selfcheck::run(&bundle(BundleOpts { rules: vec![text], ..Default::default() }), &tool_of("payments"), false);
    assert!(r.ok(), "{:?}", r.failed);
    assert_eq!(r.total(), 3);
    // Run for another tool, the failure names how the value was written.
    let r = selfcheck::run(&b, &tool_of("elsewhere"), false);
    assert!(r.failed.iter().any(|f| f.call == "amount = \"500.00\" (text, not a number)"), "{:?}", r.failed);
}

// ------------------------------------------------------------------ the Guard going not-ready, and recovering

#[test]
fn a_setup_that_protects_nothing_turns_the_guard_not_ready_and_refusing_until_a_good_policy_arrives() {
    let (provider, seen) = counting_stub();
    let mut o = Opts::new("enforce", &provider, good(1));
    o.tweak = Some(Box::new(with_health));
    let g = start(o);
    let h = readyz(&g);
    assert_eq!(h.status, 200, "{}", String::from_utf8_lossy(&h.body));
    let t = status(&g)["tripwires"].clone();
    assert_eq!(
        (t["ok"].as_bool(), t["passed"].as_u64(), t["of"].as_u64(), t["not_self_testable"].as_u64()),
        (Some(true), Some(2), Some(2), Some(0)),
        "{t}"
    );
    let ok_call = post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "ann@shop.example"}));
    assert_eq!(ok_call.status, 200);
    let sent = seen.load(Ordering::SeqCst);

    // A policy for another tool gets into the store without passing a load check (the way a restored backup, another
    // writer to a shared store, or a bug in a loader would put it there). The next run finds it.
    g.guard.store.activate(&elsewhere(2), "test", g.now()).unwrap();
    assert!(!g.guard.run_tripwires("test"));

    let h = readyz(&g);
    assert_eq!((h.status, body(&h)["status"].as_str()), (503, Some("self_check_failed")));
    let r = post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "ann@shop.example"}));
    assert_eq!(r.status, 503);
    let gd = body(&r)["guard"].clone();
    assert_eq!(
        (gd["decision"].as_str(), gd["code"].as_str(), gd["sent"].as_str()),
        (Some("deny"), Some("guard_unavailable"), Some("no")),
        "{gd}"
    );
    assert_eq!(gd["reason_code"], "self_check_failed");
    assert!(gd["reason"].as_str().unwrap().contains("self-check failed"), "{gd}");
    // Each failed rule once, though a bound with a minimum and a maximum has two tripwires.
    let mut ids: Vec<String> =
        gd["detail"]["failed_rules"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
    let listed = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!((ids.len(), listed), (6, 6), "{gd}");
    assert_eq!(gd["reason"].as_str().unwrap().matches("refund-range").count(), 1, "{gd}");
    eprintln!("REFUSED WHILE FAILED: {}", String::from_utf8_lossy(&r.body));
    // Not even a call that the policy would have allowed, and nothing reached the provider.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "5.00", "rr-1")).status, 503);
    assert_eq!(seen.load(Ordering::SeqCst), sent);
    let t = status(&g)["tripwires"].clone();
    assert_eq!(t["ok"], json!(false));
    assert!(t["failed"].as_array().unwrap().iter().any(|r| r == "refund-range"), "{t}");
    eprintln!("STATUS WHILE FAILED: {t}");

    // A good policy rolled out through the admin port recovers it at once.
    let r =
        admin_post(&g, "/admin/policy", &json!({"bundle": serde_json::from_slice::<J>(&good(3).encode()).unwrap()}));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(readyz(&g).status, 200);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "ann@shop.example"})).status, 200);
    assert_eq!(status(&g)["tripwires"]["ok"], json!(true));
}

#[test]
fn a_policy_that_arrives_without_a_trigger_is_checked_before_it_decides_a_call() {
    // Nothing runs the tripwires here: no reload, no rollout through this Guard, no periodic tick. The policy in the
    // store changes (another replica on a shared store rolled it out, a restore put one back), and the call that would
    // be decided under it finds the tripwires out of date, runs them, and is refused. The same on the way back.
    let (provider, seen) = counting_stub();
    let g = start(Opts::new("enforce", &provider, good(1)));
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "ann@shop.example"})).status, 200);
    g.guard.store.activate(&elsewhere(2), "test", g.now()).unwrap();
    let r = post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "ann@shop.example"}));
    assert_eq!(r.status, 503, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(body(&r)["guard"]["reason_code"], "self_check_failed");
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    g.guard.store.activate(&good(3), "test", g.now()).unwrap();
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "ann@shop.example"})).status, 200);
    assert_eq!(status(&g)["tripwires"]["ok"], json!(true));
}

#[test]
fn concurrent_runs_never_leave_an_older_answer_over_a_newer_policy() {
    let g = start(Opts::new("enforce", "127.0.0.1:9", good(1)));
    g.guard.store.activate(&elsewhere(2), "test", g.now()).unwrap();
    let guard = g.guard.clone();
    let hammer: Vec<_> = (0..4)
        .map(|_| {
            let guard = guard.clone();
            std::thread::spawn(move || {
                for _ in 0..50 {
                    guard.run_tripwires("periodic");
                }
            })
        })
        .collect();
    for _ in 0..20 {
        g.guard.run_tripwires("rollout");
    }
    for h in hammer {
        h.join().unwrap();
    }
    assert!(g.guard.tripwire_failure().is_some(), "the failing policy is still the one in force");
    g.guard.store.activate(&good(3), "test", g.now()).unwrap();
    assert!(g.guard.run_tripwires("rollout"));
    assert_eq!(status(&g)["tripwires"]["ok"], json!(true));
}

#[test]
fn a_watching_guard_goes_not_ready_but_still_forwards() {
    let (provider, seen) = counting_stub();
    let mut o = Opts::new("shadow", &provider, good(1));
    o.tweak = Some(Box::new(with_health));
    let g = start(o);
    g.guard.store.activate(&elsewhere(2), "test", g.now()).unwrap();
    assert!(!g.guard.run_tripwires("test"));
    assert_eq!(readyz(&g).status, 503);
    // Watching never blocks: the call is forwarded once, as it always is.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/messages", &json!({"to": "ann@shop.example"})).status, 200);
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    assert!(status(&g)["tripwires"]["when_failed"].as_str().unwrap().contains("only watches"));
}

#[test]
fn tripwires_never_dispatch_and_leave_nothing_in_the_store() {
    let (provider, seen) = counting_stub();
    let g = start(Opts::new("enforce", &provider, sound_bundle()));
    let before_counts = g.guard.store.counts().unwrap();
    let before_ledger = format!("{:?}", g.ledger().head("acme").unwrap());
    for i in 0..5 {
        assert!(g.guard.run_tripwires(&format!("run {i}")));
    }
    // A failing run is no different: it also writes nothing.
    g.guard.store.activate(&elsewhere(2), "test", g.now()).unwrap();
    let activated_counts = g.guard.store.counts().unwrap();
    let activated_ledger = format!("{:?}", g.ledger().head("acme").unwrap());
    assert!(!g.guard.run_tripwires("failing"));
    assert!(!g.guard.run_tripwires("failing again"));

    assert_eq!(seen.load(Ordering::SeqCst), 0, "no tripwire reached the provider");
    assert!(g.decisions().is_empty(), "no decision was saved: {:?}", g.decisions());
    assert!(g.guard.store.approvals(None, 100).unwrap().is_empty(), "no approval was created");
    assert!(g.guard.store.bypasses(100).unwrap().is_empty());
    assert!(
        g.guard.store.intents("enforce", 100).unwrap().is_empty()
            && g.guard.store.intents("shadow", 100).unwrap().is_empty()
    );
    assert_eq!(before_counts.get("decisions"), activated_counts.get("decisions"));
    // The rows a tripwire could have written (usage and reservations are counted as rows too) did not move.
    let after_counts = g.guard.store.counts().unwrap();
    assert_eq!(activated_counts, after_counts, "two failing runs changed nothing in the store");
    for (k, v) in &before_counts {
        if k.contains("reserv")
            || k.contains("usage")
            || k.contains("approval")
            || k.contains("decision")
            || k.contains("intent")
        {
            assert_eq!(after_counts.get(k), Some(v), "{k}");
        }
    }
    assert_eq!(before_ledger, activated_ledger, "a passing run wrote no evidence");
    assert_eq!(activated_ledger, format!("{:?}", g.ledger().head("acme").unwrap()), "a failing run wrote none either");
}

#[test]
fn the_periodic_run_finds_a_setup_that_broke_after_start() {
    let (provider, _) = counting_stub();
    let mut o = Opts::new("enforce", &provider, good(1));
    o.tweak = Some(Box::new(|c| {
        with_health(c);
        c.tripwire_interval_s = Some(1);
    }));
    let g = start(o);
    assert_eq!(readyz(&g).status, 200);
    g.guard.store.activate(&elsewhere(2), "test", g.now()).unwrap();
    // No call, no reload: only the clock of the periodic thread notices.
    let mut ready = true;
    for _ in 0..80 {
        if readyz(&g).status == 503 {
            ready = false;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(!ready, "the periodic run never noticed");
    // And it recovers by itself when the store holds a good policy again.
    g.guard.store.activate(&good(3), "test", g.now()).unwrap();
    let mut recovered = false;
    for _ in 0..80 {
        if readyz(&g).status == 200 {
            recovered = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(recovered, "the periodic run never saw the good policy");
}

#[test]
fn a_tripwire_interval_of_zero_turns_the_periodic_run_off_but_not_the_others() {
    let (provider, _) = counting_stub();
    let mut o = Opts::new("enforce", &provider, good(1));
    o.tweak = Some(Box::new(|c| {
        with_health(c);
        c.tripwire_interval_s = Some(0);
    }));
    let g = start(o);
    g.guard.store.activate(&elsewhere(2), "test", g.now()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1800));
    assert_eq!(readyz(&g).status, 200, "nothing ran in the background");
    // A rollout still runs them.
    let r =
        admin_post(&g, "/admin/policy", &json!({"bundle": serde_json::from_slice::<J>(&good(3).encode()).unwrap()}));
    assert_eq!(r.status, 200);
    assert_eq!(status(&g)["tripwires"]["ok"], json!(true));
}

// ------------------------------------------------------------ version

/// `geo-guard --version` prints `geo-guard <version>` and exits 0, like the other binaries; the release checks read it.
#[test]
fn the_version_flag_prints_the_name_and_version_and_exits_zero() {
    let out = Command::new(env!("CARGO_BIN_EXE_geo-guard")).arg("--version").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), concat!("geo-guard ", env!("CARGO_PKG_VERSION"), "\n"));
}
