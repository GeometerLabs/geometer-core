# ADR-0072: Hardware-Inspired Software Authority Primitives

- **Status:** Accepted and implemented in workspace, 26 December 2026 (including durable SQLite v8 & PostgreSQL v6 ACID persistence and registered `geo-qual` cases in `qualification/cases/primitives.toml`; local SQLite/Rust/Go/Python/TS/CLI evidence recorded via `geo-qual`, Docker PostgreSQL case pending Docker host run)
- **Date:** 2026-12-26
- **Related:** ADR-0002 (generated contracts), ADR-0020 (Guard runtime), ADR-0021 (Prove evidence ledger), ADR-0038 (signature profiles), ADR-0040 (Guard review authority), ADR-0054 (engine roadmap), [`docs/long-horizon/hardware-and-wetware-explorations.md`](../../../docs/long-horizon/hardware-and-wetware-explorations.md)

---

## Context

Long-horizon exploration of silicon-enforced authority boundaries ([hardware-and-wetware-explorations.md](../../../docs/long-horizon/hardware-and-wetware-explorations.md) §6) identified seven hardware-inspired control primitives that solve concrete failure modes in today's software agent deployments without waiting for custom silicon:

1. **Sub-agent delegation runaway & multi-resource exhaustion:** Existing `PolicyBundle` windows and spend limits did not capture multi-dimensional, self-expiring, strictly attenuable sub-agent leases across tools, operations, categories, freshness ceilings, and simultaneous resource counters (`currency_minor_units`, `effect_count`, `llm_tokens`, `compute_ms`, `records_read`).
2. **Stale-context execution:** Long-running agents frequently read authoritative state, pause for human approval or context compaction, and later dispatch writes against stale snapshots.
3. **Hard-stop vs. graceful degradation:** `on_unknown_outcome` supported `hold_for_human`, `deny`, `reconcile_first`, and `escalate_and_freeze`, but lacked a declarative **Simplex fallback** route (`deterministic_handler`, `reduce_only`, `read_only_fallback`, `reconcile_lookup`) that hands control to a pinned deterministic handler on declared triggers.
4. **Indirect prompt injection at the tool boundary:** Guard checked argument bounds, but did not yet enforce bus-style **wire-level provenance pinning** requiring consequential write arguments to match (or be exact fixed-point subsets `<=` of) fresh authoritative `VerifiedRead` observations.
5. **Bounded temporal call ordering:** Operators needed `O(1)` statically bounded sequence rules (`required_prior`, `forbidden_after`) that degrade honestly to Kleene `Unknown` if ring capacity truncates inside the lookback window.
6. **Hardware-bound human approvals & partial kill switches:** Human approval clicks in Guard lacked cryptographic call-bound challenge verification against existing FIDO2/WebAuthn/Passkey or Ed25519 hardware keys, and Guard's kill switch was global or per-agent rather than category-scoped (e.g., revoking `money_movement` while keeping read-only operations live).
7. **Portable cross-target kernel & three-stage receipts:** Software Guard, CLI, future browser WASM, SDKs, and embedded targets should evaluate the exact same Layer-0 decision kernel and emit explicit three-stage receipts separating observed inputs, authorized decision, and independent system-of-record confirmation.

---

## Decision

We add all seven primitives as strictly additive extensions across the open standard, generated contracts, Layer-0 rule core, Charter validators, offline verifier, Guard runtime, and CLI — preserving zero external dependency growth in Layer-0 crates and full backward compatibility for existing Charters, Envelopes, and Guard configs.

### 1. Open Standard & Contract Schemas (`geometer-spec` & `geo-contracts`)

