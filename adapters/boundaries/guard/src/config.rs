//! Guard deployment configuration (TOML). Credentials are stored as SHA-256
//! hashes: the config never holds an agent's or an admin's token, and the
//! upstream credential the Guard holds for the provider never leaves it.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    /// The workload id: the principal comes from this, never from the request.
    pub id: String,
    #[serde(default)]
    pub token_sha256: String,
    pub tenant: String,
    /// The user the agent acts for, when the deployment knows it.
    #[serde(default)]
    pub delegated_user: Option<String>,
    /// Operations this agent may call; empty means every operation in the bundle.
    #[serde(default)]
    pub operations: Vec<String>,
    /// The common name (or whole subject, when it has no common name) of the client certificate that stands for
    /// this agent over mutual TLS (`[listen_tls]` with a `client_ca_file`, slice 13). An agent with a `cert_subject`
    /// needs no token; one with both must present both.
    #[serde(default)]
    pub cert_subject: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Admin {
    pub id: String,
    pub token_sha256: String,
}

/// The configuration schema this Guard writes and reads (M5). Absent in a file means version 1
/// (written before versions existed; read as before). A newer version is refused.
pub const CONFIG_SCHEMA: u32 = 2;

/// The whole file is read strictly (ADR-0062): a table or a setting this Guard does not know is refused by name, so a
/// misspelt or newer setting is never ignored while the file reads as if it were in force. Every guard.toml the
/// monorepo ships and the deploy bundle writes holds only known settings.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The configuration's schema version (M5). Absent: 1.
    #[serde(default)]
    pub schema: Option<u32>,
    /// `production` makes the Guard refuse what a development setup tolerates: a secret written in the file, and an
    /// approver credential with no expiry (ADR-0052). Absent or `development`: as before.
    #[serde(default)]
    pub profile: Option<String>,
    /// Agent-facing proxy address.
    pub listen: String,
    /// Operator-facing address (approvals, kill switch, rollout, status). Never
    /// reachable with an agent credential.
    pub admin_listen: String,
    pub deployment: String,
    pub tenant: String,
    /// The tool this Guard fronts (matches the tool id in its rules).
    pub tool: String,
    /// `shadow` or `enforce`.
    pub mode: String,
    /// Tool provider `host:port` (plain HTTP unless `upstream_tls` is set).
    pub upstream: String,
    /// Headers the Guard adds to every forwarded request (the provider
    /// credential it holds instead of the agents).
    #[serde(default)]
    pub upstream_headers: BTreeMap<String, String>,
    #[serde(default = "default_timeout")]
    pub upstream_timeout_ms: u64,
    pub state: PathBuf,
    /// Initial policy bundle (canonical JSON bytes); the store's active policy
    /// wins unless this one is a newer version.
    pub bundle: PathBuf,
    #[serde(default)]
    pub bundle_digest: Option<String>,
    /// Simulated or real storage limit (SQLite `max_page_count`).
    #[serde(default)]
    pub max_page_count: Option<u32>,
    #[serde(default)]
    pub fallback_log: Option<PathBuf>,
    #[serde(default)]
    pub agents: Vec<Agent>,
    #[serde(default)]
    pub admins: Vec<Admin>,
    /// Approver id -> shared secret verifying signed approval notifications.
    #[serde(default)]
    pub notify_secrets: BTreeMap<String, String>,
    /// TLS to the provider (M3). Absent: plain HTTP, as before.
    #[serde(default)]
    pub upstream_tls: Option<UpstreamTls>,
    /// `deny` (M3, Bifrost-style default-deny): a route or MCP tool the policy does not list, and
    /// any MCP method other than the session plumbing and `tools/list`, is refused in every mode,
    /// shadow included. Absent: the earlier behaviour (refused in enforce; forwarded once and
    /// recorded as a bypass in shadow; other MCP methods pass as plumbing). New setups write `deny`.
    #[serde(default)]
    pub unlisted_tools: Option<String>,
    /// The provider's signed event deliveries (webhooks), on their own port (M3).
    #[serde(default)]
    pub webhook: Option<Webhook>,
    /// How often uncertain and acknowledged effects are reconciled in the background by receipt
    /// lookup (M3). Absent: every 30 s; 0 turns the background pass off (the next call or an
    /// operator still reconciles).
    #[serde(default)]
    pub reconcile_interval_ms: Option<u64>,
    /// How often the Guard checks its own protection with tripwires (calls it derives from its rules that must be
    /// refused or held; see `selfcheck`). Absent: every 300 s; 0 turns the periodic run off (the runs at start, after a
    /// reload and after a rollout stay). A change is applied by a reload.
    #[serde(default)]
    pub tripwire_interval_s: Option<u64>,
    /// Approver roles and approvers declared here (M4); more are added through the admin port.
    /// Without any approver nobody can approve a held call: an admin credential alone never does.
    #[serde(default)]
    pub roles: Vec<RoleDecl>,
    #[serde(default)]
    pub approvers: Vec<ApproverDecl>,
    /// The longest a policy exception may last (default 7 days).
    #[serde(default)]
    pub max_exception_seconds: Option<u64>,
    /// Free space to keep on the store's disk (M5, default 64 MB): below it, writes follow the
    /// declared ledger_full policy instead of failing halfway.
    #[serde(default)]
    pub min_free_mb: Option<u64>,
    /// How far back the clock may step before it is not trusted (M5, default 5000 ms).
    #[serde(default)]
    pub clock_tolerance_ms: Option<u64>,
    /// A stable name for this Guard process when several share one store. Each replica keeps its
    /// own clock high-water mark, so a replica whose clock is behind another's is not refused
    /// after a restart. Absent: one shared mark (one process per store). Must not change between
    /// restarts of the same replica.
    #[serde(default)]
    pub replica_id: Option<String>,
    /// Address of the health listener (`/healthz`, `/readyz`; no token, no details). Absent: none.
    #[serde(default)]
    pub health_listen: Option<String>,
    /// How long a Guard that was told to stop keeps accepting calls while reporting "draining", so
    /// a load balancer can stop sending (default 3000 ms). Calls in flight then finish.
    #[serde(default)]
    pub drain_ms: Option<u64>,
    /// Calls in flight at once in this process, over all agents (default 256). Over it: 503 "Guard is busy; nothing
    /// was sent" with `Retry-After`. 0 turns the limit off.
    #[serde(default)]
    pub max_in_flight: Option<u64>,
    /// Calls in flight at once for one agent (default 64). 0 turns the limit off.
    #[serde(default)]
    pub max_in_flight_per_agent: Option<u64>,
    /// The largest request body accepted, in bytes (default 1 MiB).
    #[serde(default)]
    pub max_body_bytes: Option<u64>,
    /// `postgres://user:password@host/db` (ADR-0052 slice 8): the shared store several replicas use. A `${env:NAME}`
    /// or `${file:/path}` reference is allowed (and kept out of logs). Absent: the SQLite file at `state`.
    #[serde(default)]
    pub database_url: Option<String>,
    /// For `geo-guard mcp-stdio`: environment variables for the MCP server the bridge starts, and for it only (the agent
    /// that started the bridge never sees them). `${env:NAME}` and `${file:/path}` references are resolved.
    #[serde(default)]
    pub child_env: BTreeMap<String, String>,
    /// With `database_url`, for `geo-guard ledger-writer`: the folder of the evidence ledger (default: `evidence` beside
    /// `state`). It lives on the writer's own volume.
    #[serde(default)]
    pub evidence_dir: Option<PathBuf>,
    /// For `geo-guard ledger-writer`: where it serves `/export` and `/anchor` (operator token). Loopback in the
    /// production profile: reach it with a port-forward or from the pod.
    #[serde(default)]
    pub ledger_listen: Option<String>,
    /// The longest one statement may run on Postgres before it is cancelled (default 2000 ms).
    #[serde(default)]
    pub statement_timeout_ms: Option<u64>,
    /// With `database_url`: `database` (the default) moves this machine's clock by its measured offset from the
    /// database's, so expiries, windows and leases use one clock; `local` uses this machine's clock as it is.
    #[serde(default)]
    pub time_source: Option<String>,
    /// `json` writes one JSON line per decision on stdout (ADR-0052 slice 5). Absent: the earlier text.
    #[serde(default)]
    pub log_format: Option<String>,
    /// Slice 12 (ADR-0052): which transport serves. `hyper` (default) or `threads` (the earlier thread-per-connection
    /// server and a new provider connection per call, kept for one release so behaviour can be compared).
    #[serde(default)]
    pub transport: Option<String>,
    /// `host:port` of an OpenTelemetry collector (OTLP/HTTP, JSON, plain HTTP). With it set, Guard sends one span per
    /// call. Absent: no traces.
    #[serde(default)]
    pub otlp_endpoint: Option<String>,
    /// Slice 13: TLS (and optional mutual TLS, and HTTP/2) on the agent and admin ports.
    #[serde(default)]
    pub listen_tls: Option<ListenTls>,
    /// Slice 13: a certificate Guard presents to the provider.
    #[serde(default)]
    pub upstream_client_cert: Option<ClientCert>,
    /// Slice 13: a local front whose forwarded client identity is believed.
    #[serde(default)]
    pub trusted_front: Option<TrustedFront>,
    /// `[mcp]` (ADR-0053 slice M6): what the evidence keeps of each MCP `tools/call`.
    #[serde(default)]
    pub mcp: McpEvidence,
    /// `[licence]` (plan B13, ADR-0062): fleet's signed licence lease for the shop this Guard is in front of, checked
    /// offline with the public keys built into this binary, or an offline enterprise/FDE signed licence (`mode = "enterprise"`).
    /// Absent: no licence check, as before.
    #[serde(default)]
    pub licence: Option<Licence>,
    /// `[approval_webhook]` (ADR-0052 slice 19): outbound signed webhook fired when Guard holds a call for approval.
    /// Delivery is non-blocking and never alters a Guard decision.
    #[serde(default)]
    pub approval_webhook: Option<ApprovalWebhook>,
    /// `[oidc]` (ADR-0052 slice 19): OIDC JWT verification for approvers on the admin port.
    /// Maps a verified JWT's configured claim (`email` or `sub`) to an approver in Guard's directory.
    #[serde(default)]
    pub oidc: Option<Oidc>,
    /// ADR-0052 slice 16a: stamp `X-Geo-Actor: <agent_id>` onto forwarded upstream requests (replacing any
    /// client-supplied header) so an Explore controlled gateway can attribute calls to the originating agent.
    #[serde(default)]
    pub stamp_actor_header: bool,
    /// `[primitives]` (ADR-0072): hardware-inspired software authority primitives (multi-dimensional leases,
    /// freshness watchdogs, wire-level provenance argument pinning, bounded sequence automata, Simplex fallback
    /// routing, category circuit breakers, and WebAuthn/Ed25519 call-bound hardware approvals).
    #[serde(default)]
    pub primitives: PrimitivesConfig,
    /// Names of settings that hold a secret written in plain text in the file (never the values).
    /// Filled in by [`Config::load`]; use `${env:NAME}` or `${file:/path}` instead.
    #[serde(skip)]
    pub literal_secrets: Vec<String>,
}

