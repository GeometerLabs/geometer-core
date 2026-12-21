//! Reload without a restart (ADR-0052 slice 4): credentials, secrets and approvers change while Guard runs;
//! anything else is refused in words and the running value is unchanged.

mod harness;
use geo_contracts::{Id, IntentLevel, RuleBody};
use geo_guard::util::sha256_hex;
use geo_rules::binding;
use harness::*;
use serde_json::json;
use std::path::Path;

/// A configuration file equal to the one `start` builds, with the credentials the test chooses.
struct File {
    agents: Vec<(&'static str, &'static str)>,
    notify: String,
    mode: &'static str,
}

fn write(g: &G, upstream: &str, f: &File) -> std::path::PathBuf {
    let agents: String = f
        .agents
        .iter()
        .map(|(id, tok)| {
            format!(
                "[[agents]]\nid = \"{id}\"\ntoken_sha256 = \"{}\"\ntenant = \"acme\"\ndelegated_user = \"ann\"\n\n",
                sha256_hex(tok)
            )
        })
        .collect();
    let text = format!(
        "listen = \"127.0.0.1:0\"\nadmin_listen = \"127.0.0.1:0\"\ndeployment = \"guard-0\"\ntenant = \"acme\"\ntool = \"payments\"\nmode = \"{}\"\nupstream = \"{upstream}\"\nupstream_timeout_ms = 3000\nreconcile_interval_ms = 0\nstate = \"{}\"\nbundle = \"{}\"\nbundle_digest = \"{}\"\nfallback_log = \"{}\"\n\n{agents}[[admins]]\nid = \"owner\"\ntoken_sha256 = \"{}\"\n\n[notify_secrets]\nmanager-7 = \"{}\"\n\n[[roles]]\nid = \"any\"\ntools = [\"*\"]\noperations = [\"*\"]\nrules = [\"*\"]\ntenants = [\"*\"]\n\n[[approvers]]\nid = \"owner\"\ntoken_sha256 = \"{}\"\nroles = [\"any\"]\n\n[[approvers]]\nid = \"manager-7\"\nroles = [\"any\"]\n",
        f.mode,
        g.dir.join("state.db").display(),
        g.dir.join("bundle-0.json").display(),
        g.guard.cfg().bundle_digest.clone().unwrap(),
        g.dir.join("fallback-0.log").display(),
        sha256_hex(ADMIN),
        f.notify,
        sha256_hex(ADMIN),
    );
    let p = g.dir.join("guard.toml");
    std::fs::write(&p, text).unwrap();
    p
}

fn started(d: &str) -> G {
    let g = start(Opts::new("enforce", d, bundle(BundleOpts::default())));
    g.guard.set_config_path(g.dir.join("guard.toml"));
    g
}

fn small(rr: &str) -> serde_json::Value {
    refund("o-1", "5.00", rr)
}

fn reload(g: &G) -> (u16, serde_json::Value) {
    let r = admin_post(g, "/admin/reload", &json!({}));
    (r.status, body(&r))
}

#[test]
fn a_rotated_agent_credential_works_at_once_and_the_old_one_follows_the_overlap_rule() {
    let d = double();
    let g = started(&d);
    let mut f = File { agents: vec![("agent-py", "tok-py")], notify: "notify-secret-7".into(), mode: "enforce" };
    write(&g, &d, &f);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-1")).status, 200);
    assert_eq!(post(&g.proxy, "tok-py-new", "/v1/refunds", &small("rr-2")).status, 401, "not yet known");
    // Overlap: the new credential is added next to the old; both work after the reload.
    f.agents = vec![("agent-py", "tok-py"), ("agent-py", "tok-py-new")];
    write(&g, &d, &f);
    let (status, v) = reload(&g);
    assert_eq!(status, 200, "{v}");
    assert!(v["applied"].to_string().contains("agent agent-py"), "{v}");
    assert_eq!(post(&g.proxy, "tok-py-new", "/v1/refunds", &small("rr-3")).status, 200);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-4")).status, 200, "the overlap");
    // The old credential is retired at once (the existing rotation call); the reload that drops it changes nothing more.
    let r = admin_post(&g, "/admin/credentials/retire-static", &json!({"kind": "agent", "subject": "agent-py"}));
    let _ = r;
    f.agents = vec![("agent-py", "tok-py-new")];
    write(&g, &d, &f);
    assert_eq!(reload(&g).0, 200);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-5")).status, 401, "the old credential is gone");
    assert_eq!(post(&g.proxy, "tok-py-new", "/v1/refunds", &small("rr-6")).status, 200);
}

#[test]
fn a_secret_file_changed_and_reloaded_is_used_by_the_next_call() {
    let d = double();
    let g = started(&d);
    let secret = g.dir.join("notify.secret");
    std::fs::write(&secret, "first-secret\n").unwrap();
    let f = |s: &Path| File {
        agents: vec![("agent-py", "tok-py")],
        notify: format!("${{file:{}}}", s.display()),
        mode: "enforce",
    };
    write(&g, &d, &f(&secret));
    assert_eq!(reload(&g).0, 200);
    // A held call, approved by a notification signed with the file's current secret.
    let held = |rr: &str| {
        let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-2", "80.00", rr));
        body(&r)["guard"]["detail"]["approval"]
            .as_str()
            .unwrap_or_else(|| panic!("{}", String::from_utf8_lossy(&r.body)))
            .to_string()
    };
    let a1 = held("rr-h1");
    let ok = signed_notify(&g, "first-secret", &a1, "approve", "manager-7", g.now());
    assert_eq!(ok.status, 200, "{}", String::from_utf8_lossy(&ok.body));
    // The secret file is rotated; before the reload the old secret still verifies, after it only the new one.
    std::fs::write(&secret, "second-secret\n").unwrap();
    let a2 = held("rr-h2");
    let (status, v) = reload(&g);
    assert_eq!(status, 200, "{v}");
    assert!(v["applied"].to_string().contains("notify_secrets"), "{v}");
    assert_eq!(signed_notify(&g, "first-secret", &a2, "approve", "manager-7", g.now()).status, 401);
    assert_eq!(signed_notify(&g, "second-secret", &a2, "approve", "manager-7", g.now()).status, 200);
}

