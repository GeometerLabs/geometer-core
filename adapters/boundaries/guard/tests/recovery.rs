//! R15c recovery (Q60): a durable intent ledger with per-key concurrency
//! control. A lost reply, or a crash between the provider's commit and the
//! local record, leaves the outcome unknown; reconciliation happens through
//! the provider's receipt lookup or idempotency, and an uncertain irreversible
//! action is never repeated just because time passed.

mod harness;
use geo_contracts::*;
use harness::*;
use serde_json::{Value as J, json};
use std::io::BufRead;
use std::process::{Child, Command, Stdio};

fn once(lookup: bool, idem: bool) -> BundleOpts {
    BundleOpts {
        rules: vec![allowlist_rule(), once_rule()],
        intents: vec![once_intent(lookup, idem)],
        ..Default::default()
    }
}

#[test]
fn a_lost_reply_is_reconciled_by_receipt_lookup_and_never_refunds_twice() {
    let d = double();
    let relay = lossy_relay(&d, 1);
    let g = start(Opts::new("enforce", &relay, bundle(once(true, false))));
    let call = refund("o-1", "10.00", "rr-1");
    // The provider commits; the reply is lost on the way back. The outcome is unknown, and said so.
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &call);
    assert_eq!(r.status, 504);
    assert_eq!(effects(&d), 1);
    let unknown = admin_get(&g, "/admin/intents");
    assert_eq!(unknown["intents"][0]["state"], json!("outcome_unknown"));
    // The agent's blind retry: the Guard asks the provider (receipt lookup) instead of resending.
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &call);
    assert_eq!(r.status, 200);
    assert_eq!(http_header(&r, "guard-replayed"), Some("true".into()));
    assert_eq!(body(&r)["refund_request"], json!("rr-1"), "the provider's own receipt is returned");
    assert_eq!(effects(&d), 1, "no second refund");
    let intent = &admin_get(&g, "/admin/intents")["intents"][0];
    assert_eq!(intent["state"], json!("reconciled"));
    assert!(intent["provider_effect"].as_str().unwrap().starts_with("re_"));
    let dec = g.last();
    assert!(!dec.dispatched && dec.reasons.iter().any(|r| r.contains("reconciled")));
    // Further retries keep replaying the record; a different amount under the same intent is refused.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &call).status, 200);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "99.00", "rr-1"));
    assert_eq!(r.status, 409);
    assert!(String::from_utf8_lossy(&r.body).contains("different arguments"));
    assert_eq!(effects(&d), 1);
    // A different business action is not blocked by equal amounts: only the intent key identifies intent.
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "10.00", "rr-2")).status, 200);
    assert_eq!(effects(&d), 2);
    // The same refund_request in another tenant is a different intent.
    let key = |t: &str| {
        let m = IntentKeyMaterial {
            tool: tool(),
            operation: "refund".into(),
            semantics: "geo-guard".into(),
            tenant: Some(Id::new(t).unwrap()),
            provider_account: Id::new("payments").unwrap(),
            key: [("refund_request".to_string(), Value::Str("rr-1".into()))].into(),
        };
        geo_contracts::intent::intent_id(&m)
    };
    assert_ne!(key("acme"), key("globex"));
}

#[test]
fn an_uncertain_action_with_no_way_to_check_is_held_and_never_repeated() {
    let d = double();
    let relay = lossy_relay(&d, 1);
    let g = start(Opts::new("enforce", &relay, bundle(once(false, false))));
    let call = refund("o-1", "10.00", "rr-1");
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &call).status, 504);
    // No lookup, no idempotency: time does not make a repeat safe.
    for _ in 0..3 {
        let r = post(&g.proxy, "tok-py", "/v1/refunds", &call);
        assert_eq!(r.status, 202, "{}", String::from_utf8_lossy(&r.body));
        assert!(String::from_utf8_lossy(&r.body).contains("will not repeat"));
    }
    g.advance(24 * 3600 * 1000);
    assert_eq!(post(&g.proxy, "tok-py", "/v1/refunds", &call).status, 202, "a day later it is still uncertain");
    assert_eq!(effects(&d), 1);
    // A person looked at the provider and says it did happen: the intent is reconciled, still no repeat.
    let id = admin_get(&g, "/admin/intents")["intents"][0]["intent"].as_str().unwrap().to_string();
    assert_eq!(admin_post(&g, "/admin/intents/resolve", &json!({"intent": id, "resolution": "happened"})).status, 200);
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &call);
    assert_eq!(r.status, 409, "already reconciled, nothing is sent again: {}", String::from_utf8_lossy(&r.body));
    assert_eq!(effects(&d), 1);
    // A different intent whose provider was unreachable ("nothing was sent") may be attempted again,
    // and a person who confirms an action did NOT happen frees the intent.
    let relay2 = lossy_relay(&d, 1);
    let g2 = start(Opts::new("enforce", &relay2, bundle(once(false, false))));
    let c2 = refund("o-2", "10.00", "rr-7");
    assert_eq!(post(&g2.proxy, "tok-py", "/v1/refunds", &c2).status, 504);
    let id = admin_get(&g2, "/admin/intents")["intents"][0]["intent"].as_str().unwrap().to_string();
    assert_eq!(
        admin_post(&g2, "/admin/intents/resolve", &json!({"intent": id, "resolution": "did_not_happen"})).status,
        200
    );
    assert_eq!(post(&g2.proxy, "tok-py", "/v1/refunds", &c2).status, 200);
    assert_eq!(g2.guard.store.intents("enforce", 5).unwrap()[0].attempts, 2);
}

