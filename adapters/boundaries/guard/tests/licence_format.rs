//! The licence lease's format in Rust (plan B13, ADR-0062): every one of fleet's test vectors
//! (`apps/fleet/test/fixtures/licence-vectors.json`, read in place) goes through Guard's verifier and fleet's rules, and
//! Guard must give fleet's answer on each: the two good tokens, the twelve refusals with their exact code, the replay
//! cases and the state rule (a server clock set back among them). Then the cases the vectors do not sign (a payload that
//! is not JSON, a shop with a field missing or added, a longer token), signed here with the same RFC 8032 test key; the
//! keys file both build.rs and these tests read; and the `[licence]` block's checks in guard.toml.
//!
//! No build-time key is needed: the key comes from the test vectors and is passed in.

use base64::Engine as _;
use ed25519_dalek::Signer as _;
use geo_guard::config::Config;
use geo_guard::licence::{self, CheckCode, Kind, Mark, Payload, State};
use serde_json::{Value as J, json};
use std::path::PathBuf;

fn vectors() -> J {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../apps/fleet/test/fixtures/licence-vectors.json");
    serde_json::from_slice(&std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
}

fn hex32(s: &str) -> [u8; 32] {
    hex::decode(s).unwrap().try_into().unwrap()
}

fn test_key() -> [u8; 32] {
    hex32(vectors()["test_key"]["public_hex"].as_str().unwrap())
}

fn kind_of(s: &str) -> Kind {
    if s == "lease" { Kind::Lease } else { Kind::Extension }
}

fn code(c: CheckCode) -> &'static str {
    c.as_str()
}

/// Sign a payload with RFC 8032's TEST 1 key, as fleet's `signPayload` does.
fn sign(prefix: &str, payload: &str) -> String {
    let v = vectors();
    let seed = hex32(v["test_key"]["seed_hex"].as_str().unwrap());
    let sk = ed25519_dalek::SigningKey::from_bytes(&seed);
    let kid = v["test_key"]["kid"].as_str().unwrap();
    let b = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let head = format!("{prefix}.{kid}.{}", b.encode(payload.as_bytes()));
    format!("{head}.{}", b.encode(sk.sign(head.as_bytes()).to_bytes()))
}

#[test]
fn the_test_key_and_its_id_are_fleets() {
    let v = vectors();
    let k = test_key();
    assert_eq!(licence::kid_of(&k), v["test_key"]["kid"].as_str().unwrap());
    assert_eq!(licence::kid_of(&k), licence::TEST_KID);
    // The seed's public half is the public key the vectors name.
    let sk = ed25519_dalek::SigningKey::from_bytes(&hex32(v["test_key"]["seed_hex"].as_str().unwrap()));
    assert_eq!(sk.verifying_key().to_bytes(), k);
}

#[test]
fn every_good_token_checks_and_reads_as_its_payload() {
    let v = vectors();
    let keys = [test_key()];
    for t in v["valid"].as_array().unwrap() {
        let name = t["name"].as_str().unwrap();
        let token = t["token"].as_str().unwrap();
        let want: J = serde_json::from_str(t["payload_json"].as_str().unwrap()).unwrap();
        // The signing input is the first three parts as sent.
        assert_eq!(token.rsplitn(2, '.').nth(1).unwrap(), t["signing_input"].as_str().unwrap(), "{name}");
        let (payload, kid) = licence::check(token, kind_of(t["kind"].as_str().unwrap()), &keys)
            .unwrap_or_else(|c| panic!("{name}: refused with {}", c.as_str()));
        assert_eq!(kid, licence::TEST_KID, "{name}");
        match payload {
            Payload::Lease(l) => {
                assert_eq!(l.deployment, want["deployment"].as_str().unwrap(), "{name}");
                assert_eq!(l.serial, want["serial"].as_u64().unwrap(), "{name}");
                assert_eq!(l.issued_at, want["issued_at"].as_u64().unwrap(), "{name}");
                let shops: Vec<J> = l.shops.iter().map(|s| s.to_json()).collect();
                assert_eq!(J::Array(shops), want["shops"], "{name}: every shop field, in order");
            }
            Payload::Extension(e) => {
                assert_eq!(json!(e.deployments), want["deployments"], "{name}");
                assert_eq!(e.issued_at, want["issued_at"].as_u64().unwrap(), "{name}");
                assert_eq!(e.until, want["until"].as_u64().unwrap(), "{name}");
                assert!(e.covers("acme-vps-1") && e.covers("any-other"), "{name}: * covers every deployment");
            }
            Payload::Enterprise(ent) => {
                assert_eq!(ent.licence_id, want["licence_id"].as_str().unwrap(), "{name}");
            }
        }
    }
}