#[test]
fn a_mode_change_is_refused_and_the_running_mode_is_unchanged() {
    let d = double();
    let g = started(&d);
    write(&g, &d, &File { agents: vec![("agent-py", "tok-py")], notify: "notify-secret-7".into(), mode: "shadow" });
    let (status, v) = reload(&g);
    assert_eq!(status, 200, "{v}");
    assert!(v["needs_restart"].to_string().contains("mode changed: needs a rolling restart"), "{v}");
    assert!(v["message"].as_str().unwrap().contains("rolling restart"), "{v}");
    assert_eq!(g.guard.cfg().mode, "enforce");
    // Still enforcing: a large refund without approval is held, not sent.
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-3", "90.00", "rr-m"));
    assert_ne!(r.status, 200);
    assert_eq!(effects(&d), 0);
}

#[test]
fn a_file_that_does_not_load_changes_nothing() {
    let d = double();
    let g = started(&d);
    std::fs::write(g.dir.join("guard.toml"), "this is not = = toml").unwrap();
    let (status, v) = reload(&g);
    assert_eq!(status, 409, "{v}");
    assert!(v["error"].to_string().contains("unchanged"), "{v}");
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-ok")).status, 200);
}

#[test]
fn calls_in_flight_during_a_reload_are_unaffected() {
    let d = double();
    let g = started(&d);
    let f = File { agents: vec![("agent-py", "tok-py")], notify: "notify-secret-7".into(), mode: "enforce" };
    write(&g, &d, &f);
    let proxy = g.proxy.clone();
    let caller = std::thread::spawn(move || {
        (0..40)
            .map(|i| post(&proxy, "tok-py", "/v1/refunds", &refund("o-4", "1.00", &format!("rr-live-{i}"))).status)
            .collect::<Vec<_>>()
    });
    for _ in 0..15 {
        assert_eq!(reload(&g).0, 200);
    }
    let statuses = caller.join().unwrap();
    assert!(statuses.iter().all(|s| *s == 200), "{statuses:?}");
}

#[test]
fn a_reload_whose_file_names_another_tool_changes_nothing_and_says_why() {
    let d = double();
    let g = started(&d);
    let f = File {
        agents: vec![("agent-py", "tok-py"), ("agent-py", "tok-py-new")],
        notify: "notify-secret-7".into(),
        mode: "enforce",
    };
    let path = write(&g, &d, &f);
    // The same file, but for another tool: a restart with it would not start, so the reload refuses it whole,
    // including the credential it would otherwise have added.
    let text = std::fs::read_to_string(&path).unwrap().replace("tool = \"payments\"", "tool = \"elsewhere\"");
    std::fs::write(&path, text).unwrap();
    let r = admin_post(&g, "/admin/reload", &json!({}));
    assert_eq!(r.status, 409, "{}", String::from_utf8_lossy(&r.body));
    let why = body(&r)["error"].as_str().unwrap().to_string();
    assert!(
        why.starts_with("the reload changes nothing: ")
            && why.contains("\"payments\"")
            && why.contains("tool = \"elsewhere\""),
        "{why}"
    );
    assert_eq!(g.guard.cfg().tool, "payments");
    assert_eq!(
        post(&g.proxy, "tok-py-new", "/v1/refunds", &small("rr-1")).status,
        401,
        "the new credential was not applied"
    );
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-2")).status, 200, "the Guard keeps serving");
}

#[test]
fn a_reload_runs_the_tripwires_again_and_a_good_one_recovers_a_failed_guard() {
    let d = double();
    let g = started(&d);
    let f = File { agents: vec![("agent-py", "tok-py")], notify: "notify-secret-7".into(), mode: "enforce" };
    write(&g, &d, &f);
    let (status, v) = reload(&g);
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["tripwires"]["ok"], json!(true), "{v}");
    assert_eq!((v["tripwires"]["passed"].as_u64(), v["tripwires"]["of"].as_u64()), (Some(2), Some(2)), "{v}");
    // A policy for another tool is in the store (not through a load check): the reload's tripwires find it.
    let other = bundle(BundleOpts {
        version: 2,
        rules: vec![binding::version(
            Id::new("elsewhere-allow").unwrap(),
            RuleBody::ArgumentAllowlist {
                tool: Id::new("elsewhere").unwrap(),
                operation: "send".into(),
                field: "to".into(),
                allowed_suffixes: vec!["@shop.example".into()],
            },
            vec![],
            Default::default(),
            IntentLevel::ApprovedRule,
            "test",
        )],
        ..Default::default()
    });
    g.guard.store.activate(&other, "test", g.now()).unwrap();
    let (status, v) = reload(&g);
    assert_eq!(status, 200, "a reload applies what it can: {v}");
    assert_eq!(v["tripwires"]["ok"], json!(false), "{v}");
    assert_eq!(v["tripwires"]["failed"], json!(["elsewhere-allow"]), "{v}");
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-3")).status, 503);
    // The good policy is back in the store; the next reload sees it and the Guard is ready again.
    g.guard.store.activate(&bundle(BundleOpts { version: 3, ..Default::default() }), "test", g.now()).unwrap();
    let (status, v) = reload(&g);
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["tripwires"]["ok"], json!(true), "{v}");
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &small("rr-4")).status, 200);
}