#[test]
fn provider_idempotency_makes_a_repeat_safe_and_only_with_the_providers_key() {
    let d = double();
    let relay = lossy_relay(&d, 1);
    let g = start(Opts::new("enforce", &relay, bundle(once(false, true))));
    let call = refund("o-1", "10.00", "rr-1");
    let key = [("Authorization", "Bearer tok-py"), ("Idempotency-Key", "rr-1")];
    assert_eq!(send(&g.proxy, "POST", "/v1/refunds", &key, Some(&call)).unwrap().status, 504);
    // Without the provider's key a repeat is refused: the Guard cannot make it safe.
    let r = post(&g.proxy, "tok-py", "/v1/refunds", &call);
    assert_eq!(r.status, 409);
    assert!(String::from_utf8_lossy(&r.body).contains("Idempotency-Key"));
    // With it, the provider deduplicates: one effect, and the reply now arrives.
    let r = send(&g.proxy, "POST", "/v1/refunds", &key, Some(&call)).unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(http_header(&r, "idempotent-replayed"), Some("true".into()));
    assert_eq!(effects(&d), 1);
    assert_eq!(g.guard.store.intents("enforce", 5).unwrap()[0].state, IntentState::Confirmed);
    assert_eq!(g.guard.store.intents("enforce", 5).unwrap()[0].attempts, 2);
}