/// `[primitives]` (ADR-0072): additive configuration for the portable `AuthorityKernel` inside `geo-guard`.
#[derive(Debug, Clone, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PrimitivesConfig {
    /// Bounded ring capacity for the read cache and temporal sequence monitor (default 512).
    #[serde(default)]
    pub ring_capacity: Option<usize>,
    /// Authoritative read operations whose 2xx JSON responses populate `VerifiedReadCache`.
    #[serde(default)]
    pub read_operations: Vec<ReadCaptureDecl>,
    /// Input-freshness watchdog rules decaying stale reads to Kleene `Unknown`.
    #[serde(default)]
    pub freshness_rules: Vec<FreshnessRuleDecl>,
    /// Wire-level provenance argument pinning rules (`ArgumentFromVerifiedSource`).
    #[serde(default)]
    pub provenance_rules: Vec<ProvenanceRuleDecl>,
    /// Statically bounded temporal call-ordering sequence rules (`required_prior` / `forbidden_after`).
    #[serde(default)]
    pub sequence_rules: Vec<SequenceRuleDecl>,
    /// Deterministic Simplex fallback routes activated on declared triggers.
    #[serde(default)]
    pub simplex_fallbacks: Vec<SimplexFallbackDecl>,
    /// Named capability categories mapped to operation lists (`money_movement = ["refund"]`).
    #[serde(default)]
    pub categories: BTreeMap<String, Vec<String>>,
    /// Call-bound hardware approval policy (WebAuthn/Passkey ES256 or Ed25519 / raw Ed25519 key).
    #[serde(default)]
    pub hardware_approval: Option<HardwareApprovalPolicy>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReadCaptureDecl {
    pub operation: String,
    pub key_field: String,
    #[serde(default)]
    pub provenance: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FreshnessRuleDecl {
    pub id: String,
    pub operation: String,
    pub source_operation: String,
    pub key_field: String,
    pub max_staleness_ms: u64,
    #[serde(default)]
    pub require_snapshot_match: bool,
    #[serde(default)]
    pub min_provenance: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProvenanceRuleDecl {
    pub id: String,
    pub operation: String,
    pub field: String,
    pub source_operation: String,
    pub source_field: String,
    #[serde(default)]
    pub key_field: Option<String>,
    #[serde(default)]
    pub min_provenance: Option<String>,
    #[serde(default)]
    pub max_staleness_ms: Option<u64>,
    #[serde(default)]
    pub allow_numeric_le: bool,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SequenceRuleDecl {
    pub id: String,
    pub operation: String,
    #[serde(default)]
    pub required_prior: Vec<String>,
    #[serde(default)]
    pub forbidden_after: Vec<String>,
    #[serde(default)]
    pub window_ms: Option<u64>,
    #[serde(default)]
    pub match_key_field: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SimplexFallbackDecl {
    pub operation: String,
    pub mode: String,
    pub target: String,
    pub triggers: Vec<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HardwareApprovalPolicy {
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub require_uv: bool,
    #[serde(default)]
    pub rp_id: Option<String>,
    #[serde(default)]
    pub allowed_suites: Vec<String>,
    #[serde(default)]
    pub trusted_key_ids: Vec<String>,
}

/// `[[roles]]`: see [`geo_contracts::ApproverRole`]. `"*"` covers any; an empty list covers
/// nothing. `max_amount` is in the rule's own units (say which in `amount_unit`).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleDecl {
    pub id: String,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub operations: Vec<String>,
    #[serde(default)]
    pub rules: Vec<String>,
    #[serde(default)]
    pub tenants: Vec<String>,
    #[serde(default)]
    pub max_amount: Option<String>,
    #[serde(default)]
    pub amount_unit: Option<String>,
    #[serde(default)]
    pub escalate_after_seconds: Option<u64>,
    #[serde(default)]
    pub escalates_to: Option<String>,
    /// B37 (ADR-0061): how many different holders of this role must approve a request assigned to it (two of a
    /// committee of three, say). Absent or 1: one, as before.
    #[serde(default)]
    pub approvals_needed: Option<u32>,
}

/// The most approvals a role may ask for.
pub const MAX_APPROVALS: u32 = 20;

/// A role's `approvals_needed` as the directory keeps it: one is written as absent, so a role that says 1 is the same
/// role, with the same encoding, as one that says nothing.
pub fn approvals_needed(n: Option<u32>) -> Option<u32> {
    n.filter(|n| *n > 1)
}

/// `[[approvers]]`: a person who may approve, with their roles and (optionally) a credential hash.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproverDecl {
    pub id: String,
    #[serde(default)]
    pub token_sha256: Option<String>,
    #[serde(default)]
    pub roles: Vec<String>,
}

/// TLS to the provider: the certificate must chain to a trusted CA and carry `server_name`
/// (default: the upstream host); `pins` (sha256 of the public key, `sha256:<hex>`) narrow it to
/// the provider's own key.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct UpstreamTls {
    #[serde(default)]
    pub server_name: Option<String>,
    /// An extra trusted CA certificate (PEM), for example a test CA.
    #[serde(default)]
    pub ca_file: Option<PathBuf>,
    /// Trust the operating system's roots too (default: only when no `ca_file` is given).
    #[serde(default)]
    pub system_roots: Option<bool>,
    #[serde(default)]
    pub pins: Vec<String>,
}

/// TLS for the agent and admin ports (slice 13). The certificate and key are read again when either file changes.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ListenTls {
    pub cert_file: PathBuf,
    pub key_file: PathBuf,
    /// CA certificate(s) (PEM) that sign agents' client certificates. Absent: no client certificates.
    #[serde(default)]
    pub client_ca_file: Option<PathBuf>,
    /// `required` (default when a CA is set) or `optional` (a client may connect with a token only).
    #[serde(default)]
    pub client_auth: Option<String>,
    /// How often the files are checked for a change (default 1000 ms).
    #[serde(default)]
    pub reload_check_ms: Option<u64>,
}

/// `[mcp]`: evidence per MCP `tools/call`. Each call always leaves digests of the request and the reply; the values
/// themselves are kept only with `record_values = true` (off by default).
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct McpEvidence {
    /// Keep the call's arguments and the server's reply in the evidence, as a payload stored apart from the chain
    /// (it can be deleted or redacted without touching the chain). Default false: digests only.
    #[serde(default)]
    pub record_values: bool,
    /// The server's name in the evidence. `geo mcp proxy` sets it from the wrapped entry; default: `tool`.
    #[serde(default)]
    pub server: Option<String>,
}

/// `[licence]` (plan B13, ADR-0062; the lease's format is ADR-0059's). The deploy bundle writes it; the files are the
/// bundle's `state/licence/`, mounted read-only. Guard reads them again when they change, never needing a restart.
///
/// In the wind-down Guard refuses `wind_down_refuses` with its own reason, `subscription_suspended` (not a policy
/// denial); in the final stop it also refuses `stopped_refuses`, except a call whose `recipient_field` is one of
/// `owner_numbers`. Refunds, `cancel_link`, reads, lists, `patch` and `delete` are never refused in any state, and the
/// configuration refuses a list that names one. A shop the lease does not list, and a Guard that has taken no lease,
/// are not restricted.
#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Licence {
    /// `"fleet"` (the default: fleet's signed `gl1.` lease) or `"enterprise"` (an offline signed `ge1.` enterprise/FDE
    /// licence file with zero fleet phone-home). A `ge1.` token in `lease_file`/`licence_file` is also auto-detected.
    #[serde(default)]
    pub mode: Option<String>,
    /// The kept lease (one `gl1.` token on one line), or the offline enterprise licence file when `licence_file` is unset.
    #[serde(default)]
    pub lease_file: PathBuf,
    /// Offline enterprise/FDE licence file (`ge1.` token). When set, takes precedence over `lease_file`.
    #[serde(default)]
    pub licence_file: Option<PathBuf>,
    /// The bundle's `seen.json`: its `newest_issued_at` is a floor on the time a lease is judged at, so a clock set back
    /// never stretches a lease past it. Absent or unreadable: no floor from it.
    #[serde(default)]
    pub seen_file: Option<PathBuf>,
    /// Emergency extensions (`*.gx1`, one token each). Absent: none.
    #[serde(default)]
    pub extensions_dir: Option<PathBuf>,
    /// The server's id in fleet (the lease's `deployment`): a lease for another deployment is refused.
    /// Optional in `mode = "enterprise"`.
    #[serde(default)]
    pub deployment: String,
    /// The shop this Guard is in front of (an id in the lease's `shops`). Optional in `mode = "enterprise"`.
    #[serde(default)]
    pub shop: String,
    /// Expected tenant for an enterprise/FDE licence (defaults to the Guard's `tenant`).
    #[serde(default)]
    pub tenant: Option<String>,
    /// Operations refused from the wind-down on.
    #[serde(default)]
    pub wind_down_refuses: Vec<String>,
    /// Operations also refused in the final stop.
    #[serde(default)]
    pub stopped_refuses: Vec<String>,
    /// The shop owner's number(s). In the final stop an operation that only `stopped_refuses` lists still goes through
    /// when its `recipient_field` is one of them (digits are compared; `+`, spaces and dashes are ignored).
    #[serde(default)]
    pub owner_numbers: Vec<String>,
    /// The argument that holds the recipient (default `to`, as WhatsApp's send takes it).
    #[serde(default)]
    pub recipient_field: Option<String>,
}