#[test]
fn every_refusal_is_refused_with_fleets_code() {
    let v = vectors();
    let keys = [test_key()];
    let invalid = v["invalid"].as_array().unwrap();
    assert_eq!(invalid.len(), 12, "fleet's twelve refusals");
    for t in invalid {
        let name = t["name"].as_str().unwrap();
        let got = licence::check(t["token"].as_str().unwrap(), kind_of(t["kind"].as_str().unwrap()), &keys);
        assert_eq!(got.map(|_| "accepted").unwrap_or_else(code), t["code"].as_str().unwrap(), "{name}");
    }
}

#[test]
fn no_built_in_key_means_every_token_is_an_unknown_key() {
    let v = vectors();
    for t in v["valid"].as_array().unwrap() {
        let got = licence::check(t["token"].as_str().unwrap(), kind_of(t["kind"].as_str().unwrap()), &[]);
        assert_eq!(got.err(), Some(CheckCode::UnknownKey));
    }
}

#[test]
fn replay_follows_fleets_rule() {
    let v = vectors();
    let mark = |j: &J| Mark { serial: j["serial"].as_u64().unwrap(), issued_at: j["issued_at"].as_u64().unwrap() };
    for t in v["replay"].as_array().unwrap() {
        let kept = (!t["kept"].is_null()).then(|| mark(&t["kept"]));
        assert_eq!(licence::newer_than(mark(&t["incoming"]), kept), t["take"].as_bool().unwrap(), "{}", t["name"]);
    }
}

#[test]
fn the_state_rule_follows_fleets_on_every_case_a_clock_set_back_included() {
    let v = vectors();
    let effective = v["effective"].as_array().unwrap();
    assert_eq!(effective.len(), 8);
    for t in effective {
        let name = t["name"].as_str().unwrap();
        // The shop as a lease carries it: read through the same field checks as a signed one.
        let s = &t["shop"];
        let lease =
            json!({"deployment": "acme-vps-1", "issued_at": 1, "kind": "lease", "serial": 1, "shops": [s], "v": 1});
        let (l, _) = licence::check_lease(&sign("gl1", &lease.to_string()), &[test_key()]).unwrap();
        let now = licence::server_now(t["clock"].as_u64().unwrap(), t["newest_issued_at"].as_u64().unwrap());
        let state = licence::effective_state(&l.shops[0], now, t["extension_until"].as_u64().unwrap());
        assert_eq!(state.as_str(), t["state"].as_str().unwrap(), "{name}");
        assert_eq!(licence::takes_new_work(state), t["new_work"].as_bool().unwrap(), "{name}");
        assert_eq!(licence::allows_recovery(state), t["recovery"].as_bool().unwrap(), "{name}");
    }
    // A clock set back: judged at the newest issue time taken, not at the clock.
    assert_eq!(licence::server_now(100, 250), 250);
    assert_eq!(licence::server_now(300, 250), 300);
}

/// A lease whose one shop is `shop`, as fleet writes it (canonical: keys sorted, no spaces).
fn lease_text(shop: &J) -> String {
    json!({"deployment": "acme-vps-1", "issued_at": 1796700000u64, "kind": "lease", "serial": 7, "shops": [shop], "v": 1})
        .to_string()
}

fn a_shop() -> J {
    json!({"expires": 1799260200u64, "export_until": null, "grace_days": 30, "id": "chai-point", "notice": null,
        "paid_through": 1796668200u64, "plan": "basic", "state": "active", "stop_at": null})
}