#[test]
fn a_duplicate_while_the_first_is_in_flight_is_held_and_per_key_admission_is_exclusive() {
    let d = double();
    let g = std::sync::Arc::new(start(Opts::new("enforce", &d, bundle(once(true, false)))));
    // The first refund is slow at the provider (it commits after 600 ms).
    let mut slow = refund("o-1", "10.00", "rr-1");
    slow["delay_ms"] = json!(600);
    let a = g.proxy.clone();
    let s2 = slow.clone();
    let first = std::thread::spawn(move || post(&a, "tok-py", "/v1/refunds", &s2).status);
    std::thread::sleep(std::time::Duration::from_millis(200));
    // The same intent again (the agent timed out and retried): not sent; the first has no receipt yet.
    let r = post(&g.proxy, "tok-ts", "/v1/refunds", &slow);
    assert_eq!(r.status, 202, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(first.join().unwrap(), 200);
    assert_eq!(effects(&d), 1);
    // Once settled, the same call replays the recorded reply.
    let r = post(&g.proxy, "tok-ts", "/v1/refunds", &slow);
    assert_eq!(r.status, 200);
    assert_eq!(http_header(&r, "guard-replayed"), Some("true".into()));
    assert_eq!(effects(&d), 1);
    // Racing admissions of one new intent from two agents on two replicas: exactly one dispatches.
    let mut o2 = Opts::new("enforce", &d, bundle(once(true, false)));
    o2.share = Some((g.tmp.clone(), 1));
    let r2 = start(o2);
    let addrs = [g.proxy.clone(), r2.proxy.clone()];
    let hs: Vec<_> = (0..8)
        .map(|i| {
            let a = addrs[i % 2].clone();
            let mut c = refund("o-3", "10.00", "rr-race");
            c["delay_ms"] = json!(150);
            std::thread::spawn(move || post(&a, if i % 2 == 0 { "tok-py" } else { "tok-ts" }, "/v1/refunds", &c).status)
        })
        .collect();
    let st: Vec<u16> = hs.into_iter().map(|h| h.join().unwrap()).collect();
    assert!(st.contains(&200), "{st:?}");
    let race: usize = ledger(&d)["effects"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["args"]["refund_request"] == json!("rr-race"))
        .count();
    if race != 1 {
        for d in g.decisions() {
            eprintln!("{} {:?} dispatched={} {:?}", d.id, d.outcome, d.dispatched, d.reasons);
        }
        for i in g.guard.store.intents("enforce", 9).unwrap() {
            eprintln!("{i:?}");
        }
    }
    assert_eq!(race, 1, "one refund for one intent, whatever the interleaving: {st:?}");
}

// ---------------------------------------------- the commit/record gap, for real

struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_guard(cfg: &std::path::Path, crash: bool) -> (Proc, String, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_geo-guard"));
    c.args(["run", "--config"]).arg(cfg).stdout(Stdio::piped()).stderr(Stdio::inherit());
    if crash {
        c.env("GEO_GUARD_TEST_CRASH_AFTER_UPSTREAM", "1");
    }
    let mut child = c.spawn().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let field = |k: &str| {
        line.split_whitespace()
            .find_map(|w| w.strip_prefix(&format!("{k}=")))
            .unwrap_or_else(|| panic!("no {k} in {line:?}"))
            .to_string()
    };
    (Proc(child), field("proxy"), field("admin"))
}

#[test]
fn a_crash_between_the_providers_commit_and_the_local_record_keeps_the_outcome_unknown() {
    let d = double();
    let tmp = tempfile::tempdir().unwrap();
    let b = bundle(once(true, false));
    std::fs::write(tmp.path().join("bundle.json"), b.encode()).unwrap();
    let cfg = format!(
        "listen = \"127.0.0.1:0\"\nadmin_listen = \"127.0.0.1:0\"\ndeployment = \"guard-proc\"\ntenant = \"acme\"\ntool = \"payments\"\nmode = \"enforce\"\nupstream = \"{d}\"\nupstream_timeout_ms = 300\nstate = \"state.db\"\nbundle = \"bundle.json\"\nbundle_digest = \"{}\"\n\n[[agents]]\nid = \"agent-py\"\ntoken_sha256 = \"{}\"\ntenant = \"acme\"\n\n[[admins]]\nid = \"owner\"\ntoken_sha256 = \"{}\"\n",
        geo_rules::guard::digest(&b),
        geo_guard::util::sha256_hex("tok-py"),
        geo_guard::util::sha256_hex(ADMIN)
    );
    let cfg_path = tmp.path().join("guard.toml");
    std::fs::write(&cfg_path, cfg).unwrap();
    let call = refund("o-1", "10.00", "rr-1");

    // Process 1 dies after the provider replied and before it wrote the outcome.
    let (p1, proxy, _admin) = spawn_guard(&cfg_path, true);
    let r = send(&proxy, "POST", "/v1/refunds", &[("Authorization", "Bearer tok-py")], Some(&call));
    assert!(r.is_err(), "the caller sees the connection die, not a reply");
    drop(p1);
    assert_eq!(effects(&d), 1, "the provider committed the refund");

    // Process 2 (a restart over the same store): the dispatch was published durably, the outcome was not recorded.
    // The dead process's lease (the reply time and a margin) must run out before anyone else writes about its attempt.
    std::thread::sleep(std::time::Duration::from_millis(700));
    let (_p2, proxy, admin) = spawn_guard(&cfg_path, false);
    let status = |path: &str| -> J {
        let r = send(&admin, "GET", path, &[("Authorization", &format!("Bearer {ADMIN}"))], None).unwrap();
        serde_json::from_slice(&r.body).unwrap()
    };
    let st = status("/admin/status");
    assert_eq!(
        st["in_flight"].as_array().unwrap().len(),
        1,
        "an effect the Guard sent and never settled is reported: {st}"
    );
    assert_eq!(st["counts"]["unknown_intents"], json!(1));
    // The retry does not redispatch: it asks the provider, finds the receipt and reconciles.
    let r = send(&proxy, "POST", "/v1/refunds", &[("Authorization", "Bearer tok-py")], Some(&call)).unwrap();
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(http_header(&r, "guard-replayed"), Some("true".into()));
    assert_eq!(effects(&d), 1, "exactly one refund across the crash");
    assert_eq!(status("/admin/intents")["intents"][0]["state"], json!("reconciled"));
    // The decision records that nothing was sent by the retry.
    let decisions = status("/admin/decisions?limit=5");
    assert_eq!(decisions["decisions"][0]["dispatched"], json!(false));
}

#[test]
fn the_crash_gap_without_a_lookup_stays_unknown_and_holds_the_retry() {
    let d = double();
    let tmp = tempfile::tempdir().unwrap();
    let b = bundle(once(false, false));
    std::fs::write(tmp.path().join("bundle.json"), b.encode()).unwrap();
    let cfg = format!(
        "listen = \"127.0.0.1:0\"\nadmin_listen = \"127.0.0.1:0\"\ndeployment = \"guard-proc\"\ntenant = \"acme\"\ntool = \"payments\"\nmode = \"enforce\"\nupstream = \"{d}\"\nupstream_timeout_ms = 300\nstate = \"state.db\"\nbundle = \"bundle.json\"\n\n[[agents]]\nid = \"agent-py\"\ntoken_sha256 = \"{}\"\ntenant = \"acme\"\n\n[[admins]]\nid = \"owner\"\ntoken_sha256 = \"{}\"\n",
        geo_guard::util::sha256_hex("tok-py"),
        geo_guard::util::sha256_hex(ADMIN)
    );
    let cfg_path = tmp.path().join("guard.toml");
    std::fs::write(&cfg_path, cfg).unwrap();
    let call = refund("o-1", "10.00", "rr-1");
    let (p1, proxy, _) = spawn_guard(&cfg_path, true);
    assert!(send(&proxy, "POST", "/v1/refunds", &[("Authorization", "Bearer tok-py")], Some(&call)).is_err());
    drop(p1);
    let (_p2, proxy, _) = spawn_guard(&cfg_path, false);
    let r = send(&proxy, "POST", "/v1/refunds", &[("Authorization", "Bearer tok-py")], Some(&call)).unwrap();
    assert_eq!(r.status, 202, "held: {}", String::from_utf8_lossy(&r.body));
    assert_eq!(effects(&d), 1, "an uncertain irreversible action is not repeated");
}
