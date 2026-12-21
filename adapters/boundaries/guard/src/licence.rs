//! The signed licence lease (plan B13): Guard's offline check, and the wind-down it enforces (ADR-0062). The format is
//! fleet's, byte for byte (ADR-0059; the reference is `apps/fleet/src/lease.ts`, and fleet's test vectors,
//! `apps/fleet/test/fixtures/licence-vectors.json`, run through this module in `tests/licence_format.rs`).
//!
//! ```text
//! gl1.<kid>.<payload>.<sig>   a lease          gx1.<kid>.<payload>.<sig>   an emergency extension
//! ```
//!
//! The Ed25519 signature (RFC 8032) covers the ASCII of the first three parts exactly as received, so nothing is ever
//! re-encoded; only then is the payload read, field by field, with the exact keys version 1 lists. The public keys are
//! built into the binary (`build.rs`: the placeholder `licence-keys.txt`, or the file `GEO_GUARD_LICENCE_KEYS` names). A
//! key that comes inside a token is never trusted: the kid only picks among the built-in ones.
//!
//! What Guard does with it:
//! - [`read`] takes the files `[licence]` names (the lease, the bundle's `seen.json`, the extensions) and keeps the newest
//!   good lease for this deployment. A missing, broken, older or foreign lease file changes nothing: the lease taken
//!   before stays in force. Its sense of time never goes back.
//! - `Guard::licence_now` (engine side, below) works the shop's state out on every call from the clock, because a lease
//!   that runs out changes no file.
//! - [`refusal`] says whether that state refuses the operation. The engine and the tripwires call the same function.
//!
//! What the build adds (ADR-0070, plan decision 39: "Guard refuses to run a builder's shop without a lease"). The keys
//! built in decide it ([`build`]), never a setting:
//! - a build with keys (the test key, or fleet's production keys) holds a shop with a `[licence]` block to the lease:
//!   no good lease for this server, or a lease that does not list the shop, is [`Standing::Unlicensed`], and
//!   [`refusal_unlicensed`] refuses everything but what a licence never refuses (refunds, cancellations, reads, lists,
//!   `patch`, `delete`) and a send to the owner's number. A lease that has run out is still the wind-down, unchanged;
//! - a build with production keys also refuses to start a Guard that serves a shop without the block
//!   ([`block_missing`]). Only a Guard whose every route is `chat` (the model Guard, which serves the whole server)
//!   runs without one;
//! - the placeholder build (no key) restricts nothing, as before.

use crate::config::{self, lease_id, phone_digits};
pub use crate::licence_keys::Build;
use base64::Engine as _;
use geo_contracts::{PolicyBundle, RouteKind, Value};
use serde_json::{Map, Value as J, json};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::Path;

include!(concat!(env!("OUT_DIR"), "/licence_keys.rs"));

pub const LEASE_PREFIX: &str = "gl1";
pub const EXTENSION_PREFIX: &str = "gx1";
/// Offline enterprise / FDE signed licence prefix (D92 #7).
pub const ENTERPRISE_PREFIX: &str = "ge1";
/// A token longer than this is refused before anything else is looked at.
pub const MAX_TOKEN_BYTES: usize = 64 * 1024;
/// RFC 8032's published TEST 1 key, which fleet's test vectors are signed with. Anyone can sign with it.
pub const TEST_KID: &str = "21fe31dfa154a261";
/// The most extension files read from `extensions_dir` (sorted by name).
pub const MAX_EXTENSIONS: usize = 64;
/// The largest whole number a lease holds (JavaScript's `Number.MAX_SAFE_INTEGER`).
const MAX_SAFE: u64 = 9_007_199_254_740_991;

/// The public keys built into this binary.
pub fn built_in_keys() -> &'static [[u8; 32]] {
    BUILT_IN_KEYS
}

/// Where the built-in keys came from: `"GEO_GUARD_LICENCE_KEYS"` (a release or test build) or `"placeholder"` (none).
pub fn keys_from() -> &'static str {
    KEYS_FROM
}

/// The kind of build this binary is, from the keys built into it (ADR-0070). Nothing in `guard.toml` or the environment
/// changes it in a shipped binary. A `test-hooks` build (never shipped) may be told it is a production build with
/// `GEO_GUARD_TEST_LICENCE_BUILD=production`, so the tests can run a release's rules on the test key.
pub fn build() -> Build {
    #[cfg(feature = "test-hooks")]
    if std::env::var("GEO_GUARD_TEST_LICENCE_BUILD").as_deref() == Ok("production") && !built_in_keys().is_empty() {
        return Build::Production;
    }
    crate::licence_keys::build_of(built_in_keys())
}

/// Whether this build holds a shop with a `[licence]` block to the lease: no good lease listing the shop is no licence.
/// Every build with a key does; the placeholder cannot take a lease, so it restricts nothing.
pub fn enforcing() -> bool {
    build() != Build::Placeholder
}

/// Whether a policy serves only `chat`: the model Guard's one operation (one route per model endpoint). Such a Guard
/// serves the whole server, not one shop, so it runs without a `[licence]` block. Every route must be a REST route named
/// `chat`; a policy with no route, an MCP route or any other operation serves a shop's tool.
pub fn serves_only_chat(bundle: &PolicyBundle) -> bool {
    !bundle.routes.is_empty() && bundle.routes.iter().all(|r| r.kind == RouteKind::Rest && r.operation == "chat")
}

/// Why a Guard may not start (or a policy may not be rolled out, or a reload applied) without the `[licence]` block, in
/// plain words for the builder: in a production build, a Guard that serves a shop needs it. `None` when it may: the
/// block is there, the build is not a release, or the policy serves only `chat` (the model Guard). One function for
/// every place a policy and a configuration meet, so they cannot disagree.
pub fn block_missing(bundle: &PolicyBundle, has_block: bool) -> Option<String> {
    if has_block || build() != Build::Production || serves_only_chat(bundle) {
        return None;
    }
    Some("this Guard serves a shop, and this release of Guard runs a shop only under Geometer's licence: guard.toml has no [licence] block. The block names the server's lease, which Geometer's fleet signs. Pair the server with Geometer (the install command does it and writes the lease, or run `geometer init` with --licence-key), then deploy the shop again with the deploy bundle, which writes the block. Do not remove the block by hand".into())
}

/// The key id: the first 8 bytes of SHA-256 over the 32-byte public key, as 16 lowercase hex characters.
pub fn kid_of(key: &[u8; 32]) -> String {
    hex::encode(&Sha256::digest(key)[..8])
}

// ------------------------------------------------------------------ the payload

/// Where a shop is in the gentle wind-down. Day 0 is the due date of its oldest unpaid invoice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Active,
    Reminder,
    Warning,
    WindDown,
    Stopped,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Active => "active",
            State::Reminder => "reminder",
            State::Warning => "warning",
            State::WindDown => "wind_down",
            State::Stopped => "stopped",
        }
    }
    pub fn parse(s: &str) -> Option<State> {
        Some(match s {
            "active" => State::Active,
            "reminder" => State::Reminder,
            "warning" => State::Warning,
            "wind_down" => State::WindDown,
            "stopped" => State::Stopped,
            _ => return None,
        })
    }
}

/// One paid shop in a lease. Times are whole seconds since 1970 (UTC).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shop {
    pub id: String,
    pub plan: String,
    pub state: State,
    pub paid_through: u64,
    pub grace_days: u64,
    /// When the lease stops covering new work for the shop if nothing newer arrives.
    pub expires: u64,
    pub stop_at: Option<u64>,
    pub export_until: Option<u64>,
    pub notice: Option<String>,
}

impl Shop {
    pub fn to_json(&self) -> J {
        json!({"id": self.id, "plan": self.plan, "state": self.state.as_str(), "paid_through": self.paid_through,
            "grace_days": self.grace_days, "expires": self.expires, "stop_at": self.stop_at,
            "export_until": self.export_until, "notice": self.notice})
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub deployment: String,
    pub serial: u64,
    pub issued_at: u64,
    pub shops: Vec<Shop>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extension {
    /// The deployments it covers, or `["*"]` for every one.
    pub deployments: Vec<String>,
    pub issued_at: u64,
    pub until: u64,
}

impl Extension {
    pub fn covers(&self, deployment: &str) -> bool {
        self.deployments.iter().any(|d| d == "*" || d == deployment)
    }
}

/// An offline enterprise or FDE signed licence (`ge1.`, D92 #7): verified against the compiled-in Ed25519 keys with
/// zero fleet phone-home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnterpriseLicence {
    pub licence_id: String,
    pub client: String,
    /// `"enterprise"` or `"fde"`.
    pub plan: String,
    /// Authorised tenant id, or `"*"` for FDE multi-tenant (only permitted when `plan == "fde"`).
    pub tenant: String,
    pub features: Vec<String>,
    /// Maximum configured agents allowed (0 = unlimited).
    pub max_agents: u64,
    /// Issue timestamp in milliseconds since Unix epoch (0 when omitted).
    pub issued_at_ms: u64,
    /// Expiry timestamp in milliseconds since Unix epoch.
    pub expires_at_ms: u64,
}

impl EnterpriseLicence {
    /// Whether this licence covers `tenant`. Wildcard `"*"` is only authorised on the `"fde"` plan.
    pub fn covers_tenant(&self, tenant: &str) -> bool {
        self.tenant == tenant || (self.plan == "fde" && self.tenant == "*")
    }