#[test]
fn what_the_vectors_do_not_sign_is_refused_too() {
    let keys = [test_key()];
    let lease = |t: &str| licence::check_lease(&sign("gl1", t), &keys).err().map(code);
    assert_eq!(lease(&lease_text(&a_shop())), None, "the shop as fleet writes it");
    assert_eq!(lease("not json"), Some("not_json"));
    assert_eq!(lease("[1]"), Some("wrong_version"), "a list is not a version-1 payload");
    let mut missing = a_shop();
    missing.as_object_mut().unwrap().remove("notice");
    assert_eq!(lease(&lease_text(&missing)), Some("wrong_shape"), "a shop with eight fields");
    let mut extra = a_shop();
    extra["note"] = json!("x");
    assert_eq!(lease(&lease_text(&extra)), Some("wrong_shape"), "a shop with ten fields");
    let mut number_id = a_shop();
    number_id["id"] = json!(123);
    assert_eq!(lease(&lease_text(&number_id)), Some("wrong_shape"), "an id is text");
    let mut big = a_shop();
    big["expires"] = json!(9_007_199_254_740_992u64);
    assert_eq!(lease(&lease_text(&big)), Some("wrong_shape"), "past 2^53 - 1");
    let mut caps = a_shop();
    caps["id"] = json!("Chai-Point");
    assert_eq!(lease(&lease_text(&caps)), Some("wrong_shape"), "an id in capitals");
    let mut top: J = serde_json::from_str(&lease_text(&a_shop())).unwrap();
    top["extra"] = json!(1);
    assert_eq!(lease(&top.to_string()), Some("wrong_shape"), "a seventh field");
    let mut kind: J = serde_json::from_str(&lease_text(&a_shop())).unwrap();
    kind["kind"] = json!("extension");
    assert_eq!(lease(&kind.to_string()), Some("wrong_kind"), "an extension's kind under the lease prefix");
    // Extensions.
    let ext = |t: &str| licence::check_extension(&sign("gx1", t), &keys).err().map(code);
    let good = json!({"deployments": ["acme-vps-1"], "issued_at": 1, "kind": "extension", "until": 2, "v": 1});
    assert_eq!(ext(&good.to_string()), None);
    let mut empty = good.clone();
    empty["deployments"] = json!([]);
    assert_eq!(ext(&empty.to_string()), Some("wrong_shape"), "an extension names at least one deployment");
    let mut bad = good.clone();
    bad["deployments"] = json!(["Acme"]);
    assert_eq!(ext(&bad.to_string()), Some("wrong_shape"));
    // Length: refused before anything else.
    let long = format!("gl1.{}", "a".repeat(licence::MAX_TOKEN_BYTES));
    assert_eq!(licence::check(&long, Kind::Lease, &keys).err(), Some(CheckCode::TooLong));
    // Another key's signature over the same bytes (a key that is not built in).
    let other = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
    let k = other.verifying_key().to_bytes();
    let token = sign("gl1", &lease_text(&a_shop()));
    assert_eq!(licence::check(&token, Kind::Lease, &[k]).err(), Some(CheckCode::UnknownKey));
}

#[test]
fn extension_covers_its_deployments_only() {
    let keys = [test_key()];
    let t = json!({"deployments": ["acme-vps-1", "b-2"], "issued_at": 1, "kind": "extension", "until": 2, "v": 1});
    let (e, _) = licence::check_extension(&sign("gx1", &t.to_string()), &keys).unwrap();
    assert!(e.covers("acme-vps-1") && e.covers("b-2") && !e.covers("c-3"));
}

#[test]
fn the_keys_file_is_read_one_way() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // The committed placeholder holds no key: a Guard built from it checks no lease.
    let placeholder = std::fs::read_to_string(root.join("licence-keys.txt")).unwrap();
    assert_eq!(geo_guard::licence_keys::parse(&placeholder).unwrap(), Vec::<[u8; 32]>::new());
    // The test fixture holds RFC 8032's key, and only it.
    let fixture = std::fs::read_to_string(root.join("tests/fixtures/licence-test-key.txt")).unwrap();
    assert_eq!(geo_guard::licence_keys::parse(&fixture).unwrap(), vec![test_key()]);
    // Notes, blank lines and capitals are fine; anything else names its line.
    let k = hex::encode(test_key());
    let two = format!("# a note\n\n{}  # upper case\n{}\n", k.to_uppercase(), "ab".repeat(32));
    assert_eq!(geo_guard::licence_keys::parse(&two).unwrap().len(), 2);
    let pem = "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=\n-----END PUBLIC KEY-----\n";
    assert!(geo_guard::licence_keys::parse(pem).unwrap_err().starts_with("line 1:"));
    assert!(geo_guard::licence_keys::parse(&format!("{k}\n{k}\n")).unwrap_err().contains("twice"));
    assert!(geo_guard::licence_keys::parse(&k[..63]).is_err());
}

#[test]
fn the_keys_decide_the_kind_of_build_and_the_test_key_never_sits_beside_another() {
    use geo_guard::licence_keys::{Build, TEST_PUBLIC_KEY, build_of, check_mix};
    assert_eq!(TEST_PUBLIC_KEY, test_key(), "RFC 8032's TEST 1 public key, fleet's vectors' key");
    assert_eq!(build_of(&[]), Build::Placeholder);
    assert_eq!(build_of(&[test_key()]), Build::Test);
    assert_eq!(build_of(&[[0xab; 32]]), Build::Production);
    assert_eq!(build_of(&[[0xab; 32], [0xcd; 32]]), Build::Production, "a rotation: two production keys");
    assert!(check_mix(&[test_key()]).is_ok() && check_mix(&[[0xab; 32], [0xcd; 32]]).is_ok());
    let mixed = check_mix(&[[0xab; 32], test_key()]).unwrap_err();
    assert!(mixed.contains("published test key is listed beside other keys"), "{mixed}");
}

