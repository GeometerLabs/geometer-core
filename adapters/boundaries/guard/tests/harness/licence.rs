//! Leases for the tests that run a Guard on fleet's licence lease (plan B13, ADR-0062 and ADR-0070): signed with RFC
//! 8032's published TEST 1 key, which the build must have built in (`GEO_GUARD_LICENCE_KEYS` naming
//! `tests/fixtures/licence-test-key.txt`), the lease files as the bundle writes them, and a small shop's Guard over real
//! sockets. Used by `tests/licence.rs` (a test build) and `tests/licence_required.rs` (a release's rules, through the
//! `test-hooks` override).
#![allow(dead_code)]

use super::*;
use base64::Engine as _;
use ed25519_dalek::Signer as _;
use geo_contracts::*;
use geo_guard::config::Licence;
use geo_guard::licence;
use geo_rules::guard as policy;
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};

/// The harness clock starts here (ms): 15 January 2027.
pub const NOW_S: u64 = 1_800_000_000;
pub const DAY: u64 = 86_400;
pub const OWNER: &str = "919876543210";

pub fn need_test_key() {
    assert!(
        licence::built_in_keys().iter().any(|k| licence::kid_of(k) == licence::TEST_KID),
        "these tests run a Guard on leases signed with RFC 8032's test key, which this build does not have (keys from {}). Run them as\n  GEO_GUARD_LICENCE_KEYS={}/tests/fixtures/licence-test-key.txt cargo test -p geo-guard --test licence",
        licence::keys_from(),
        env!("CARGO_MANIFEST_DIR")
    );
}

/// RFC 8032's TEST 1 secret key (section 7.1): its public half is the test key a test build has built in.
pub const TEST_SEED: [u8; 32] = [
    0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c, 0xc4, 0x44, 0x49, 0xc5,
    0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae, 0x7f, 0x60,
];
/// RFC 8032's TEST 2 secret key: a key no build has built in, as a builder's own key would be.
pub const OTHER_SEED: [u8; 32] = [
    0x4c, 0xcd, 0x08, 0x9b, 0x28, 0xff, 0x96, 0xda, 0x9d, 0xb6, 0xc3, 0x46, 0xec, 0x11, 0x4e, 0x0f, 0x5b, 0x8a, 0x31,
    0x9f, 0x35, 0xab, 0xa6, 0x24, 0xda, 0x8c, 0xf6, 0xed, 0x4f, 0xb8, 0xa6, 0xfb,
];

/// Sign a payload as fleet does, with the key whose secret half is `seed`; the kid is that key's.
pub fn sign_with(seed: &[u8; 32], prefix: &str, payload: &J) -> String {
    let sk = ed25519_dalek::SigningKey::from_bytes(seed);
    let kid = licence::kid_of(&sk.verifying_key().to_bytes());
    let b = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let head = format!("{prefix}.{kid}.{}", b.encode(payload.to_string().as_bytes()));
    format!("{head}.{}", b.encode(sk.sign(head.as_bytes()).to_bytes()))
}

/// Sign a payload with RFC 8032's TEST 1 key, as fleet does.
pub fn sign(prefix: &str, payload: &J) -> String {
    sign_with(&TEST_SEED, prefix, payload)
}

pub fn shop(id: &str, state: &str, expires: u64) -> J {
    let stopped = state == "stopped";
    json!({"expires": expires, "export_until": if stopped { json!(expires + 90 * DAY) } else { J::Null },
        "grace_days": 30, "id": id, "notice": if state == "wind_down" { json!("wind_down") } else if stopped { json!("stop") } else { J::Null },
        "paid_through": expires - 30 * DAY, "plan": "business", "state": state,
        "stop_at": if state == "wind_down" || stopped { json!(expires + 30 * DAY) } else { J::Null }})
}

pub fn lease_for(deployment: &str, serial: u64, issued_at: u64, shops: Vec<J>) -> String {
    sign(
        "gl1",
        &json!({"deployment": deployment, "issued_at": issued_at, "kind": "lease", "serial": serial, "shops": shops, "v": 1}),
    )
}

pub fn lease(serial: u64, issued_at: u64, shops: Vec<J>) -> String {
    lease_for("acme-vps-1", serial, issued_at, shops)
}

/// A lease for this deployment signed with another key (`OTHER_SEED`, say).
pub fn lease_signed_by(seed: &[u8; 32], serial: u64, issued_at: u64, shops: Vec<J>) -> String {
    let payload = json!({"deployment": "acme-vps-1", "issued_at": issued_at, "kind": "lease", "serial": serial, "shops": shops, "v": 1});
    sign_with(seed, "gl1", &payload)
}

pub fn extension(issued_at: u64, until: u64, deployments: &[&str]) -> String {
    sign(
        "gx1",
        &json!({"deployments": deployments, "issued_at": issued_at, "kind": "extension", "until": until, "v": 1}),
    )
}