    pub fn to_json(&self) -> J {
        json!({
            "licence_id": self.licence_id,
            "client": self.client,
            "plan": self.plan,
            "tenant": self.tenant,
            "features": self.features,
            "max_agents": self.max_agents,
            "issued_at_ms": self.issued_at_ms.to_string(),
            "expires_at_ms": self.expires_at_ms.to_string(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Lease,
    Extension,
    Enterprise,
}

impl Kind {
    fn prefix(self) -> &'static str {
        match self {
            Kind::Lease => LEASE_PREFIX,
            Kind::Extension => EXTENSION_PREFIX,
            Kind::Enterprise => ENTERPRISE_PREFIX,
        }
    }
    fn word(self) -> &'static str {
        match self {
            Kind::Lease => "lease",
            Kind::Extension => "extension",
            Kind::Enterprise => "enterprise",
        }
    }
}

/// Why a token was refused: fleet's `CheckCode`, the same names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckCode {
    TooLong,
    NotFourParts,
    WrongKind,
    UnknownKey,
    NotBase64url,
    BadSignature,
    NotJson,
    WrongVersion,
    WrongShape,
}

impl CheckCode {
    pub fn as_str(self) -> &'static str {
        match self {
            CheckCode::TooLong => "too_long",
            CheckCode::NotFourParts => "not_four_parts",
            CheckCode::WrongKind => "wrong_kind",
            CheckCode::UnknownKey => "unknown_key",
            CheckCode::NotBase64url => "not_base64url",
            CheckCode::BadSignature => "bad_signature",
            CheckCode::NotJson => "not_json",
            CheckCode::WrongVersion => "wrong_version",
            CheckCode::WrongShape => "wrong_shape",
        }
    }
    /// In plain words, for the admin view and the log. Never the token itself.
    pub fn words(self) -> &'static str {
        match self {
            CheckCode::TooLong => "it is longer than any lease could be",
            CheckCode::NotFourParts => "it is not four parts joined by dots",
            CheckCode::WrongKind => {
                "it is not the kind of token expected here (a lease starts gl1., an extension gx1., an enterprise licence ge1.)"
            }
            CheckCode::UnknownKey => "it is not signed by a key built into this Guard",
            CheckCode::NotBase64url => "a part of it is not in the exact base64url form",
            CheckCode::BadSignature => "its signature does not match: it was changed, or not signed by fleet",
            CheckCode::NotJson => "what it carries is not JSON",
            CheckCode::WrongVersion => "it is not a version-1 token",
            CheckCode::WrongShape => "what it carries does not have the version-1 fields",
        }
    }
}

/// A token that checked: what it says, and the key that signed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    Lease(Lease),
    Extension(Extension),
    Enterprise(EnterpriseLicence),
}

// ------------------------------------------------------------------ checking a token

/// Base64url with no padding, in its one exact form: only `A-Z a-z 0-9 - _`, never a length that leaves one character
/// over, and the text must encode the bytes back to itself (no non-zero trailing bits).
fn unb64url(text: &str) -> Option<Vec<u8>> {
    if !text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') || text.len() % 4 == 1 {
        return None;
    }
    let e = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let bytes = e.decode(text).ok()?;
    (e.encode(&bytes) == text).then_some(bytes)
}

/// Fleet's `checkToken`, the same checks in the same order: exactly a token of the expected kind, signed by one of
/// `keys`, and only then the payload. Replay is the caller's check ([`newer_than`]).
pub fn check(token: &str, kind: Kind, keys: &[[u8; 32]]) -> Result<(Payload, String), CheckCode> {
    if token.len() > MAX_TOKEN_BYTES {
        return Err(CheckCode::TooLong);
    }
    let parts: Vec<&str> = token.split('.').collect();
    let &[prefix, kid, body, sig] = parts.as_slice() else { return Err(CheckCode::NotFourParts) };
    if prefix != kind.prefix() {
        return Err(CheckCode::WrongKind);
    }
    let lower_hex = kid.len() == 16 && kid.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let key = if lower_hex { keys.iter().find(|k| kid_of(k) == kid) } else { None };
    let Some(key) = key else { return Err(CheckCode::UnknownKey) };
    let (Some(payload), Some(sig)) = (unb64url(body), unb64url(sig)) else { return Err(CheckCode::NotBase64url) };
    let Ok(sig) = <[u8; 64]>::try_from(sig.as_slice()) else { return Err(CheckCode::NotBase64url) };
    let signed = format!("{prefix}.{kid}.{body}");
    let good = ed25519_dalek::VerifyingKey::from_bytes(key)
        .is_ok_and(|k| k.verify_strict(signed.as_bytes(), &ed25519_dalek::Signature::from_bytes(&sig)).is_ok());
    if !good {
        return Err(CheckCode::BadSignature);
    }
    let Ok(v) = serde_json::from_str::<J>(&String::from_utf8_lossy(&payload)) else { return Err(CheckCode::NotJson) };
    let Some(o) = v.as_object().filter(|o| o.get("v").and_then(J::as_f64) == Some(1.0)) else {
        return Err(CheckCode::WrongVersion);
    };
    if o.get("kind").and_then(J::as_str) != Some(kind.word()) {
        return Err(CheckCode::WrongKind);
    }
    let payload = match kind {
        Kind::Lease => lease_from(o).map(Payload::Lease),
        Kind::Extension => extension_from(o).map(Payload::Extension),
        Kind::Enterprise => enterprise_from(o).map(Payload::Enterprise),
    };
    payload.map(|p| (p, kid.to_string())).ok_or(CheckCode::WrongShape)
}

/// A lease token checked with `keys`: the lease and its key id.
pub fn check_lease(token: &str, keys: &[[u8; 32]]) -> Result<(Lease, String), CheckCode> {
    match check(token, Kind::Lease, keys)? {
        (Payload::Lease(l), kid) => Ok((l, kid)),
        _ => Err(CheckCode::WrongKind),
    }
}

/// An extension token checked with `keys`: the extension and its key id.
pub fn check_extension(token: &str, keys: &[[u8; 32]]) -> Result<(Extension, String), CheckCode> {
    match check(token, Kind::Extension, keys)? {
        (Payload::Extension(e), kid) => Ok((e, kid)),
        _ => Err(CheckCode::WrongKind),
    }
}

/// An offline enterprise/FDE token (`ge1.`) checked with `keys`: the licence and its key id.
pub fn check_enterprise(token: &str, keys: &[[u8; 32]]) -> Result<(EnterpriseLicence, String), CheckCode> {
    match check(token, Kind::Enterprise, keys)? {
        (Payload::Enterprise(e), kid) => Ok((e, kid)),
        _ => Err(CheckCode::WrongKind),
    }
}

/// Sign an offline enterprise/FDE licence token (`ge1.<kid>.<payload>.<sig>`).
pub fn sign_enterprise(key: &ed25519_dalek::SigningKey, lic: &EnterpriseLicence) -> String {
    use ed25519_dalek::Signer as _;
    let kid = kid_of(&key.verifying_key().to_bytes());
    let payload = json!({
        "v": 1,
        "kind": "enterprise",
        "licence_id": lic.licence_id,
        "client": lic.client,
        "plan": lic.plan,
        "tenant": lic.tenant,
        "features": lic.features,
        "max_agents": lic.max_agents,
        "issued_at_ms": lic.issued_at_ms,
        "expires_at_ms": lic.expires_at_ms,
    });
    let b = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let body = b.encode(payload.to_string().as_bytes());
    let head = format!("{ENTERPRISE_PREFIX}.{kid}.{body}");
    let sig = b.encode(key.sign(head.as_bytes()).to_bytes());
    format!("{head}.{sig}")
}

/// A whole number from 0 to 2^53 - 1, as JavaScript's `Number.isSafeInteger(v) && v >= 0` reads one.
fn time(v: &J) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return (n <= MAX_SAFE).then_some(n);
    }
    let f = v.as_f64()?;
    (f.fract() == 0.0 && (0.0..=MAX_SAFE as f64).contains(&f)).then_some(f as u64)
}

/// `null`, or a time.
fn time_or_null(v: &J) -> Option<Option<u64>> {
    if v.is_null() { Some(None) } else { time(v).map(Some) }
}

fn id(v: &J) -> Option<String> {
    v.as_str().filter(|s| lease_id(s)).map(str::to_string)
}

/// Version 1's lease, with exactly its six fields.
fn lease_from(o: &Map<String, J>) -> Option<Lease> {
    if o.len() != 6 {
        return None;
    }
    Some(Lease {
        deployment: id(o.get("deployment")?)?,
        serial: time(o.get("serial")?)?,
        issued_at: time(o.get("issued_at")?)?,
        shops: o.get("shops")?.as_array()?.iter().map(shop_from).collect::<Option<Vec<_>>>()?,
    })
}

/// One shop, with exactly its nine fields.
fn shop_from(v: &J) -> Option<Shop> {
    let o = v.as_object().filter(|o| o.len() == 9)?;
    let plan = o.get("plan")?.as_str().filter(|p| ["basic", "business", "operations"].contains(p))?;
    let notice = match o.get("notice")? {
        J::Null => None,
        J::String(s) if s == "wind_down" || s == "stop" => Some(s.clone()),
        _ => return None,
    };
    Some(Shop {
        id: id(o.get("id")?)?,
        plan: plan.to_string(),
        state: State::parse(o.get("state")?.as_str()?)?,
        paid_through: time(o.get("paid_through")?)?,
        grace_days: time(o.get("grace_days")?)?,
        expires: time(o.get("expires")?)?,
        stop_at: time_or_null(o.get("stop_at")?)?,
        export_until: time_or_null(o.get("export_until")?)?,
        notice,
    })
}

/// Version 1's extension, with exactly its five fields.
fn extension_from(o: &Map<String, J>) -> Option<Extension> {
    if o.len() != 5 {
        return None;
    }
    let list = o.get("deployments")?.as_array().filter(|l| !l.is_empty())?;
    let deployments = list
        .iter()
        .map(|d| d.as_str().filter(|d| *d == "*" || lease_id(d)).map(str::to_string))
        .collect::<Option<_>>()?;
    Some(Extension { deployments, issued_at: time(o.get("issued_at")?)?, until: time(o.get("until")?)? })
}