- Added 5 enums (`ProvenanceTier`, `FallbackMode`, `FallbackTrigger`, `HardwareAuthSuite`, `KernelVerdict`) and 11 canonical records (`ResourceBudget`, `AuthorityLease`, `VerifiedRead`, `FreshnessRule`, `ProvenanceRule`, `SequenceRule`, `SimplexFallback`, `CategoryRevocation`, `HardwareApprovalAssertion`, `StageReceipt`, `KernelDecision`) to `contracts/schemas/core.toml` and synced identically to `geometer-spec/protocol/core.toml`.
- Regenerated canonical codecs across Rust (`geo-contracts`), Go (`geometer-sdk/go/geocontracts`), TypeScript (`geometer-sdk/typescript`), and Python (`geometer-sdk/python`).
- Extended `geometer-spec/charter/geometer-charter.v1.schema.json` with strictly optional fields: `autonomy.simplex_fallback`, `autonomy.hardware_approval`, `leases`, `freshness`, and `revocation_categories`, plus matching validation in `geometer-spec/tools/validate.py`, `geo-charter` (Rust + 1-page HTML Review Report), and `geometer-sdk/go/geocharter`.
- Extended `geometer-spec/proof/envelope.v1.schema.json` with optional `decision_stages` (`observed_inputs`, `authorized_decision`, `confirmed_effect`) separating Stage 1, Stage 2, and Stage 3 receipts.

### 2. Reusable Layer-0 Primitives Kernel (`crates/geo-rules/src/primitives/`)

Built a pure, zero-I/O, zero-async, zero-new-dependency module tree in `geo-rules` (depending only on `geo-contracts`), reusing `geo_rules::calls::{lookup_arg, exact_number}`:

- `lease.rs`: `validate_lease`, strict monotonic child attenuation `check_attenuation` (`child ⊑ parent`), and atomic vector saturating budget charging `check_and_charge_lease` using exact `i128` scaled decimal arithmetic (no floats).
- `freshness.rs`: Bounded `VerifiedReadCache` + `check_freshness` decaying missing, clock-skewed, snapshot-mismatched, or expired reads to Kleene `Unknown`.
- `provenance.rs`: `ProvenanceTier` lattice (`SystemOfRecord > VerifiedSensor > HumanApproved > DeterministicRule > UntrustedExternal`) + `check_argument_provenance` enforcing exact equality or exact numeric subset (`allow_numeric_le`) against fresh cached authoritative reads.
- `automaton.rs`: Fixed-capacity `SequenceMonitor` enforcing `required_prior` and `forbidden_after` in `O(1)` bounded memory; returns `PrimitiveVerdict::Unknown` honestly whenever ring eviction occurred inside the rule's lookback window.
- `simplex.rs`: Deterministic `select_fallback` mapping active `(operation, FallbackTrigger)` pairs to declared `SimplexFallback` routes.
- `revocation.rs`: `CategorySwitchboard` maintaining out-of-band category circuit breakers (`CategoryRevocation`) with fail-closed category-to-operation matching.
- `hardware_approval.rs`: Domain-separated call-bound challenge builder (`"geo-hw-approval/1\n"`) + pure-Rust RFC 4648 base64url encoder, WebAuthn `clientDataJSON` challenge/type/RP-ID hash + `UP`/`UV` flag validation (`parse_and_check_webauthn_binding`), and assertion structural validation (`validate_assertion_structure`).
- `kernel.rs`: Unified `AuthorityKernel` evaluating all checks in deterministic priority order (category circuit breakers → freshness → provenance → sequence monitor → lease & vector budgets, so rejected calls never charge budgets) and emitting three-stage `StageReceipt` + `KernelDecision`, plus a canonical JSON-in/JSON-out entrypoint `eval_canonical_json` suitable for CLI, FFI, and future WASM/embedded targets.

### 3. Offline Verifier Extensions (`crates/geo-verify/src/primitives.rs`)

Honoring `geo-verify`'s strict `cargo tree` minimalism invariant (zero new dependencies):