/// Operations a licence never refuses, in any state: money owed to a customer, cancellations, reads and lists, and
/// changes to existing bookings. A `[licence]` list that names one is refused.
pub fn never_refused_by_licence(op: &str) -> bool {
    let starts = |p: &str| op == p || op.starts_with(&format!("{p}_"));
    op.starts_with("refund")
        || op.starts_with("cancel")
        || ["read", "list", "get", "lookup"].iter().any(|p| starts(p))
        || op == "patch"
        || op == "delete"
}

/// An id in a lease: lowercase letters, digits, `-` and `_`, starting with a letter or digit, at most 64 characters.
pub fn lease_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-' || *c == b'_')
}

/// The digits of a phone number, when it is written as one (`+`, spaces, dashes and brackets aside): 6 to 15 digits.
pub fn phone_digits(s: &str) -> Option<String> {
    let t = s.trim();
    if !t.chars().all(|c| c.is_ascii_digit() || matches!(c, '+' | ' ' | '-' | '(' | ')')) {
        return None;
    }
    let d: String = t.chars().filter(char::is_ascii_digit).collect();
    (6..=15).contains(&d.len()).then_some(d)
}

impl Licence {
    pub fn recipient_field(&self) -> &str {
        self.recipient_field.as_deref().unwrap_or("to")
    }