/// Version 1's offline enterprise/FDE licence payload.
fn enterprise_from(o: &Map<String, J>) -> Option<EnterpriseLicence> {
    const ALLOWED: &[&str] = &[
        "v",
        "kind",
        "licence_id",
        "client",
        "plan",
        "tenant",
        "features",
        "max_agents",
        "issued_at_ms",
        "expires_at_ms",
    ];
    if o.keys().any(|k| !ALLOWED.contains(&k.as_str())) {
        return None;
    }
    let licence_id = o.get("licence_id")?.as_str().filter(|s| !s.trim().is_empty() && s.len() <= 128)?.to_string();
    let client = o.get("client")?.as_str().filter(|s| !s.trim().is_empty() && s.len() <= 256)?.to_string();
    let plan = o.get("plan")?.as_str().filter(|p| matches!(*p, "enterprise" | "fde"))?.to_string();
    let tenant = o.get("tenant")?.as_str().filter(|s| !s.trim().is_empty() && s.len() <= 128)?.to_string();
    if tenant == "*" && plan != "fde" {
        return None;
    }
    let features = match o.get("features") {
        None => vec![],
        Some(v) => v
            .as_array()?
            .iter()
            .map(|x| x.as_str().filter(|s| !s.trim().is_empty() && s.len() <= 64).map(str::to_string))
            .collect::<Option<Vec<_>>>()?,
    };
    let max_agents = match o.get("max_agents") {
        None => 0,
        Some(v) => time(v)?,
    };
    let issued_at_ms = match o.get("issued_at_ms") {
        None => 0,
        Some(v) => time(v)?,
    };
    let expires_at_ms = time(o.get("expires_at_ms")?).filter(|e| *e > 0)?;
    Some(EnterpriseLicence { licence_id, client, plan, tenant, features, max_agents, issued_at_ms, expires_at_ms })
}

// ------------------------------------------------------------------ fleet's rules (ADR-0059)

/// A lease's place in the order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub serial: u64,
    pub issued_at: u64,
}

/// Whether a lease may replace the one kept: a higher serial, and an issue time no earlier. The same serial is the
/// same lease; anything lower is an old lease played back and is never taken.
pub fn newer_than(incoming: Mark, kept: Option<Mark>) -> bool {
    kept.is_none_or(|k| incoming.serial > k.serial && incoming.issued_at >= k.issued_at)
}

/// The moment a lease is judged at: the later of the server's clock and the newest `issued_at` ever taken, so a clock
/// set back never stretches a lease.
pub fn server_now(clock_s: u64, newest_issued_at_s: u64) -> u64 {
    clock_s.max(newest_issued_at_s)
}

/// Fleet's rule for one shop: a stated wind-down or stop holds; otherwise the shop winds down once its expiry, pushed
/// out by any extension that covers the deployment, has come. Dates alone never make the final stop.
pub fn effective_state(shop: &Shop, now_s: u64, extension_until: u64) -> State {
    if matches!(shop.state, State::WindDown | State::Stopped) {
        return shop.state;
    }
    if now_s >= shop.expires.max(extension_until) { State::WindDown } else { shop.state }
}

/// Whether a state lets the agent take new work.
pub fn takes_new_work(state: State) -> bool {
    matches!(state, State::Active | State::Reminder | State::Warning)
}

/// Whether a state lets the agent finish what it already owes (refunds, cancellations, existing bookings, payments
/// from earlier links): true in every state, the final stop included.
pub fn allows_recovery(_state: State) -> bool {
    true
}

// ------------------------------------------------------------------ what a state refuses

/// Whether the licence refuses this call in `state`, and why. `None` lets it through (the policy still decides it).
/// One function for the engine and the tripwires.
///
/// From the wind-down on, the operations in `wind_down_refuses` are refused. In the final stop, those in
/// `stopped_refuses` are too, except a call whose recipient is one of the owner's numbers. Refunds, cancellations,
/// reads, lists, `patch` and `delete` are never refused (the configuration refuses a list that names one; this checks
/// again).
pub fn refusal(cfg: &config::Licence, state: State, op: &str, args: &BTreeMap<String, Value>) -> Option<String> {
    if takes_new_work(state) || config::never_refused_by_licence(op) {
        return None;
    }
    let listed = |l: &[String]| l.iter().any(|o| o == op);
    let words = match state {
        State::Stopped => "is stopped (the final stop)",
        _ => "is in its wind-down",
    };
    if listed(&cfg.wind_down_refuses) {
        return Some(format!(
            "subscription_suspended: the licence for shop {} {words}, so {op} (new work) is refused. Refunds, cancellations, reads and existing bookings still go through",
            cfg.shop
        ));
    }
    if state == State::Stopped && listed(&cfg.stopped_refuses) {
        if !to_owner(cfg, args) {
            return Some(format!(
                "subscription_suspended: the licence for shop {} {words}, so {op} goes only to the owner's number. Refunds, cancellations, reads and existing bookings still go through",
                cfg.shop
            ));
        }
    }
    None
}

/// Whether "no licence" refuses this call, and why (ADR-0070). `why` says what is missing (no good lease for this
/// server, or a lease that does not list the shop). `None` lets it through (the policy still decides it).
///
/// Not the wind-down's list: a `[licence]` block may list nothing, and a Guard in front of a builder's own API has
/// operations no list names. Everything is refused except what a licence never refuses (refunds, cancellations, reads,
/// lists, `patch`, `delete`: money owed to a customer always goes through), and a call to one of the owner's numbers
/// (the relay asking the shop's people about a refund Guard holds) unless the wind-down's list names the operation.
pub fn refusal_unlicensed(
    cfg: &config::Licence,
    why: &str,
    op: &str,
    args: &BTreeMap<String, Value>,
) -> Option<String> {
    if config::never_refused_by_licence(op) {
        return None;
    }
    if !cfg.wind_down_refuses.iter().any(|o| o == op) && to_owner(cfg, args) {
        return None;
    }
    Some(format!(
        "subscription_suspended: shop {} has no licence on this server ({why}), so {op} is refused. Refunds, cancellations, reads and existing bookings still go through. The licence comes from Geometer's fleet: pair this server (the install does it), and fleet's lease lists each shop with a plan or a trial at the next heartbeat",
        cfg.shop
    ))
}

/// Whether the call's recipient field holds one of the owner's numbers (digits compared; `+`, spaces, dashes and
/// brackets ignored).
fn to_owner(cfg: &config::Licence, args: &BTreeMap<String, Value>) -> bool {
    let to = args.get(cfg.recipient_field()).and_then(|v| match v {
        Value::Str(s) | Value::Int(s) => phone_digits(s),
        _ => None,
    });
    to.is_some_and(|t| cfg.owner_numbers.iter().any(|n| phone_digits(n).as_deref() == Some(t.as_str())))
}

// ------------------------------------------------------------------ what this Guard holds

/// Whether an offline enterprise/FDE licence refuses this call (expired or agent limit exceeded).
/// Refunds, cancellations, reads, lists, `patch` and `delete` are never refused.
pub fn refusal_enterprise(
    cfg: &config::Licence,
    lic: &EnterpriseLicence,
    expired: bool,
    agents_over: bool,
    configured_agents: u64,
    op: &str,
    args: &BTreeMap<String, Value>,
) -> Option<String> {
    if (!expired && !agents_over) || config::never_refused_by_licence(op) {
        return None;
    }
    if expired && !agents_over && !cfg.wind_down_refuses.is_empty() {
        if cfg.wind_down_refuses.iter().any(|o| o == op) {
            return Some(format!(
                "subscription_suspended: enterprise licence {} for {} (plan {}) has expired, so {op} is refused. Refunds, cancellations, reads and existing bookings still go through",
                lic.licence_id, lic.client, lic.plan
            ));
        }
        return None;
    }
    if !cfg.wind_down_refuses.iter().any(|o| o == op) && to_owner(cfg, args) {
        return None;
    }
    if agents_over {
        return Some(format!(
            "subscription_suspended: enterprise licence {} for {} allows at most {} agents (this Guard has {}), so {op} is refused. Refunds, cancellations, reads and existing bookings still go through",
            lic.licence_id, lic.client, lic.max_agents, configured_agents
        ));
    }
    Some(format!(
        "subscription_suspended: enterprise licence {} for {} (plan {}) has expired, so {op} is refused. Refunds, cancellations, reads and existing bookings still go through",
        lic.licence_id, lic.client, lic.plan
    ))
}

/// The lease this Guard took, and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    pub lease: Lease,
    pub kid: String,
    pub taken_at_ms: u64,
}

/// The offline enterprise/FDE licence this Guard took, and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenEnterprise {
    pub licence: EnterpriseLicence,
    pub kid: String,
    pub taken_at_ms: u64,
}

/// Everything this Guard holds about its licence. Replaced whole on a read; a read that finds the files unchanged
/// changes nothing.
#[derive(Debug, Clone, Default)]
pub struct Held {
    /// The `[licence]` block this was read under: a different block starts again (keeping only the time floor).
    pub config: Option<config::Licence>,
    /// The newest good lease for this deployment. Never replaced by an older, broken or foreign one, and kept when the
    /// file goes missing.
    pub taken: Option<Taken>,
    /// The newest good offline enterprise/FDE licence for this tenant.
    pub enterprise: Option<TakenEnterprise>,
    /// The newest `issued_at` of any lease, extension or `seen.json` read: a floor on the time a lease is judged at.
    /// It never goes back while the process runs.
    pub newest_issued_at: u64,
    /// The latest `until` of the good extensions that cover this deployment (0: none).
    pub extension_until: u64,
    /// How many good extensions cover this deployment.
    pub extensions: usize,
    /// What the last read did not take, and why (never a token's contents).
    pub not_taken: Vec<String>,
    /// A digest of the files as last read, to tell a change.
    pub fingerprint: String,
    pub read_at_ms: u64,
}