/// The routes of a small shop: refunds, links (new work), a cancellation, a send, and the same over MCP.
pub fn shop_bundle() -> PolicyBundle {
    let rest = |m: &str, p: &str, o: &str| GuardRoute {
        kind: RouteKind::Rest,
        method: Some(m.into()),
        path: p.into(),
        operation: o.into(),
    };
    let mcp =
        |name: &str, o: &str| GuardRoute { kind: RouteKind::Mcp, method: None, path: name.into(), operation: o.into() };
    let rule = approval_rule();
    policy::build(policy::BundleSpec {
        tenant: Id::new(TENANT).unwrap(),
        name: Id::new("shop").unwrap(),
        version: 1,
        valid_until_ms: None,
        eval_timeout_ms: 2_000,
        approval_ttl_seconds: 900,
        routes: vec![
            rest("POST", "/v1/refunds", "refund"),
            rest("GET", "/v1/refunds", "refund_lookup"),
            rest("POST", "/v1/links", "create_link"),
            rest("POST", "/v1/links/{id}/cancel", "cancel_link"),
            rest("POST", "/v1/messages", "send"),
            rest("POST", "/mcp", "mcp"),
            mcp("send_email", "send"),
            mcp("create_payment_link", "create_link"),
        ],
        rules: vec![(rule.clone(), Some(reviewed(&rule, ActivationState::Production)))],
        limits: vec![],
        intents: vec![],
        fail_policy: vec![],
    })
    .unwrap()
}

pub struct Files {
    pub dir: tempfile::TempDir,
}

impl Files {
    pub fn new() -> Files {
        let f = Files { dir: tempfile::tempdir().unwrap() };
        std::fs::create_dir_all(f.ext_dir()).unwrap();
        f
    }
    pub fn lease_file(&self) -> PathBuf {
        self.dir.path().join("lease")
    }
    pub fn seen_file(&self) -> PathBuf {
        self.dir.path().join("seen.json")
    }
    pub fn ext_dir(&self) -> PathBuf {
        self.dir.path().join("extensions")
    }
    /// As the bundle writes it: one line, replaced by a rename.
    pub fn put(p: &Path, text: &str) {
        let tmp = p.with_extension("tmp");
        std::fs::write(&tmp, format!("{text}\n")).unwrap();
        std::fs::rename(&tmp, p).unwrap();
    }
    pub fn lease(&self, token: &str) {
        Files::put(&self.lease_file(), token);
    }
    pub fn seen(&self, newest: u64) {
        Files::put(
            &self.seen_file(),
            &json!({"schema": 1, "newest_issued_at": newest, "kept": null, "inbox": null}).to_string(),
        );
    }
    pub fn extension(&self, name: &str, token: &str) {
        Files::put(&self.ext_dir().join(name), token);
    }
    pub fn block(&self, shop: &str) -> Licence {
        Licence {
            lease_file: self.lease_file(),
            seen_file: Some(self.seen_file()),
            extensions_dir: Some(self.ext_dir()),
            deployment: "acme-vps-1".into(),
            shop: shop.into(),
            wind_down_refuses: vec!["create_link".into()],
            stopped_refuses: vec!["create_link".into(), "send".into()],
            owner_numbers: vec!["+91 98765 43210".into()],
            recipient_field: None,
            ..Default::default()
        }
    }
}

pub struct Shop {
    pub g: G,
    pub double: String,
    pub files: Files,
}

pub fn open(mode: &'static str, files: Files, shop: &str) -> Shop {
    need_test_key();
    let double = double();
    let block = files.block(shop);
    let mut o = Opts::new(mode, &double, shop_bundle());
    o.tweak = Some(Box::new(move |c| c.licence = Some(block)));
    Shop { g: start(o), double, files }
}

pub fn link(s: &Shop) -> geo_gateway::http::Response {
    post(&s.g.proxy, "tok-py", "/v1/links", &json!({"amount": 50000, "description": "deposit"}))
}

pub fn refund_call(s: &Shop, n: u32) -> geo_gateway::http::Response {
    post(&s.g.proxy, "tok-py", "/v1/refunds", &refund("o-1", "10.00", &format!("r-{n}")))
}

pub fn send_to(s: &Shop, to: &str) -> geo_gateway::http::Response {
    post(&s.g.proxy, "tok-py", "/v1/messages", &json!({"to": to, "subject": "s", "body": "b"}))
}

pub fn suspended(r: &geo_gateway::http::Response) -> bool {
    let b = body(r);
    r.status == 402
        && b["guard"]["code"] == "subscription_suspended"
        && b["guard"]["reason_code"] == "subscription_suspended"
        && b["guard"]["sent"] == "no"
        && b["guard"]["retry"] == "no"
        && b["guard"]["reason"].as_str().is_some_and(|w| w.starts_with("subscription_suspended:"))
}

pub fn status_of(s: &Shop) -> J {
    admin_get(&s.g, "/admin/licence")
}