    /// Whether `[licence]` is explicitly configured for offline enterprise/FDE mode.
    pub fn is_enterprise(&self) -> bool {
        self.mode.as_deref() == Some("enterprise")
    }

    /// The token file path (`licence_file` when set, otherwise `lease_file`).
    pub fn token_file(&self) -> &Path {
        self.licence_file.as_deref().unwrap_or(&self.lease_file)
    }

    pub fn validate(&self) -> Result<(), String> {
        match self.mode.as_deref() {
            None | Some("fleet") | Some("enterprise") => {}
            Some(m) => return Err(format!("licence.mode must be \"fleet\" or \"enterprise\", not {m:?}")),
        }
        if self.token_file().as_os_str().is_empty() {
            return Err("licence needs licence_file or lease_file".into());
        }
        if self.is_enterprise() {
            if !self.deployment.is_empty() && !lease_id(&self.deployment) {
                return Err(format!(
                    "licence.deployment {:?} is not a lease id (lowercase letters, digits, - and _, at most 64)",
                    self.deployment
                ));
            }
            if !self.shop.is_empty() && !lease_id(&self.shop) {
                return Err(format!(
                    "licence.shop {:?} is not a lease id (lowercase letters, digits, - and _, at most 64)",
                    self.shop
                ));
            }
            if let Some(t) = &self.tenant
                && t.trim().is_empty()
            {
                return Err("licence.tenant is empty".into());
            }
        } else {
            if !lease_id(&self.deployment) {
                return Err(format!(
                    "licence.deployment {:?} is not a lease id (lowercase letters, digits, - and _, at most 64)",
                    self.deployment
                ));
            }
            if !lease_id(&self.shop) {
                return Err(format!(
                    "licence.shop {:?} is not a lease id (lowercase letters, digits, - and _, at most 64)",
                    self.shop
                ));
            }
        }
        for (list, ops) in [("wind_down_refuses", &self.wind_down_refuses), ("stopped_refuses", &self.stopped_refuses)]
        {
            for op in ops {
                if op.trim().is_empty() || op.trim() != op {
                    return Err(format!("licence.{list} holds {op:?}, which is not an operation name"));
                }
                if never_refused_by_licence(op) {
                    return Err(format!(
                        "licence.{list} names {op}: a licence never refuses refunds, cancellations, reads, lists, patch or delete, in any state (money owed to a customer always goes through)"
                    ));
                }
            }
        }
        if let Some(n) = self.owner_numbers.iter().find(|n| phone_digits(n).is_none()) {
            return Err(format!("licence.owner_numbers holds {n:?}, which is not a phone number (6 to 15 digits)"));
        }
        if self.recipient_field.as_deref().is_some_and(|f| f.trim().is_empty()) {
            return Err("licence.recipient_field is empty".into());
        }
        Ok(())
    }
}

/// `[approval_webhook]` (ADR-0052 slice 19): outbound HMAC-SHA256 signed POST fired asynchronously when a call is held.
#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ApprovalWebhook {
    /// Target URL (`https://...` or `http://...`).
    pub url: String,
    /// Signing secret (`${env:NAME}` or `${file:/path}` in production).
    pub secret: String,
    /// Per-attempt timeout in milliseconds (default 3000 ms).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Maximum retry attempts after an initial transient failure (default 3, max 5).
    #[serde(default)]
    pub max_retries: Option<u32>,
    /// Base retry backoff in milliseconds (default 200 ms).
    #[serde(default)]
    pub backoff_ms: Option<u64>,
}

impl ApprovalWebhook {
    pub fn validate(&self, production: bool) -> Result<(), String> {
        let rest = if let Some(r) = self.url.strip_prefix("https://") {
            r
        } else if let Some(r) = self.url.strip_prefix("http://") {
            let host = r.split('/').next().unwrap_or("");
            if production && !is_loopback(host) {
                return Err(format!(
                    "profile = \"production\" needs an https:// approval_webhook.url when not on loopback ({})",
                    self.url
                ));
            }
            r
        } else {
            return Err(format!("approval_webhook.url must start with https:// or http://, not {:?}", self.url));
        };
        let host = rest.split('/').next().unwrap_or("");
        if host.is_empty() {
            return Err(format!("approval_webhook.url has no host: {:?}", self.url));
        }
        if self.secret.is_empty() {
            return Err("approval_webhook.secret is empty".into());
        }
        if self.max_retries.is_some_and(|r| r > 5) {
            return Err("approval_webhook.max_retries must be at most 5".into());
        }
        Ok(())
    }
}