/// The files `[licence]` names, as read now.
pub struct Files {
    pub lease: Option<String>,
    pub seen: Option<String>,
    /// `(file name, contents)`, sorted by name; at most [`MAX_EXTENSIONS`].
    pub extensions: Vec<(String, String)>,
    /// More `*.gx1` files than were read.
    pub extensions_left_out: usize,
    pub fingerprint: String,
}

/// A file's text, read up to a little past the longest token (a longer file is refused by the check, never read whole).
fn read_small(p: &Path) -> Option<String> {
    let f = std::fs::File::open(p).ok()?;
    let mut buf = Vec::new();
    f.take(MAX_TOKEN_BYTES as u64 + 1024).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Read the files a `[licence]` block names. Missing files are `None` (not an error: before the first lease there is
/// none).
pub fn files(cfg: &config::Licence) -> Files {
    let lease = read_small(cfg.token_file());
    let seen = cfg.seen_file.as_deref().and_then(read_small);
    let mut names: Vec<String> = cfg
        .extensions_dir
        .as_deref()
        .and_then(|d| std::fs::read_dir(d).ok())
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .filter_map(|e| e.file_name().to_str().map(str::to_string))
                .filter(|n| n.ends_with(".gx1"))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    let left_out = names.len().saturating_sub(MAX_EXTENSIONS);
    names.truncate(MAX_EXTENSIONS);
    let dir = cfg.extensions_dir.clone().unwrap_or_default();
    let extensions: Vec<(String, String)> =
        names.into_iter().filter_map(|n| read_small(&dir.join(&n)).map(|t| (n, t))).collect();
    let mut h = Sha256::new();
    for part in [&lease, &seen] {
        match part {
            Some(t) => {
                h.update(b"1");
                h.update((t.len() as u64).to_be_bytes());
                h.update(t.as_bytes());
            }
            None => h.update(b"0"),
        }
    }
    for (n, t) in &extensions {
        h.update((n.len() as u64).to_be_bytes());
        h.update(n.as_bytes());
        h.update((t.len() as u64).to_be_bytes());
        h.update(t.as_bytes());
    }
    Files { lease, seen, extensions, extensions_left_out: left_out, fingerprint: hex::encode(h.finalize()) }
}

/// `seen.json`'s `newest_issued_at`, when it is a whole number. The file's other fields are the bundle's.
fn seen_floor(text: &str) -> Result<u64, String> {
    let v: J =
        serde_json::from_str(text).map_err(|_| "seen.json is not JSON, so its time floor is not used".to_string())?;
    match v.get("newest_issued_at") {
        None => Ok(0),
        Some(n) => {
            time(n).ok_or_else(|| "seen.json's newest_issued_at is not a whole number, so it is not used".into())
        }
    }
}

/// What a read of the files makes of them, starting from what was held before. Pure apart from its inputs: the tests
/// and the engine call it the same way.
pub fn read(cfg: &config::Licence, keys: &[[u8; 32]], before: &Held, files: &Files, now_ms: u64) -> Held {
    read_for_tenant(cfg, cfg.tenant.as_deref().unwrap_or(""), keys, before, files, now_ms)
}

/// Like [`read`], supplying the Guard's `tenant` for offline enterprise/FDE tenant verification.
pub fn read_for_tenant(
    cfg: &config::Licence,
    guard_tenant: &str,
    keys: &[[u8; 32]],
    before: &Held,
    files: &Files,
    now_ms: u64,
) -> Held {
    let mut next = Held {
        config: Some(cfg.clone()),
        taken: before.taken.clone(),
        enterprise: before.enterprise.clone(),
        newest_issued_at: before.newest_issued_at,
        fingerprint: files.fingerprint.clone(),
        read_at_ms: now_ms,
        ..Default::default()
    };
    let mut not_taken = vec![];
    let expected_tenant = cfg.tenant.as_deref().unwrap_or(guard_tenant);
    match files.lease.as_deref().map(str::trim) {
        None | Some("") => {
            if next.taken.is_some() || next.enterprise.is_some() {
                not_taken.push(
                    "the lease file is missing or empty: the lease taken before stays in force until it runs out"
                        .into(),
                );
            }
        }
        Some(token) if cfg.is_enterprise() || token.starts_with(&format!("{ENTERPRISE_PREFIX}.")) => {
            match check_enterprise(token, keys) {
                Err(code) => not_taken.push(format!(
                    "the enterprise licence file was not taken: {} ({}); the licence taken before, if any, stays in force",
                    code.words(),
                    code.as_str()
                )),
                Ok((lic, _)) if !expected_tenant.is_empty() && !lic.covers_tenant(expected_tenant) => {
                    not_taken.push(format!(
                        "the enterprise licence {} is for tenant {}, not this tenant ({}): it was not taken",
                        lic.licence_id, lic.tenant, expected_tenant
                    ))
                }
                Ok((lic, kid)) => {
                    let prev_issued = next.enterprise.as_ref().map_or(0, |t| t.licence.issued_at_ms);
                    if next.enterprise.as_ref().is_some_and(|t| t.licence == lic && t.kid == kid) {
                        // Same enterprise licence again: nothing to do.
                    } else if lic.issued_at_ms < prev_issued {
                        not_taken.push(format!(
                            "the enterprise licence {} (issued_at_ms {}) is older than the licence already taken ({}): it was not taken",
                            lic.licence_id, lic.issued_at_ms, prev_issued
                        ));
                    } else {
                        next.enterprise = Some(TakenEnterprise { licence: lic, kid, taken_at_ms: now_ms });
                    }
                }
            }
        }
        Some(token) => match check_lease(token, keys) {
            Err(code) => not_taken.push(format!(
                "the lease file was not taken: {} ({}); the lease taken before, if any, stays in force",
                code.words(),
                code.as_str()
            )),
            Ok((lease, _)) if lease.deployment != cfg.deployment => not_taken.push(format!(
                "the lease file is a lease for deployment {}, not this one ({}): it was not taken",
                lease.deployment, cfg.deployment
            )),
            Ok((lease, kid)) => {
                let mark = Mark { serial: lease.serial, issued_at: lease.issued_at };
                let kept = next.taken.as_ref().map(|t| Mark { serial: t.lease.serial, issued_at: t.lease.issued_at });
                if kept == Some(mark) {
                    // The same lease again: nothing to do.
                } else if newer_than(mark, kept) {
                    next.taken = Some(Taken { lease, kid, taken_at_ms: now_ms });
                } else {
                    not_taken.push(format!(
                        "the lease file holds lease {}, older than lease {} already taken (an old lease played back): it was not taken",
                        mark.serial,
                        kept.map_or(0, |k| k.serial)
                    ));
                }
            }
        },
    }
    if let Some(t) = &files.seen {
        match seen_floor(t) {
            Ok(n) => next.newest_issued_at = next.newest_issued_at.max(n),
            Err(why) => not_taken.push(why),
        }
    }
    for (name, text) in &files.extensions {
        match check_extension(text.trim(), keys) {
            Ok((e, _)) if e.covers(&cfg.deployment) => {
                next.newest_issued_at = next.newest_issued_at.max(e.issued_at);
                next.extension_until = next.extension_until.max(e.until);
                next.extensions += 1;
            }
            Ok(_) => not_taken.push(format!("extension {name} does not name this deployment ({})", cfg.deployment)),
            Err(code) => {
                not_taken.push(format!("extension {name} was not taken: {} ({})", code.words(), code.as_str()))
            }
        }
    }
    if files.extensions_left_out > 0 {
        not_taken.push(format!(
            "{} more extension files were not read (at most {MAX_EXTENSIONS} are)",
            files.extensions_left_out
        ));
    }
    if let Some(t) = &next.taken {
        next.newest_issued_at = next.newest_issued_at.max(t.lease.issued_at);
    }
    if let Some(e) = &next.enterprise {
        next.newest_issued_at = next.newest_issued_at.max(e.licence.issued_at_ms / 1000);
    }
    next.not_taken = not_taken;
    next
}

/// Where this Guard's shop stands now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// No `[licence]` in the configuration: nothing is checked.
    Off,
    /// Nothing is restricted: no lease was taken, or the lease does not list the shop, in a build with no key (the
    /// placeholder), which can take no lease.
    Unrestricted(&'static str),
    /// No licence (ADR-0070): no good lease for this server, or a lease that does not list the shop, in a build with a
    /// key. Everything but what a licence never refuses is refused ([`refusal_unlicensed`]). Never the final stop.
    Unlicensed(&'static str),
    /// The shop is in the lease taken.
    Listed {
        state: State,
        shop: Shop,
        serial: u64,
        /// The time the lease was judged at (seconds): the clock, never before the newest `issued_at` taken or the
        /// highest clock reading this Guard has used.
        judged_at: u64,
        extension_until: u64,
    },
    /// Offline enterprise or FDE signed licence (`ge1.`).
    Enterprise {
        licence: EnterpriseLicence,
        expired: bool,
        agents_over: bool,
        configured_agents: u64,
        judged_at_ms: u64,
    },
}

impl Standing {
    /// A short word for the state, as the evidence and the log record its changes.
    pub fn label(&self) -> &'static str {
        match self {
            Standing::Off => "off",
            Standing::Unrestricted(_) => "not_restricted",
            Standing::Unlicensed(_) => NO_LICENCE,
            Standing::Listed { state, .. } => state.as_str(),
            Standing::Enterprise { expired: true, .. } => "expired",
            Standing::Enterprise { agents_over: true, .. } => "agent_limit_exceeded",
            Standing::Enterprise { .. } => "active",
        }
    }
    pub fn state(&self) -> Option<State> {
        match self {
            Standing::Listed { state, .. } => Some(*state),
            _ => None,
        }
    }
}

/// The word for "no licence" in the record, the admin view and a refusal's detail (`state`).
pub const NO_LICENCE: &str = "no_licence";

/// The shop's standing at `clock_s`, from what is held. `floor_s` is any further time floor (the Guard's own clock
/// high-water mark). `enforcing` is [`enforcing`] (a parameter so the tests can judge both kinds of build): with it,
/// no lease or a lease that does not list the shop is no licence; without it (the placeholder), nothing is restricted.
pub fn standing(cfg: &config::Licence, held: &Held, clock_s: u64, floor_s: u64, enforcing: bool) -> Standing {
    standing_with_agents(cfg, held, clock_s, floor_s, enforcing, 0)
}

/// Like [`standing`], also checking `configured_agents` against an enterprise/FDE licence's `max_agents`.
pub fn standing_with_agents(
    cfg: &config::Licence,
    held: &Held,
    clock_s: u64,
    floor_s: u64,
    enforcing: bool,
    configured_agents: u64,
) -> Standing {
    let none = |why: &'static str| if enforcing { Standing::Unlicensed(why) } else { Standing::Unrestricted(why) };
    if let Some(te) = &held.enterprise {
        let judged_at_s = server_now(clock_s.max(floor_s), held.newest_issued_at);
        let judged_at_ms = judged_at_s.saturating_mul(1000);
        let expired = judged_at_ms >= te.licence.expires_at_ms;
        let agents_over = te.licence.max_agents > 0 && configured_agents > te.licence.max_agents;
        return Standing::Enterprise {
            licence: te.licence.clone(),
            expired,
            agents_over,
            configured_agents,
            judged_at_ms,
        };
    }
    if cfg.is_enterprise() {
        return none("no good enterprise licence for this tenant has been read");
    }
    let Some(t) = &held.taken else { return none("no good lease for this server has been read") };
    let Some(shop) = t.lease.shops.iter().find(|s| s.id == cfg.shop) else {
        return none("the lease does not list this shop");
    };
    let judged_at = server_now(clock_s.max(floor_s), held.newest_issued_at);
    Standing::Listed {
        state: effective_state(shop, judged_at, held.extension_until),
        shop: shop.clone(),
        serial: t.lease.serial,
        judged_at,
        extension_until: held.extension_until,
    }
}

/// The operations a state refuses, as `[licence]` lists them (the owner's exception aside).
pub fn refused_now(cfg: &config::Licence, state: Option<State>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    if let Some(s) = state.filter(|s| !takes_new_work(*s)) {
        out.extend(cfg.wind_down_refuses.iter().cloned());
        if s == State::Stopped {
            out.extend(cfg.stopped_refuses.iter().filter(|o| !cfg.wind_down_refuses.contains(o)).cloned());
        }
    }
    out
}

/// The admin view of what this Guard holds and where its shop stands.
pub fn view(cfg: Option<&config::Licence>, held: &Held, standing: &Standing) -> J {
    let keys: Vec<J> = built_in_keys()
        .iter()
        .map(|k| {
            let kid = kid_of(k);
            json!({"kid": kid, "test_key": kid == TEST_KID})
        })
        .collect();
    let build = build();
    let Some(cfg) = cfg else {
        return json!({"configured": false, "keys": keys, "keys_from": keys_from(), "build": build.as_str(),
            "note": "this Guard has no [licence] block: it does not check a licence lease"});
    };
    if let Standing::Enterprise { licence: lic, expired, agents_over, configured_agents, judged_at_ms } = standing {
        let takes = !expired && !agents_over;
        let note = if *expired {
            format!("enterprise licence {} ({}) expired: new work is refused", lic.licence_id, lic.client)
        } else if *agents_over {
            format!(
                "enterprise licence {} ({}) allows at most {} agents (configured: {})",
                lic.licence_id, lic.client, lic.max_agents, configured_agents
            )
        } else {
            format!("enterprise licence {} ({}, plan {}): active offline", lic.licence_id, lic.client, lic.plan)
        };
        return json!({
            "configured": true,
            "mode": "enterprise",
            "keys": keys,
            "keys_from": keys_from(),
            "build": build.as_str(),
            "licensed": takes,
            "enterprise": held.enterprise.as_ref().map(|t| json!({
                "licence_id": t.licence.licence_id,
                "client": t.licence.client,
                "plan": t.licence.plan,
                "tenant": t.licence.tenant,
                "features": t.licence.features,
                "max_agents": t.licence.max_agents,
                "issued_at_ms": t.licence.issued_at_ms.to_string(),
                "expires_at_ms": t.licence.expires_at_ms.to_string(),
                "kid": t.kid,
                "taken_at_ms": t.taken_at_ms.to_string(),
            })),
            "state": standing.label(),
            "takes_new_work": takes,
            "configured_agents": configured_agents,
            "judged_at": judged_at_ms / 1000,
            "newest_issued_at": held.newest_issued_at,
            "not_taken": held.not_taken,
            "read_at_ms": held.read_at_ms.to_string(),
            "note": note,
        });
    }
    let (shop, judged_at) = match standing {
        Standing::Listed { shop, judged_at, .. } => (shop.to_json(), json!(judged_at)),
        _ => (J::Null, J::Null),
    };
    let state = standing.state();
    let unlicensed = matches!(standing, Standing::Unlicensed(_));
    let note = match standing {
        Standing::Off => "the licence is not checked".to_string(),
        Standing::Unrestricted(why) => format!("not restricted: {why}"),
        Standing::Unlicensed(why) => format!(
            "no licence: {why}. Everything but refunds, cancellations, reads, lists, patch, delete and a send to the owner's number is refused with subscription_suspended until fleet's lease lists the shop"
        ),
        Standing::Listed { state, .. } if takes_new_work(*state) => {
            format!("{}: new work is taken", state.as_str().replace('_', " "))
        }
        Standing::Listed { state, .. } => format!(
            "{}: {} refused with subscription_suspended; refunds, cancellations, reads and existing bookings still go through",
            state.as_str().replace('_', " "),
            refused_now(cfg, Some(*state)).join(", ")
        ),
        Standing::Enterprise { .. } => unreachable!("handled above"),
    };
    json!({
        "configured": true,
        "deployment": cfg.deployment,
        "shop": cfg.shop,
        "keys": keys,
        "keys_from": keys_from(),
        "lease": held.taken.as_ref().map(|t| json!({"serial": t.lease.serial, "issued_at": t.lease.issued_at,
            "kid": t.kid, "shops": t.lease.shops.len(), "taken_at_ms": t.taken_at_ms.to_string()})),
        "build": build.as_str(),
        "listed": matches!(standing, Standing::Listed { .. }),
        "licensed": !unlicensed,
        "shop_entry": shop,
        "state": if unlicensed { Some(NO_LICENCE) } else { state.map(State::as_str) },
        "takes_new_work": !unlicensed && state.is_none_or(takes_new_work),
        // With no licence, everything but what a licence never refuses: "*" stands for that.
        "refuses_now": if unlicensed { vec!["*".to_string()] } else { refused_now(cfg, state) },
        "judged_at": judged_at,
        "newest_issued_at": held.newest_issued_at,
        "extension_until": held.extension_until,
        "extensions": held.extensions,
        "not_taken": held.not_taken,
        "read_at_ms": held.read_at_ms.to_string(),
        "note": note,
    })
}

// ------------------------------------------------------------------ the Guard's side

impl crate::engine::Guard {
    /// Read the `[licence]` files again if they (or the block) changed, keep what they hold, and record what was taken
    /// and what was not. Returns whether anything changed. The watcher calls it every second; a start and a reload call
    /// it at once. Never a restart.
    pub fn refresh_licence(&self) -> bool {
        let cfg = self.cfg();
        let one_at_a_time = self.licence_read.lock().unwrap_or_else(|e| e.into_inner());
        let before = self.licence.read().unwrap_or_else(|e| e.into_inner()).clone();
        let now = (self.clock)();
        let Some(lc) = cfg.licence.as_ref() else {
            if before.config.is_none() {
                return false;
            }
            *self.licence.write().unwrap_or_else(|e| e.into_inner()) =
                std::sync::Arc::new(Held { newest_issued_at: before.newest_issued_at, ..Default::default() });
            drop(one_at_a_time);
            self.note_licence(&Standing::Off, now);
            return true;
        };
        let f = files(lc);
        let same_block = before.config.as_ref() == Some(lc);
        if same_block && before.fingerprint == f.fingerprint {
            return false;
        }
        // Another block (a reload changed the deployment or the shop, say) starts again; only the time floor stays.
        let base = if same_block {
            (*before).clone()
        } else {
            Held { newest_issued_at: before.newest_issued_at, ..Default::default() }
        };
        let next = read_for_tenant(lc, &cfg.tenant, built_in_keys(), &base, &f, now);
        let mark = |h: &Held| h.taken.as_ref().map(|t| (t.lease.serial, t.lease.issued_at));
        if mark(&next) != mark(&base)
            && let Some(t) = &next.taken
        {
            let entry = t.lease.shops.iter().find(|s| s.id == lc.shop);
            eprintln!(
                "geo-guard: licence lease {} for {} taken (signed {}); shop {}: {}",
                t.lease.serial,
                t.lease.deployment,
                t.lease.issued_at,
                lc.shop,
                entry.map_or("not listed, so not restricted", |s| s.state.as_str())
            );
            let _ = self.evidence.control(
                "licence_lease_taken",
                json!({"deployment": t.lease.deployment, "serial": t.lease.serial.to_string(),
                    "issued_at": t.lease.issued_at, "kid": t.kid, "shop": lc.shop,
                    "shop_entry": entry.map(Shop::to_json)}),
                now,
            );
        }
        let ent_changed =
            next.enterprise.as_ref().map(|t| (&t.licence, &t.kid)) != base.enterprise.as_ref().map(|t| (&t.licence, &t.kid));
        if ent_changed
            && let Some(t) = &next.enterprise
        {
            eprintln!(
                "geo-guard: enterprise licence {} for {} (plan {}, tenant {}) taken offline",
                t.licence.licence_id, t.licence.client, t.licence.plan, t.licence.tenant
            );
            let _ = self.evidence.control(
                "licence_enterprise_taken",
                json!({"licence_id": t.licence.licence_id, "client": t.licence.client, "plan": t.licence.plan,
                    "tenant": t.licence.tenant, "max_agents": t.licence.max_agents,
                    "expires_at_ms": t.licence.expires_at_ms.to_string(), "kid": t.kid}),
                now,
            );
        }
        for why in &next.not_taken {
            eprintln!("geo-guard: licence: {why}");
            let _ = self.evidence.control("licence_not_taken", json!({"why": why, "shop": lc.shop}), now);
        }
        *self.licence.write().unwrap_or_else(|e| e.into_inner()) = std::sync::Arc::new(next);
        drop(one_at_a_time);
        let s = self.licence_now(now);
        self.note_licence(&s, now);
        true
    }

    /// Where this Guard's shop stands at `now_ms`. Worked out from the clock on every call: a lease that runs out
    /// changes no file.
    pub fn licence_now(&self, now_ms: u64) -> Standing {
        let cfg = self.cfg();
        let Some(lc) = cfg.licence.as_ref() else { return Standing::Off };
        let mut held = self.licence.read().unwrap_or_else(|e| e.into_inner()).clone();
        if held.config.as_ref() != Some(lc) {
            // The block changed and the files were not read under it yet: read them now.
            self.refresh_licence();
            held = self.licence.read().unwrap_or_else(|e| e.into_inner()).clone();
        }
        let floor = self.clock_hw.load(std::sync::atomic::Ordering::SeqCst) / 1000;
        standing_with_agents(lc, &held, now_ms / 1000, floor, enforcing(), cfg.agents.len() as u64)
    }

    /// Record a change of the shop's standing (once per change): in the evidence ledger and on stderr.
    pub(crate) fn note_licence(&self, s: &Standing, now_ms: u64) {
        let label = s.label();
        let was = {
            let mut l = self.licence_label.lock().unwrap_or_else(|e| e.into_inner());
            if *l == Some(label) {
                return;
            }
            l.replace(label)
        };
        let cfg = self.cfg();
        let shop = cfg.licence.as_ref().map(|l| l.shop.clone());
        let (serial, judged_at) = match s {
            Standing::Listed { serial, judged_at, .. } => (Some(serial.to_string()), Some(*judged_at)),
            _ => (None, None),
        };
        if was.is_some() || !matches!(s, Standing::Off) {
            eprintln!(
                "geo-guard: licence for shop {}: {} -> {}",
                shop.as_deref().unwrap_or("-"),
                was.unwrap_or("(start)"),
                label
            );
            let _ = self.evidence.control(
                "licence_state",
                json!({"shop": shop, "from": was, "to": label, "lease_serial": serial, "judged_at": judged_at}),
                now_ms,
            );
        }
    }

    /// Whether the licence refuses this call now: the refusal's words (starting `subscription_suspended:`) and its
    /// detail. `None` when it does not (the policy still decides the call).
    pub(crate) fn licence_refusal(&self, op: &str, args: &BTreeMap<String, Value>, now_ms: u64) -> Option<(String, J)> {
        let s = self.licence_now(now_ms);
        self.note_licence(&s, now_ms);
        let cfg = self.cfg();
        let lc = cfg.licence.as_ref()?;
        if let Standing::Unlicensed(why) = &s {
            let words = refusal_unlicensed(lc, why, op, args)?;
            self.telemetry.count("geo_guard.licence_refusals", &[("state", NO_LICENCE)]);
            let held = self.licence.read().unwrap_or_else(|e| e.into_inner()).clone();
            return Some((
                words,
                json!({"state": NO_LICENCE, "shop": lc.shop, "operation": op, "why": why,
                    "lease_serial": held.taken.as_ref().map(|t| t.lease.serial.to_string()),
                    "judged_at": now_ms / 1000, "stop_at": J::Null, "export_until": J::Null}),
            ));
        }
        if let Standing::Enterprise { licence: lic, expired, agents_over, configured_agents, judged_at_ms } = &s {
            let words = refusal_enterprise(lc, lic, *expired, *agents_over, *configured_agents, op, args)?;
            self.telemetry.count("geo_guard.licence_refusals", &[("state", s.label())]);
            return Some((
                words,
                json!({"state": s.label(), "licence_id": lic.licence_id, "client": lic.client,
                    "plan": lic.plan, "tenant": lic.tenant, "operation": op,
                    "judged_at": judged_at_ms / 1000, "expires_at_ms": lic.expires_at_ms.to_string(),
                    "max_agents": lic.max_agents, "configured_agents": configured_agents}),
            ));
        }
        let Standing::Listed { state, shop, serial, judged_at, .. } = &s else { return None };
        let why = refusal(lc, *state, op, args)?;
        self.telemetry.count("geo_guard.licence_refusals", &[("state", state.as_str())]);
        Some((
            why,
            json!({"state": state.as_str(), "shop": lc.shop, "operation": op, "lease_serial": serial.to_string(),
                "judged_at": judged_at, "stop_at": shop.stop_at, "export_until": shop.export_until}),
        ))
    }

    /// The admin view (`GET /admin/licence`, and `licence` in `/admin/status`).
    pub fn licence_status(&self) -> J {
        let now = (self.clock)();
        let s = self.licence_now(now);
        let held = self.licence.read().unwrap_or_else(|e| e.into_inner()).clone();
        view(self.cfg().licence.as_ref(), &held, &s)
    }

    /// Warnings for the status page about the keys this binary was built with.
    pub fn licence_warnings(&self) -> Vec<String> {
        if self.cfg().licence.is_none() {
            return vec![];
        }
        let keys = built_in_keys();
        if keys.is_empty() {
            return vec!["This Guard was built with no licence key (the placeholder licence-keys.txt): it checks no lease, so no shop is restricted by one. A release build sets GEO_GUARD_LICENCE_KEYS.".into()];
        }
        if keys.iter().any(|k| kid_of(k) == TEST_KID) {
            return vec!["This Guard was built with RFC 8032's published test key, which anyone can sign with: it is a test build, not a release.".into()];
        }
        vec![]
    }
}

/// Parse an Ed25519 private signing key from PKCS#8 PEM (`-----BEGIN PRIVATE KEY-----`), 64/128-char hex, or 32 raw bytes.
/// Error messages never include key material.
pub fn parse_signing_key(raw: &[u8]) -> Result<ed25519_dalek::SigningKey, String> {
    if raw.len() == 32 && !raw.starts_with(b"-----") {
        let mut seed = [0u8; 32];
        seed.copy_from_slice(raw);
        return Ok(ed25519_dalek::SigningKey::from_bytes(&seed));
    }
    let text = std::str::from_utf8(raw).map_err(|_| "signing key is not valid UTF-8 PEM or hex".to_string())?.trim();
    if text.starts_with("-----BEGIN") {
        let b64: String = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("-----"))
            .collect();
        let der = base64::engine::general_purpose::STANDARD
            .decode(&b64)
            .map_err(|_| "signing key PEM is not valid base64".to_string())?;
        // RFC 8410 Ed25519 PKCS#8 DER carries OID 1.3.101.112 (06 03 2b 65 70) followed by OCTET STRING(OCTET STRING(32)).
        const MARKER: &[u8] = &[0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
        let pos = der
            .windows(MARKER.len())
            .position(|w| w == MARKER)
            .ok_or_else(|| "PEM private key is not an Ed25519 PKCS#8 key".to_string())?;
        let start = pos + MARKER.len();
        if der.len() < start + 32 {
            return Err("Ed25519 PKCS#8 key is truncated".into());
        }
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&der[start..start + 32]);
        return Ok(ed25519_dalek::SigningKey::from_bytes(&seed));
    }
    if (text.len() == 64 || text.len() == 128) && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        let bytes = hex::decode(&text[..64]).map_err(|_| "signing key hex is invalid".to_string())?;
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&bytes);
        return Ok(ed25519_dalek::SigningKey::from_bytes(&seed));
    }
    Err("signing key must be Ed25519 PKCS#8 PEM or 64-character hex".into())
}