#[test]
fn the_built_in_keys_are_ed25519_points_and_named_where_they_came_from() {
    for k in licence::built_in_keys() {
        assert!(ed25519_dalek::VerifyingKey::from_bytes(k).is_ok(), "{}", licence::kid_of(k));
    }
    match licence::keys_from() {
        "placeholder" => assert!(licence::built_in_keys().is_empty(), "the placeholder holds no key"),
        "GEO_GUARD_LICENCE_KEYS" => assert!(!licence::built_in_keys().is_empty()),
        other => panic!("unknown source {other}"),
    }
}

#[test]
fn the_states_are_fleets_five() {
    for s in ["active", "reminder", "warning", "wind_down", "stopped"] {
        assert_eq!(State::parse(s).unwrap().as_str(), s);
    }
    assert_eq!(State::parse("paused"), None);
}

// ------------------------------------------------------------------ [licence] in guard.toml

const BASE: &str = r#"
listen = "127.0.0.1:0"
admin_listen = "127.0.0.1:0"
deployment = "glow-salon-razorpay"
tenant = "glow-salon"
tool = "razorpay"
mode = "enforce"
upstream = "127.0.0.1:1"
state = "state.db"
bundle = "bundle.json"

[[admins]]
id = "ops"
token_sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
"#;

const BLOCK: &str = r#"
[licence]
lease_file = "licence/lease"
seen_file = "licence/seen.json"
extensions_dir = "licence/extensions"
deployment = "acme-vps-1"
shop = "glow-salon"
wind_down_refuses = ["create_link", "insert"]
stopped_refuses = ["create_link", "insert", "send"]
owner_numbers = ["+91 98765 43210"]
"#;

fn load(text: &str) -> Result<Config, String> {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("guard.toml");
    std::fs::write(&p, text).unwrap();
    Config::load(&p).map(|mut c| {
        // Paths are relative to the file: make them comparable after the folder goes.
        if let Some(l) = c.licence.as_mut() {
            l.lease_file = l.lease_file.strip_prefix(dir.path()).unwrap().to_path_buf();
        }
        c
    })
}

#[test]
fn the_licence_block_is_read_with_paths_beside_the_file() {
    let c = load(&format!("{BASE}{BLOCK}")).unwrap();
    let l = c.licence.unwrap();
    assert_eq!(l.lease_file, PathBuf::from("licence/lease"));
    assert_eq!((l.deployment.as_str(), l.shop.as_str(), l.recipient_field()), ("acme-vps-1", "glow-salon", "to"));
    assert_eq!(l.stopped_refuses, ["create_link", "insert", "send"]);
    assert!(load(BASE).unwrap().licence.is_none(), "absent: no licence check");
}