/// `[oidc]` (ADR-0052 slice 19): verify signed JWTs (`RS256` or `EdDSA`) presented by approvers on the admin port.
#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Oidc {
    /// Expected `iss` claim (exact match).
    pub issuer: String,
    /// Expected `aud` claim (exact match or element of array `aud`).
    pub audience: String,
    /// Path to a JWKS JSON file (`{"keys": [...]}`).
    #[serde(default)]
    pub jwks_file: Option<PathBuf>,
    /// Inline JWKS JSON string (`${env:}` / `${file:}` supported).
    #[serde(default)]
    pub jwks_json: Option<String>,
    /// Inline PEM public key (SPKI `PUBLIC KEY` or `RSA PUBLIC KEY`; `${env:}` / `${file:}` supported).
    #[serde(default)]
    pub public_key_pem: Option<String>,
    /// Path to a PEM public key file.
    #[serde(default)]
    pub public_key_file: Option<PathBuf>,
    /// Claim mapped to Guard's approver directory ID: `"email"` or `"sub"` (default `"sub"`).
    #[serde(default)]
    pub claim: Option<String>,
    /// Clock skew leeway in seconds for `exp` / `nbf` (default 60).
    #[serde(default)]
    pub leeway_seconds: Option<u64>,
}

impl Oidc {
    pub fn claim_name(&self) -> &str {
        self.claim.as_deref().unwrap_or("sub")
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.issuer.trim().is_empty() {
            return Err("oidc.issuer is empty".into());
        }
        if self.audience.trim().is_empty() {
            return Err("oidc.audience is empty".into());
        }
        if self.jwks_file.is_none()
            && self.jwks_json.is_none()
            && self.public_key_pem.is_none()
            && self.public_key_file.is_none()
        {
            return Err("oidc needs jwks_file, jwks_json, public_key_pem or public_key_file".into());
        }
        match self.claim.as_deref() {
            None | Some("sub") | Some("email") => {}
            Some(c) => return Err(format!("oidc.claim must be \"email\" or \"sub\", not {c:?}")),
        }
        Ok(())
    }
}

/// A client certificate Guard presents to the provider (mutual TLS to the provider, slice 13).
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ClientCert {
    pub cert_file: PathBuf,
    pub key_file: PathBuf,
}

/// A local TLS-terminating front (a sidecar proxy or ingress) whose forwarded client identity Guard believes. Only a
/// connection from `address` is believed; the same header from anyone else is dropped.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct TrustedFront {
    /// The front's IP address (for example `127.0.0.1`).
    pub address: String,
    /// The header that carries the client certificate's common name.
    pub identity_header: String,
}

/// Provider events (webhooks): verified with the provider's signing secret, deduplicated by event
/// id, and used only as a prompt to look the record up (delivery order is not trusted).
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Webhook {
    pub listen: String,
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default)]
    pub secret_file: Option<PathBuf>,
    /// Maximum age of a signed delivery (default 300 s, the provider's documented default).
    #[serde(default)]
    pub tolerance_seconds: Option<u64>,
}

impl Webhook {
    pub fn secret(&self) -> Result<String, String> {
        match (&self.secret, &self.secret_file) {
            (Some(s), _) => Ok(s.clone()),
            (None, Some(f)) => {
                std::fs::read_to_string(f).map(|s| s.trim().to_string()).map_err(|e| format!("{}: {e}", f.display()))
            }
            (None, None) => Err("webhook needs secret or secret_file".into()),
        }
    }
}

impl Default for Config {
    fn default() -> Config {
        Config {
            schema: Some(CONFIG_SCHEMA),
            listen: "127.0.0.1:0".into(),
            admin_listen: "127.0.0.1:0".into(),
            deployment: String::new(),
            tenant: String::new(),
            tool: String::new(),
            mode: "shadow".into(),
            upstream: String::new(),
            upstream_headers: BTreeMap::new(),
            upstream_timeout_ms: default_timeout(),
            state: PathBuf::new(),
            bundle: PathBuf::new(),
            bundle_digest: None,
            max_page_count: None,
            fallback_log: None,
            agents: vec![],
            admins: vec![],
            notify_secrets: BTreeMap::new(),
            upstream_tls: None,
            unlisted_tools: None,
            webhook: None,
            reconcile_interval_ms: None,
            tripwire_interval_s: None,
            roles: vec![],
            approvers: vec![],
            max_exception_seconds: None,
            min_free_mb: None,
            clock_tolerance_ms: None,
            replica_id: None,
            health_listen: None,
            drain_ms: None,
            profile: None,
            max_in_flight: None,
            max_in_flight_per_agent: None,
            max_body_bytes: None,
            database_url: None,
            child_env: BTreeMap::new(),
            evidence_dir: None,
            ledger_listen: None,
            statement_timeout_ms: None,
            log_format: None,
            time_source: None,
            transport: None,
            otlp_endpoint: None,
            listen_tls: None,
            upstream_client_cert: None,
            trusted_front: None,
            mcp: McpEvidence::default(),
            licence: None,
            approval_webhook: None,
            oidc: None,
            stamp_actor_header: false,
            primitives: PrimitivesConfig::default(),
            literal_secrets: vec![],
        }
    }
}

/// Resolve one `${env:NAME}` / `${file:/path}` reference in place. Returns whether the value was
/// a literal (no reference). Errors name the setting and the variable or file, never a value.
fn resolve(v: &mut String, what: &str) -> Result<bool, String> {
    let Some(r) = v.strip_prefix("${").and_then(|r| r.strip_suffix('}')) else {
        return Ok(true);
    };
    if let Some(name) = r.strip_prefix("env:") {
        match std::env::var(name) {
            Ok(x) if !x.is_empty() => *v = x,
            _ => return Err(format!("{what}: the environment variable {name} is not set (or is empty)")),
        }
    } else if let Some(path) = r.strip_prefix("file:") {
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("{what}: cannot read the secret file {path}: {e}"))?;
        let t = text.trim_end_matches(['\n', '\r']).to_string();
        if t.is_empty() {
            return Err(format!("{what}: the secret file {path} is empty"));
        }
        *v = t;
    } else {
        return Err(format!("{what}: unknown reference ${{{r}}} (use ${{env:NAME}} or ${{file:/path}})"));
    }
    Ok(false)
}