fn civil_to_unix_s(year: i64, month: u64, day: u64, h: u64, m: u64, s: u64) -> Option<u64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || h > 23 || m > 59 || s > 60 {
        return None;
    }
    let (y, mo) = if month <= 2 { (year - 1, month + 9) } else { (year, month - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * mo as i64 + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + (h * 3600 + m * 60 + s) as i64;
    u64::try_from(secs).ok()
}

fn unix_s_to_rfc3339(secs: u64) -> String {
    let s = secs as i64;
    let days = s.div_euclid(86_400);
    let rem = s.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(mo <= 2);
    format!("{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Parse `YYYY-MM-DD` or RFC3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`) into Unix milliseconds.
pub fn parse_expiry_ms(s: &str) -> Result<u64, String> {
    let s = s.trim();
    if let Some((date, rest)) = s.split_once('T') {
        let dp: Vec<&str> = date.split('-').collect();
        let time_str = rest.strip_suffix('Z').ok_or_else(|| format!("expiry {s:?} must be UTC (ending in Z)"))?;
        let time_core = time_str.split('.').next().unwrap_or(time_str);
        let tp: Vec<&str> = time_core.split(':').collect();
        if dp.len() != 3 || tp.len() != 3 {
            return Err(format!("invalid RFC3339 expiry {s:?}"));
        }
        let secs = civil_to_unix_s(
            dp[0].parse().map_err(|_| format!("invalid year in {s:?}"))?,
            dp[1].parse().map_err(|_| format!("invalid month in {s:?}"))?,
            dp[2].parse().map_err(|_| format!("invalid day in {s:?}"))?,
            tp[0].parse().map_err(|_| format!("invalid hour in {s:?}"))?,
            tp[1].parse().map_err(|_| format!("invalid minute in {s:?}"))?,
            tp[2].parse().map_err(|_| format!("invalid second in {s:?}"))?,
        )
        .ok_or_else(|| format!("out-of-range expiry {s:?}"))?;
        return Ok(secs.saturating_mul(1000));
    }
    let dp: Vec<&str> = s.split('-').collect();
    if dp.len() != 3 {
        return Err(format!("expiry {s:?} must be YYYY-MM-DD or RFC3339 UTC"));
    }
    let secs = civil_to_unix_s(
        dp[0].parse().map_err(|_| format!("invalid year in {s:?}"))?,
        dp[1].parse().map_err(|_| format!("invalid month in {s:?}"))?,
        dp[2].parse().map_err(|_| format!("invalid day in {s:?}"))?,
        0,
        0,
        0,
    )
    .ok_or_else(|| format!("out-of-range expiry {s:?}"))?;
    Ok(secs.saturating_mul(1000))
}

/// CLI entrypoint for `geo-guard licence-issue` (and `guard-licence-issue` invoked by `apps/licence`).
/// Reads the Ed25519 signing key from `--key-file` or stdin (never via CLI args or env vars).
pub fn issue_enterprise_cli(args: &[String]) -> i32 {
    match issue_enterprise_inner(args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("licence-issue: {e}");
            1
        }
    }
}

fn issue_enterprise_inner(args: &[String]) -> Result<(), String> {
    let mut licence_id = String::new();
    let mut client = String::new();
    let mut plan = "enterprise".to_string();
    let mut tenant = String::new();
    let mut features: Vec<String> = vec![];
    let mut max_agents: u64 = 0;
    let mut days: Option<u64> = None;
    let mut expires: Option<String> = None;
    let mut out_path: Option<String> = None;
    let mut register_path: Option<String> = None;
    let mut key_file: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let next = |idx: &mut usize, name: &str| -> Result<String, String> {
            *idx += 1;
            args.get(*idx).cloned().ok_or_else(|| format!("{name} needs a value"))
        };
        // Accept both --flag and -flag spellings.
        let norm = a.strip_prefix("--").or_else(|| a.strip_prefix('-')).unwrap_or(a);
        match norm {
            "licence-id" => licence_id = next(&mut i, a)?,
            "client" => client = next(&mut i, a)?,
            "plan" => plan = next(&mut i, a)?,
            "tenant" => tenant = next(&mut i, a)?,
            "features" => {
                let raw = next(&mut i, a)?;
                for f in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    features.push(f.to_string());
                }
            }
            "max-agents" => {
                let raw = next(&mut i, a)?;
                max_agents = raw.parse().map_err(|_| format!("invalid --max-agents {raw:?}"))?;
            }
            "days" => {
                let raw = next(&mut i, a)?;
                days = Some(raw.parse().map_err(|_| format!("invalid --days {raw:?}"))?);
            }
            "expires" => expires = Some(next(&mut i, a)?),
            "o" | "out" => out_path = Some(next(&mut i, a)?),
            "register" => register_path = Some(next(&mut i, a)?),
            "key-file" => key_file = Some(next(&mut i, a)?),
            other => return Err(format!("unknown flag -{other}")),
        }
        i += 1;
    }

    if licence_id.trim().is_empty() {
        return Err("--licence-id is required".into());
    }
    if client.trim().is_empty() {
        return Err("--client is required".into());
    }
    if !matches!(plan.as_str(), "enterprise" | "fde") {
        return Err(format!("--plan must be \"enterprise\" or \"fde\", not {plan:?}"));
    }
    if tenant.trim().is_empty() {
        if plan == "fde" {
            tenant = "*".to_string();
        } else {
            return Err("--tenant is required for plan \"enterprise\" (or use --plan fde for wildcard \"*\")".into());
        }
    }
    if tenant == "*" && plan != "fde" {
        return Err("wildcard --tenant \"*\" is only permitted for --plan fde".into());
    }

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let expires_at_ms = match (expires, days) {
        (Some(e), _) => parse_expiry_ms(&e)?,
        (None, Some(d)) if d > 0 => now_ms.saturating_add(d.saturating_mul(86_400_000)),
        (None, Some(_)) => return Err("--days must be above zero".into()),
        (None, None) => now_ms.saturating_add(365 * 86_400_000),
    };

    let key_bytes = match key_file {
        Some(p) => std::fs::read(&p).map_err(|e| format!("reading key file {p}: {e}"))?,
        None => {
            let mut buf = Vec::new();
            std::io::stdin().read_to_end(&mut buf).map_err(|e| format!("reading signing key from stdin: {e}"))?;
            buf
        }
    };
    let sk = parse_signing_key(&key_bytes)?;
    let kid = kid_of(&sk.verifying_key().to_bytes());
    let lic = EnterpriseLicence {
        licence_id: licence_id.clone(),
        client: client.clone(),
        plan: plan.clone(),
        tenant: tenant.clone(),
        features,
        max_agents,
        issued_at_ms: now_ms,
        expires_at_ms,
    };
    let token = sign_enterprise(&sk, &lic);
    let sha = hex::encode(Sha256::digest(format!("{token}\n").as_bytes()));

    if let Some(p) = &out_path {
        std::fs::write(p, format!("{token}\n")).map_err(|e| format!("writing {p}: {e}"))?;
    } else {
        println!("{token}");
    }

    if let Some(reg) = &register_path {
        use std::io::Write as _;
        let line = json!({
            "licence_id": licence_id,
            "client": client,
            "plan": plan,
            "tenant": tenant,
            "kid": kid,
            "issued_at": unix_s_to_rfc3339(now_ms / 1000),
            "expires_at": unix_s_to_rfc3339(expires_at_ms / 1000),
            "sha256": sha,
        })
        .to_string();
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(reg)
            .map_err(|e| format!("opening register {reg}: {e}"))?;
        writeln!(f, "{line}").map_err(|e| format!("writing register {reg}: {e}"))?;
    }
    Ok(())
}