- `verify_hardware_approval_offline` verifies `Ed25519Key` and `WebauthnEd25519` cryptographically via `ed25519-dalek` (`VerificationDepth::CryptographicVerified`) and validates `WebauthnEs256` structural WebAuthn binding explicitly marked `VerificationDepth::StructuralOnly` (never falsely claiming cryptographic verification without a P-256 backend in `geo-verify`).
- `verify_stage_receipt` and `verify_envelope_decision_stages` check Stage 1/2/3 consistency (e.g., disallowing `confirmed` status on a non-`allow` outcome or without a `receipt_digest`), hooked into `dispatch_profile` for `geometer.envelope/1`.

### 4. Guard Runtime, Durable Persistence (SQLite v8 / PostgreSQL v6) & Admin API (`adapters/boundaries/guard/`)

- Added additive `[primitives]` configuration in `guard.toml` (`ring_capacity`, `read_operations`, `freshness_rules`, `provenance_rules`, `sequence_rules`, `simplex_fallbacks`, `categories`, `hardware_approval`) with live-reload diffing.
- **Durable multi-replica storage (`store/{mod,sqlite,pg}.rs`):**
  - Bumped SQLite to `SCHEMA_VERSION = 8` (`SCHEMA_V8`) and added additive PostgreSQL `Migration { version: 6 }` (`min_writer: "0.1.0-alpha.1"`, preserving N / N+1 rolling upgrades) with three tables: `authority_leases`, `category_revocations`, and `hardware_approvals`.
  - Extended `GuardStore` and `Admission` (`authority_lease: Option<AuthorityLeaseCharge>`) so lease budget debits commit inside the **exact same ACID transaction** (`IMMEDIATE` in SQLite, `SELECT ... FOR UPDATE` in PostgreSQL) as policy fencing, kill switches, approval consumption, spend/count limits, and intent claims. Rejected or fenced admissions roll back lease debits atomically; duplicate lease IDs are refused to prevent budget-reset overwrites; shadow mode performs dry-run checks without mutating live budgets.
- Wired `AuthorityKernel::evaluate_call_with_lease_checker` into `Guard::handle_call` (Step 5d) with request headers `X-Geometer-Lease`, `X-Geometer-Snapshot`, and `X-Geometer-Charges`, refreshing persisted category switches from `self.store` so pauses take effect immediately across restarts and sibling replicas, and recording `"stage_receipt"` entries in the hash-chained evidence ledger.
  - On `SimplexFallback` (either in Step 5d or on a concurrent `AdmitError::LeaseRejected` race), returns HTTP `409` with `Guard-Fallback: true`, `Guard-Fallback-Mode`, `Guard-Fallback-Target`, and the structured `stage_receipt`.
  - On `Deny`, returns HTTP `403`; on `Unknown`, fails closed with HTTP `409`.
- Captured authoritative `2xx` responses for configured `read_operations` inside `dispatch_and_settle` directly into `AuthorityKernel`'s bounded `VerifiedReadCache`.
- Added durable Guard Admin API endpoints backed directly by `GuardStore`:
  - `GET /admin/leases`, `POST /admin/leases`, `POST /admin/leases/{id}/revoke`
  - `GET /admin/categories`, `POST /admin/categories/revoke`
  - `GET /admin/approvals/{id}/challenge`
  - Optional `hardware_assertion` on `POST /admin/approvals/{id}/approve`, cryptographically verified in `geo-guard` for **all three suites** (`Ed25519Key` & `WebauthnEd25519` via `ed25519-dalek`, `WebauthnEs256` via `webpki::ring::ECDSA_P256_SHA256`, zero new crate dependencies), persisted in `hardware_approvals`, and logged as `"hardware_approval_verified"`.

### 5. Offline CLI Commands (`apps/cli/src/primitives.rs`)

Added two offline subcommand families directly backed by `geo_rules::primitives`:
- `geo lease validate <file.json> [--json]` and `geo lease attenuate <parent.json> <child.json> [--now-ms <u64>] [--json]`
- `geo kernel eval <input.json> [--json]` emitting byte-identical canonical JSON (`--json`) or counted verdict summaries (`0` all allow, `1` deny/fallback, `2` unknown/hold).