fn default_timeout() -> u64 {
    30_000
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut table: toml::Table = text.parse().map_err(|e| format!("{}: {e}", path.display()))?;
        // The environment fills or overrides the addresses and the state path. The mode and the
        // credentials are never taken from it.
        let over = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let (e_state, e_health) = (over("GEO_GUARD_STATE"), over("GEO_GUARD_HEALTH_LISTEN"));
        for (var, key) in [
            ("GEO_GUARD_LISTEN", "listen"),
            ("GEO_GUARD_ADMIN_LISTEN", "admin_listen"),
            ("GEO_GUARD_UPSTREAM", "upstream"),
        ] {
            if let Some(v) = over(var) {
                table.insert(key.into(), toml::Value::String(v));
            }
        }
        if let Some(v) = &e_state {
            table.insert("state".into(), toml::Value::String(v.clone()));
        }
        if let Some(v) = over("GEO_GUARD_DRAIN_MS") {
            let ms: i64 =
                v.parse().map_err(|_| format!("GEO_GUARD_DRAIN_MS must be a number of milliseconds, not {v}"))?;
            table.insert("drain_ms".into(), toml::Value::Integer(ms));
        }
        if let Some(v) = &e_health {
            table.insert("health_listen".into(), toml::Value::String(v.clone()));
        }
        let mut c: Config = toml::Value::Table(table).try_into().map_err(|e| format!("{}: {e}", path.display()))?;
        c.resolve_secrets()?;
        // Relative paths are relative to the config file.
        let base = path.parent().unwrap_or(Path::new("."));
        for p in [&mut c.state, &mut c.bundle] {
            if p.is_relative() {
                *p = base.join(&*p);
            }
        }
        let (lease, lic_file, seen, ext) = match c.licence.as_mut() {
            Some(l) => (
                (!l.lease_file.as_os_str().is_empty()).then_some(&mut l.lease_file),
                l.licence_file.as_mut(),
                l.seen_file.as_mut(),
                l.extensions_dir.as_mut(),
            ),
            None => (None, None, None, None),
        };
        let (oidc_jwks, oidc_pem) = match c.oidc.as_mut() {
            Some(o) => (o.jwks_file.as_mut(), o.public_key_file.as_mut()),
            None => (None, None),
        };
        for f in [
            c.fallback_log.as_mut(),
            c.upstream_tls.as_mut().and_then(|t| t.ca_file.as_mut()),
            c.webhook.as_mut().and_then(|w| w.secret_file.as_mut()),
            lease,
            lic_file,
            seen,
            ext,
            oidc_jwks,
            oidc_pem,
        ]
        .into_iter()
        .flatten()
        {
            if f.is_relative() {
                *f = base.join(&*f);
            }
        }
        if let Some(v) = e_state {
            c.state = PathBuf::from(v);
        }
        c.validate()?;
        Ok(c)
    }

    /// Replace `${env:NAME}` and `${file:/path}` in the settings that hold a secret or a
    /// credential hash. A reference that cannot be resolved is refused, naming the reference and
    /// never a value. A secret written out in the file is kept (earlier files keep working) and
    /// listed in `literal_secrets` so the Guard can warn.
    fn resolve_secrets(&mut self) -> Result<(), String> {
        let mut literal = vec![];
        for (k, v) in self.upstream_headers.iter_mut() {
            let lower = k.to_ascii_lowercase();
            let secretish = ["auth", "key", "token", "secret", "cookie"].iter().any(|w| lower.contains(w));
            if resolve(v, &format!("upstream_headers.{k}"))? && secretish {
                literal.push(format!("upstream_headers.{k}"));
            }
        }
        for (k, v) in self.child_env.iter_mut() {
            let lower = k.to_ascii_lowercase();
            let secretish = ["auth", "key", "token", "secret", "password", "cookie"].iter().any(|w| lower.contains(w));
            if resolve(v, &format!("child_env.{k}"))? && secretish {
                literal.push(format!("child_env.{k}"));
            }
        }
        for (k, v) in self.notify_secrets.iter_mut() {
            if resolve(v, &format!("notify_secrets.{k}"))? {
                literal.push(format!("notify_secrets.{k}"));
            }
        }
        if let Some(w) = &mut self.webhook
            && let Some(v) = &mut w.secret
            && resolve(v, "webhook.secret")?
        {
            literal.push("webhook.secret".into());
        }
        if let Some(aw) = &mut self.approval_webhook
            && resolve(&mut aw.secret, "approval_webhook.secret")?
        {
            literal.push("approval_webhook.secret".into());
        }
        if let Some(o) = &mut self.oidc {
            if let Some(j) = &mut o.jwks_json {
                resolve(j, "oidc.jwks_json")?;
            }
            if let Some(p) = &mut o.public_key_pem {
                resolve(p, "oidc.public_key_pem")?;
            }
        }
        if let Some(u) = &mut self.database_url
            && resolve(u, "database_url")?
            && u.split_once("://")
                .is_some_and(|(_, r)| r.split('@').next().is_some_and(|ui| r.contains('@') && ui.contains(':')))
        {
            literal.push("database_url".into());
        }
        for a in &mut self.agents {
            resolve(&mut a.token_sha256, &format!("agents.{}.token_sha256", a.id))?;
        }
        for a in &mut self.admins {
            resolve(&mut a.token_sha256, &format!("admins.{}.token_sha256", a.id))?;
        }
        for a in &mut self.approvers {
            if let Some(t) = &mut a.token_sha256 {
                resolve(t, &format!("approvers.{}.token_sha256", a.id))?;
            }
        }
        self.literal_secrets = literal;
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(v) = self.schema
            && v > CONFIG_SCHEMA
        {
            return Err(format!(
                "this configuration was written for a newer Guard (schema {v}; this Guard knows up to {CONFIG_SCHEMA}): it is not used. Run the newer Guard, or restore the configuration from before the upgrade"
            ));
        }
        if !matches!(self.mode.as_str(), "shadow" | "enforce") {
            return Err(format!("mode must be shadow or enforce, not {}", self.mode));
        }
        if self.admins.is_empty() {
            return Err("no admin credential: nobody could approve, roll out or stop this Guard".into());
        }
        match self.profile.as_deref() {
            None | Some("development") | Some("production") => {}
            Some(p) => return Err(format!("profile must be \"production\" or \"development\", not {p}")),
        }
        if self.production() {
            if !self.literal_secrets.is_empty() {
                return Err(format!(
                    "profile = \"production\" refuses a secret written in the file ({}): use ${{env:NAME}} or ${{file:/path}}",
                    self.literal_secrets.join(", ")
                ));
            }
            if let Some(a) = self.approvers.iter().find(|a| a.token_sha256.is_some()) {
                return Err(format!(
                    "profile = \"production\" refuses the approver credential written in the file for {}: it never expires. Remove token_sha256 and issue it from the admin port with ttl_seconds",
                    a.id
                ));
            }
        }
        if let Some(f) = &self.log_format
            && !matches!(f.as_str(), "json" | "text")
        {
            return Err(format!("log_format must be \"json\" or \"text\", not {f}"));
        }
        if let Some(t) = &self.time_source
            && !matches!(t.as_str(), "database" | "local")
        {
            return Err(format!("time_source must be \"database\" or \"local\", not {t}"));
        }
        if let Some(u) = &self.database_url
            && !(u.starts_with("postgres://") || u.starts_with("postgresql://"))
        {
            return Err("database_url must start with postgres:// or postgresql://".into());
        }
        if let Some(u) = &self.unlisted_tools
            && u != "deny"
        {
            return Err(format!("unlisted_tools must be \"deny\" (or absent for the earlier behaviour), not {u}"));
        }
        if let Some(l) = &self.licence {
            l.validate()?;
        }
        if let Some(aw) = &self.approval_webhook {
            aw.validate(self.production())?;
        }
        if let Some(o) = &self.oidc {
            o.validate()?;
        }
        if let Some(r) = self.roles.iter().find(|r| r.approvals_needed.is_some_and(|n| n == 0 || n > MAX_APPROVALS)) {
            return Err(format!(
                "role {}: approvals_needed is how many different people must approve, from 1 to {MAX_APPROVALS}",
                r.id
            ));
        }
        self.validate_transport()
    }

    /// Slice 12-13 settings: the transport, TLS in, certificates as agent identity, and the admin port.
    fn validate_transport(&self) -> Result<(), String> {
        match self.transport.as_deref() {
            None | Some("hyper") | Some("threads") => {}
            Some(t) => return Err(format!("transport must be \"hyper\" or \"threads\", not {t}")),
        }
        if self.transport.as_deref() == Some("threads")
            && (self.listen_tls.is_some() || self.otlp_endpoint.is_some() || self.trusted_front.is_some())
        {
            return Err("listen_tls, otlp_endpoint and trusted_front need transport = \"hyper\" (the default)".into());
        }
        for a in &self.agents {
            if a.token_sha256.is_empty() && a.cert_subject.is_none() {
                return Err(format!("agent {} has neither token_sha256 nor cert_subject", a.id));
            }
            if a.cert_subject.is_some()
                && self.listen_tls.as_ref().is_none_or(|t| t.client_ca_file.is_none())
                && self.trusted_front.is_none()
            {
                return Err(format!(
                    "agent {} has a cert_subject, but nothing can verify a client certificate: set listen_tls.client_ca_file or trusted_front",
                    a.id
                ));
            }
        }
        if let Some(f) = &self.trusted_front
            && f.address.parse::<std::net::IpAddr>().is_err()
        {
            return Err(format!("trusted_front.address {} is not an IP address", f.address));
        }
        // The admin port carries approvals and the kill switch: off the machine it needs TLS.
        if self.production() && self.listen_tls.is_none() && !is_loopback(&self.admin_listen) {
            return Err(format!(
                "profile = \"production\" needs listen_tls when admin_listen ({}) is not on loopback: the admin port carries approvals and the kill switch",
                self.admin_listen
            ));
        }
        if self.production()
            && let Some(l) = &self.ledger_listen
            && !is_loopback(l)
        {
            return Err(format!(
                "profile = \"production\" keeps ledger_listen ({l}) on loopback: the ledger writer serves its export in plain HTTP; reach it with a port-forward or from the pod"
            ));
        }
        Ok(())
    }

    /// Whether `profile = "production"` is set.
    pub fn production(&self) -> bool {
        self.profile.as_deref() == Some("production")
    }

    /// Whether unlisted routes, tools and MCP methods are refused in every mode.
    pub fn deny_unlisted(&self) -> bool {
        self.unlisted_tools.as_deref() == Some("deny")
    }
}