#[test]
fn a_licence_list_never_names_what_must_always_go_through() {
    for op in [
        "refund",
        "refund_lookup",
        "cancel_link",
        "read_number",
        "list_links",
        "list",
        "get",
        "get_calendar",
        "patch",
        "delete",
    ] {
        let text =
            format!("{BASE}{}", BLOCK.replace(r#"["create_link", "insert"]"#, &format!(r#"["create_link", "{op}"]"#)));
        let e = load(&text).unwrap_err();
        assert!(e.contains(&format!("names {op}")) && e.contains("never refuses"), "{op}: {e}");
    }
    let bad_shop = format!("{BASE}{}", BLOCK.replace(r#"shop = "glow-salon""#, r#"shop = "Glow Salon""#));
    assert!(load(&bad_shop).unwrap_err().contains("licence.shop"));
    let bad_number = format!("{BASE}{}", BLOCK.replace("+91 98765 43210", "owner"));
    assert!(load(&bad_number).unwrap_err().contains("owner_numbers"));
    let no_file = format!("{BASE}{}", BLOCK.replace(r#"lease_file = "licence/lease""#, ""));
    assert!(load(&no_file).unwrap_err().contains("lease_file"));
}

#[test]
fn an_unknown_setting_or_table_is_refused_by_name() {
    let e = load(&format!("{BASE}{BLOCK}leese = 1\n")).unwrap_err();
    assert!(e.contains("leese"), "{e}");
    let e = load(&format!("{BASE}\n[licnce]\nshop = \"x\"\n")).unwrap_err();
    assert!(e.contains("licnce"), "{e}");
    let e = load(&format!("mood = \"enforce\"\n{BASE}")).unwrap_err();
    assert!(e.contains("mood"), "{e}");
    let e = load(&format!(
        "{BASE}\n[[agents]]\nid = \"a\"\ntoken_sha256 = \"00\"\ntenant = \"glow-salon\"\nname = \"x\"\n"
    ))
    .unwrap_err();
    assert!(e.contains("name"), "{e}");
    let e = load(&format!("{BASE}token = \"x\"\n")).unwrap_err();
    assert!(e.contains("token"), "{e}");
}

#[test]
fn every_guard_toml_the_monorepo_ships_still_loads() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../deploy");
    let mut seen = 0;
    for dir in [
        "pathways/bookings/razorpay",
        "pathways/bookings/whatsapp-cloud",
        "pathways/bookings/google-calendar",
        "pathways/bookings/model-openai",
        "pathways/bookings/model-anthropic",
    ] {
        let text = std::fs::read_to_string(root.join(dir).join("guard.toml")).unwrap();
        // The secrets are file references; give each a file.
        let tmp = tempfile::tempdir().unwrap();
        let mut out = String::new();
        let mut rest = text.as_str();
        while let Some(i) = rest.find("${file:") {
            out.push_str(&rest[..i]);
            let after = &rest[i + 7..];
            let end = after.find('}').unwrap();
            let f = tmp.path().join(format!("s{}", out.len()));
            std::fs::write(&f, "x").unwrap();
            out.push_str(&format!("${{file:{}}}", f.display()));
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        let p = tmp.path().join("guard.toml");
        std::fs::write(&p, out).unwrap();
        let c = Config::load(&p).unwrap_or_else(|e| panic!("{dir}: {e}"));
        // The per-shop Guards carry the bundle's [licence] block; the model Guard serves the whole server and does not.
        assert_eq!(c.licence.is_some(), !dir.contains("model-"), "{dir}");
        seen += 1;
    }
    assert_eq!(seen, 5);
}

#[test]
fn enterprise_and_fde_offline_licence_tokens_verify_and_config_loads() {
    use ed25519_dalek::SigningKey;
    use geo_guard::licence::{self, CheckCode, EnterpriseLicence, Held};

    let sk = SigningKey::from_bytes(&[0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c, 0xc4, 0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae, 0x7f, 0x60]);
    let pk = sk.verifying_key().to_bytes();
    let now_ms = 1_800_000_000_000u64;
    let ent = EnterpriseLicence {
        licence_id: "ent-001".into(),
        client: "Acme Global".into(),
        plan: "enterprise".into(),
        tenant: "acme".into(),
        features: vec!["oidc".into(), "webhook".into()],
        max_agents: 20,
        issued_at_ms: now_ms,
        expires_at_ms: now_ms + 365 * 86_400_000,
    };
    let tok = licence::sign_enterprise(&sk, &ent);
    let (decoded, kid) = licence::check_enterprise(&tok, &[pk]).unwrap();
    assert_eq!(decoded, ent);
    assert_eq!(kid, licence::TEST_KID);

    // Tampered token fails signature check.
    let mut bad = tok.clone();
    bad.replace_range(bad.len() - 1.., if bad.ends_with('A') { "B" } else { "A" });
    assert!(matches!(licence::check_enterprise(&bad, &[pk]), Err(CheckCode::BadSignature | CheckCode::NotBase64url)));

    // Config with [licence] mode = "enterprise" loads without deployment/shop.
    let tmp = tempfile::tempdir().unwrap();
    let lic_path = tmp.path().join("enterprise.ge1");
    std::fs::write(&lic_path, format!("{tok}\n")).unwrap();
    let cfg_path = tmp.path().join("guard.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
schema = 2
listen = "127.0.0.1:0"
admin_listen = "127.0.0.1:0"
deployment = "acme-ent"
tenant = "acme"
tool = "payments"
mode = "enforce"
upstream = "127.0.0.1:9"
state = "state.db"
bundle = "bundle.json"

[[admins]]
id = "admin"
token_sha256 = "{}"

[licence]
mode = "enterprise"
licence_file = "{}"
"#,
            geo_guard::util::sha256_hex("tok-admin"),
            lic_path.display()
        ),
    )
    .unwrap();
    let cfg = Config::load(&cfg_path).unwrap();
    let lc = cfg.licence.as_ref().unwrap();
    assert!(lc.is_enterprise());
    let files = licence::files(lc);
    let held = licence::read_for_tenant(lc, &cfg.tenant, &[pk], &Held::default(), &files, now_ms);
    let s = licence::standing_with_agents(lc, &held, now_ms / 1000, 0, true, 1);
    assert_eq!(s.label(), "active");
}