---

## Consequences

- **Reusability & single source of truth:** `geo-guard`, `geo-cli`, and future WASM/SDK/embedded wrappers share one Layer-0 `AuthorityKernel` and `lookup_arg`/`exact_number` implementation rather than maintaining divergent evaluators.
- **Zero dependency bloat:** `Cargo.lock` required zero new external dependencies across all workspace crates, keeping `geo-verify` and Layer-0 pure and auditable.
- **Backward compatibility:** All new Charter, Envelope, and `guard.toml` fields are strictly optional. Existing Charters, Envelopes, and Guard setups retain byte-identical canonical digests and behavior when `[primitives]` is unconfigured.

---

## Source & Evidence

- Schemas & codegen: `contracts/schemas/core.toml`, `geometer-spec/protocol/core.toml`, `geometer-spec/charter/geometer-charter.v1.schema.json`, `geometer-spec/proof/envelope.v1.schema.json`, `geometer-spec/tools/validate.py`
- Layer-0 kernel: `crates/geo-rules/src/primitives/{mod,lease,freshness,provenance,automaton,simplex,revocation,hardware_approval,kernel}.rs` + `crates/geo-rules/tests/primitives.rs`
- Charter & verifier: `crates/geo-charter/src/{lib,page}.rs`, `geometer-sdk/go/geocharter/{charter,charter_test}.go`, `crates/geo-verify/src/primitives.rs` + `crates/geo-verify/tests/primitives.rs`
- Guard runtime, durable stores & CLI: `adapters/boundaries/guard/src/{primitives,config,engine,review,admin}.rs`, `adapters/boundaries/guard/src/store/{mod,sqlite,pg}.rs`, `adapters/boundaries/guard/tests/{primitives_persistence,store_schema,pg_store}.rs`, `apps/cli/src/primitives.rs` + `apps/cli/tests/primitives_cli.rs`
- Qualification cases: `qualification/cases/primitives.toml` (`R1-primitives-kernel-and-charter`, `R16-primitives-offline-verify`, `R15-primitives-guard-durable`, `R15-primitives-cli-eval`, `R15-primitives-pg-durable`)

---

## Honest Limits & Reconsideration Triggers

1. **Volatile read cache & sequence ring across restarts:** While `AuthorityLease`s, vector budget debits, `CategoryRevocation` circuit breakers, and verified `HardwareApprovalAssertion`s are now durably persisted in SQLite v8 / PostgreSQL v6, the bounded `VerifiedReadCache` and `SequenceMonitor` rings remain intentionally per-process in memory. After a Guard restart, freshness and `required_prior` rules fail closed to `Unknown` (or route to a configured Simplex `reconcile_lookup` fallback) until a fresh read/event occurs.
2. **PostgreSQL live Docker qualification:** The PostgreSQL v6 migration and 8-thread `SELECT ... FOR UPDATE` test (`R15-primitives-pg-durable`) compiles cleanly and shares the exact `evaluate_lease_charge` logic as SQLite, but requires a Docker host (`GEO_GUARD_TEST_STORE=postgres`) to execute end-to-end.
3. **ES256 offline depth in `geo-verify`:** While `geo-guard` cryptographically verifies WebAuthn ES256 (P-256) assertions online using `webpki::ring`, standalone `geo-verify` intentionally keeps zero `ring`/P-256 dependency and reports `VerificationDepth::StructuralOnly` for `WebauthnEs256` (full cryptographic verification in `geo-verify` applies to `Ed25519Key` and `WebauthnEd25519`). Reconsider adding a pure-Rust `p256` verifier behind an optional feature flag if auditors require standalone ES256 proof verification.
4. **WASM packaging:** `eval_canonical_json` provides the canonical byte boundary; packaging a standalone `wasm32-unknown-unknown` build artifact remains a follow-up step.