/// The watcher: every second, read the `[licence]` files again if they changed, and record a change of the shop's
/// standing (an expiry passing changes no file). Stops with `stop`.
pub fn spawn(g: std::sync::Arc<crate::engine::Guard>, stop: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    std::thread::spawn(move || {
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(1000));
            if g.cfg().licence.is_none() {
                continue;
            }
            if !g.refresh_licence() {
                let now = (g.clock)();
                let s = g.licence_now(now);
                g.note_licence(&s, now);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_base64url_only() {
        assert_eq!(unb64url("").as_deref(), Some(&[][..]));
        assert_eq!(unb64url("AA").as_deref(), Some(&[0u8][..]));
        assert!(unb64url("AB").is_none(), "a non-zero trailing bit is another spelling");
        assert!(unb64url("AA==").is_none(), "padding");
        assert!(unb64url("A").is_none(), "one character over");
        assert!(unb64url("A+A").is_none() && unb64url("A/A").is_none(), "standard base64");
    }

    #[test]
    fn times_are_whole_numbers_up_to_two_to_the_53() {
        assert_eq!(time(&json!(0)), Some(0));
        assert_eq!(time(&json!(9_007_199_254_740_991u64)), Some(MAX_SAFE));
        assert_eq!(time(&json!(9_007_199_254_740_992u64)), None);
        assert_eq!(time(&json!(-1)), None);
        assert_eq!(time(&json!(1.5)), None);
        assert_eq!(time(&json!(2.0)), Some(2));
        assert_eq!(time(&json!("5")), None);
        assert_eq!(time_or_null(&J::Null), Some(None));
    }

    fn block() -> config::Licence {
        config::Licence {
            shop: "s".into(),
            deployment: "d".into(),
            wind_down_refuses: vec!["create_link".into()],
            stopped_refuses: vec!["create_link".into(), "send".into()],
            owner_numbers: vec!["+91 98765 43210".into()],
            ..Default::default()
        }
    }

    #[test]
    fn no_lease_or_an_unlisted_shop_is_no_licence_only_in_a_build_with_a_key() {
        let cfg = block();
        let none = Held::default();
        assert_eq!(
            standing(&cfg, &none, 10, 0, true),
            Standing::Unlicensed("no good lease for this server has been read")
        );
        assert_eq!(
            standing(&cfg, &none, 10, 0, false),
            Standing::Unrestricted("no good lease for this server has been read")
        );
        let other = Shop {
            id: "other".into(),
            plan: "business".into(),
            state: State::Active,
            paid_through: 0,
            grace_days: 0,
            expires: 100,
            stop_at: None,
            export_until: None,
            notice: None,
        };
        let held = Held {
            taken: Some(Taken {
                lease: Lease { deployment: "d".into(), serial: 1, issued_at: 1, shops: vec![other] },
                kid: TEST_KID.into(),
                taken_at_ms: 0,
            }),
            ..Default::default()
        };
        assert_eq!(standing(&cfg, &held, 10, 0, true), Standing::Unlicensed("the lease does not list this shop"));
        assert_eq!(standing(&cfg, &held, 10, 0, false).label(), "not_restricted");
        assert_eq!(standing(&cfg, &held, 10, 0, true).label(), NO_LICENCE);
    }

    #[test]
    fn no_licence_refuses_everything_but_what_is_owed_and_a_send_to_the_owner() {
        let mut cfg = block();
        let none = BTreeMap::new();
        for op in ["refund", "cancel_link", "list_links", "read_number", "get_calendar", "list", "patch", "delete"] {
            assert_eq!(refusal_unlicensed(&cfg, "why", op, &none), None, "{op}");
        }
        for op in ["create_link", "insert", "send", "free_busy", "charge_card"] {
            let w = refusal_unlicensed(&cfg, "why", op, &none).unwrap();
            assert!(w.starts_with("subscription_suspended: shop s has no licence on this server (why)"), "{w}");
        }
        let owner: BTreeMap<String, Value> = [("to".to_string(), Value::Str("919876543210".into()))].into();
        assert_eq!(refusal_unlicensed(&cfg, "why", "send", &owner), None, "the owner's number");
        assert!(refusal_unlicensed(&cfg, "why", "create_link", &owner).is_some(), "never lifts the wind-down's list");
        // An empty list (valid in a block) still refuses: no licence does not depend on what the block lists.
        cfg.wind_down_refuses = vec![];
        cfg.stopped_refuses = vec![];
        assert!(refusal_unlicensed(&cfg, "why", "create_link", &none).is_some());
    }

    #[test]
    fn the_never_refused_operations_pass_in_the_stop() {
        let cfg = config::Licence {
            shop: "s".into(),
            deployment: "d".into(),
            wind_down_refuses: vec!["create_link".into()],
            stopped_refuses: vec!["create_link".into(), "send".into()],
            owner_numbers: vec!["+91 98765 43210".into()],
            ..Default::default()
        };
        let none = BTreeMap::new();
        for op in ["refund", "cancel_link", "list_links", "read_number", "get_calendar", "list", "patch", "delete"] {
            assert_eq!(refusal(&cfg, State::Stopped, op, &none), None, "{op}");
        }
        assert!(refusal(&cfg, State::WindDown, "create_link", &none).is_some());
        assert!(refusal(&cfg, State::WindDown, "send", &none).is_none(), "send is refused only in the stop");
        assert!(refusal(&cfg, State::Stopped, "send", &none).is_some());
        let owner: BTreeMap<String, Value> = [("to".to_string(), Value::Str("919876543210".into()))].into();
        assert!(refusal(&cfg, State::Stopped, "send", &owner).is_none(), "the owner's number");
        let other: BTreeMap<String, Value> = [("to".to_string(), Value::Str("919876543211".into()))].into();
        assert!(refusal(&cfg, State::Stopped, "send", &other).is_some());
        // The owner's exception never lifts a wind-down operation.
        assert!(refusal(&cfg, State::Stopped, "create_link", &owner).is_some());
        for s in [State::Active, State::Reminder, State::Warning] {
            assert!(refusal(&cfg, s, "create_link", &none).is_none());
        }
    }

    #[test]
    fn enterprise_and_fde_offline_licence_checks_expiry_tenant_and_max_agents() {
        let sk = ed25519_dalek::SigningKey::from_bytes(&[0x9d; 32]);
        let pk = sk.verifying_key().to_bytes();
        let keys = [pk];
        let now_ms = 1_800_000_000_000u64;
        let ent = EnterpriseLicence {
            licence_id: "ent-acme-1".into(),
            client: "Acme Corp".into(),
            plan: "enterprise".into(),
            tenant: "acme".into(),
            features: vec!["oidc".into(), "webhook".into()],
            max_agents: 2,
            issued_at_ms: now_ms - 60_000,
            expires_at_ms: now_ms + 86_400_000,
        };
        let token = sign_enterprise(&sk, &ent);
        assert!(token.starts_with("ge1."));
        let (parsed, kid) = check_enterprise(&token, &keys).unwrap();
        assert_eq!(parsed, ent);
        assert_eq!(kid, kid_of(&pk));

        // Unknown key is refused.
        let other = ed25519_dalek::SigningKey::from_bytes(&[0x4c; 32]);
        assert_eq!(check_enterprise(&token, &[other.verifying_key().to_bytes()]), Err(CheckCode::UnknownKey));

        // Wildcard tenant "*" is refused on enterprise plan, accepted on FDE plan.
        let bad_wild = EnterpriseLicence { tenant: "*".into(), ..ent.clone() };
        assert_eq!(check_enterprise(&sign_enterprise(&sk, &bad_wild), &keys), Err(CheckCode::WrongShape));
        let fde = EnterpriseLicence { plan: "fde".into(), tenant: "*".into(), max_agents: 0, ..ent.clone() };
        let fde_tok = sign_enterprise(&sk, &fde);
        let (fde_parsed, _) = check_enterprise(&fde_tok, &keys).unwrap();
        assert!(fde_parsed.covers_tenant("acme") && fde_parsed.covers_tenant("other-tenant"));

        // Tenant mismatch is rejected in read_for_tenant.
        let cfg = config::Licence {
            mode: Some("enterprise".into()),
            lease_file: std::path::PathBuf::from("unused"),
            ..Default::default()
        };
        let f = Files {
            lease: Some(token.clone()),
            seen: None,
            extensions: vec![],
            extensions_left_out: 0,
            fingerprint: "fp1".into(),
        };
        let wrong_tenant = read_for_tenant(&cfg, "other", &keys, &Held::default(), &f, now_ms);
        assert!(wrong_tenant.enterprise.is_none());
        assert!(wrong_tenant.not_taken[0].contains("not this tenant"));

        // Matching tenant is taken; active within expiry & max_agents.
        let held = read_for_tenant(&cfg, "acme", &keys, &Held::default(), &f, now_ms);
        assert!(held.enterprise.is_some());
        let s = standing_with_agents(&cfg, &held, now_ms / 1000, 0, true, 2);
        assert_eq!(s.label(), "active");
        let v = view(Some(&cfg), &held, &s);
        assert_eq!(v["mode"], "enterprise");
        assert_eq!(v["licensed"], true);
        assert_eq!(v["enterprise"]["licence_id"], "ent-acme-1");

        // Over max_agents refuses new work but never refuses recovery ops.
        let over = standing_with_agents(&cfg, &held, now_ms / 1000, 0, true, 3);
        assert_eq!(over.label(), "agent_limit_exceeded");
        let none = BTreeMap::new();
        assert!(refusal_enterprise(&cfg, &ent, false, true, 3, "create_link", &none).unwrap().contains("at most 2 agents"));
        assert!(refusal_enterprise(&cfg, &ent, false, true, 3, "refund", &none).is_none());

        // Past expiry refuses new work but allows refunds/reads/cancellations.
        let exp_s = standing_with_agents(&cfg, &held, (ent.expires_at_ms / 1000) + 10, 0, true, 1);
        assert_eq!(exp_s.label(), "expired");
        assert!(refusal_enterprise(&cfg, &ent, true, false, 1, "create_link", &none).unwrap().contains("expired"));
        assert!(refusal_enterprise(&cfg, &ent, true, false, 1, "refund", &none).is_none());
        assert!(refusal_enterprise(&cfg, &ent, true, false, 1, "cancel_link", &none).is_none());
        assert!(refusal_enterprise(&cfg, &ent, true, false, 1, "read_link", &none).is_none());

        // Auto-detection: ge1. token works even when mode is omitted (fleet default).
        let auto_cfg = config::Licence {
            deployment: "d1".into(),
            shop: "s1".into(),
            lease_file: std::path::PathBuf::from("unused"),
            ..Default::default()
        };
        let auto_held = read_for_tenant(&auto_cfg, "acme", &keys, &Held::default(), &f, now_ms);
        assert!(auto_held.enterprise.is_some());
    }

    #[test]
    fn issue_enterprise_cli_issues_valid_ge1_and_register_line_from_pem_key() {
        let dir = tempfile::tempdir().unwrap();
        let seed = [0x55u8; 32];
        let sk = ed25519_dalek::SigningKey::from_bytes(&seed);
        // RFC 8410 Ed25519 PKCS#8 DER: 16-byte header + 32-byte seed.
        let mut pkcs8 = vec![
            0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
        ];
        pkcs8.extend_from_slice(&seed);
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            base64::engine::general_purpose::STANDARD.encode(&pkcs8)
        );
        let key_path = dir.path().join("key.pem");
        let out_path = dir.path().join("acme.ge1");
        let reg_path = dir.path().join("register.jsonl");
        std::fs::write(&key_path, &pem).unwrap();

        let args: Vec<String> = [
            "--licence-id", "ent-001",
            "--client", "Acme",
            "--plan", "enterprise",
            "--tenant", "acme",
            "--features", "oidc,webhook",
            "--max-agents", "12",
            "--expires", "2028-01-15",
            "-o", out_path.to_str().unwrap(),
            "--register", reg_path.to_str().unwrap(),
            "--key-file", key_path.to_str().unwrap(),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(issue_enterprise_cli(&args), 0);

        let token = std::fs::read_to_string(&out_path).unwrap();
        let (lic, kid) = check_enterprise(token.trim(), &[sk.verifying_key().to_bytes()]).unwrap();
        assert_eq!(lic.licence_id, "ent-001");
        assert_eq!(lic.client, "Acme");
        assert_eq!(lic.plan, "enterprise");
        assert_eq!(lic.tenant, "acme");
        assert_eq!(lic.features, vec!["oidc", "webhook"]);
        assert_eq!(lic.max_agents, 12);
        assert_eq!(kid, kid_of(&sk.verifying_key().to_bytes()));

        let reg: J = serde_json::from_str(std::fs::read_to_string(&reg_path).unwrap().trim()).unwrap();
        assert_eq!(reg["kid"], kid);
        assert_eq!(reg["expires_at"], "2028-01-15T00:00:00Z");
        assert!(reg["issued_at"].as_str().unwrap().ends_with('Z'));
    }
}