/// What a reload would change (ADR-0052 slice 4), in words. `live` takes effect at once; `restart` names settings that
/// need a rolling restart and are left as they were.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConfigDiff {
    pub live: Vec<String>,
    pub restart: Vec<String>,
}

/// Added, removed and changed ids between two lists (values are never printed: they may be credentials).
fn list_changes<T: std::fmt::Debug>(what: &str, old: &[T], new: &[T], key: impl Fn(&T) -> String) -> Vec<String> {
    let o: BTreeMap<String, String> = old.iter().map(|x| (key(x), format!("{x:?}"))).collect();
    let n: BTreeMap<String, String> = new.iter().map(|x| (key(x), format!("{x:?}"))).collect();
    let mut out = vec![];
    for (k, v) in &n {
        match o.get(k) {
            None => out.push(format!("{what} {k} added")),
            Some(ov) if ov != v => out.push(format!("{what} {k} changed")),
            _ => {}
        }
    }
    for k in o.keys().filter(|k| !n.contains_key(*k)) {
        out.push(format!("{what} {k} removed"));
    }
    // The same id twice (an old and a new credential side by side) is a change by count, not by id.
    if out.is_empty() && old.len() != new.len() {
        out.push(format!("{what}: {} -> {} entries", old.len(), new.len()));
    }
    out
}

impl Config {
    /// Sort the differences between this (running) configuration and `new` into what a reload applies and what needs a
    /// rolling restart. Names the settings and ids, never a value.
    pub fn diff(&self, new: &Config) -> ConfigDiff {
        let mut d = ConfigDiff::default();
        d.live.extend(list_changes("agent", &self.agents, &new.agents, |a| a.id.clone()));
        d.live.extend(list_changes("admin", &self.admins, &new.admins, |a| a.id.clone()));
        d.live.extend(list_changes("approver", &self.approvers, &new.approvers, |a| a.id.clone()));
        d.live.extend(list_changes("role", &self.roles, &new.roles, |a| a.id.clone()));
        let same = |a: &dyn std::fmt::Debug, b: &dyn std::fmt::Debug| format!("{a:?}") == format!("{b:?}");
        for (name, eq) in [
            ("notify_secrets", same(&self.notify_secrets, &new.notify_secrets)),
            ("upstream_headers", same(&self.upstream_headers, &new.upstream_headers)),
            ("upstream_timeout_ms", self.upstream_timeout_ms == new.upstream_timeout_ms),
            ("upstream_tls", same(&self.upstream_tls, &new.upstream_tls)),
            ("upstream_client_cert", same(&self.upstream_client_cert, &new.upstream_client_cert)),
            ("max_exception_seconds", self.max_exception_seconds == new.max_exception_seconds),
            ("mcp", same(&self.mcp, &new.mcp)),
            ("min_free_mb", self.min_free_mb == new.min_free_mb),
            ("clock_tolerance_ms", self.clock_tolerance_ms == new.clock_tolerance_ms),
            ("tripwire_interval_s", self.tripwire_interval_s == new.tripwire_interval_s),
            ("licence", self.licence == new.licence),
            ("approval_webhook", self.approval_webhook == new.approval_webhook),
            ("oidc", self.oidc == new.oidc),
            ("stamp_actor_header", self.stamp_actor_header == new.stamp_actor_header),
            ("primitives", self.primitives == new.primitives),
        ] {
            if !eq {
                d.live.push(format!("{name} changed"));
            }
        }
        for (name, eq) in [
            ("schema", self.schema == new.schema),
            ("profile", self.profile == new.profile),
            ("listen", self.listen == new.listen),
            ("admin_listen", self.admin_listen == new.admin_listen),
            ("deployment", self.deployment == new.deployment),
            ("tenant", self.tenant == new.tenant),
            ("tool", self.tool == new.tool),
            ("mode", self.mode == new.mode),
            ("upstream", self.upstream == new.upstream),
            ("state", self.state == new.state),
            ("database_url", self.database_url == new.database_url),
            ("statement_timeout_ms", self.statement_timeout_ms == new.statement_timeout_ms),
            ("child_env", self.child_env == new.child_env),
            ("evidence_dir", self.evidence_dir == new.evidence_dir),
            ("ledger_listen", self.ledger_listen == new.ledger_listen),
            ("bundle", self.bundle == new.bundle && self.bundle_digest == new.bundle_digest),
            ("max_page_count", self.max_page_count == new.max_page_count),
            ("fallback_log", self.fallback_log == new.fallback_log),
            ("unlisted_tools", self.unlisted_tools == new.unlisted_tools),
            ("webhook", same(&self.webhook, &new.webhook)),
            ("reconcile_interval_ms", self.reconcile_interval_ms == new.reconcile_interval_ms),
            ("replica_id", self.replica_id == new.replica_id),
            ("health_listen", self.health_listen == new.health_listen),
            ("drain_ms", self.drain_ms == new.drain_ms),
            ("max_in_flight", self.max_in_flight == new.max_in_flight),
            ("max_in_flight_per_agent", self.max_in_flight_per_agent == new.max_in_flight_per_agent),
            ("max_body_bytes", self.max_body_bytes == new.max_body_bytes),
            ("log_format", self.log_format == new.log_format),
            ("transport", self.transport == new.transport),
            ("otlp_endpoint", self.otlp_endpoint == new.otlp_endpoint),
            ("listen_tls", same(&self.listen_tls, &new.listen_tls)),
            ("trusted_front", same(&self.trusted_front, &new.trusted_front)),
            ("time_source", self.time_source == new.time_source),
        ] {
            if !eq {
                d.restart.push(format!("{name} changed: needs a rolling restart"));
            }
        }
        d
    }

    /// This configuration with only the settings a reload can change taken from `new`.
    pub fn with_live(&self, new: &Config) -> Config {
        let mut c = self.clone();
        c.agents = new.agents.clone();
        c.admins = new.admins.clone();
        c.approvers = new.approvers.clone();
        c.roles = new.roles.clone();
        c.notify_secrets = new.notify_secrets.clone();
        c.upstream_headers = new.upstream_headers.clone();
        c.upstream_timeout_ms = new.upstream_timeout_ms;
        c.upstream_tls = new.upstream_tls.clone();
        c.max_exception_seconds = new.max_exception_seconds;
        c.min_free_mb = new.min_free_mb;
        c.clock_tolerance_ms = new.clock_tolerance_ms;
        c.tripwire_interval_s = new.tripwire_interval_s;
        c.licence = new.licence.clone();
        c.approval_webhook = new.approval_webhook.clone();
        c.oidc = new.oidc.clone();
        c.stamp_actor_header = new.stamp_actor_header;
        c.primitives = new.primitives.clone();
        c.literal_secrets = new.literal_secrets.clone();
        c
    }
}

/// Bring a configuration file up to [`CONFIG_SCHEMA`] (M5): the file is kept as
/// `<name>.schema<old>.bak`, `schema = N` is written at the top, and what the upgrade means for
/// this deployment is returned in words. Refuses a newer file. Nothing else in the file changes.
pub fn migrate_file(path: &Path) -> Result<Vec<String>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let c: Config = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    c.validate()?;
    let from = c.schema.unwrap_or(1);
    let mut notes = vec![];
    if from == CONFIG_SCHEMA {
        notes.push(format!("already at schema {CONFIG_SCHEMA}: nothing changed"));
        return Ok(notes);
    }
    let backup = path.with_extension(format!("toml.schema{from}.bak"));
    std::fs::copy(path, &backup).map_err(|e| format!("{}: {e}", backup.display()))?;
    let body: String = text.lines().filter(|l| !l.trim_start().starts_with("schema ")).collect::<Vec<_>>().join("\n");
    let out = format!("schema = {CONFIG_SCHEMA}\n{body}\n");
    std::fs::write(path, out).map_err(|e| format!("{}: {e}", path.display()))?;
    notes.push(format!("schema {from} -> {CONFIG_SCHEMA}; the earlier file is kept as {}", backup.display()));
    if c.approvers.is_empty() {
        notes.push("there is no approver: nobody can approve held calls until one is added (an admin credential alone never approves)".into());
    }
    if c.unlisted_tools.is_none() {
        notes.push("unlisted_tools is not set: unlisted routes keep the earlier behaviour (refused in enforce, forwarded and recorded while watching); set it to \"deny\" to refuse them always".into());
    }
    if c.upstream_tls.is_none() {
        notes.push("the provider is reached over plain HTTP; add [upstream_tls] for a TLS provider".into());
    }
    Ok(notes)
}

/// Whether `host:port` is a loopback address (an unparsable or named host is not).
pub fn is_loopback(addr: &str) -> bool {
    let host = addr.rsplit_once(':').map_or(addr, |(h, _)| h).trim_matches(['[', ']']);
    host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}
